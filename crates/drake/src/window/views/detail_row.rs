use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::model::FileEntry;

#[derive(Default)]
pub struct ColumnLayout {
    pub cols: RefCell<Vec<(&'static str, i32)>>,
}

impl ColumnLayout {
    pub fn new(cols: &[(&'static str, i32)]) -> Rc<Self> {
        Rc::new(Self {
            cols: RefCell::new(cols.to_vec()),
        })
    }

    pub fn total_width(&self) -> i32 {
        self.cols.borrow().iter().map(|(_, w)| *w).sum()
    }

    pub fn key_at(&self, x: f64) -> Option<&'static str> {
        let mut left = 0.0;
        for (key, w) in self.cols.borrow().iter() {
            let right = left + f64::from(*w);
            if x >= left && x < right {
                return Some(key);
            }
            left = right;
        }
        None
    }
}

const ICON_PX: i32 = 16;
const ICON_GAP: i32 = 6;
pub const NAME_ICON_PX: i32 = ICON_PX + ICON_GAP;
pub const CELL_PAD: i32 = 8;
const ROW_PAD_Y: i32 = 2;
const PIN_BAR_PX: f32 = 3.0;
const CUT_OPACITY: f64 = 0.4;

const WATCHED: &[&str] = &[
    "size-text",
    "mtime-text",
    "type-text",
    "info",
    "git-symbol",
    "rel-dir",
    "name",
    "access-text",
];

thread_local! {
    static ICONS: RefCell<HashMap<String, gtk4::IconPaintable>> = RefCell::new(HashMap::new());
    static PALETTE: RefCell<Option<(String, String, gtk4::gdk::RGBA, gtk4::gdk::RGBA)>> = const { RefCell::new(None) };
}

struct CellStyle {
    align: gtk4::pango::Alignment,
    ellipsize: gtk4::pango::EllipsizeMode,
    muted: bool,
    small: bool,
    accent_mono: bool,
}

fn style_of(key: &str) -> CellStyle {
    use gtk4::pango::{Alignment as A, EllipsizeMode as E};
    let base = CellStyle {
        align: A::Left,
        ellipsize: E::End,
        muted: false,
        small: false,
        accent_mono: false,
    };
    match key {
        "size" => CellStyle {
            align: A::Right,
            muted: true,
            small: true,
            ..base
        },
        "mtime" | "info" | "acl" => CellStyle {
            muted: true,
            small: true,
            ..base
        },
        "folder" => CellStyle {
            ellipsize: E::Start,
            ..base
        },
        "git" => CellStyle {
            align: A::Center,
            accent_mono: true,
            ..base
        },
        _ => base,
    }
}

pub fn cell_text(entry: &FileEntry, key: &str) -> String {
    match key {
        "name" => entry.name(),
        "size" => entry.size_text(),
        "mtime" => entry.mtime_text(),
        "type" => entry.type_text(),
        "info" => entry.info(),
        "folder" => entry.rel_dir(),
        "git" => entry.git_symbol(),
        "acl" => entry.access_text(),
        _ => String::new(),
    }
}

pub(crate) fn palette(fallback: gtk4::gdk::RGBA) -> (gtk4::gdk::RGBA, gtk4::gdk::RGBA) {
    let config = crate::config::get();
    let muted_s = config.theme.get("fg-muted").cloned().unwrap_or_default();
    let accent_s = config.theme.get("accent").cloned().unwrap_or_default();
    PALETTE.with(|p| {
        let mut p = p.borrow_mut();
        if let Some((m, a, mc, ac)) = p.as_ref() {
            if *m == muted_s && *a == accent_s {
                return (*mc, *ac);
            }
        }
        let parse = |s: &str| gtk4::gdk::RGBA::parse(s).unwrap_or(fallback);
        let (mc, ac) = (parse(&muted_s), parse(&accent_s));
        *p = Some((muted_s, accent_s, mc, ac));
        (mc, ac)
    })
}

mod imp {
    // A GObject `imp` module shares its wrapper module's namespace.
    #[allow(clippy::wildcard_imports)]
    use super::*;

