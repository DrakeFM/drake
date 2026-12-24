use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use super::{shelf_height, DrakeWindow, ShelfOrigin, TransferOrigin};
use crate::core::Command;
use crate::strings;

/// Opens the shelf's menu: an item's (`Some`) or the empty area's, at a
/// point of the clicked widget.
pub type MenuAt = Box<dyn Fn(Option<PathBuf>, &gtk4::Widget, f64, f64)>;

pub struct ShelfActions {
    pub transfer: Box<dyn Fn(bool, Option<PathBuf>)>,
    pub clear: Box<dyn Fn()>,
    pub remove: Box<dyn Fn(PathBuf)>,
    pub add: Box<dyn Fn(Vec<PathBuf>)>,
    /// A middle click on an item: a folder opens in a new tab.
    pub open_tab: Box<dyn Fn(PathBuf)>,
    /// A right click: the menu of an item or of the empty area.
    pub menu: MenuAt,
}

pub struct Shelf {
    root: gtk4::Box,
    content: gtk4::Box,
    list: gtk4::ListBox,
    strip: gtk4::Box,
    count: gtk4::Label,
    buttons: [gtk4::Button; 3],
    actions: Rc<ShelfActions>,
    /// The listed paths, one per row of `list`, in row order.
    paths: RefCell<Vec<PathBuf>>,
}

/// Where keyboard focus goes after the shelf's rows were rebuilt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowFocus {
    /// No shelf row had focus.
    Untouched,
    /// Focus stayed in the shelf, on this row.
    Row(usize),
    /// The focused row went and no row is left.
    Lost,
}

/// The row that takes focus after a rebuild: the row that had it (`had`)
/// keeps its index, clamped to the new length; nothing is left in an
/// empty shelf.
pub fn refocus_row(had: Option<usize>, len: usize) -> RowFocus {
    match had {
        None => RowFocus::Untouched,
        Some(_) if len == 0 => RowFocus::Lost,
        Some(i) => RowFocus::Row(i.min(len - 1)),
    }
}

fn icon_button(icon: &str, label: &str) -> gtk4::Button {
    let b = gtk4::Button::from_icon_name(icon);
    b.set_tooltip_text(Some(label));
    b.add_css_class("flat");
    b.add_css_class("shelf-button");
    b.set_focusable(false);
    b
}

