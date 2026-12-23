//! Binding code to one tab, and the tab operations of a pane.
//!
//! A handler wired to one tab's objects and a result that arrives after its
//! request run for the tab they were made for, not for whichever tab is shown
//! when they run: they hold a [`TabRef`] and enter it with
//! [`DrakeWindow::in_tab`]. A closed tab's late results change nothing.

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use super::pane::{ClosedTab, Pane, Tab};
use super::{strings, DrakeWindow, NavIntent, ViewKind};
use crate::core::window_core::TabView;

/// A tab a handler or a pending result belongs to.
#[derive(Clone)]
pub struct TabRef(Weak<Tab>);

impl std::fmt::Debug for TabRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.upgrade() {
            Some(tab) => write!(f, "TabRef({})", tab.id.raw()),
            None => f.write_str("TabRef(gone)"),
        }
    }
}

impl TabRef {
    pub(crate) fn of(tab: &Rc<Tab>) -> Self {
        Self(Rc::downgrade(tab))
    }

    /// The tab while it is open.
    pub(crate) fn open(&self) -> Option<Rc<Tab>> {
        self.0.upgrade().filter(|t| t.open.get())
    }
}

/// Pops the acting tab when the scope that pushed it ends.
pub(crate) struct Acting<'a>(&'a DrakeWindow);

impl Drop for Acting<'_> {
    fn drop(&mut self) {
        self.0.imp().acting.borrow_mut().pop();
    }
}

impl DrakeWindow {
    /// The tab code acts on now, for a handler or result that runs later.
    pub(crate) fn tab_ref(&self) -> TabRef {
        TabRef::of(&self.imp().tab())
    }

    /// This window and the acting tab, for a task that runs on.
    pub(crate) fn tab_weak(&self) -> TabWeak {
        TabWeak {
            win: self.downgrade(),
            tab: self.tab_ref(),
        }
    }

    /// Runs `f` acting on `tab`.
    pub(crate) fn with_tab<R>(&self, tab: &Rc<Tab>, f: impl FnOnce() -> R) -> R {
        self.imp().acting.borrow_mut().push(Rc::clone(tab));
        let _acting = Acting(self);
        f()
    }

    /// Acts on the tab `tab` names until the returned guard drops; `None`
    /// when that tab is closed or gone, and then the caller does nothing.
    pub(crate) fn enter(&self, tab: &TabRef) -> Option<Acting<'_>> {
        let Some(tab) = tab.open() else {
            tracing::debug!("tab: closed, late result dropped");
            return None;
        };
        self.imp().acting.borrow_mut().push(tab);
        Some(Acting(self))
    }
}

/// A sidebar place row: a folder, or another place (the trash) that keys
/// treat as no folder.
pub(crate) enum SidebarPlace {
    Folder(PathBuf),
    Other,
}

/// A window and the tab a long-running task works for: upgrading it acts
/// on that tab until the returned window drops.
#[derive(Clone)]
pub(crate) struct TabWeak {
    win: glib::WeakRef<DrakeWindow>,
    tab: TabRef,
}

/// The window, acting on a [`TabWeak`]'s tab while it lives.
pub(crate) struct BoundWin(DrakeWindow);

impl std::ops::Deref for BoundWin {
    type Target = DrakeWindow;
    fn deref(&self) -> &DrakeWindow {
        &self.0
    }
}

impl Drop for BoundWin {
    fn drop(&mut self) {
        self.0.imp().acting.borrow_mut().pop();
    }
}

impl TabWeak {
    /// The window acting on the tab, while both are there and the tab is open.
    pub(crate) fn upgrade(&self) -> Option<BoundWin> {
        let win = self.win.upgrade()?;
        let tab = self.tab.open()?;
        win.imp().acting.borrow_mut().push(tab);
        Some(BoundWin(win))
    }
}

/// The cursor, marks and scroll position a duplicated or reopened tab
/// starts with, applied when its listing arrives.
#[derive(Clone, Default)]
pub struct TabSeed {
    pub dir: PathBuf,
    pub marks: Vec<PathBuf>,
    pub cursor: Option<PathBuf>,
    pub scroll: Option<f64>,
}

/// Everything a tab is that a new tab can be built from: its folder and
/// history, cursor, marks, scroll position, view settings and preview pin.
#[derive(Clone)]
pub struct TabState {
    pub folder: PathBuf,
    pub history: Vec<PathBuf>,
    pub pos: usize,
    pub seed: TabSeed,
    pub view: ViewKind,
    pub flat: bool,
    pub hidden: bool,
    pub thumb_px: u32,
    pub pinned: Option<PathBuf>,
}

/// The width a notebook's header gives its tabs, while the header shows.
fn strip_tabs_width(notebook: &gtk4::Notebook) -> Option<i32> {
    let header = std::iter::successors(notebook.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "header")
        .filter(gtk4::prelude::WidgetExt::is_mapped)?;
    std::iter::successors(header.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "tabs")
        .map(|t| t.width())
}

/// Sizes the strip: equal tabs up to the cap, the empty end taking the
/// rest, and no close button on a narrow tab other than the active one.
/// The tabs expand into their share, so the strip never asks for more
/// than its notebook has and the window can still narrow. The share is
/// measured from the header as allocated: the width its tabs and empty
/// end hold together.
pub(super) fn size_strip(pane: &Rc<Pane>) {
    size_strip_for(pane, 0);
}

/// [`size_strip`] for a header about to change its width by `delta` px:
/// called while the pane is being allocated, it lays the tabs out for the
/// width they are about to get, so no frame shows them at the old one.
fn size_strip_for(pane: &Rc<Pane>, delta: i32) {
    use crate::tuning::tabs::{MAX_PX, NARROW_PX};
    let Some(notebook) = pane.notebook.borrow().clone() else {
        return;
    };
    let Some(rest_widget) = pane.strip_rest.borrow().clone() else {
        return;
    };
    let tabs = pane.tabs();
    let count = i32::try_from(tabs.len()).unwrap_or(i32::MAX);
    let shared = strip_tabs_width(&notebook)
        .map(|t| t.saturating_add(rest_widget.width()).saturating_add(delta))
        .filter(|w| *w > 0);
    let (tab, rest) = if let Some(shared) = shared {
        super::pane::strip_layout(shared, count, 0, MAX_PX)
    } else {
        if notebook.shows_tabs() {
            // The header shows from a coming frame on: size it then.
            let weak_pane = Rc::downgrade(pane);
            notebook.add_tick_callback(move |nb, _| {
                let Some(pane) = weak_pane.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if !nb.shows_tabs() {
                    return glib::ControlFlow::Break;
                }
                if strip_tabs_width(nb).is_none_or(|w| w <= 0) {
                    return glib::ControlFlow::Continue;
                }
                size_strip(&pane);
                glib::ControlFlow::Break
            });
        }
        (MAX_PX, 0)
    };
    // The empty end asks for its width as a natural width only: as a
    // minimum it would hold the pane at the width the strip was laid out
    // for, and a split divider could not narrow it.
    if let Some(probe) = rest_widget.downcast_ref::<super::width_probe::WidthProbe>() {
        if probe.natural_width() != rest {
            tracing::debug!(pane = ?pane.role, ?shared, count, tab, rest, "tabs: strip widths set");
            probe.set_natural_width(rest);
        }
    }
    let narrow = tab < NARROW_PX;
    let active = pane.active();
    // In a narrow strip every label holds at least two wide letters and the
    // ellipsis; the active tab keeps its close button beside that, so it is
    // that much wider than the others.
    let narrow_label_min = if narrow {
        active
            .strip_label
            .borrow()
            .as_ref()
            .map_or(-1, |l| l.create_pango_layout(Some("WW…")).pixel_size().0)
    } else {
        -1
    };
    for t in &tabs {
        let Some(entry) = t.strip_entry.borrow().clone() else {
            continue;
        };
        let bare = narrow && !Rc::ptr_eq(t, &active);
        if bare {
            entry.add_css_class("narrow");
        } else {
            entry.remove_css_class("narrow");
        }
        // A narrow tab other than the active one drops its close button
        // from the layout, so its label gets that room.
        if let Some(close) = entry.last_child() {
            close.set_visible(!bare);
            close.set_can_target(!bare);
        }
        if let Some(label) = t.strip_label.borrow().as_ref() {
            let min = narrow_label_min;
            if label.width_request() != min {
                label.set_size_request(min, -1);
            }
        }
    }
    tracing::trace!(?shared, count, tab, rest, narrow, "tabs: strip sized");
}

#[cfg(feature = "test-hooks")]
thread_local! {
    /// The strip as each painted frame showed it, newest last: header width,
    /// + width and every tab's width, for the Wayland suites.
    static STRIP_FRAMES: std::cell::RefCell<std::collections::VecDeque<serde_json::Value>> =
        std::cell::RefCell::default();
}

/// The width of every tab the notebook's header shows, in strip order.
#[cfg(feature = "test-hooks")]
pub(super) fn strip_tab_widths(notebook: &gtk4::Notebook) -> Vec<i32> {
    let Some(header) = std::iter::successors(notebook.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "header")
        .filter(gtk4::prelude::WidgetExt::is_mapped)
    else {
        return Vec::new();
    };
    let Some(tabs) = std::iter::successors(header.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "tabs")
    else {
        return Vec::new();
    };
    std::iter::successors(tabs.first_child(), gtk4::Widget::next_sibling)
        .filter(|w| w.css_name() == "tab" && w.is_mapped())
        .map(|w| w.width())
        .collect()
}