    /// A cell's laid-out text with the column key and width it was laid out for.
    type CellText = (gtk4::pango::Layout, &'static str, i32);

    #[derive(Default)]
    pub struct DetailRow {
        pub layout: RefCell<Option<Rc<ColumnLayout>>>,
        pub entry: RefCell<Option<FileEntry>>,
        pub entry_handlers: RefCell<Vec<glib::SignalHandlerId>>,
        pub texts: RefCell<Vec<Option<CellText>>>,
        pub icon: RefCell<Option<gtk4::IconPaintable>>,
        pub edit: RefCell<Option<super::super::DrakeNameCell>>,
        pub rename_timer: RefCell<Option<glib::SourceId>>,
        pub on_rename: RefCell<Option<super::super::detail::RenameCommit>>,
        pub marks: RefCell<Option<Rc<super::super::SearchMarks>>>,
        pub marks_seen: std::cell::Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DetailRow {
        const NAME: &'static str = "DrakeDetailRow";
        type Type = super::DetailRow;
        type ParentType = gtk4::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("detailrow");
            klass.set_accessible_role(gtk4::AccessibleRole::Row);
        }
    }

    impl ObjectImpl for DetailRow {
        fn dispose(&self) {
            if let Some(id) = self.rename_timer.take() {
                id.remove();
            }
            if let Some(cell) = self.edit.take() {
                cell.unparent();
            }
        }
    }

    impl WidgetImpl for DetailRow {
        // Widget pixel coordinates stay far inside the range `f32` represents exactly.
        #[allow(clippy::cast_precision_loss)]
        fn size_allocate(&self, _width: i32, height: i32, _baseline: i32) {
            let Some(cell) = self.edit.borrow().clone() else {
                return;
            };
            let Some(layout) = self.layout.borrow().clone() else {
                return;
            };
            let mut x = 0;
            for (key, w) in layout.cols.borrow().iter() {
                let cw = *w;
                if *key == "name" {
                    let text_x = x + CELL_PAD + ICON_PX + ICON_GAP;
                    let text_w = (cw - 2 * CELL_PAD - ICON_PX - ICON_GAP).max(0);
                    cell.allocate(
                        text_w,
                        height,
                        -1,
                        Some(
                            gtk4::gsk::Transform::new()
                                .translate(&gtk4::graphene::Point::new(text_x as f32, 0.0)),
                        ),
                    );
                    return;
                }
                x += cw;
            }
        }

        fn measure(&self, orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let _a = crate::perf::accumulate("detail-row-measure");
            if orientation == gtk4::Orientation::Horizontal {
                let w = self.layout.borrow().as_ref().map_or(0, |l| l.total_width());
                (0, w, -1, -1)
            } else {
                let text_h = self.obj().create_pango_layout(Some("Xg")).pixel_size().1;
                let h = text_h.max(ICON_PX) + 2 * ROW_PAD_Y;
                tracing::trace!(text_h, h, "detail row: measured height");
                (h, h, -1, -1)
            }
        }

        // Widget pixel coordinates stay far inside the range `f32` represents exactly.
        #[allow(clippy::cast_precision_loss)]
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let _a = crate::perf::accumulate("detail-row-snapshot");
            let obj = self.obj();
            let Some(layout) = self.layout.borrow().clone() else {
                return;
            };
            let Some(entry) = self.entry.borrow().clone() else {
                return;
            };
            let fg = obj.color();
            let (muted, accent) = palette(fg);
            let height = obj.height();
            let cols = layout.cols.borrow();
            let mut texts = self.texts.borrow_mut();
            let marks = self.marks.borrow().clone();
            let generation = marks.as_ref().map_or(0, |m| m.generation());
            if texts.len() != cols.len() || self.marks_seen.get() != generation {
                texts.clear();
                texts.resize(cols.len(), None);
                self.marks_seen.set(generation);
            }
            if marks.as_ref().is_some_and(|m| m.is_current(&entry.path())) {
                let (w, h) = (obj.width() as f32, height as f32);
                for rect in [
                    gtk4::graphene::Rect::new(0.0, 0.0, w, CURRENT_PX),
                    gtk4::graphene::Rect::new(0.0, h - CURRENT_PX, w, CURRENT_PX),
                    gtk4::graphene::Rect::new(0.0, 0.0, CURRENT_PX, h),
                    gtk4::graphene::Rect::new(w - CURRENT_PX, 0.0, CURRENT_PX, h),
                ] {
                    snapshot.append_color(&accent, &rect);
                }
            }
            let mut x = 0;
            for (i, (key, width)) in cols.iter().enumerate() {
                let mut text_x = x + CELL_PAD;
                let mut text_w = width - 2 * CELL_PAD;
                if *key == "name" {
                    if entry.pinned() {
                        snapshot.append_color(
                            &accent,
                            &gtk4::graphene::Rect::new(x as f32, 0.0, PIN_BAR_PX, height as f32),
                        );
                    }
                    if let Some(icon) = self.icon.borrow().as_ref() {
                        let link = entry.link_kind();
                        let broken = link == crate::model::file_entry::LinkKind::Broken;
                        snapshot.save();
                        snapshot.translate(&gtk4::graphene::Point::new(
                            text_x as f32,
                            ((height - ICON_PX) / 2) as f32,
                        ));
                        if broken {
                            snapshot.push_opacity(BROKEN_LINK_OPACITY);
                        }
                        icon.snapshot(snapshot, f64::from(ICON_PX), f64::from(ICON_PX));
                        if broken {
                            snapshot.pop();
                        }
                        if link != crate::model::file_entry::LinkKind::No {
                            let emblem = emblem_for(&*self.obj());
                            snapshot.translate(&gtk4::graphene::Point::new(
                                0.0,
                                (ICON_PX - EMBLEM_PX) as f32,
                            ));
                            emblem.snapshot(snapshot, f64::from(EMBLEM_PX), f64::from(EMBLEM_PX));
                        }
                        snapshot.restore();
                    }
                    text_x += ICON_PX + ICON_GAP;
                    text_w -= ICON_PX + ICON_GAP;
                }
                let editing_name = *key == "name" && self.edit.borrow().is_some();
                if text_w > 0 && !editing_name {
                    let fresh = !matches!(&texts[i], Some((_, k, w)) if k == key && *w == text_w);
                    if fresh {
                        let _a = crate::perf::accumulate("detail-row-text-layout");
                        let pl = text_layout(&obj, &entry, key, text_w);
                        if *key == "name" {
                            if let Some(m) = marks.as_ref() {
                                highlight(&pl, &m.hits(&entry.name()), accent);
                            }
                        }
                        texts[i] = Some((pl, key, text_w));
                    }
                    if let Some((pl, _, _)) = &texts[i] {
                        let style = style_of(key);
                        let color = if style.accent_mono {
                            accent
                        } else if style.muted {
                            muted
                        } else {
                            fg
                        };
                        let text_h = pl.pixel_size().1;
                        snapshot.save();
                        snapshot.push_clip(&gtk4::graphene::Rect::new(
                            x as f32,
                            -(height as f32),
                            *width as f32,
                            3.0 * height as f32,
                        ));
                        snapshot.translate(&gtk4::graphene::Point::new(
                            text_x as f32,
                            ((height - text_h) / 2) as f32,
                        ));
                        snapshot.append_layout(pl, &color);
                        snapshot.pop();
                        snapshot.restore();
                    }
                }
                x += width;
            }
            if let Some(cell) = self.edit.borrow().as_ref() {
                self.obj().snapshot_child(cell, snapshot);
            }
        }
    }
}

const CURRENT_PX: f32 = 2.0;

pub(crate) fn highlight(pl: &gtk4::pango::Layout, ranges: &[(u32, u32)], accent: gtk4::gdk::RGBA) {
    if ranges.is_empty() {
        return;
    }
    let attrs = pl.attributes().unwrap_or_default();
    insert_hits(&attrs, ranges, accent);
    pl.set_attributes(Some(&attrs));
}

pub(crate) fn insert_hits(
    attrs: &gtk4::pango::AttrList,
    ranges: &[(u32, u32)],
    accent: gtk4::gdk::RGBA,
) {
    // The channel is clamped to [0, 1] first, so the scaled value fits `u16`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let c = |v: f32| (v.clamp(0.0, 1.0) * 65535.0) as u16;
    for &(start, end) in ranges {
        let mut color = gtk4::pango::AttrColor::new_foreground(
            c(accent.red()),
            c(accent.green()),
            c(accent.blue()),
        );
        color.set_start_index(start);
        color.set_end_index(end);
        attrs.insert(color);
        let mut weight = gtk4::pango::AttrInt::new_weight(gtk4::pango::Weight::Bold);
        weight.set_start_index(start);
        weight.set_end_index(end);
        attrs.insert(weight);
    }
}

fn text_layout(
    widget: &DetailRow,
    entry: &FileEntry,
    key: &str,
    width: i32,
) -> gtk4::pango::Layout {
    let style = style_of(key);
    let pl = widget.create_pango_layout(Some(&cell_text(entry, key)));
    pl.set_width(width * gtk4::pango::SCALE);
    pl.set_ellipsize(style.ellipsize);
    pl.set_alignment(style.align);
    let attrs = gtk4::pango::AttrList::new();
    if style.small {
        attrs.insert(gtk4::pango::AttrFloat::new_scale(0.9));
    }
    if style.accent_mono {
        attrs.insert(gtk4::pango::AttrString::new_family("monospace"));
        attrs.insert(gtk4::pango::AttrInt::new_weight(gtk4::pango::Weight::Bold));
    }
    pl.set_attributes(Some(&attrs));
    pl
}

glib::wrapper! {
    pub struct DetailRow(ObjectSubclass<imp::DetailRow>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl DetailRow {
    pub fn new(
        layout: Rc<ColumnLayout>,
        on_rename: super::detail::RenameCommit,
        marks: Rc<super::SearchMarks>,
    ) -> Self {
        let row: Self = glib::Object::new();
        let imp = row.imp();
        *imp.layout.borrow_mut() = Some(layout);
        *imp.on_rename.borrow_mut() = Some(on_rename);
        *imp.marks.borrow_mut() = Some(marks);
        row.set_has_tooltip(true);
        row.connect_query_tooltip(|row, x, _, keyboard, tooltip| {
            let Some(entry) = row.entry() else { return false };
            let key = if keyboard { Some("name") } else {
                row.imp().layout.borrow().as_ref().and_then(|l| l.key_at(f64::from(x)))
            };
            let Some(key) = key else { return false };
            let text = cell_text(&entry, key);
            if text.is_empty() { return false; }
            if key == "acl" {
                tooltip.set_text(Some(&format!("{text}\nOwner:group · permissions · octal mode\n+ Extended or default ACL; ? ACL presence unreadable.\nGroup bits are the ACL mask when an extended ACL is present.")));
            } else { tooltip.set_text(Some(&text)); }
            true
        });
        row
    }

    pub(crate) fn cancel_click_rename(&self) {
        if let Some(id) = self.imp().rename_timer.take() {
            id.remove();
        }
    }

    pub(crate) fn schedule_click_rename(&self) {
        self.cancel_click_rename();
        let path = self.row_path();
        let weak = self.downgrade();
        let delay = u64::from(
            self.settings()
                .gtk_double_click_time()
                .max(1)
                .unsigned_abs(),
        );
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(delay), move || {
            let Some(row) = weak.upgrade() else { return };
            row.imp().rename_timer.take();
            if row.row_path() != path {
                return;
            }
            let Some(win) = row.root().and_downcast::<crate::window::DrakeWindow>() else {
                return;
            };
            if win.focused_path() == path
                && path.as_ref().is_some_and(|p| win.is_path_selected(p))
                && win
                    .imp()
                    .tab()
                    .selection
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| s.selection().size() == 1)
            {
                if let Some(path) = path {
                    win.begin_rename_at(&path, super::SelectMode::Stem);
                }
            }
        });
        *self.imp().rename_timer.borrow_mut() = Some(id);
    }

    pub fn begin_rename(&self, mode: super::SelectMode) {
        let Some(entry) = self.entry() else { return };
        if self.imp().edit.borrow().is_some() {
            return;
        }
        let cell = super::DrakeNameCell::new();
        cell.add_css_class("rows-rename");
        cell.set_text(&entry.name());
        cell.set_path(entry.path());
        cell.set_parent(self);

        let on_rename = self.imp().on_rename.borrow().clone();
        let weak = self.downgrade();
        cell.connect_commit(move |c, new_name| {
            if let Some(cb) = &on_rename {
                cb(c.path(), new_name.to_string());
            }
            if let Some(row) = weak.upgrade() {
                row.end_rename_deferred();
            }
        });
        let weak = self.downgrade();
        cell.connect_cancel(move |_| {
            if let Some(row) = weak.upgrade() {
                row.end_rename_deferred();
            }
        });

        cell.begin_rename(mode);
        *self.imp().edit.borrow_mut() = Some(cell);
        self.queue_allocate();
        self.queue_draw();
    }

    fn end_rename(&self) {
        if let Some(cell) = self.imp().edit.take() {
            cell.unparent();
        }
        self.queue_draw();
    }

    /// Defer teardown until the cell's commit/cancel signal has finished.
    fn end_rename_deferred(&self) {
        let weak = self.downgrade();
        gtk4::glib::idle_add_local_once(move || {
            if let Some(row) = weak.upgrade() {
                row.end_rename();
            }
        });
    }

    pub fn is_editing(&self) -> bool {
        self.imp()
            .edit
            .borrow()
            .as_ref()
            .is_some_and(super::name_cell::DrakeNameCell::is_editing)
    }

    pub fn hits_name(&self, x: f64) -> bool {
        let Some(layout) = self.imp().layout.borrow().clone() else {
            return false;
        };
        let mut cx = 0i32;
        for (key, w) in layout.cols.borrow().iter() {
            let cw = *w;
            if *key == "name" {
                let text_start = cx + CELL_PAD + ICON_PX + ICON_GAP;
                return x >= f64::from(text_start) && x < f64::from(cx + cw);
            }
            cx += cw;
        }
        false
    }

    pub fn bind(&self, entry: &FileEntry) {
        self.unbind();
        let imp = self.imp();
        *imp.icon.borrow_mut() = Some(icon_for(self, &entry.icon_mime()));
        let mut ids = Vec::new();
        let weak = self.downgrade();
        ids.push(entry.connect_notify_local(Some("link"), move |e, _| {
            if let Some(row) = weak.upgrade() {
                *row.imp().icon.borrow_mut() = Some(icon_for(&row, &e.icon_mime()));
                row.queue_draw();
            }
        }));
        for prop in WATCHED {
            let weak = self.downgrade();
            ids.push(entry.connect_notify_local(Some(prop), move |_, _| {
                if let Some(row) = weak.upgrade() {
                    row.imp().texts.borrow_mut().clear();
                    row.update_accessible();
                    row.queue_draw();
                }
            }));
        }
        let weak = self.downgrade();
        ids.push(entry.connect_notify_local(Some("cut"), move |e, _| {
            if let Some(row) = weak.upgrade() {
                row.set_opacity(if e.cut() { CUT_OPACITY } else { 1.0 });
            }
        }));
        let weak = self.downgrade();
        ids.push(entry.connect_notify_local(Some("pinned"), move |_, _| {
            if let Some(row) = weak.upgrade() {
                row.queue_draw();
            }
        }));
        *imp.entry_handlers.borrow_mut() = ids;
        self.set_opacity(if entry.cut() { CUT_OPACITY } else { 1.0 });
        *imp.entry.borrow_mut() = Some(entry.clone());
        self.update_accessible();
        self.queue_draw();
    }

    pub fn unbind(&self) {
        self.cancel_click_rename();
        if self.imp().edit.borrow().is_some() {
            self.end_rename();
        }
        let imp = self.imp();
        if let Some(old) = imp.entry.borrow_mut().take() {
            for id in imp.entry_handlers.borrow_mut().drain(..) {
                old.disconnect(id);
            }
        }
        imp.texts.borrow_mut().clear();
        self.set_opacity(1.0);
    }

    pub fn entry(&self) -> Option<FileEntry> {
        self.imp().entry.borrow().clone()
    }

    pub fn natural_cell_width(&self, key: &str) -> Option<i32> {
        let entry = self.entry()?;
        let layout = text_layout(self, &entry, key, 0);
        layout.set_width(-1);
        layout.set_ellipsize(gtk4::pango::EllipsizeMode::None);
        let chrome = 2 * CELL_PAD + if key == "name" { NAME_ICON_PX } else { 0 };
        Some(layout.pixel_size().0.saturating_add(chrome))
    }

    /// Whether the drawn text of column `key` is ellipsized; `None` before
    /// the row drew it.
    #[cfg(feature = "test-hooks")]
    pub fn text_cut(&self, key: &str) -> Option<bool> {
        self.imp()
            .texts
            .borrow()
            .iter()
            .flatten()
            .find(|(_, k, _)| *k == key)
            .map(|(layout, _, _)| layout.is_ellipsized())
    }

    pub fn row_path(&self) -> Option<PathBuf> {
        self.imp()
            .entry
            .borrow()
            .as_ref()
            .map(crate::model::file_entry::FileEntry::path)
    }

    pub fn relayout(&self) {
        self.imp().texts.borrow_mut().clear();
        self.queue_resize();
        self.queue_draw();
    }

    pub fn relayout_columns(&self, columns: &[usize]) {
        let mut texts = self.imp().texts.borrow_mut();
        for &column in columns {
            if let Some(text) = texts.get_mut(column) {
                *text = None;
            }
        }
        drop(texts);
        self.queue_resize();
        self.queue_draw();
    }

    fn update_accessible(&self) {
        let Some(entry) = self.entry() else { return };
        let Some(layout) = self.imp().layout.borrow().clone() else {
            return;
        };
        let rest: Vec<String> = layout
            .cols
            .borrow()
            .iter()
            .filter(|(k, _)| *k != "name")
            .map(|(k, _)| cell_text(&entry, k))
            .filter(|s| !s.trim().is_empty())
            .collect();
        self.update_property(&[
            gtk4::accessible::Property::Label(&entry.name()),
            gtk4::accessible::Property::Description(&rest.join(", ")),
        ]);
    }
}

const EMBLEM_PX: i32 = 10;
const BROKEN_LINK_OPACITY: f64 = 0.45;

fn emblem_for(widget: &impl IsA<gtk4::Widget>) -> gtk4::IconPaintable {
    thread_local! {
        static EMBLEM: std::cell::RefCell<Option<gtk4::IconPaintable>> = const { std::cell::RefCell::new(None) };
    }
    EMBLEM.with(|e| {
        if let Some(p) = e.borrow().as_ref() {
            return p.clone();
        }
        let theme = gtk4::IconTheme::for_display(&widget.display());
        let paintable = theme.lookup_icon(
            "emblem-symbolic-link",
            &[],
            EMBLEM_PX,
            widget.scale_factor(),
            gtk4::TextDirection::None,
            gtk4::IconLookupFlags::empty(),
        );
        *e.borrow_mut() = Some(paintable.clone());
        paintable
    })
}

fn icon_for(widget: &impl IsA<gtk4::Widget>, mime: &str) -> gtk4::IconPaintable {
    ICONS.with(|icons| {
        if let Some(p) = icons.borrow().get(mime) {
            return p.clone();
        }
        let theme = gtk4::IconTheme::for_display(&widget.display());
        let gicon = gtk4::gio::content_type_get_icon(mime);
        let paintable = theme.lookup_by_gicon(
            &gicon,
            ICON_PX,
            widget.scale_factor(),
            gtk4::TextDirection::None,
            gtk4::IconLookupFlags::empty(),
        );
        icons
            .borrow_mut()
            .insert(mime.to_string(), paintable.clone());
        paintable
    })
}