impl Shelf {
    pub fn new(actions: ShelfActions) -> Self {
        let actions = Rc::new(actions);
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.add_css_class("shelf");

        let copy_btn = icon_button("edit-copy-symbolic", strings::LBL_SHELF_COPY_HERE);
        let move_btn = icon_button("edit-cut-symbolic", strings::LBL_SHELF_MOVE_HERE);
        let clear_btn = icon_button("edit-clear-all-symbolic", strings::LBL_SHELF_CLEAR);
        clear_btn.add_css_class("shelf-clear");
        {
            let a = actions.clone();
            copy_btn.connect_clicked(move |_| (a.transfer)(false, None));
            let a = actions.clone();
            move_btn.connect_clicked(move |_| (a.transfer)(true, None));
            let a = actions.clone();
            clear_btn.connect_clicked(move |_| (a.clear)());
        }
        let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
        bar.add_css_class("shelf-bar");
        bar.append(&copy_btn);
        bar.append(&move_btn);
        let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        bar.append(&spacer);
        bar.append(&clear_btn);

        let list = gtk4::ListBox::new();
        list.set_selection_mode(gtk4::SelectionMode::None);
        list.add_css_class("shelf-list");
        list.set_focusable(false);
        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&list));

        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        content.append(&bar);
        content.append(&scroll);
        content.set_vexpand(true);
        content.set_visible(false);

        let title = gtk4::Label::new(Some(strings::LBL_SHELF));
        title.add_css_class("shelf-strip-label");
        title.set_xalign(0.0);
        title.set_hexpand(true);
        let count = gtk4::Label::new(Some(strings::MSG_SHELF_EMPTY_HINT));
        count.add_css_class("shelf-strip-label");
        count.add_css_class("shelf-count");
        count.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        strip.add_css_class("shelf-strip");
        strip.add_css_class("bottom-strip");
        strip.append(&title);
        strip.append(&count);

        let bottom_bar = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        bottom_bar.add_css_class("shelf-bottom-bar");
        bottom_bar.append(&strip);
        root.append(&content);
        root.append(&bottom_bar);

        // Adding never moves or copies anything, so the drop offers COPY only —
        // a MOVE answer could tell a foreign source app to delete its files.
        let drop = gtk4::DropTarget::new(
            gtk4::gdk::FileList::static_type(),
            gtk4::gdk::DragAction::COPY,
        );
        {
            // The controller lives on `root`: its handlers hold `root` weakly,
            // or root → controller → handler → root is a cycle that keeps the
            // whole shelf alive after its window is gone.
            let root_hover = root.downgrade();
            drop.connect_enter(move |_, _, _| {
                if let Some(root) = root_hover.upgrade() {
                    root.add_css_class("drop-hover");
                }
                gtk4::gdk::DragAction::COPY
            });
            let root_hover = root.downgrade();
            drop.connect_leave(move |_| {
                if let Some(root) = root_hover.upgrade() {
                    root.remove_css_class("drop-hover");
                }
            });
            let root_hover = root.downgrade();
            let a = actions.clone();
            drop.connect_drop(move |target, value, _, _| {
                if let Some(root) = root_hover.upgrade() {
                    root.remove_css_class("drop-hover");
                }
                let Some((paths, _)) = crate::window::views::drop_paths(target, value) else {
                    return false;
                };
                (a.add)(paths);
                true
            });
        }
        root.add_controller(drop);
        {
            // The empty area's menu: rows claim their own right click first.
            let menu = gtk4::GestureClick::new();
            menu.set_button(3);
            let a = actions.clone();
            menu.connect_released(move |gesture, _, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(widget) = gesture.widget() {
                    (a.menu)(None, &widget, x, y);
                }
            });
            root.add_controller(menu);
        }

        Shelf {
            root,
            content,
            list,
            strip,
            count,
            buttons: [copy_btn, move_btn, clear_btn],
            actions,
            paths: RefCell::new(Vec::new()),
        }
    }

    pub fn list(&self) -> &gtk4::ListBox {
        &self.list
    }

    /// The path of `row` when it is one of the shelf's rows.
    pub fn path_of_row(&self, row: &gtk4::ListBoxRow) -> Option<PathBuf> {
        if row.parent().as_ref() != Some(self.list.upcast_ref::<gtk4::Widget>()) {
            return None;
        }
        let index = usize::try_from(row.index()).ok()?;
        let path = self.paths.borrow().get(index).cloned();
        if path.is_none() {
            tracing::warn!(
                index,
                rows = self.paths.borrow().len(),
                "shelf: a row without a path"
            );
        }
        path
    }

    /// The index of the shelf row that holds keyboard focus.
    fn focused_index(&self) -> Option<usize> {
        let focus = self.list.root().and_then(|r| r.focus())?;
        let row = if let Ok(row) = focus.clone().downcast::<gtk4::ListBoxRow>() {
            row
        } else {
            focus
                .ancestor(gtk4::ListBoxRow::static_type())?
                .downcast::<gtk4::ListBoxRow>()
                .ok()?
        };
        if row.parent().as_ref() != Some(self.list.upcast_ref::<gtk4::Widget>()) {
            return None;
        }
        usize::try_from(row.index()).ok()
    }

    /// Focuses the row at `index`, clamped to the last row.
    pub fn focus_row(&self, index: usize) -> bool {
        let len = self.paths.borrow().len();
        let Some(last) = len.checked_sub(1) else {
            return false;
        };
        let target = i32::try_from(index.min(last)).unwrap_or(i32::MAX);
        self.list
            .row_at_index(target)
            .is_some_and(|row| row.grab_focus())
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn strip(&self) -> &gtk4::Box {
        &self.strip
    }

    pub fn is_open(&self) -> bool {
        self.content.is_visible()
    }

    /// Lists `paths`; a shelf row that had focus hands it to the row now at
    /// its index, and the result says where focus went.
    pub fn set_items(&self, paths: &[PathBuf]) -> RowFocus {
        if self.paths.borrow().as_slice() == paths {
            return RowFocus::Untouched;
        }
        let had = self.focused_index();
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
        for path in paths {
            self.list.append(&item_row(path, &self.actions));
        }
        *self.paths.borrow_mut() = paths.to_vec();
        self.count.set_text(&if paths.is_empty() {
            strings::MSG_SHELF_EMPTY_HINT.to_string()
        } else {
            strings::msg_shelf_count(paths.len())
        });
        for b in &self.buttons {
            b.set_sensitive(!paths.is_empty());
        }
        self.content.set_visible(!paths.is_empty());
        let focus = refocus_row(had, paths.len());
        if let RowFocus::Row(i) = focus {
            let landed = self.focus_row(i);
            tracing::debug!(had = ?had, row = i, landed, "shelf: focus kept on the row at its index after the rows changed");
            if !landed {
                tracing::warn!(
                    row = i,
                    rows = paths.len(),
                    "shelf: the row to keep focus on did not take it"
                );
            }
        }
        focus
    }
}

