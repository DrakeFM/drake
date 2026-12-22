use gtk4::prelude::*;
use std::path::PathBuf;

#[derive(Clone)]
pub enum BookmarkEdit {
    Load,
    Add(PathBuf),
    Remove(PathBuf),
    Move {
        path: PathBuf,
        before: Option<PathBuf>,
    },
    Pin {
        paths: Vec<PathBuf>,
        before: Option<PathBuf>,
    },
}

#[derive(Clone, glib::Boxed)]
#[boxed_type(name = "DrakeFavoriteDrag")]
struct FavoriteDrag(PathBuf);

pub struct SidebarData {
    favorites: Vec<(String, PathBuf)>,
    places: Vec<(String, &'static str, PathBuf)>,
    not_pinned: Vec<PathBuf>,
}

impl SidebarData {
    pub(super) fn new(
        favorites: Vec<(String, PathBuf)>,
        missing: &std::collections::HashSet<PathBuf>,
        not_pinned: Vec<PathBuf>,
    ) -> Self {
        SidebarData {
            favorites: favorites
                .into_iter()
                .filter(|(_, p)| !missing.contains(p))
                .collect(),
            places: xdg_entries()
                .into_iter()
                .filter(|(_, _, p)| !missing.contains(p))
                .collect(),
            not_pinned,
        }
    }

    pub fn not_pinned(&self) -> &[PathBuf] {
        &self.not_pinned
    }
}

use crate::window::views::{row_path, set_row_path, DrakeSidebarRow};

pub struct Sidebar {
    list: gtk4::ListBox,
}

impl Sidebar {
    #[cfg(feature = "test-hooks")]
    pub fn favorites(&self) -> Vec<PathBuf> {
        favorite_paths(&self.list)
    }

    pub fn new(navigate: impl Fn(PathBuf) + 'static) -> Self {
        let list = gtk4::ListBox::new();
        list.set_selection_mode(gtk4::SelectionMode::Single);
        list.add_css_class("sidebar");

        list.connect_row_activated(move |_, row| {
            if let Some(path) = row_path(row.upcast_ref::<gtk4::Widget>()) {
                navigate(path);
            }
        });

        list.set_header_func(|row, before| {
            let is_xdg = !row.has_css_class("favorite-row");
            let prev_is_fav = before.is_some_and(|b| b.has_css_class("favorite-row"));
            if is_xdg && prev_is_fav {
                let sep = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
                sep.add_css_class("sidebar-group-header");
                row.set_header(Some(&sep));
            } else {
                row.set_header(None::<&gtk4::Widget>);
            }
        });
        setup_drop_target(&list);

        Self { list }
    }

    pub fn widget(&self) -> &gtk4::ListBox {
        &self.list
    }

    pub fn replace(&self, data: SidebarData) {
        let selected = self
            .list
            .selected_row()
            .and_then(|row| row_path(row.upcast_ref::<gtk4::Widget>()));
        let had_focus = list_rows(&self.list).any(|row| row.has_focus());
        for row in list_rows(&self.list) {
            self.list.remove(&row);
        }
        for (label, path) in data.favorites {
            self.append_favorite_row(&label, path);
        }
        for (label, icon, path) in data.places {
            self.append_xdg_row(&label, icon, &path);
        }
        self.list.invalidate_headers();
        let restore = selected
            .and_then(|path| {
                list_rows(&self.list)
                    .find(|row| row_path(row.upcast_ref::<gtk4::Widget>()).as_ref() == Some(&path))
            })
            .or_else(|| {
                if had_focus {
                    list_rows(&self.list).next()
                } else {
                    None
                }
            });
        if let Some(row) = restore {
            self.list.select_row(Some(&row));
            if had_focus {
                row.grab_focus();
            }
        }
    }

    #[allow(clippy::cast_possible_truncation)] // row bounds are pixel geometry inside the list
    pub fn entries_height(&self) -> i32 {
        list_rows(&self.list)
            .filter_map(|row| row.compute_bounds(&self.list))
            .map(|b| (b.y() + b.height()).ceil() as i32)
            .max()
            .unwrap_or(0)
    }

    pub fn contains(&self, path: &PathBuf) -> bool {
        list_rows(&self.list)
            .any(|r| row_path(r.upcast_ref::<gtk4::Widget>()).as_ref() == Some(path))
    }

    fn append_xdg_row(&self, label: &str, icon: &'static str, path: &std::path::Path) {
        let row = make_row(label, icon);
        set_row_path(&row, path);
        self.list.append(&row);
    }

