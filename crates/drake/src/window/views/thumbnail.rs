use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gdk4::prelude::*;
use gtk4::gio;
use gtk4::prelude::*;

use super::detail::RenameCommit;
use super::DrakeNameCell;
use crate::model::FileEntry;

#[derive(Clone)]
pub struct ThumbnailView {
    grid_view: gtk4::GridView,
    pixel_size: Rc<Cell<u32>>,
    viewport_width: Rc<Cell<i32>>,
    window_id: Rc<Cell<u32>>,
    bound_vboxes: Rc<RefCell<Vec<super::DrakeRow>>>,
    pending_px: Rc<Cell<Option<u32>>>,
    resize_throttle: Rc<RefCell<Option<glib::SourceId>>>,
    marks: Rc<super::SearchMarks>,
}

fn apply_marks(marks: &super::SearchMarks, vbox: &super::DrakeRow) {
    let Some(cell) = vbox.last_child().and_downcast::<DrakeNameCell>() else {
        return;
    };
    let path = cell.path();
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    cell.set_search_hits(&marks.hits(&name));
    if marks.is_current(&path) {
        vbox.add_css_class("search-current");
    } else {
        vbox.remove_css_class("search-current");
    }
}

fn apply_icon(icon: &gtk4::Image, entry: &FileEntry) {
    if let Some(texture) = entry.thumbnail() {
        icon.set_paintable(Some(&texture));
    } else {
        icon.set_from_gicon(&gio::content_type_get_icon(&entry.icon_mime()));
    }
    let link = entry.link_kind();
    icon.set_opacity(if link == crate::model::file_entry::LinkKind::Broken {
        BROKEN_LINK_OPACITY
    } else {
        1.0
    });
    if let Some(emblem) = icon
        .parent()
        .and_then(|o| o.last_child())
        .and_downcast::<gtk4::Image>()
        .filter(|e| e != icon)
    {
        emblem.set_visible(link != crate::model::file_entry::LinkKind::No);
    }
}

const BROKEN_LINK_OPACITY: f64 = 0.45;

fn tile_icon(vbox: &super::DrakeRow) -> Option<gtk4::Image> {
    vbox.first_child()
        .and_downcast::<gtk4::Overlay>()?
        .child()
        .and_downcast::<gtk4::Image>()
}

// Ten characters keeps common short names such as "Documents" on one line at minimum zoom.
fn max_chars_for_px(px: u32) -> i32 {
    px_i32(px / 7).clamp(10, 40)
}

/// A configured cell size as a GTK pixel size, saturating at `i32::MAX`.
fn px_i32(px: u32) -> i32 {
    i32::try_from(px).unwrap_or(i32::MAX)
}

fn update_column_cap(grid: &gtk4::GridView, px: u32, width: i32) {
    let cap = (width.max(1).unsigned_abs() / (px + 8)).max(1);
    if grid.max_columns() != cap {
        grid.set_max_columns(cap);
    }
}

impl ThumbnailView {
    // Callers outside the views hand over owned handles; the signature stays shared with DetailView::new.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new(selection: gtk4::MultiSelection, on_rename: RenameCommit) -> Self {
        let px = crate::config::get().thumbnails.cell_px;
        let pixel_size = Rc::new(Cell::new(px));
        let bound_vboxes: Rc<RefCell<Vec<super::DrakeRow>>> = Rc::new(RefCell::new(Vec::new()));
        let window_id = Rc::new(Cell::new(0));
        let marks: Rc<super::SearchMarks> = Rc::default();
        let factory = Self::make_factory(
            pixel_size.clone(),
            bound_vboxes.clone(),
            window_id.clone(),
            on_rename,
            marks.clone(),
        );
        let grid_view = gtk4::GridView::new(None::<gtk4::SelectionModel>, Some(factory));
        grid_view.set_min_columns(1);
        // Bound columns before attaching a model; GTK reserves 30 * max_columns tiles.
        grid_view.set_max_columns(1);
        grid_view.set_model(Some(&selection));
        grid_view.add_css_class("thumbnail-view");

        // One capture-phase authority preserves the window's selection anchor; defer collapsing
        // a multi-selection until release so dragging an already-selected tile keeps the set.
        enum Hit {
            Label,
            Tile(std::path::PathBuf),
            Empty,
        }
        fn classify(gv: &gtk4::Widget, x: f64, y: f64) -> Hit {
            let mut w = gv.pick(x, y, gtk4::PickFlags::DEFAULT);
            while let Some(cur) = w {
                if cur == *gv {
                    break;
                }
                if cur.is::<DrakeNameCell>() {
                    return Hit::Label;
                }
                if cur.is::<gtk4::Box>() {
                    if let Some(path) = super::row_path(&cur) {
                        return Hit::Tile(path);
                    }
                }
                w = cur.parent();
            }
            Hit::Empty
        }