impl DrakeWindow {
    pub(crate) fn shelf_add(&self, paths: Vec<PathBuf>, origin: ShelfOrigin) {
        if paths.is_empty() {
            return;
        }
        tracing::debug!(?origin, n = paths.len(), "shelf: add");
        self.dispatch(Command::ShelfAdd {
            window_id: self.window_id(),
            paths,
        });
    }

    pub(super) fn on_shelf_changed(&self, paths: &[PathBuf]) {
        let focus = self
            .imp()
            .shelf
            .borrow()
            .as_ref()
            .map_or(RowFocus::Untouched, |shelf| shelf.set_items(paths));
        self.apply_shelf_layout();
        if focus == RowFocus::Lost {
            // The shelf emptied under the keyboard: back to the end of the
            // sidebar's list, where Down from it would have entered the shelf.
            let landed = self
                .imp()
                .sidebar
                .borrow()
                .as_ref()
                .and_then(|s| super::focus::last_row(s.widget()))
                .is_some_and(|row| row.grab_focus());
            tracing::debug!(
                landed,
                "shelf: emptied with focus on it, focus to the sidebar's last row"
            );
        }
    }

    /// The shelf item that holds keyboard focus.
    pub(crate) fn focused_shelf_item(&self) -> Option<PathBuf> {
        let focus = gtk4::prelude::GtkWindowExt::focus(self)?;
        let row = focus.downcast_ref::<gtk4::ListBoxRow>()?;
        self.imp().shelf.borrow().as_ref()?.path_of_row(row)
    }

    /// The shelf's list when it shows rows, for the sidebar's focus cycle.
    pub(super) fn shelf_rows_list(&self) -> Option<gtk4::ListBox> {
        let shelf = self.imp().shelf.borrow();
        let shelf = shelf.as_ref()?;
        (shelf.is_open() && shelf.list().first_child().is_some()).then(|| shelf.list().clone())
    }

    pub(super) fn shelf_transfer(&self, is_move: bool, only: Option<PathBuf>) {
        let paths = match only {
            Some(p) => vec![p],
            None => self.core().borrow().shelf.clone(),
        };
        let dest = self.imp().tab().dir_model.current_path();
        let sources = super::filter_transfer_sources(paths, &dest, is_move);
        tracing::debug!(is_move, n = sources.len(), ?dest, "shelf: transfer here");
        if sources.is_empty() {
            return;
        }
        let after = crate::config::shelf_after(is_move);
        self.copy_or_move_with_conflicts(sources, dest, is_move, TransferOrigin::Shelf(after));
    }

