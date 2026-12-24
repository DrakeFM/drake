use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use glib::subclass::prelude::*;
use gtk4::gio;
use gtk4::prelude::*;

use crate::model::FileEntry;

pub type RenameCommit = Rc<dyn Fn(PathBuf, String)>;

fn title_of(key: &str) -> &'static str {
    use crate::strings::{
        LBL_COL_FOLDER, LBL_COL_GIT, LBL_COL_INFO, LBL_COL_MODIFIED, LBL_COL_NAME, LBL_COL_SIZE,
        LBL_COL_TYPE,
    };
    match key {
        "name" => LBL_COL_NAME,
        "size" => LBL_COL_SIZE,
        "mtime" => LBL_COL_MODIFIED,
        "type" => LBL_COL_TYPE,
        "info" => LBL_COL_INFO,
        "git" => LBL_COL_GIT,
        "folder" => LBL_COL_FOLDER,
        "acl" => crate::strings::LBL_COL_ACL,
        _ => "",
    }
}

fn default_width(key: &str) -> i32 {
    use crate::tuning::columns::{FOLDER_PX, INFO_PX, MTIME_PX, NAME_PX, SIZE_PX, TYPE_PX};
    match key {
        "name" => NAME_PX,
        "size" => SIZE_PX,
        "mtime" => MTIME_PX,
        "type" => TYPE_PX,
        "info" => INFO_PX,
        "folder" => FOLDER_PX,
        "acl" => 280,
        _ => 48,
    }
}

struct HeaderTitle {
    key: &'static str,
    label: gtk4::Label,
    button: gtk4::Button,
    cell: gtk4::Overlay,
    handle: gtk4::Box,
    arrow: gtk4::Image,
}

struct RowsHeader {
    bx: gtk4::Box,
    titles: Vec<HeaderTitle>,
}

struct RowsView {
    owner: crate::model::ListOwner,
    width_listener: RefCell<Option<Rc<dyn Fn()>>>,
    body: super::detail_body::DetailBody,
    list: gtk4::ListView,
    layout: Rc<super::detail_row::ColumnLayout>,
    rows: Rc<RefCell<Vec<glib::WeakRef<super::detail_row::DetailRow>>>>,
    marks: Rc<super::SearchMarks>,
    header: Rc<RefCell<RowsHeader>>,
    sort_state: Rc<SortState>,
    width: Rc<WidthState>,
    drag: RefCell<Option<ColumnDrag>>,
    drag_frame_pending: std::cell::Cell<bool>,
    committing_widths: std::cell::Cell<bool>,
    autofit_epoch: std::cell::Cell<u64>,
    settled: std::cell::Cell<bool>,
    mode: std::cell::Cell<Mode>,
    glide_epoch: std::cell::Cell<u64>,
    this: RefCell<std::rc::Weak<RowsView>>,
}

#[derive(Default)]
struct WidthState {
    natural: RefCell<std::collections::HashMap<&'static str, i32>>,
    available: std::cell::Cell<i32>,
    em: std::cell::Cell<i32>,
}

