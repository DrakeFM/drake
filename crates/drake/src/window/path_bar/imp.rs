use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use gtk4::{glib, prelude::*, subclass::prelude::*};
use std::cell::OnceCell;

type NavigateFn = Box<dyn Fn(PathBuf) + 'static>;
type EditChangedFn = Box<dyn Fn(bool) + 'static>;

pub struct PathBar {
    pub stack: OnceCell<gtk4::Stack>,
    pub crumbs_box: OnceCell<super::crumb_strip::CrumbStrip>,
    pub entry: OnceCell<gtk4::Entry>,
    pub ghost_label: OnceCell<gtk4::Label>,
    pub crumb_ghost: OnceCell<gtk4::Label>,
    pub current_path: RefCell<PathBuf>,
    pub navigate_cb: RefCell<Option<NavigateFn>>,
    pub open_tab_cb: RefCell<Option<NavigateFn>>,
    pub edit_changed_cb: RefCell<Option<EditChangedFn>>,

    pub completion: OnceCell<super::super::path_complete::PathCompletion>,

    pub crumb_completions: RefCell<Vec<String>>,
    pub crumb_idx: Cell<usize>,
    /// A stale directory listing must not replace completions for a newer path.
    pub crumb_gen: Cell<crate::core::effect::EffectId>,
    /// A superseded popover request must not show a stale list.
    pub popover_gen: Cell<crate::core::effect::EffectId>,

    pub reenter_after_set: Cell<bool>,
}

impl Default for PathBar {
    fn default() -> Self {
        Self {
            stack: OnceCell::new(),
            crumbs_box: OnceCell::new(),
            entry: OnceCell::new(),
            ghost_label: OnceCell::new(),
            crumb_ghost: OnceCell::new(),
            current_path: RefCell::new(PathBuf::new()),
            navigate_cb: RefCell::new(None),
            open_tab_cb: RefCell::new(None),
            edit_changed_cb: RefCell::new(None),
            completion: OnceCell::new(),
            crumb_completions: RefCell::new(vec![]),
            crumb_idx: Cell::new(0),
            crumb_gen: Cell::new(crate::core::effect::EffectId(0)),
            popover_gen: Cell::new(crate::core::effect::EffectId(0)),
            reenter_after_set: Cell::new(false),
        }
    }
}

#[glib::object_subclass]
impl ObjectSubclass for PathBar {
    const NAME: &'static str = "DrakePathBar";
    type Type = super::PathBar;
    type ParentType = gtk4::Box;
}