    /// Runs a `shelf.*` action: on `item` for the ones acting on one entry,
    /// on the whole shelf for the others. False when there is nothing to act
    /// on.
    pub(super) fn run_shelf_action(&self, action: &str, item: Option<PathBuf>) -> bool {
        let empty = self.core().borrow().shelf.is_empty();
        tracing::debug!(action, ?item, empty, "shelf: action");
        match (action, item) {
            ("shelf.remove", Some(path)) => {
                self.dispatch(Command::ShelfRemove {
                    window_id: self.window_id(),
                    paths: vec![path],
                });
                true
            }
            ("shelf.copy-here", Some(path)) => {
                self.shelf_transfer(false, Some(path));
                true
            }
            ("shelf.move-here", Some(path)) => {
                self.shelf_transfer(true, Some(path));
                true
            }
            ("shelf.copy-all-here", _) if !empty => {
                self.shelf_transfer(false, None);
                true
            }
            ("shelf.move-all-here", _) if !empty => {
                self.shelf_transfer(true, None);
                true
            }
            ("shelf.clear", _) if !empty => {
                self.confirm_shelf_clear();
                true
            }
            (action, item) => {
                tracing::debug!(action, ?item, empty, "shelf: action has nothing to act on");
                false
            }
        }
    }

    /// Whether a `shelf.*` action has something to act on where focus is.
    pub(crate) fn shelf_action_applies(&self, action: &str) -> bool {
        match action {
            "shelf.remove" | "shelf.copy-here" | "shelf.move-here" => {
                self.focused_shelf_item().is_some()
            }
            _ => !self.core().borrow().shelf.is_empty(),
        }
    }

    /// The menu of the focused shelf item, below its row.
    pub(super) fn present_shelf_menu_at_focus(&self, item: PathBuf) {
        let Some(row) = gtk4::prelude::GtkWindowExt::focus(self) else {
            return;
        };
        self.present_shelf_menu(Some(item), &row, 8.0, f64::from(row.height()));
    }