thread_local! {
    /// Whether a tab drag has begun and not finished.
    static TAB_DRAG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a tab drag has begun and not finished.
pub(super) fn tab_drag_running() -> bool {
    TAB_DRAG.with(std::cell::Cell::get)
}

/// How many text runs the notebook's header draws: one per tab whose entry
/// is painted, as the strip looks on screen.
pub(super) fn strip_drawn_labels(notebook: &gtk4::Notebook) -> Option<usize> {
    let header = std::iter::successors(notebook.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "header")
        .filter(gtk4::prelude::WidgetExt::is_mapped)?;
    Some(drawn_texts(&header))
}

/// How many text runs `widget` draws.
pub(super) fn drawn_texts(header: &gtk4::Widget) -> usize {
    use gtk4::gsk::{self, RenderNodeType};
    fn count(node: &gsk::RenderNode) -> usize {
        let one = |n: gsk::RenderNode| count(&n);
        match node.node_type() {
            RenderNodeType::TextNode => 1,
            RenderNodeType::ContainerNode => node
                .downcast_ref::<gsk::ContainerNode>()
                .map_or(0, |c| (0..c.n_children()).map(|i| one(c.child(i))).sum()),
            RenderNodeType::TransformNode => node
                .downcast_ref::<gsk::TransformNode>()
                .map_or(0, |n| one(n.child())),
            RenderNodeType::ClipNode => node
                .downcast_ref::<gsk::ClipNode>()
                .map_or(0, |n| one(n.child())),
            RenderNodeType::RoundedClipNode => node
                .downcast_ref::<gsk::RoundedClipNode>()
                .map_or(0, |n| one(n.child())),
            RenderNodeType::OpacityNode => node
                .downcast_ref::<gsk::OpacityNode>()
                .map_or(0, |n| one(n.child())),
            RenderNodeType::DebugNode => node
                .downcast_ref::<gsk::DebugNode>()
                .map_or(0, |n| one(n.child())),
            RenderNodeType::ColorMatrixNode => node
                .downcast_ref::<gsk::ColorMatrixNode>()
                .map_or(0, |n| one(n.child())),
            RenderNodeType::ShadowNode => node
                .downcast_ref::<gsk::ShadowNode>()
                .map_or(0, |n| one(n.child())),
            RenderNodeType::BlurNode => node
                .downcast_ref::<gsk::BlurNode>()
                .map_or(0, |n| one(n.child())),
            _ => 0,
        }
    }
    let paintable = gtk4::WidgetPaintable::new(Some(header));
    let snapshot = gtk4::Snapshot::new();
    paintable.snapshot(
        &snapshot,
        f64::from(header.width()),
        f64::from(header.height()),
    );
    snapshot.to_node().map_or(0, |n| count(&n))
}

/// The background colours each scroll arrow of the strip paints, as
/// `[r, g, b, a]`, for the Wayland suites.
#[cfg(feature = "test-hooks")]
pub(super) fn strip_arrow_colors(notebook: &gtk4::Notebook) -> Vec<serde_json::Value> {
    use gtk4::gsk::{self, RenderNodeType};
    fn colors(node: &gsk::RenderNode, out: &mut Vec<[f32; 4]>) {
        let mut child = |n: gsk::RenderNode| colors(&n, out);
        match node.node_type() {
            RenderNodeType::ColorNode => {
                if let Some(c) = node.downcast_ref::<gsk::ColorNode>() {
                    let c = c.color();
                    out.push([c.red(), c.green(), c.blue(), c.alpha()]);
                }
            }
            RenderNodeType::ContainerNode => {
                if let Some(c) = node.downcast_ref::<gsk::ContainerNode>() {
                    for i in 0..c.n_children() {
                        child(c.child(i));
                    }
                }
            }
            RenderNodeType::TransformNode => {
                if let Some(n) = node.downcast_ref::<gsk::TransformNode>() {
                    child(n.child());
                }
            }
            RenderNodeType::ClipNode => {
                if let Some(n) = node.downcast_ref::<gsk::ClipNode>() {
                    child(n.child());
                }
            }
            RenderNodeType::RoundedClipNode => {
                if let Some(n) = node.downcast_ref::<gsk::RoundedClipNode>() {
                    child(n.child());
                }
            }
            RenderNodeType::OpacityNode => {
                if let Some(n) = node.downcast_ref::<gsk::OpacityNode>() {
                    child(n.child());
                }
            }
            _ => {}
        }
    }
    let Some(header) = std::iter::successors(notebook.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "header")
        .filter(gtk4::prelude::WidgetExt::is_mapped)
    else {
        return Vec::new();
    };
    let Some(tabs) = std::iter::successors(header.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "tabs")
    else {
        return Vec::new();
    };
    std::iter::successors(tabs.first_child(), gtk4::Widget::next_sibling)
        .filter(|w| w.css_name() == "arrow" && w.is_mapped())
        .map(|arrow| {
            let paintable = gtk4::WidgetPaintable::new(Some(&arrow));
            let snapshot = gtk4::Snapshot::new();
            paintable.snapshot(
                &snapshot,
                f64::from(arrow.width()),
                f64::from(arrow.height()),
            );
            let mut out = Vec::new();
            if let Some(node) = snapshot.to_node() {
                colors(&node, &mut out);
            }
            let bounds = arrow
                .compute_bounds(notebook)
                .map(|b| [b.x(), b.y(), b.width(), b.height()]);
            serde_json::json!({
                "classes": arrow.css_classes().iter().map(ToString::to_string).collect::<Vec<_>>(),
                "flags": format!("{:?}", arrow.state_flags()),
                "bounds": bounds,
                "colors": out,
            })
        })
        .collect()
}

/// The colour the strip's header paints behind its tabs, as `[r, g, b, a]`.
#[cfg(feature = "test-hooks")]
pub(super) fn strip_background(notebook: &gtk4::Notebook) -> Option<[f32; 4]> {
    use gtk4::gsk::{self, RenderNodeType};
    fn first(node: &gsk::RenderNode) -> Option<[f32; 4]> {
        match node.node_type() {
            RenderNodeType::ColorNode => node.downcast_ref::<gsk::ColorNode>().map(|c| {
                let c = c.color();
                [c.red(), c.green(), c.blue(), c.alpha()]
            }),
            RenderNodeType::ContainerNode => node
                .downcast_ref::<gsk::ContainerNode>()
                .and_then(|c| (0..c.n_children()).find_map(|i| first(&c.child(i)))),
            RenderNodeType::TransformNode => node
                .downcast_ref::<gsk::TransformNode>()
                .and_then(|n| first(&n.child())),
            RenderNodeType::ClipNode => node
                .downcast_ref::<gsk::ClipNode>()
                .and_then(|n| first(&n.child())),
            _ => None,
        }
    }
    let header = std::iter::successors(notebook.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "header")
        .filter(gtk4::prelude::WidgetExt::is_mapped)?;
    let paintable = gtk4::WidgetPaintable::new(Some(&header));
    let snapshot = gtk4::Snapshot::new();
    paintable.snapshot(
        &snapshot,
        f64::from(header.width()),
        f64::from(header.height()),
    );
    snapshot.to_node().and_then(|n| first(&n))
}

#[cfg(feature = "test-hooks")]
fn record_strip_frame(notebook: &gtk4::Notebook) {
    let Some(header) = std::iter::successors(notebook.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "header")
        .filter(gtk4::prelude::WidgetExt::is_mapped)
    else {
        return;
    };
    let Some(tabs) = std::iter::successors(header.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "tabs")
    else {
        return;
    };
    let widths: Vec<i32> = std::iter::successors(tabs.first_child(), gtk4::Widget::next_sibling)
        .filter(|w| w.css_name() == "tab")
        .filter_map(|w| w.compute_bounds(&w))
        .map(|b| {
            #[allow(clippy::cast_possible_truncation)] // a tab's width in px
            let w = b.width().round() as i32;
            w
        })
        .collect();
    let plus = notebook
        .action_widget(gtk4::PackType::Start)
        .map_or(0, |p| p.width());
    STRIP_FRAMES.with(|f| {
        let mut f = f.borrow_mut();
        if f.len() >= 400 {
            f.pop_front();
        }
        f.push_back(serde_json::json!({
            "header": header.width(), "plus": plus, "tabs": widths,
        }));
    });
}

/// A notebook's own key bindings (page switching, tab reordering, focus out)
/// never fire: Drake's key router owns every key, as the binding protocol
/// says.
fn silence_notebook_keys(notebook: &gtk4::Notebook) {
    let controllers = notebook.observe_controllers();
    for i in 0..controllers.n_items() {
        if let Some(shortcuts) = controllers
            .item(i)
            .and_downcast::<gtk4::ShortcutController>()
        {
            shortcuts.set_propagation_phase(gtk4::PropagationPhase::None);
        }
    }
}

/// Every tab of `pane` can be dragged to the other pane, except the
/// primary's only tab, which never leaves.
pub(super) fn sync_detachable(pane: &Rc<Pane>) {
    let Some(notebook) = pane.notebook.borrow().clone() else {
        return;
    };
    let pinned = pane.role == super::pane::PaneRole::Primary && pane.len() < 2;
    for tab in pane.tabs() {
        if let Some(page) = tab.page.borrow().as_ref() {
            if notebook.page_num(page).is_some() {
                notebook.set_tab_detachable(page, !pinned);
            }
        }
    }
}

/// The name a tab shows: the folder's own name, or the whole path for the
/// root.
pub(crate) fn tab_title(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The tab id of a notebook page, `None` for a page no open tab owns.
fn page_tab(win: &DrakeWindow, child: &gtk4::Widget) -> Option<u64> {
    win.imp()
        .panes
        .borrow()
        .all_tabs()
        .into_iter()
        .find(|t| t.page.borrow().as_ref() == Some(child))
        .map(|t| t.id.raw())
}

/// Where (`x`, `y`) of `notebook` is, for the drag log: a tab of the strip
/// by its index, the + button, the strip's empty end, or the pages below.
#[allow(clippy::cast_possible_truncation)] // widget coordinates fit an f32
fn strip_spot(notebook: &gtk4::Notebook, x: f64, y: f64) -> String {
    let point = gtk4::graphene::Point::new(x as f32, y as f32);
    let header = std::iter::successors(notebook.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "header")
        .filter(gtk4::prelude::WidgetExt::is_mapped);
    let Some(header) = header else {
        return "pages (no strip)".to_owned();
    };
    let inside = |w: &gtk4::Widget| {
        w.compute_bounds(notebook)
            .is_some_and(|b| b.contains_point(&point))
    };
    if !inside(&header) {
        return "pages".to_owned();
    }
    let tabs = std::iter::successors(header.first_child(), gtk4::Widget::next_sibling)
        .find(|w| w.css_name() == "tabs");
    if let Some(tabs) = tabs {
        let entries = std::iter::successors(tabs.first_child(), gtk4::Widget::next_sibling)
            .filter(|w| w.css_name() == "tab" && w.is_visible());
        for (i, tab) in entries.enumerate() {
            if inside(&tab) {
                return format!("strip tab {i}");
            }
        }
    }
    if notebook
        .action_widget(gtk4::PackType::Start)
        .is_some_and(|w| inside(&w))
    {
        return "strip +".to_owned();
    }
    "strip end".to_owned()
}

/// Runs `apply`, a dropped tab's move, once the drag behind `target`'s
/// drop has ended in the strip it came from (`dnd-finished` or cancel). The
/// page must stay in its notebook until then: a page taken out before the
/// drag's end leaves that notebook in GTK's detach state, where it does not
/// draw its shown tab. A drop without a drag of this process runs `apply`
/// once the main loop is idle.
pub(super) fn after_tab_drag(target: &gtk4::DropTarget, apply: impl FnOnce() + 'static) {
    let Some(drag) = target.current_drop().and_then(|d| d.drag()) else {
        glib::idle_add_local_once(apply);
        return;
    };
    type Apply = Rc<std::cell::RefCell<Option<Box<dyn FnOnce()>>>>;
    let slot: Apply = Rc::new(std::cell::RefCell::new(Some(Box::new(apply))));
    let run = |slot: &Apply, how: &'static str| {
        if let Some(apply) = slot.borrow_mut().take() {
            tracing::debug!(how, "tab drag: ended, the drop's move runs");
            glib::idle_add_local_once(apply);
        }
    };
    {
        let slot = Rc::clone(&slot);
        drag.connect_dnd_finished(move |_| run(&slot, "finished"));
    }
    drag.connect_cancel(move |_, _| run(&slot, "cancelled"));
}

/// Where a tab dropped at `x` of `header` goes among `pane`'s tabs other
/// than `dragged`: after every tab whose middle lies left of `x`.
fn strip_drop_index(pane: &Pane, dragged: &Rc<Tab>, header: &gtk4::Widget, x: f64) -> usize {
    pane.tabs()
        .iter()
        .filter(|t| !Rc::ptr_eq(t, dragged))
        .filter_map(|t| {
            let entry = t.strip_entry.borrow().clone()?;
            let tab_widget = entry.parent()?;
            tab_widget.compute_bounds(header)
        })
        .filter(|b| f64::from(b.x() + b.width() / 2.0) < x)
        .count()
}

impl DrakeWindow {
    /// Tab drops on `pane`'s strip are Drake's: GTK's own drop target on the
    /// tabs, which would move the page between notebooks behind the model's
    /// back, comes off, and a target on the strip hands the tab and the drop
    /// position to the pane model. A drop on the pane's list is the pane
    /// region's (see `setup_pane_region`).
    fn take_tab_drops(&self, pane: &Rc<Pane>, notebook: &gtk4::Notebook) {
        let Some(header) =
            std::iter::successors(notebook.first_child(), gtk4::Widget::next_sibling)
                .find(|w| w.css_name() == "header")
        else {
            return;
        };
        if let Some(tabs) = std::iter::successors(header.first_child(), gtk4::Widget::next_sibling)
            .find(|w| w.css_name() == "tabs")
        {
            let controllers = tabs.observe_controllers();
            let own: Vec<gtk4::DropTarget> = (0..controllers.n_items())
                .filter_map(|i| controllers.item(i).and_downcast::<gtk4::DropTarget>())
                .collect();
            for target in own {
                tabs.remove_controller(&target);
            }
        }
        let drop = gtk4::DropTarget::new(
            gtk4::NotebookPage::static_type(),
            gtk4::gdk::DragAction::MOVE,
        );
        let win = self.downgrade();
        let weak_pane = Rc::downgrade(pane);
        let weak_header = header.downgrade();
        drop.connect_drop(move |target, value, x, y| {
            let (Some(win), Some(pane), Some(header)) =
                (win.upgrade(), weak_pane.upgrade(), weak_header.upgrade())
            else {
                return false;
            };
            let Ok(page) = value.get::<gtk4::NotebookPage>() else {
                return false;
            };
            let child = page.child();
            let Some(tab) = win
                .imp()
                .panes
                .borrow()
                .all_tabs()
                .into_iter()
                .find(|t| t.page.borrow().as_ref() == Some(&child))
            else {
                return false;
            };
            let index = strip_drop_index(&pane, &tab, &header, x);
            tracing::debug!(tab = tab.id.raw(), pane = ?pane.role, x, y, index, "tab drag: drop on the strip");
            let win = win.downgrade();
            let role = pane.role;
            let tab_ref = TabRef::of(&tab);
            after_tab_drag(target, move || {
                let (Some(win), Some(tab)) = (win.upgrade(), tab_ref.open()) else {
                    return;
                };
                let from = win.imp().panes.borrow().pane_of(&tab).map(|p| p.role);
                if from == Some(role) {
                    win.reorder_tab_to(&tab, index);
                } else {
                    win.move_tab_to(&tab, role, super::pane::Place::At(index));
                }
            });
            true
        });
        header.add_controller(drop);
    }

    /// Moves `tab` to `index` of its pane's strip: the model first, then the
    /// notebook follows.
    pub(super) fn reorder_tab_to(&self, tab: &Rc<Tab>, index: usize) {
        let Some(pane) = self.imp().panes.borrow().pane_of(tab) else {
            return;
        };
        pane.reorder(tab, index);
        let reshaping = self.imp().reshaping.replace(true);
        self.sync_pages(&pane);
        self.imp().reshaping.set(reshaping);
        self.check_panes_match("reorder");
    }

    /// Watches every tab drag from its start: when it has finished, the
    /// strips are laid out again (see [`Self::relayout_strips`]). A
    /// cancelled drag is finished here: GTK 4.24's notebook cleans up only
    /// on `dnd-finished` and after a cancel stays in its detach state,
    /// where it does not draw its shown tab; emitting the signal runs that
    /// cleanup. The watch sits on the window, which a tab drag enters as
    /// soon as it begins.
    pub(super) fn watch_tab_drags(&self) {
        let motion = gtk4::DropControllerMotion::new();
        let win = self.downgrade();
        let watched: Rc<std::cell::RefCell<Option<glib::WeakRef<gtk4::gdk::Drag>>>> = Rc::default();
        motion.connect_enter(move |c, _, _| {
            let Some(drag) = c.drop().and_then(|d| d.drag()) else {
                return;
            };
            if !drag
                .formats()
                .contains_type(gtk4::NotebookPage::static_type())
            {
                return;
            }
            if watched
                .borrow()
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
                .is_some_and(|w| w == drag)
            {
                return;
            }
            watched.replace(Some(drag.downgrade()));
            tracing::debug!("tab drag: begins");
            TAB_DRAG.with(|d| d.set(true));
            let finished = Rc::new(std::cell::Cell::new(false));
            drag.connect_cancel(|drag, reason| {
                tracing::debug!(?reason, "tab drag: cancelled, its strip ends the drag");
                drag.emit_by_name::<()>("dnd-finished", &[]);
            });
            {
                let finished = Rc::clone(&finished);
                drag.connect_drop_performed(move |drag| {
                    tracing::debug!("tab drag: drop performed");
                    // A drop's move waits for the drag's end (see
                    // `after_tab_drag`). Should the end never be reported,
                    // the drag is ended here, so the move still runs and
                    // the strip it came from leaves GTK's detach state.
                    let drag = drag.clone();
                    let finished = Rc::clone(&finished);
                    glib::timeout_add_local_once(crate::tuning::tabs::DROP_FINISH, move || {
                        if !finished.get() {
                            tracing::debug!("tab drag: not finished after its drop, ending it");
                            drag.emit_by_name::<()>("dnd-finished", &[]);
                        }
                    });
                });
            }
            let win = win.clone();
            drag.connect_dnd_finished(move |_| {
                if finished.replace(true) {
                    return;
                }
                tracing::debug!("tab drag: finished");
                TAB_DRAG.with(|d| d.set(false));
                let Some(win) = win.upgrade() else {
                    return;
                };
                win.relayout_strips();
                // Once more after the move a drop queued; that idle runs
                // before this one.
                let win = win.downgrade();
                glib::idle_add_local_full(glib::Priority::LOW, move || {
                    if let Some(win) = win.upgrade() {
                        win.relayout_strips();
                    }
                    glib::ControlFlow::Break
                });
            });
        });
        self.add_controller(motion);
    }

    /// Lays every strip entry out again once a tab drag has ended. After a
    /// drag, GTK 4.24 can leave the dragged tab at the place it had while
    /// following the pointer, with its entry drawing nothing, until the
    /// strip is laid out again: the strip shows a gap and the next tab
    /// stretched over it.
    fn relayout_strips(&self) {
        tracing::debug!("tab drag: strips laid out again");
        for pane in self.imp().panes.borrow().all() {
            for tab in pane.tabs() {
                if let Some(entry) = tab.strip_entry.borrow().as_ref() {
                    entry.queue_resize();
                }
            }
        }
        self.check_panes_match("tab drag finished");
    }

    /// Logs everything a tab drag does to `pane`'s notebook: presses and
    /// releases on it, a drag passing over it, and the pages GTK adds,
    /// removes, reorders and switches. After each page change the model and
    /// the notebooks are compared once the main loop is idle.
    #[allow(clippy::cast_possible_truncation)] // widget coordinates fit an f32
    fn log_notebook_drags(&self, pane: &Rc<Pane>, notebook: &gtk4::Notebook) {
        let role = pane.role;
        {
            let watch = gtk4::EventControllerLegacy::new();
            watch.set_propagation_phase(gtk4::PropagationPhase::Capture);
            watch.connect_event(move |c, event| {
                use gtk4::gdk::EventType;
                let kind = match event.event_type() {
                    EventType::ButtonPress => "press",
                    EventType::ButtonRelease => "release",
                    _ => return glib::Propagation::Proceed,
                };
                if let (Some(nb), Some((x, y))) = (
                    c.widget().and_downcast::<gtk4::Notebook>(),
                    event.position(),
                ) {
                    let native = nb.native();
                    let (x, y) = native
                        .and_then(|n| {
                            let (sx, sy) = n.surface_transform();
                            n.compute_point(&nb, &gtk4::graphene::Point::new((x - sx) as f32, (y - sy) as f32))
                        })
                        .map_or((x, y), |p| (f64::from(p.x()), f64::from(p.y())));
                    tracing::debug!(pane = ?role, kind, x, y, spot = strip_spot(&nb, x, y), "tab drag: pointer on the notebook");
                }
                glib::Propagation::Proceed
            });
            notebook.add_controller(watch);
        }
        {
            let motion = gtk4::DropControllerMotion::new();
            let last = Rc::new(std::cell::RefCell::new(String::new()));
            let nb = notebook.downgrade();
            let seen = Rc::clone(&last);
            motion.connect_enter(move |c, x, y| {
                let Some(nb) = nb.upgrade() else { return };
                let spot = strip_spot(&nb, x, y);
                let formats = c.drop().map(|d| d.formats().to_str().to_string());
                tracing::debug!(pane = ?role, x, y, %spot, ?formats, "tab drag: drag enters the notebook");
                seen.replace(spot);
            });
            let nb = notebook.downgrade();
            let seen = Rc::clone(&last);
            motion.connect_motion(move |_, x, y| {
                let Some(nb) = nb.upgrade() else { return };
                let spot = strip_spot(&nb, x, y);
                if *seen.borrow() != spot {
                    tracing::debug!(pane = ?role, x, y, %spot, "tab drag: drag moves over the notebook");
                    seen.replace(spot);
                }
            });
            let seen = Rc::clone(&last);
            motion.connect_leave(move |_| {
                tracing::debug!(pane = ?role, "tab drag: drag leaves the notebook");
                seen.borrow_mut().clear();
            });
            notebook.add_controller(motion);
        }
        let win = self.downgrade();
        notebook.connect_page_added(move |nb, child, index| {
            let Some(win) = win.upgrade() else { return };
            tracing::debug!(
                pane = ?role,
                tab = page_tab(&win, child),
                page = ?child.as_ptr(),
                index,
                pages = nb.n_pages(),
                reshaping = win.imp().reshaping.get(),
                "notebook: page added"
            );
            win.check_panes_match_later("notebook page added");
        });
        let win = self.downgrade();
        notebook.connect_page_removed(move |nb, child, index| {
            let Some(win) = win.upgrade() else { return };
            if tab_drag_running() {
                tracing::warn!(pane = ?role, tab = page_tab(&win, child), "notebook: page removed while a tab drag runs");
            }
            tracing::debug!(
                pane = ?role,
                tab = page_tab(&win, child),
                page = ?child.as_ptr(),
                index,
                pages = nb.n_pages(),
                reshaping = win.imp().reshaping.get(),
                "notebook: page removed"
            );
            win.check_panes_match_later("notebook page removed");
        });
        let win = self.downgrade();
        notebook.connect_page_reordered(move |_, child, index| {
            let Some(win) = win.upgrade() else { return };
            tracing::debug!(
                pane = ?role,
                tab = page_tab(&win, child),
                index,
                reshaping = win.imp().reshaping.get(),
                "notebook: page reordered"
            );
            win.check_panes_match_later("notebook page reordered");
        });
        let win = self.downgrade();
        notebook.connect_switch_page(move |_, child, index| {
            let Some(win) = win.upgrade() else { return };
            tracing::debug!(
                pane = ?role,
                tab = page_tab(&win, child),
                index,
                reshaping = win.imp().reshaping.get(),
                "notebook: switch page"
            );
            win.check_panes_match_later("notebook switch page");
        });
        let win = self.downgrade();
        notebook.connect_create_window(move |_, child| {
            if let Some(win) = win.upgrade() {
                tracing::debug!(pane = ?role, tab = page_tab(&win, child), "notebook: create-window (tab dropped outside any notebook)");
            }
            None
        });
    }

    /// The pane's strip and pages: a notebook whose tabs show only while the
    /// pane has two tabs or more (or `tabs.always_show_strip` asks for them).
    pub(super) fn build_notebook(&self, pane: &Rc<Pane>) -> super::width_probe::WidthProbe {
        let notebook = gtk4::Notebook::new();
        notebook.add_css_class("drake-tabs");
        notebook.set_show_border(false);
        notebook.set_scrollable(true);
        notebook.set_hexpand(true);
        notebook.set_vexpand(true);
        notebook.set_focus_on_click(false);
        silence_notebook_keys(&notebook);
        self.take_tab_drops(pane, &notebook);

        let plus = gtk4::Button::from_icon_name("list-add-symbolic");
        plus.add_css_class("flat");
        plus.add_css_class("drake-tab-new");
        plus.set_focusable(false);
        plus.set_tooltip_text(Some(&match super::keys::hint("tab.new", "") {
            Some(chord) => format!("{} ({chord})", strings::LBL_TAB_NEW),
            None => strings::LBL_TAB_NEW.to_string(),
        }));
        {
            let win = self.downgrade();
            plus.connect_clicked(move |_| {
                if let Some(win) = win.upgrade() {
                    win.tab_new();
                }
            });
        }
        notebook.set_action_widget(&plus, gtk4::PackType::Start);
        let rest =
            super::width_probe::WidthProbe::new(&gtk4::Box::new(gtk4::Orientation::Horizontal, 0));
        rest.add_css_class("drake-tab-rest");
        {
            let weak_pane = Rc::downgrade(pane);
            rest.connect_width_changed(move |_| {
                let weak_pane = weak_pane.clone();
                glib::idle_add_local_once(move || {
                    if let Some(pane) = weak_pane.upgrade() {
                        size_strip(&pane);
                    }
                });
            });
        }
        notebook.set_action_widget(&rest, gtk4::PackType::End);
        pane.strip_rest.replace(Some(rest.upcast()));

        {
            let win = self.downgrade();
            let weak_pane = Rc::downgrade(pane);
            notebook.connect_switch_page(move |nb, _, _| {
                let (Some(win), Some(pane)) = (win.upgrade(), weak_pane.upgrade()) else {
                    return;
                };
                if win.imp().reshaping.get() {
                    return;
                }
                let strip = gtk4::prelude::GtkWindowExt::focus(&win)
                    .is_some_and(|f| f == *nb.upcast_ref::<gtk4::Widget>());
                let old = pane.active();
                let from_list = !strip && win.with_tab(&old, || win.focus_is_in_file_view());
                pane.switch_from_list.set(from_list);
                win.leave_shown_tab(&old);
            });
        }
        {
            let win = self.downgrade();
            let weak_pane = Rc::downgrade(pane);
            notebook.connect_notify_local(Some("page"), move |nb, _| {
                let (Some(win), Some(pane)) = (win.upgrade(), weak_pane.upgrade()) else {
                    return;
                };
                if win.imp().reshaping.get() {
                    return;
                }
                let Some(child) = nb.nth_page(nb.current_page()) else {
                    return;
                };
                let old = pane.active();
                let Some(new) = pane
                    .tabs()
                    .into_iter()
                    .find(|t| t.page.borrow().as_ref() == Some(&child))
                else {
                    return;
                };
                if Rc::ptr_eq(&new, &old) {
                    return;
                }
                pane.set_active(&new);
                size_strip(&pane);
                if win.is_focused_pane(&pane) {
                    win.core().borrow_mut().activate_tab(new.id.raw());
                }
                tracing::debug!(tab = new.id.raw(), pane = ?pane.role, "tab: shown");
                win.enter_shown_tab(&pane, pane.switch_from_list.replace(false));
            });
        }
        {
            let win = self.downgrade();
            let weak_pane = Rc::downgrade(pane);
            notebook.connect_page_reordered(move |_, child, index| {
                let (Some(win), Some(pane)) = (win.upgrade(), weak_pane.upgrade()) else {
                    return;
                };
                if win.imp().reshaping.get() {
                    return;
                }
                let tab = pane
                    .tabs()
                    .into_iter()
                    .find(|t| t.page.borrow().as_ref() == Some(child));
                if let Some(tab) = tab {
                    tracing::debug!(tab = tab.id.raw(), index, "tab: reordered in its strip");
                    win.reorder_tab_to(&tab, index as usize);
                }
            });
        }
        self.log_notebook_drags(pane, &notebook);
        #[cfg(feature = "test-hooks")]
        notebook.connect_map(|nb| {
            if let Some(clock) = nb.frame_clock() {
                let weak = nb.downgrade();
                clock.connect_after_paint(move |_| {
                    if let Some(nb) = weak.upgrade() {
                        record_strip_frame(&nb);
                    }
                });
            }
        });
        pane.notebook.replace(Some(notebook.clone()));
        let probe = super::width_probe::WidthProbe::new(&notebook);
        {
            let weak_pane = Rc::downgrade(pane);
            let win = self.downgrade();
            probe.connect_width_changed(move |_| {
                let weak_pane = weak_pane.clone();
                let win = win.clone();
                glib::idle_add_local_once(move || {
                    if let Some(pane) = weak_pane.upgrade() {
                        size_strip(&pane);
                        if let Some(win) = win.upgrade() {
                            win.on_pane_width(&pane);
                        }
                    }
                });
            });
        }
        {
            let weak_pane = Rc::downgrade(pane);
            probe.connect_allocating(move |old, new| {
                if old <= 0 {
                    return;
                }
                if let Some(pane) = weak_pane.upgrade() {
                    size_strip_for(&pane, new - old);
                }
            });
        }
        pane.strip_probe.replace(Some(probe.clone()));
        probe
    }

    /// Builds `tab`'s list stack and its strip entry, and inserts its page at
    /// strip position `at` (the end for `None`).
    pub(super) fn add_tab_page(&self, tab: &Rc<Tab>, at: Option<usize>) {
        self.build_tab_page(tab);
        self.insert_tab_page(tab, at);
    }

    /// Builds `tab`'s list stack and strip entry unless it has them.
    pub(super) fn build_tab_page(&self, tab: &Rc<Tab>) {
        if tab.page.borrow().is_none() {
            let page = self.build_tab_stack(tab);
            #[cfg(feature = "test-hooks")]
            {
                use super::lifecycle::{component, component_rc};
                component("tab-page", &page);
                let weak: Weak<dyn std::any::Any> = Rc::downgrade(tab) as Weak<dyn std::any::Any>;
                component_rc("tab", weak);
                if let Some(d) = tab.detail_view.borrow().as_ref() {
                    component("detail-view", &d.widget());
                }
                if let Some(t) = tab.thumbnail_view.borrow().as_ref() {
                    component("thumbnail-view", t.widget());
                }
            }
            tab.page.replace(Some(page.upcast()));
            let label = self.build_strip_entry(tab);
            tab.strip_entry.replace(Some(label));
        }
    }

    fn insert_tab_page(&self, tab: &Rc<Tab>, at: Option<usize>) {
        let Some(pane) = self.imp().panes.borrow().pane_of(tab) else {
            return;
        };
        let Some(notebook) = pane.notebook.borrow().clone() else {
            return;
        };
        let (Some(page), Some(label)) =
            (tab.page.borrow().clone(), tab.strip_entry.borrow().clone())
        else {
            return;
        };
        let position = at.and_then(|i| u32::try_from(i).ok());
        notebook.insert_page(&page, Some(&label), position);
        notebook.set_tab_reorderable(&page, true);
        notebook.page(&page).set_tab_expand(true);
        sync_detachable(&pane);
        self.sync_strip(&pane);
    }

    fn build_strip_entry(&self, tab: &Rc<Tab>) -> gtk4::Widget {
        let entry = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        entry.add_css_class("drake-tab");
        let label = gtk4::Label::new(None);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        label.set_single_line_mode(true);
        // A one-character natural width: a tab takes its share from the
        // strip's layout, never its folder name's length (its minimum is set
        // by `size_strip`).
        label.set_max_width_chars(1);
        label.set_hexpand(true);
        label.set_xalign(0.0);
        entry.append(&label);
        let close = gtk4::Button::from_icon_name("window-close-symbolic");
        close.add_css_class("flat");
        close.add_css_class("drake-tab-close");
        close.set_focusable(false);
        close.set_valign(gtk4::Align::Center);
        close.set_tooltip_text(Some(&match super::keys::hint("tab.close", "") {
            Some(chord) => format!("{} ({chord})", strings::LBL_TAB_CLOSE),
            None => strings::LBL_TAB_CLOSE.to_string(),
        }));
        {
            let win = self.downgrade();
            let tab_ref = TabRef::of(tab);
            close.connect_clicked(move |_| {
                let (Some(win), Some(tab)) = (win.upgrade(), tab_ref.open()) else {
                    return;
                };
                win.close_tab(&tab);
            });
        }
        entry.append(&close);
        {
            let middle = gtk4::GestureClick::new();
            middle.set_button(2);
            let win = self.downgrade();
            let tab_ref = TabRef::of(tab);
            middle.connect_released(move |gesture, _, _, _| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                let (Some(win), Some(tab)) = (win.upgrade(), tab_ref.open()) else {
                    return;
                };
                win.close_tab(&tab);
            });
            entry.add_controller(middle);
        }
        {
            let menu = gtk4::GestureClick::new();
            menu.set_button(3);
            let win = self.downgrade();
            let tab_ref = TabRef::of(tab);
            menu.connect_released(move |gesture, _, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                let (Some(win), Some(tab)) = (win.upgrade(), tab_ref.open()) else {
                    return;
                };
                if let Some(widget) = gesture.widget() {
                    win.show_tab_menu(&tab, &widget, x, y);
                }
            });
            entry.add_controller(menu);
        }
        tab.strip_label.replace(Some(label));
        self.with_tab(tab, || self.update_strip_label());
        entry.upcast()
    }

    /// The acting tab's strip entry names its folder.
    pub(super) fn update_strip_label(&self) {
        let tab = self.imp().tab();
        let path = tab.dir_model.current_path();
        if let Some(label) = tab.strip_label.borrow().as_ref() {
            label.set_text(&tab_title(&path));
        }
        if let Some(entry) = tab.strip_entry.borrow().as_ref() {
            entry.set_tooltip_text(Some(&path.display().to_string()));
        };
    }

    /// The tab context menu of `tab`, at (`x`, `y`) of `anchor`.
    pub(crate) fn show_tab_menu(&self, tab: &Rc<Tab>, anchor: &gtk4::Widget, x: f64, y: f64) {
        use super::popup::list::{List, Row, RowState};
        use super::popup::menu::Menu;
        let can_reopen = !self.imp().closed_tabs.borrow().is_empty();
        let (pane, split) = {
            let panes = self.imp().panes.borrow();
            (panes.pane_of(tab), panes.is_split())
        };
        let alone = pane.as_ref().is_none_or(|p| p.len() < 2);
        let pinned = alone
            && pane
                .as_ref()
                .is_none_or(|p| p.role == super::pane::PaneRole::Primary);
        let move_label = if split {
            strings::LBL_TAB_MENU_MOVE_OTHER
        } else {
            strings::LBL_TAB_MENU_MOVE_NEW
        };
        let disabled = |row: Row, off: bool| {
            if off {
                row.state(RowState::Disabled)
            } else {
                row
            }
        };
        let root = List::menu()
            .header(tab_title(&tab.dir_model.current_path()), None)
            .row(disabled(Row::new("move", move_label), pinned))
            .rule()
            .row(Row::new("duplicate", strings::LBL_TAB_MENU_DUPLICATE).key("tab.duplicate"))
            .rule()
            .row(Row::new("close", strings::LBL_TAB_MENU_CLOSE).key("tab.close"))
            .row(disabled(
                Row::new("close-others", strings::LBL_TAB_MENU_CLOSE_OTHERS)
                    .key("tab.close-others"),
                alone,
            ))
            .row(disabled(
                Row::new("reopen", strings::LBL_TAB_MENU_REOPEN).key("tab.reopen"),
                !can_reopen,
            ));
        let chosen: Rc<std::cell::RefCell<Option<String>>> = Rc::default();
        let pick = Rc::clone(&chosen);
        let win = self.downgrade();
        let tab_ref = TabRef::of(tab);
        Menu::new(root)
            .on_activate(move |id| *pick.borrow_mut() = Some(id.to_string()))
            .on_close(move || {
                let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                    return;
                };
                let id = chosen.borrow_mut().take();
                let Some(tab) = tab_ref.open() else {
                    return;
                };
                match id.as_deref() {
                    Some("move") => {
                        win.move_tab_across(&tab);
                    }
                    Some("duplicate") => win.duplicate_tab(&tab),
                    Some("close") => win.close_tab(&tab),
                    Some("close-others") => win.close_other_tabs(&tab),
                    Some("reopen") => win.reopen_tab(),
                    _ => {}
                }
            })
            .present(anchor, x, y);
    }

    /// Shows or hides the strips: a pane shows its strip from its second
    /// tab on, or always with `tabs.always_show_strip`; while split, both
    /// panes show theirs when either has two tabs or more. Focus on a strip
    /// that goes away lands in the file list. `pane` is the pane that
    /// changed; the other pane follows it.
    pub(super) fn sync_strip(&self, pane: &Rc<Pane>) {
        size_strip(pane);
        let panes: Vec<Rc<Pane>> = self.imp().panes.borrow().all();
        let always = crate::config::get().tabs.always_show_strip;
        for p in &panes {
            let other = panes.iter().find(|o| !Rc::ptr_eq(o, p)).map(|o| o.len());
            let show = super::pane::strip_shown(p.len(), other, always);
            self.show_strip(p, show);
        }
        if !panes.iter().any(|p| Rc::ptr_eq(p, pane)) {
            self.show_strip(pane, super::pane::strip_shown(pane.len(), None, always));
        }
    }

    fn show_strip(&self, pane: &Rc<Pane>, show: bool) {
        let Some(notebook) = pane.notebook.borrow().clone() else {
            return;
        };
        if notebook.shows_tabs() == show {
            return;
        }
        let strip_focused = self.strip_has_focus(&notebook);
        tracing::debug!(pane = ?pane.role, show, tabs = pane.len(), strip_focused, "tabs: strip shown or hidden");
        notebook.set_show_tabs(show);
        size_strip(pane);
        if !show && strip_focused {
            self.grab_active_view_focus();
        }
    }

    fn strip_has_focus(&self, notebook: &gtk4::Notebook) -> bool {
        gtk4::prelude::GtkWindowExt::focus(self)
            .is_some_and(|f| f == *notebook.upcast_ref::<gtk4::Widget>())
    }

    /// Whether keyboard focus is on a pane's strip.
    pub(crate) fn focus_in_strip(&self) -> bool {
        self.imp().panes.borrow().all().iter().any(|p| {
            p.notebook
                .borrow()
                .as_ref()
                .is_some_and(|nb| self.strip_has_focus(nb))
        })
    }

    /// The tab that leaves the screen: an open rename commits, an open search
    /// line ends for it, and focus it asked for and did not get is dropped.
    pub(super) fn leave_shown_tab(&self, old: &Rc<Tab>) {
        self.with_tab(old, || {
            if let Some(cell) = self.editing_name_cell() {
                tracing::debug!("tab: leaving, the rename commits");
                cell.stop_editing(true);
            }
            if self.in_search_mode() {
                self.end_search_keeping_cursor("tab switch");
            } else if self.in_recursive_mode() {
                let edge = if self.search_hit_view_shown() {
                    "mode.recursive-confirm"
                } else {
                    "mode.recursive-cancel"
                };
                self.end_recursive_keeping_cursor(edge, "tab switch");
            }
            self.clear_type_ahead();
            old.pending_rename.take();
            old.nav_focus_intent.set(false);
            old.delete_focus_intent.set(false);
            if let Some(state) = old.pending_select_restore.borrow_mut().as_mut() {
                state.had_view_focus = false;
                state.focus_region = glib::WeakRef::new();
            }
        });
    }

    /// `pane` shows a new tab: when it is the focused pane the window's
    /// shared parts follow it; focus that was in the file list lands on the
    /// new tab's cursor row.
    pub(super) fn enter_shown_tab(&self, pane: &Rc<Pane>, from_list: bool) {
        let tab = pane.active();
        if self.is_focused_pane(pane) {
            self.sync_window_parts();
        }
        self.with_tab(&tab, || {
            if from_list {
                self.grab_active_view_focus();
            }
            self.refit_detail();
            if let Some(view) = tab.detail_view.borrow().as_ref() {
                view.request_visible_metadata();
            }
        });
    }

    /// The header, the view buttons, the status bar and the preview show
    /// the focused pane's active tab.
    pub(super) fn sync_window_parts(&self) {
        let tab = self.imp().shown_tab();
        self.with_tab(&tab, || {
            let path = tab.dir_model.current_path();
            if !path.as_os_str().is_empty() {
                self.show_tab_location(&path);
            }
            if let Some(btn) = self.imp().view_btn.borrow().as_ref() {
                btn.set_icon_name(match tab.current_view.get() {
                    ViewKind::Detail => "view-grid-symbolic",
                    ViewKind::Thumb => "view-list-symbolic",
                });
            }
            if let Some(btn) = self.imp().flat_btn.borrow().as_ref() {
                if tab.flat_view.get() {
                    btn.add_css_class("active");
                } else {
                    btn.remove_css_class("active");
                }
            }
            self.refresh_status();
            if let Some(sel) = tab.selection.borrow().clone() {
                self.update_preview(&sel);
            }
        });
    }

    /// Shows `tab` in its pane.
    pub(crate) fn show_tab(&self, tab: &Rc<Tab>) {
        let Some(pane) = self.imp().panes.borrow().pane_of(tab) else {
            return;
        };
        let (Some(notebook), Some(index)) = (pane.notebook.borrow().clone(), pane.index_of(tab))
        else {
            return;
        };
        notebook.set_current_page(u32::try_from(index).ok());
    }

    /// Opens `folder` in a new tab right of the focused pane's active tab;
    /// it becomes active when `activate` asks for it.
    pub(crate) fn open_tab(&self, folder: PathBuf, activate: bool) -> Rc<Tab> {
        let pane = self.imp().pane();
        let at = pane.active_index() + 1;
        let tab = Tab::new();
        tab.home.set(pane.role);
        self.open_tab_at(&pane, at, tab, folder, None, activate)
    }

    /// Builds `tab` at strip position `at` of `pane` and lists `folder` in
    /// it; `state`, when given, is the history, cursor, marks, scroll, view
    /// settings and pin it starts with.
    pub(super) fn open_tab_at(
        &self,
        pane: &Rc<Pane>,
        at: usize,
        tab: Rc<Tab>,
        folder: PathBuf,
        state: Option<TabState>,
        activate: bool,
    ) -> Rc<Tab> {
        let (view, flat) = match state {
            Some(state) => {
                tab.nav_history.replace(state.history);
                tab.nav_pos.set(state.pos);
                tab.show_hidden.set(state.hidden);
                tab.thumb_cell_size.set(state.thumb_px);
                tab.pinned_preview.replace(state.pinned);
                tab.seed.replace(Some(state.seed));
                (state.view, state.flat)
            }
            None => (ViewKind::Detail, false),
        };
        let at = pane.insert(at, Rc::clone(&tab));
        self.core()
            .borrow_mut()
            .open_tab(tab.id.raw(), TabView::new(folder.clone()));
        self.add_tab_page(&tab, Some(at));
        tracing::debug!(tab = tab.id.raw(), at, activate, pane = ?pane.role, folder = %folder.display(), "tab: opened");
        self.start_tab(&tab, folder, view, flat);
        if activate {
            self.show_tab(&tab);
        }
        tab
    }

    /// Lists `folder` in the freshly built `tab` and applies its view
    /// settings.
    pub(super) fn start_tab(&self, tab: &Rc<Tab>, folder: PathBuf, view: ViewKind, flat: bool) {
        let replace = !tab.nav_history.borrow().is_empty();
        self.with_tab(tab, || {
            if replace {
                self.navigate_intent(&folder, NavIntent::ReplacePos(tab.nav_pos.get()));
            } else {
                self.navigate(folder);
            }
            if view != ViewKind::Detail {
                self.set_view(view);
            }
            if flat {
                self.set_flat_view(true, "restore");
            }
        });
    }

    /// Scrolls the acting tab's list to `value` once its rows are laid out.
    pub(crate) fn restore_scroll(&self, value: f64) {
        let win = self.downgrade();
        let tab_ref = self.tab_ref();
        glib::idle_add_local_once(move || {
            let Some(win) = win.upgrade() else { return };
            let Some(_acting) = win.enter(&tab_ref) else {
                return;
            };
            if let Some(scroll) = win.imp().tab().file_scroll.borrow().as_ref() {
                let adj = scroll.vadjustment();
                adj.set_value(value.min(adj.upper() - adj.page_size()).max(0.0));
                tracing::debug!(value, "tab: scroll restored");
            }
        });
    }

    /// What a duplicate or a reopen of `tab` is built from.
    pub(crate) fn tab_state(&self, tab: &Rc<Tab>) -> Option<TabState> {
        let folder = self.tab_folder(tab)?;
        let (marks, cursor) = self.with_tab(tab, || {
            let cursor = self
                .snapshot_cursor_path()
                .or_else(|| tab.sel_anchor.borrow().clone());
            (self.marks_by_path(), cursor)
        });
        let scroll = tab
            .file_scroll
            .borrow()
            .as_ref()
            .map(|s| s.vadjustment().value());
        Some(TabState {
            folder: folder.clone(),
            history: tab.nav_history.borrow().clone(),
            pos: tab.nav_pos.get(),
            seed: TabSeed {
                dir: folder,
                marks,
                cursor,
                scroll,
            },
            view: tab.current_view.get(),
            flat: tab.flat_view.get(),
            hidden: tab.show_hidden.get(),
            thumb_px: tab.thumb_cell_size.get(),
            pinned: tab.pinned_preview.borrow().clone(),
        })
    }

    /// The folder `tab` lists, or the one it is opening while its first
    /// listing is still on the way; `None` before it has any.
    pub(crate) fn tab_folder(&self, tab: &Tab) -> Option<PathBuf> {
        let listed = tab.dir_model.current_path();
        if listed.as_os_str().is_empty() {
            self.core().borrow().tab_cwd(tab.id.raw())
        } else {
            Some(listed)
        }
    }

    /// `tab.new`: the active tab's folder in a new tab, made active.
    pub(crate) fn tab_new(&self) {
        if let Some(folder) = self.tab_folder(&self.imp().shown_tab()) {
            self.open_tab(folder, true);
        }
    }

    /// Opens `folder` in a background tab of the focused pane.
    pub(crate) fn open_in_new_tab(&self, folder: PathBuf) {
        self.open_tab(folder, false);
    }

    /// Opens `path` in a background tab once a probe off the main loop says
    /// it is a folder; a file opens nothing.
    pub(crate) fn open_in_new_tab_if_folder(&self, path: PathBuf) {
        let (tx, rx) = async_channel::bounded::<crate::core::path::Probe>(1);
        {
            let path = path.clone();
            self.submit_effect(
                crate::core::effect::Priority::Interactive,
                crate::core::effect::EffectKind::Navigating,
                Some(crate::model::stat_helper::probe_deadline()),
                strings::msg_loading_path(&path),
                async move {
                    let probe = crate::model::stat_helper::probe_via_helper(&path).await;
                    let _ = tx.send(probe).await;
                    crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
                },
            );
        }
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(probe) = rx.recv().await else { return };
            let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                return;
            };
            if matches!(
                probe,
                crate::core::path::Probe::DirOk | crate::core::path::Probe::DirNoPerm
            ) {
                win.open_in_new_tab(path);
            }
        });
    }

    /// `tab.duplicate`: a copy of `tab` with its whole state, right of it
    /// and active.
    pub(crate) fn duplicate_tab(&self, tab: &Rc<Tab>) {
        let Some(pane) = self.imp().panes.borrow().pane_of(tab) else {
            return;
        };
        let Some(index) = pane.index_of(tab) else {
            return;
        };
        let Some(state) = self.tab_state(tab) else {
            return;
        };
        let folder = state.folder.clone();
        let copy = Tab::new();
        copy.home.set(pane.role);
        self.open_tab_at(&pane, index + 1, copy, folder, Some(state), true);
    }

    /// `tab.close`: closes `tab`. The secondary's last tab hides the
    /// secondary; the primary's last tab while the window is split takes the
    /// secondary's tabs in first; the last tab of a single pane closes the
    /// window.
    pub(crate) fn close_tab(&self, tab: &Rc<Tab>) {
        let (pane, split) = {
            let panes = self.imp().panes.borrow();
            (panes.pane_of(tab), panes.is_split())
        };
        let Some(pane) = pane else {
            return;
        };
        if pane.len() == 1 {
            match (pane.role, split) {
                (_, false) => {
                    tracing::debug!(
                        tab = tab.id.raw(),
                        "tab: last tab closed, the window closes"
                    );
                    self.close();
                    return;
                }
                (super::pane::PaneRole::Secondary, true) => {
                    self.close_secondary_last(tab);
                    return;
                }
                (super::pane::PaneRole::Primary, true) => {
                    tracing::debug!(
                        tab = tab.id.raw(),
                        "tab: the primary's last tab closes, the secondary's tabs move in"
                    );
                    let focus_lands = self.is_focused_pane(&pane);
                    self.reshape(
                        |p| p.hide_secondary(true).is_some(),
                        super::split::FocusAfter::Keep,
                    );
                    if focus_lands {
                        self.grab_active_view_focus();
                    }
                }
            }
        }
        let Some(pane) = self.imp().panes.borrow().pane_of(tab) else {
            return;
        };
        let Some(index) = pane.index_of(tab) else {
            return;
        };
        if Rc::ptr_eq(&pane.active(), tab) {
            if let Some(next) =
                super::pane::active_after_removal(pane.len(), index, pane.active_index())
            {
                let before_removal = if next >= index { next + 1 } else { next };
                if let Some(shown) = pane.tab_at(before_removal) {
                    self.show_tab(&shown);
                }
            }
        }
        let closed = self.closing_tab(tab, pane.role, index);
        if pane.remove(tab).is_none() {
            return;
        }
        self.detach_tab_page(&pane, tab);
        self.core().borrow_mut().close_tab(tab.id.raw());
        self.push_closed(closed);
        self.sync_strip(&pane);
        sync_detachable(&pane);
    }

    /// Closes the secondary's only tab: the secondary hides and the primary
    /// becomes the focused pane, taking keyboard focus when the secondary
    /// had it.
    fn close_secondary_last(&self, tab: &Rc<Tab>) {
        let Some(secondary) = self.imp().panes.borrow().secondary() else {
            return;
        };
        let closed = self.closing_tab(tab, super::pane::PaneRole::Secondary, 0);
        self.detach_tab_page(&secondary, tab);
        self.reshape(
            |p| p.drop_secondary().is_some(),
            super::split::FocusAfter::Keep,
        );
        self.core().borrow_mut().close_tab(tab.id.raw());
        self.push_closed(closed);
        tracing::debug!(
            tab = tab.id.raw(),
            "tab: the secondary's last tab closed, it hides"
        );
    }

    /// Commits `tab`'s rename, takes its state for the stack and stops it.
    fn closing_tab(
        &self,
        tab: &Rc<Tab>,
        from: super::pane::PaneRole,
        index: usize,
    ) -> Option<ClosedTab> {
        self.with_tab(tab, || {
            if let Some(cell) = self.editing_name_cell() {
                cell.stop_editing(true);
            }
        });
        let state = self.tab_state(tab);
        tab.retire();
        tracing::debug!(tab = tab.id.raw(), index, from = ?from, "tab: closed");
        state.map(|state| ClosedTab {
            id: tab.id,
            state,
            home: tab.home.get(),
            from,
            index,
        })
    }

    fn detach_tab_page(&self, pane: &Rc<Pane>, tab: &Rc<Tab>) {
        if let (Some(notebook), Some(page)) =
            (pane.notebook.borrow().clone(), tab.page.borrow().clone())
        {
            if let Some(n) = notebook.page_num(&page) {
                let reshaping = self.imp().reshaping.replace(true);
                notebook.remove_page(Some(n));
                self.imp().reshaping.set(reshaping);
            }
        }
        tab.page.take();
        tab.strip_entry.take();
        tab.strip_label.take();
    }

    fn push_closed(&self, closed: Option<ClosedTab>) {
        let Some(closed) = closed else {
            return;
        };
        let mut stack = self.imp().closed_tabs.borrow_mut();
        stack.push(closed);
        let over = stack.len().saturating_sub(crate::tuning::tabs::CLOSED_MAX);
        stack.drain(..over);
    }

    /// `tab.close-others`: closes every other tab of `tab`'s pane, left to
    /// right, so the rightmost comes back first.
    pub(crate) fn close_other_tabs(&self, tab: &Rc<Tab>) {
        let Some(pane) = self.imp().panes.borrow().pane_of(tab) else {
            return;
        };
        self.show_tab(tab);
        for other in pane.tabs() {
            if !Rc::ptr_eq(&other, tab) {
                self.close_tab(&other);
            }
        }
    }

    /// `tab.reopen`: the newest closed tab, back into the pane it stood in
    /// at its old place (or the end when that pane has fewer tabs now);
    /// while its home pane is hidden, at the end of the primary, keeping its
    /// home. It becomes active, its pane the focused pane, and focus follows.
    pub(crate) fn reopen_tab(&self) {
        let Some(closed) = self.imp().closed_tabs.borrow_mut().pop() else {
            tracing::debug!("tab: nothing to reopen");
            return;
        };
        let (pane, index) = {
            let panes = self.imp().panes.borrow();
            match panes
                .get(closed.from)
                .filter(|_| panes.get(closed.home).is_some())
            {
                Some(pane) => (pane, closed.index),
                None => (panes.primary(), usize::MAX),
            }
        };
        let folder = closed.state.folder.clone();
        let tab = Tab::with_id(closed.id);
        tab.home.set(closed.home);
        let tab = self.open_tab_at(&pane, index, tab, folder, Some(closed.state), true);
        tracing::debug!(tab = tab.id.raw(), pane = ?pane.role, "tab: reopened");
        self.focus_pane(pane.role);
    }

    /// `tab.next` / `tab.previous`: the neighbouring tab, wrapping around.
    pub(crate) fn step_tab(&self, forward: bool) {
        let pane = self.imp().pane();
        let len = pane.len();
        if len < 2 {
            return;
        }
        let i = pane.active_index();
        let next = if forward {
            (i + 1) % len
        } else {
            (i + len - 1) % len
        };
        if let Some(tab) = pane.tab_at(next) {
            self.show_tab(&tab);
        }
    }

    /// `tab.go-N` (1-based) and `tab.go-last` (`None`).
    pub(crate) fn go_to_tab(&self, n: Option<usize>) {
        let pane = self.imp().pane();
        let index = match n {
            Some(n) => n.checked_sub(1),
            None => pane.len().checked_sub(1),
        };
        if let Some(tab) = index.and_then(|i| pane.tab_at(i)) {
            self.show_tab(&tab);
        }
    }

    /// The sidebar place row keyboard focus is on, `None` when focus is on
    /// no place row.
    pub(crate) fn focused_sidebar_place(&self) -> Option<SidebarPlace> {
        let focus = gtk4::prelude::GtkWindowExt::focus(self)?;
        let row = focus.downcast_ref::<gtk4::ListBoxRow>()?;
        let list = self.imp().sidebar.borrow().as_ref()?.widget().clone();
        if row.parent().as_ref() != Some(list.upcast_ref::<gtk4::Widget>()) {
            return None;
        }
        let path = super::views::row_path(row.upcast_ref())?;
        Some(
            if Some(&path) == super::sidebar::trash_files_dir().as_ref() {
                SidebarPlace::Other
            } else {
                SidebarPlace::Folder(path)
            },
        )
    }

    /// What `tab.new` opens from where focus is: a folder place from the
    /// sidebar, nothing from another place or the preview, and the focused
    /// pane's folder from everywhere else.
    pub(crate) fn new_tab_folder(&self) -> Option<PathBuf> {
        let pane_folder = || self.tab_folder(&self.imp().shown_tab());
        match self.focused_sidebar_place() {
            Some(SidebarPlace::Folder(path)) => return Some(path),
            Some(SidebarPlace::Other) => return None,
            None => {}
        }
        match super::focus::owning_region(self).map(|r| r.widget_name().to_string()) {
            Some(region) if region == "preview" => None,
            _ => pane_folder(),
        }
    }

    /// The tab strip's keys: move between tabs, show one, back to the list.
    pub(super) fn run_strip_action(&self, action: &str) -> bool {
        match action {
            // binding: focus.next / focus.previous (tab-strip) — the neighbouring tab, wrapping
            "focus.next" => {
                self.step_tab(true);
                true
            }
            "focus.previous" => {
                self.step_tab(false);
                true
            }
            // binding: confirm (tab-strip) — the focused tab is the shown one
            "confirm" => true,
            // binding: focus.body (tab-strip) — back to the file list
            "focus.body" => {
                self.grab_active_view_focus();
                true
            }
            _ => false,
        }
    }

    /// The focused pane's tabs for the Wayland suites: their folders and
    /// ids, the active index, whether the strip shows and has focus, and how
    /// many closed tabs wait on the stack.
    #[cfg(feature = "test-hooks")]
    pub(super) fn validation_tabs(&self) -> serde_json::Value {
        let pane = self.imp().pane();
        let notebook = pane.notebook.borrow().clone();
        let tabs: Vec<_> = pane
            .tabs()
            .iter()
            .map(|t| {
                serde_json::json!({
                    "id": t.id.raw(),
                    "path": t.dir_model.current_path(),
                    "title": t.strip_label.borrow().as_ref().map(|l| l.text().to_string()),
                    "nav_history": t.nav_history.borrow().clone(),
                    "nav_pos": t.nav_pos.get(),
                    "view": format!("{:?}", t.current_view.get()),
                    "hidden": t.show_hidden.get(),
                    "scroll": t.file_scroll.borrow().as_ref().map(|s| s.vadjustment().value()),
                    "width": t.strip_entry.borrow().as_ref()
                        .and_then(gtk4::prelude::WidgetExt::parent)
                        .and_then(|tab| tab.compute_bounds(&tab))
                        .map(|b| b.width().round()),
                    "close_targetable": t.strip_entry.borrow().as_ref()
                        .and_then(gtk4::prelude::WidgetExt::last_child)
                        .map(|close| close.can_target()),
                })
            })
            .collect();
        serde_json::json!({
            "tabs": tabs,
            "active": pane.active_index(),
            "strip_shown": notebook.as_ref().is_some_and(gtk4::Notebook::shows_tabs),
            "notebook_page": notebook.as_ref().and_then(gtk4::Notebook::current_page),
            "strip_focused": self.focus_in_strip(),
            "page_height": pane.active().page.borrow().as_ref().map(gtk4::prelude::WidgetExt::height),
            "window_height": self.height(),
            "layout": self.validation_layout(),
            "closed": self.imp().closed_tabs.borrow().len(),
            "panes": self.validation_panes(),
            "frames": STRIP_FRAMES.with(|f| f.borrow().iter().cloned().collect::<Vec<_>>()),
        })
    }

    /// Where the file column's parts sit, in window coordinates: the
    /// window's content, the column header, the list's viewport, the bottom
    /// bar, and how many rows are mapped.
    #[cfg(feature = "test-hooks")]
    fn validation_layout(&self) -> serde_json::Value {
        let rect = |w: Option<gtk4::Widget>| {
            w.and_then(|w| w.compute_bounds(self))
                .map(|b| serde_json::json!([b.x(), b.y(), b.width(), b.height()]))
        };
        let tab = self.imp().shown_tab();
        let header = tab
            .detail_view
            .borrow()
            .as_ref()
            .and_then(|dv| dv.widget().first_child());
        let scroll = tab.file_scroll.borrow().clone().map(gtk4::Widget::from);
        let mut rows = 0_u32;
        let mut stack: Vec<gtk4::Widget> = scroll.iter().cloned().collect();
        let mut seen = 0_u32;
        while let Some(w) = stack.pop() {
            seen += 1;
            if seen > 20_000 {
                break;
            }
            let name = w.type_().name();
            if (name == "GtkColumnViewRowWidget" || name == "GtkListItemWidget") && w.is_mapped() {
                rows += 1;
                continue;
            }
            stack.extend(std::iter::successors(
                w.first_child(),
                gtk4::Widget::next_sibling,
            ));
        }
        let strip = self.imp().pane().notebook.borrow().as_ref().and_then(|nb| {
            std::iter::successors(nb.first_child(), gtk4::Widget::next_sibling)
                .find(|w| w.css_name() == "header")
                .filter(gtk4::prelude::WidgetExt::is_mapped)
        });
        serde_json::json!({
            "content": rect(self.child()),
            "strip": rect(strip),
            "header": rect(header),
            "list": rect(scroll),
            "bottom_bar": rect(self.imp().bottom_bar.borrow().clone().map(gtk4::Widget::from)),
            "rows_mapped": rows,
        })
    }

    /// `focus.tabs`: keyboard focus on the focused pane's strip.
    pub(crate) fn focus_tab_strip(&self) -> bool {
        let pane = self.imp().pane();
        let Some(notebook) = pane.notebook.borrow().clone() else {
            return false;
        };
        notebook.shows_tabs() && notebook.grab_focus()
    }
}