impl RowsView {
    // The sort state is shared: the view keeps one handle and its header closures clone it.
    #[allow(clippy::needless_pass_by_value)]
    fn new(
        owner: crate::model::ListOwner,
        selection: &gtk4::MultiSelection,
        sort_state: Rc<SortState>,
        on_rename: RenameCommit,
    ) -> Rc<Self> {
        use super::detail_row::{ColumnLayout, DetailRow};
        let layout = ColumnLayout::new(&[]);
        let rows: Rc<RefCell<Vec<glib::WeakRef<DetailRow>>>> = Rc::default();
        let factory = gtk4::SignalListItemFactory::new();
        let recycled = super::recycle_children(&factory, 256);
        let marks: Rc<super::SearchMarks> = Rc::default();
        {
            let layout = layout.clone();
            let rows = rows.clone();
            let on_rename = on_rename.clone();
            let marks = marks.clone();
            factory.connect_setup(move |_, item| {
                let _a = crate::perf::accumulate("detail-setup");
                let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
                let recycled_row = recycled.take();
                if let Some(row) = recycled_row {
                    let _reused = crate::perf::accumulate("detail-reuse");
                    recycled.attach(item, &row);
                    return;
                }
                let row = DetailRow::new(layout.clone(), on_rename.clone(), marks.clone());
                super::attach_detail_row_drag_source(&row);
                rows.borrow_mut().push(row.downgrade());
                recycled.attach(item, &row);
            });
        }
        factory.connect_bind(move |_, item| {
            let _a = crate::perf::accumulate("detail-bind");
            let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
            let (Some(row), Some(entry)) = (
                item.child().and_downcast::<DetailRow>(),
                item.item().and_downcast::<FileEntry>(),
            ) else {
                return;
            };
            {
                let _a = crate::perf::accumulate("detail-bind-row");
                row.bind(&entry);
            }
            entry.bind_info();
            {
                let _a = crate::perf::accumulate("detail-bind-stat-request");
                crate::model::stat_entry::request(&entry, owner);
            }
            let _a = crate::perf::accumulate("detail-bind-info-request");
            crate::model::file_info::request(&entry, owner);
        });
        factory.connect_unbind(move |_, item| {
            let _a = crate::perf::accumulate("detail-unbind");
            let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
            if let Some(row) = item.child().and_downcast::<DetailRow>() {
                if let Some(entry) = row.entry() {
                    entry.unbind_info();
                    if !entry.info_bound() {
                        crate::model::file_info::release(&entry.path(), owner);
                    }
                }
                row.unbind();
            }
        });
        let list = gtk4::ListView::new(Some(selection.clone()), Some(factory));
        list.add_css_class("file-view");
        install_sel_guard(list.upcast_ref(), classify_rows);
        let header = Rc::new(RefCell::new(build_header(&layout, &sort_state)));
        let body = super::detail_body::DetailBody::new(&header.borrow().bx, &list, layout.clone());
        tracing::debug!("detail: drawn-rows body");
        let view = Rc::new(RowsView {
            owner,
            body,
            list,
            layout,
            rows,
            marks,
            header,
            sort_state,
            width: Rc::default(),
            width_listener: RefCell::default(),
            drag: RefCell::default(),
            drag_frame_pending: std::cell::Cell::new(false),
            committing_widths: std::cell::Cell::new(false),
            autofit_epoch: std::cell::Cell::new(0),
            settled: std::cell::Cell::new(false),
            mode: std::cell::Cell::new(Mode::Fit),
            glide_epoch: std::cell::Cell::new(0),
            this: RefCell::default(),
        });
        *view.this.borrow_mut() = Rc::downgrade(&view);
        let weak = Rc::downgrade(&view);
        let listener: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(view) = weak.upgrade() {
                if !view.committing_widths.get() {
                    view.redistribute("preferences changed");
                }
            }
        });
        crate::window::col_widths::subscribe(&listener);
        *view.width_listener.borrow_mut() = Some(listener);
        view.wire_header();
        view
    }

    fn wire_header(self: &Rc<Self>) {
        let titles: Vec<(&'static str, gtk4::Button, gtk4::Box)> = self
            .header
            .borrow()
            .titles
            .iter()
            .map(|t| (t.key, t.button.clone(), t.handle.clone()))
            .collect();
        for (key, button, handle) in titles {
            let state = self.sort_state.clone();
            let header = Rc::downgrade(&self.header);
            button.connect_clicked(move |_| {
                let order = toggle_order(state.primary().as_ref(), key);
                state.set_primary(key, order);
                if let Some(header) = header.upgrade() {
                    header.borrow().show_arrows(state.primary().as_ref());
                }
            });
            self.wire_resize(key, &handle);
        }
    }

    fn wire_resize(self: &Rc<Self>, key: &'static str, handle: &gtk4::Box) {
        let drag = gtk4::GestureDrag::new();
        drag.set_button(1);
        drag.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let pointer_start = Rc::new(std::cell::Cell::new(None::<f64>));
        let started = Rc::new(std::cell::Cell::new(None::<std::time::Instant>));
        {
            let view = Rc::downgrade(self);
            let pointer_start = pointer_start.clone();
            let started = started.clone();
            drag.connect_drag_begin(move |gesture, _, _| {
                let Some(view) = view.upgrade() else { return };
                let Some(drag) = view.begin_drag(key) else {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                    return;
                };
                pointer_start.set(
                    gesture
                        .current_event()
                        .and_then(|e| e.position())
                        .map(|(x, _)| x),
                );
                started.set(Some(std::time::Instant::now()));
                tracing::debug!(edge = key, column = drag.key(), "detail widths: drag begin");
                *view.drag.borrow_mut() = Some(drag);
                gesture.set_state(gtk4::EventSequenceState::Claimed);
            });
        }
        {
            let view = Rc::downgrade(self);
            drag.connect_drag_update(move |gesture, dx, _| {
                let Some(view) = view.upgrade() else { return };
                // Use the surface pointer position because the handle moves during resize.
                let dx = pointer_start
                    .get()
                    .zip(
                        gesture
                            .current_event()
                            .and_then(|event| event.position())
                            .map(|(x, _)| x),
                    )
                    .map_or(dx, |(start, now)| now - start);
                {
                    let mut drag = view.drag.borrow_mut();
                    let Some(drag) = drag.as_mut() else { return };
                    if !drag.update(dx) {
                        return;
                    }
                }
                view.queue_drag_frame();
            });
        }
        {
            let view = Rc::downgrade(self);
            let started = started.clone();
            drag.connect_drag_end(move |_, _, _| {
                let Some(view) = view.upgrade() else { return };
                let Some(drag) = view.drag.borrow_mut().take() else {
                    return;
                };
                view.set_widths(&view.drag_layout(&drag).0);
                view.log_drag("end", &drag, started.take());
                if drag.moved() {
                    view.commit_drag(&drag);
                    crate::window::col_widths::persist(view.owner.window);
                }
            });
        }
        {
            let view = Rc::downgrade(self);
            drag.connect_cancel(move |_, _| {
                let Some(view) = view.upgrade() else { return };
                let Some(drag) = view.drag.borrow_mut().take() else {
                    return;
                };
                view.log_drag("cancelled", &drag, started.take());
                view.set_widths(&drag.baseline);
            });
        }
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let view = Rc::downgrade(self);
        click.connect_pressed(move |gesture, count, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            if count != 2 {
                return;
            }
            let Some(view) = view.upgrade() else { return };
            if let Some(active) = view.drag.borrow_mut().take() {
                view.set_widths(&active.baseline);
            }
            let Some(mut fitted) = view.begin_drag(key) else {
                return;
            };
            let natural = view
                .width
                .natural
                .borrow()
                .get(fitted.key())
                .copied()
                .unwrap_or_else(|| default_width(fitted.key()));
            fitted.width = f64::from(natural).clamp(fitted.min, fitted.max);
            view.set_widths(&view.drag_layout(&fitted).0);
            view.commit_drag(&fitted);
            view.log_layout("fit column");
            crate::window::col_widths::persist(view.owner.window);
        });
        handle.add_controller(drag.clone());
        handle.add_controller(click.clone());
        drag.group_with(&click);
        let cols = self.layout.cols.borrow();
        let resizes = cols
            .iter()
            .position(|(k, _)| *k == key)
            .is_some_and(|at| at + 1 < cols.len());
        handle.set_visible(resizes);
        handle.set_cursor_from_name(resizes.then_some("col-resize"));
    }

    fn queue_drag_frame(self: &Rc<Self>) {
        if self.drag_frame_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        self.body.add_tick_callback(move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.drag_frame_pending.set(false);
                let widths = view
                    .drag
                    .borrow()
                    .as_ref()
                    .map(|drag| view.drag_layout(drag).0);
                if let Some(widths) = widths {
                    view.set_widths(&widths);
                }
            }
            glib::ControlFlow::Break
        });
    }

    fn drag_layout(&self, drag: &ColumnDrag) -> (Vec<(&'static str, i32)>, Mode) {
        if drag.push.is_none() {
            return (drag.widths(), self.mode.get());
        }
        let keys: Vec<&'static str> = drag.baseline.iter().map(|(k, _)| *k).collect();
        let mut manual = crate::window::col_widths::manual_widths();
        manual.insert(
            crate::window::col_widths::NAME_OVERFLOW.to_string(),
            drag.target_width(),
        );
        distribute_widths(
            self.em(),
            &keys,
            &self.width.natural.borrow(),
            &manual,
            self.width.available.get(),
            &self.limits(),
            true,
            false,
        )
    }

    fn commit_drag(&self, drag: &ColumnDrag) {
        use crate::window::col_widths::{set_many, NAME_OVERFLOW};
        if drag.push.is_some() {
            let name = drag.target_width();
            let (_, mode) = self.drag_layout(drag);
            tracing::debug!(name, ?mode, "detail widths: name push committed");
            if mode == Mode::Overflow {
                set_many(&[(NAME_OVERFLOW, Some(name))]);
            } else {
                set_many(&[("name", Some(name)), (NAME_OVERFLOW, None)]);
            }
        } else {
            tracing::debug!(column = drag.key(), "detail widths: drag committed");
            self.commit_resize(drag);
        }
        self.log_layout("committed");
    }

    fn commit_resize(&self, drag: &ColumnDrag) {
        let widths = drag.widths();
        let last = widths.len().saturating_sub(1);
        let changes: Vec<_> = widths
            .iter()
            .zip(&drag.baseline)
            .enumerate()
            .filter(|(i, ((_, w), (_, b)))| *i != last && w != b)
            .map(|(_, ((key, width), _))| (*key, Some(*width)))
            .collect();
        // Preserve the committed geometry as the drag baseline.
        self.committing_widths.set(true);
        crate::window::col_widths::set_many(&changes);
        self.committing_widths.set(false);
    }

    fn set_columns(self: &Rc<Self>, keys: &[&'static str]) {
        let old = self.layout.cols.borrow().clone();
        let cols: Vec<(&'static str, i32)> = keys
            .iter()
            .map(|k| {
                (
                    *k,
                    old.iter()
                        .find(|(o, _)| o == k)
                        .map_or_else(|| default_width(k), |(_, w)| *w),
                )
            })
            .collect();
        *self.layout.cols.borrow_mut() = cols;
        self.columns_changed();
    }

    fn set_widths(&self, widths: &[(&'static str, i32)]) {
        if self.layout.cols.borrow().as_slice() == widths {
            return;
        }
        let mut changed = Vec::new();
        for (index, (key, w)) in self.layout.cols.borrow_mut().iter_mut().enumerate() {
            if let Some((_, nw)) = widths.iter().find(|(k, _)| k == key) {
                if *w != *nw {
                    *w = *nw;
                    changed.push(index);
                }
            }
        }
        // Keep widgets and gestures alive throughout a drag.
        for title in &self.header.borrow().titles {
            if let Some((_, width)) = widths.iter().find(|(key, _)| *key == title.key) {
                title.cell.set_size_request(*width, -1);
            }
        }
        self.rows.borrow_mut().retain(|weak| {
            if let Some(row) = weak.upgrade() {
                row.relayout_columns(&changed);
                true
            } else {
                false
            }
        });
        self.body.queue_resize();
    }

    fn redistribute(&self, reason: &'static str) {
        if let Some(drag) = self.drag.borrow_mut().take() {
            tracing::debug!(
                reason,
                column = drag.key(),
                "detail widths: drag cancelled by relayout"
            );
        }
        let keys: Vec<&'static str> = self.layout.cols.borrow().iter().map(|(k, _)| *k).collect();
        let (widths, mode) = distribute_widths(
            self.em(),
            &keys,
            &self.width.natural.borrow(),
            &crate::window::col_widths::manual_widths(),
            self.width.available.get(),
            &self.limits(),
            self.settled.get(),
            !self.settled.get() && self.mode.get() == Mode::Overflow,
        );
        let before = self.mode.replace(mode);
        if (before == Mode::Overflow) == (mode == Mode::Overflow) {
            self.glide_epoch.set(self.glide_epoch.get().wrapping_add(1));
            self.set_widths(&widths);
        } else {
            self.glide_to(widths);
        }
        self.log_layout(reason);
    }

    fn limits(&self) -> Limits {
        use super::detail_row::{CELL_PAD, NAME_ICON_PX};
        const TITLE_CHROME: i32 = 16 + 2 + 16 + 1;
        let em = self.em();
        let mut limits = Limits::default();
        for (key, _) in self.layout.cols.borrow().iter() {
            let soft = if *key == "name" {
                em * crate::tuning::columns::NAME_SOFT_CHARS + NAME_ICON_PX + 2 * CELL_PAD
            } else {
                col_floor_em(em, key)
            };
            let hard = (measure_text_px(&self.list, title_of(key)) + TITLE_CHROME).min(soft);
            limits.soft.insert(*key, soft);
            limits.hard.insert(*key, hard);
        }
        limits
    }

    fn weak_self(&self) -> std::rc::Weak<RowsView> {
        self.this.borrow().clone()
    }

    // Animation progress from frame times, and interpolated pixel widths.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn glide_to(&self, target: Vec<(&'static str, i32)>) {
        let epoch = self.glide_epoch.get().wrapping_add(1);
        self.glide_epoch.set(epoch);
        let animate = self.body.is_mapped()
            && gtk4::Settings::default().is_some_and(|s| s.is_gtk_enable_animations());
        if !animate {
            self.set_widths(&target);
            return;
        }
        let from = self.layout.cols.borrow().clone();
        let duration = crate::tuning::columns::GLIDE.as_micros() as f64;
        let start = std::cell::Cell::new(None::<i64>);
        let view = self.weak_self();
        self.body.add_tick_callback(move |_, clock| {
            let Some(view) = view.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if view.glide_epoch.get() != epoch {
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let t0 = *start.get().get_or_insert(now);
            start.set(Some(t0));
            let t = ((now - t0) as f64 / duration).clamp(0.0, 1.0);
            let eased = crate::window::sidebar_slide::ease_out(t);
            let widths: Vec<_> = target
                .iter()
                .map(|(key, to)| {
                    let from = from.iter().find(|(k, _)| k == key).map_or(*to, |(_, w)| *w);
                    (
                        *key,
                        (f64::from(from) + f64::from(to - from) * eased).round() as i32,
                    )
                })
                .collect();
            view.set_widths(&widths);
            if t < 1.0 {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }

    fn begin_drag(&self, edge: &str) -> Option<ColumnDrag> {
        let baseline = self.layout.cols.borrow().clone();
        let at = baseline.iter().position(|(k, _)| *k == edge)?;
        let manual = crate::window::col_widths::manual_widths();
        let mut drag = ColumnDrag::begin(self.em(), &baseline, &manual, at)?;
        drag.soft = self.visible_soft_widths(&baseline);
        if edge == "name" {
            let (last, _) = *baseline.last()?;
            let push = Push {
                available: self.width.available.get(),
                last_base: base_width(
                    self.em(),
                    last,
                    &self.width.natural.borrow(),
                    &sized_by_user(&[last], &manual),
                ),
            };
            drag = drag.pushing(push, self.limits().hard("name"));
        }
        Some(drag)
    }

    // Widget heights compare against graphene's `f32` bounds.
    #[allow(clippy::cast_precision_loss)]
    fn visible_soft_widths(&self, columns: &[(&'static str, i32)]) -> Vec<i32> {
        let mut soft = vec![crate::window::col_widths::MIN_WIDTH; columns.len()];
        for title in &self.header.borrow().titles {
            let Some(at) = columns.iter().position(|(key, _)| *key == title.key) else {
                continue;
            };
            let layout = title.label.layout().copy();
            layout.set_width(-1);
            layout.set_ellipsize(gtk4::pango::EllipsizeMode::None);
            let chrome = (title.button.width() - title.label.width()).max(0);
            soft[at] = soft[at].max(layout.pixel_size().0.saturating_add(chrome));
        }
        for row in self.rows.borrow().iter().filter_map(glib::WeakRef::upgrade) {
            if !row.is_mapped() {
                continue;
            }
            let Some(bounds) = row.compute_bounds(&self.list) else {
                continue;
            };
            if bounds.y() >= self.list.height() as f32 || bounds.y() + bounds.height() <= 0.0 {
                continue;
            }
            for (at, (key, _)) in columns.iter().enumerate() {
                if let Some(width) = row.natural_cell_width(key) {
                    soft[at] = soft[at].max(width);
                }
            }
        }
        soft
    }

    fn log_drag(
        &self,
        outcome: &'static str,
        drag: &ColumnDrag,
        started: Option<std::time::Instant>,
    ) {
        tracing::debug!(
            outcome,
            column = drag.key(),
            from = drag.baseline[drag.target].1,
            to = drag.target_width(),
            updates = drag.updates,
            clamp_hits = drag.clamp_hits,
            ms = started.map(|s| s.elapsed().as_millis()),
            "detail widths: drag"
        );
        self.log_layout("drag");
    }

    fn log_layout(&self, reason: &'static str) {
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let manual = crate::window::col_widths::manual_widths();
        let natural = self.width.natural.borrow();
        let cols = self.layout.cols.borrow();
        let shown: Vec<String> = cols
            .iter()
            .map(|(key, width)| {
                let star = if manual.contains_key(*key) { "*" } else { "" };
                match natural.get(*key).filter(|nat| **nat > *width) {
                    Some(nat) => format!("{key}{star}:{width}<{nat}"),
                    None => format!("{key}{star}:{width}"),
                }
            })
            .collect();
        let total: i32 = cols.iter().map(|(_, w)| *w).sum();
        let available = self.width.available.get();
        tracing::debug!(
            reason, available, overflow = (total - available).max(0), mode = ?self.mode.get(),
            settled = self.settled.get(), cols = %shown.join(" "), "detail widths: layout"
        );
    }

    fn em(&self) -> i32 {
        if self.width.em.get() <= 0 {
            self.width.em.set(measure_text_px(&self.list, "0").max(1));
        }
        self.width.em.get()
    }

    fn refit(&self, settled: bool) {
        let available = self.body.width();
        if available <= 0 {
            return;
        }
        let was_settled = self.settled.replace(settled);
        if available == self.width.available.get() && was_settled == settled {
            return;
        }
        self.width.available.set(available);
        self.redistribute(if settled { "refit (settled)" } else { "refit" });
    }

    fn columns_changed(self: &Rc<Self>) {
        *self.header.borrow_mut() = build_header(&self.layout, &self.sort_state);
        self.body.set_header(&self.header.borrow().bx);
        self.wire_header();
        self.redistribute("columns changed");
        // Cached text follows column positions, even when widths are unchanged.
        self.relayout_rows();
    }

    fn relayout_rows(&self) {
        self.rows.borrow_mut().retain(|w| match w.upgrade() {
            Some(row) => {
                row.relayout();
                true
            }
            None => false,
        });
        self.body.queue_resize();
    }
}

enum Hit {
    Name,
    Row(Option<PathBuf>),
}

fn install_sel_guard(widget: &gtk4::Widget, classify: fn(&gtk4::Widget, f64, f64) -> Hit) {
    let sel_guard = gtk4::GestureClick::new();
    sel_guard.set_button(gtk4::gdk::BUTTON_PRIMARY);
    sel_guard.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let pending: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
    let pend = pending.clone();
    sel_guard.connect_pressed(move |gesture, n_press, x, y| {
        let Some(view) = gesture.widget() else { return };
        let Some(win) = view
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
        else {
            return;
        };
        let path = match classify(&view, x, y) {
            Hit::Name => return,
            Hit::Row(path) => path,
        };
        let mods = gesture.current_event_state();
        let modified = mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK)
            || mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
        let Some(path) = path else {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            if !modified {
                win.clear_selection();
            }
            return;
        };
        gesture.set_state(gtk4::EventSequenceState::Claimed);
        if n_press >= 2 {
            win.launch_file(path);
            return;
        }
        if modified || !win.is_path_selected(&path) {
            pend.replace(None);
            win.select_path_with_modifiers(&path, mods);
        } else {
            pend.replace(Some(path));
        }
    });
    let pend = pending;
    sel_guard.connect_released(move |gesture, n_press, _, _| {
        let Some(path) = pend.borrow_mut().take() else {
            return;
        };
        if n_press != 1 {
            return;
        }
        let Some(win) = gesture
            .widget()
            .and_then(|v| v.root())
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
        else {
            return;
        };
        win.select_path_with_modifiers(&path, gesture.current_event_state());
    });
    widget.add_controller(sel_guard);
}

fn classify_rows(list: &gtk4::Widget, x: f64, y: f64) -> Hit {
    let Some(leaf) = list.pick(x, y, gtk4::PickFlags::DEFAULT) else {
        return Hit::Row(None);
    };
    let mut w = Some(leaf.clone());
    while let Some(cur) = w {
        if super::row_path(&cur).is_some() {
            if cur.is::<super::detail_row::DetailRow>() {
                return Hit::Name;
            }
            return Hit::Row(super::row_path(&cur));
        }
        if cur.type_().name() == "GtkListItemWidget" {
            return Hit::Row(cur.first_child().as_ref().and_then(super::row_path));
        }
        w = cur.parent();
    }
    tracing::debug!(target: "drake::selection", leaf = leaf.type_().name(), "sel/click: empty space");
    Hit::Row(None)
}

fn toggle_order(primary: Option<&(String, gtk4::SortType)>, key: &str) -> gtk4::SortType {
    match primary {
        Some((k, gtk4::SortType::Ascending)) if k == key => gtk4::SortType::Descending,
        _ => gtk4::SortType::Ascending,
    }
}

fn build_header(layout: &super::detail_row::ColumnLayout, sort_state: &SortState) -> RowsHeader {
    let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    bx.add_css_class("detail-header");
    let mut titles = Vec::new();
    for (key, width) in layout.cols.borrow().iter() {
        let label = gtk4::Label::new(Some(title_of(key)));
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        // The allocator owns width even when a Manual column is narrower than its title.
        label.set_max_width_chars(1);
        label.set_hexpand(true);
        label.set_xalign(if *key == "size" { 1.0 } else { 0.0 });
        let arrow = gtk4::Image::new();
        arrow.set_visible(false);
        let cell = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
        if *key == "size" {
            cell.append(&arrow);
            cell.append(&label);
        } else {
            cell.append(&label);
            cell.append(&arrow);
        }
        let title = gtk4::Button::new();
        title.set_child(Some(&cell));
        title.add_css_class("detail-title");
        title.set_focusable(false);
        let column = gtk4::Overlay::new();
        column.set_size_request(*width, -1);
        column.set_child(Some(&title));
        column.set_hexpand(false);
        // The sibling separator overlay keeps its gesture off the sort button.
        let handle = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        handle.set_size_request(6, -1);
        handle.set_halign(gtk4::Align::End);
        handle.set_focusable(false);
        column.add_overlay(&handle);
        bx.append(&column);
        titles.push(HeaderTitle {
            key,
            label,
            button: title,
            cell: column,
            handle,
            arrow,
        });
    }
    let filler = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    filler.set_hexpand(true);
    bx.append(&filler);
    let header = RowsHeader { bx, titles };
    header.show_arrows(sort_state.primary().as_ref());
    header
}

impl RowsHeader {
    fn show_arrows(&self, primary: Option<&(String, gtk4::SortType)>) {
        for t in &self.titles {
            match primary {
                Some((key, order)) if key == t.key => {
                    t.arrow.set_icon_name(Some(match order {
                        gtk4::SortType::Ascending => "pan-up-symbolic",
                        _ => "pan-down-symbolic",
                    }));
                    t.arrow.set_visible(true);
                }
                _ => t.arrow.set_visible(false),
            }
        }
    }

    fn title_widgets(&self) -> Vec<gtk4::Widget> {
        self.titles
            .iter()
            .map(|t| t.button.clone().upcast())
            .collect()
    }

    fn set_focusable(&self, on: bool) {
        for t in &self.titles {
            t.button.set_focusable(on);
            t.button.set_can_focus(on);
        }
    }
}

pub struct SortState {
    sort_model: crate::model::sorted::SortedModel,
    /// The folder's sort; kept while a hit list shows.
    primary: RefCell<Option<(&'static str, gtk4::SortType)>>,
    folders_first: std::cell::Cell<bool>,
    changed: RefCell<Vec<Box<dyn Fn()>>>,
    /// A recursive hit list shows: it starts in the order the walk found
    /// the hits, until a column is chosen (`hit_primary`).
    discovery: std::cell::Cell<bool>,
    /// The hit list's own sort, chosen while it shows; never the folder's.
    hit_primary: RefCell<Option<(&'static str, gtk4::SortType)>>,
}

impl SortState {
    fn new(sort_model: crate::model::sorted::SortedModel, folders_first: bool) -> Rc<Self> {
        let state = Rc::new(Self {
            sort_model,
            primary: RefCell::new(None),
            folders_first: std::cell::Cell::new(folders_first),
            changed: RefCell::new(Vec::new()),
            discovery: std::cell::Cell::new(false),
            hit_primary: RefCell::new(None),
        });
        state.install();
        state
    }

    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        self.changed.borrow_mut().push(Box::new(f));
    }

    fn emit_changed(&self) {
        for f in self.changed.borrow().iter() {
            f();
        }
    }

    /// The sort in force: the hit list's while one shows (`None` in
    /// discovery order), the folder's otherwise.
    pub fn primary(&self) -> Option<(String, gtk4::SortType)> {
        let primary = if self.discovery.get() {
            *self.hit_primary.borrow()
        } else {
            *self.primary.borrow()
        };
        primary.map(|(k, o)| (k.to_string(), o))
    }

    /// Whether a hit list shows, sorted or in discovery order.
    pub fn hit_list(&self) -> bool {
        self.discovery.get()
    }

    fn install(&self) {
        let primary = if self.discovery.get() {
            *self.hit_primary.borrow()
        } else {
            if self.hit_primary.borrow().is_some() {
                tracing::warn!("sort: a hit-list sort outlived its hit list");
            }
            *self.primary.borrow()
        };
        // Discovery order is the source order: no key, no folders first.
        let folders_first = primary.is_some() && self.folders_first.get();
        if self.discovery.get() && primary.is_some() {
            // Hits keep arriving: each must land in place at once.
            self.sort_model.stop_streaming();
        }
        self.sort_model.configure(
            primary.map_or("", |(k, _)| k),
            primary.is_some_and(|(_, order)| order == gtk4::SortType::Descending),
            folders_first,
        );
    }

    /// The user's sort: a column title clicked or sorted by key. On a hit
    /// list it sorts the hits only; the walk goes on and the folder's sort
    /// stays.
    pub fn set_primary(&self, key: &str, order: gtk4::SortType) {
        let chosen = canon_key(key).map(|k| (k, order));
        if self.discovery.get() {
            tracing::debug!(
                key,
                ?order,
                "sort: hit list sorted by the user, the walk goes on"
            );
            *self.hit_primary.borrow_mut() = chosen;
        } else {
            *self.primary.borrow_mut() = chosen;
        }
        self.emit_changed();
        self.install();
    }

    /// The folder's sort from its memory or a layout change; a hit list
    /// showing meanwhile keeps its own order.
    pub fn set_folder_primary(&self, key: &str, order: gtk4::SortType) {
        *self.primary.borrow_mut() = canon_key(key).map(|k| (k, order));
        if self.discovery.get() {
            tracing::debug!(key, ?order, "sort: folder sort stored behind the hit list");
            return;
        }
        self.emit_changed();
        self.install();
    }

    pub fn set_folders_first(&self, on: bool) {
        self.folders_first.set(on);
        self.install();
    }

    pub fn resort(&self) {
        self.sort_model.resort();
    }
}

pub struct DetailView {
    flat: std::cell::Cell<bool>,
    header_yield: RefCell<Option<Rc<dyn Fn()>>>,
    rows: Rc<RowsView>,
    git_visible: std::cell::Cell<bool>,
    sort_state: Rc<SortState>,
}

impl DetailView {
    // Called from window/mod.rs with an owned selection; the signature is shared outside the views.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new(
        owner: crate::model::ListOwner,
        sort_model: &crate::model::sorted::SortedModel,
        selection: gtk4::MultiSelection,
        on_rename: RenameCommit,
    ) -> Self {
        let sel_for_sort = selection.clone();
        let sort_state = SortState::new(sort_model.clone(), crate::config::load_folders_first());
        let rows = RowsView::new(owner, &selection, sort_state.clone(), on_rename);
        sort_model.set_window(owner.window);
        let view = Self {
            flat: std::cell::Cell::new(false),
            header_yield: RefCell::new(None),
            rows,
            git_visible: std::cell::Cell::new(false),
            sort_state: sort_state.clone(),
        };
        view.apply_column_config();
        sort_model.set_selection(&sel_for_sort);
        let focus = Rc::new(RefCell::new(None::<PathBuf>));
        let window = Rc::new(glib::WeakRef::<crate::window::DrakeWindow>::new());
        let owner = window.clone();
        view.widget().connect_root_notify(move |widget| {
            if let Some(win) = widget.root().and_downcast::<crate::window::DrakeWindow>() {
                owner.set(Some(&win));
            }
        });
        let owner = window.clone();
        sort_model.set_failure_handler(move || {
            if let Some(win) = owner.upgrade() {
                win.show_status_message(crate::strings::MSG_SORT_FAILED, tracing::Level::WARN);
            }
        });
        let owner = window.clone();
        sort_model.set_reorder_ready(move || {
            owner
                .upgrade()
                .is_none_or(|w| w.editing_name_cell().is_none())
        });
        let owner = window.clone();
        let saved = focus.clone();
        sort_model.connect_before_reorder(move || {
            *saved.borrow_mut() = owner
                .upgrade()
                .filter(super::super::DrakeWindow::focus_is_in_file_view)
                .and_then(|w| w.focused_path());
        });
        let model = sort_model.downgrade();
        sort_model.connect_after_reorder(move || {
            let Some(win) = window.upgrade() else { return };
            if let Some(path) = focus.take() {
                if let Some(pos) = model.upgrade().and_then(|m| m.position_of(&path)) {
                    match win.imp().tab().current_view.get() {
                        super::ViewKind::Detail => {
                            if let Some(dv) = win.imp().tab().detail_view.borrow().as_ref() {
                                dv.focus_to(pos);
                            }
                        }
                        super::ViewKind::Thumb => {
                            if let Some(tv) = win.imp().tab().thumbnail_view.borrow().as_ref() {
                                tv.focus_to(pos);
                            }
                        }
                    }
                }
            }
            crate::window::latency::trace(&win, "sort-applied", glib::monotonic_time());
        });
        view
    }

    pub fn set_header_yield(&self, yielder: Rc<dyn Fn()>) {
        *self.header_yield.borrow_mut() = Some(yielder);
    }

    /// A hit list shows (`on`) or the folder's listing is back: each hit
    /// list starts in discovery order, and leaving one restores the
    /// folder's sort.
    pub fn set_discovery_order(&self, on: bool) {
        if self.sort_state.discovery.get() == on {
            return;
        }
        let dropped = self.sort_state.hit_primary.borrow_mut().take();
        self.sort_state.discovery.set(on);
        tracing::debug!(hit_list = on, ?dropped, folder = ?self.sort_state.primary.borrow(), "sort: hit list order {}", if on { "starts in discovery order" } else { "ends, the folder's sort is back" });
        self.sort_state.install();
        self.rows
            .header
            .borrow()
            .show_arrows(self.primary_sort().as_ref());
    }

    /// Whether a recursive hit list shows in this view.
    pub fn hit_list(&self) -> bool {
        self.sort_state.hit_list()
    }

    pub fn apply_folders_first(&self, folders_first: bool) {
        self.sort_state.set_folders_first(folders_first);
    }

    pub fn connect_sort_changed(&self, f: impl Fn() + 'static) {
        self.sort_state.connect_changed(f);
    }

    pub fn request_visible_metadata(&self) {
        for row in self
            .rows
            .rows
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
        {
            if let Some(entry) = row.entry() {
                crate::model::stat_entry::request(&entry, self.rows.owner);
            }
        }
    }

    #[cfg(feature = "git")]
    pub fn set_git_column_visible(&self, visible: bool) {
        if self.git_visible.replace(visible) != visible {
            self.apply_column_config();
        }
    }

    pub fn header_titles(&self) -> Vec<gtk4::Widget> {
        self.rows.header.borrow().title_widgets()
    }

    pub fn set_header_focusable(&self, on: bool) {
        self.rows.header.borrow().set_focusable(on);
    }

    pub fn focus_first_header(&self) -> bool {
        self.set_header_focusable(true);
        match self.header_titles().first() {
            Some(t) => t.grab_focus(),
            None => false,
        }
    }

    pub fn focused_header_index(&self) -> Option<usize> {
        let focused = self.widget().root().and_then(|r| r.focus())?;
        self.header_titles()
            .iter()
            .position(|t| *t == focused || focused.is_ancestor(t))
    }

    pub fn click_header(&self, key: &str) -> bool {
        let button = self
            .rows
            .header
            .borrow()
            .titles
            .iter()
            .find(|t| t.key == key)
            .map(|t| t.button.clone());
        match button {
            Some(b) => {
                b.emit_clicked();
                true
            }
            None => false,
        }
    }

    pub fn sort_header_at(&self, i: usize) {
        let Some(key) = self.rows.header.borrow().titles.get(i).map(|t| t.key) else {
            return;
        };
        self.apply_sort(key, toggle_order(self.primary_sort().as_ref(), key));
        self.set_header_focusable(true);
        if let Some(t) = self.header_titles().get(i) {
            t.grab_focus();
        }
    }

    pub fn apply_column_config(&self) {
        if let Some(yielder) = self.header_yield.borrow().as_ref() {
            yielder();
        }
        let order = crate::config::load_column_order().unwrap_or_else(|| {
            ["name", "size", "mtime", "type", "info", "git"]
                .map(str::to_string)
                .to_vec()
        });
        let mut keys = Vec::new();
        for key in &order {
            if let Some(key) = canon_key(key) {
                if key == "folder"
                    || (key == "git" && (!cfg!(feature = "git") || !self.git_visible.get()))
                {
                    continue;
                }
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        if self.flat.get() {
            let pos = keys.iter().position(|k| *k == "name").map_or(0, |i| i + 1);
            keys.insert(pos, "folder");
        }
        self.rows.set_columns(&keys);
        if keys.contains(&"acl") {
            for row in self
                .rows
                .rows
                .borrow()
                .iter()
                .filter_map(glib::WeakRef::upgrade)
            {
                if let Some(entry) = row.entry() {
                    crate::model::stat_entry::request(&entry, self.rows.owner);
                }
            }
        }
    }

    pub fn set_flat(&self, on: bool) {
        if self.flat.replace(on) == on {
            return;
        }
        self.apply_column_config();
        if !on
            && self
                .sort_state
                .primary
                .borrow()
                .is_some_and(|(key, _)| key == "folder")
        {
            self.apply_folder_sort("name", gtk4::SortType::Ascending);
        }
    }

    pub fn page_step(&self, height: f64) -> u32 {
        let row_height = self
            .rows
            .list
            .first_child()
            .map_or(24, |row| row.height())
            .max(1);
        // A count of whole rows in a viewport height: non-negative and far below `u32::MAX`.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rows = (height / f64::from(row_height)).floor() as u32;
        rows.saturating_sub(1).max(1)
    }

    pub fn cancel_autofit(&self) {
        self.rows
            .autofit_epoch
            .set(self.rows.autofit_epoch.get().wrapping_add(1));
    }

    pub fn autofit_sliced(&self, model: &gio::ListModel) {
        let rows = &self.rows;
        let epoch = rows.autofit_epoch.get().wrapping_add(1);
        rows.autofit_epoch.set(epoch);
        let shown: Vec<_> = rows
            .layout
            .cols
            .borrow()
            .iter()
            .map(|(key, _)| (*key, title_of(key)))
            .collect();
        let entries: Vec<_> = (0..model.n_items().min(autofit_rows()))
            .filter_map(|i| model.item(i).and_downcast::<FileEntry>())
            .collect();
        let widget = rows.list.clone();
        let weak = Rc::downgrade(rows);
        glib::spawn_future_local(async move {
            let valid = || {
                weak.upgrade()
                    .is_some_and(|rows| rows.autofit_epoch.get() == epoch)
            };
            let Some(naturals) = measure_naturals(&widget, &shown, &entries, true, valid).await
            else {
                return;
            };
            let Some(rows) = weak.upgrade() else { return };
            if rows.autofit_epoch.get() != epoch
                || !rows
                    .layout
                    .cols
                    .borrow()
                    .iter()
                    .map(|(key, _)| *key)
                    .eq(shown.iter().map(|(key, _)| *key))
            {
                return;
            }
            let width = rows.body.width();
            if width <= 0 {
                return;
            }
            let _span = crate::perf::span("autofit-apply");
            rows.width.em.set(0);
            *rows.width.natural.borrow_mut() = naturals.into_iter().collect();
            rows.width.available.set(width);
            rows.redistribute("autofit");
            rows.relayout_rows();
            crate::perf::mark_once("columns-fitted");
        });
    }

    #[cfg(test)]
    pub fn autofit(&self, model: &gio::ListModel, available_px: i32) {
        if available_px <= 0 {
            return;
        }
        let rows = &self.rows;
        rows.width.em.set(0);
        let keys: Vec<_> = rows.layout.cols.borrow().iter().map(|(k, _)| *k).collect();
        let shown: Vec<_> = keys.iter().map(|k| (*k, title_of(k))).collect();
        let entries: Vec<_> = (0..model.n_items().min(autofit_rows()))
            .filter_map(|i| model.item(i).and_downcast::<FileEntry>())
            .collect();
        *rows.width.natural.borrow_mut() = glib::MainContext::default()
            .block_on(measure_naturals(
                &rows.list,
                &shown,
                &entries,
                false,
                || true,
            ))
            .unwrap_or_default()
            .into_iter()
            .collect();
        rows.width.available.set(available_px);
        rows.redistribute("autofit");
        rows.relayout_rows();
    }

    pub fn widget(&self) -> gtk4::Widget {
        self.rows.body.clone().upcast()
    }
    pub fn refit(&self, settled: bool) {
        self.rows.refit(settled);
    }

    pub fn body_width(&self) -> i32 {
        self.rows.body.width()
    }

    pub fn required_width(&self) -> i32 {
        let rows = &self.rows;
        let keys: Vec<&'static str> = rows.layout.cols.borrow().iter().map(|(k, _)| *k).collect();
        let _ = rows.em();
        required_width(&keys, &rows.limits())
    }
    pub fn primary_sort(&self) -> Option<(String, gtk4::SortType)> {
        self.sort_state.primary()
    }
    /// The user's sort (see [`SortState::set_primary`]).
    pub fn apply_sort(&self, key: &str, order: gtk4::SortType) {
        self.sort_state.set_primary(key, order);
        self.rows
            .header
            .borrow()
            .show_arrows(self.primary_sort().as_ref());
    }

    /// The folder's sort (see [`SortState::set_folder_primary`]).
    pub fn apply_folder_sort(&self, key: &str, order: gtk4::SortType) {
        self.sort_state.set_folder_primary(key, order);
        self.rows
            .header
            .borrow()
            .show_arrows(self.primary_sort().as_ref());
    }
    pub fn resort(&self) {
        self.sort_state.resort();
    }

    pub fn begin_rename(&self, path: &std::path::Path, mode: super::SelectMode) -> bool {
        for row in self
            .rows
            .rows
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
        {
            if row.row_path().as_deref() == Some(path) {
                row.begin_rename(mode);
                return true;
            }
        }
        false
    }

    pub fn scroll_to(&self, pos: u32) {
        self.rows.list.scroll_to(
            pos,
            gtk4::ListScrollFlags::FOCUS | gtk4::ListScrollFlags::SELECT,
            None,
        );
    }
    pub fn set_selection_model(&self, selection: Option<&gtk4::MultiSelection>) {
        self.rows.list.set_model(selection);
    }
    pub fn row_widget(&self, path: &std::path::Path) -> Option<gtk4::Widget> {
        self.rows
            .rows
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
            .find(|row| row.entry().is_some_and(|e| e.path() == path))
            .map(glib::object::Cast::upcast)
    }
    pub fn focus_to(&self, pos: u32) {
        self.rows
            .list
            .scroll_to(pos, gtk4::ListScrollFlags::FOCUS, None);
    }
    pub fn reveal(&self, pos: u32) {
        self.rows
            .list
            .scroll_to(pos, gtk4::ListScrollFlags::NONE, None);
    }
    pub fn set_search(
        &self,
        term: Option<&std::rc::Rc<crate::core::recursive_search::term::SearchTerm>>,
        current: Option<&std::path::Path>,
    ) {
        if self.rows.marks.set(term, current) {
            for row in self
                .rows
                .rows
                .borrow()
                .iter()
                .filter_map(glib::WeakRef::upgrade)
            {
                row.queue_draw();
            }
        }
    }
    pub fn connect_activate(&self, f: impl Fn(&FileEntry) + 'static) {
        self.rows.list.connect_activate(move |list, pos| {
            if let Some(entry) = list
                .model()
                .and_then(|m| m.item(pos))
                .and_downcast::<FileEntry>()
            {
                f(&entry);
            }
        });
    }
}

fn measure_text_px(widget: &impl IsA<gtk4::Widget>, text: &str) -> i32 {
    let layout = widget.as_ref().create_pango_layout(Some(text));
    let (w, _) = layout.pixel_size();
    w
}

fn col_floor_em(em: i32, key: &str) -> i32 {
    let chars = match key {
        "info" => 16,
        "size" => 7,
        _ => 10,
    };
    em * chars
}

async fn measure_naturals(
    widget: &impl IsA<gtk4::Widget>,
    shown: &[(&'static str, &str)],
    entries: &[FileEntry],
    sliced: bool,
    valid: impl Fn() -> bool,
) -> Option<Vec<(&'static str, i32)>> {
    let mut slice = std::time::Instant::now();
    let layout = widget.as_ref().create_pango_layout(None);
    let mut cache = std::collections::HashMap::<String, i32>::new();
    let shaped = std::cell::Cell::new(0usize);
    let mut measure = |text: &str| {
        *cache.entry(text.to_string()).or_insert_with(|| {
            shaped.set(shaped.get() + 1);
            layout.set_text(text);
            layout.pixel_size().0
        })
    };
    let em = measure("0").max(1);
    let pad = em * 2;
    let arrow_px = em + em / 2;
    let mut naturals = Vec::with_capacity(shown.len());
    for (key, title) in shown {
        let mut widest = measure(title) + arrow_px;
        let typical = match *key {
            "size" => crate::model::file_entry::format_size(999 * 1024 * 1024),
            "mtime" => crate::model::file_entry::format_mtime(4_102_444_799),
            "acl" => "owner:group rwxr-xr-x 755".to_string(),
            _ => String::new(),
        };
        widest = widest.max(measure(&typical));
        for entry in entries {
            if sliced && slice.elapsed() >= std::time::Duration::from_millis(2) {
                crate::perf::record("autofit-measure-slice", slice.elapsed(), None);
                glib::timeout_future_with_priority(
                    glib::Priority::LOW,
                    std::time::Duration::from_millis(1),
                )
                .await;
                if !valid() {
                    return None;
                }
                slice = std::time::Instant::now();
            }
            let w = measure(&cell_string(entry, key));
            if w > widest {
                widest = w;
            }
        }
        let icon = if *key == "name" {
            super::detail_row::NAME_ICON_PX
        } else {
            0
        };
        naturals.push((*key, widest + pad + icon));
    }
    crate::perf::record("autofit-measure-slice", slice.elapsed(), Some(shaped.get()));
    Some(naturals)
}

fn filler(keys: &[&str]) -> Option<usize> {
    keys.len().checked_sub(1)
}

fn sized_by_user(
    keys: &[&str],
    manual: &std::collections::HashMap<String, i32>,
) -> std::collections::HashMap<String, i32> {
    let mut manual = manual.clone();
    if let Some(f) = filler(keys) {
        manual.remove(keys[f]);
    }
    manual
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Fit,
    Squeezed,
    Overflow,
}

#[derive(Clone, Debug, Default)]
struct Limits {
    soft: std::collections::HashMap<&'static str, i32>,
    hard: std::collections::HashMap<&'static str, i32>,
}

impl Limits {
    fn soft(&self, key: &str) -> i32 {
        self.soft
            .get(key)
            .copied()
            .unwrap_or(crate::window::col_widths::MIN_WIDTH)
    }
    fn hard(&self, key: &str) -> i32 {
        self.hard
            .get(key)
            .copied()
            .unwrap_or(crate::window::col_widths::MIN_WIDTH)
            .min(self.soft(key))
    }
}

#[allow(clippy::too_many_arguments)]
// Column widths are i32 pixel sizes; i64 only carries intermediate sums.
#[allow(clippy::cast_possible_truncation)]
fn distribute_widths(
    em: i32,
    keys: &[&'static str],
    natural: &std::collections::HashMap<&'static str, i32>,
    manual: &std::collections::HashMap<String, i32>,
    available_px: i32,
    limits: &Limits,
    settled: bool,
    hold: bool,
) -> (Vec<(&'static str, i32)>, Mode) {
    let manual = sized_by_user(keys, manual);
    let mut widths: Vec<(&'static str, i32)> = keys
        .iter()
        .map(|&k| (k, base_width(em, k, natural, &manual)))
        .collect();
    if available_px <= 0 {
        return (widths, Mode::Fit);
    }
    let total =
        |widths: &[(&'static str, i32)]| -> i64 { widths.iter().map(|(_, w)| i64::from(*w)).sum() };
    let fits = |widths: &[(&'static str, i32)]| total(widths) <= i64::from(available_px);
    let last = filler(keys);
    let n = keys
        .iter()
        .position(|k| *k == "name")
        .filter(|n| Some(*n) != last);
    let dragged = n
        .and(
            manual
                .get(crate::window::col_widths::NAME_OVERFLOW)
                .copied(),
        )
        .map(|w| w.clamp(limits.hard("name"), crate::window::col_widths::MAX_WIDTH));
    if let (Some(n), Some(w)) = (n, dragged) {
        widths[n].1 = w;
    }
    let fill = |widths: &mut Vec<(&'static str, i32)>| {
        if let Some(f) = last {
            let rest = i64::from(available_px) - (total(widths) - i64::from(widths[f].1));
            if rest > i64::from(widths[f].1) {
                widths[f].1 = rest as i32;
            }
        }
    };
    let overflow = |widths: &mut Vec<(&'static str, i32)>, n: usize| {
        for (i, (key, width)) in widths.iter_mut().enumerate() {
            if i != n {
                *width = manual
                    .get(*key)
                    .copied()
                    .unwrap_or_else(|| limits.soft(key));
            }
        }
        let left = total(&widths[..n]);
        widths[n].1 = dragged.unwrap_or_else(|| {
            (i64::from(available_px) - left).max(i64::from(limits.hard("name"))) as i32
        });
    };
    if let (true, Some(n)) = (hold, n) {
        overflow(&mut widths, n);
        // One frame of slack hides trailing columns during fast drags.
        if dragged.is_none() {
            widths[n].1 += available_px / 2;
        }
        return (widths, Mode::Overflow);
    }
    fill(&mut widths);
    if fits(&widths) {
        return (
            widths,
            if dragged.is_some() {
                Mode::Squeezed
            } else {
                Mode::Fit
            },
        );
    }
    // Compress columns evenly to their soft floors; a dragged Name holds.
    let floors: Vec<i32> = widths
        .iter()
        .enumerate()
        .map(|(i, (key, w))| {
            if Some(i) == n && dragged.is_some() {
                *w
            } else {
                (*w).min(limits.soft(key))
            }
        })
        .collect();
    let excess = total(&widths) - i64::from(available_px);
    shrink_to(&mut widths, &floors, excess);
    if fits(&widths) {
        return (widths, Mode::Squeezed);
    }
    // Then compress every column except Name to its hard floor.
    let floors: Vec<i32> = widths
        .iter()
        .enumerate()
        .map(|(i, (key, w))| {
            if Some(i) == n {
                *w
            } else {
                (*w).min(limits.hard(key))
            }
        })
        .collect();
    let excess = total(&widths) - i64::from(available_px);
    shrink_to(&mut widths, &floors, excess);
    if fits(&widths) || !settled {
        return (widths, Mode::Squeezed);
    }
    let Some(n) = n else {
        return (widths, Mode::Squeezed);
    };
    overflow(&mut widths, n);
    if fits(&widths) {
        // A sufficiently narrow dragged Name brings every column back.
        fill(&mut widths);
        return (widths, Mode::Squeezed);
    }
    (widths, Mode::Overflow)
}

// Column widths are i32 pixel sizes; i64 only carries intermediate sums.
#[allow(clippy::cast_possible_truncation)]
fn shrink_to(widths: &mut [(&'static str, i32)], floors: &[i32], mut amount: i64) {
    while amount > 0 {
        let active = i64::try_from(
            widths
                .iter()
                .zip(floors)
                .filter(|((_, w), f)| w > f)
                .count(),
        )
        .unwrap_or(i64::MAX);
        if active == 0 {
            break;
        }
        let share = (amount / active).max(1);
        for ((_, width), floor) in widths.iter_mut().zip(floors) {
            let take = i64::from(*width - floor).max(0).min(share).min(amount);
            *width -= take as i32;
            amount -= take;
        }
    }
}

fn required_width(keys: &[&'static str], limits: &Limits) -> i32 {
    keys.iter().map(|k| limits.soft(k)).sum()
}

fn base_width(
    em: i32,
    key: &'static str,
    natural: &std::collections::HashMap<&'static str, i32>,
    manual: &std::collections::HashMap<String, i32>,
) -> i32 {
    match manual.get(key) {
        Some(width) => *width,
        None => natural
            .get(key)
            .copied()
            .unwrap_or_else(|| default_width(key))
            .max(col_floor_em(em, key)),
    }
}

struct ColumnDrag {
    baseline: Vec<(&'static str, i32)>,
    soft: Vec<i32>,
    target: usize,
    min: f64,
    max: f64,
    width: f64,
    last_dx: f64,
    updates: u32,
    clamp_hits: u32,
    push: Option<Push>,
}

#[derive(Clone, Copy, Debug)]
struct Push {
    available: i32,
    last_base: i32,
}

impl ColumnDrag {
    fn begin(
        _em: i32,
        baseline: &[(&'static str, i32)],
        _manual: &std::collections::HashMap<String, i32>,
        edge: usize,
    ) -> Option<Self> {
        use crate::window::col_widths::{MAX_WIDTH, MIN_WIDTH};
        let target = edge;
        let start = baseline.get(target)?.1;
        let right = edge.checked_add(1)?;
        let right_start = baseline.get(right)?.1;
        if baseline.iter().any(|(_, width)| *width <= 0) {
            return None;
        }
        let room = baseline[..=target]
            .iter()
            .try_fold(0_i32, |room, (_, width)| {
                room.checked_add((*width - MIN_WIDTH).max(0))
            })?;
        let right_room = baseline[right..]
            .iter()
            .try_fold(0_i32, |room, (_, width)| {
                room.checked_add((*width - MIN_WIDTH).max(0))
            })?;
        let min = start.checked_sub(room.min((MAX_WIDTH - right_start).max(0)))?;
        let max = start.checked_add(right_room.min((MAX_WIDTH - start).max(0)))?;
        Some(ColumnDrag {
            baseline: baseline.to_vec(),
            soft: vec![MIN_WIDTH; baseline.len()],
            target,
            min: f64::from(min),
            max: f64::from(max),
            width: f64::from(start),
            last_dx: 0.0,
            updates: 0,
            clamp_hits: 0,
            push: None,
        })
    }

    fn pushing(mut self, push: Push, hard: i32) -> Self {
        let start = self.baseline[self.target].1;
        self.min = f64::from(hard.min(start));
        self.max = f64::from(crate::window::col_widths::MAX_WIDTH.max(start));
        self.push = Some(push);
        self
    }

    fn key(&self) -> &'static str {
        self.baseline[self.target].0
    }

    fn target_width(&self) -> i32 {
        self.widths()[self.target].1
    }

    // Whole-pixel values from `round` compare exactly.
    #[allow(clippy::float_cmp)]
    fn moved(&self) -> bool {
        self.width.round() != f64::from(self.baseline[self.target].1)
    }

    // Clamping returns its input unchanged and `round` yields whole pixels, so exact
    // comparison is the intended test.
    #[allow(clippy::float_cmp)]
    fn update(&mut self, dx: f64) -> bool {
        if !dx.is_finite() {
            return false;
        }
        let before = self.width.round();
        let raw = self.width + (dx - self.last_dx);
        self.last_dx = dx;
        self.width = raw.clamp(self.min, self.max);
        self.updates = self.updates.saturating_add(1);
        if self.width != raw {
            self.clamp_hits = self.clamp_hits.saturating_add(1);
        }
        self.width.round() != before
    }

    // Column widths are i32 pixel sizes; i64 only carries intermediate sums.
    #[allow(clippy::cast_possible_truncation)]
    fn widths(&self) -> Vec<(&'static str, i32)> {
        let mut widths = self.baseline.clone();
        if let Some(push) = self.push {
            widths[self.target].1 = self.width.round() as i32;
            if let Some(last) = widths.last_mut() {
                last.1 = push.last_base;
            }
            let total: i64 = widths.iter().map(|(_, w)| i64::from(*w)).sum();
            let gap = i64::from(push.available) - total;
            if let (true, Some(last)) = (gap > 0, widths.last_mut()) {
                last.1 += gap as i32;
            }
            return widths;
        }
        let delta = self.width.round() as i64 - i64::from(self.baseline[self.target].1);
        if delta >= 0 {
            widths[self.target].1 += delta as i32;
            shrink_in_stages(
                &mut widths[self.target + 1..],
                &self.soft[self.target + 1..],
                delta,
                true,
            );
        } else {
            shrink_in_stages(
                &mut widths[..=self.target],
                &self.soft[..=self.target],
                -delta,
                false,
            );
            widths[self.target + 1].1 += (-delta) as i32;
        }
        widths
    }
}

// Column widths are i32 pixel sizes; i64 only carries intermediate sums.
#[allow(clippy::cast_possible_truncation)]
fn shrink_in_stages(
    widths: &mut [(&'static str, i32)],
    soft: &[i32],
    mut amount: i64,
    pushing_right: bool,
) {
    let hard = crate::window::col_widths::MIN_WIDTH;
    while amount > 0 {
        let active = widths
            .iter()
            .zip(soft)
            .filter(|(column, floor)| column.1 > **floor)
            .count();
        if active == 0 {
            break;
        }
        let share = (amount / i64::try_from(active).unwrap_or(i64::MAX)).max(1);
        for ((_, width), floor) in widths.iter_mut().zip(soft) {
            let take = i64::from((*width - *floor).max(0)).min(share).min(amount);
            *width -= take as i32;
            amount -= take;
        }
    }
    for offset in 0..widths.len() {
        if amount == 0 {
            break;
        }
        let at = if pushing_right {
            widths.len() - 1 - offset
        } else {
            offset
        };
        let take = i64::from((widths[at].1 - hard).max(0)).min(amount);
        widths[at].1 -= take as i32;
        amount -= take;
    }
}

fn autofit_rows() -> u32 {
    u32::try_from(crate::tuning::columns::AUTOFIT_ROWS).unwrap_or(u32::MAX)
}

fn cell_string(entry: &FileEntry, key: &str) -> String {
    super::detail_row::cell_text(entry, key)
}

fn canon_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "name" => "name",
        "size" => "size",
        "mtime" => "mtime",
        "type" => "type",
        "info" => "info",
        "git" => "git",
        "folder" => "folder",
        "acl" => "acl",
        _ => return None,
    })
}

#[cfg(test)]
mod width_tests {
    use super::*;
    use std::collections::HashMap;

    fn limits() -> Limits {
        let mut l = Limits::default();
        for (key, soft, hard) in [
            ("name", 150, 70),
            ("size", 56, 40),
            ("info", 128, 50),
            ("mtime", 80, 60),
        ] {
            l.soft.insert(key, soft);
            l.hard.insert(key, hard);
        }
        l
    }

    fn fit(
        keys: &[&'static str],
        natural: &HashMap<&'static str, i32>,
        manual: &HashMap<String, i32>,
        available: i32,
        settled: bool,
    ) -> (Vec<(&'static str, i32)>, Mode) {
        distribute_widths(
            8,
            keys,
            natural,
            manual,
            available,
            &limits(),
            settled,
            false,
        )
    }

    const KEYS: [&str; 3] = ["name", "size", "info"];

    fn natural() -> HashMap<&'static str, i32> {
        HashMap::from([("name", 400), ("size", 100), ("info", 300)])
    }

    #[test]
    fn wide_every_column_keeps_its_width_and_the_last_fills() {
        assert_eq!(
            fit(&KEYS, &natural(), &HashMap::new(), 1000, true),
            (vec![("name", 400), ("size", 100), ("info", 500)], Mode::Fit)
        );
    }

    #[test]
    fn narrower_all_columns_push_together_down_to_their_soft_floors() {
        assert_eq!(
            fit(&KEYS, &natural(), &HashMap::new(), 600, true),
            (
                vec![("name", 322), ("size", 56), ("info", 222)],
                Mode::Squeezed
            )
        );
    }

    #[test]
    fn then_all_but_name_push_down_to_their_hard_floors() {
        assert_eq!(
            fit(&KEYS, &natural(), &HashMap::new(), 300, true),
            (
                vec![("name", 150), ("size", 40), ("info", 110)],
                Mode::Squeezed
            )
        );
    }

    #[test]
    fn then_the_rest_slide_out_at_their_soft_floors_and_name_fills_to_the_edge() {
        assert_eq!(
            fit(&KEYS, &natural(), &HashMap::new(), 200, true),
            (
                vec![("name", 200), ("size", 56), ("info", 128)],
                Mode::Overflow
            )
        );
        assert_eq!(
            fit(&KEYS, &natural(), &HashMap::new(), 50, true).0[0],
            ("name", 70)
        );
        let manual = HashMap::from([("size".into(), 90)]);
        assert_eq!(
            fit(&KEYS, &natural(), &manual, 200, true).0[1],
            ("size", 90)
        );
    }

    #[test]
    fn while_the_layout_moves_nothing_slides_out() {
        assert_eq!(
            fit(&KEYS, &natural(), &HashMap::new(), 200, false),
            (
                vec![("name", 150), ("size", 40), ("info", 50)],
                Mode::Squeezed
            )
        );
    }

    #[test]
    fn overflow_holds_while_the_layout_moves_and_follows_the_edge() {
        assert_eq!(
            distribute_widths(
                8,
                &KEYS,
                &natural(),
                &HashMap::new(),
                900,
                &limits(),
                false,
                true
            ),
            (
                vec![("name", 1350), ("size", 56), ("info", 128)],
                Mode::Overflow
            )
        );
        assert_eq!(
            fit(&KEYS, &natural(), &HashMap::new(), 900, true).1,
            Mode::Fit
        );
    }

    #[test]
    fn name_fills_to_the_edge_after_the_columns_left_of_it() {
        let natural = HashMap::from([("size", 100), ("name", 400), ("info", 300)]);
        assert_eq!(
            fit(
                &["size", "name", "info"],
                &natural,
                &HashMap::new(),
                200,
                true
            ),
            (
                vec![("size", 56), ("name", 144), ("info", 128)],
                Mode::Overflow
            )
        );
    }

    #[test]
    fn a_dragged_name_stands_and_the_others_still_push_together() {
        let manual = HashMap::from([(crate::window::col_widths::NAME_OVERFLOW.into(), 300)]);
        assert_eq!(
            fit(&KEYS, &natural(), &manual, 200, true),
            (
                vec![("name", 300), ("size", 56), ("info", 128)],
                Mode::Overflow
            )
        );
        assert_eq!(
            fit(&KEYS, &natural(), &manual, 1000, true),
            (
                vec![("name", 300), ("size", 100), ("info", 600)],
                Mode::Squeezed
            )
        );
    }

    #[test]
    fn a_name_dragged_wider_from_a_fitting_layout_keeps_its_width() {
        let natural = HashMap::from([("name", 200), ("size", 100), ("info", 300)]);
        let manual = HashMap::from([(crate::window::col_widths::NAME_OVERFLOW.into(), 700)]);
        assert_eq!(
            fit(&KEYS, &natural, &manual, 800, true),
            (
                vec![("name", 700), ("size", 40), ("info", 60)],
                Mode::Squeezed
            )
        );
        assert_eq!(
            fit(&KEYS, &natural, &manual, 750, true),
            (
                vec![("name", 700), ("size", 56), ("info", 128)],
                Mode::Overflow
            )
        );
    }

    #[test]
    fn the_last_column_fills_and_its_stored_width_is_ignored() {
        let natural = HashMap::from([("name", 200)]);
        let manual = HashMap::from([("size".into(), 1000)]);
        assert_eq!(
            fit(&["name", "size"], &natural, &manual, 500, true),
            (vec![("name", 200), ("size", 300)], Mode::Fit)
        );
    }

    #[test]
    fn without_name_the_columns_push_together_to_their_hard_floors() {
        let natural = HashMap::from([("size", 70), ("mtime", 100)]);
        assert_eq!(
            fit(&["size", "mtime"], &natural, &HashMap::new(), 500, true),
            (vec![("size", 70), ("mtime", 430)], Mode::Fit)
        );
        assert_eq!(
            fit(&["size", "mtime"], &natural, &HashMap::new(), 100, true),
            (vec![("size", 40), ("mtime", 60)], Mode::Squeezed)
        );
    }

    #[test]
    fn the_sidebar_threshold_is_the_sum_of_the_soft_floors() {
        assert_eq!(required_width(&KEYS, &limits()), 150 + 56 + 128);
    }

    #[test]
    fn reset_and_hidden_columns_preserve_other_manual_widths() {
        let natural = HashMap::from([("name", 400), ("info", 300)]);
        let mut manual = HashMap::from([("name".into(), 240), ("info".into(), 180)]);
        assert_eq!(
            fit(&["name"], &natural, &manual, 800, true).0,
            vec![("name", 800)]
        );
        manual.remove("name");
        assert_eq!(
            fit(&["name", "info"], &natural, &manual, 800, true).0,
            vec![("name", 400), ("info", 400)]
        );
    }

    #[test]
    fn a_name_drag_pushes_the_columns_instead_of_squeezing_them() {
        let push = Push {
            available: 830,
            last_base: 100,
        };
        let mut d = drag(0, &HashMap::new()).pushing(push, 70);
        d.update(-100.0);
        assert_eq!(
            d.widths(),
            vec![
                ("name", 300),
                ("info", 160),
                ("size", 70),
                ("type", 100),
                ("mtime", 200)
            ]
        );
        d.update(200.0);
        assert_eq!(
            d.widths(),
            vec![
                ("name", 600),
                ("info", 160),
                ("size", 70),
                ("type", 100),
                ("mtime", 100)
            ]
        );
        d.update(-1000.0);
        assert_eq!(d.target_width(), 70);
    }

    fn layout() -> Vec<(&'static str, i32)> {
        vec![
            ("name", 400),
            ("info", 160),
            ("size", 70),
            ("type", 100),
            ("mtime", 100),
        ]
    }

    fn drag(edge: usize, manual: &HashMap<String, i32>) -> ColumnDrag {
        ColumnDrag::begin(8, &layout(), manual, edge).expect("separator resizes a column")
    }

    fn edge_x(widths: &[(&str, i32)], edge: usize) -> i32 {
        widths[..=edge].iter().map(|(_, w)| w).sum()
    }

    fn total(widths: &[(&str, i32)]) -> i32 {
        widths.iter().map(|(_, w)| w).sum()
    }

    #[test]
    fn pushing_right_widens_the_left_column_and_compresses_the_right_group_uniformly() {
        let mut d = drag(0, &HashMap::new());
        assert_eq!(d.key(), "name");
        d.update(30.0);
        assert_eq!(
            d.widths(),
            vec![
                ("name", 430),
                ("info", 152),
                ("size", 64),
                ("type", 92),
                ("mtime", 92)
            ]
        );
    }

    #[test]
    fn pushing_left_widens_the_right_neighbour_and_compresses_the_left_group() {
        let mut d = drag(1, &HashMap::new());
        d.update(-40.0);
        assert_eq!(
            d.widths(),
            vec![
                ("name", 380),
                ("info", 140),
                ("size", 110),
                ("type", 100),
                ("mtime", 100)
            ]
        );
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn every_separator_follows_the_pointer_and_the_row_stays_full() {
        for edge in 0..4 {
            for dx in [-250.0, -30.0, 25.0, 60.0] {
                let mut d = drag(edge, &HashMap::new());
                d.update(dx);
                let widths = d.widths();
                assert_eq!(
                    total(&widths),
                    total(&layout()),
                    "edge {edge} dx {dx}: no gap, no overflow"
                );
                if d.clamp_hits == 0 {
                    assert_eq!(
                        edge_x(&widths, edge),
                        edge_x(&layout(), edge) + dx as i32,
                        "edge {edge} dx {dx}"
                    );
                }
            }
        }
    }

    #[test]
    fn only_the_pushed_side_compresses() {
        let mut right = drag(2, &HashMap::new());
        right.update(20.0);
        assert_eq!(&right.widths()[..2], &layout()[..2]);
        let mut left = drag(1, &HashMap::new());
        left.update(-300.0);
        assert_eq!(&left.widths()[3..], &layout()[3..]);
    }

    #[test]
    fn the_end_of_the_row_resizes_nothing() {
        assert!(ColumnDrag::begin(8, &layout(), &HashMap::new(), 4).is_none());
    }

    #[test]
    fn soft_limits_go_first_then_the_farthest_column_yields_and_unwinds_first() {
        let mut d = drag(0, &HashMap::new());
        d.soft = vec![64, 150, 64, 90, 90];
        d.update(50.0);
        assert_eq!(
            d.widths(),
            vec![
                ("name", 450),
                ("info", 150),
                ("size", 64),
                ("type", 90),
                ("mtime", 76)
            ]
        );
        d.update(40.0);
        assert_eq!(
            d.widths(),
            vec![
                ("name", 440),
                ("info", 150),
                ("size", 64),
                ("type", 90),
                ("mtime", 86)
            ]
        );
    }

    #[test]
    fn overshoot_at_the_maximum_is_forgotten() {
        let mut d = drag(0, &HashMap::new());
        d.update(500.0);
        assert_eq!(d.target_width(), 574);
        assert!(d.clamp_hits > 0);
        d.update(499.0);
        assert_eq!(
            d.target_width(),
            573,
            "a 1 px reversal moves the separator at once"
        );
    }

    #[test]
    fn overshoot_at_the_minimum_is_forgotten_too() {
        let mut d = drag(0, &HashMap::new());
        d.update(-500.0);
        assert_eq!(d.target_width(), 64);
        d.update(-499.0);
        assert_eq!(
            d.target_width(),
            65,
            "a 1 px reversal moves the separator at once"
        );
        for dx in [-520.0, -400.0, -600.0, -599.0] {
            d.update(dx);
        }
        assert_eq!(d.target_width(), 65);
    }

    #[test]
    fn a_column_at_its_minimum_still_lets_its_separator_move_left() {
        let base = vec![
            ("name", 400),
            ("info", 160),
            ("size", 70),
            ("type", 64),
            ("mtime", 136),
        ];
        let mut d = ColumnDrag::begin(8, &base, &HashMap::new(), 3).unwrap();
        d.update(-50.0);
        assert_eq!(
            d.widths(),
            vec![
                ("name", 378),
                ("info", 138),
                ("size", 64),
                ("type", 64),
                ("mtime", 186)
            ]
        );
        assert_eq!(d.target_width(), 64);
        assert!(d.moved());
    }

    #[test]
    fn a_press_without_motion_moves_nothing() {
        let mut d = drag(2, &HashMap::new());
        d.update(0.0);
        assert!(!d.moved());
        assert_eq!(d.widths(), layout());
    }
}

#[cfg(test)]
mod perf {
    use super::*;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    fn settle(duration: Duration) {
        let context = glib::MainContext::default();
        let start = Instant::now();
        while start.elapsed() < duration {
            context.iteration(false);
            if !context.pending() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn frame(widget: &gtk4::Widget, label: &str, action: impl FnOnce()) {
        let done = Rc::new(Cell::new(false));
        let flag = done.clone();
        let label = label.to_owned();
        let start = glib::monotonic_time();
        action();
        crate::window::latency::measure(widget, start, move |times| {
            if let Some(t) = times {
                eprintln!(
                    "{label}: handler={:.2} work={:.2} to-screen={:?}",
                    t.handler_ms,
                    t.handler_ms + t.layout_ms.unwrap_or(0.0) + t.paint_ms.unwrap_or(0.0),
                    t.to_screen_ms()
                );
            }
            flag.set(true);
        });
        let deadline = Instant::now();
        while !done.get() && deadline.elapsed() < Duration::from_secs(3) {
            settle(Duration::from_millis(5));
        }
        assert!(done.get(), "no frame reported");
    }

    #[test]
    #[ignore = "Wayland timing harness; --ignored --nocapture --test-threads=1"]
    fn detail_rows_timing() {
        gtk4::init().expect("GTK display");
        crate::theme::apply();
        let source = gio::ListStore::new::<FileEntry>();
        let make = |i: u32, hidden: bool| {
            let e = FileEntry::new(
                &PathBuf::from(format!(
                    "/fixture/{}file{i}.txt",
                    if hidden { "." } else { "" }
                )),
                crate::core::effect::DType::File,
            );
            e.set_meta(1200 + u64::from(i), 1_700_000_000);
            e.set_info("24 lines");
            e.set_access_text("user:user rw-r--r-- 644");
            e
        };
        let initial: Vec<_> = (0..45).map(|i| make(i, i >= 6)).collect();
        source.splice(0, 0, &initial);
        let hidden = Rc::new(Cell::new(false));
        let show = hidden.clone();
        let filter = gtk4::CustomFilter::new(move |obj| {
            show.get()
                || !obj
                    .downcast_ref::<FileEntry>()
                    .unwrap()
                    .name()
                    .starts_with('.')
        });
        let filtered = gtk4::FilterListModel::new(Some(source.clone()), Some(filter.clone()));
        let model = crate::model::sorted::SortedModel::new(&filtered);
        let selection = gtk4::MultiSelection::new(Some(model.clone()));
        let dv = DetailView::new(
            crate::model::ListOwner { window: 0, list: 0 },
            &model,
            selection.clone(),
            Rc::new(|_, _| {}),
        );
        let tv = super::super::ThumbnailView::new(selection.clone(), Rc::new(|_, _| {}));
        tv.set_selection_model(None);
        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_child(Some(&dv.widget()));
        let window = gtk4::Window::builder()
            .title("Drake B6 timing")
            .default_width(1000)
            .default_height(700)
            .child(&scroll)
            .build();
        window.present();
        settle(Duration::from_millis(300));
        dv.autofit(model.upcast_ref(), 1000);
        let before = dv.rows.layout.cols.borrow().clone();
        let primary = dv.primary_sort();
        let size = before.iter().find(|(key, _)| *key == "size").unwrap().1;
        let last = before.last().unwrap().0;
        crate::window::col_widths::set("size", Some(size + 80));
        settle(Duration::from_millis(30));
        for (key, width) in &before {
            let actual = dv
                .rows
                .layout
                .cols
                .borrow()
                .iter()
                .find(|(k, _)| k == key)
                .unwrap()
                .1;
            let expected = match *key {
                "size" => width + 80,
                key if key == last => width - 80,
                _ => *width,
            };
            assert_eq!(actual, expected, "{key}");
        }
        assert_eq!(dv.primary_sort(), primary);
        {
            let header = dv.rows.header.borrow();
            for title in &header.titles {
                let expected = dv
                    .rows
                    .layout
                    .cols
                    .borrow()
                    .iter()
                    .find(|(k, _)| *k == title.key)
                    .unwrap()
                    .1;
                assert_eq!(
                    title.cell.width(),
                    expected,
                    "header/row alignment: {}",
                    title.key
                );
                if !title.handle.is_visible() {
                    continue;
                }
                let picked = title
                    .cell
                    .pick(
                        f64::from(expected - 2),
                        f64::from(title.cell.height() / 2),
                        gtk4::PickFlags::DEFAULT,
                    )
                    .unwrap();
                assert_eq!(
                    picked,
                    title.handle.clone().upcast::<gtk4::Widget>(),
                    "separator must bypass sort button"
                );
            }
        }
        crate::window::col_widths::set("size", None);
        for _ in 0..5 {
            frame(window.upcast_ref(), "show-hidden", || {
                hidden.set(true);
                filter.changed(gtk4::FilterChange::Different);
            });
            frame(window.upcast_ref(), "hide-hidden", || {
                hidden.set(false);
                filter.changed(gtk4::FilterChange::Different);
            });
        }
        let count = std::env::var("DRAKE_VIEW_ROWS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(548);
        let big: Vec<_> = (0..count).map(|i| make(i, false)).collect();
        frame(window.upcast_ref(), &format!("open-{count}"), || {
            source.splice(0, source.n_items(), &big);
        });
        for _ in 0..3 {
            frame(window.upcast_ref(), "detail-to-thumb", || {
                dv.set_selection_model(None);
                tv.prepare_width(scroll.width());
                tv.set_selection_model(Some(&selection));
                scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
                scroll.set_child(Some(tv.widget()));
            });
            let width = tv.widget().width();
            let cap = tv.widget().max_columns();
            assert!(
                cap <= (width.max(1).unsigned_abs()
                    / (crate::config::get().thumbnails.cell_px + 8))
                    .max(1),
                "tile budget must follow viewport width"
            );
            eprintln!(
                "thumbnail viewport: width={width} column-cap={cap} widgets={}",
                tv.widget().observe_children().n_items()
            );
            let mut child = tv.widget().first_child();
            let mut cell = None;
            while let Some(row) = child {
                if let Some(tile) = row.first_child().and_downcast::<super::super::DrakeRow>() {
                    cell = tile
                        .last_child()
                        .and_downcast::<super::super::DrakeNameCell>();
                    if cell.is_some() {
                        break;
                    }
                }
                child = row.next_sibling();
            }
            let cell = cell.expect("realized thumbnail name");
            assert!(cell.first_child().unwrap().is::<gtk4::Label>());
            cell.begin_rename(super::super::SelectMode::Stem);
            settle(Duration::from_millis(30));
            assert!(cell.is_editing());
            cell.stop_editing(false);
            settle(Duration::from_millis(30));
            assert!(!cell.is_editing());
            frame(window.upcast_ref(), "thumb-to-detail", || {
                tv.set_selection_model(None);
                dv.set_selection_model(Some(&selection));
                scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
                scroll.set_child(Some(&dv.widget()));
            });
        }
        assert!(!dv
            .rows
            .layout
            .cols
            .borrow()
            .iter()
            .any(|(key, _)| *key == "acl"));
        dv.rows.set_columns(&["name", "acl", "size"]);
        dv.autofit(model.upcast_ref(), 1000);
        settle(Duration::from_millis(100));
        assert_eq!(dv.header_titles().len(), 3);
        assert!(dv.begin_rename(&big[0].path(), super::super::SelectMode::Stem));
        settle(Duration::from_millis(100));
        window.close();
    }
}
