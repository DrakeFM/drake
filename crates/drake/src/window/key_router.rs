use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::core::binding::reach;
use crate::core::binding::{
    Availability, Catalogue, ConsumedBy, Context, Effect, FieldFacts, Hit, Interrupt, Kind,
    NameError, Outcome, ReleaseOutcome, RequestId, ScopeId, WidgetClass, DRAKE,
};
use crate::core::{Command, CommandResult};
use crate::strings;

use super::DrakeWindow;

#[cfg(feature = "test-hooks")]
pub(super) static SELECTION_REPLY_DELAY_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(super) struct NamedActionReply {
    request: RequestId,
    // Named actions continue through an effect chain only with `preview-rich`.
    #[cfg_attr(not(feature = "preview-rich"), allow(dead_code))]
    action: &'static str,
    reply: tokio::sync::oneshot::Sender<CommandResult>,
    timeout: glib::SourceId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Capture,
    Bubble,
}

fn name(hit: Hit) -> &'static str {
    DRAKE.action_def(hit.action).name
}

fn phase(hit: Hit) -> Phase {
    match name(hit) {
        "nav.back" | "nav.forward" | "nav.up" | "file.rename" | "view.refresh" | "file.trash"
        | "copy" | "cut" | "paste" => Phase::Bubble,
        _ => Phase::Capture,
    }
}

impl DrakeWindow {
    pub(super) fn install_key_router(&self) {
        self.attach_key_route(self.upcast_ref(), true);
        crate::window::focus::keep_focus_attached(self.upcast_ref());

        self.connect_is_active_notify(|win| {
            if !win.is_active() {
                win.key_interrupt(Interrupt::WindowDeactivated);
            }
        });
        self.connect_notify_local(Some("focus-widget"), |win, _| win.key_focus_moved());
    }

    pub(crate) fn route_popover_keys(&self, popover: &gtk4::Popover) {
        self.attach_key_route(popover.upcast_ref(), false);
    }

    fn attach_key_route(&self, target: &gtk4::Widget, bubble: bool) {
        let capture = gtk4::EventControllerKey::new();
        capture.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let win = self.downgrade();
        capture.connect_key_pressed(move |_, key, code, mods| match win.upgrade() {
            Some(win) => {
                let before = gtk4::prelude::GtkWindowExt::focus(&win);
                let routed = win.route_press(key, code, mods);
                if routed == glib::Propagation::Stop
                    && gtk4::prelude::GtkWindowExt::focus(&win) != before
                {
                    gtk4::prelude::GtkWindowExt::set_focus_visible(&win, true);
                }
                routed
            }
            None => glib::Propagation::Proceed,
        });
        let win = self.downgrade();
        capture.connect_key_released(move |_, _, code, _| {
            if let Some(win) = win.upgrade() {
                win.route_release(code);
            }
        });
        target.add_controller(capture);
        if bubble {
            let bubble = gtk4::EventControllerKey::new();
            let win = self.downgrade();
            bubble.connect_key_pressed(move |_, _, code, _| match win.upgrade() {
                Some(win) => win.route_bubble(code),
                None => glib::Propagation::Proceed,
            });
            target.add_controller(bubble);
        }
    }

    pub(crate) fn focus_in_popover(&self) -> bool {
        gtk4::prelude::GtkWindowExt::focus(self)
            .is_some_and(|w| w.ancestor(gtk4::Popover::static_type()).is_some())
    }

    pub(crate) fn key_interrupt(&self, reason: Interrupt) {
        self.cancel_named_action();
        let imp = self.imp();
        imp.bubble_stash.set(None);
        if let Ok(mut st) = imp.key_state.try_borrow_mut() {
            st.interrupt(reason);
        }
    }

    fn mode_keymap(&self) -> std::rc::Rc<crate::core::binding::Keymap> {
        super::keys::keymap(self.core().borrow().mode())
    }

    fn key_focus_moved(&self) {
        self.cancel_named_action();
        let Some((scope, _)) = self.binding_context() else {
            self.key_interrupt(Interrupt::ScopeLost);
            return;
        };
        let keymap = self.mode_keymap();
        if let Ok(mut st) = self.imp().key_state.try_borrow_mut() {
            st.focus_moved(&keymap, scope, self.focus_in_popover());
        }
    }

    pub(super) fn register_binding_scope(&self, root: &impl IsA<gtk4::Widget>, scope: &str) {
        if let Some(id) = DRAKE.scope(scope) {
            let mut scopes = self.imp().binding_scopes.borrow_mut();
            scopes.retain(|(root, _)| root.upgrade().is_some());
            scopes.push((root.as_ref().downgrade(), id));
        } else {
            tracing::error!(scope, "bindings: region registered with an unknown scope");
        }
    }

