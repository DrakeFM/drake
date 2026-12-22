pub mod carrier;
pub mod detail;
pub mod detail_body;
pub mod detail_row;
pub mod name_cell;
pub mod thumbnail;

pub use carrier::{DrakeRow, DrakeSidebarRow};
pub use detail::DetailView;
pub use name_cell::{DrakeNameCell, SelectMode};
pub use thumbnail::ThumbnailView;

use glib::subclass::prelude::*;
use gtk4::prelude::*;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct SearchMarks {
    term: std::cell::RefCell<Option<std::rc::Rc<crate::core::recursive_search::term::SearchTerm>>>,
    current: std::cell::RefCell<Option<PathBuf>>,
    generation: std::cell::Cell<u64>,
}

impl SearchMarks {
    pub fn set(
        &self,
        term: Option<&std::rc::Rc<crate::core::recursive_search::term::SearchTerm>>,
        current: Option<&Path>,
    ) -> bool {
        let same_term = match (self.term.borrow().as_ref(), term) {
            (Some(a), Some(b)) => std::rc::Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let changed = !same_term || self.current.borrow().as_deref() != current;
        if changed {
            *self.term.borrow_mut() = term.cloned();
            *self.current.borrow_mut() = current.map(Path::to_path_buf);
            self.generation.set(self.generation.get() + 1);
        }
        changed
    }

    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    pub fn is_current(&self, path: &Path) -> bool {
        self.current.borrow().as_deref() == Some(path)
    }

    pub fn hits(&self, name: &str) -> Vec<(u32, u32)> {
        self.term
            .borrow()
            .as_ref()
            .map_or_default(|t| t.byte_ranges(name))
    }
}

struct RecycledChildren {
    available: std::cell::RefCell<Vec<gtk4::Widget>>,
    active: std::cell::RefCell<std::collections::HashMap<usize, gtk4::Widget>>,
}

impl RecycledChildren {
    fn take(&self) -> Option<gtk4::Widget> {
        self.available.borrow_mut().pop()
    }

    fn attach(&self, item: &gtk4::ListItem, child: &impl IsA<gtk4::Widget>) {
        self.active
            .borrow_mut()
            .insert(item.as_ptr() as usize, child.as_ref().clone());
        item.set_child(Some(child));
    }
}

fn recycle_children(
    factory: &gtk4::SignalListItemFactory,
    limit: usize,
) -> std::rc::Rc<RecycledChildren> {
    let pool = std::rc::Rc::new(RecycledChildren {
        available: std::cell::RefCell::default(),
        active: std::cell::RefCell::default(),
    });
    let recycled = pool.clone();
    factory.connect_teardown(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let child = recycled
            .active
            .borrow_mut()
            .remove(&(item.as_ptr() as usize));
        let Some(child) = child else { return };
        let _retained = crate::perf::accumulate("factory-recycle-child");
        let mut available = recycled.available.borrow_mut();
        if available.len() < limit {
            available.push(child);
        }
    });
    pool
}

pub(crate) fn set_row_path(w: &impl IsA<gtk4::Widget>, path: &Path) {
    let w = w.upcast_ref::<gtk4::Widget>();
    if let Some(r) = w.downcast_ref::<DrakeRow>() {
        r.set_row_path(path);
    } else if let Some(s) = w.downcast_ref::<DrakeSidebarRow>() {
        s.set_row_path(path);
    } else {
        debug_assert!(
            false,
            "set_row_path on a non-carrier widget: {}",
            w.type_().name()
        );
    }
}

pub(crate) fn row_path(w: &gtk4::Widget) -> Option<PathBuf> {
    if let Some(r) = w.downcast_ref::<DrakeRow>() {
        r.row_path()
    } else if let Some(s) = w.downcast_ref::<DrakeSidebarRow>() {
        s.row_path()
    } else if let Some(d) = w.downcast_ref::<detail_row::DetailRow>() {
        d.row_path()
    } else {
        None
    }
}

pub(crate) fn bind_cut_opacity(entry: &crate::model::FileEntry, row: &DrakeRow) {
    unbind_cut_opacity(row);
    let binding = entry
        .bind_property("cut", row, "opacity")
        .transform_to(|_, value: &gtk4::glib::Value| {
            let is_cut = value.get::<bool>().unwrap_or(false);
            Some((if is_cut { 0.4_f64 } else { 1.0 }).to_value())
        })
        .sync_create()
        .build();
    row.set_cut_binding(binding);
}

pub(crate) fn unbind_cut_opacity(row: &DrakeRow) {
    if let Some(b) = row.take_cut_binding() {
        b.unbind();
    }
    row.set_opacity(1.0);
}