impl ObjectImpl for PathBar {
    fn constructed(&self) {
        self.parent_constructed();
        let obj = self.obj();
        obj.set_orientation(gtk4::Orientation::Horizontal);
        obj.set_hexpand(true);
        obj.add_css_class("path-bar");

        let stack = gtk4::Stack::new();
        stack.set_hexpand(true);
        stack.set_transition_type(gtk4::StackTransitionType::None);

        let crumbs_box = super::crumb_strip::CrumbStrip::new();
        crumbs_box.set_hexpand(true);
        crumbs_box.set_focusable(false);
        stack.add_named(&crumbs_box, Some("crumbs"));
        {
            let obj_weak = obj.downgrade();
            crumbs_box.connect_overflow(move |btn, hidden| {
                let Some(pb) = obj_weak.upgrade() else { return };
                let rows: Vec<(String, bool)> = hidden
                    .iter()
                    .map(|(label, _)| (label.clone(), false))
                    .collect();
                let dests: Vec<PathBuf> = hidden.into_iter().map(|(_, target)| target).collect();
                let pick_weak = pb.downgrade();
                super::PathBar::present_dir_picker(
                    btn.upcast_ref::<gtk4::Widget>(),
                    0.0,
                    f64::from(btn.height()),
                    "overflow",
                    &rows,
                    move |idx| {
                        let (Some(pb), Some(dest)) = (pick_weak.upgrade(), dests.get(idx)) else {
                            return;
                        };
                        let cb = pb.imp().navigate_cb.borrow();
                        if let Some(f) = cb.as_ref() {
                            f(dest.clone());
                        }
                    },
                    || {},
                );
            });
        }

        let gesture = gtk4::GestureClick::new();
        let obj_weak = obj.downgrade();
        gesture.connect_released(move |_, _, _, _| {
            if let Some(pb) = obj_weak.upgrade() {
                pb.enter_edit_mode();
            }
        });
        crumbs_box.add_controller(gesture);

        let crumb_ghost = gtk4::Label::new(None);
        crumb_ghost.add_css_class("path-ghost");
        crumb_ghost.set_halign(gtk4::Align::Start);
        crumb_ghost.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        crumb_ghost.set_max_width_chars(30);
        {
            let scroll =
                gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
            let obj_weak = obj.downgrade();
            scroll.connect_scroll(move |_, _dx, dy| {
                let Some(pb) = obj_weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if dy > 0.0 {
                    pb.cycle_crumb_ghost(1);
                } else if dy < 0.0 {
                    pb.cycle_crumb_ghost(-1);
                }
                glib::Propagation::Stop
            });
            crumb_ghost.add_controller(scroll);
        }
        {
            let click = gtk4::GestureClick::new();
            click.set_button(1);
            let obj_weak = obj.downgrade();
            click.connect_released(move |gesture, _, _, _| {
                // Claim the click so the crumbs handler does not enter edit mode.
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(pb) = obj_weak.upgrade() {
                    pb.commit_crumb_ghost();
                }
            });
            crumb_ghost.add_controller(click);
        }
        {
            let right = gtk4::GestureClick::new();
            right.set_button(3);
            let obj_weak = obj.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(pb) = obj_weak.upgrade() {
                    pb.show_ghost_siblings_popover_display(x, y);
                }
            });
            crumb_ghost.add_controller(right);
        }

        // Keep ghost text out of the entry so its text always matches user input.
        let edit_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        edit_box.set_hexpand(true);

        let entry = gtk4::Entry::new();
        entry.set_hexpand(false);
        entry.add_css_class("path-entry");
        edit_box.append(&entry);

        let ghost_label = gtk4::Label::new(None);
        ghost_label.add_css_class("path-ghost");
        ghost_label.set_halign(gtk4::Align::Start);
        ghost_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        ghost_label.set_max_width_chars(30);
        {
            let scroll =
                gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
            let obj_weak = obj.downgrade();
            scroll.connect_scroll(move |_, _dx, dy| {
                let Some(pb) = obj_weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if dy > 0.0 {
                    pb.cycle_completion(1);
                } else if dy < 0.0 {
                    pb.cycle_completion(-1);
                }
                glib::Propagation::Stop
            });
            ghost_label.add_controller(scroll);
        }
        {
            let click = gtk4::GestureClick::new();
            click.set_button(1);
            let obj_weak = obj.downgrade();
            click.connect_released(move |_, _, _, _| {
                if let Some(pb) = obj_weak.upgrade() {
                    pb.accept_current_completion();
                }
            });
            ghost_label.add_controller(click);
        }
        {
            let right = gtk4::GestureClick::new();
            right.set_button(3);
            let obj_weak = obj.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(pb) = obj_weak.upgrade() {
                    pb.show_ghost_siblings_popover_edit(x, y);
                }
            });
            ghost_label.add_controller(right);
        }
        edit_box.append(&ghost_label);

        stack.add_named(&edit_box, Some("edit"));

        let completion = super::super::path_complete::PathCompletion::attach(
            &entry,
            super::super::path_complete::GhostRenderer {
                entry: entry.clone(),
                ghost_label: ghost_label.clone(),
                width_source: obj.upcast_ref::<gtk4::Widget>().downgrade(),
            },
            super::super::path_complete::Opts {
                include_files: false,
            },
        );
        {
            // Return focus to the file view; otherwise GTK focuses the next header button.
            let obj_weak = obj.downgrade();
            completion.set_on_cancel(move || {
                let Some(pb) = obj_weak.upgrade() else { return };
                pb.exit_edit_mode();
                if let Some(win) = pb
                    .root()
                    .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
                {
                    win.grab_active_view_focus();
                }
            });
        }
        self.completion.set(completion).ok();

        obj.append(&stack);

        self.stack.set(stack).unwrap();
        self.crumbs_box.set(crumbs_box).unwrap();
        self.entry.set(entry).unwrap();
        self.ghost_label.set(ghost_label).unwrap();
        self.crumb_ghost.set(crumb_ghost).unwrap();
    }
}

impl WidgetImpl for PathBar {}
impl BoxImpl for PathBar {}

pub use crate::core::path_complete::{expand_tilde, pop_segment};
