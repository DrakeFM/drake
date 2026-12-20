use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gtk4::prelude::*;

use super::pdf_find::{FindRun, FindStatus};
use super::pdf_session::client::PdfSession;
use super::pdf_session::wire::{Event, PtRect, SelectStyle};
use super::{Preview, PreviewView, Renderer, ViewKind};

const RUNWAY: f64 = crate::tuning::preview::PDF_RUNWAY;
const MARGIN: i32 = 8;
const MAX_IN_FLIGHT: usize = crate::tuning::preview::PDF_PAGES_IN_FLIGHT;
const RERENDER_SLACK_PX: u32 = 2;
const RESIZE_DEBOUNCE: std::time::Duration = crate::tuning::preview::PDF_RESIZE_DEBOUNCE;

pub struct PdfRenderer;

const PDF_VIEWS: &[PreviewView] = &[PreviewView {
    kind: ViewKind::Reader,
    glyph: "▤",
}];

impl Renderer for PdfRenderer {
    fn views(&self) -> &'static [PreviewView] {
        PDF_VIEWS
    }

    fn render(&self, path: &Path) -> Preview {
        Preview::Sync(PdfView::build(path, None))
    }

    fn render_with_status(
        &self,
        path: &Path,
        _kind: ViewKind,
        status: super::PreviewStatus,
    ) -> Preview {
        Preview::Sync(PdfView::build(path, Some(status)))
    }
}

pub(super) fn pdf_widget(path: &Path, status: Option<super::PreviewStatus>) -> gtk4::Widget {
    PdfView::build(path, status)
}

struct Slot {
    size_pt: (f64, f64),
    picture: gtk4::Picture,
    marks: gtk4::DrawingArea,
    found: gtk4::DrawingArea,
    rendered_w: u32,
    requested_w: u32,
    failed: bool,
}

struct PdfSelection {
    page: u32,
    text: String,
    rects: Vec<PtRect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SelectReq {
    page: u32,
    rect: PtRect,
    style: SelectStyle,
}

#[derive(Default)]
struct SelectQueue {
    next_seq: u32,
    in_flight: Option<u32>,
    show_in_flight: bool,
    pending: Option<SelectReq>,
}

impl SelectQueue {
    fn submit(&mut self, req: SelectReq) -> Option<(u32, SelectReq)> {
        self.pending = Some(req);
        if self.in_flight.is_some() {
            return None;
        }
        self.send_pending()
    }

    fn answer(&mut self, seq: u32) -> (bool, Option<(u32, SelectReq)>) {
        if self.in_flight != Some(seq) {
            return (false, None);
        }
        self.in_flight = None;
        let show = self.show_in_flight;
        (show, self.send_pending())
    }

    fn cancel(&mut self) {
        self.pending = None;
        self.show_in_flight = false;
    }