pub(crate) fn bind_row_marks(entry: &crate::model::FileEntry, row: &DrakeRow) {
    bind_cut_opacity(entry, row);
    unbind_pinned_mark(row);
    let sync = |row: &DrakeRow, pinned: bool| {
        if pinned {
            row.add_css_class("drake-pinned");
        } else {
            row.remove_css_class("drake-pinned");
        }
    };
    sync(row, entry.pinned());
    let weak = row.downgrade();
    let id = entry.connect_notify_local(Some("pinned"), move |entry, _| {
        if let Some(row) = weak.upgrade() {
            sync(&row, entry.pinned());
        }
    });
    row.set_pinned_signal(entry, id);
}

pub(crate) fn unbind_row_marks(row: &DrakeRow) {
    unbind_cut_opacity(row);
    unbind_pinned_mark(row);
}

fn unbind_pinned_mark(row: &DrakeRow) {
    if let Some((entry, id)) = row.take_pinned_signal() {
        if let Some(entry) = entry.upgrade() {
            entry.disconnect(id);
        }
    }
    row.remove_css_class("drake-pinned");
}

pub(crate) fn drop_paths(
    target: &gtk4::DropTarget,
    value: &glib::Value,
) -> Option<(Vec<PathBuf>, bool)> {
    use gtk4::gio::prelude::FileExt;
    let list = value.get::<gtk4::gdk::FileList>().ok()?;
    let paths: Vec<PathBuf> = list.files().into_iter().filter_map(|f| f.path()).collect();
    if paths.is_empty() {
        return None;
    }
    let action = drop_action(target);
    tracing::debug!(
        ?action,
        negotiated = ?target.current_drop().map(|d| d.actions()),
        source = ?target.current_drop().and_then(|d| d.drag()).map(|g| g.actions()),
        "drop: action decided"
    );
    Some((paths, action == gtk4::gdk::DragAction::MOVE))
}

fn keyboard_modifiers(target: &gtk4::DropTarget) -> Option<gtk4::gdk::ModifierType> {
    let display = target.widget()?.display();
    Some(display.default_seat()?.keyboard()?.modifier_state())
}

pub(crate) fn drop_action(target: &gtk4::DropTarget) -> gtk4::gdk::DragAction {
    use gtk4::gdk::DragAction;
    if keyboard_modifiers(target).is_some_and(|m| m.contains(gtk4::gdk::ModifierType::CONTROL_MASK))
    {
        return DragAction::COPY;
    }
    // Read the in-app source offer; negotiated actions may already be narrowed to COPY.
    let offered = target.current_drop().map(|d| match d.drag() {
        Some(drag) => drag.actions(),
        None => d.actions(),
    });
    match offered {
        Some(actions) if !actions.contains(DragAction::MOVE) => DragAction::COPY,
        _ => DragAction::MOVE,
    }
}

pub(crate) fn drag_content(paths: &[PathBuf]) -> gtk4::gdk::ContentProvider {
    use crate::core::ClipKind;
    use crate::transfer_data::TransferData;
    use gtk4::gdk;
    let sources = TransferData::Files {
        kind: ClipKind::Copy,
        paths: paths.to_vec(),
    }
    .to_mime_sources();
    let providers: Vec<gdk::ContentProvider> = sources
        .iter()
        .map(|(mime, bytes)| {
            gdk::ContentProvider::for_bytes(mime.as_str(), &gtk4::glib::Bytes::from(&bytes[..]))
        })
        .collect();
    gdk::ContentProvider::new_union(&providers)
}

pub(crate) fn attach_file_drag_source(
    row: &impl gtk4::prelude::IsA<gtk4::Widget>,
    cell: &DrakeNameCell,
) {
    use gtk4::gdk;
    let drag = gtk4::DragSource::new();
    drag.set_actions(gdk::DragAction::COPY | gdk::DragAction::MOVE);
    // Capture lets a drag start anywhere on the row; below the drag threshold, clicks propagate normally.
    drag.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let payload_len = std::rc::Rc::new(std::cell::Cell::new(1usize));
    set_fanned_drag_icon(&drag, payload_len.clone());
    let cell = cell.clone();
    drag.connect_prepare(move |_, _, _| {
        if cell.is_editing() {
            return None;
        }
        let win = cell
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())?;
        let paths = win.drag_payload_for(&cell.path());
        if paths.is_empty() {
            return None;
        }
        payload_len.set(paths.len());
        Some(drag_content(&paths))
    });
    row.add_controller(drag);
}

