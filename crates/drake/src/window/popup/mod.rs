pub mod actions;
pub(crate) mod keys;
pub mod list;
pub mod menu;
pub mod pages;
pub mod stack;

use gtk4::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    Anchored,
    Centred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Variant {
    #[default]
    Plain,
    Secure,
    Wizard,
    Unavailable,
    Pending,
}

pub enum Body {
    List(list::List),
    Stack(stack::Stack),
    Bespoke(gtk4::Widget),
}

pub struct Surface {
    presentation: Presentation,
    variant: Variant,
    title: Option<String>,
    status: Option<String>,
    note: Option<Note>,
    note_lines: Vec<NoteLine>,
    body: Option<Body>,
    actions: actions::Actions,
}

#[derive(Clone)]
pub struct NoteLine(gtk4::Label);

impl Default for NoteLine {
    fn default() -> Self {
        Self::new()
    }
}

impl NoteLine {
    pub fn new() -> Self {
        let label = gtk4::Label::new(None);
        label.add_css_class("drake-surface-note");
        label.set_widget_name("drake-note-line");
        label.set_xalign(0.0);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        crate::window::copy_on_click(&label, |l| Some(l.text().to_string()));
        NoteLine(label)
    }

    pub fn set(&self, note: Option<(NoteSeverity, &str)>) {
        self.0.set_text(note.map_or("", |n| n.1));
        for severity in [NoteSeverity::Info, NoteSeverity::Warn, NoteSeverity::Danger] {
            if note.is_some_and(|n| n.0 == severity) {
                self.0.add_css_class(severity.css_class());
            } else {
                self.0.remove_css_class(severity.css_class());
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Note {
    pub text: String,
    pub severity: NoteSeverity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteSeverity {
    Info,
    Warn,
    Danger,
}

impl NoteSeverity {
    fn css_class(self) -> &'static str {
        match self {
            NoteSeverity::Info => "info",
            NoteSeverity::Warn => "warn",
            NoteSeverity::Danger => "danger",
        }
    }
}

impl Surface {
    pub fn anchored() -> Self {
        Self::new(Presentation::Anchored, None)
    }

    pub fn centred(title: impl Into<String>) -> Self {
        Self::new(Presentation::Centred, Some(title.into()))
    }

    fn new(presentation: Presentation, title: Option<String>) -> Self {
        Surface {
            presentation,
            variant: Variant::Plain,
            title,
            status: None,
            note: None,
            note_lines: Vec::new(),
            body: None,
            actions: actions::Actions::new(),
        }
    }

    #[must_use]
    pub fn variant(mut self, v: Variant) -> Self {
        self.variant = v;
        self
    }

    #[must_use]
    pub fn title(mut self, t: impl Into<String>) -> Self {
        self.title = Some(t.into());
        self
    }

    #[must_use]
    pub fn status(mut self, s: impl Into<String>) -> Self {
        self.status = Some(s.into());
        self
    }

    #[must_use]
    pub fn body(mut self, body: Body) -> Self {
        self.body = Some(body);
        self
    }

    #[must_use]
    pub fn note(mut self, text: impl Into<String>, severity: NoteSeverity) -> Self {
        self.note = Some(Note {
            text: text.into(),
            severity,
        });
        self
    }

    #[must_use]
    pub fn note_line(mut self, line: &NoteLine) -> Self {
        self.note_lines.push(line.clone());
        self
    }

    #[must_use]
    pub fn gate(mut self, gate: &actions::ActionGate) -> Self {
        self.actions.gate_last(gate);
        self
    }

    #[must_use]
    pub fn action(
        mut self,
        role: actions::Role,
        label: impl Into<String>,
        handler: impl Fn() + 'static,
    ) -> Self {
        self.actions.push(
            role,
            label.into(),
            Some(actions::Handler::Then(std::rc::Rc::new(handler))),
        );
        self
    }

    #[must_use]
    pub fn action_check(
        mut self,
        role: actions::Role,
        label: impl Into<String>,
        handler: impl Fn() -> bool + 'static,
    ) -> Self {
        self.actions.push(
            role,
            label.into(),
            Some(actions::Handler::Check(std::rc::Rc::new(handler))),
        );
        self
    }

    #[must_use]
    pub fn action_close(mut self, role: actions::Role, label: impl Into<String>) -> Self {
        self.actions.push(role, label.into(), None);
        self
    }

    #[must_use]
    pub fn default(mut self) -> Self {
        self.actions.mark_default();
        self
    }

    pub fn present(self, parent: &impl IsA<gtk4::Window>) {
        match self.presentation {
            Presentation::Centred => self.present_centred(parent),
            Presentation::Anchored => {
                tracing::warn!("popup: Anchored present() is not implemented");
            }
        }
    }

    fn present_centred(self, parent: &impl IsA<gtk4::Window>) {
        let Some(win) = parent.as_ref().downcast_ref::<crate::window::DrakeWindow>() else {
            tracing::warn!("popup: centred present() outside a Drake window");
            return;
        };
        let Some(layer) = win.popup_layer() else {
            return;
        };
        // Weak: the closed popup's key target outlives it until the next key
        // lookup, and must not keep the widget (or its window) alive meanwhile.
        let prior_focus =
            gtk4::prelude::GtkWindowExt::focus(parent.as_ref()).map(|f| f.downgrade());

        let scrim = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        #[cfg(feature = "test-hooks")]
        crate::window::lifecycle::component("dialog", &scrim);
        scrim.add_css_class("drake-scrim");
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        {
            let swallow = gtk4::GestureClick::new();
            swallow.set_button(0);
            swallow.connect_pressed(|g, _, _, _| {
                g.set_state(gtk4::EventSequenceState::Claimed);
            });
            scrim.add_controller(swallow);
        }

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.add_css_class("drake-surface");
        root.add_css_class("centred");
        root.set_halign(gtk4::Align::Center);
        root.set_valign(gtk4::Align::Center);
        // Width cap: the middle of the 440–520 px design range.
        root.set_size_request(480, -1);

        let close: std::rc::Rc<dyn Fn()> = {
            let layer = layer.downgrade();
            let scrim = scrim.downgrade();
            let panel = root.downgrade();
            let win = win.downgrade();
            std::rc::Rc::new(move || {
                let Some(layer) = layer.upgrade() else { return };
                let Some(panel) = panel.upgrade() else { return };
                if panel.parent().is_none() {
                    return;
                }
                layer.remove_overlay(&panel);
                if let Some(s) = scrim.upgrade().filter(|s| s.parent().is_some()) {
                    layer.remove_overlay(&s);
                }
                if let Some(w) = win.upgrade() {
                    w.popup_closed();
                }
                // A text field gets focus back as it was: GtkText's grab_focus
                // selects all, and the next key would replace the text.
                let prior = prior_focus.as_ref().and_then(glib::WeakRef::upgrade);
                let restored = match &prior {
                    Some(f) => match f.downcast_ref::<gtk4::Text>() {
                        Some(text) => text.grab_focus_without_selecting(),
                        None => f.grab_focus(),
                    },
                    None => false,
                };
                tracing::debug!(prior = ?prior.as_ref().map(|f| f.type_().name()), restored, "popup: centred surface closed");
            })
        };

        if let Some(title) = &self.title {
            let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            header.add_css_class("drake-surface-header");
            let label = gtk4::Label::new(Some(title));
            label.set_xalign(0.0);
            crate::window::copy_on_click(&label, |l| Some(l.text().to_string()));
            header.append(&label);
            let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            header.append(&spacer);
            if self.variant == Variant::Secure {
                let badge = gtk4::Label::new(Some("SECURE"));
                badge.add_css_class("drake-secure-badge");
                header.append(&badge);
            }
            if let Some(status) = &self.status {
                let s = gtk4::Label::new(Some(status));
                s.add_css_class("status");
                header.append(&s);
            }
            root.append(&header);
        }

        let section = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        section.add_css_class("drake-surface-body");
        let mut fields = Vec::new();
        if let Some(body) = &self.body {
            let (w, f) = build_body_with_fields(body);
            section.append(&w);
            fields = f;
        }
        if let Some(note) = &self.note {
            let l = gtk4::Label::new(Some(&note.text));
            l.set_xalign(0.0);
            l.set_wrap(true);
            l.add_css_class("drake-surface-note");
            l.add_css_class(note.severity.css_class());
            crate::window::copy_on_click(&l, |l| Some(l.text().to_string()));
            section.append(&l);
        }
        if !self.note_lines.is_empty() {
            let lines = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            for line in &self.note_lines {
                lines.append(&line.0);
            }
            section.append(&lines);
        }
        if section.first_child().is_some() {
            root.append(&section);
        }

        let mut first_focus: Option<gtk4::Widget> = None;
        if !self.actions.is_empty() {
            let (row, buttons) = build_actions(&self.actions);
            root.append(&row);
            first_focus = wire_actions(&buttons, &close);
        }
        keys::register(
            &root,
            std::rc::Rc::new(CentredKeys {
                default_action: self.actions.default_action().cloned(),
                cancel_action: self.actions.cancel_action().cloned(),
                close: close.clone(),
                panel: root.upcast_ref::<gtk4::Widget>().downgrade(),
            }),
        );

        win.popup_opened();
        layer.add_overlay(&scrim);
        layer.add_overlay(&root);
        // Its own focus scope: Tab wraps and arrows move inside the panel. This
        // is not a binding; the boundary holds even with `focus.next` unbound
        // or moved.
        crate::window::focus::contain_modal_focus(&root);
        match (fields.first(), first_focus) {
            (Some(field), _) => {
                field.grab_focus();
                field.select_region(0, -1);
            }
            (None, Some(w)) => {
                w.grab_focus();
            }
            (None, None) => {
                root.child_focus(gtk4::DirectionType::TabForward);
            }
        }
        tracing::debug!(title = ?self.title, "popup: centred surface opened");
    }
}

#[cfg(feature = "test-hooks")]
pub fn present_demo(parent: &impl IsA<gtk4::Window>) {
    Surface::centred("Everything — the whole popup vocabulary")
        .variant(Variant::Secure)
        .status("demo")
        .body(Body::Bespoke(build_demo_switcher()))
        .note(
            "Can't undo a permanent delete — you were warned.",
            NoteSeverity::Danger,
        )
        .action(actions::Role::Back, "Back", || {
            tracing::info!("popup demo: Back");
        })
        .action(actions::Role::Neutral, "Keep both", || {
            tracing::info!("popup demo: Keep both");
        })
        .action(actions::Role::Cancel, "Cancel", || {
            tracing::info!("popup demo: Cancel");
        })
        .action(actions::Role::Destructive, "Delete", || {
            tracing::info!("popup demo: Delete");
        })
        .present(parent);
}

#[cfg(feature = "test-hooks")]
fn build_demo_switcher() -> gtk4::Widget {
    use gtk4::prelude::*;

    let form = build_body(&Body::Stack(demo_stack()));
    let menu = build_body(&Body::List(demo_menu()));
    let picker = build_body(&Body::List(demo_picker()));

    let slot = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    slot.set_child_visible(true);
    slot.append(&form);

    let tabs = gtk4::Box::new(gtk4::Orientation::Horizontal, 18);
    tabs.add_css_class("drake-tabs");
    tabs.set_halign(gtk4::Align::Start);
    let mut group: Option<gtk4::ToggleButton> = None;
    let labels = ["Form", "Menu", "Picker"];
    let bodies = [form.clone(), menu.clone(), picker.clone()];
    for (i, label) in labels.iter().enumerate() {
        let t = gtk4::ToggleButton::with_label(label);
        t.add_css_class("drake-tab");
        t.set_focusable(false);
        let first = group.is_none();
        if let Some(g) = &group {
            t.set_group(Some(g));
        } else {
            group = Some(t.clone());
            t.set_active(true);
        }
        if first {
            t.add_css_class("selected");
        }
        let slot = slot.clone();
        let bodies = bodies.clone();
        t.connect_toggled(move |b| {
            if b.is_active() {
                b.add_css_class("selected");
                while let Some(c) = slot.first_child() {
                    slot.remove(&c);
                }
                slot.append(&bodies[i]);
            } else {
                b.remove_css_class("selected");
            }
        });
        tabs.append(&t);
    }

    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    col.append(&tabs);
    col.append(&hairline());
    col.append(&slot);
    col.upcast()
}

#[cfg(feature = "test-hooks")]
fn demo_stack() -> stack::Stack {
    stack::Stack::new()
        .prose(
            "render-final.png, interview-take-3.flac and spec-draft.pdf \
             leave the disk now — they don't go to Trash.",
        )
        .rule()
        .field("Name", "assets-2026-09")
        .slot(stack::Slot::Field {
            label: "Archive".into(),
            value: "assets".into(),
            placeholder: Some("stem".into()),
            suffix: Some(".tar.zst".into()),
            bind: None,
        })
        .slot(stack::Slot::Choice {
            label: "Format".into(),
            value: "tar.zst".into(),
            options: vec!["zip".into(), "tar.gz".into(), "tar.zst".into(), "7z".into()],
        })
        .rule()
        .key_value("Kind", "PNG image")
        .slot(stack::Slot::key_value_mono("Permissions", "rw-r--r--"))
}

#[cfg(feature = "test-hooks")]
fn demo_menu() -> list::List {
    use list::{List, Row, RowState};
    List::menu()
        .row(
            Row::new("open", "Open")
                .icon("document-open-symbolic")
                .accel("Enter"),
        )
        .row(
            Row::new("open-with", "Open with")
                .icon("application-x-executable-symbolic")
                .submenu(),
        )
        .row(
            Row::new("cursor", "Cursor / hover state")
                .state(RowState::Cursor)
                .meta("here"),
        )
        .rule()
        .row(
            Row::new("copy", "Copy")
                .icon("edit-copy-symbolic")
                .accel("Ctrl+C"),
        )
        .row(
            Row::new("paste", "Paste")
                .icon("edit-paste-symbolic")
                .accel("Ctrl+V")
                .state(RowState::Disabled)
                .meta("clipboard empty"),
        )
        .rule()
        .row(
            Row::new("delete", "Delete permanently")
                .icon("user-trash-symbolic")
                .state(RowState::Danger)
                .accel("Shift+Del"),
        )
}

#[cfg(feature = "test-hooks")]
fn demo_picker() -> list::List {
    use list::{List, Row};
    List::picker("type to filter…")
        .row(
            Row::new("win", "src/window/")
                .icon("folder-symbolic")
                .meta("20 items"),
        )
        .row(
            Row::new("views", "src/window/views/")
                .icon("folder-symbolic")
                .meta("7 items"),
        )
        .row(
            Row::new("mod", "src/window/mod.rs")
                .icon("text-x-generic-symbolic")
                .meta("4,821 lines"),
        )
        .row(
            Row::new("sidebar", "src/window/sidebar.rs")
                .icon("text-x-generic-symbolic")
                .meta("312 lines"),
        )
        .row(
            Row::new("preview", "src/window/preview/mod.rs")
                .icon("text-x-generic-symbolic")
                .meta("861 lines"),
        )
        .row(
            Row::new("popup", "src/window/popup/mod.rs")
                .icon("text-x-generic-symbolic")
                .meta("532 lines"),
        )
        .row(
            Row::new("list", "src/window/popup/list.rs")
                .icon("text-x-generic-symbolic")
                .meta("400 lines"),
        )
        .row(
            Row::new("stack", "src/window/popup/stack.rs")
                .icon("text-x-generic-symbolic")
                .meta("300 lines"),
        )
        .row(
            Row::new("actions", "src/window/popup/actions.rs")
                .icon("text-x-generic-symbolic")
                .meta("250 lines"),
        )
        .row(
            Row::new("effect", "src/core/effect.rs")
                .icon("text-x-generic-symbolic")
                .meta("600 lines"),
        )
        .row(
            Row::new("fuzzy", "src/core/fuzzy.rs")
                .icon("text-x-generic-symbolic")
                .meta("120 lines"),
        )
}

fn hairline() -> gtk4::Widget {
    let r = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    r.add_css_class("drake-surface-rule");
    r.set_size_request(-1, 1);
    r.upcast()
}

#[cfg(feature = "test-hooks")]
fn build_body(body: &Body) -> gtk4::Widget {
    build_body_with_fields(body).0
}

fn build_body_with_fields(body: &Body) -> (gtk4::Widget, Vec<gtk4::Entry>) {
    match body {
        Body::Stack(s) => stack::build_with_fields(s),
        Body::List(l) => (list::build(l), Vec::new()),
        Body::Bespoke(w) => (w.clone(), Vec::new()),
    }
}

struct ActionButton {
    action: actions::Action,
    is_default: bool,
    button: gtk4::Button,
    enter_chip: gtk4::Label,
}

fn build_actions(actions: &actions::Actions) -> (gtk4::Widget, Vec<ActionButton>) {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    row.add_css_class("drake-actions");
    let mut buttons = Vec::new();
    let ordered = actions.ordered();
    let split_at = ordered.iter().position(|(a, _)| !a.role.is_left_cluster());
    for (i, (action, is_primary)) in ordered.iter().enumerate() {
        if Some(i) == split_at {
            let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            row.append(&spacer);
        }
        let btn = gtk4::Button::new();
        // Only genuinely-flat roles get `.flat` (Adwaita makes it transparent —
        // adding it to a filled primary/destructive washes the fill out). Filled
        // roles rely on their own role class for paint.
        if matches!(action.role, actions::Role::Cancel) {
            btn.add_css_class("flat");
        }
        btn.add_css_class(action.role.css_class());
        let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let l = gtk4::Label::new(Some(&action.label));
        inner.append(&l);
        let enter_chip = gtk4::Label::new(Some("Enter"));
        enter_chip.add_css_class("drake-hint");
        enter_chip.set_visible(action.role.hint(*is_primary) == Some("Enter"));
        inner.append(&enter_chip);
        if let Some(hint) = action.role.hint(*is_primary).filter(|h| *h != "Enter") {
            let h = gtk4::Label::new(Some(hint));
            h.add_css_class("drake-hint");
            inner.append(&h);
        }
        btn.set_child(Some(&inner));
        if let Some(gate) = &action.gate {
            gate.attach(&btn);
        }
        row.append(&btn);
        buttons.push(ActionButton {
            action: (*action).clone(),
            is_default: *is_primary,
            button: btn,
            enter_chip,
        });
    }
    (row.upcast(), buttons)
}

fn choose(action: &actions::Action, close: &std::rc::Rc<dyn Fn()>) {
    if !action.is_on() {
        tracing::debug!(label = %action.label, "popup: action is switched off, staying open");
        return;
    }
    tracing::debug!(role = ?action.role, label = %action.label, "popup: action chosen");
    match &action.handler {
        None => close(),
        Some(actions::Handler::Then(h)) => {
            close();
            h();
        }
        Some(actions::Handler::Check(h)) => {
            if h() {
                close();
            } else {
                tracing::debug!(label = %action.label, "popup: action rejected the input, staying open");
            }
        }
    }
}

fn wire_actions(buttons: &[ActionButton], close: &std::rc::Rc<dyn Fn()>) -> Option<gtk4::Widget> {
    let chips: std::rc::Rc<Vec<(gtk4::Label, bool)>> = std::rc::Rc::new(
        buttons
            .iter()
            .map(|b| (b.enter_chip.clone(), b.is_default))
            .collect(),
    );
    let mut default_btn = None;
    for (i, b) in buttons.iter().enumerate() {
        let action = b.action.clone();
        let close = close.clone();
        b.button.connect_clicked(move |_| choose(&action, &close));
        if b.is_default {
            default_btn = Some(b.button.clone().upcast::<gtk4::Widget>());
        }
        let focus = gtk4::EventControllerFocus::new();
        let on_enter = chips.clone();
        focus.connect_enter(move |_| {
            for (j, (chip, _)) in on_enter.iter().enumerate() {
                chip.set_visible(j == i);
            }
            tracing::debug!(button = i, "popup: Enter targets the focused button");
        });
        let on_leave = chips.clone();
        focus.connect_leave(move |_| {
            for (chip, is_default) in on_leave.iter() {
                chip.set_visible(*is_default);
            }
        });
        b.button.add_controller(focus);
    }
    default_btn
}

struct CentredKeys {
    default_action: Option<actions::Action>,
    cancel_action: Option<actions::Action>,
    close: std::rc::Rc<dyn Fn()>,
    panel: gtk4::glib::WeakRef<gtk4::Widget>,
}

impl keys::KeyTarget for CentredKeys {
    fn run(&self, action: &str) -> Option<bool> {
        match action {
            // binding: confirm (popup, popup.field, popup.link.target) — run the default action, if the popup has one
            "confirm" => {
                if let Some(a) = &self.default_action {
                    choose(a, &self.close);
                }
            }
            // binding: cancel (popup, popup.field, popup.link.target) — the Cancel action, or just close
            "cancel" => match &self.cancel_action {
                Some(a) => choose(a, &self.close),
                None => (self.close)(),
            },
            // binding: confirm.control (popup) — activate the focused button
            "confirm.control" => {
                let focus = self
                    .panel
                    .upgrade()
                    .and_then(|p| p.root())
                    .and_then(|r| r.focus());
                return Some(focus.is_some_and(|f| f.activate()));
            }
            // binding: focus.next / focus.previous (popup) — wrap inside the panel
            "focus.next" | "focus.previous" => {
                if let Some(panel) = self.panel.upgrade() {
                    crate::window::focus::step_focus_within(&panel, action == "focus.previous");
                }
            }
            _ => return None,
        }
        Some(true)
    }
}
