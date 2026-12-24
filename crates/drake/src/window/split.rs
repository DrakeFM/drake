//! The split view: the primary pane on the left and the optional secondary
//! pane on the right, which of them is focused, and tabs moving between
//! them.
//!
//! The pane model ([`Panes`]) changes first and the widgets follow it in one
//! pass ([`DrakeWindow::reshape`]): every notebook is brought to its pane's
//! tabs and active tab, and the window's shared parts to the focused pane.

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use std::path::PathBuf;
use std::rc::Rc;

use super::pane::{Pane, PaneRole, Panes, Place, Tab};
use super::{strings, DrakeWindow};
use crate::core::window_core::TabView;

/// Where keyboard focus goes once the panes are rearranged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusAfter {
    /// It stays where it was; focus in a pane that went away lands in the
    /// primary's file list.
    Keep,
    /// It lands in this pane's file list.
    Pane(PaneRole),
}

/// How [`DrakeWindow::show_secondary_with`] showed the secondary.
pub(super) enum SecondaryShown {
    /// It stays hidden: moving its tabs back would leave the primary empty.
    Refused,
    /// The tabs whose home it is came back with it.
    Returned,
    /// No tab waited for it; it opened with this new tab.
    Fresh(Rc<Tab>),
}

/// The region name of each pane, as the focus ring and the region-focus
/// state report it.
pub(super) fn region_name(role: PaneRole) -> &'static str {
    match role {
        PaneRole::Primary => "file-view",
        PaneRole::Secondary => "file-view-secondary",
    }
}

/// The ids of the tabs whose pages `pane`'s notebook holds, in its order;
/// `null` for a page no tab owns. The Wayland suites compare it with the
/// model.
#[cfg(feature = "test-hooks")]
fn page_tabs(pane: &Rc<Pane>, all: &[Rc<Tab>]) -> Vec<Option<u64>> {
    let Some(notebook) = pane.notebook.borrow().clone() else {
        return Vec::new();
    };
    (0..notebook.n_pages())
        .map(|i| {
            notebook
                .nth_page(Some(i))
                .and_then(|child| page_owner(&child, all))
        })
        .collect()
}

/// The id of the tab whose page `pane`'s notebook shows.
#[cfg(feature = "test-hooks")]
fn current_page_tab(pane: &Rc<Pane>, all: &[Rc<Tab>]) -> Option<u64> {
    let notebook = pane.notebook.borrow().clone()?;
    let child = notebook.nth_page(notebook.current_page())?;
    page_owner(&child, all)
}

/// Each page's strip entry as the notebook holds it: whose tab it is,
/// whether the notebook's label for the page is that tab's own entry,
/// whether the entry is visible and mapped, and its text.
#[cfg(feature = "test-hooks")]
fn page_labels(pane: &Rc<Pane>, all: &[Rc<Tab>]) -> Vec<serde_json::Value> {
    let Some(notebook) = pane.notebook.borrow().clone() else {
        return Vec::new();
    };
    (0..notebook.n_pages())
        .filter_map(|i| notebook.nth_page(Some(i)))
        .map(|child| {
            let tab = all.iter().find(|t| t.page.borrow().as_ref() == Some(&child));
            let label = notebook.tab_label(&child);
            let own = tab.is_some_and(|t| t.strip_entry.borrow().as_ref() == label.as_ref());
            serde_json::json!({
                "tab": tab.map(|t| t.id.raw()),
                "own": own,
                "visible": label.as_ref().is_some_and(gtk4::prelude::WidgetExt::is_visible),
                "mapped": label.as_ref().is_some_and(gtk4::prelude::WidgetExt::is_mapped),
                "text": tab.and_then(|t| t.strip_label.borrow().as_ref().map(|l| l.text().to_string())),
                "title": tab.map(|t| super::tabs::tab_title(&t.dir_model.current_path())),
                "label_width": tab.and_then(|t| t.strip_label.borrow().as_ref().map(gtk4::prelude::WidgetExt::width)),
                "two_chars_px": tab.and_then(|t| t.strip_label.borrow().as_ref().map(|l| {
                    let two: String = l.text().chars().take(2).chain(std::iter::once('…')).collect();
                    l.create_pango_layout(Some(&two)).pixel_size().0
                })),
                "close_visible": tab.and_then(|t| t.strip_entry.borrow().as_ref().and_then(gtk4::prelude::WidgetExt::last_child).map(|c| c.is_visible())),
                "tab_widget": label.as_ref().and_then(gtk4::prelude::WidgetExt::parent).map(|w| serde_json::json!({
                    "css": w.css_name().to_string(),
                    "child_visible": w.is_child_visible(),
                    "mapped": w.is_mapped(),
                    "classes": w.css_classes().iter().map(ToString::to_string).collect::<Vec<_>>(),
                    "bounds": w.compute_bounds(&notebook).map(|b| [b.x(), b.y(), b.width(), b.height()]),
                    "opacity": w.opacity(),
                    "texts": super::tabs::drawn_texts(&w),
                })),
            })
        })
        .collect()
}

#[cfg(feature = "test-hooks")]
fn page_owner(child: &gtk4::Widget, all: &[Rc<Tab>]) -> Option<u64> {
    all.iter()
        .find(|t| t.page.borrow().as_ref() == Some(child))
        .map(|t| t.id.raw())
}

/// Logs a warning when `pane`'s strip, shown, still does not lay out and
/// draw an entry for every tab in view 30 frames from now. A strip that has just
/// appeared or changed takes a few frames to lay its entries out.
fn check_strip_drawn_later(pane: &Rc<Pane>, why: &'static str) {
    const FRAMES: u32 = 30;
    let Some(notebook) = pane.notebook.borrow().clone() else {
        return;
    };
    let weak = Rc::downgrade(pane);
    let frames = std::cell::Cell::new(0);
    notebook.add_tick_callback(move |notebook, _| {
        frames.set(frames.get() + 1);
        let Some(pane) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        // A tab drag still running hides its tab in the strip it came from.
        if super::tabs::tab_drag_running() || !notebook.shows_tabs() || !notebook.is_mapped() {
            return glib::ControlFlow::Break;
        }
        // A strip with more tabs than fit scrolls: GTK hides the tabs
        // scrolled out of view, and only the tabs it shows are checked.
        let in_view: Vec<Rc<Tab>> = pane
            .tabs()
            .into_iter()
            .filter(|t| {
                t.strip_entry
                    .borrow()
                    .as_ref()
                    .and_then(gtk4::prelude::WidgetExt::parent)
                    .is_none_or(|tab| tab.is_child_visible())
            })
            .collect();
        let unlaid: Vec<u64> = in_view
            .iter()
            .filter(|t| {
                t.strip_entry
                    .borrow()
                    .as_ref()
                    .is_none_or(|e| !e.is_mapped() || e.width() <= 0)
            })
            .map(|t| t.id.raw())
            .collect();
        let drawn = super::tabs::strip_drawn_labels(notebook);
        if unlaid.is_empty() && drawn.is_none_or(|d| d == in_view.len()) {
            return glib::ControlFlow::Break;
        }
        if frames.get() < FRAMES {
            return glib::ControlFlow::Continue;
        }
        tracing::warn!(
            why,
            pane = ?pane.role,
            ?unlaid,
            ?drawn,
            in_view = in_view.len(),
            tabs = pane.len(),
            "pane: strip does not show every tab"
        );
        #[cfg(feature = "test-hooks")]
        STRIP_WARNINGS.with(|w| w.set(w.get() + 1));
        glib::ControlFlow::Break
    });
}