        let sel_guard = gtk4::GestureClick::new();
        sel_guard.set_button(gtk4::gdk::BUTTON_PRIMARY);
        sel_guard.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let pending_collapse: Rc<RefCell<Option<std::path::PathBuf>>> = Rc::new(RefCell::new(None));
        let pending = pending_collapse.clone();
        sel_guard.connect_pressed(move |gesture, _, x, y| {
            let Some(gv) = gesture.widget() else { return };
            let Some(win) = gv
                .root()
                .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
            else {
                return;
            };
            let mods = gesture.current_event_state();
            let modified = mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK)
                || mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
            match classify(&gv, x, y) {
                Hit::Label => {
                    tracing::debug!(x, y, "sel_guard: label press (cell gesture owns it)");
                }
                Hit::Tile(path) => {
                    if modified || !win.is_path_selected(&path) {
                        tracing::debug!(x, y, tile = %path.display(), "sel_guard: tile press → select now");
                        pending.replace(None);
                        win.select_path_with_modifiers(&path, mods);
                    } else {
                        tracing::debug!(x, y, tile = %path.display(), "sel_guard: tile press → collapse deferred");
                        pending.replace(Some(path));
                    }
                }
                Hit::Empty => {
                    tracing::debug!(x, y, "sel_guard: empty press → claim");
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    if !modified {
                        win.clear_selection();
                    }
                }
            }
        });
        let pending = pending_collapse;
        sel_guard.connect_released(move |gesture, n_press, _, _| {
            let Some(path) = pending.borrow_mut().take() else {
                return;
            };
            if n_press != 1 {
                return;
            }
            tracing::debug!(tile = %path.display(), "sel_guard: deferred collapse fires");
            let Some(win) = gesture
                .widget()
                .and_then(|gv| gv.root())
                .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
            else {
                return;
            };
            win.select_path_with_modifiers(&path, gesture.current_event_state());
        });
        grid_view.add_controller(sel_guard);

        ThumbnailView {
            grid_view,
            pixel_size,
            viewport_width: Rc::new(Cell::new(0)),
            window_id,
            bound_vboxes,
            pending_px: Rc::new(Cell::new(None)),
            resize_throttle: Rc::new(RefCell::new(None)),
            marks,
        }
    }

    /// Scroll cell `pos` into view without focusing or selecting it.
    pub fn reveal(&self, pos: u32) {
        self.grid_view
            .scroll_to(pos, gtk4::ListScrollFlags::NONE, None);
    }

    /// Show the search's `term` and `current` match on the bound cells.
    pub fn set_search(
        &self,
        term: Option<&std::rc::Rc<crate::core::recursive_search::term::SearchTerm>>,
        current: Option<&std::path::Path>,
    ) {
        if self.marks.set(term, current) {
            for vbox in self.bound_vboxes.borrow().iter() {
                apply_marks(&self.marks, vbox);
            }
        }
    }

    // Each factory closure takes its own clone of these handles.
    #[allow(clippy::needless_pass_by_value)]
    fn make_factory(
        pixel_size: Rc<Cell<u32>>,
        bound_vboxes: Rc<RefCell<Vec<super::DrakeRow>>>,
        window_id: Rc<Cell<u32>>,
        on_rename: RenameCommit,
        marks: Rc<super::SearchMarks>,
    ) -> gtk4::SignalListItemFactory {
        let factory = gtk4::SignalListItemFactory::new();
        let recycled = super::recycle_children(&factory, 1024);

        factory.connect_setup(glib::clone!(
            #[strong]
            pixel_size,
            move |_, item| {
                let _a = crate::perf::accumulate("thumb-setup");
                let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
                // GTK's hidden selection anchor conflicts with the window's path anchor.
                item.set_selectable(false);
                let recycled_row = recycled.take();
                if let Some(row) = recycled_row {
                    let _reused = crate::perf::accumulate("thumb-reuse");
                    recycled.attach(item, &row);
                    return;
                }
                let px = px_i32(pixel_size.get());
                let vbox = super::DrakeRow::new(gtk4::Orientation::Vertical, 4);
                // The row fills the ListItem so the capture-phase hit test covers the whole cell.
                vbox.set_size_request(px + 8, -1);

                let icon = gtk4::Image::new();
                icon.set_pixel_size(px);
                // GTK 4 does not draw GEmblemedIcon emblems.
                let tile = gtk4::Overlay::new();
                tile.set_child(Some(&icon));
                let emblem = gtk4::Image::from_icon_name("emblem-symbolic-link");
                emblem.set_pixel_size((px / 4).max(12));
                emblem.set_halign(gtk4::Align::Start);
                emblem.set_valign(gtk4::Align::End);
                emblem.set_visible(false);
                emblem.set_can_target(false);
                tile.add_overlay(&emblem);
                tile.set_halign(gtk4::Align::Center);
                tile.set_margin_top(6);
                tile.set_margin_start(6);
                tile.set_margin_end(6);

                let cell = DrakeNameCell::new_grid();
                cell.add_css_class("name-cell");
                cell.set_halign(gtk4::Align::Center);
                // Wrapping and ellipsizing prevent a long filename from forcing a one-column grid.
                cell.set_grid_name_style();
                cell.set_width_budget(max_chars_for_px(pixel_size.get()));
                cell.center_label();
                cell.set_margin_start(4);
                cell.set_margin_end(4);
                cell.set_margin_bottom(6);

                let on_rename = on_rename.clone();
                cell.connect_commit(move |c, new_name| {
                    on_rename(c.path(), new_name.to_string());
                });

                vbox.append(&tile);
                vbox.append(&cell);
                super::attach_file_drag_source(&vbox, &cell);
                recycled.attach(item, &vbox);
            }
        ));

        factory.connect_bind(glib::clone!(
            #[strong]
            window_id,
            #[strong]
            pixel_size,
            #[strong]
            bound_vboxes,
            #[strong]
            marks,
            move |_, item| {
                let _a = crate::perf::accumulate("thumb-bind");
                let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
                let Some(entry) = item.item().and_downcast::<FileEntry>() else {
                    return;
                };
                let vbox = item.child().and_downcast::<super::DrakeRow>().unwrap();
                let icon = tile_icon(&vbox).unwrap();
                let cell = vbox.last_child().and_downcast::<DrakeNameCell>().unwrap();

                let px = pixel_size.get();
                icon.set_pixel_size(px_i32(px));
                vbox.set_size_request(px_i32(px) + 8, -1);
                cell.set_width_budget(max_chars_for_px(px));

                apply_icon(&icon, &entry);
                cell.set_text(&entry.name());
                cell.set_path(entry.path());
                super::set_row_path(&vbox, &entry.path());
                super::bind_row_marks(&entry, &vbox);
                apply_marks(&marks, &vbox);

                bound_vboxes.borrow_mut().push(vbox.clone());

                let handler_id = entry.connect_notify_local(
                    Some("thumbnail"),
                    glib::clone!(
                        #[weak]
                        icon,
                        move |entry, _| apply_icon(&icon, entry)
                    ),
                );
                vbox.set_thumb_signal(handler_id);
                let link_id = entry.connect_notify_local(
                    Some("link"),
                    glib::clone!(
                        #[weak]
                        icon,
                        move |entry, _| apply_icon(&icon, entry)
                    ),
                );
                vbox.set_link_signal(link_id);
                vbox.set_thumb_request(crate::model::dir_model::request_thumbnail(
                    &entry,
                    window_id.get(),
                ));
            }
        ));

        factory.connect_unbind(glib::clone!(
            #[strong]
            bound_vboxes,
            move |_, item| {
                let _a = crate::perf::accumulate("thumb-unbind");
                let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
                let Some(entry) = item.item().and_downcast::<FileEntry>() else {
                    return;
                };
                let Some(vbox) = item.child().and_downcast::<super::DrakeRow>() else {
                    return;
                };
                if let Some(id) = vbox.take_thumb_signal() {
                    entry.disconnect(id);
                }
                if let Some(id) = vbox.take_link_signal() {
                    entry.disconnect(id);
                }
                if let Some(cell) = vbox.last_child().and_downcast::<DrakeNameCell>() {
                    if cell.is_editing() {
                        cell.stop_editing(false);
                    }
                }
                vbox.set_thumb_request(None);
                if let Some(icon) = tile_icon(&vbox) {
                    icon.set_paintable(None::<&gtk4::gdk::Paintable>);
                }
                super::unbind_row_marks(&vbox);
                bound_vboxes.borrow_mut().retain(|v| v != &vbox);
            }
        ));

        factory
    }

    /// Change cell size immediately, then coalesce rapid follow-up requests into one layout pass.
    pub fn set_pixel_size(&self, px: u32) {
        if self.resize_throttle.borrow().is_some() {
            self.pending_px.set(Some(px));
            return;
        }
        self.apply_pixel_size(px);

        let view = self.clone();
        let id = glib::timeout_add_local(std::time::Duration::from_millis(40), move || match view
            .pending_px
            .take()
        {
            Some(px) if px != view.pixel_size.get() => {
                view.apply_pixel_size(px);
                glib::ControlFlow::Continue
            }
            _ => {
                view.resize_throttle.replace(None);
                glib::ControlFlow::Break
            }
        });
        self.resize_throttle.replace(Some(id));
    }

    fn apply_pixel_size(&self, px: u32) {
        let old = self.pixel_size.get();
        self.pixel_size.set(px);
        // An unparented grid has no reliable allocation; use the last prepared viewport width.
        update_column_cap(&self.grid_view, px, self.viewport_width.get());
        if old == px {
            return;
        }

        // Release the borrow before GTK mutations, which can re-enter bind/unbind during layout.
        let vboxes: Vec<super::DrakeRow> = self.bound_vboxes.borrow().clone();
        let px_i32 = px_i32(px);
        let max_chars = max_chars_for_px(px);
        for vbox in &vboxes {
            if let Some(icon) = tile_icon(vbox) {
                icon.set_pixel_size(px_i32);
            }
            if let Some(cell) = vbox.last_child().and_downcast::<DrakeNameCell>() {
                cell.set_width_budget(max_chars);
            }
            vbox.set_size_request(px_i32 + 8, -1);
        }
        self.grid_view.queue_resize();
    }

    pub fn set_window_id(&self, window_id: u32) {
        self.window_id.set(window_id);
    }

    pub fn window_id(&self) -> u32 {
        self.window_id.get()
    }

    pub fn prepare_width(&self, width: i32) {
        if width <= 0 {
            return;
        }
        self.viewport_width.set(width);
        update_column_cap(&self.grid_view, self.pixel_size.get(), width);
    }

    pub fn widget(&self) -> &gtk4::GridView {
        &self.grid_view
    }

    /// Count realized cells per row: a full row gives the column count, while a partial last row
    /// can only undercount it.
    pub fn columns(&self) -> u32 {
        let gv = self.grid_view.upcast_ref::<gtk4::Widget>();
        let mut rows: Vec<(f32, u32)> = Vec::new();
        let mut child = gv.first_child();
        while let Some(c) = child {
            if c.is_visible() {
                if let Some(b) = c.compute_bounds(gv) {
                    if b.width() > 1.0 {
                        let y = b.y();
                        match rows.iter_mut().find(|(ry, _)| (*ry - y).abs() < 2.0) {
                            Some((_, n)) => *n += 1,
                            None => rows.push((y, 1)),
                        }
                    }
                }
            }
            child = c.next_sibling();
        }
        rows.iter().map(|&(_, n)| n).max().unwrap_or(1).max(1)
    }

    pub fn page_step(&self, height: f64) -> u32 {
        let row_height = self
            .bound_vboxes
            .borrow()
            .first()
            .and_then(gtk4::prelude::WidgetExt::parent)
            .map_or(px_i32(self.pixel_size.get()) + 48, |row| row.height())
            .max(1);
        // A count of whole rows in a viewport height: non-negative and far below `u32::MAX`.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rows = (height / f64::from(row_height)).floor() as u32;
        rows.saturating_sub(1).max(1) * self.columns()
    }

    pub fn scroll_to(&self, pos: u32) {
        self.grid_view.scroll_to(
            pos,
            gtk4::ListScrollFlags::FOCUS | gtk4::ListScrollFlags::SELECT,
            None,
        );
    }

    pub fn set_selection_model(&self, selection: Option<&gtk4::MultiSelection>) {
        self.grid_view.set_model(selection);
    }

    pub fn focus_to(&self, pos: u32) {
        self.grid_view
            .scroll_to(pos, gtk4::ListScrollFlags::FOCUS, None);
    }

    pub fn connect_activate(&self, f: impl Fn(&FileEntry) + 'static) {
        let sel = self
            .grid_view
            .model()
            .and_downcast::<gtk4::MultiSelection>()
            .expect("ThumbnailView model must be MultiSelection");
        self.grid_view.connect_activate(move |_, pos| {
            if let Some(entry) = sel.item(pos).and_downcast::<FileEntry>() {
                f(&entry);
            }
        });
    }
}