    fn append_favorite_row(&self, label: &str, path: PathBuf) {
        let row = make_row(label, "folder-symbolic");
        set_row_path(&row, &path);
        row.add_css_class("favorite-row");
        setup_remove_gesture(&row, path.clone());
        setup_reorder_source(&row, path);
        self.list.append(&row);
    }
}

fn setup_reorder_source(row: &DrakeSidebarRow, path: PathBuf) {
    let source = gtk4::DragSource::new();
    source.set_actions(gtk4::gdk::DragAction::MOVE);
    source.connect_prepare(move |_, _, _| {
        Some(gtk4::gdk::ContentProvider::for_value(
            &FavoriteDrag(path.clone()).to_value(),
        ))
    });
    // The icon is captured before the row dims, keeping the drag image full-strength.
    source.connect_drag_begin(|s, _| {
        if let Some(w) = s.widget() {
            let snapshot = gtk4::WidgetPaintable::new(Some(&w)).current_image();
            s.set_icon(Some(&snapshot), 0, 0);
            w.add_css_class("drag-origin");
            tracing::debug!(path = ?row_path(&w), "sidebar: favourite drag begin");
        }
    });
    source.connect_drag_end(|s, _, _| {
        if let Some(w) = s.widget() {
            w.remove_css_class("drag-origin");
            if let Some(list) = w
                .ancestor(gtk4::ListBox::static_type())
                .and_downcast::<gtk4::ListBox>()
            {
                set_reorder_zone(&list, false);
            }
        }
    });
    row.add_controller(source);
}

fn set_reorder_zone(list: &gtk4::ListBox, on: bool) {
    let rows = favorite_rows(list);
    let last = rows.len().saturating_sub(1);
    for (i, r) in rows.iter().enumerate() {
        for (class, wanted) in [
            ("reorder-zone", on),
            ("zone-first", on && i == 0),
            ("zone-last", on && i == last),
        ] {
            if wanted {
                r.add_css_class(class);
            } else {
                r.remove_css_class(class);
            }
        }
    }
}

fn favorite_rows(list: &gtk4::ListBox) -> Vec<gtk4::ListBoxRow> {
    list_rows(list)
        .filter(|r| r.has_css_class("favorite-row"))
        .collect()
}

fn favorite_paths(list: &gtk4::ListBox) -> Vec<PathBuf> {
    favorite_rows(list)
        .iter()
        .filter_map(|r| row_path(r.upcast_ref::<gtk4::Widget>()))
        .collect()
}

/// `None`: no reorder slot here; `Some(before)`: insert before `before`, or at the end.
#[allow(clippy::option_option, clippy::cast_possible_truncation)] // y is a pointer position in the list's pixels
fn reorder_slot(list: &gtk4::ListBox, y: f64) -> Option<Option<PathBuf>> {
    let favorites = favorite_paths(list);
    favorites.last()?;
    let Some(row) = list
        .row_at_y(y as i32)
        .filter(|r| r.has_css_class("favorite-row"))
    else {
        return Some(None);
    };
    let path = row_path(row.upcast_ref::<gtk4::Widget>())?;
    let top_half = row
        .compute_bounds(list)
        .is_none_or(|b| y < f64::from(b.y() + b.height() / 2.0));
    if top_half {
        return Some(Some(path));
    }
    let idx = favorites.iter().position(|p| p == &path)?;
    Some(favorites.get(idx + 1).cloned())
}

fn reorder_is_noop(favorites: &[PathBuf], path: &PathBuf, before: Option<&PathBuf>) -> bool {
    let next = favorites
        .iter()
        .position(|p| p == path)
        .and_then(|i| favorites.get(i + 1));
    before == Some(path) || before == next
}

fn mark_reorder_slot(list: &gtk4::ListBox, before: Option<&PathBuf>) {
    let rows = favorite_rows(list);
    match before {
        Some(b) => {
            if let Some(row) = rows
                .iter()
                .find(|r| row_path(r.upcast_ref::<gtk4::Widget>()).as_ref() == Some(b))
            {
                row.add_css_class("drop-before");
            }
        }
        None => match rows.last() {
            Some(last) => last.add_css_class("drop-after"),
            None => {
                if let Some(first) = list_rows(list).next() {
                    first.add_css_class("drop-before");
                }
            }
        },
    }
}

fn clear_reorder_marks(list: &gtk4::ListBox) {
    for r in list_rows(list) {
        r.remove_css_class("drop-before");
        r.remove_css_class("drop-after");
        r.remove_css_class("drop-hover");
    }
}

enum DropInto {
    Folder(PathBuf),
    Trash,
}

enum FileSlot {
    Into(gtk4::ListBoxRow, DropInto),
    Pin(Option<PathBuf>),
}

const PIN_GAP_FRACTION: f64 = 0.25;

#[allow(clippy::cast_possible_truncation)] // y is a pointer position in the list's pixels
fn file_slot(list: &gtk4::ListBox, y: f64) -> Option<FileSlot> {
    let row = list.row_at_y(y as i32)?;
    let path = row_path(row.upcast_ref::<gtk4::Widget>())?;
    let bounds = row.compute_bounds(list)?;
    let rel = (y - f64::from(bounds.y())) / f64::from(bounds.height()).max(1.0);
    if row.has_css_class("favorite-row") {
        if rel < PIN_GAP_FRACTION {
            return Some(FileSlot::Pin(Some(path)));
        }
        if rel > 1.0 - PIN_GAP_FRACTION {
            let favorites = favorite_paths(list);
            let idx = favorites.iter().position(|p| p == &path)?;
            return Some(FileSlot::Pin(favorites.get(idx + 1).cloned()));
        }
    } else if rel < PIN_GAP_FRACTION
        && list_rows(list)
            .find(|r| !r.has_css_class("favorite-row"))
            .as_ref()
            == Some(&row)
    {
        return Some(FileSlot::Pin(None));
    }
    let into = if trash_files_dir().as_ref() == Some(&path) {
        DropInto::Trash
    } else {
        DropInto::Folder(path)
    };
    Some(FileSlot::Into(row, into))
}

fn is_favorite_drag(t: &gtk4::DropTarget) -> bool {
    t.current_drop()
        .is_some_and(|d| d.formats().contains_type(FavoriteDrag::static_type()))
}

fn setup_drop_target(list: &gtk4::ListBox) {
    use gtk4::gdk::DragAction;
    let drop = gtk4::DropTarget::new(glib::Type::INVALID, DragAction::COPY | DragAction::MOVE);
    drop.set_types(&[
        FavoriteDrag::static_type(),
        gtk4::gdk::FileList::static_type(),
    ]);
    drop.set_preload(true);
    let mark = |t: &gtk4::DropTarget, y: f64| -> DragAction {
        let Some(list) = t.widget().and_downcast::<gtk4::ListBox>() else {
            return DragAction::empty();
        };
        clear_reorder_marks(&list);
        set_reorder_zone(&list, false);
        if is_favorite_drag(t) {
            set_reorder_zone(&list, true);
            let dragged = t.value().and_then(|v| v.get::<FavoriteDrag>().ok());
            if let (Some(FavoriteDrag(path)), Some(before)) = (dragged, reorder_slot(&list, y)) {
                if !reorder_is_noop(&favorite_paths(&list), &path, before.as_ref()) {
                    mark_reorder_slot(&list, before.as_ref());
                }
            }
            return DragAction::MOVE;
        }
        match file_slot(&list, y) {
            Some(FileSlot::Into(row, _)) => {
                row.add_css_class("drop-hover");
                crate::window::views::drop_action(t)
            }
            Some(FileSlot::Pin(before)) => {
                set_reorder_zone(&list, true);
                mark_reorder_slot(&list, before.as_ref());
                DragAction::COPY
            }
            None => DragAction::empty(),
        }
    };
    drop.connect_enter(move |t, _, y| mark(t, y));
    drop.connect_motion(move |t, _, y| mark(t, y));
    drop.connect_leave(|t| {
        if let Some(list) = t.widget().and_downcast::<gtk4::ListBox>() {
            clear_reorder_marks(&list);
            set_reorder_zone(&list, false);
        }
    });
    drop.connect_drop(|t, value, _, y| {
        let Some(list) = t.widget().and_downcast::<gtk4::ListBox>() else { return false };
        clear_reorder_marks(&list);
        set_reorder_zone(&list, false);
        let Some(win) = list.root().and_downcast::<crate::window::DrakeWindow>() else { return false };
        if let Ok(FavoriteDrag(path)) = value.get::<FavoriteDrag>() {
            let Some(before) = reorder_slot(&list, y) else { return false };
            if reorder_is_noop(&favorite_paths(&list), &path, before.as_ref()) {
                tracing::debug!(path = %path.display(), "sidebar: favourite dropped on its own slot");
                return false;
            }
            tracing::debug!(window_id = win.window_id(), path = %path.display(), before = ?before,
                "sidebar: reorder favourite");
            win.request_bookmark_edit(BookmarkEdit::Move { path, before });
            return true;
        }
        let Some((paths, is_move)) = crate::window::views::drop_paths(t, value) else {
            tracing::debug!("sidebar drop: payload had no paths");
            return false;
        };
        match file_slot(&list, y) {
            Some(FileSlot::Into(_, DropInto::Folder(dest))) => {
                tracing::debug!(window_id = win.window_id(), dest = %dest.display(), n = paths.len(), is_move,
                    "sidebar drop: into folder");
                win.drop_files_to(paths, dest, is_move)
            }
            Some(FileSlot::Into(_, DropInto::Trash)) => {
                let trash = trash_files_dir();
                let paths: Vec<PathBuf> = paths
                    .into_iter()
                    .filter(|p| trash.as_ref().is_none_or(|t| !p.starts_with(t)))
                    .collect();
                tracing::debug!(window_id = win.window_id(), n = paths.len(), "sidebar drop: onto Trash");
                win.trash_paths(paths)
            }
            Some(FileSlot::Pin(before)) => {
                tracing::debug!(window_id = win.window_id(), n = paths.len(), before = ?before, "sidebar drop: pin");
                win.request_bookmark_edit(BookmarkEdit::Pin { paths, before });
                true
            }
            None => false,
        }
    });
    list.add_controller(drop);
}

fn setup_remove_gesture(row: &impl IsA<gtk4::Widget>, path: PathBuf) {
    let gesture = gtk4::GestureClick::new();
    gesture.set_button(3);
    gesture.connect_released(move |g, _, x, y| {
        g.set_state(gtk4::EventSequenceState::Claimed);
        let Some(widget) = g.widget() else { return };
        present_favorite_menu(&widget, path.clone(), x, y);
    });
    row.add_controller(gesture);
}

pub(super) fn open_favorite_menu(focus: &gtk4::Widget) -> bool {
    let row = if focus.is::<gtk4::ListBoxRow>() {
        Some(focus.clone())
    } else {
        focus.ancestor(gtk4::ListBoxRow::static_type())
    };
    let Some(row) = row.filter(|r| r.has_css_class("favorite-row")) else {
        return false;
    };
    let Some(path) = row_path(&row) else {
        return false;
    };
    present_favorite_menu(&row, path, 8.0, f64::from(row.height()));
    true
}

fn present_favorite_menu(row: &gtk4::Widget, path: PathBuf, x: f64, y: f64) {
    use crate::window::popup::list::{List, Row};
    use crate::window::popup::menu::Menu;

    let Some(win) = row
        .root()
        .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
    else {
        return;
    };
    let Some(listbox) = row.ancestor(gtk4::ListBox::static_type()) else {
        return;
    };
    let Some(at) = row.compute_point(&listbox, &super::graphene_point(x, y)) else {
        return;
    };
    let prior_focus = gtk4::prelude::GtkWindowExt::focus(&win);
    tracing::debug!(window_id = win.window_id(), path = %path.display(), "sidebar: favourite menu opened");

    let list = List::menu().row(Row::new(
        "remove",
        crate::strings::LBL_REMOVE_FROM_FAVORITES,
    ));
    let win_act = win.downgrade();
    Menu::new(list)
        .on_activate(move |id| {
            let Some(win_act) = win_act.upgrade() else { return };
            if id == "remove" {
                tracing::debug!(window_id = win_act.window_id(), path = %path.display(), "sidebar: remove favourite");
                win_act.request_bookmark_edit(BookmarkEdit::Remove(path.clone()));
            }
        })
        .on_close(move || {
            if let Some(w) = prior_focus.as_ref().filter(|w| w.root().is_some()) {
                w.grab_focus();
            }
        })
        .present(&listbox, f64::from(at.x()), f64::from(at.y()));
}

fn make_row(label: &str, icon_name: &str) -> DrakeSidebarRow {
    let row = DrakeSidebarRow::new();
    let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    hbox.set_margin_start(8);
    hbox.set_margin_end(8);
    hbox.set_margin_top(4);
    hbox.set_margin_bottom(4);
    let icon = gtk4::Image::from_icon_name(icon_name);
    let lbl = gtk4::Label::new(Some(label));
    lbl.set_xalign(0.0);
    lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    hbox.append(&icon);
    hbox.append(&lbl);
    row.set_child(Some(&hbox));
    row
}

fn list_rows(list: &gtk4::ListBox) -> impl Iterator<Item = gtk4::ListBoxRow> {
    let mut rows = vec![];
    let mut child = list.first_child();
    while let Some(c) = child {
        if let Ok(row) = c.clone().downcast::<gtk4::ListBoxRow>() {
            rows.push(row);
        }
        child = c.next_sibling();
    }
    rows.into_iter()
}

pub(super) fn xdg_entries() -> Vec<(String, &'static str, PathBuf)> {
    xdg_entries_with(
        std::env::var_os("HOME").map(PathBuf::from),
        |var| std::env::var_os(var).map(PathBuf::from),
        trash_files_dir(),
    )
}

/// The place rows for a home folder, the `XDG_*_DIR` lookup and the trash folder. A
/// row whose folder is not an absolute path (no home, a relative variable) is left
/// out rather than resolved against the working directory.
fn xdg_entries_with(
    home: Option<PathBuf>,
    var: impl Fn(&str) -> Option<PathBuf>,
    trash: Option<PathBuf>,
) -> Vec<(String, &'static str, PathBuf)> {
    let home = home.filter(|h| h.is_absolute());
    let get = |name: &str, sub: &str| -> Option<PathBuf> {
        var(name)
            .filter(|p| p.is_absolute())
            .or_else(|| home.as_ref().map(|h| h.join(sub)))
    };
    let rows: [(&str, &'static str, Option<PathBuf>); 8] = [
        (
            crate::strings::LBL_PLACE_HOME,
            "user-home-symbolic",
            home.clone(),
        ),
        (
            crate::strings::LBL_PLACE_DESKTOP,
            "user-desktop-symbolic",
            get("XDG_DESKTOP_DIR", "Desktop"),
        ),
        (
            crate::strings::LBL_PLACE_DOWNLOADS,
            "folder-download-symbolic",
            get("XDG_DOWNLOAD_DIR", "Downloads"),
        ),
        (
            crate::strings::LBL_PLACE_DOCUMENTS,
            "folder-documents-symbolic",
            get("XDG_DOCUMENTS_DIR", "Documents"),
        ),
        (
            crate::strings::LBL_PLACE_MUSIC,
            "folder-music-symbolic",
            get("XDG_MUSIC_DIR", "Music"),
        ),
        (
            crate::strings::LBL_PLACE_PICTURES,
            "folder-pictures-symbolic",
            get("XDG_PICTURES_DIR", "Pictures"),
        ),
        (
            crate::strings::LBL_PLACE_VIDEOS,
            "folder-videos-symbolic",
            get("XDG_VIDEOS_DIR", "Videos"),
        ),
        (
            crate::strings::LBL_PLACE_TRASH,
            "user-trash-symbolic",
            trash,
        ),
    ];
    rows.into_iter()
        .filter_map(|(label, icon, path)| path.map(|p| (label.to_string(), icon, p)))
        .collect()
}

/// The home trash's `files` folder, as the engine resolves it (`XDG_DATA_HOME` first).
pub(super) fn trash_files_dir() -> Option<PathBuf> {
    crate::ops::edit::home_trash_dir()
        .ok()
        .map(|t| t.join("files"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_rows_are_absolute_and_follow_the_data_home() {
        let rows = |home: Option<&str>, trash: Option<&str>, docs: Option<&str>| {
            xdg_entries_with(
                home.map(PathBuf::from),
                |var| {
                    (var == "XDG_DOCUMENTS_DIR")
                        .then(|| docs.map(PathBuf::from))
                        .flatten()
                },
                trash.map(PathBuf::from),
            )
            .into_iter()
            .map(|(_, _, p)| p)
            .collect::<Vec<_>>()
        };
        let all = rows(Some("/home/u"), Some("/data/Trash/files"), None);
        assert_eq!(all.len(), 8);
        assert_eq!(
            all[7],
            PathBuf::from("/data/Trash/files"),
            "the trash row is the engine's"
        );
        assert!(all.iter().all(|p| p.is_absolute()));
        let homeless = rows(None, None, Some("/srv/docs"));
        assert_eq!(
            homeless,
            vec![PathBuf::from("/srv/docs")],
            "only rows with an absolute folder"
        );
        let relative = rows(Some("/home/u"), None, Some("docs"));
        assert!(
            relative.contains(&PathBuf::from("/home/u/Documents")),
            "a relative variable is ignored"
        );
    }
}