    pub(crate) fn binding_context(&self) -> Option<(ScopeId, FieldFacts)> {
        let scope = |name: &str| DRAKE.scope(name);
        let text = self.focused_is_text_editable();
        if self.popup_open() {
            let own = self.focused_region_scope();
            if text && DRAKE.scope_def(own).name == "popup.link.target" {
                return Some((own, self.field_facts(own)));
            }
            return scope(if text { "popup.field" } else { "popup" })
                .map(|s| (s, FieldFacts::default()));
        }
        let region = self.focused_region_scope();
        let name = DRAKE.scope_def(region).name;
        let found = match (name, text) {
            (_, false) if name == "file-view" && self.rename_edit_active() => {
                scope("file-view.rename")
            }
            (_, false) if name == "file-view" && self.focus_is_in_headers() => {
                scope("file-view.headers")
            }
            (_, false) if name == "file-view" && self.focus_in_strip() => scope("tab-strip"),
            (_, false) | ("path-bar" | "search-line", true) => Some(region),
            ("picker", true) => scope("picker.filter"),
            ("menu.picker", true) => scope("menu.picker.filter"),
            ("menu", true) => scope("popup.field"),
            ("file-view", true) if self.rename_edit_active() => scope("file-view.rename"),
            ("preview", true) => scope("preview.find"),
            _ => {
                tracing::debug!(
                    region = name,
                    "bindings: focused text field outside every known field scope"
                );
                None
            }
        };
        found.map(|s| (s, self.field_facts(s)))
    }

    fn field_facts(&self, scope: ScopeId) -> FieldFacts {
        let mut facts = FieldFacts::default();
        if !DRAKE.scope_def(scope).field {
            return facts;
        }
        let focus = gtk4::prelude::GtkWindowExt::focus(self);
        if let Some(text) = focus.and_then(|w| w.downcast::<gtk4::Editable>().ok()) {
            facts.selection = text.selection_bounds().is_some();
            let pos = text.position();
            facts.caret_at_end =
                usize::try_from(pos).map_or(true, |pos| pos >= text.text().chars().count());
            facts.empty = text.text().is_empty();
        }
        match DRAKE.scope_def(scope).name {
            "path-bar" => {
                facts.completion = self
                    .imp()
                    .path_bar
                    .borrow()
                    .as_ref()
                    .is_some_and(|b| b.completion().completions_nonempty());
            }
            "file-view.rename" => {
                facts.inline = self.editing_name_cell().is_some_and(|c| c.editing_inline());
            }
            "popup.link.target" => {
                facts.completion = self.key_targets().iter().any(|t| t.has_completion());
            }
            _ => {}
        }
        facts
    }

    fn key_targets(&self) -> Vec<std::rc::Rc<dyn super::popup::keys::KeyTarget>> {
        gtk4::prelude::GtkWindowExt::focus(self).map_or_default(|f| super::popup::keys::around(&f))
    }