    /// The shelf's menu: an item's own actions (`item`), then those of the
    /// whole shelf, at (`x`, `y`) of `at`. The menu's ids are the actions'
    /// names, so it runs exactly what their keys run.
    pub(super) fn present_shelf_menu(
        &self,
        item: Option<PathBuf>,
        at: &gtk4::Widget,
        x: f64,
        y: f64,
    ) {
        use crate::window::popup::list::{List, Row, RowState};
        use crate::window::popup::menu::Menu;

        let Some(anchor) = self
            .imp()
            .shelf
            .borrow()
            .as_ref()
            .map(|s| s.widget().clone())
        else {
            return;
        };
        let Some(point) = at.compute_point(&anchor, &super::graphene_point(x, y)) else {
            return;
        };
        let empty = self.core().borrow().shelf.is_empty();
        let whole = |row: Row| {
            if empty {
                row.state(RowState::Disabled)
            } else {
                row
            }
        };
        // The hints name the keys in the shelf, where the actions run.
        let row = |id: &str, label: &str| {
            let row = Row::new(id, label);
            match crate::window::keys::hint(id, "sidebar") {
                Some(hint) => row.accel(hint),
                None => row,
            }
        };
        let mut list = List::menu();
        if item.is_some() {
            list = list
                .row(row("shelf.copy-here", strings::LBL_SHELF_COPY_HERE))
                .row(row("shelf.move-here", strings::LBL_SHELF_MOVE_HERE))
                .row(row("shelf.remove", strings::LBL_SHELF_REMOVE))
                .rule();
        }
        list = list
            .row(whole(row(
                "shelf.copy-all-here",
                strings::LBL_SHELF_COPY_ALL_HERE,
            )))
            .row(whole(row(
                "shelf.move-all-here",
                strings::LBL_SHELF_MOVE_ALL_HERE,
            )))
            .row(whole(row("shelf.clear", strings::LBL_SHELF_CLEAR_MENU)));
        let prior_focus = gtk4::prelude::GtkWindowExt::focus(self);
        tracing::debug!(
            window_id = self.window_id(),
            ?item,
            empty,
            "shelf: menu opened"
        );
        let win = self.downgrade();
        let win_close = self.downgrade();
        Menu::new(list)
            .on_activate(move |id| {
                let Some(win) = win.upgrade() else { return };
                // Runs after the menu closed and focus went back, so a removed
                // row hands focus on and a confirmation takes it from there.
                let id = id.to_string();
                let item = item.clone();
                let win = win.downgrade();
                glib::idle_add_local_once(move || {
                    let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                        return;
                    };
                    tracing::debug!(action = %id, "shelf: menu row chosen");
                    win.run_shelf_action(&id, item);
                });
            })
            .on_close(move || {
                let Some(win) = win_close.upgrade() else {
                    return;
                };
                if let Some(w) = prior_focus.as_ref().filter(|w| w.root().is_some()) {
                    w.grab_focus();
                } else if prior_focus.is_some() {
                    tracing::debug!(
                        window_id = win.window_id(),
                        "shelf: the focused widget went while the menu was open"
                    );
                }
            })
            .present(&anchor, f64::from(point.x()), f64::from(point.y()));
    }

    pub(super) fn confirm_shelf_clear(&self) {
        let n = self.core().borrow().shelf.len();
        if n == 0 {
            return;
        }
        use crate::window::popup::{actions::Role, stack::Stack, Body, Surface};
        let win = self.downgrade();
        Surface::centred(strings::msg_shelf_clear(n))
            .body(Body::Stack(
                Stack::new().prose(strings::MSG_SHELF_CLEAR_DETAIL),
            ))
            .action_close(Role::Cancel, strings::LBL_CANCEL)
            .default()
            .action(Role::Destructive, strings::LBL_SHELF_CLEAR, move || {
                let Some(win) = win.upgrade() else { return };
                tracing::debug!("shelf: cleared by the user");
                win.dispatch(Command::ShelfClear {
                    window_id: win.window_id(),
                });
            })
            .present(self);
    }

    pub(super) fn offer_shelf_restore(&self, paths: Vec<PathBuf>) {
        let undo = crate::config::shelf_undo();
        let others = self.core().borrow().shelf.len();
        tracing::debug!(?undo, n = paths.len(), others, "shelf: undo restore");
        match undo {
            crate::config::ShelfUndo::Leave => {}
            crate::config::ShelfUndo::Ask if others > 0 => self.ask_shelf_restore(paths, others),
            _ => self.restore_shelf_entries(paths),
        }
    }

    fn restore_shelf_entries(&self, paths: Vec<PathBuf>) {
        let n = paths.len();
        self.dispatch(Command::ShelfAdd {
            window_id: self.window_id(),
            paths: paths.clone(),
        });
        let win = self.downgrade();
        self.show_status_action(
            &strings::msg_shelf_restored(n),
            tracing::Level::INFO,
            strings::LBL_SHELF_RESTORE_UNDO,
            move || {
                if let Some(win) = win.upgrade() {
                    tracing::debug!(n = paths.len(), "shelf: restored entries removed again");
                    win.dispatch(Command::ShelfRemove {
                        window_id: win.window_id(),
                        paths: paths.clone(),
                    });
                }
            },
        );
    }

    fn ask_shelf_restore(&self, paths: Vec<PathBuf>, others: usize) {
        use crate::window::popup::{actions::Role, stack::Stack, Body, Surface};
        let lines: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        let win = self.downgrade();
        Surface::centred(strings::msg_shelf_restore_ask(paths.len()))
            .body(Body::Stack(
                Stack::new()
                    .prose(strings::msg_shelf_restore_ask_detail(others))
                    .paths(lines, None),
            ))
            .action_close(Role::Cancel, strings::LBL_SHELF_LEAVE_AS_IS)
            .action(Role::Primary, strings::LBL_SHELF_ADD_BACK, move || {
                let Some(win) = win.upgrade() else { return };
                tracing::debug!(n = paths.len(), "shelf: undone entries added back");
                win.dispatch(Command::ShelfAdd {
                    window_id: win.window_id(),
                    paths: paths.clone(),
                });
            })
            .present(self);
    }

    pub(super) fn apply_shelf_layout(&self) {
        let Some(split) = self.imp().shelf_split.borrow().clone() else {
            return;
        };
        let open = self
            .imp()
            .shelf
            .borrow()
            .as_ref()
            .is_some_and(Shelf::is_open);
        if open {
            split.remove_css_class("shelf-empty");
        } else {
            split.add_css_class("shelf-empty");
        }
        let total = split.height();
        if total <= 0 {
            return;
        }
        self.imp().shelf_split_total.set(total);
        let target = if open {
            total - shelf_height::height()
        } else {
            split.max_position()
        };
        let pos = target.clamp(split.min_position(), split.max_position());
        if split.position() != pos {
            self.imp().shelf_split_applying.set(true);
            split.set_position(pos);
            self.imp().shelf_split_applying.set(false);
        }
    }

    pub(super) fn on_shelf_split_moved(&self) {
        if self.imp().shelf_split_applying.get() {
            return;
        }
        let Some(split) = self.imp().shelf_split.borrow().clone() else {
            return;
        };
        let total = split.height();
        if total != self.imp().shelf_split_total.get() {
            return; // A resize: the max-position notify reapplies the layout.
        }
        if !self
            .imp()
            .shelf
            .borrow()
            .as_ref()
            .is_some_and(Shelf::is_open)
        {
            self.apply_shelf_layout();
            return;
        }
        let px = total - split.position();
        if let Some(id) = self.imp().shelf_height_debounce.borrow_mut().take() {
            id.remove();
        }
        let win = self.downgrade();
        let id = glib::timeout_add_local_once(super::preview_width::SAVE_DEBOUNCE, move || {
            let Some(win) = win.upgrade() else { return };
            *win.imp().shelf_height_debounce.borrow_mut() = None;
            shelf_height::user_set(px, win.window_id());
        });
        *self.imp().shelf_height_debounce.borrow_mut() = Some(id);
    }

    pub(super) fn update_shelf_ceiling(&self) {
        let h = self
            .imp()
            .sidebar
            .borrow()
            .as_ref()
            .map_or(0, super::sidebar::Sidebar::entries_height);
        if let Some(scroll) = self.imp().sidebar_scroll.borrow().as_ref() {
            if scroll.min_content_height() != h {
                tracing::debug!(px = h, "shelf: ceiling below the sidebar entries");
                scroll.set_min_content_height(h);
            }
        }
    }

    pub(super) fn start_shelf(&self) {
        let win = self.downgrade();
        shelf_height::load_once(self.window_id(), move || {
            if let Some(win) = win.upgrade() {
                win.apply_shelf_layout();
            }
        });
        let (tx, rx) = async_channel::bounded(1);
        self.submit_effect(
            crate::core::effect::Priority::Background,
            crate::core::effect::EffectKind::Listing,
            None,
            "shelf load".to_string(),
            async move {
                let loaded = tokio::task::spawn_blocking(|| {
                    (crate::ops::shelf::shelf_file(), crate::ops::shelf::load())
                })
                .await
                .unwrap_or_default();
                let _ = tx.send(loaded).await;
                crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
            },
        );
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok((file, paths)) = rx.recv().await else {
                return;
            };
            let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                return;
            };
            tracing::debug!(items = paths.len(), "shelf: loaded");
            win.dispatch(Command::ShelfSync {
                window_id: win.window_id(),
                paths,
            });
            if let Some(file) = file {
                win.watch_shelf_store(&file);
            }
        });
    }

    fn watch_shelf_store(&self, file: &std::path::Path) {
        use gtk4::gio::prelude::*;
        let monitor = match gtk4::gio::File::for_path(file).monitor_file(
            gtk4::gio::FileMonitorFlags::NONE,
            gtk4::gio::Cancellable::NONE,
        ) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(
                    "Couldn't watch the shelf for other windows: {}",
                    e.message()
                );
                return;
            }
        };
        monitor.set_rate_limit(100);
        let win = self.downgrade();
        monitor.connect_changed(move |_, _, _, event| {
            use gtk4::gio::FileMonitorEvent as E;
            if !matches!(
                event,
                E::Changed | E::ChangesDoneHint | E::Created | E::Deleted | E::Renamed | E::MovedIn
            ) {
                return;
            }
            if let Some(win) = win.upgrade() {
                win.reload_shelf();
            }
        });
        *self.imp().shelf_monitor.borrow_mut() = Some(monitor);
    }

    fn reload_shelf(&self) {
        let (tx, rx) = async_channel::bounded(1);
        self.submit_effect(
            crate::core::effect::Priority::Background,
            crate::core::effect::EffectKind::Listing,
            None,
            "shelf load".to_string(),
            async move {
                let paths = tokio::task::spawn_blocking(crate::ops::shelf::load)
                    .await
                    .unwrap_or_default();
                let _ = tx.send(paths).await;
                crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
            },
        );
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(paths) = rx.recv().await else { return };
            let Some(win) = win.upgrade() else { return };
            win.dispatch(Command::ShelfSync {
                window_id: win.window_id(),
                paths,
            });
        });
    }
}