#[cfg(feature = "test-hooks")]
thread_local! {
    /// The layout as each painted frame showed it, newest last: whether the
    /// sidebar shows and how wide it is, and each pane's width.
    static LAYOUT_FRAMES: std::cell::RefCell<std::collections::VecDeque<serde_json::Value>> =
        std::cell::RefCell::default();
    /// How often "pane: strip does not show every tab" was logged.
    static STRIP_WARNINGS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Frames recorded so far, the first one counted as 1.
    static LAYOUT_FRAME_COUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The notebook that holds `page`, if any.
fn owning_notebook(page: &gtk4::Widget) -> Option<gtk4::Notebook> {
    std::iter::successors(page.parent(), gtk4::Widget::parent)
        .find_map(|w| w.downcast::<gtk4::Notebook>().ok())
}

/// Closes every popup anchored inside `root` as `Escape` would.
fn close_popups_in(root: &gtk4::Widget) {
    let mut stack = vec![root.clone()];
    let mut seen = 0_u32;
    while let Some(w) = stack.pop() {
        seen += 1;
        if seen > 50_000 {
            break;
        }
        if let Some(popover) = w.downcast_ref::<gtk4::Popover>() {
            if popover.is_visible() {
                tracing::debug!("pane: popup of a hiding pane closes");
                popover.popdown();
            }
            continue;
        }
        stack.extend(std::iter::successors(
            w.first_child(),
            gtk4::Widget::next_sibling,
        ));
    }
}

impl DrakeWindow {
    /// The two panes side by side in one horizontal paned, under the jobs
    /// overlay; returns the overlay.
    pub(super) fn build_panes(&self, jobs_overlay: &gtk4::Box) -> gtk4::Overlay {
        let primary = self.imp().pane();
        let probe = self.build_notebook(&primary);
        let first = self.imp().tab();
        self.add_tab_page(&first, None);
        self.setup_list_actions();
        let primary_root = self.setup_pane_region(&probe, PaneRole::Primary);

        let slot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        slot.set_hexpand(true);
        slot.set_vexpand(true);
        let secondary_root = self.setup_pane_region(&slot, PaneRole::Secondary);
        secondary_root.set_visible(false);

        let split = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        split.add_css_class("pane-split");
        split.set_focusable(false);
        split.set_wide_handle(true);
        split.set_hexpand(true);
        split.set_vexpand(true);
        split.set_start_child(Some(&primary_root));
        split.set_end_child(Some(&secondary_root));
        split.set_resize_start_child(true);
        split.set_resize_end_child(true);
        split.set_shrink_start_child(false);
        split.set_shrink_end_child(false);
        self.watch_pane_divider(&split);
        self.watch_pane_divider_position(&split);
        self.watch_tab_drags();
        #[cfg(feature = "test-hooks")]
        {
            let win = self.downgrade();
            split.connect_map(move |split| {
                let Some(clock) = split.frame_clock() else {
                    return;
                };
                let win = win.clone();
                clock.connect_after_paint(move |_| {
                    if let Some(win) = win.upgrade() {
                        win.record_layout_frame();
                    }
                });
            });
        }

        let host = gtk4::Overlay::new();
        host.set_child(Some(&split));
        host.add_overlay(jobs_overlay);

        *self.imp().pane_split.borrow_mut() = Some(split);
        *self.imp().primary_root.borrow_mut() = Some(primary_root);
        *self.imp().secondary_root.borrow_mut() = Some(secondary_root);
        *self.imp().secondary_slot.borrow_mut() = Some(slot);
        self.mark_focused_pane();
        host
    }

    /// One pane's region: its border and ring around `child`, the shared
    /// `file-view` binding scope, the focused-pane tracking, and the drop
    /// of a tab dragged from the other pane onto its list.
    fn setup_pane_region(&self, child: &impl IsA<gtk4::Widget>, role: PaneRole) -> gtk4::Overlay {
        let name = region_name(role);
        let (overlay, ring) = super::focus::ring_wrap(child);
        super::focus::mark_region(&overlay, name);
        self.register_binding_scope(&overlay, "file-view");
        {
            let press = gtk4::GestureClick::new();
            press.set_button(0);
            press.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let win = self.downgrade();
            let root = overlay.downgrade();
            press.connect_pressed(move |_, _, _, _| {
                let (Some(win), Some(root)) = (win.upgrade(), root.upgrade()) else {
                    return;
                };
                win.set_focused_pane(role, "click");
                let focus = gtk4::prelude::GtkWindowExt::focus(&win);
                if !focus.is_some_and(|f| f.is_ancestor(&root)) {
                    tracing::debug!(pane = ?role, "file view: click takes focus back");
                    win.grab_active_view_focus();
                }
            });
            overlay.add_controller(press);
        }
        {
            let focus = gtk4::EventControllerFocus::new();
            let win = self.downgrade();
            focus.connect_enter(move |_| {
                if let Some(win) = win.upgrade() {
                    win.set_focused_pane(role, "keyboard focus entered");
                }
            });
            overlay.add_controller(focus);
        }
        {
            let drop = gtk4::DropTarget::new(
                gtk4::NotebookPage::static_type(),
                gtk4::gdk::DragAction::MOVE,
            );
            let win = self.downgrade();
            drop.connect_drop(move |target, value, x, y| {
                let Some(win) = win.upgrade() else {
                    return false;
                };
                let Ok(page) = value.get::<gtk4::NotebookPage>() else {
                    tracing::debug!(pane = ?role, x, y, "tab drag: drop on the list without a page");
                    return false;
                };
                let child = page.child();
                let tab = win
                    .imp()
                    .panes
                    .borrow()
                    .all_tabs()
                    .into_iter()
                    .find(|t| t.page.borrow().as_ref() == Some(&child));
                tracing::debug!(pane = ?role, x, y, tab = tab.as_ref().map(|t| t.id.raw()), "tab drag: drop on the pane's list");
                if let Some(tab) = tab {
                    let win = win.downgrade();
                    let tab_ref = super::tabs::TabRef::of(&tab);
                    super::tabs::after_tab_drag(target, move || {
                        if let (Some(win), Some(tab)) = (win.upgrade(), tab_ref.open()) {
                            tracing::debug!(tab = tab.id.raw(), to = ?role, "tab drag: queued list drop runs");
                            win.move_tab_to(&tab, role, Place::End);
                        }
                    });
                }
                true
            });
            overlay.add_controller(drop);
        }
        {
            let win = self.downgrade();
            let wants = self.downgrade();
            let node = super::focus::RegionNode::new(
                name,
                overlay.clone().upcast(),
                ring,
                false,
                Box::new(move || win.upgrade().is_some_and(|w| w.focus_pane(role))),
                Box::new(move || {
                    wants
                        .upgrade()
                        .is_some_and(|w| w.imp().panes.borrow().get(role).is_some())
                }),
            );
            self.imp().regions.borrow_mut().push(node);
        }
        overlay
    }

    /// A pane's width changed: its shown list fits its columns or its
    /// thumbnails to the new width.
    pub(super) fn on_pane_width(&self, pane: &Rc<Pane>) {
        let width = pane
            .strip_probe
            .borrow()
            .as_ref()
            .map_or(0, super::width_probe::WidthProbe::last_width);
        if width <= 0 || !self.imp().panes.borrow().is_split() {
            return;
        }
        let tab = pane.active();
        self.with_tab(&tab, || {
            if tab.current_view.get() == super::ViewKind::Thumb {
                if let Some(view) = tab.thumbnail_view.borrow().as_ref() {
                    view.prepare_width(width);
                }
            }
            self.refit_detail();
        });
    }

    /// Whether `pane` is the focused pane.
    pub(crate) fn is_focused_pane(&self, pane: &Rc<Pane>) -> bool {
        Rc::ptr_eq(&self.imp().pane(), pane)
    }

    /// Makes the pane of `role` the focused pane: the accent line, the
    /// header, the sidebar and the crumbs follow it.
    pub(crate) fn set_focused_pane(&self, role: PaneRole, why: &'static str) {
        if self.imp().reshaping.get() {
            return;
        }
        if !self.imp().panes.borrow_mut().set_focused(role) {
            return;
        }
        tracing::debug!(pane = ?role, why, "pane: focused");
        self.mark_focused_pane();
        let tab = self.imp().shown_tab();
        self.core().borrow_mut().activate_tab(tab.id.raw());
        self.sync_window_parts();
    }

    /// Makes the pane of `role` the focused pane and puts keyboard focus in
    /// its file list.
    pub(crate) fn focus_pane(&self, role: PaneRole) -> bool {
        let Some(pane) = self.imp().panes.borrow().get(role) else {
            return false;
        };
        self.set_focused_pane(role, "focus_pane");
        self.with_tab(&pane.active(), || self.grab_active_view_focus())
    }

    /// The focused pane's strip carries the accent line.
    pub(super) fn mark_focused_pane(&self) {
        let panes = self.imp().panes.borrow();
        let focused = panes.focused();
        for pane in panes.all() {
            if let Some(nb) = pane.notebook.borrow().as_ref() {
                if Rc::ptr_eq(&pane, &focused) {
                    nb.add_css_class("focused-pane");
                } else {
                    nb.remove_css_class("focused-pane");
                }
            }
        }
    }

    /// The region name of the focused pane.
    pub(super) fn focused_pane_name(&self) -> &'static str {
        let role = self.imp().panes.borrow().focused_role();
        region_name(role)
    }

    /// The region node of the focused pane.
    pub(super) fn focused_pane_region(&self) -> Option<Rc<super::focus::RegionNode>> {
        let name = self.focused_pane_name();
        self.imp()
            .regions
            .borrow()
            .iter()
            .find(|r| r.name() == name)
            .cloned()
    }

    fn focus_inside(&self, root: Option<&gtk4::Overlay>) -> bool {
        let Some(root) = root else {
            return false;
        };
        gtk4::prelude::GtkWindowExt::focus(self)
            .is_some_and(|f| f.is_ancestor(root) || f == *root.upcast_ref::<gtk4::Widget>())
    }

    /// Changes the pane model with `change` and brings every widget along:
    /// the notebooks show their pane's tabs, the secondary shows while the
    /// window is split, the shared parts follow the focused pane and focus
    /// goes where `focus` says. False, and nothing changes, when `change`
    /// changed nothing.
    pub(super) fn reshape(
        &self,
        change: impl FnOnce(&mut Panes) -> bool,
        focus: FocusAfter,
    ) -> bool {
        let imp = self.imp();
        let before: Vec<(PaneRole, Rc<Tab>)> = imp
            .panes
            .borrow()
            .all()
            .iter()
            .map(|p| (p.role, p.active()))
            .collect();
        let was_split = imp.panes.borrow().is_split();
        let focus_was_secondary = self.focus_inside(imp.secondary_root.borrow().as_ref());
        if !change(&mut imp.panes.borrow_mut()) {
            return false;
        }
        let split = imp.panes.borrow().is_split();
        if was_split && !split {
            if let Some(root) = imp.secondary_root.borrow().clone() {
                close_popups_in(root.upcast_ref());
            }
        }
        let after: Vec<(PaneRole, Rc<Tab>)> = imp
            .panes
            .borrow()
            .all()
            .iter()
            .map(|p| (p.role, p.active()))
            .collect();
        for (_, tab) in &before {
            if tab.open.get() && !after.iter().any(|(_, t)| Rc::ptr_eq(t, tab)) {
                self.leave_shown_tab(tab);
            }
        }
        imp.reshaping.set(true);
        self.apply_panes();
        imp.reshaping.set(false);
        self.mark_focused_pane();
        let shown = imp.shown_tab();
        self.core().borrow_mut().activate_tab(shown.id.raw());
        self.sync_window_parts();
        for (role, tab) in &after {
            let unchanged = before.iter().any(|(r, t)| r == role && Rc::ptr_eq(t, tab));
            if !unchanged {
                self.with_tab(tab, || {
                    self.refit_detail();
                    if let Some(view) = tab.detail_view.borrow().as_ref() {
                        view.request_visible_metadata();
                    }
                });
            }
        }
        if let Some(btn) = imp.split_btn.borrow().as_ref() {
            if split {
                btn.add_css_class("active");
            } else {
                btn.remove_css_class("active");
            }
        }
        if was_split != split {
            self.schedule_sidebar_after_split();
            self.schedule_fold_decision();
        }
        let lost = gtk4::prelude::GtkWindowExt::focus(self).is_none_or(|f| !f.is_mapped());
        match focus {
            FocusAfter::Pane(role) => {
                self.focus_pane(role);
            }
            FocusAfter::Keep if (focus_was_secondary && !split) || lost => {
                let role = imp.panes.borrow().focused_role();
                self.focus_pane(role);
            }
            FocusAfter::Keep => {}
        }
        tracing::debug!(
            split,
            focused = ?imp.panes.borrow().focused_role(),
            primary = imp.panes.borrow().primary().len(),
            secondary = imp.panes.borrow().secondary().map_or(0, |p| p.len()),
            "pane: rearranged"
        );
        self.check_panes_match("reshape");
        true
    }

    /// Logs a warning for every pane whose notebook disagrees with the
    /// model: other pages or another order than its tabs, or another page
    /// shown than its active tab. A tab drag passes through such states for
    /// a moment; one that is still there after the drag is a fault.
    pub(super) fn check_panes_match(&self, why: &'static str) {
        let panes = self.imp().panes.borrow();
        let all = panes.all_tabs();
        let owner = |child: &gtk4::Widget| -> Option<u64> {
            all.iter()
                .find(|t| t.page.borrow().as_ref() == Some(child))
                .map(|t| t.id.raw())
        };
        for pane in panes.all() {
            let Some(notebook) = pane.notebook.borrow().clone() else {
                continue;
            };
            let pages: Vec<Option<u64>> = (0..notebook.n_pages())
                .map(|i| notebook.nth_page(Some(i)).and_then(|c| owner(&c)))
                .collect();
            let model: Vec<Option<u64>> = pane.tab_ids().into_iter().map(Some).collect();
            let shown = notebook
                .nth_page(notebook.current_page())
                .and_then(|c| owner(&c));
            let active = pane.active().id.raw();
            if pages != model || shown != Some(active) {
                tracing::warn!(
                    why,
                    pane = ?pane.role,
                    ?model,
                    ?pages,
                    active,
                    ?shown,
                    "pane: notebook and model disagree"
                );
            }
            check_strip_drawn_later(&pane, why);
        }
        // A notebook of a hidden secondary that still holds pages.
        if panes.secondary().is_none() {
            if let Some(root) = self.imp().secondary_slot.borrow().as_ref() {
                let mut stack: Vec<gtk4::Widget> = vec![root.clone().upcast()];
                while let Some(w) = stack.pop() {
                    if let Some(nb) = w.downcast_ref::<gtk4::Notebook>() {
                        if nb.n_pages() > 0 {
                            tracing::warn!(
                                why,
                                pages = nb.n_pages(),
                                "pane: hidden secondary's notebook holds pages"
                            );
                        }
                        continue;
                    }
                    stack.extend(std::iter::successors(
                        w.first_child(),
                        gtk4::Widget::next_sibling,
                    ));
                }
            }
        }
    }

    /// [`Self::check_panes_match`] once the main loop is idle, so a change
    /// that settles in a following idle is checked after it.
    pub(super) fn check_panes_match_later(&self, why: &'static str) {
        let win = self.downgrade();
        glib::idle_add_local_full(glib::Priority::LOW, move || {
            if let Some(win) = win.upgrade() {
                win.check_panes_match(why);
            }
            glib::ControlFlow::Break
        });
    }

    /// The widgets follow the pane model: each notebook holds its pane's
    /// pages in order and shows its active tab; the secondary's notebook
    /// sits in its slot while the window is split.
    fn apply_panes(&self) {
        let imp = self.imp();
        let (primary, secondary) = {
            let panes = imp.panes.borrow();
            (panes.primary(), panes.secondary())
        };
        let slot = imp.secondary_slot.borrow().clone();
        if let (Some(secondary), Some(slot)) = (&secondary, &slot) {
            if secondary.notebook.borrow().is_none() {
                let probe = self.build_notebook(secondary);
                slot.append(&probe);
            }
        }
        self.sync_pages(&primary);
        if let Some(secondary) = &secondary {
            self.sync_pages(secondary);
        }
        if let Some(slot) = &slot {
            let keep: Option<gtk4::Widget> = secondary
                .as_ref()
                .and_then(|p| p.strip_probe.borrow().clone())
                .map(Into::into);
            let stale: Vec<gtk4::Widget> =
                std::iter::successors(slot.first_child(), gtk4::Widget::next_sibling)
                    .filter(|w| Some(w) != keep.as_ref())
                    .collect();
            for w in stale {
                slot.remove(&w);
            }
        }
        let shown_before = imp
            .secondary_root
            .borrow()
            .as_ref()
            .is_some_and(gtk4::prelude::WidgetExt::is_visible);
        if let Some(root) = imp.secondary_root.borrow().as_ref() {
            root.set_visible(secondary.is_some());
        }
        if secondary.is_some() && !shown_before {
            // The divider takes its place before the secondary's first
            // allocation, measured on the split view as it is now (the
            // primary alone, at the full width), so the secondary does not
            // start narrow; once laid out the ratio is applied again.
            self.apply_split_ratio("secondary shown");
            self.apply_split_ratio_after_layout();
        }
    }

    /// Brings `pane`'s notebook to the pane's tabs, in order, showing its
    /// active tab. A page still in the other notebook leaves it first.
    pub(super) fn sync_pages(&self, pane: &Rc<Pane>) {
        let Some(notebook) = pane.notebook.borrow().clone() else {
            return;
        };
        let tabs = pane.tabs();
        for i in (0..notebook.n_pages()).rev() {
            let Some(child) = notebook.nth_page(Some(i)) else {
                continue;
            };
            if !tabs
                .iter()
                .any(|t| t.page.borrow().as_ref() == Some(&child))
            {
                notebook.remove_page(Some(i));
            }
        }
        for (i, tab) in tabs.iter().enumerate() {
            if tab.page.borrow().is_none() {
                self.build_tab_page(tab);
            }
            let (Some(page), Some(label)) =
                (tab.page.borrow().clone(), tab.strip_entry.borrow().clone())
            else {
                continue;
            };
            let at = u32::try_from(i).ok();
            match notebook.page_num(&page) {
                Some(n) if Some(n) == at => {}
                Some(_) => notebook.reorder_child(&page, at),
                None => {
                    if let Some(old) = owning_notebook(&page) {
                        if let Some(n) = old.page_num(&page) {
                            old.remove_page(Some(n));
                        }
                    }
                    notebook.insert_page(&page, Some(&label), at);
                    notebook.set_tab_reorderable(&page, true);
                    notebook.page(&page).set_tab_expand(true);
                }
            }
        }
        super::tabs::sync_detachable(pane);
        notebook.set_current_page(u32::try_from(pane.active_index()).ok());
        self.sync_strip(pane);
    }

    /// `pane.split`: shows the secondary, or hides it when the window is
    /// split.
    pub(crate) fn toggle_split(&self) {
        let split = self.imp().panes.borrow().is_split();
        if split {
            self.unsplit();
            return;
        }
        if self.make_room_for_secondary("Ctrl+P") {
            self.split(true, true);
        } else {
            self.show_status_message(strings::MSG_TOO_NARROW_FOR_TWO_PANES, tracing::Level::INFO);
        }
    }

    /// Before an explicit show of the secondary: decided on the widths
    /// before anything changes, so nothing shows that a fold would take
    /// away again. The explicit action wins, so the preview folds first
    /// when both panes need its room. False, and nothing changed, when two
    /// panes do not fit even without the preview.
    pub(super) fn make_room_for_secondary(&self, why: &'static str) -> bool {
        let plan = self.fold_widths().map(|w| (w, super::fold::plan_split(w)));
        tracing::debug!(
            ?plan,
            why,
            folded = self.imp().secondary_folded.get(),
            "pane: showing the secondary planned"
        );
        match plan.map(|(_, p)| p) {
            Some(super::fold::SplitPlan::TooNarrow) => false,
            Some(super::fold::SplitPlan::FoldPreviewFirst) => {
                self.toggle_preview();
                self.imp().preview_folded.set(true);
                self.note_fold("fold-preview");
                true
            }
            Some(super::fold::SplitPlan::Show) | None => true,
        }
    }

    /// `preview.toggle` by the user (key or button): closing the preview
    /// lets a secondary it folded come back; opening it folds the secondary
    /// first when two panes and the preview do not fit, decided on the
    /// widths before anything changes.
    pub(crate) fn user_toggle_preview(&self) {
        let open = self.preview_paned_in_use().is_some();
        if open {
            tracing::debug!(
                secondary_folded = self.imp().secondary_folded.get(),
                "preview: closed by the user"
            );
            self.toggle_preview();
            self.schedule_fold_decision();
            return;
        }
        let plan = self
            .fold_widths()
            .map(|w| (w, super::fold::plan_preview(w)));
        tracing::debug!(?plan, "preview: opening planned");
        if matches!(
            plan,
            Some((_, super::fold::PreviewPlan::FoldSecondaryFirst))
        ) {
            let keep_shown = self.focus_inside(self.imp().secondary_root.borrow().as_ref());
            if self.reshape(|p| p.hide_secondary(keep_shown).is_some(), FocusAfter::Keep) {
                self.imp().secondary_folded.set(true);
                self.note_fold("fold-secondary");
            }
        }
        self.toggle_preview();
    }

    /// Shows the secondary: its home tabs come back; without them, with
    /// `move_active` (`Ctrl+P`) and two tabs or more in the primary, the
    /// primary's active tab moves there; otherwise it opens with one tab on
    /// the active tab's folder. With `take_focus` it becomes the focused
    /// pane and takes keyboard focus. A secondary coming back after a fold
    /// passes both false: unfolding does not take a tab away from the
    /// primary (and with no tab waiting it does not come back at all, see
    /// `decide_folds`), and it leaves the focused pane and keyboard focus
    /// where they are.
    pub(crate) fn split(&self, move_active: bool, take_focus: bool) -> bool {
        tracing::debug!(
            move_active,
            take_focus,
            returning = self.imp().panes.borrow().returning().len(),
            "pane: split requested"
        );
        self.imp().secondary_folded.set(false);
        if move_active && self.imp().panes.borrow().split_moves_active() {
            let tab = self.imp().panes.borrow().primary().active();
            tracing::debug!(tab = tab.id.raw(), "pane: split takes the active tab along");
            return self.move_tab_to(&tab, PaneRole::Secondary, Place::AfterActive);
        }
        let Some(folder) = self.tab_folder(&self.imp().shown_tab()) else {
            return false;
        };
        !matches!(
            self.show_secondary_with(folder, take_focus),
            SecondaryShown::Refused
        )
    }

    /// Shows the secondary with the tabs whose home it is; without any, it
    /// opens with one new tab on `folder`. With `take_focus` it becomes the
    /// focused pane and takes keyboard focus; otherwise both stay where they
    /// are.
    pub(super) fn show_secondary_with(&self, folder: PathBuf, take_focus: bool) -> SecondaryShown {
        let fresh = Tab::new();
        fresh.home.set(PaneRole::Secondary);
        self.core()
            .borrow_mut()
            .open_tab(fresh.id.raw(), TabView::new(folder.clone()));
        let used = std::cell::Cell::new(false);
        let focus = if take_focus {
            FocusAfter::Pane(PaneRole::Secondary)
        } else {
            FocusAfter::Keep
        };
        let shown = self.reshape(
            |p| {
                let focused = p.focused_role();
                let shown = p
                    .show_secondary(None, || {
                        used.set(true);
                        Rc::clone(&fresh)
                    })
                    .is_some();
                if shown && !take_focus {
                    p.set_focused(focused);
                }
                shown
            },
            focus,
        );
        if shown && !take_focus {
            self.keep_focus_out_of_the_secondary();
        }
        if used.get() {
            tracing::debug!(tab = fresh.id.raw(), "pane: secondary opens with a new tab");
            self.start_tab(&fresh, folder, super::ViewKind::Detail, false);
            if take_focus {
                self.focus_pane(PaneRole::Secondary);
            }
        } else {
            self.core().borrow_mut().close_tab(fresh.id.raw());
        }
        if !shown {
            tracing::debug!("pane: split refused, the primary would run empty");
            return SecondaryShown::Refused;
        }
        if used.get() {
            SecondaryShown::Fresh(fresh)
        } else {
            SecondaryShown::Returned
        }
    }

    /// After the secondary was shown without taking focus (it came back
    /// after a fold, or a background tab opened in it): keyboard focus that
    /// a returning tab's widgets carried into the secondary goes back to the
    /// focused pane's file list, so focus stays in the region it was in.
    /// The focused pane is checked to have stayed.
    fn keep_focus_out_of_the_secondary(&self) {
        let focused = self.imp().panes.borrow().focused_role();
        if focused != PaneRole::Primary {
            tracing::warn!(
                pane = ?focused,
                "pane: the secondary was shown without focus, yet it is the focused pane"
            );
        }
        if self.focus_inside(self.imp().secondary_root.borrow().as_ref()) {
            tracing::debug!(
                pane = ?focused,
                "pane: keyboard focus followed a returning tab into the secondary, it goes back"
            );
            self.focus_pane(focused);
        } else {
            tracing::debug!(
                pane = ?focused,
                "pane: the secondary was shown, keyboard focus stays where it was"
            );
        }
    }

    /// Hides the secondary: its tabs move behind the primary's keeping
    /// their home; with focus in the secondary its shown tab stays in view.
    pub(crate) fn unsplit(&self) -> bool {
        tracing::debug!("pane: unsplit requested");
        self.imp().secondary_folded.set(false);
        let keep_shown = self.focus_inside(self.imp().secondary_root.borrow().as_ref());
        self.reshape(|p| p.hide_secondary(keep_shown).is_some(), FocusAfter::Keep)
    }

    /// Moves `tab` into the pane of `to` at `place`; focus follows it.
    pub(crate) fn move_tab_to(&self, tab: &Rc<Tab>, to: PaneRole, place: Place) -> bool {
        {
            let panes = self.imp().panes.borrow();
            tracing::debug!(
                tab = tab.id.raw(),
                from = ?panes.pane_of(tab).map(|p| p.role),
                to = ?to,
                ?place,
                home = ?tab.home.get(),
                primary = ?panes.primary().tab_ids(),
                secondary = ?panes.secondary().map(|p| p.tab_ids()),
                "tab: move requested"
            );
        }
        let moved = self.reshape(|p| p.move_tab(tab, to, place), FocusAfter::Pane(to));
        tracing::debug!(tab = tab.id.raw(), to = ?to, ?place, moved, "tab: moved to the other pane");
        moved
    }

    /// `tab.move-left` / `tab.move-right`: the focused pane's active tab to
    /// the pane on that side, right of its active tab. A move towards a side
    /// without a pane does nothing. The primary's only tab moving right
    /// merges the panes: the secondary hides as on `Ctrl+P`, its tabs
    /// behind that tab, which stays active, and focus is in the primary.
    pub(crate) fn move_active_tab(&self, to: PaneRole) -> bool {
        let pane = self.imp().pane();
        if pane.role == to {
            return false;
        }
        if self.imp().panes.borrow().merges_on_move_right(to) {
            tracing::debug!(
                tab = pane.active().id.raw(),
                "pane: the primary's only tab moves right, the panes merge"
            );
            self.imp().secondary_folded.set(false);
            return self.reshape(
                |p| p.hide_secondary(false).is_some(),
                FocusAfter::Pane(PaneRole::Primary),
            );
        }
        self.move_tab_to(&pane.active(), to, Place::AfterActive)
    }

    /// The tab menu's move: to the other pane, or to a new secondary.
    pub(crate) fn move_tab_across(&self, tab: &Rc<Tab>) -> bool {
        let Some(pane) = self.imp().panes.borrow().pane_of(tab) else {
            return false;
        };
        let to = match pane.role {
            PaneRole::Primary => PaneRole::Secondary,
            PaneRole::Secondary => PaneRole::Primary,
        };
        self.move_tab_to(tab, to, Place::AfterActive)
    }

    fn watch_pane_divider(&self, split: &gtk4::Paned) {
        let watch = gtk4::EventControllerLegacy::new();
        watch.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let win = self.downgrade();
        watch.connect_event(move |c, event| {
            let Some(win) = win.upgrade() else {
                return glib::Propagation::Proceed;
            };
            use gtk4::gdk::EventType;
            match event.event_type() {
                EventType::ButtonPress | EventType::TouchBegin
                    if super::press_on_own_handle(c, event) =>
                {
                    win.imp().pane_divider_held.set(true);
                    win.imp().pane_divider_cause.set("user drag");
                    tracing::debug!("pane: divider held");
                }
                EventType::ButtonRelease | EventType::TouchEnd | EventType::TouchCancel
                    if win.imp().pane_divider_held.replace(false) =>
                {
                    if let Some(paned) = c.widget().and_downcast::<gtk4::Paned>() {
                        win.note_split_ratio(&paned);
                    }
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        split.add_controller(watch);
    }

    /// A divider the user moved sets the ratio both panes keep.
    fn note_split_ratio(&self, paned: &gtk4::Paned) {
        let room = paned.width() - super::split_handle_px(paned);
        if room <= 0 {
            return;
        }
        let ratio = (f64::from(paned.position()) / f64::from(room)).clamp(0.05, 0.95);
        self.imp().split_ratio.set(ratio);
        self.imp().split_ratio_by_user.set(true);
        tracing::debug!(
            ratio,
            position = paned.position(),
            room,
            "pane: divider set by the user"
        );
    }

    /// Puts the divider at the user's ratio once the split view has its
    /// width.
    pub(super) fn apply_split_ratio_after_layout(&self) {
        let Some(paned) = self.imp().pane_split.borrow().clone() else {
            return;
        };
        let win = self.downgrade();
        let frames = std::cell::Cell::new(0);
        paned.add_tick_callback(move |paned, _| {
            frames.set(frames.get() + 1);
            if paned.width() <= 0 && frames.get() < 10 {
                return glib::ControlFlow::Continue;
            }
            if let Some(win) = win.upgrade() {
                win.apply_split_ratio("after layout");
            }
            glib::ControlFlow::Break
        });
    }

    /// Puts the divider at the user's ratio of the panes' width.
    pub(super) fn apply_split_ratio(&self, why: &'static str) {
        let imp = self.imp();
        if imp.pane_divider_held.get() || !imp.panes.borrow().is_split() {
            return;
        }
        let Some(paned) = imp.pane_split.borrow().clone() else {
            return;
        };
        let room = paned.width() - super::split_handle_px(&paned);
        if room <= 0 {
            tracing::debug!(
                why,
                width = paned.width(),
                "pane: divider not placed, the split view has no width yet"
            );
            return;
        }
        let ratio = imp.split_ratio.get();
        #[allow(clippy::cast_possible_truncation)] // a share of a pixel width
        let pos = (ratio * f64::from(room)).round() as i32;
        let before = paned.position();
        if before != pos {
            imp.pane_divider_cause.set(why);
            paned.set_position(pos);
        }
        tracing::debug!(
            why,
            ratio,
            source = if imp.split_ratio_by_user.get() {
                "user"
            } else {
                "default half"
            },
            room,
            before,
            position = pos,
            "pane: divider placed at the ratio"
        );
    }

    /// Logs every move of the pane divider with its cause and the panes'
    /// minimum widths, and warns when the divider does not stand where the
    /// ratio last put it once laid out, which happens when a pane asks for
    /// more than its share.
    fn watch_pane_divider_position(&self, split: &gtk4::Paned) {
        let win = self.downgrade();
        split.connect_notify_local(Some("position"), move |paned, _| {
            let Some(win) = win.upgrade() else {
                return;
            };
            let imp = win.imp();
            let why = imp.pane_divider_cause.replace("layout");
            let min = |w: Option<gtk4::Widget>| {
                w.filter(gtk4::prelude::WidgetExt::is_visible)
                    .map_or(0, |w| w.measure(gtk4::Orientation::Horizontal, -1).0)
            };
            tracing::debug!(
                position = paned.position(),
                width = paned.width(),
                why,
                start_min = min(paned.start_child()),
                end_min = min(paned.end_child()),
                held = imp.pane_divider_held.get(),
                "pane: divider moved"
            );
            // Checked once the move has been laid out.
            let win = win.downgrade();
            let paned = paned.downgrade();
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                if let (Some(win), Some(paned)) = (win.upgrade(), paned.upgrade()) {
                    win.check_divider(&paned);
                }
            });
        });
    }

    /// Warns once per position when the split's divider stands more than a
    /// few px from the user's ratio while nothing holds or moves it, and
    /// when a pane is narrower than its list needs while not folded.
    fn check_divider(&self, paned: &gtk4::Paned) {
        let imp = self.imp();
        if !imp.panes.borrow().is_split() || imp.pane_divider_held.get() || self.layout_pending() {
            imp.pane_divider_warned.set(-1);
            return;
        }
        let room = paned.width() - super::split_handle_px(paned);
        if room <= 0 {
            return;
        }
        #[allow(clippy::cast_possible_truncation)] // a share of a pixel width
        let wanted = (imp.split_ratio.get() * f64::from(room)).round() as i32;
        if !imp.secondary_folded.get() {
            let panes = imp.panes.borrow();
            for pane in panes.all() {
                let width = pane
                    .strip_probe
                    .borrow()
                    .as_ref()
                    .map_or(0, super::width_probe::WidthProbe::last_width);
                let need = Self::pane_min(&pane);
                if width > 0 && width + 1 < need {
                    tracing::warn!(pane = ?pane.role, width, need, "pane: narrower than its list needs while not folded");
                }
            }
        }
        let position = paned.position();
        if (position - wanted).abs() <= 8 || imp.pane_divider_warned.get() == position {
            return;
        }
        imp.pane_divider_warned.set(position);
        let min = |w: Option<gtk4::Widget>| {
            w.filter(gtk4::prelude::WidgetExt::is_visible)
                .map_or(0, |w| w.measure(gtk4::Orientation::Horizontal, -1).0)
        };
        tracing::warn!(
            position,
            wanted,
            ratio = imp.split_ratio.get(),
            width = paned.width(),
            start_min = min(paned.start_child()),
            end_min = min(paned.end_child()),
            "pane: divider is not at the ratio"
        );
    }

    #[cfg(feature = "test-hooks")]
    fn record_layout_frame(&self) {
        let imp = self.imp();
        let sidebar = imp.sidebar_paned.borrow().as_ref().map(|p| {
            let shown = p
                .start_child()
                .is_some_and(|c| c.is_visible() && c.width() > 0);
            (shown, if shown { p.position() } else { 0 })
        });
        let width = |root: &std::cell::RefCell<Option<gtk4::Overlay>>| {
            root.borrow()
                .as_ref()
                .filter(|w| w.is_visible())
                .map_or(0, gtk4::prelude::WidgetExt::width)
        };
        let n = LAYOUT_FRAME_COUNT.with(|c| {
            c.set(c.get() + 1);
            c.get()
        });
        let frame = serde_json::json!({
            "n": n,
            "sidebar_shown": sidebar.is_some_and(|s| s.0),
            "sidebar_width": sidebar.map_or(0, |s| s.1),
            "primary": width(&imp.primary_root),
            "secondary": width(&imp.secondary_root),
        });
        LAYOUT_FRAMES.with(|f| {
            let mut f = f.borrow_mut();
            if f.len() >= 600 {
                f.pop_front();
            }
            f.push_back(frame);
        });
    }

    /// The panes for the Wayland suites: whether the window is split, which
    /// pane is focused and each pane's tabs.
    #[cfg(feature = "test-hooks")]
    pub(super) fn validation_panes(&self) -> serde_json::Value {
        let panes = self.imp().panes.borrow();
        let all = panes.all_tabs();
        let pane_json = |pane: &Rc<Pane>| {
            let rect = pane
                .strip_probe
                .borrow()
                .as_ref()
                .and_then(|p| p.compute_bounds(self))
                .map(|b| serde_json::json!([b.x(), b.y(), b.width(), b.height()]));
            serde_json::json!({
                "tabs": pane.tabs().iter().map(|t| serde_json::json!({
                    "id": t.id.raw(),
                    "path": t.dir_model.current_path(),
                    "home": format!("{:?}", t.home.get()),
                    "detachable": pane.notebook.borrow().as_ref().zip(t.page.borrow().clone())
                        .is_some_and(|(nb, page)| nb.tab_is_detachable(&page)),
                })).collect::<Vec<_>>(),
                "active": pane.active_index(),
                "accent": pane.notebook.borrow().as_ref().is_some_and(|nb| nb.has_css_class("focused-pane")),
                "strip_shown": pane.notebook.borrow().as_ref().is_some_and(gtk4::Notebook::shows_tabs),
                "pages": pane.notebook.borrow().as_ref().map_or(0, gtk4::Notebook::n_pages),
                "page_tabs": page_tabs(pane, &all),
                "current_page_tab": current_page_tab(pane, &all),
                "page_labels": page_labels(pane, &all),
                "drawn_labels": pane.notebook.borrow().as_ref().and_then(super::tabs::strip_drawn_labels),
                "tab_widths": pane.notebook.borrow().as_ref().map(super::tabs::strip_tab_widths),
                "arrows": pane.notebook.borrow().as_ref().map(super::tabs::strip_arrow_colors),
                "strip_bg": pane.notebook.borrow().as_ref().and_then(super::tabs::strip_background),
                "rect": rect,
            })
        };
        let split_pos = self
            .imp()
            .pane_split
            .borrow()
            .as_ref()
            .map(|p| (p.position(), p.width()));
        let mut popovers = 0_u32;
        let mut stack: Vec<gtk4::Widget> = vec![self.clone().upcast()];
        while let Some(w) = stack.pop() {
            if w.is::<gtk4::Popover>() && w.is_mapped() {
                popovers += 1;
            }
            stack.extend(std::iter::successors(
                w.first_child(),
                gtk4::Widget::next_sibling,
            ));
        }
        serde_json::json!({
            "popovers": popovers,
            "split": panes.is_split(),
            "focused": format!("{:?}", panes.focused_role()),
            "primary": pane_json(&panes.primary()),
            "secondary": panes.secondary().as_ref().map(pane_json),
            "folded": self.imp().secondary_folded.get(),
            "preview_folded": self.imp().preview_folded.get(),
            "preview_divider_held": self.imp().preview_divider_held.get(),
            "sidebar_hidden": self.imp().sidebar_hidden.get(),
            "folds": self.imp().folds.borrow().clone(),
            "need": self.fold_widths().map(|w| w.need),
            "avail": self.fold_widths().map(|w| w.avail),
            "divider": split_pos,
            "ratio": self.imp().split_ratio.get(),
            "layout_frames": LAYOUT_FRAMES.with(|f| f.borrow().iter().cloned().collect::<Vec<_>>()),
            "layout_frame_count": LAYOUT_FRAME_COUNT.with(std::cell::Cell::get),
            "strip_warnings": STRIP_WARNINGS.with(std::cell::Cell::get),
            "secondary_root_visible": self.imp().secondary_root.borrow().as_ref().is_some_and(gtk4::prelude::WidgetExt::is_visible),
        })
    }
}

impl DrakeWindow {
    fn file_view_width(&self) -> i32 {
        self.imp()
            .file_view_probe
            .borrow()
            .as_ref()
            .map_or(0, super::width_probe::WidthProbe::last_width)
    }

    fn theater_on(&self) -> bool {
        #[cfg(feature = "preview-rich")]
        {
            self.imp()
                .preview_panel
                .borrow()
                .as_ref()
                .is_some_and(super::preview::PreviewPanel::theater_on)
        }
        #[cfg(not(feature = "preview-rich"))]
        {
            false
        }
    }

    /// What still moves, if anything: the pane divider is held, the sidebar
    /// slides or has not taken its first decision, or the preview's divider
    /// has moved within the last `[layout] save_debounce`, jitter of
    /// `[layout] rest_jitter_px` aside. A preview divider
    /// held still is a width the user chose: the panes are decided on it
    /// while the button is down, at the moment the sidebar is.
    fn fold_hold(&self) -> Option<&'static str> {
        let imp = self.imp();
        if imp.pane_divider_held.get() {
            Some("pane divider held")
        } else if imp.sidebar_dragging.get() {
            Some("sidebar dragged")
        } else if imp.sidebar_slide.borrow().is_some() {
            Some("sidebar slides")
        } else if !imp.sidebar_slide_ready.get() {
            Some("sidebar not decided yet")
        } else if imp.preview_width_debounce.borrow().is_some() {
            Some("preview divider moved within save_debounce")
        } else {
            None
        }
    }

    /// Decides the sidebar after a split or unsplit once the file view's
    /// width and the width its panes need have stayed unchanged for a few
    /// frames. Right after the change the need is measured on lists not yet
    /// laid out at their new width (a tab coming back from the primary still
    /// has the columns it had there) and overstates what the panes need.
    fn schedule_sidebar_after_split(&self) {
        const MAX_FRAMES: u32 = 60;
        let imp = self.imp();
        if imp.split_sidebar_settle.borrow().is_some() {
            return;
        }
        let last = std::cell::Cell::new((-1, -1));
        let stable = std::cell::Cell::new(0_u32);
        let frames = std::cell::Cell::new(0_u32);
        let id = self.add_tick_callback(move |win, _| {
            frames.set(frames.get() + 1);
            let now = (win.file_view_width(), win.min_file_view());
            let moving = win.layout_pending() || now != last.get() || now.0 <= 0;
            last.set(now);
            if moving {
                stable.set(0);
            } else {
                stable.set(stable.get() + 1);
            }
            if stable.get() < crate::tuning::tabs::FOLD_STABLE_FRAMES && frames.get() < MAX_FRAMES {
                return glib::ControlFlow::Continue;
            }
            win.imp().split_sidebar_settle.borrow_mut().take();
            tracing::debug!(
                file_view = now.0,
                need = now.1,
                frames = frames.get(),
                "sidebar: decided after the split settled"
            );
            win.decide_sidebar(true);
            glib::ControlFlow::Break
        });
        *imp.split_sidebar_settle.borrow_mut() = Some(id);
    }

    /// Takes the next folding decision once the widths have stopped moving
    /// for a few frames and nothing is held: never mid-slide.
    pub(super) fn schedule_fold_decision(&self) {
        let imp = self.imp();
        let wanted =
            imp.panes.borrow().is_split() || imp.secondary_folded.get() || imp.preview_folded.get();
        if !wanted || imp.fold_settle.borrow().is_some() {
            return;
        }
        let last = std::cell::Cell::new((-1, -1));
        let stable = std::cell::Cell::new(0_u32);
        let last_hold = std::cell::Cell::new(None::<&'static str>);
        let id = self.add_tick_callback(move |win, _| {
            if win.theater_on() {
                win.imp().fold_settle.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            let now = (win.file_view_width(), win.preview_row_width().unwrap_or(0));
            let hold = win.fold_hold();
            if last_hold.replace(hold) != hold {
                tracing::debug!(
                    hold = hold.unwrap_or("nothing"),
                    preview_divider_held = win.imp().preview_divider_held.get(),
                    file_view = now.0,
                    row = now.1,
                    "pane: fold decision waits on"
                );
            }
            // While the preview divider is held, a hand's jitter of a few
            // pixels is no movement.
            let tolerance = if win.imp().preview_divider_held.get() {
                crate::tuning::layout::REST_JITTER_PX
            } else {
                0
            };
            let (was_view, was_row) = last.get();
            let moved = (now.0 - was_view).abs() > tolerance || (now.1 - was_row).abs() > tolerance;
            if hold.is_some() || moved || now.0 <= 0 {
                last.set(now);
                stable.set(0);
                return glib::ControlFlow::Continue;
            }
            stable.set(stable.get() + 1);
            if stable.get() < crate::tuning::tabs::FOLD_STABLE_FRAMES {
                return glib::ControlFlow::Continue;
            }
            win.imp().fold_settle.borrow_mut().take();
            win.decide_folds();
            glib::ControlFlow::Break
        });
        *imp.fold_settle.borrow_mut() = Some(id);
    }

    /// The widths a folding decision is taken on; `None` before the file
    /// lists have a width.
    pub(super) fn fold_widths(&self) -> Option<super::fold::Widths> {
        let imp = self.imp();
        let file_view = self.file_view_width();
        let row = self.preview_row_width()?;
        if file_view <= 0 {
            return None;
        }
        let paned = self.preview_paned_in_use();
        #[allow(clippy::cast_possible_truncation)] // a share of a pixel width
        let preview = match &paned {
            Some(p) => p.width() - p.position(),
            None => {
                (super::preview_width::share() * f64::from(row)).round() as i32
                    + imp
                        .preview_paned
                        .borrow()
                        .as_ref()
                        .map_or(5, super::split_handle_px)
            }
        };
        let split = imp.panes.borrow().is_split();
        let need = if split {
            self.min_file_view()
        } else {
            let primary = imp.panes.borrow().primary();
            let chrome = Self::pane_chrome(&primary);
            // The secondary would show a returning tab, else the active tab
            // or a new tab on its folder, which lays out alike.
            let returning = imp.panes.borrow().returning().into_iter().next();
            let second = Self::tab_min(&returning.unwrap_or_else(|| primary.active()), chrome);
            Self::pane_min(&primary)
                .saturating_add(second)
                .saturating_add(self.split_handle())
        };
        Some(super::fold::Widths {
            split,
            secondary_folded: imp.secondary_folded.get(),
            preview_shown: paned.is_some(),
            preview_folded: imp.preview_folded.get(),
            // The row less the preview: the same as the file view and the
            // sidebar once laid out, and already right while a change the
            // window made a moment ago is not.
            avail: if paned.is_some() { row - preview } else { row },
            preview,
            need,
            slack: crate::tuning::tabs::UNFOLD_SLACK_PX,
        })
    }

    /// The folded part that comes back before the sidebar may: a folded
    /// secondary with tabs waiting for it, else a folded preview.
    pub(super) fn fold_waiting(&self) -> Option<&'static str> {
        let imp = self.imp();
        let panes = imp.panes.borrow();
        if imp.secondary_folded.get() && !panes.is_split() && !panes.returning().is_empty() {
            Some("secondary")
        } else if imp.preview_folded.get() {
            Some("preview")
        } else {
            None
        }
    }

    #[cfg_attr(not(feature = "test-hooks"), allow(clippy::unused_self))]
    fn note_fold(&self, what: &'static str) {
        tracing::debug!(what, "pane: fold step");
        #[cfg(feature = "test-hooks")]
        self.imp().folds.borrow_mut().push(what);
    }

    /// One folding step on settled widths; the next follows once the widths
    /// it changes have settled.
    fn decide_folds(&self) {
        let Some(w) = self.fold_widths() else {
            return;
        };
        let row = self.preview_row_width().unwrap_or(0);
        let cause = if self.imp().fold_row_width.replace(row) == row {
            super::fold::Cause::Preview
        } else {
            super::fold::Cause::Window
        };
        let step = super::fold::decide(w, cause);
        tracing::debug!(
            ?w,
            ?cause,
            ?step,
            preview_divider_held = self.imp().preview_divider_held.get(),
            sidebar_hidden = self.imp().sidebar_hidden.get(),
            "pane: fold decision"
        );
        match step {
            super::fold::Step::Stay => self.apply_split_ratio("fold decision: stay"),
            super::fold::Step::FoldPreview => {
                self.toggle_preview();
                self.imp().preview_folded.set(true);
                self.note_fold("fold-preview");
            }
            super::fold::Step::UnfoldPreview => {
                self.toggle_preview();
                self.note_fold("unfold-preview");
            }
            super::fold::Step::FoldSecondary => {
                let keep_shown = self.focus_inside(self.imp().secondary_root.borrow().as_ref());
                if self.reshape(|p| p.hide_secondary(keep_shown).is_some(), FocusAfter::Keep) {
                    self.imp().secondary_folded.set(true);
                    self.note_fold("fold-secondary");
                }
            }
            super::fold::Step::UnfoldSecondary
                if self.imp().panes.borrow().returning().is_empty() =>
            {
                // No tab waits for the secondary: it does not come back.
                tracing::debug!(
                    "pane: fold step: the folded secondary has no tabs waiting, it stays hidden"
                );
                self.imp().secondary_folded.set(false);
                self.note_fold("secondary-forgotten");
                // The sidebar no longer waits for it.
                self.decide_sidebar(true);
            }
            super::fold::Step::UnfoldSecondary => {
                if self.split(false, false) {
                    self.note_fold("unfold-secondary");
                } else {
                    self.imp().secondary_folded.set(false);
                }
            }
        }
    }
}