    fn permitted_actions(&self) -> Vec<crate::core::binding::ActionId> {
        self.key_targets()
            .iter()
            .flat_map(|t| {
                t.permitted()
                    .into_iter()
                    .filter_map(|a| DRAKE.action(a).ok())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    pub(crate) fn run_popup_action(&self, action: &str) -> bool {
        for target in self.key_targets() {
            if let Some(done) = target.run(action) {
                return done;
            }
        }
        tracing::error!(
            action,
            "bindings: no popup target performs a resolved action"
        );
        false
    }

    pub(crate) fn focus_widget_class(&self) -> WidgetClass {
        let Some(focus) = gtk4::prelude::GtkWindowExt::focus(self) else {
            return WidgetClass::Other;
        };
        if focus.ancestor(gtk4::Popover::static_type()).is_some() {
            return WidgetClass::Popover;
        }
        if focus.is::<gtk4::Button>() {
            return WidgetClass::Button;
        }
        if focus.is::<gtk4::ListBoxRow>() {
            return WidgetClass::ListBoxRow;
        }
        if focus.is::<gtk4::Range>() {
            return WidgetClass::Range;
        }
        let mut w = Some(focus);
        while let Some(widget) = w {
            if widget.is::<gtk4::ListView>() || widget.is::<gtk4::GridView>() {
                return WidgetClass::ListItem;
            }
            w = widget.parent();
        }
        #[cfg(feature = "preview-rich")]
        if self
            .imp()
            .preview_panel
            .borrow()
            .as_ref()
            .is_some_and(super::preview::PreviewPanel::content_has_focus)
        {
            return WidgetClass::Document;
        }
        WidgetClass::Other
    }

    fn focused_region_scope(&self) -> ScopeId {
        let Some(mut w) = gtk4::prelude::GtkWindowExt::focus(self) else {
            return Catalogue::ROOT;
        };
        let scopes = self.imp().binding_scopes.borrow();
        loop {
            if let Some((_, id)) = scopes
                .iter()
                .find(|(root, _)| root.upgrade().is_some_and(|r| r == w))
            {
                return *id;
            }
            match w.parent() {
                Some(p) => w = p,
                None => return Catalogue::ROOT,
            }
        }
    }

    fn key_availability(&self, hit: Hit) -> Availability {
        use Availability::{Available, Unavailable};
        let yes = |b: bool| if b { Available } else { Unavailable };
        let not_text = !self.focused_is_text_editable();
        // An action on a pane's marks or cursor row runs from that pane's file
        // list only, or where the focused region gives it its own meaning;
        // a sidebar-scope hit is the sidebar's own action, not the pane's.
        let scope = DRAKE.scope_def(hit.scope).name;
        if hit.scope == Catalogue::ROOT || scope == "file-view" {
            let spot = self.focus_spot();
            if reach::pane_item_rule(name(hit), spot) == Some(false) {
                tracing::debug!(
                    action = name(hit),
                    ?spot,
                    "bindings: pane-item action unavailable outside a file list"
                );
                return Unavailable;
            }
        }
        match name(hit) {
            #[cfg(feature = "preview-rich")]
            "copy.selection" => yes(not_text
                && self
                    .imp()
                    .preview_panel
                    .borrow()
                    .as_ref()
                    .is_some_and(super::preview::PreviewPanel::content_has_focus)),
            #[cfg(not(feature = "preview-rich"))]
            "copy.selection" => Unavailable,
            _ if DRAKE.scope_def(hit.scope).name == "sidebar" => {
                let on_row = self.focus_widget_class() == WidgetClass::ListBoxRow;
                let on_shelf = self.focused_shelf_item().is_some();
                yes(on_row
                    && match name(hit) {
                        "menu.context" => {
                            on_shelf
                                || gtk4::prelude::GtkWindowExt::focus(self)
                                    .is_some_and(|w| w.has_css_class("favorite-row"))
                        }
                        // A shelf item is no place: it is not opened or selected.
                        "confirm" | "select.toggle" => !on_shelf,
                        action if action.starts_with("shelf.") => self.shelf_action_applies(action),
                        _ => true,
                    })
            }
            "media.play-pause" => yes(not_text && super::preview::media_toggle_registered()),
            "select.grow.left"
            | "select.grow.right"
            | "select.shrink.left"
            | "select.shrink.right"
            | "select.extend.left"
            | "select.extend.right" => {
                yes(self.imp().tab().current_view.get() == super::views::ViewKind::Thumb)
            }
            #[cfg(feature = "preview-rich")]
            "cancel.selection" => {
                if self
                    .imp()
                    .preview_panel
                    .borrow()
                    .as_ref()
                    .is_some_and(super::preview::PreviewPanel::content_has_focus)
                {
                    Availability::Unknown
                } else {
                    Unavailable
                }
            }
            #[cfg(feature = "preview-rich")]
            "cancel.theater" => yes(self
                .imp()
                .preview_panel
                .borrow()
                .as_ref()
                .is_some_and(super::preview::PreviewPanel::theater_on)),
            #[cfg(not(feature = "preview-rich"))]
            "cancel.selection" | "cancel.theater" | "scroll.up" | "scroll.down" | "scroll.left"
            | "scroll.right" => Unavailable,
            #[cfg(feature = "preview-rich")]
            "scroll.up" | "scroll.down" | "scroll.left" | "scroll.right" => yes(self
                .imp()
                .preview_panel
                .borrow()
                .as_ref()
                .is_some_and(super::preview::PreviewPanel::web_has_focus)),
            "media.seek.forward" | "media.seek.backward" => {
                yes(self.focus_widget_class() == WidgetClass::Range)
            }
            "confirm.control" => yes(self.focus_widget_class() == WidgetClass::Button),
            "tab.new" => yes(not_text && !self.popup_open() && self.new_tab_folder().is_some()),
            action
                if action.starts_with("tab.")
                    || action == "focus.tabs"
                    || action == "pane.split" =>
            {
                yes(not_text && !self.popup_open())
            }
            "region.up" | "region.down" | "region.left" | "region.right" => {
                let in_ring = super::focus::owning_region(self)
                    .is_some_and(|root| self.cycle_regions().iter().any(|r| r.root() == root));
                yes(not_text && in_ring)
            }
            #[cfg(feature = "preview-rich")]
            "find" => yes(not_text
                && self
                    .imp()
                    .preview_panel
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.widget().is_visible() && p.can_find())),
            #[cfg(not(feature = "preview-rich"))]
            "find" | "preview.theater" => Unavailable,
            "search.next" | "search.previous" => {
                yes(DRAKE.scope_def(hit.scope).name == "search-line" || self.search_term_active())
            }
            "search.enter" => yes(self.search_current_is_folder()),
            "search.back" => yes(self.in_search_mode() && self.line_top_entered()),
            "recursive.back" => yes(self.in_recursive_mode() && self.line_top_entered()),
            "recursive.enter" => {
                yes(self.in_recursive_mode() && self.recursive_current_is_folder())
            }
            "search.open.file" => yes(self.in_search_mode() && self.search_current_is_file()),
            "recursive.open.file" => {
                yes(self.in_recursive_mode() && self.recursive_current_is_file())
            }
            // binding: mode.shallow-normal / mode.normal-shallow (window) — one edge of the mode graph
            // binding: mode.normal-search / mode.search-confirm / mode.search-confirm.folder / mode.search-confirm.file / mode.search-open.file / mode.search-cancel (window) — the search line's edges (search.rs)
            // binding: mode.search-recursive / mode.recursive-search / mode.recursive-flat / mode.recursive-confirm / mode.recursive-confirm.folder / mode.recursive-confirm.file / mode.recursive-open.file / mode.recursive-cancel (window) — the recursive line's edges (recursive.rs)
            _ if DRAKE.is_transition(hit.action) => {
                let name = DRAKE.action_def(hit.action).name;
                yes(!self.popup_open()
                    && DRAKE
                        .transition(self.core().borrow().mode(), hit.action)
                        .is_some()
                    && self.recursive_edge_ready(name)
                    && self.search_edge_ready(name))
            }
            _ => Available,
        }
    }

    fn route_press(
        &self,
        key: gtk4::gdk::Key,
        code: u32,
        mods: gtk4::gdk::ModifierType,
    ) -> glib::Propagation {
        use glib::Propagation::{Proceed, Stop};
        self.cancel_named_action();
        let imp = self.imp();
        imp.bubble_stash.set(None);
        #[cfg(feature = "test-hooks")]
        imp.key_presses_seen
            .borrow_mut()
            .entry(key.name().map_or_default(|n| n.to_string()))
            .and_modify(|n| *n += 1)
            .or_insert(1);
        let Some((scope, facts)) = self.binding_context() else {
            return Proceed;
        };
        let keymap = self.mode_keymap();
        let widget = self.focus_widget_class();
        let permitted = self.permitted_actions();
        let ctx = Context {
            scope,
            facts,
            permitted: &permitted,
            widget,
            boundary: self.focus_in_popover(),
        };
        let chord = super::keys::normalize(key, mods);
        let outcome = {
            let Ok(mut st) = imp.key_state.try_borrow_mut() else {
                return Proceed;
            };
            keymap.press(&mut st, &ctx, code, chord, &mut |h| {
                self.key_availability(h)
            })
        };
        tracing::trace!(
            ?outcome,
            scope = DRAKE.scope_def(scope).name,
            "bindings: key press"
        );
        match outcome {
            Outcome::Run { hit, translated } if hit.scope != Catalogue::ROOT => {
                let native =
                    !translated && keymap.native_action(scope, widget, chord) == Some(hit.action);
                if self.run_region_action(hit, native) {
                    Stop
                } else {
                    Proceed
                }
            }
            Outcome::Run { hit, .. } if phase(hit) == Phase::Capture => {
                self.run_action(hit);
                Stop
            }
            Outcome::Run { hit, .. } => {
                imp.bubble_stash.set(Some((code, hit)));
                Proceed
            }
            Outcome::Consumed(
                ConsumedBy::Gesture
                | ConsumedBy::Boundary
                | ConsumedBy::NativeBlocked
                | ConsumedBy::DrakeKey
                | ConsumedBy::Spent,
            ) => Stop,
            Outcome::Native {
                translated: false, ..
            } if DRAKE.scope_def(scope).name == "file-view"
                && self.mode_policy().printables == crate::core::binding::Printables::TypeAhead =>
            {
                let ctrl = mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
                match key
                    .to_unicode()
                    .filter(|c| !ctrl && !c.is_control() && !c.is_whitespace())
                {
                    Some(c) => {
                        // binding: find.type-ahead (file-view) — characters, not chords
                        self.run_printable_action(scope, c);
                        Stop
                    }
                    None => Proceed,
                }
            }
            Outcome::Native {
                translated: false, ..
            } if DRAKE.scope_def(scope).name == "menu" => {
                let ctrl = mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
                let typed = key
                    .to_unicode()
                    .filter(|c| !ctrl && !c.is_control() && !c.is_whitespace());
                // binding: find.type-ahead (menu) — the next row starting with the character
                if typed.is_some_and(|c| self.run_printable_action(scope, c)) {
                    Stop
                } else {
                    Proceed
                }
            }
            Outcome::Attempt { request, hit, .. } => {
                self.attempt_action(request, hit);
                Stop
            }
            Outcome::Consumed(_) | Outcome::Native { .. } => Proceed,
        }
    }

    fn attempt_action(&self, request: RequestId, hit: Hit) {
        tracing::debug!(action = name(hit), ?request, "bindings: attempt");
        #[cfg(feature = "preview-rich")]
        if name(hit) == "cancel.selection" {
            let Some(panel) = self.imp().preview_panel.borrow().clone() else {
                self.invalidate_request(request, Interrupt::ScopeLost);
                return;
            };
            let generation = panel.content_generation();
            let theater = panel.theater_on();
            let focus = gtk4::prelude::GtkWindowExt::focus(self).map(|w| w.downgrade());
            let win = self.downgrade();
            let answer = move |had_selection: bool| {
                let Some(win) = win.upgrade() else { return };
                let Some(panel) = win.imp().preview_panel.borrow().clone() else {
                    win.invalidate_request(request, Interrupt::ScopeLost);
                    return;
                };
                let changed = panel.content_generation() != generation
                    || panel.theater_on() != theater
                    || focus.as_ref().and_then(glib::WeakRef::upgrade)
                        != gtk4::prelude::GtkWindowExt::focus(&win)
                    || !panel.widget().is_visible();
                if changed {
                    win.invalidate_request(request, Interrupt::ContentChanged);
                    return;
                }
                win.continue_chain(
                    request,
                    if had_selection {
                        Effect::Done
                    } else {
                        Effect::NoEffect
                    },
                );
            };
            #[cfg(feature = "test-hooks")]
            let ms = SELECTION_REPLY_DELAY_MS.load(std::sync::atomic::Ordering::Relaxed);
            #[cfg(feature = "test-hooks")]
            if ms > 0 {
                panel.take_selection(move |had| {
                    glib::timeout_add_local_once(std::time::Duration::from_millis(ms), move || {
                        answer(had);
                    });
                });
                return;
            }
            panel.take_selection(answer);
            return;
        }
        tracing::error!(
            action = name(hit),
            "bindings: no asynchronous attempt for this action"
        );
        self.invalidate_request(request, Interrupt::ScopeLost);
    }

    fn invalidate_request(&self, request: RequestId, reason: Interrupt) {
        self.finish_named_action(
            request,
            CommandResult::error(strings::MSG_ACTION_INTERRUPTED),
        );
        if let Ok(mut st) = self.imp().key_state.try_borrow_mut() {
            if st.continuation.pending().is_some_and(|(_, r)| r == request) {
                st.continuation.invalidate(reason);
            }
        }
    }

    #[cfg_attr(not(feature = "preview-rich"), allow(dead_code))]
    fn continue_chain(&self, request: RequestId, effect: Effect) {
        let keymap = self.mode_keymap();
        let outcome = {
            let Ok(mut st) = self.imp().key_state.try_borrow_mut() else {
                return;
            };
            keymap.reply(&mut st, request, effect, &mut |h| self.key_availability(h))
        };
        let named = self
            .imp()
            .named_action_reply
            .borrow()
            .as_ref()
            .filter(|p| p.request == request)
            .map(|p| p.action);
        if let Some(action) = named {
            let result = match (&outcome, effect) {
                (Ok(_), Effect::Done) => CommandResult::Ok,
                (Ok(_), Effect::NoEffect) => {
                    CommandResult::error(strings::msg_action_not_applicable(action))
                }
                (Err(_), _) => CommandResult::error(strings::MSG_ACTION_INTERRUPTED),
            };
            self.finish_named_action(request, result);
            return;
        }
        match outcome {
            Ok(Outcome::Run { hit, .. }) if hit.scope != Catalogue::ROOT => {
                self.run_region_action(hit, false);
            }
            Ok(Outcome::Run { hit, .. }) => {
                self.run_action(hit);
            }
            Ok(Outcome::Attempt { request, hit, .. }) => self.attempt_action(request, hit),
            Ok(_) => {}
            Err(why) => tracing::debug!(?why, ?request, "bindings: stale reply dropped"),
        }
    }

    fn route_bubble(&self, code: u32) -> glib::Propagation {
        match self.imp().bubble_stash.take() {
            Some((stashed, hit)) if stashed == code => {
                self.run_action(hit);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    }

    fn route_release(&self, code: u32) {
        let keymap = self.mode_keymap();
        let outcome = {
            let Ok(mut st) = self.imp().key_state.try_borrow_mut() else {
                return;
            };
            keymap.release(&mut st, code, &mut |h| self.key_availability(h))
        };
        if let ReleaseOutcome::Run(hit) = outcome {
            if hit.scope == Catalogue::ROOT {
                self.run_action(hit);
            } else {
                self.run_region_action(hit, false);
            }
        }
    }

    pub(crate) fn run_action(&self, hit: Hit) -> bool {
        let action = name(hit);
        tracing::debug!(
            action,
            scope = DRAKE.scope_def(hit.scope).name,
            "bindings: run action"
        );
        #[cfg(feature = "test-hooks")]
        self.imp()
            .actions_run
            .borrow_mut()
            .entry(action)
            .and_modify(|n| *n += 1)
            .or_insert(1);
        let regions = || self.cycle_regions();
        match action {
            // binding: history.undo (window) — undo the last file operation
            "history.undo" => WidgetExt::activate_action(self, "win.undo", None).is_ok(),
            // binding: history.redo (window) — redo it
            "history.redo" => WidgetExt::activate_action(self, "win.redo", None).is_ok(),
            // binding: path-bar.edit (window) — edit the location
            "path-bar.edit" => WidgetExt::activate_action(self, "win.location-bar", None).is_ok(),
            // binding: view.hidden (window) — show or hide dot files
            "view.hidden" => WidgetExt::activate_action(self, "win.toggle-hidden", None).is_ok(),
            // binding: view.flat (window) — flat view of the folder's tree
            "view.flat" => WidgetExt::activate_action(self, "win.toggle-flat", None).is_ok(),
            // binding: view.mode (window) — detail ⇄ thumbnails, once per press
            "view.mode" => {
                self.toggle_view();
                true
            }
            // binding: preview.toggle (window) — on release of an unchorded tap
            "preview.toggle" => {
                self.user_toggle_preview();
                true
            }
            // binding: preview.width.wider / preview.width.narrower (window) — while preview.toggle is held
            "preview.width.wider" => {
                self.step_preview_width(true);
                true
            }
            "preview.width.narrower" => {
                self.step_preview_width(false);
                true
            }
            // binding: preview.theater (window)
            #[cfg(feature = "preview-rich")]
            "preview.theater" => {
                self.toggle_theater();
                true
            }
            #[cfg(feature = "preview-rich")]
            // binding: find (window) — find in the previewed document
            "find" => self
                .imp()
                .preview_panel
                .borrow()
                .clone()
                .is_some_and(|p| p.open_find()),
            // binding: region.next / region.previous (window) — the region ring
            "region.next" => {
                super::focus::cycle_from_focus(self, &regions(), super::focus::Dir::Forward);
                true
            }
            "region.previous" => {
                super::focus::cycle_from_focus(self, &regions(), super::focus::Dir::Backward);
                true
            }
            // binding: region.up / region.down / region.left / region.right (window) — spatial region moves
            "region.up" => super::focus::spatial_move(
                self,
                &regions(),
                super::focus::Arrow::Up,
                self.focused_pane_name(),
            ),
            "region.down" => super::focus::spatial_move(
                self,
                &regions(),
                super::focus::Arrow::Down,
                self.focused_pane_name(),
            ),
            "region.left" => super::focus::spatial_move(
                self,
                &regions(),
                super::focus::Arrow::Left,
                self.focused_pane_name(),
            ),
            "region.right" => super::focus::spatial_move(
                self,
                &regions(),
                super::focus::Arrow::Right,
                self.focused_pane_name(),
            ),
            // binding: tab.new (window) — the folder the focused region names, in a new tab
            "tab.new" => match self.new_tab_folder() {
                Some(folder) => {
                    self.open_tab(folder, true);
                    true
                }
                None => false,
            },
            // binding: tab.close / tab.reopen / tab.duplicate / tab.close-others (window) — the focused pane's active tab
            "tab.close" => {
                self.close_tab(&self.imp().shown_tab());
                true
            }
            "tab.reopen" => {
                self.reopen_tab();
                true
            }
            "tab.duplicate" => {
                self.duplicate_tab(&self.imp().shown_tab());
                true
            }
            "tab.close-others" => {
                self.close_other_tabs(&self.imp().shown_tab());
                true
            }
            // binding: tab.move-left / tab.move-right (window) — the focused pane's active tab to the pane on that side
            "tab.move-left" => self.move_active_tab(super::pane::PaneRole::Primary),
            "tab.move-right" => self.move_active_tab(super::pane::PaneRole::Secondary),
            // binding: pane.split (window) — show or hide the secondary pane
            "pane.split" => {
                self.toggle_split();
                true
            }
            // binding: tab.next / tab.previous (window) — wrapping
            "tab.next" => {
                self.step_tab(true);
                true
            }
            "tab.previous" => {
                self.step_tab(false);
                true
            }
            // binding: tab.go-1 / tab.go-2 / tab.go-3 / tab.go-4 / tab.go-5 / tab.go-6 / tab.go-7 / tab.go-8 (window)
            // binding: tab.go-last (window)
            "tab.go-last" => {
                self.go_to_tab(None);
                true
            }
            go if go.starts_with("tab.go-") => {
                let n = go.trim_start_matches("tab.go-").parse::<usize>().ok();
                if let Some(n) = n {
                    self.go_to_tab(Some(n));
                }
                n.is_some()
            }
            // binding: focus.tabs (window) — into the focused pane's tab strip; nothing inside it
            "focus.tabs" => self.focus_in_strip() || self.focus_tab_strip(),
            // binding: nav.back / nav.forward / nav.up (window)
            "nav.back" => {
                self.go_back();
                true
            }
            "nav.forward" => {
                self.go_forward();
                true
            }
            "nav.up" => {
                self.go_up();
                true
            }
            // binding: file.rename (window) — rename the selected item
            "file.rename" => {
                self.start_rename_selected();
                true
            }
            // binding: view.refresh (window)
            "view.refresh" => {
                self.refresh();
                true
            }
            // binding: file.trash (window)
            "file.trash" => {
                self.trash_selected();
                true
            }
            // binding: copy (window) — a shelf item copies its own path
            "copy" if self.focused_shelf_item().is_some() => {
                if let Some(path) = self.focused_shelf_item() {
                    tracing::debug!(path = %path.display(), "shelf: copy the focused item");
                    self.copy_paths(vec![path]);
                }
                true
            }
            // binding: copy / cut / paste (window) — files, not text: a sidebar
            // folder place copies or takes a paste itself
            "copy" | "paste" if self.focused_sidebar_place().is_some() => {
                match self.focused_sidebar_place() {
                    Some(super::tabs::SidebarPlace::Folder(folder)) if action == "copy" => {
                        self.copy_paths(vec![folder]);
                        true
                    }
                    Some(super::tabs::SidebarPlace::Folder(folder)) => {
                        self.paste_into(folder);
                        true
                    }
                    _ => false,
                }
            }
            "copy" => {
                self.copy_selected();
                true
            }
            "cut" => {
                self.cut_selected();
                true
            }
            "paste" => {
                self.paste_into_cwd();
                true
            }
            _ if DRAKE.is_transition(hit.action) => {
                match self.dispatch(Command::ModeTransition {
                    window_id: self.window_id(),
                    action: action.to_string(),
                }) {
                    CommandResult::Error { message } => {
                        self.show_status_message(&message, tracing::Level::WARN);
                        false
                    }
                    _ => true,
                }
            }
            other => {
                tracing::error!(
                    action = other,
                    "bindings: no window implementation for a resolved action"
                );
                false
            }
        }
    }

    fn run_printable_action(&self, scope: ScopeId, character: char) -> bool {
        match DRAKE.scope_def(scope).name {
            "file-view"
                if self.mode_policy().printables == crate::core::binding::Printables::TypeAhead =>
            {
                self.type_ahead(character);
                true
            }
            "menu" => self.key_targets().iter().any(|t| t.type_ahead(character)),
            _ => false,
        }
    }

    pub(crate) fn run_named_action(
        &self,
        window_id: u32,
        action: &str,
        character: Option<char>,
        tab: Option<u64>,
        reply: tokio::sync::oneshot::Sender<CommandResult>,
    ) {
        let tab = match tab {
            None => None,
            Some(_) if !super::tab_address::action_takes_tab(action) => {
                let _ = reply.send(CommandResult::error(if DRAKE.action(action).is_ok() {
                    strings::msg_action_takes_no_tab(action)
                } else {
                    strings::msg_action_unknown(action)
                }));
                return;
            }
            Some(id) => match self.addressed_tab(id) {
                Ok(tab) => Some(tab),
                Err(refused) => {
                    let _ = reply.send(CommandResult::error(refused));
                    return;
                }
            },
        };
        let outcome = self.prepare_named_action(window_id, action, character);
        let result = match outcome {
            Err(result) => result,
            Ok(Outcome::Run { hit, .. }) => {
                let done = if let Some(tab) = &tab {
                    self.run_tab_action(action, tab)
                } else if let Some(c) = character {
                    self.run_printable_action(hit.scope, c)
                } else if hit.scope == Catalogue::ROOT {
                    self.run_action(hit)
                } else {
                    self.run_region_action(hit, false)
                };
                if done {
                    CommandResult::Ok
                } else {
                    CommandResult::error(strings::msg_action_not_applicable(action))
                }
            }
            Ok(Outcome::Attempt { .. }) if tab.is_some() => {
                CommandResult::error(strings::msg_action_not_applicable(action))
            }
            Ok(Outcome::Attempt { request, hit, .. }) => {
                let weak = self.downgrade();
                let timeout =
                    glib::timeout_add_local_once(std::time::Duration::from_secs(5), move || {
                        let Some(win) = weak.upgrade() else { return };
                        let pending = win.imp().named_action_reply.borrow_mut().take();
                        if let Some(pending) = pending {
                            win.invalidate_request(pending.request, Interrupt::ContentChanged);
                            let _ = pending
                                .reply
                                .send(CommandResult::error(strings::MSG_ACTION_TIMEOUT));
                        }
                    });
                let action = DRAKE.action_def(hit.action).name;
                *self.imp().named_action_reply.borrow_mut() = Some(NamedActionReply {
                    request,
                    action,
                    reply,
                    timeout,
                });
                self.attempt_action(request, hit);
                return;
            }
            Ok(_) => CommandResult::error(strings::msg_action_not_applicable(action)),
        };
        let _ = reply.send(result);
    }

    // The error is the reply sent back unchanged; boxing it would only add an allocation.
    #[allow(clippy::result_large_err)]
    fn prepare_named_action(
        &self,
        window_id: u32,
        action: &str,
        character: Option<char>,
    ) -> Result<Outcome, CommandResult> {
        let error = |message: String| Err(CommandResult::Error { message });
        let own = self.core().borrow().window_id;
        if window_id != own {
            return error(strings::msg_action_wrong_window(window_id, own));
        }
        let id = match DRAKE.action(action) {
            Ok(id) => id,
            Err(NameError::Unknown) => return error(strings::msg_action_unknown(action)),
            Err(NameError::NotAvailable) => {
                return error(strings::msg_action_not_available(action))
            }
        };
        let kind = DRAKE.action_def(id).kind;
        if matches!(kind, Kind::Alias(_)) {
            return error(strings::msg_action_is_alias(action));
        }
        if !kind.accepts_character(character) {
            return error(strings::msg_action_character(
                action,
                kind == Kind::Printable,
            ));
        }
        let Some((scope, facts)) = self.binding_context() else {
            return error(strings::msg_action_not_offered(action));
        };
        let keymap = self.mode_keymap();
        let permitted = self.permitted_actions();
        let ctx = Context {
            scope,
            facts,
            permitted: &permitted,
            widget: self.focus_widget_class(),
            boundary: self.focus_in_popover(),
        };
        if keymap.eligible(id, &ctx).is_none() {
            return error(if self.popup_open() {
                strings::msg_action_blocked_by_dialog(action)
            } else {
                strings::msg_action_not_offered(action)
            });
        }
        self.cancel_named_action();
        let Ok(mut state) = self.imp().key_state.try_borrow_mut() else {
            return error(strings::MSG_ACTION_INTERRUPTED.into());
        };
        keymap
            .invoke(&mut state, &ctx, id, &mut |h| self.key_availability(h))
            .ok_or_else(|| CommandResult::error(strings::msg_action_not_offered(action)))
    }

    fn finish_named_action(&self, request: RequestId, result: CommandResult) -> bool {
        let pending = {
            let mut slot = self.imp().named_action_reply.borrow_mut();
            if slot.as_ref().is_none_or(|p| p.request != request) {
                return false;
            }
            slot.take()
        };
        if let Some(pending) = pending {
            pending.timeout.remove();
            let _ = pending.reply.send(result);
        }
        true
    }

    fn cancel_named_action(&self) {
        let pending = self.imp().named_action_reply.borrow_mut().take();
        if let Some(pending) = pending {
            pending.timeout.remove();
            self.invalidate_request(pending.request, Interrupt::FocusChanged);
            let _ = pending
                .reply
                .send(CommandResult::error(strings::MSG_ACTION_INTERRUPTED));
        }
    }
}