fn item_row(path: &std::path::Path, actions: &Rc<ShelfActions>) -> gtk4::ListBoxRow {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let (content_type, _) = gtk4::gio::content_type_guess(Some(&name), None::<&[u8]>);
    let icon = gtk4::Image::from_gicon(&gtk4::gio::content_type_get_icon(&content_type));
    let label = gtk4::Label::new(Some(&name));
    label.set_xalign(0.0);
    label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    hbox.add_css_class("shelf-row-content");
    hbox.append(&icon);
    hbox.append(&label);

    let copy_btn = icon_button("edit-copy-symbolic", strings::LBL_SHELF_COPY_HERE);
    let move_btn = icon_button("edit-cut-symbolic", strings::LBL_SHELF_MOVE_HERE);
    let remove_btn = icon_button("window-close-symbolic", strings::LBL_SHELF_REMOVE);
    for (button, run) in [(&copy_btn, 0), (&move_btn, 1), (&remove_btn, 2)] {
        let a = actions.clone();
        let p = path.to_path_buf();
        button.connect_clicked(move |_| match run {
            0 => (a.transfer)(false, Some(p.clone())),
            1 => (a.transfer)(true, Some(p.clone())),
            _ => (a.remove)(p.clone()),
        });
    }
    let overlay_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
    overlay_bar.add_css_class("shelf-row-actions");
    overlay_bar.set_valign(gtk4::Align::Center);
    overlay_bar.append(&copy_btn);
    overlay_bar.append(&move_btn);
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    overlay_bar.append(&spacer);
    overlay_bar.append(&remove_btn);

    let overlay = gtk4::Overlay::new();
    overlay.set_child(Some(&hbox));
    overlay.add_overlay(&overlay_bar);
    {
        let middle = gtk4::GestureClick::new();
        middle.set_button(2);
        let a = actions.clone();
        let p = path.to_path_buf();
        middle.connect_released(move |gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            (a.open_tab)(p.clone());
        });
        overlay.add_controller(middle);
    }
    {
        let menu = gtk4::GestureClick::new();
        menu.set_button(3);
        let a = actions.clone();
        let p = path.to_path_buf();
        menu.connect_released(move |gesture, _, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            if let Some(widget) = gesture.widget() {
                (a.menu)(Some(p.clone()), &widget, x, y);
            }
        });
        overlay.add_controller(menu);
    }

    // Rows take keyboard focus: the sidebar's focus cycle runs on into them.
    // Their buttons stay pointer-only; the keys and the menu reach the same
    // actions.
    let row = gtk4::ListBoxRow::new();
    row.add_css_class("shelf-row");
    row.set_child(Some(&overlay));
    row.set_activatable(false);
    row.set_focusable(true);
    row.set_tooltip_text(Some(&path.display().to_string()));
    row
}

#[cfg(test)]
mod tests {
    use super::{refocus_row, RowFocus};

    #[test]
    fn a_rebuilt_shelf_keeps_focus_at_the_index_or_gives_it_up() {
        assert_eq!(refocus_row(None, 3), RowFocus::Untouched);
        assert_eq!(
            refocus_row(Some(1), 3),
            RowFocus::Row(1),
            "the next item moves up"
        );
        assert_eq!(
            refocus_row(Some(2), 2),
            RowFocus::Row(1),
            "the last item went: the new last"
        );
        assert_eq!(refocus_row(Some(0), 0), RowFocus::Lost);
    }
}
