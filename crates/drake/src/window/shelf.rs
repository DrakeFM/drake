use std::path::PathBuf;
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use super::{shelf_height, DrakeWindow, ShelfOrigin, TransferOrigin};
use crate::core::Command;
use crate::strings;

pub struct ShelfActions {
    pub transfer: Box<dyn Fn(bool, Option<PathBuf>)>,
    pub clear: Box<dyn Fn()>,
    pub remove: Box<dyn Fn(PathBuf)>,
    pub add: Box<dyn Fn(Vec<PathBuf>)>,
    /// A middle click on an item: a folder opens in a new tab.
    pub open_tab: Box<dyn Fn(PathBuf)>,
}

pub struct Shelf {
    root: gtk4::Box,
    content: gtk4::Box,
    list: gtk4::ListBox,
    strip: gtk4::Box,
    count: gtk4::Label,
    buttons: [gtk4::Button; 3],
    actions: Rc<ShelfActions>,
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

        Shelf {
            root,
            content,
            list,
            strip,
            count,
            buttons: [copy_btn, move_btn, clear_btn],
            actions,
        }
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

    pub fn set_items(&self, paths: &[PathBuf]) {
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
        for path in paths {
            self.list.append(&item_row(path, &self.actions));
        }
        self.count.set_text(&if paths.is_empty() {
            strings::MSG_SHELF_EMPTY_HINT.to_string()
        } else {
            strings::msg_shelf_count(paths.len())
        });
        for b in &self.buttons {
            b.set_sensitive(!paths.is_empty());
        }
        self.content.set_visible(!paths.is_empty());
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
        if let Some(shelf) = self.imp().shelf.borrow().as_ref() {
            shelf.set_items(paths);
        }
        self.apply_shelf_layout();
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

    let row = gtk4::ListBoxRow::new();
    row.add_css_class("shelf-row");
    row.set_child(Some(&overlay));
    row.set_activatable(false);
    row.set_focusable(false);
    row.set_tooltip_text(Some(&path.display().to_string()));
    row
}