/// Whether a file operation that reports `paths` and `changes` touched the
/// folder a tab lists (`dir`, or under it for a flat or recursive list).
pub(crate) fn touches_folder(
    dir: &Path,
    deep: bool,
    paths: &[std::path::PathBuf],
    changes: &[crate::core::event::PathChange],
) -> bool {
    use crate::core::event::PathChange;
    let hit = |p: &Path| {
        p == dir || p.parent() == Some(dir) || (deep && p.starts_with(dir)) || dir.starts_with(p)
    };
    paths.iter().any(|p| hit(p))
        || changes.iter().any(|c| match c {
            PathChange::Left { path }
            | PathChange::Restored { path, .. }
            | PathChange::Created { path } => hit(path),
            PathChange::Renamed { from, to } => hit(from) || hit(to),
        })
}

#[cfg(test)]
mod tests {
    use super::touches_folder;
    use crate::core::event::PathChange;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_change_in_the_folder_touches_it() {
        let dir = Path::new("/a/b");
        assert!(touches_folder(dir, false, &[PathBuf::from("/a/b/x")], &[]));
        assert!(touches_folder(
            dir,
            false,
            &[],
            &[PathChange::Renamed {
                from: PathBuf::from("/c/x"),
                to: PathBuf::from("/a/b/x"),
            }]
        ));
    }

    #[test]
    fn a_change_to_the_folder_or_an_ancestor_touches_it() {
        let dir = Path::new("/a/b");
        assert!(touches_folder(dir, false, &[PathBuf::from("/a/b")], &[]));
        assert!(touches_folder(
            dir,
            false,
            &[],
            &[PathChange::Left {
                path: PathBuf::from("/a"),
            }]
        ));
    }

    #[test]
    fn a_change_deeper_down_touches_only_a_deep_list() {
        let dir = Path::new("/a/b");
        let deep = [PathBuf::from("/a/b/c/d")];
        assert!(!touches_folder(dir, false, &deep, &[]));
        assert!(touches_folder(dir, true, &deep, &[]));
    }

    #[test]
    fn a_change_elsewhere_does_not_touch_it() {
        let dir = Path::new("/a/b");
        assert!(!touches_folder(dir, true, &[PathBuf::from("/a/bc/x")], &[]));
        assert!(!touches_folder(
            dir,
            true,
            &[],
            &[PathChange::Created {
                path: PathBuf::from("/z/y"),
            }]
        ));
    }
}
