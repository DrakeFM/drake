use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;

use glib::subclass::Signal;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectMode {
    Stem,
    All,
}

mod imp {
    // A GObject `imp` module shares its wrapper module's namespace.
    #[allow(clippy::wildcard_imports)]
    use super::*;

    #[derive(glib::Properties)]
    #[properties(wrapper_type = super::DrakeNameCell)]
    pub struct DrakeNameCell {
        #[property(get, set, construct_only)]
        pub grid: Cell<bool>,
        pub label: OnceCell<gtk4::EditableLabel>,
        pub grid_label: OnceCell<gtk4::Label>,
        pub path: RefCell<PathBuf>,
        pub programmatic_edit: Cell<bool>,
        pub select_mode: Cell<SelectMode>,
        pub popover: RefCell<Option<(gtk4::Popover, gtk4::Entry)>>,
    }

    impl Default for DrakeNameCell {
        fn default() -> Self {
            Self {
                grid: Cell::new(false),
                label: OnceCell::new(),
                grid_label: OnceCell::new(),
                path: RefCell::new(PathBuf::new()),
                programmatic_edit: Cell::new(false),
                select_mode: Cell::new(SelectMode::Stem),
                popover: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DrakeNameCell {
        const NAME: &'static str = "DrakeNameCell";
        type Type = super::DrakeNameCell;
        type ParentType = gtk4::Widget;
    }

    impl DrakeNameCell {
        pub fn display_widget(&self) -> &gtk4::Widget {
            if let Some(label) = self.grid_label.get() {
                label.upcast_ref()
            } else {
                self.label
                    .get()
                    .expect("constructed inline label")
                    .upcast_ref()
            }
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for DrakeNameCell {
        fn signals() -> &'static [Signal] {
            use std::sync::OnceLock;
            static SIGS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGS.get_or_init(|| {
                vec![
                    Signal::builder("commit")
                        .param_types([String::static_type()])
                        .build(),
                    Signal::builder("cancel").build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            if self.grid.get() {
                self.grid_label.set(gtk4::Label::new(None)).unwrap();
            } else {
                self.label.set(gtk4::EditableLabel::new("")).unwrap();
            }
            let display = self.display_widget();
            display.set_parent(&*obj);
            obj.set_layout_manager(Some(gtk4::BinLayout::new()));
            display.set_focusable(false);
            display.set_can_focus(false);
            display.set_focus_on_click(false);
            display.set_can_target(false);

            // Open the row menu on release: opening on press makes that same
            // click's release dismiss the popover as an outside click.
            let click = gtk4::GestureClick::new();
            click.set_button(gtk4::gdk::BUTTON_SECONDARY);
            click.set_propagation_phase(gtk4::PropagationPhase::Capture);
            click.connect_pressed(move |gesture, _, _, _| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
            });
            let obj_weak = obj.downgrade();
            click.connect_released(move |gesture, _, x, y| {
                let Some(obj) = obj_weak.upgrade() else {
                    return;
                };
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if obj.is_editing() {
                    return;
                }
                if let Some(win) = obj
                    .root()
                    .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
                {
                    let scroll_opt = win.imp().tab().file_scroll.borrow().clone();
                    if let Some(scroll) = scroll_opt {
                        // Pointer coordinates inside the cell; graphene takes `f32`.
                        #[allow(clippy::cast_possible_truncation)]
                        let point = gtk4::graphene::Point::new(x as f32, y as f32);
                        if let Some(point) = obj.compute_point(&scroll, &point) {
                            win.show_row_context_menu_at(
                                f64::from(point.x()),
                                f64::from(point.y()),
                            );
                        }
                    }
                }
            });
            obj.add_controller(click);

            let lclick = gtk4::GestureClick::new();
            lclick.set_button(gtk4::gdk::BUTTON_PRIMARY);
            lclick.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let obj_weak = obj.downgrade();
            // Defer collapsing an existing multi-selection until release, so
            // dragging a selected member carries the whole selection.
            let pending_collapse = std::rc::Rc::new(Cell::new(false));
            let pending = pending_collapse.clone();
            lclick.connect_pressed(move |gesture, n_press, _, _| {
                let Some(obj) = obj_weak.upgrade() else { return };
                if obj.is_editing() {
                    return;
                }
                let Some(win) = obj
                    .root()
                    .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
                else { return };
                if n_press >= 2 {
                    win.launch_file(obj.path());
                    return;
                }
                let mods = gesture.current_event_state();
                let modified = mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK)
                    || mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
                if modified || !win.is_path_selected(&obj.path()) {
                    tracing::debug!(n_press, modified, cell = %obj.path().display(), "label press → select now");
                    pending.set(false);
                    win.select_path_with_modifiers(&obj.path(), mods);
                } else {
                    tracing::debug!(n_press, cell = %obj.path().display(), "label press → collapse deferred to release");
                    pending.set(true);
                }
            });
            let obj_weak = obj.downgrade();
            let pending = pending_collapse;
            lclick.connect_released(move |gesture, n_press, _, _| {
                let Some(obj) = obj_weak.upgrade() else { return };
                if obj.is_editing() {
                    return;
                }
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if n_press == 1 && pending.replace(false) {
                    tracing::debug!(cell = %obj.path().display(), "label release → deferred collapse fires");
                    let Some(win) = obj
                        .root()
                        .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
                    else { return };
                    let mods = gesture.current_event_state();
                    win.select_path_with_modifiers(&obj.path(), mods);
                }
            });
            obj.add_controller(lclick);
            if let Some(label) = self.label.get() {
                let obj_for_notify = obj.downgrade();
                label.connect_editing_notify(move |label| {
                    let Some(obj_for_notify) = obj_for_notify.upgrade() else {
                        return;
                    };
                    let imp = obj_for_notify.imp();
                    tracing::debug!(
                        editing = label.is_editing(),
                        programmatic = imp.programmatic_edit.get(),
                        cell = %imp.path.borrow().display(),
                        "editing notify"
                    );
                    if label.is_editing() {
                        if !imp.programmatic_edit.get() {
                            label.stop_editing(false);
                            return;
                        }
                        let mode = imp.select_mode.get();
                        let label_clone = label.clone();
                        glib::idle_add_local_once(move || {
                            apply_selection(&label_clone, mode);
                        });
                        imp.programmatic_edit.set(false);
                    } else {
                        label.set_focusable(false);
                        label.set_can_focus(false);
                        label.set_focus_on_click(false);
                        label.set_can_target(false);

                        if let Some(win) = obj_for_notify
                            .root()
                            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
                        {
                            win.refresh_outside_commit_watcher();
                        }

                        let path = imp.path.borrow().clone();

                        // Restore focus by path on cancel; after commit, reload
                        // restores focus to the renamed item by path.
                        let focus_row_on_cancel = |cell: &super::DrakeNameCell| {
                            if let Some(win) = cell
                                .root()
                                .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
                            {
                                win.focus_path_row(&cell.path());
                            }
                        };
                        // The field shows the name as text, so an unchanged field is
                        // compared with that text: a name that is not UTF-8 is not
                        // renamed to its lossy display form.
                        let Some(old_name) =
                            path.file_name().map(|n| n.to_string_lossy().into_owned())
                        else {
                            focus_row_on_cancel(&obj_for_notify);
                            obj_for_notify.emit_by_name::<()>("cancel", &[]);
                            return;
                        };
                        let new_text = label.text().to_string();
                        let new_name = new_text.trim();
                        if new_name.is_empty() || new_name == old_name {
                            label.set_text(&old_name);
                            focus_row_on_cancel(&obj_for_notify);
                            obj_for_notify.emit_by_name::<()>("cancel", &[]);
                        } else {
                            obj_for_notify.emit_by_name::<()>("commit", &[&new_name.to_owned()]);
                        }
                    }
                });
            }
        }

        fn dispose(&self) {
            self.display_widget().unparent();
            if let Some((pop, _)) = self.popover.borrow_mut().take() {
                pop.unparent();
            }
        }
    }

    impl WidgetImpl for DrakeNameCell {}

    fn apply_selection(label: &gtk4::EditableLabel, mode: SelectMode) {
        let text = label.text().to_string();
        let len = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
        let end = match mode {
            SelectMode::All => len,
            SelectMode::Stem => std::path::Path::new(&text).file_stem().map_or(len, |s| {
                i32::try_from(s.to_string_lossy().chars().count()).unwrap_or(i32::MAX)
            }),
        };
        label.select_region(0, end);
    }
}

glib::wrapper! {
    pub struct DrakeNameCell(ObjectSubclass<imp::DrakeNameCell>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for DrakeNameCell {
    fn default() -> Self {
        Self::new()
    }
}

impl DrakeNameCell {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn new_grid() -> Self {
        glib::Object::builder().property("grid", true).build()
    }

    pub fn set_text(&self, text: &str) {
        if let Some(label) = self.imp().grid_label.get() {
            label.set_text(text);
        } else if let Some(label) = self.imp().label.get() {
            label.set_text(text);
        }
    }

    pub fn set_search_hits(&self, ranges: &[(u32, u32)]) {
        let Some(label) = self.imp().grid_label.get() else {
            return;
        };
        let attrs = gtk4::pango::AttrList::new();
        attrs.insert(gtk4::pango::AttrInt::new_insert_hyphens(false));
        let accent = super::detail_row::palette(label.color()).1;
        super::detail_row::insert_hits(&attrs, ranges, accent);
        label.set_attributes(Some(&attrs));
    }

    pub fn set_max_width_chars(&self, chars: i32) {
        self.imp()
            .display_widget()
            .set_property("max-width-chars", chars);
    }

    pub fn set_width_budget(&self, chars: i32) {
        self.imp()
            .display_widget()
            .set_property("width-chars", chars);
        self.imp()
            .display_widget()
            .set_property("max-width-chars", chars);
    }

    /// Keep grid labels to two centered wrapped lines with end ellipsis; this
    /// also prevents one long filename from forcing the entire grid column wide.
    /// `GtkEditableLabel` hides its display label in an internal stack, so style
    /// that label through the widget tree without changing the editing widget.
    pub fn set_grid_name_style(&self) {
        fn walk(w: &gtk4::Widget) {
            if let Some(label) = w.downcast_ref::<gtk4::Label>() {
                label.set_wrap(true);
                label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                label.set_lines(2);
                label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                label.set_justify(gtk4::Justification::Center);
                // A filename is an identifier; inserted hyphens can change how it reads.
                let attrs = gtk4::pango::AttrList::new();
                attrs.insert(gtk4::pango::AttrInt::new_insert_hyphens(false));
                label.set_attributes(Some(&attrs));
                return;
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                walk(&c);
                child = c.next_sibling();
            }
        }
        walk(self.imp().display_widget());
    }

    pub fn set_path(&self, path: PathBuf) {
        *self.imp().path.borrow_mut() = path;
    }

    pub fn path(&self) -> PathBuf {
        self.imp().path.borrow().clone()
    }

    pub fn editing_inline(&self) -> bool {
        self.imp()
            .label
            .get()
            .is_some_and(gtk4::EditableLabel::is_editing)
    }

    pub fn is_editing(&self) -> bool {
        self.imp()
            .label
            .get()
            .is_some_and(gtk4::EditableLabel::is_editing)
            || self.imp().popover.borrow().is_some()
    }

    pub fn begin_rename(&self, mode: SelectMode) {
        {
            if self.imp().grid.get() {
                self.begin_rename_popover(mode);
                return;
            }
        }
        let label = self.imp().label.get().expect("inline rename label");
        self.imp().select_mode.set(mode);
        self.imp().programmatic_edit.set(true);
        label.set_focusable(true);
        label.set_can_focus(true);
        label.set_focus_on_click(true);
        label.set_can_target(true);
        label.start_editing();
        label.grab_focus();
    }

    pub fn stop_editing(&self, commit: bool) {
        if self.imp().popover.borrow().is_some() {
            self.finish_popover(!commit);
            return;
        }
        if let Some(label) = self.imp().label.get() {
            label.stop_editing(commit);
        }
    }

    fn begin_rename_popover(&self, mode: SelectMode) {
        use gtk4::prelude::EditableExt;
        let imp = self.imp();
        if imp.popover.borrow().is_some() {
            return;
        }
        let name = imp
            .grid_label
            .get()
            .expect("grid rename label")
            .text()
            .to_string();

        fn chars_budget(s: &str) -> i32 {
            i32::try_from(s.chars().count())
                .unwrap_or(i32::MAX)
                .saturating_add(2)
                .clamp(12, 80)
        }
        let entry = gtk4::Entry::new();
        entry.set_text(&name);
        entry.set_width_chars(chars_budget(&name));
        entry.connect_changed(|e| {
            let want = chars_budget(&e.text());
            if e.width_chars() != want {
                e.set_width_chars(want);
            }
        });

        let pop = gtk4::Popover::new();
        #[cfg(feature = "test-hooks")]
        crate::window::lifecycle::component("rename-popover", &pop);
        pop.add_css_class("drake-rename");
        pop.set_child(Some(&entry));
        pop.set_parent(self);
        pop.set_autohide(true);

        if let Some(win) = self
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
        {
            win.route_popover_keys(&pop);
        }

        let cell = self.clone();
        pop.connect_closed(move |_| cell.finish_popover(false));

        *imp.popover.borrow_mut() = Some((pop.clone(), entry.clone()));
        pop.popup();
        entry.grab_focus();
        let len = i32::try_from(name.chars().count()).unwrap_or(i32::MAX);
        let end = match mode {
            SelectMode::All => len,
            SelectMode::Stem => std::path::Path::new(&name).file_stem().map_or(len, |s| {
                i32::try_from(s.to_string_lossy().chars().count()).unwrap_or(i32::MAX)
            }),
        };
        glib::idle_add_local_once(move || {
            entry.select_region(0, end);
        });
    }

    fn finish_popover(&self, cancelled: bool) {
        use gtk4::prelude::EditableExt;
        let imp = self.imp();
        let Some((pop, entry)) = imp.popover.borrow_mut().take() else {
            return;
        };
        tracing::debug!(cancelled, cell = %self.path().display(), "finish_popover");
        let new_text = entry.text().trim().to_string();
        pop.popdown();
        // Defer unparenting until the popover's close signal has finished.
        glib::idle_add_local_once(move || pop.unparent());

        let focus_row = |cell: &Self| {
            if let Some(win) = cell
                .root()
                .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
            {
                win.focus_path_row(&cell.path());
            }
        };
        // The entry was filled with the name as text; see the label edit.
        let old_name = self
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        if cancelled || new_text.is_empty() || old_name.is_none_or(|old| new_text == old) {
            focus_row(self);
            self.emit_by_name::<()>("cancel", &[]);
        } else {
            self.emit_by_name::<()>("commit", &[&new_text]);
        }
    }

    pub fn connect_commit<F: Fn(&Self, &str) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("commit", false, move |args| {
            let cell = args[0].get::<Self>().unwrap();
            let name = args[1].get::<String>().unwrap();
            f(&cell, &name);
            None
        })
    }

    pub fn center_label(&self) {
        self.imp().display_widget().set_property("xalign", 0.5_f32);
    }

    #[allow(dead_code)]
    pub fn connect_cancel<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("cancel", false, move |args| {
            let cell = args[0].get::<Self>().unwrap();
            f(&cell);
            None
        })
    }
}