// Icon offsets come from widget sizes and a layer count of at most three.
#[allow(clippy::cast_precision_loss)]
fn set_fanned_drag_icon(drag: &gtk4::DragSource, payload_len: std::rc::Rc<std::cell::Cell<usize>>) {
    drag.connect_drag_begin(move |source, _| {
        let Some(w) = source.widget() else { return };
        let row_paintable = gtk4::WidgetPaintable::new(Some(&w));
        let n = payload_len.get();
        if n <= 1 {
            source.set_icon(Some(&row_paintable), 0, 0);
            return;
        }
        use gtk4::prelude::PaintableExt;
        let (wd, ht) = (w.width() as f32, w.height() as f32);
        let off = 5.0_f32;
        let layers = n.min(3) as f32;
        let snap = gtk4::Snapshot::new();
        for i in (0..n.min(3)).rev() {
            let d = i as f32 * off;
            snap.save();
            snap.translate(&gtk4::graphene::Point::new(d, d));
            if i > 0 {
                snap.push_opacity(0.4);
            }
            row_paintable.snapshot(&snap, f64::from(wd), f64::from(ht));
            if i > 0 {
                snap.pop();
            }
            snap.restore();
        }
        let size = gtk4::graphene::Size::new(wd + (layers - 1.0) * off, ht + (layers - 1.0) * off);
        match snap.to_paintable(Some(&size)) {
            Some(p) => source.set_icon(Some(&p), 0, 0),
            None => source.set_icon(Some(&row_paintable), 0, 0),
        }
    });
}

pub(crate) fn attach_detail_row_drag_source(row: &detail_row::DetailRow) {
    use gtk4::gdk;
    let drag = gtk4::DragSource::new();
    drag.set_actions(gdk::DragAction::COPY | gdk::DragAction::MOVE);
    drag.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let payload_len = std::rc::Rc::new(std::cell::Cell::new(1usize));
    set_fanned_drag_icon(&drag, payload_len.clone());
    let row_for_prepare = row.downgrade();
    drag.connect_prepare(move |_, _, _| {
        let row_for_prepare = row_for_prepare.upgrade()?;
        if row_for_prepare.is_editing() {
            return None;
        }
        let path = row_for_prepare.row_path()?;
        let win = row_for_prepare
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())?;
        let paths = win.drag_payload_for(&path);
        if paths.is_empty() {
            return None;
        }
        payload_len.set(paths.len());
        Some(drag_content(&paths))
    });
    // Grouping keeps selection claims from cancelling drags or collapsing multi-selection.
    let click = gtk4::GestureClick::new();
    click.set_button(1);
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let pending = std::rc::Rc::new(std::cell::Cell::new(false));
    let rename = std::rc::Rc::new(std::cell::Cell::new(false));
    let dragging = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = dragging.clone();
    drag.connect_drag_begin(move |_, _| flag.set(true));
    let weak = row.downgrade();
    let pend = pending.clone();
    let flag = dragging.clone();
    let rename_on_press = rename.clone();
    click.connect_pressed(move |gesture, count, x, _| {
        rename_on_press.set(false);
        pend.set(false);
        flag.set(false);
        let Some(row) = weak.upgrade().filter(|r| !r.is_editing()) else {
            return;
        };
        row.cancel_click_rename();
        let Some(path) = row.row_path() else { return };
        let Some(win) = row.root().and_downcast::<crate::window::DrakeWindow>() else {
            return;
        };
        gesture.set_state(gtk4::EventSequenceState::Claimed);
        if count >= 2 {
            win.launch_file(path);
            return;
        }
        let mods = gesture.current_event_state();
        if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
            || !win.is_path_selected(&path)
        {
            win.select_path_with_modifiers(&path, mods);
        } else {
            pend.set(true);
            rename_on_press.set(
                row.hits_name(x)
                    && win
                        .imp()
                        .tab()
                        .selection
                        .borrow()
                        .as_ref()
                        .is_some_and(|s| s.selection().size() == 1),
            );
        }
    });
    let weak = row.downgrade();
    click.connect_released(move |gesture, count, _, _| {
        if !pending.replace(false) || dragging.get() || count != 1 {
            return;
        }
        let Some(row) = weak.upgrade().filter(|r| !r.is_editing()) else {
            return;
        };
        let Some(path) = row.row_path() else { return };
        if let Some(win) = row.root().and_downcast::<crate::window::DrakeWindow>() {
            win.select_path_with_modifiers(&path, gesture.current_event_state());
            if rename.get() {
                row.schedule_click_rename();
            }
        }
    });
    row.add_controller(click.clone());
    row.add_controller(drag.clone());
    click.group_with(&drag);
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ViewKind {
    #[default]
    Detail,
    Thumb,
}