    fn send_pending(&mut self) -> Option<(u32, SelectReq)> {
        let req = self.pending.take()?;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.in_flight = Some(self.next_seq);
        self.show_in_flight = true;
        Some((self.next_seq, req))
    }
}

fn widget_to_pt((x, y): (f64, f64), size: (f64, f64), page_pt: (f64, f64)) -> (f64, f64) {
    if size.0 <= 0.0 || size.1 <= 0.0 {
        return (0.0, 0.0);
    }
    (
        (x / size.0 * page_pt.0).clamp(0.0, page_pt.0),
        (y / size.1 * page_pt.1).clamp(0.0, page_pt.1),
    )
}

fn pt_rects_to_widget(
    rects: &[PtRect],
    size: (f64, f64),
    page_pt: (f64, f64),
) -> Vec<(f64, f64, f64, f64)> {
    if page_pt.0 <= 0.0 || page_pt.1 <= 0.0 {
        return Vec::new();
    }
    let (sx, sy) = (size.0 / page_pt.0, size.1 / page_pt.1);
    rects
        .iter()
        .map(|r| (r.0 * sx, r.1 * sy, (r.2 - r.0) * sx, (r.3 - r.1) * sy))
        .collect()
}

pub(super) const SELECTABLE_CONTENT_CLASS: &str = "drake-selectable-content";

type ViewEntry = (
    gtk4::glib::WeakRef<gtk4::Box>,
    std::rc::Weak<RefCell<PdfView>>,
);

thread_local! {
    static VIEWS: RefCell<Vec<ViewEntry>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn focused_view(focus: &gtk4::Widget) -> Option<PdfHandle> {
    VIEWS.with(|views| {
        views.borrow().iter().find_map(|(vbox, state)| {
            let vbox = vbox.upgrade()?;
            (focus == vbox.upcast_ref::<gtk4::Widget>() || focus.is_ancestor(&vbox))
                .then(|| state.upgrade().map(PdfHandle))
                .flatten()
        })
    })
}

pub(super) fn view_in(w: &gtk4::Widget) -> Option<PdfHandle> {
    VIEWS.with(|views| {
        views.borrow().iter().find_map(|(vbox, state)| {
            let vbox = vbox.upgrade()?;
            (w == vbox.upcast_ref::<gtk4::Widget>() || vbox.is_ancestor(w))
                .then(|| state.upgrade().map(PdfHandle))
                .flatten()
        })
    })
}

pub(super) type FindNotify = Rc<dyn Fn(FindStatus)>;
pub(super) type TextAnswer = Rc<dyn Fn(bool)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextLayer {
    Unknown,
    Probing { seq: u32, page: u32 },
    Some,
    None,
}

#[derive(Clone)]
pub(super) struct PdfHandle(Rc<RefCell<PdfView>>);

impl PdfHandle {
    pub(super) fn selected_text(&self) -> Option<String> {
        self.0
            .borrow()
            .selection
            .as_ref()
            .map(|s| s.text.clone())
            .filter(|t| !t.is_empty())
    }

    pub(super) fn clear_selection(&self) -> bool {
        PdfView::clear_selection(&self.0)
    }

    pub(super) fn find(&self, query: &str, notify: FindNotify) {
        PdfView::start_find(&self.0, query.to_string(), notify);
    }

    pub(super) fn find_clear(&self) {
        PdfView::clear_find(&self.0);
    }

    pub(super) fn release(&self) {
        PdfView::clear_find(&self.0);
        self.0.borrow_mut().text_answer = None;
    }

    pub(super) fn probe_text(&self, answer: TextAnswer) {
        PdfView::probe_text(&self.0, answer);
    }

    pub(super) fn find_step(&self, forward: bool) {
        PdfView::step_find(&self.0, forward);
    }

    pub(super) fn same(&self, other: &PdfHandle) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

struct PdfView {
    status: Option<super::PreviewStatus>,
    vbox: gtk4::Box,
    session: Option<PdfSession>,
    pages: Vec<Slot>,
    viewport: (f64, f64),
    scroll: Option<gtk4::ScrolledWindow>,
    in_flight: usize,
    resize_debounce: Option<gtk4::glib::SourceId>,
    select: SelectQueue,
    selection: Option<PdfSelection>,
    drag_origin: Option<(u32, (f64, f64))>,
    page_in_view: u32,
    find: Option<FindRun>,
    find_seq: u32,
    find_notify: Option<FindNotify>,
    find_pending: Option<String>,
    text: TextLayer,
    text_answer: Option<TextAnswer>,
}

impl PdfView {
    fn build(path: &Path, status: Option<super::PreviewStatus>) -> gtk4::Widget {
        let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, MARGIN);
        vbox.set_margin_top(MARGIN);
        vbox.set_margin_bottom(MARGIN);
        vbox.set_margin_start(MARGIN);
        vbox.set_margin_end(MARGIN);

        let state = Rc::new(RefCell::new(PdfView {
            status,
            vbox: vbox.clone(),
            session: None,
            pages: Vec::new(),
            viewport: (0.0, 0.0),
            scroll: None,
            in_flight: 0,
            resize_debounce: None,
            select: SelectQueue::default(),
            selection: None,
            drag_origin: None,
            page_in_view: 0,
            find: None,
            find_seq: 0,
            find_notify: None,
            find_pending: None,
            text: TextLayer::Unknown,
            text_answer: None,
        }));
        vbox.add_css_class(SELECTABLE_CONTENT_CLASS);
        vbox.set_focusable(true);
        vbox.set_focus_on_click(true);
        VIEWS.with(|views| {
            let mut views = views.borrow_mut();
            views.retain(|(w, s)| w.upgrade().is_some() && s.strong_count() > 0);
            views.push((vbox.downgrade(), Rc::downgrade(&state)));
        });

        let session = {
            let weak = Rc::downgrade(&state);
            PdfSession::spawn(path, move |ev| {
                if let Some(state) = weak.upgrade() {
                    Self::on_event(&state, ev);
                }
            })
        };
        state.borrow_mut().session = Some(session);

        let status = state.borrow().status.clone();
        if let Some(status) = status {
            let weak = Rc::downgrade(&state);
            status.on_end(move || {
                if let Some(state) = weak.upgrade() {
                    let mut s = state.borrow_mut();
                    s.session = None;
                    if let Some(pending) = s.resize_debounce.take() {
                        pending.remove();
                    }
                }
            });
        }

        {
            let state = state.clone();
            vbox.connect_unrealize(move |_| {
                let mut s = state.borrow_mut();
                s.session = None;
                if let Some(pending) = s.resize_debounce.take() {
                    pending.remove();
                }
            });
        }

        let hooks: Rc<RefCell<Vec<(gtk4::Adjustment, gtk4::glib::SignalHandlerId)>>> =
            Rc::new(RefCell::new(Vec::new()));
        {
            let hooks = hooks.clone();
            vbox.connect_unmap(move |_| {
                for (adj, id) in hooks.borrow_mut().drain(..) {
                    adj.disconnect(id);
                }
                tracing::debug!("pdf: unmapped, adjustment handlers released");
            });
        }
        vbox.connect_map(move |vbox| {
            if !hooks.borrow().is_empty() {
                return;
            }
            let Some(sw) = vbox
                .ancestor(gtk4::ScrolledWindow::static_type())
                .and_downcast::<gtk4::ScrolledWindow>()
            else {
                return;
            };
            state.borrow_mut().scroll = Some(sw.clone());
            if let Some(viewport) = vbox.parent().and_downcast::<gtk4::Viewport>() {
                viewport.set_scroll_to_focus(false);
            }
            let vadj = sw.vadjustment();
            let hadj = sw.hadjustment();
            let on_value = {
                let state = state.clone();
                vadj.connect_value_changed(move |_| Self::request(&state))
            };
            let on_vchanged = {
                let state = state.clone();
                vadj.connect_changed(move |_| Self::on_viewport(&state))
            };
            let on_hchanged = {
                let state = state.clone();
                hadj.connect_changed(move |_| Self::on_viewport(&state))
            };
            hooks.borrow_mut().extend([
                (vadj.clone(), on_value),
                (vadj, on_vchanged),
                (hadj, on_hchanged),
            ]);
            let state = state.clone();
            gtk4::glib::idle_add_local_once(move || Self::on_viewport(&state));
        });

        vbox.upcast()
    }

    fn on_event(state: &Rc<RefCell<PdfView>>, ev: Event) {
        match ev {
            Event::Opened { pages } => {
                tracing::debug!(pages = pages.len(), "pdf: opened");
                {
                    let mut s = state.borrow_mut();
                    for (i, size_pt) in pages.into_iter().enumerate() {
                        let picture = gtk4::Picture::new();
                        picture.set_can_shrink(true);
                        picture.set_content_fit(gtk4::ContentFit::Fill);
                        picture.add_css_class("pdf-page");
                        let found = gtk4::DrawingArea::new();
                        found.set_can_target(false);
                        found.add_css_class("pdf-find");
                        let marks = gtk4::DrawingArea::new();
                        marks.set_can_target(false);
                        marks.add_css_class("pdf-selection");
                        let overlay = gtk4::Overlay::new();
                        overlay.set_halign(gtk4::Align::Center);
                        overlay.set_child(Some(&picture));
                        overlay.add_overlay(&found);
                        overlay.add_overlay(&marks);
                        s.vbox.append(&overlay);
                        Self::wire_page(state, page_u32(i), &overlay, &marks, &found);
                        s.pages.push(Slot {
                            size_pt,
                            picture,
                            marks,
                            found,
                            rendered_w: 0,
                            requested_w: 0,
                            failed: false,
                        });
                    }
                    Self::relayout(&s);
                }
                Self::request(state);
                if state.borrow().text_answer.is_some() {
                    Self::pump_text(state);
                }
                let pending = state.borrow_mut().find_pending.take();
                let notify = state.borrow().find_notify.clone();
                if let (Some(query), Some(notify)) = (pending, notify) {
                    Self::start_find(state, query, notify);
                }
            }
            Event::Page {
                page,
                w,
                h,
                stride,
                bgra,
            } => {
                {
                    let mut s = state.borrow_mut();
                    s.in_flight = s.in_flight.saturating_sub(1);
                    let viewport = s.viewport;
                    let int_scale = s.vbox.scale_factor();
                    let surface_scale =
                        s.vbox.native().and_then(|n| n.surface()).map(|f| f.scale());
                    if let Some(slot) = s.pages.get_mut(page as usize) {
                        // Cairo ARGB32 is premultiplied BGRA on little-endian.
                        let texture = gtk4::gdk::MemoryTextureBuilder::new()
                            .set_bytes(Some(&gtk4::glib::Bytes::from_owned(bgra)))
                            .set_width(i32::try_from(w).unwrap_or(i32::MAX))
                            .set_height(i32::try_from(h).unwrap_or(i32::MAX))
                            .set_stride(stride as usize)
                            .set_format(gtk4::gdk::MemoryFormat::B8g8r8a8Premultiplied)
                            .build();
                        slot.picture.set_paintable(Some(&texture));
                        slot.rendered_w = w;
                        slot.requested_w = 0;
                        let (fit_w, fit_h) = fit(slot.size_pt, viewport);
                        let picture = slot.picture.clone();
                        gtk4::glib::idle_add_local_once(move || {
                            tracing::debug!(
                                page, bitmap_w = w, bitmap_h = h, fit_w, fit_h,
                                shown_w = picture.width(), shown_h = picture.height(),
                                int_scale, surface_scale = ?surface_scale,
                                "pdf: page shown"
                            );
                        });
                    }
                }
                Self::request(state);
            }
            Event::PageError { page, msg } => {
                {
                    let mut s = state.borrow_mut();
                    s.in_flight = s.in_flight.saturating_sub(1);
                    if let Some(slot) = s.pages.get_mut(page as usize) {
                        slot.failed = true;
                        slot.requested_w = 0;
                        slot.picture.set_paintable(gtk4::gdk::Paintable::NONE);
                        slot.picture.set_tooltip_text(Some(&msg));
                        slot.picture.set_alternative_text(Some(&msg));
                    }
                }
                Self::request(state);
            }
            Event::Selection {
                seq,
                page,
                text,
                rects,
            } => {
                let mut s = state.borrow_mut();
                let (show, next) = s.select.answer(seq);
                if let Some((seq, req)) = next {
                    if let Some(session) = &s.session {
                        session.select(seq, req.page, req.rect, req.style);
                    }
                }
                if show {
                    let old = s.selection.as_ref().map(|sel| sel.page);
                    s.selection = (!rects.is_empty() || !text.is_empty()).then_some(PdfSelection {
                        page,
                        text,
                        rects,
                    });
                    for p in old.into_iter().chain(Some(page)) {
                        if let Some(slot) = s.pages.get(p as usize) {
                            slot.marks.queue_draw();
                        }
                    }
                }
            }
            Event::Found {
                seq,
                page,
                has_text,
                ..
            } if state.borrow().text == (TextLayer::Probing { seq, page }) => {
                let pages = page_u32(state.borrow().pages.len());
                let next = if has_text {
                    TextLayer::Some
                } else if page + 1 >= pages {
                    TextLayer::None
                } else {
                    TextLayer::Probing {
                        seq,
                        page: page + 1,
                    }
                };
                state.borrow_mut().text = next;
                Self::pump_text(state);
            }
            Event::Found {
                seq,
                page,
                has_text,
                matches,
            } => {
                let had_matches = !matches.is_empty();
                let (accepted, moved) = {
                    let mut s = state.borrow_mut();
                    let Some(run) = s.find.as_mut() else { return };
                    run.on_found(seq, page, has_text, matches)
                };
                if !accepted {
                    return;
                }
                if had_matches {
                    if let Some(slot) = state.borrow().pages.get(page as usize) {
                        slot.found.queue_draw();
                    }
                }
                if moved {
                    Self::show_current(state);
                }
                Self::notify_find(state);
                Self::pump_find(state);
            }
            Event::Error(msg) => {
                let mut s = state.borrow_mut();
                s.find = None;
                s.session = None;
                s.pages.clear();
                if let Some(status) = &s.status {
                    status.set_text("");
                }
                while let Some(child) = s.vbox.first_child() {
                    s.vbox.remove(&child);
                }
                s.vbox.append(&super::error_widget(&msg));
            }
        }
    }

    fn wire_page(
        state: &Rc<RefCell<PdfView>>,
        page: u32,
        overlay: &gtk4::Overlay,
        marks: &gtk4::DrawingArea,
        found: &gtk4::DrawingArea,
    ) {
        {
            let weak = Rc::downgrade(state);
            found.set_draw_func(move |area, cr, w, h| {
                let Some(state) = weak.upgrade() else { return };
                let Ok(s) = state.try_borrow() else { return };
                let (Some(run), Some(slot)) = (s.find.as_ref(), s.pages.get(page as usize)) else {
                    return;
                };
                let c = area.color();
                let (r, g, b) = (
                    f64::from(c.red()),
                    f64::from(c.green()),
                    f64::from(c.blue()),
                );
                let size = (f64::from(w), f64::from(h));
                for m in run.on_page(page) {
                    let current = run.is_current(m);
                    for (x, y, rw, rh) in pt_rects_to_widget(&m.rects, size, slot.size_pt) {
                        cr.rectangle(x, y, rw, rh);
                        cr.set_source_rgba(r, g, b, if current { 0.55 } else { 0.3 });
                        let _ = cr.fill_preserve();
                        if current {
                            cr.set_source_rgba(r, g, b, 1.0);
                            cr.set_line_width(2.0);
                            let _ = cr.stroke_preserve();
                        }
                        cr.new_path();
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(state);
            marks.set_draw_func(move |area, cr, w, h| {
                let Some(state) = weak.upgrade() else { return };
                let Ok(s) = state.try_borrow() else { return };
                let Some(sel) = s.selection.as_ref().filter(|sel| sel.page == page) else {
                    return;
                };
                let Some(slot) = s.pages.get(page as usize) else {
                    return;
                };
                let c = area.color();
                cr.set_source_rgba(
                    f64::from(c.red()),
                    f64::from(c.green()),
                    f64::from(c.blue()),
                    0.35,
                );
                for (x, y, rw, rh) in
                    pt_rects_to_widget(&sel.rects, (f64::from(w), f64::from(h)), slot.size_pt)
                {
                    cr.rectangle(x, y, rw, rh);
                }
                let _ = cr.fill();
            });
        }
        let to_pt = {
            let weak = Rc::downgrade(state);
            move |overlay: &gtk4::Overlay, x: f64, y: f64| -> Option<(f64, f64)> {
                let state = weak.upgrade()?;
                let s = state.try_borrow().ok()?;
                let size_pt = s.pages.get(page as usize)?.size_pt;
                Some(widget_to_pt(
                    (x, y),
                    (f64::from(overlay.width()), f64::from(overlay.height())),
                    size_pt,
                ))
            }
        };
        let focus = {
            let weak = Rc::downgrade(state);
            move || {
                let vbox = weak
                    .upgrade()
                    .and_then(|s| s.try_borrow().ok().map(|s| s.vbox.clone()));
                if let Some(vbox) = vbox {
                    vbox.grab_focus();
                }
            }
        };
        let moved = Rc::new(std::cell::Cell::new(false));

        let drag = gtk4::GestureDrag::new();
        drag.set_button(gtk4::gdk::BUTTON_PRIMARY);
        {
            let (weak, to_pt, focus, moved) = (
                Rc::downgrade(state),
                to_pt.clone(),
                focus.clone(),
                moved.clone(),
            );
            drag.connect_drag_begin(move |g, x, y| {
                focus();
                moved.set(false);
                let Some(state) = weak.upgrade() else { return };
                let Some(widget) = g.widget().and_downcast::<gtk4::Overlay>() else {
                    return;
                };
                let origin = to_pt(&widget, x, y);
                state.borrow_mut().drag_origin = origin.map(|o| (page, o));
            });
        }
        {
            let (weak, to_pt, moved) = (Rc::downgrade(state), to_pt.clone(), moved.clone());
            drag.connect_drag_update(move |g, dx, dy| {
                if !moved.get() && dx.hypot(dy) < 3.0 {
                    return;
                }
                if !moved.replace(true) {
                    // A real drag: the selection's, not the scrolled window's.
                    g.set_state(gtk4::EventSequenceState::Claimed);
                }
                let Some(state) = weak.upgrade() else { return };
                let Some(widget) = g.widget().and_downcast::<gtk4::Overlay>() else {
                    return;
                };
                let Some((x0, y0)) = g.start_point() else {
                    return;
                };
                let Some(end) = to_pt(&widget, x0 + dx, y0 + dy) else {
                    return;
                };
                let origin = state.borrow().drag_origin;
                if let Some((p, start)) = origin.filter(|(p, _)| *p == page) {
                    Self::submit(
                        &state,
                        SelectReq {
                            page: p,
                            rect: (start.0, start.1, end.0, end.1),
                            style: SelectStyle::Glyph,
                        },
                    );
                }
            });
        }
        overlay.add_controller(drag);

        let click = gtk4::GestureClick::new();
        click.set_button(gtk4::gdk::BUTTON_PRIMARY);
        {
            let (weak, to_pt) = (Rc::downgrade(state), to_pt.clone());
            click.connect_pressed(move |g, n, x, y| {
                let style = match n {
                    2 => SelectStyle::Word,
                    3 => SelectStyle::Line,
                    _ => return,
                };
                let (Some(state), Some(widget)) =
                    (weak.upgrade(), g.widget().and_downcast::<gtk4::Overlay>())
                else {
                    return;
                };
                if let Some(at) = to_pt(&widget, x, y) {
                    Self::submit(
                        &state,
                        SelectReq {
                            page,
                            rect: (at.0, at.1, at.0, at.1),
                            style,
                        },
                    );
                }
            });
        }
        {
            let (weak, moved) = (Rc::downgrade(state), moved.clone());
            click.connect_released(move |_, n, _, _| {
                if n == 1 && !moved.get() {
                    if let Some(state) = weak.upgrade() {
                        Self::clear_selection(&state);
                    }
                }
            });
        }
        overlay.add_controller(click);

        let menu = gtk4::GestureClick::new();
        menu.set_button(gtk4::gdk::BUTTON_SECONDARY);
        {
            let (weak, focus) = (Rc::downgrade(state), focus.clone());
            menu.connect_pressed(move |g, _, x, y| {
                focus();
                let (Some(state), Some(widget)) = (weak.upgrade(), g.widget()) else {
                    return;
                };
                Self::present_menu(&state, page, &widget, x, y);
            });
        }
        overlay.add_controller(menu);
    }

    fn present_menu(
        state: &Rc<RefCell<PdfView>>,
        page: u32,
        anchor: &gtk4::Widget,
        x: f64,
        y: f64,
    ) {
        use crate::window::popup::list::{List, Row};
        use crate::window::popup::menu::Menu;
        let has_text = PdfHandle(state.clone()).selected_text().is_some();
        let mut list = List::menu();
        if has_text {
            list = list.row(Row::new("copy", crate::strings::LBL_PREVIEW_COPY_TEXT));
        }
        list = list.row(Row::new("select-page", crate::strings::LBL_PDF_SELECT_PAGE));
        let weak = Rc::downgrade(state);
        let back = {
            let weak = Rc::downgrade(state);
            move || {
                let vbox = weak
                    .upgrade()
                    .and_then(|s| s.try_borrow().ok().map(|s| s.vbox.clone()));
                if let Some(vbox) = vbox.filter(|v| v.root().is_some()) {
                    vbox.grab_focus();
                }
            }
        };
        Menu::new(list)
            .on_activate(move |id| {
                let Some(state) = weak.upgrade() else { return };
                match id {
                    "copy" => {
                        if let Some(text) = PdfHandle(state).selected_text() {
                            crate::window::copy_text_to_clipboard(text);
                        }
                    }
                    "select-page" => {
                        let size = state.borrow().pages.get(page as usize).map(|s| s.size_pt);
                        if let Some((w, h)) = size {
                            Self::submit(
                                &state,
                                SelectReq {
                                    page,
                                    rect: (0.0, 0.0, w, h),
                                    style: SelectStyle::Line,
                                },
                            );
                        }
                    }
                    _ => {}
                }
            })
            .on_close(back)
            .present(anchor, x, y);
    }

    fn submit(state: &Rc<RefCell<PdfView>>, req: SelectReq) {
        let mut s = state.borrow_mut();
        if let Some((seq, req)) = s.select.submit(req) {
            if let Some(session) = &s.session {
                session.select(seq, req.page, req.rect, req.style);
            }
        }
    }

    fn clear_selection(state: &Rc<RefCell<PdfView>>) -> bool {
        let mut s = state.borrow_mut();
        s.select.cancel();
        let Some(old) = s.selection.take() else {
            return false;
        };
        if let Some(slot) = s.pages.get(old.page as usize) {
            slot.marks.queue_draw();
        }
        true
    }

    fn start_find(state: &Rc<RefCell<PdfView>>, query: String, notify: FindNotify) {
        {
            let mut s = state.borrow_mut();
            s.find_notify = Some(notify);
            Self::redraw_found(&s);
            if s.pages.is_empty() {
                s.find = None;
                s.find_pending = Some(query);
                return;
            }
            s.find_seq = s.find_seq.wrapping_add(1);
            let run = FindRun::new(s.find_seq, query, page_u32(s.pages.len()), s.page_in_view);
            tracing::debug!(
                seq = s.find_seq,
                pages = s.pages.len(),
                start = s.page_in_view,
                "pdf: find started"
            );
            s.find = Some(run);
        }
        Self::notify_find(state);
        Self::pump_find(state);
    }

    fn probe_text(state: &Rc<RefCell<PdfView>>, answer: TextAnswer) {
        {
            let mut s = state.borrow_mut();
            s.text_answer = Some(answer);
            if s.pages.is_empty() {
                return;
            }
            if s.text == TextLayer::Unknown {
                s.find_seq = s.find_seq.wrapping_add(1);
                s.text = TextLayer::Probing {
                    seq: s.find_seq,
                    page: 0,
                };
            }
        }
        Self::pump_text(state);
    }

    fn pump_text(state: &Rc<RefCell<PdfView>>) {
        let (known, answer) = {
            let mut s = state.borrow_mut();
            match s.text {
                TextLayer::Probing { seq, page } => {
                    if s.pages.is_empty() {
                        return;
                    }
                    match &s.session {
                        Some(session) => session.has_text(seq, page),
                        None => s.text = TextLayer::Unknown,
                    }
                    return;
                }
                TextLayer::Unknown if !s.pages.is_empty() => {
                    s.find_seq = s.find_seq.wrapping_add(1);
                    s.text = TextLayer::Probing {
                        seq: s.find_seq,
                        page: 0,
                    };
                    drop(s);
                    return Self::pump_text(state);
                }
                TextLayer::Unknown => return,
                TextLayer::Some => (true, s.text_answer.take()),
                TextLayer::None => (false, s.text_answer.take()),
            }
        };
        tracing::debug!(has_text = known, "pdf: text layer known");
        if let Some(answer) = answer {
            answer(known);
        }
    }

    fn clear_find(state: &Rc<RefCell<PdfView>>) {
        let mut s = state.borrow_mut();
        Self::redraw_found(&s);
        s.find = None;
        s.find_pending = None;
        s.find_notify = None;
    }

    fn step_find(state: &Rc<RefCell<PdfView>>, forward: bool) {
        let moved = state
            .borrow_mut()
            .find
            .as_mut()
            .is_some_and(|run| run.step(forward));
        if moved {
            Self::show_current(state);
            Self::notify_find(state);
        }
    }

    fn pump_find(state: &Rc<RefCell<PdfView>>) {
        let mut s = state.borrow_mut();
        let Some((seq, page)) = s.find.as_mut().and_then(FindRun::next_request) else {
            return;
        };
        let query = s.find.as_ref().map_or_default(|r| r.query().to_string());
        match &s.session {
            Some(session) => session.find(seq, page, &query),
            None => s.find = None,
        }
        if s.find.as_ref().is_some_and(FindRun::done) {
            tracing::debug!(seq, "pdf: find done");
        }
    }

    fn notify_find(state: &Rc<RefCell<PdfView>>) {
        let (notify, status) = {
            let s = state.borrow();
            let Some(run) = s.find.as_ref() else { return };
            (s.find_notify.clone(), run.status())
        };
        if let Some(notify) = notify {
            notify(status);
        }
    }

    fn redraw_found(s: &PdfView) {
        let Some(run) = &s.find else { return };
        for page in run.matched_pages() {
            if let Some(slot) = s.pages.get(page as usize) {
                slot.found.queue_draw();
            }
        }
    }

    fn show_current(state: &Rc<RefCell<PdfView>>) {
        let target = {
            let s = state.borrow();
            Self::redraw_found(&s);
            let (Some(run), Some(sw)) = (s.find.as_ref(), s.scroll.as_ref()) else {
                return;
            };
            let Some(m) = run.current() else { return };
            let Some(slot) = s.pages.get(m.page as usize) else {
                return;
            };
            let mut page_top = f64::from(MARGIN);
            for prior in &s.pages[..m.page as usize] {
                page_top += f64::from(fit(prior.size_pt, s.viewport).1) + f64::from(MARGIN);
            }
            let (w, _) = fit(slot.size_pt, s.viewport);
            let scale = if slot.size_pt.0 > 0.0 {
                f64::from(w) / slot.size_pt.0
            } else {
                0.0
            };
            let top = m.rects.iter().map(|r| r.1).fold(f64::INFINITY, f64::min) * scale;
            let bottom = m
                .rects
                .iter()
                .map(|r| r.3)
                .fold(f64::NEG_INFINITY, f64::max)
                * scale;
            let (match_top, match_bottom) = (page_top + top, page_top + bottom);
            let vadj = sw.vadjustment();
            let (value, vh) = (vadj.value(), vadj.page_size());
            if match_top >= value && match_bottom <= value + vh {
                return;
            }
            (vadj, (match_top - vh / 3.0).max(0.0))
        };
        // No borrow across the set: value-changed re-enters `request`.
        target.0.set_value(target.1);
    }

    fn on_viewport(state: &Rc<RefCell<PdfView>>) {
        // No borrow may be held across a GTK call: setting an adjustment re-enters
        // this handler through the adjustment's `changed` signal.
        let Some(sw) = state.try_borrow().ok().and_then(|s| s.scroll.clone()) else {
            return;
        };
        let (vw, vh) = (sw.hadjustment().page_size(), sw.vadjustment().page_size());
        if vw < 32.0 || vh < 32.0 {
            return;
        }
        sw.vadjustment().set_step_increment(vh / 3.0);
        let grew = {
            // Re-entered from a signal this very update triggered: that nested call
            // returns, and the outer call finishes the update.
            let Ok(mut s) = state.try_borrow_mut() else {
                return;
            };
            let (ow, oh) = s.viewport;
            if (vw - ow).abs() < 1.0 && (vh - oh).abs() < 1.0 {
                return;
            }
            s.viewport = (vw, vh);
            Self::relayout(&s);
            ow != 0.0
        };
        if !grew {
            Self::request(state);
            return;
        }
        let mut s = state.borrow_mut();
        if let Some(pending) = s.resize_debounce.take() {
            pending.remove();
        }
        let st = state.clone();
        s.resize_debounce = Some(gtk4::glib::timeout_add_local_once(
            RESIZE_DEBOUNCE,
            move || {
                st.borrow_mut().resize_debounce = None;
                Self::request(&st);
            },
        ));
    }

    fn relayout(s: &PdfView) {
        if s.viewport.0 == 0.0 {
            return;
        }
        for slot in &s.pages {
            let (w, h) = fit(slot.size_pt, s.viewport);
            slot.picture.set_size_request(w, h);
        }
    }

    fn request(state: &Rc<RefCell<PdfView>>) {
        let Ok(mut s) = state.try_borrow_mut() else {
            return;
        };
        let Some(sw) = s.scroll.clone() else { return };
        if s.viewport.0 == 0.0 || s.session.is_none() {
            return;
        }
        let scale = f64::from(s.vbox.scale_factor().max(1));
        let resizing = s.resize_debounce.is_some();
        let top = sw.vadjustment().value();
        let viewport = s.viewport;
        let vh = viewport.1;
        let (near_start, near_end) = (top - vh * RUNWAY, top + vh * (1.0 + RUNWAY));
        let (keep_start, keep_end) = (top - vh * 2.0 * RUNWAY, top + vh * (1.0 + 2.0 * RUNWAY));

        let mut y = f64::from(MARGIN);
        let mut wanted: Vec<(u32, u32)> = Vec::new();
        let mut current = None;
        let mut largest_area = 0.0;
        for (i, slot) in s.pages.iter_mut().enumerate() {
            let (w, h) = fit(slot.size_pt, viewport);
            let (page_top, page_bottom) = (y, y + f64::from(h));
            y = page_bottom + f64::from(MARGIN);
            let visible_h = (page_bottom.min(top + vh) - page_top.max(top)).max(0.0);
            let area = visible_h * f64::from(w);
            if area > largest_area {
                largest_area = area;
                current = Some(i + 1);
            }
            if page_bottom < keep_start || page_top > keep_end {
                if slot.rendered_w != 0 {
                    slot.picture.set_paintable(gtk4::gdk::Paintable::NONE);
                    slot.rendered_w = 0;
                }
                continue;
            }
            if slot.failed || page_bottom < near_start || page_top > near_end {
                continue;
            }
            // A page width in pixels at the fit scale: positive and far below `u32::MAX`.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let want = (f64::from(w) * scale).round() as u32;
            if slot.requested_w != 0 {
                continue;
            }
            if slot.rendered_w == 0 {
                wanted.push((page_u32(i), want));
            } else if !resizing && want.abs_diff(slot.rendered_w) > RERENDER_SLACK_PX {
                tracing::debug!(
                    page = i,
                    rendered = slot.rendered_w,
                    want,
                    "pdf: re-render at the new size"
                );
                wanted.push((page_u32(i), want));
            }
        }
        if let Some(page) = current {
            s.page_in_view = page_u32(page - 1);
        }
        if let (Some(status), Some(page)) = (&s.status, current) {
            status.set_text(&crate::strings::msg_preview_page(page, s.pages.len()));
        }
        for (page, width) in wanted {
            if s.in_flight >= MAX_IN_FLIGHT {
                break;
            }
            s.in_flight += 1;
            s.pages[page as usize].requested_w = width;
            if let Some(session) = &s.session {
                session.render(page, width);
            }
            tracing::debug!(page, width, "pdf: page requested");
        }
    }
}

/// Page index or count as its `u32` wire form, saturating past `u32::MAX` pages.
fn page_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

// Widget pixel sizes from a viewport width; `as` saturates on absurd geometry.
#[allow(clippy::cast_possible_truncation)]
fn fit((w, h): (f64, f64), (vw, _vh): (f64, f64)) -> (i32, i32) {
    if w <= 0.0 || h <= 0.0 {
        return (1, 1);
    }
    let avail_w = (vw - 2.0 * f64::from(MARGIN)).max(64.0);
    let scale = avail_w / w;
    (
        ((w * scale).round() as i32).max(1),
        ((h * scale).round() as i32).max(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_fits_the_width_not_the_height() {
        let a4 = (595.0, 842.0);
        let (w, h) = fit(a4, (800.0, 300.0));
        assert_eq!(w, 800 - 2 * MARGIN);
        assert_eq!(f64::from(h), (842.0_f64 * (784.0 / 595.0)).round());
        assert_eq!(fit(a4, (800.0, 3000.0)), (w, h), "the height plays no part");
        assert_eq!(
            fit((0.0, 842.0), (800.0, 300.0)),
            (1, 1),
            "a degenerate page"
        );
    }

    fn req(x: f64) -> SelectReq {
        SelectReq {
            page: 0,
            rect: (0.0, 0.0, x, 10.0),
            style: SelectStyle::Glyph,
        }
    }

    #[test]
    fn selection_requests_coalesce_to_the_newest() {
        let mut q = SelectQueue::default();
        let (first, sent) = q.submit(req(1.0)).expect("idle: sent at once");
        assert_eq!(sent, req(1.0));
        assert_eq!(q.submit(req(2.0)), None);
        assert_eq!(q.submit(req(3.0)), None);
        let (show, next) = q.answer(first);
        assert!(show);
        let (second, sent) = next.expect("the newest goes out next");
        assert_eq!(sent, req(3.0));
        assert_eq!(q.answer(second), (true, None));
    }

    #[test]
    fn an_unknown_or_cancelled_answer_is_not_shown() {
        let mut q = SelectQueue::default();
        let (seq, _) = q.submit(req(1.0)).unwrap();
        assert_eq!(q.answer(seq + 5), (false, None), "not the one in flight");
        q.submit(req(2.0));
        q.cancel();
        assert_eq!(
            q.answer(seq),
            (false, None),
            "neither shown nor followed up"
        );
        assert!(q.submit(req(4.0)).is_some());
    }

    #[test]
    fn page_points_and_widget_pixels_convert_both_ways() {
        let page = (600.0, 800.0);
        let widget = (300.0, 400.0);
        assert_eq!(widget_to_pt((150.0, 100.0), widget, page), (300.0, 200.0));
        assert_eq!(widget_to_pt((-20.0, 900.0), widget, page), (0.0, 800.0));
        assert_eq!(
            pt_rects_to_widget(&[(100.0, 200.0, 300.0, 240.0)], widget, page),
            vec![(50.0, 100.0, 100.0, 20.0)]
        );
        assert_eq!(widget_to_pt((10.0, 10.0), (0.0, 0.0), page), (0.0, 0.0));
    }
}
