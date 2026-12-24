use gtk4::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

pub const REGION_CLASS: &str = "drake-region";

pub const OWNS_ARROWS_CLASS: &str = "drake-owns-arrows";

pub const REGION_FOCUSED_CLASS: &str = "region-focused";

pub fn mark_region(root: &impl IsA<gtk4::Widget>, name: &'static str) {
    let root = root.as_ref();
    root.add_css_class(REGION_CLASS);
    if root.widget_name().is_empty() || root.widget_name() == root.type_().name() {
        root.set_widget_name(name);
    }

    let focus = gtk4::EventControllerFocus::new();
    {
        let root = root.downgrade();
        focus.connect_enter(move |_| {
            if let Some(root) = root.upgrade() {
                root.add_css_class(REGION_FOCUSED_CLASS);
                tracing::debug!(region = name, "focus enter");
            }
        });
    }
    {
        let root = root.downgrade();
        focus.connect_leave(move |_| {
            if let Some(root) = root.upgrade() {
                root.remove_css_class(REGION_FOCUSED_CLASS);
                tracing::debug!(region = name, "focus leave");
            }
        });
    }
    root.add_controller(focus);
}

pub fn owning_region(win: &impl IsA<gtk4::Window>) -> Option<gtk4::Widget> {
    let mut w = gtk4::prelude::GtkWindowExt::focus(win.as_ref())?;
    loop {
        if w.has_css_class(REGION_CLASS) {
            return Some(w);
        }
        w = w.parent()?;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Forward,
    Backward,
}

pub struct RegionNode {
    name: &'static str,
    root: gtk4::Widget,
    ring: gtk4::Widget,
    grab_fn: Box<dyn Fn() -> bool>,
    wants_fn: Box<dyn Fn() -> bool>,
    last: RefCell<Option<gtk4::glib::WeakRef<gtk4::Widget>>>,
    next: RefCell<Option<std::rc::Weak<RegionNode>>>,
    prev: RefCell<Option<std::rc::Weak<RegionNode>>>,
}

impl RegionNode {
    pub fn new(
        name: &'static str,
        root: gtk4::Widget,
        ring: gtk4::Widget,
        remember: bool,
        grab_fn: Box<dyn Fn() -> bool>,
        wants_fn: Box<dyn Fn() -> bool>,
    ) -> Rc<Self> {
        Rc::new(RegionNode {
            name,
            root,
            ring,
            grab_fn,
            wants_fn,
            last: RefCell::new(remember.then(gtk4::glib::WeakRef::new)),
            next: RefCell::new(None),
            prev: RefCell::new(None),
        })
    }

    pub fn link(a: &Rc<RegionNode>, b: &Rc<RegionNode>) {
        *a.next.borrow_mut() = Some(Rc::downgrade(b));
        *b.prev.borrow_mut() = Some(Rc::downgrade(a));
    }

    pub fn root(&self) -> gtk4::Widget {
        self.root.clone()
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    fn next(&self) -> Option<Rc<RegionNode>> {
        self.next.borrow().as_ref().and_then(std::rc::Weak::upgrade)
    }

    fn prev(&self) -> Option<Rc<RegionNode>> {
        self.prev.borrow().as_ref().and_then(std::rc::Weak::upgrade)
    }

    fn wants_focus(&self) -> bool {
        (self.wants_fn)()
    }

    fn grab(&self) {
        flash_region(&self.ring);
        self.land();
    }

    fn land(&self) {
        if let Some(slot) = self.last.borrow().as_ref() {
            if let Some(w) = slot.upgrade() {
                if w.is_mapped() && w.is_sensitive() && w.grab_focus() {
                    tracing::debug!(region = self.name, "grab: restored remembered");
                    return;
                }
            }
        }
        let ok = (self.grab_fn)();
        tracing::debug!(region = self.name, grabbed = ok, "grab: policy target");
    }

    pub fn enter(&self, flash: bool) {
        if flash {
            self.grab();
        } else {
            self.land();
        }
    }

    fn yield_focus(&self) {
        if self.last.borrow().is_none() {
            return;
        }
        if let Some(focused) = self.root.root().and_then(|r| r.focus()) {
            // `w.is_ancestor(a)` = "w is a DESCENDANT of a", so the focused widget is
            // inside this region when it is a descendant of the root (or IS the root).
            if focused == self.root || focused.is_ancestor(&self.root) {
                // Set through the LIVE slot — a cloned WeakRef is an independent weak
                // reference, so `clone().set()` would write to a throwaway and never
                // persist.
                if let Some(slot) = self.last.borrow().as_ref() {
                    slot.set(Some(&focused));
                }
                tracing::debug!(
                    region = self.name,
                    widget = focused.type_().name(),
                    "yield: remembered inner focus"
                );
            }
        }
    }

    pub fn cycle_forward(self: &Rc<Self>) {
        self.yield_focus();
        walk(self.next(), Dir::Forward, &self.root);
    }

    pub fn cycle_backward(self: &Rc<Self>) {
        self.yield_focus();
        walk(self.prev(), Dir::Backward, &self.root);
    }
}

fn walk(mut cur: Option<Rc<RegionNode>>, dir: Dir, origin: &gtk4::Widget) {
    while let Some(r) = cur {
        if &r.root == origin {
            return; // came all the way back — nobody else wants focus
        }
        if r.wants_focus() {
            r.grab();
            return;
        }
        cur = match dir {
            Dir::Forward => r.next(),
            Dir::Backward => r.prev(),
        };
    }
}

pub fn cycle_from_focus(win: &impl IsA<gtk4::Window>, regions: &[Rc<RegionNode>], dir: Dir) {
    let Some(first) = regions.first() else { return };
    let cur_root = owning_region(win);
    let cur = cur_root
        .as_ref()
        .and_then(|root| regions.iter().find(|r| &r.root == root))
        .unwrap_or(first);
    match dir {
        Dir::Forward => cur.cycle_forward(),
        Dir::Backward => cur.cycle_backward(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arrow {
    Up,
    Down,
    Left,
    Right,
}

/// The spatial neighbour of region `from` in direction `dir`, per the on-screen layout:
///
/// ```text
///          [ header / titlebar ]
///   [ sidebar ][ file-view ][ file-view-secondary ][ preview ]
/// ```
///
/// `None` means there is nothing that way. A region that does not want focus
/// (a closed preview, a hidden sidebar or secondary pane) is handled by the
/// caller ([`spatial_move`]): a hidden secondary is passed through, anything
/// else yields to the focused pane. Complements the F6 *ring*: this is
/// geometry, that is order.
#[allow(clippy::match_same_arms)] // one arm per move keeps the table readable against the layout above
pub fn spatial_target(from: &str, dir: Arrow) -> Option<&'static str> {
    use Arrow::{Down, Left, Right, Up};
    Some(match (from, dir) {
        ("sidebar" | "file-view" | "file-view-secondary" | "preview", Up) => "header",
        ("header", Down) => "file-view",
        ("header", Left) => "sidebar",
        ("header", Right) => "preview",
        ("preview", Left) => "file-view-secondary",
        ("file-view-secondary", Left) => "file-view",
        ("file-view", Left) => "sidebar",
        ("sidebar", Right) => "file-view",
        ("file-view", Right) => "file-view-secondary",
        ("file-view-secondary", Right) => "preview",
        _ => return None,
    })
}

/// The region a pane-ward move lands in when its target does not want
/// focus: a hidden secondary is passed through to the next region that way.
fn spatial_landing(
    regions: &[Rc<RegionNode>],
    from: &str,
    dir: Arrow,
) -> Option<(&'static str, bool)> {
    let mut target = spatial_target(from, dir)?;
    let wants = |name: &str| {
        regions
            .iter()
            .find(|r| r.name() == name)
            .is_some_and(|r| r.wants_focus())
    };
    if target == "file-view-secondary" && !wants(target) {
        target = spatial_target(target, dir)?;
    }
    Some((target, wants(target)))
}

pub fn spatial_move(
    win: &impl IsA<gtk4::Window>,
    regions: &[Rc<RegionNode>],
    dir: Arrow,
    focused_pane: &'static str,
) -> bool {
    let Some(cur_root) = owning_region(win) else {
        return false;
    };
    let Some(cur) = regions.iter().find(|r| r.root == cur_root) else {
        return false;
    };
    let from = if cur.name() == "header" && dir == Arrow::Down {
        // Down from the header lands in the focused pane.
        return enter_named(regions, cur, focused_pane);
    } else {
        cur.name()
    };
    if let Some((mut target_name, wants)) = spatial_landing(regions, from, dir) {
        if !wants {
            tracing::debug!(
                from = cur.name(),
                target = target_name,
                "focus: spatial target yields, focused pane instead"
            );
            target_name = focused_pane;
        }
        return enter_named(regions, cur, target_name);
    }
    true
}

fn enter_named(regions: &[Rc<RegionNode>], cur: &Rc<RegionNode>, name: &str) -> bool {
    if let Some(target) = regions.iter().find(|r| r.name() == name) {
        if !Rc::ptr_eq(target, cur) {
            cur.yield_focus();
            target.grab();
        }
    }
    true
}

pub fn contain_modal_focus(root: &impl IsA<gtk4::Widget>) {
    let root = root.as_ref();
    let key = gtk4::EventControllerKey::new();
    key.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let root_weak = root.downgrade();
    key.connect_key_pressed(move |_, keyval, _, mods| {
        use gtk4::gdk;
        let dir = match keyval {
            gdk::Key::Left | gdk::Key::KP_Left => Some(gtk4::DirectionType::Left),
            gdk::Key::Right | gdk::Key::KP_Right => Some(gtk4::DirectionType::Right),
            gdk::Key::Up | gdk::Key::KP_Up => Some(gtk4::DirectionType::Up),
            gdk::Key::Down | gdk::Key::KP_Down => Some(gtk4::DirectionType::Down),
            _ => None,
        };
        if let Some(dir) = dir {
            let Some(root) = root_weak.upgrade() else {
                return gtk4::glib::Propagation::Proceed;
            };
            let in_text = root
                .root()
                .and_then(|r| r.focus())
                .is_some_and(|f| f.is::<gtk4::Editable>());
            if in_text && matches!(dir, gtk4::DirectionType::Left | gtk4::DirectionType::Right) {
                return gtk4::glib::Propagation::Proceed;
            }
            let moved = root.child_focus(dir);
            tracing::debug!(?dir, moved, "focus: arrow kept inside the modal panel");
            return gtk4::glib::Propagation::Stop;
        }
        if !matches!(keyval, gdk::Key::Tab | gdk::Key::ISO_Left_Tab) {
            return gtk4::glib::Propagation::Proceed;
        }
        if mods.intersects(
            gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK,
        ) {
            return gtk4::glib::Propagation::Stop;
        }
        let backward =
            keyval == gdk::Key::ISO_Left_Tab || mods.contains(gdk::ModifierType::SHIFT_MASK);
        if let Some(root) = root_weak.upgrade() {
            step_focus_within(&root, backward);
        }
        gtk4::glib::Propagation::Stop
    });
    root.add_controller(key);
}

pub struct BodyHeaderOps {
    pub in_header: Box<dyn Fn() -> bool>,
    pub header_count: Box<dyn Fn() -> usize>,
    pub focused_header: Box<dyn Fn() -> Option<usize>>,
    pub focus_header: Box<dyn Fn(usize)>,
    pub enter_headers: Box<dyn Fn()>,
    pub sort_header: Box<dyn Fn(usize)>,
    pub return_to_body: Box<dyn Fn()>,
}

pub fn body_header_yield(ops: Rc<BodyHeaderOps>) -> Rc<dyn Fn()> {
    Rc::new(move || {
        if (ops.in_header)() {
            (ops.return_to_body)();
        }
    })
}

pub fn arrow_scroll(arrow: gtk4::gdk::Key) -> gtk4::ScrollType {
    match arrow {
        gtk4::gdk::Key::Up => gtk4::ScrollType::StepUp,
        gtk4::gdk::Key::Down => gtk4::ScrollType::StepDown,
        gtk4::gdk::Key::Left => gtk4::ScrollType::StepLeft,
        _ => gtk4::ScrollType::StepRight,
    }
}

pub fn step_focus_within(root: &gtk4::Widget, backward: bool) {
    let targets = focusable_descendants(root);
    if targets.is_empty() {
        return;
    }
    let focused = root.root().and_then(|r| r.focus());
    let cur = focused
        .as_ref()
        .and_then(|f| targets.iter().position(|t| t == f || f.is_ancestor(t)));
    let n = targets.len();
    // Walk in `dir` starting one step past the current stop, and land on the FIRST
    // target that actually accepts focus. Some collected widgets refuse a grab
    // (a `GtkWindowControls` button, read-only preview content) — landing on one
    // would strand focus and kill the wrap, so skip it and keep going. Trying up to
    // `n` candidates guarantees termination (worst case back to where we started).
    let step = |i: usize| {
        if backward {
            (i + n - 1) % n
        } else {
            (i + 1) % n
        }
    };
    let start = match cur {
        Some(i) => step(i),
        None => {
            if backward {
                n - 1
            } else {
                0
            }
        }
    };
    let mut idx = start;
    for _ in 0..n {
        if targets[idx].grab_focus() {
            break;
        }
        idx = step(idx);
    }
}

/// The rows of `lists` in order, one sequence, each with whether it opens a
/// group: the first row of every list and every row with a header.
fn rows_across(lists: &[gtk4::ListBox]) -> Vec<(gtk4::ListBoxRow, bool)> {
    let mut out = Vec::new();
    for list in lists {
        for (i, row) in list_box_rows(list).into_iter().enumerate() {
            let head = i == 0 || row.header().is_some();
            out.push((row, head));
        }
    }
    out
}

fn focused_row_index(lists: &[gtk4::ListBox], rows: &[(gtk4::ListBoxRow, bool)]) -> Option<usize> {
    let focused = lists.first()?.root().and_then(|r| r.focus())?;
    rows.iter()
        .position(|(r, _)| r.upcast_ref::<gtk4::Widget>() == &focused || focused.is_ancestor(r))
}

/// The group a group step lands on: the first row of the group after (or
/// before) the one holding `current`, wrapping. `heads` are the first rows
/// of the groups, ascending; `None` without groups.
pub(crate) fn group_step(heads: &[usize], current: Option<usize>, backward: bool) -> Option<usize> {
    let n = heads.len();
    if n == 0 {
        return None;
    }
    let part = current
        .and_then(|c| heads.iter().rposition(|&h| h <= c))
        .unwrap_or(0);
    let target = if backward {
        (part + n - 1) % n
    } else {
        (part + 1) % n
    };
    heads.get(target).copied()
}

/// The row a row step lands on among `len` rows, wrapping at the ends.
pub(crate) fn row_step(len: usize, current: usize, down: bool) -> Option<usize> {
    if len == 0 || current >= len {
        return None;
    }
    Some(if down {
        (current + 1) % len
    } else if current == 0 {
        len - 1
    } else {
        current - 1
    })
}

/// Moves focus to the next (or previous) group of rows across `lists`, as
/// one list: the sidebar's places and the shelf's items.
pub fn step_list_partition(lists: &[gtk4::ListBox], backward: bool) {
    let rows = rows_across(lists);
    let heads: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, (_, head))| *head)
        .map(|(i, _)| i)
        .collect();
    let current = focused_row_index(lists, &rows);
    if let Some(target) = group_step(&heads, current, backward) {
        let landed = rows[target].0.grab_focus();
        tracing::debug!(from = ?current, to = target, backward, landed, "focus: group step in the sidebar");
    }
}

/// Moves focus one row down (or up) across `lists`, as one list, wrapping at
/// its ends. With `native`, GTK moves inside one list itself; Drake steps
/// only at a list's edge, into the next list or around.
pub fn step_list_row(lists: &[gtk4::ListBox], down: bool, native: bool) -> bool {
    let rows = rows_across(lists);
    let Some(i) = focused_row_index(lists, &rows) else {
        return false;
    };
    let own = rows[i].0.parent();
    let own_edge = if down {
        rows.get(i + 1).is_none_or(|(r, _)| r.parent() != own)
    } else {
        i == 0 || rows[i - 1].0.parent() != own
    };
    if native && !own_edge {
        return false;
    }
    let Some(target) = row_step(rows.len(), i, down) else {
        return false;
    };
    let landed = rows[target].0.grab_focus();
    tracing::debug!(
        from = i,
        to = target,
        down,
        landed,
        "focus: row step in the sidebar"
    );
    if !landed {
        tracing::warn!(to = target, "focus: a sidebar row refused focus");
    }
    true
}

/// The last row of `list`.
pub fn last_row(list: &gtk4::ListBox) -> Option<gtk4::ListBoxRow> {
    list_box_rows(list).pop()
}

fn list_box_rows(list: &gtk4::ListBox) -> Vec<gtk4::ListBoxRow> {
    let mut rows = Vec::new();
    let mut child = list.first_child();
    while let Some(c) = child {
        child = c.next_sibling();
        if let Ok(r) = c.downcast::<gtk4::ListBoxRow>() {
            rows.push(r);
        }
    }
    rows
}

pub fn focusable_descendants(root: &gtk4::Widget) -> Vec<gtk4::Widget> {
    let mut out = Vec::new();
    collect_focusables(root, &mut out);
    out
}

fn is_composite_view(w: &gtk4::Widget) -> bool {
    w.is::<gtk4::ColumnView>()
        || w.is::<gtk4::ListView>()
        || w.is::<gtk4::GridView>()
        || w.is::<gtk4::ListBox>()
        || w.is::<gtk4::FlowBox>()
}

fn collect_focusables(w: &gtk4::Widget, out: &mut Vec<gtk4::Widget>) {
    let mut child = w.first_child();
    while let Some(c) = child {
        // `GtkWindowControls` hosts the min/max/close buttons — pointer-only chrome that
        // rejects a programmatic focus grab. Never descend into it (its buttons would
        // otherwise join the header's Tab order as dead stops).
        if c.is::<gtk4::WindowControls>() {
            child = c.next_sibling();
            continue;
        }
        let usable = c.is_mapped() && c.is_sensitive();
        if usable && (c.is_focusable() || is_composite_view(&c)) {
            out.push(c.clone());
        } else {
            collect_focusables(&c, out);
        }
        child = c.next_sibling();
    }
}

pub fn enter_first(root: &gtk4::Widget) -> bool {
    focusable_descendants(root)
        .iter()
        .any(gtk4::prelude::WidgetExt::grab_focus)
}

pub fn enter_named_or_first(root: &gtk4::Widget, name: &str) -> bool {
    focusable_descendants(root)
        .iter()
        .find(|w| w.widget_name() == name)
        .is_some_and(gtk4::prelude::WidgetExt::grab_focus)
        || enter_first(root)
}

// A region's own inset box-shadow is overdrawn by opaque children (see
// resources/style.css `#region-ring`), so the flash is a
// passthrough overlay child drawn on TOP of the region's content, faded via an opacity
// animation. Each region owns its ring widget and flashes it directly — no registry.

const RING_HOST_NAME: &str = "region-ring";
const RING_FLASH_CLASS: &str = "region-ring-flash";

pub fn ring_wrap(root: &impl IsA<gtk4::Widget>) -> (gtk4::Overlay, gtk4::Widget) {
    let overlay = gtk4::Overlay::new();
    overlay.set_child(Some(root.as_ref()));
    let ring = new_ring();
    overlay.add_overlay(&ring);
    (overlay, ring)
}

pub fn new_ring() -> gtk4::Widget {
    let ring = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    ring.set_widget_name(RING_HOST_NAME);
    ring.set_can_target(false); // never intercept clicks — visual only
    ring.set_can_focus(false);
    ring.set_hexpand(true);
    ring.set_vexpand(true);
    ring.set_halign(gtk4::Align::Fill);
    ring.set_valign(gtk4::Align::Fill);
    ring.upcast()
}

/// Restarting a CSS animation means toggling the class OFF, then ON in a *separate* style
/// pass — add-then-remove in one tick coalesces to a no-op. So each flash is a clean cycle:
///
/// 1. remove now (in case a prior flash is mid-animation),
/// 2. re-add on the ring's own **frame clock** (per-widget, so a flash on a *different*
///    region can't cancel this one's pending re-add, as a shared idle callback could),
/// 3. remove again once the fade has run, returning the ring to a classless resting state
///    so the *next* flash's off→on toggle restarts the animation; a class left on would
///    replay the animation only once per region.
pub fn flash_region(ring: &gtk4::Widget) {
    ring.remove_css_class(RING_FLASH_CLASS);
    ring.add_tick_callback(|w, _| {
        w.add_css_class(RING_FLASH_CLASS);
        let w = w.clone();
        // Clear after the fade (region-ring-fade, tuning motion.region_ring) so
        // the resting state is clean.
        let after_fade = crate::tuning::motion::REGION_RING + crate::window::ANIMATION_MARGIN;
        gtk4::glib::timeout_add_local_once(after_fade, move || {
            w.remove_css_class(RING_FLASH_CLASS);
        });
        gtk4::glib::ControlFlow::Break
    });
}

/// Moves the window's focus off a widget the moment it leaves the window.
///
/// GTK keeps a removed focus widget as the window's focus until the next
/// frame's after-paint phase (`_gtk_window_unset_focus_and_default`), and a
/// key arriving in that gap is aimed at the detached widget: its propagation
/// chain no longer reaches the window, so no controller sees the key and it
/// is lost. A list row rebound under the focus (`items_changed` on the row)
/// opens that gap for a whole frame.
///
/// The focused widget's `unrealize` is the first sign of removal; its
/// ancestors are still attached then. A high-priority idle, which runs before
/// the next input event is dispatched, hands the focus to the nearest of
/// them still in the window, as GTK would one frame later.
pub fn keep_focus_attached(win: &gtk4::Window) {
    type Watch = Option<(
        gtk4::glib::WeakRef<gtk4::Widget>,
        gtk4::glib::SignalHandlerId,
    )>;
    let watch: Rc<RefCell<Watch>> = Rc::default();
    win.connect_notify_local(Some("focus-widget"), move |win, _| {
        if let Some((old, id)) = watch.borrow_mut().take() {
            if let Some(old) = old.upgrade() {
                old.disconnect(id);
            }
        }
        let Some(focus) = GtkWindowExt::focus(win) else {
            return;
        };
        let weak_win = win.downgrade();
        let id = focus.connect_unrealize(move |widget| {
            let Some(win) = weak_win.upgrade() else {
                return;
            };
            if GtkWindowExt::focus(&win).as_ref() != Some(widget) {
                return;
            }
            let mut ancestors = Vec::new();
            let mut cur = widget.parent();
            while let Some(c) = cur {
                cur = c.parent();
                ancestors.push(c.downgrade());
            }
            let widget = widget.downgrade();
            let win = win.downgrade();
            gtk4::glib::idle_add_local_full(gtk4::glib::Priority::HIGH, move || {
                rehome_detached_focus(&win, &widget, &ancestors);
                gtk4::glib::ControlFlow::Break
            });
        });
        *watch.borrow_mut() = Some((focus.downgrade(), id));
    });
}

fn rehome_detached_focus(
    win: &gtk4::glib::WeakRef<gtk4::Window>,
    widget: &gtk4::glib::WeakRef<gtk4::Widget>,
    ancestors: &[gtk4::glib::WeakRef<gtk4::Widget>],
) {
    let (Some(win), Some(widget)) = (win.upgrade(), widget.upgrade()) else {
        return;
    };
    if GtkWindowExt::focus(&win).as_ref() != Some(&widget) {
        return;
    }
    let in_window = |w: &gtk4::Widget| {
        w.root()
            .is_some_and(|r| r.upcast_ref::<gtk4::Widget>() == win.upcast_ref::<gtk4::Widget>())
    };
    if in_window(&widget) {
        return;
    }
    let landed = ancestors
        .iter()
        .filter_map(gtk4::glib::WeakRef::upgrade)
        .find(|a| in_window(a) && a.is_visible() && a.grab_focus());
    let landed = match landed {
        Some(a) => Some(a),
        None => win
            .child_focus(gtk4::DirectionType::TabForward)
            .then(|| GtkWindowExt::focus(&win))
            .flatten(),
    };
    tracing::debug!(
        removed = widget.type_().name(),
        landed = landed.as_ref().map(|w| w.type_().name()),
        focus = GtkWindowExt::focus(&win).map(|w| w.type_().name()),
        "focus: removed focus widget left the window, focus moved to an attached widget"
    );
    if GtkWindowExt::focus(&win).is_some_and(|f| !in_window(&f)) {
        tracing::warn!(
            removed = widget.type_().name(),
            "focus: the window's focus is still a widget outside the window; keys are lost until GTK moves it"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{group_step, row_step};

    #[test]
    fn row_steps_wrap_at_both_ends_of_the_joined_rows() {
        // Sidebar rows 0..=4, shelf rows 5..=6, as one sequence.
        assert_eq!(
            row_step(7, 4, true),
            Some(5),
            "last place → first shelf item"
        );
        assert_eq!(
            row_step(7, 5, false),
            Some(4),
            "first shelf item → last place"
        );
        assert_eq!(
            row_step(7, 6, true),
            Some(0),
            "last shelf item wraps to the top"
        );
        assert_eq!(
            row_step(7, 0, false),
            Some(6),
            "top wraps to the last shelf item"
        );
        assert_eq!(row_step(0, 0, true), None);
        assert_eq!(row_step(3, 3, true), None, "a position outside the rows");
    }

    #[test]
    fn group_steps_take_the_shelf_as_one_more_group() {
        // Favourites from 0, places from 2, the shelf from 5.
        let heads = [0, 2, 5];
        assert_eq!(group_step(&heads, Some(3), false), Some(5));
        assert_eq!(group_step(&heads, Some(6), false), Some(0));
        assert_eq!(group_step(&heads, Some(5), true), Some(2));
        assert_eq!(group_step(&heads, Some(0), true), Some(5));
        assert_eq!(
            group_step(&heads, None, false),
            Some(2),
            "no focus counts as the first group"
        );
        assert_eq!(group_step(&[], Some(1), false), None);
    }
}
