//! The window's panes and their tabs.
//!
//! A window holds its panes; each pane holds an ordered list of tabs and
//! shows exactly one of them. A tab owns everything about one file list: its
//! location and history, its model chain and views, cursor, marks, view
//! settings, search and preview pin. Undo, the shelf and running file
//! operations belong to the window and never route through a tab.

use gtk4::glib;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use super::imp::RestoreState;
use super::views::{DetailView, ThumbnailView, ViewKind};
use crate::model::DirModel;

/// A tab's identity: unique for the life of the process, never given to
/// another tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TabId(u64);

impl TabId {
    /// The id as the core and the wire carry it.
    pub fn raw(self) -> u64 {
        self.0
    }

    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Which pane a tab belongs to: the primary pane on the left, always shown,
/// or the optional secondary pane on the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneRole {
    Primary,
    Secondary,
}

pub struct Tab {
    pub id: TabId,
    /// The pane the tab belongs to.
    pub home: Cell<PaneRole>,
    /// False from the moment the tab is closed until it is reopened: a late
    /// result bound to a closed tab changes nothing.
    pub open: Cell<bool>,
    /// The tab comes back from a stored layout: its first navigation opens
    /// the nearest existing parent of a folder that is gone.
    pub restoring: Cell<bool>,
    /// The restored tab was in flat view: it comes back once its first
    /// folder is listed, as a navigation ends flat view.
    pub restore_flat: Cell<bool>,
    /// The notebook page that shows this tab, and its label in the strip.
    pub page: RefCell<Option<gtk4::Widget>>,
    pub strip_label: RefCell<Option<gtk4::Label>>,
    pub strip_entry: RefCell<Option<gtk4::Widget>>,
    /// The cursor, marks and scroll a duplicate or a reopened tab starts with.
    pub seed: RefCell<Option<super::tabs::TabSeed>>,
    /// The scroll position to restore once the seeded listing has landed.
    pub pending_scroll: Cell<Option<f64>>,

    pub nav_history: RefCell<Vec<PathBuf>>,
    pub nav_pos: Cell<usize>,
    pub nav_generation: Cell<crate::core::effect::EffectId>,
    pub nav_epoch: Cell<u64>,
    pub hover_probe_gen: Cell<crate::core::effect::EffectId>,
    pub folder_memory_gen: Cell<crate::core::effect::EffectId>,
    pub zoxide_entered: RefCell<Option<PathBuf>>,
    pub nav_focus_intent: Cell<bool>,
    pub delete_focus_intent: Cell<bool>,

    pub dir_model: DirModel,
    pub dir_filter: RefCell<Option<gtk4::CustomFilter>>,
    pub sort_model: RefCell<Option<crate::model::sorted::SortedModel>>,
    pub selection: RefCell<Option<gtk4::MultiSelection>>,
    pub file_scroll: RefCell<Option<gtk4::ScrolledWindow>>,
    pub detail_view: RefCell<Option<DetailView>>,
    pub thumbnail_view: RefCell<Option<ThumbnailView>>,
    pub header_ops: RefCell<Option<Rc<super::focus::BodyHeaderOps>>>,

    pub current_view: Cell<ViewKind>,
    pub flat_view: Cell<bool>,
    pub show_hidden: Cell<bool>,
    pub dot_entries: Cell<u32>,
    pub thumb_cell_size: Cell<u32>,
    pub applying_sort: Cell<bool>,

    pub sel_anchor: RefCell<Option<PathBuf>>,
    pub cursor_placed: Cell<bool>,
    pub cursor_gen: Cell<u64>,
    pub marks_gen: Cell<u64>,
    pub bulk: RefCell<Option<super::bulk::Bulk>>,
    pub header_return: RefCell<Option<PathBuf>>,
    pub type_ahead_buf: RefCell<String>,
    pub type_ahead_reset: RefCell<Option<glib::SourceId>>,

    pub search: RefCell<super::search::SearchState>,
    pub recursive: RefCell<super::recursive::RecursiveState>,
    pub recursive_keep_cursor: Cell<bool>,
    pub recursive_marks_quiet: Cell<bool>,
    pub search_keep_cursor: Cell<bool>,
    pub line_steps: RefCell<Vec<super::search::LineStep>>,
    pub line_nav: RefCell<Option<super::search::LineNav>>,

    pub pinned_preview: RefCell<Option<PathBuf>>,

    pub pending_select_restore: RefCell<Option<RestoreState>>,
    pub refresh_pending: Cell<bool>,
    pub refresh_after_load: Cell<Option<u64>>,
    pub focus_by_fallout: Cell<bool>,
    pub fold_had_view_focus: Cell<bool>,
    pub pending_reveal: RefCell<Option<(PathBuf, PathBuf, u64)>>,
    pub pending_rename: RefCell<
        Option<(
            PathBuf,
            super::views::SelectMode,
            glib::WeakRef<gtk4::Widget>,
        )>,
    >,
    pub pending_rename_focus: RefCell<Option<(PathBuf, u8, std::time::Instant, u64)>>,
    pub renamed_marks: RefCell<Vec<(PathBuf, PathBuf, std::time::Instant)>>,
    pub resort_timer: RefCell<Option<glib::SourceId>>,
    pub resort_pending: Cell<bool>,
    pub tier_resort_armed: Cell<bool>,

    pub file_monitor: RefCell<Option<gtk4::gio::FileMonitor>>,
    pub watch_debounce: RefCell<Option<glib::SourceId>>,
    #[cfg(feature = "git")]
    pub git_monitor: RefCell<Option<gtk4::gio::FileMonitor>>,
    #[cfg(feature = "git")]
    pub git_watch_debounce: RefCell<Option<glib::SourceId>>,
    #[cfg(feature = "git")]
    pub git_dir_effect: Cell<crate::core::effect::EffectId>,
    #[cfg(feature = "git")]
    pub git_symbols_effect: Cell<crate::core::effect::EffectId>,
}

impl Tab {
    pub fn new() -> Rc<Self> {
        Self::with_id(TabId::next())
    }

    /// A tab that takes over `id`: a reopened tab keeps the id it had.
    pub fn with_id(id: TabId) -> Rc<Self> {
        Rc::new(Self {
            id,
            home: Cell::new(PaneRole::Primary),
            open: Cell::new(true),
            restoring: Cell::new(false),
            restore_flat: Cell::new(false),
            page: RefCell::new(None),
            strip_label: RefCell::new(None),
            strip_entry: RefCell::new(None),
            seed: RefCell::new(None),
            pending_scroll: Cell::new(None),
            nav_history: RefCell::new(Vec::new()),
            nav_pos: Cell::new(0),
            nav_generation: Cell::new(crate::core::effect::EffectId(0)),
            nav_epoch: Cell::new(0),
            hover_probe_gen: Cell::new(crate::core::effect::EffectId(0)),
            folder_memory_gen: Cell::new(crate::core::effect::EffectId(0)),
            zoxide_entered: RefCell::new(None),
            nav_focus_intent: Cell::new(false),
            delete_focus_intent: Cell::new(false),
            dir_model: DirModel::default(),
            dir_filter: RefCell::new(None),
            sort_model: RefCell::new(None),
            selection: RefCell::new(None),
            file_scroll: RefCell::new(None),
            detail_view: RefCell::new(None),
            thumbnail_view: RefCell::new(None),
            header_ops: RefCell::new(None),
            current_view: Cell::new(ViewKind::Detail),
            flat_view: Cell::new(false),
            show_hidden: Cell::new(false),
            dot_entries: Cell::new(0),
            thumb_cell_size: Cell::new(crate::config::get().thumbnails.cell_px),
            applying_sort: Cell::new(false),
            sel_anchor: RefCell::new(None),
            cursor_placed: Cell::new(false),
            cursor_gen: Cell::new(0),
            marks_gen: Cell::new(0),
            bulk: RefCell::new(None),
            header_return: RefCell::new(None),
            type_ahead_buf: RefCell::new(String::new()),
            type_ahead_reset: RefCell::new(None),
            search: RefCell::default(),
            recursive: RefCell::default(),
            recursive_keep_cursor: Cell::new(false),
            recursive_marks_quiet: Cell::new(false),
            search_keep_cursor: Cell::new(false),
            line_steps: RefCell::new(Vec::new()),
            line_nav: RefCell::new(None),
            pinned_preview: RefCell::new(None),
            pending_select_restore: RefCell::new(None),
            refresh_pending: Cell::new(false),
            refresh_after_load: Cell::new(None),
            focus_by_fallout: Cell::new(false),
            fold_had_view_focus: Cell::new(false),
            pending_reveal: RefCell::new(None),
            pending_rename: RefCell::new(None),
            pending_rename_focus: RefCell::new(None),
            renamed_marks: RefCell::new(Vec::new()),
            resort_timer: RefCell::new(None),
            resort_pending: Cell::new(false),
            tier_resort_armed: Cell::new(false),
            file_monitor: RefCell::new(None),
            watch_debounce: RefCell::new(None),
            #[cfg(feature = "git")]
            git_monitor: RefCell::new(None),
            #[cfg(feature = "git")]
            git_watch_debounce: RefCell::new(None),
            #[cfg(feature = "git")]
            git_dir_effect: Cell::new(crate::core::effect::EffectId(0)),
            #[cfg(feature = "git")]
            git_symbols_effect: Cell::new(crate::core::effect::EffectId(0)),
        })
    }

    /// Stops everything the tab still has running: its pending listing, its
    /// model's loads, its watchers and their debounces. Late results then find
    /// a retired generation and change nothing.
    pub fn retire(&self) {
        self.open.set(false);
        let fresh = crate::SCHEDULER.next_id();
        crate::SCHEDULER.cancel(self.nav_generation.replace(fresh));
        self.dir_model.retire();
        crate::model::stat_entry::forget_list(self.dir_model.owner());
        if let Some(id) = self.watch_debounce.borrow_mut().take() {
            id.remove();
        }
        if let Some(m) = self.file_monitor.borrow_mut().take() {
            m.cancel();
        }
        #[cfg(feature = "git")]
        {
            if let Some(id) = self.git_watch_debounce.borrow_mut().take() {
                id.remove();
            }
            if let Some(m) = self.git_monitor.borrow_mut().take() {
                m.cancel();
            }
            for effect in [&self.git_dir_effect, &self.git_symbols_effect] {
                crate::SCHEDULER.cancel(effect.replace(crate::core::effect::EffectId(0)));
            }
        }
        for timer in [&self.resort_timer, &self.type_ahead_reset] {
            if let Some(id) = timer.borrow_mut().take() {
                id.remove();
            }
        }
        crate::SCHEDULER.cancel(
            self.folder_memory_gen
                .replace(crate::core::effect::EffectId(0)),
        );
    }
}

/// Where the active tab lands when tab `removed` leaves a strip of `len`
/// tabs whose active tab is `active`: the index, in the strip without the
/// removed tab, of the tab to show. The tab to the right of a leaving active
/// tab is shown, or the tab to its left when it was the last; a leaving
/// background tab keeps the active tab. `None` when no tab is left.
pub(crate) fn active_after_removal(len: usize, removed: usize, active: usize) -> Option<usize> {
    let left = len.checked_sub(1)?;
    if left == 0 || removed >= len || active >= len {
        return None;
    }
    Some(match removed.cmp(&active) {
        std::cmp::Ordering::Equal => removed.min(left - 1),
        std::cmp::Ordering::Less => active - 1,
        std::cmp::Ordering::Greater => active,
    })
}

/// How wide each tab is and how wide the strip's empty end is, for a strip
/// of `width` px holding `count` tabs behind a + button of `plus` px: the
/// tabs share the width equally up to `max` px each, and the end takes the
/// rest.
pub(crate) fn strip_layout(width: i32, count: i32, plus: i32, max: i32) -> (i32, i32) {
    let room = width.saturating_sub(plus).max(0);
    let Some(share) = room.checked_div(count.max(1)) else {
        return (0, room);
    };
    let tab = share.min(max);
    (tab, room.saturating_sub(tab.saturating_mul(count.max(1))))
}

/// One pane: its tabs in strip order and the one it shows.
pub struct Pane {
    /// Which of the window's panes this is.
    pub role: PaneRole,
    tabs: RefCell<Vec<Rc<Tab>>>,
    /// Always one of `tabs`: the active tab is read without an index, so the
    /// read cannot fail.
    active: RefCell<Rc<Tab>>,
    /// The pane's strip and pages.
    pub notebook: RefCell<Option<gtk4::Notebook>>,
    /// The notebook's width, for sizing the tabs.
    pub strip_probe: RefCell<Option<super::width_probe::WidthProbe>>,
    /// The empty end of the strip, which takes what the capped tabs leave.
    pub strip_rest: RefCell<Option<gtk4::Widget>>,
    /// Whether focus was in this pane's file list when its strip began a
    /// switch.
    pub switch_from_list: Cell<bool>,
}

impl Pane {
    pub fn new(first: Rc<Tab>, role: PaneRole) -> Rc<Self> {
        Rc::new(Self {
            role,
            tabs: RefCell::new(vec![Rc::clone(&first)]),
            active: RefCell::new(first),
            notebook: RefCell::new(None),
            strip_probe: RefCell::new(None),
            strip_rest: RefCell::new(None),
            switch_from_list: Cell::new(false),
        })
    }

    pub fn active(&self) -> Rc<Tab> {
        Rc::clone(&self.active.borrow())
    }

    pub fn tabs(&self) -> Vec<Rc<Tab>> {
        self.tabs.borrow().clone()
    }

    pub fn len(&self) -> usize {
        self.tabs.borrow().len()
    }

    pub fn index_of(&self, tab: &Tab) -> Option<usize> {
        self.tabs
            .borrow()
            .iter()
            .position(|t| std::ptr::eq(Rc::as_ptr(t), tab))
    }

    pub fn active_index(&self) -> usize {
        self.index_of(&self.active.borrow()).unwrap_or(0)
    }

    pub fn tab_at(&self, index: usize) -> Option<Rc<Tab>> {
        self.tabs.borrow().get(index).cloned()
    }

    pub fn find(&self, id: TabId) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.id == id).cloned()
    }

    /// The ids of the tabs in strip order, for the debug log.
    pub fn tab_ids(&self) -> Vec<u64> {
        self.tabs.borrow().iter().map(|t| t.id.raw()).collect()
    }

    /// Makes `tab` the shown tab; false when it is not one of this pane's.
    pub fn set_active(&self, tab: &Rc<Tab>) -> bool {
        if self.index_of(tab).is_none() {
            return false;
        }
        self.active.replace(Rc::clone(tab));
        tracing::debug!(pane = ?self.role, tab = tab.id.raw(), index = self.active_index(), tabs = ?self.tab_ids(), "pane model: active tab set");
        true
    }

    /// Inserts `tab` at `index`, clamped to the end; returns where it went.
    pub fn insert(&self, index: usize, tab: Rc<Tab>) -> usize {
        let mut tabs = self.tabs.borrow_mut();
        let at = index.min(tabs.len());
        let id = tab.id.raw();
        tabs.insert(at, tab);
        drop(tabs);
        tracing::debug!(pane = ?self.role, tab = id, index = at, active = self.active.borrow().id.raw(), tabs = ?self.tab_ids(), "pane model: tab inserted");
        at
    }

    /// Inserts `tab` right of the active tab; returns where it went.
    pub fn insert_after_active(&self, tab: Rc<Tab>) -> usize {
        let at = self.active_index() + 1;
        self.insert(at, tab)
    }

    /// Takes `tab` out of the strip and shows the neighbour the removal
    /// rule names. Returns the index the tab had, or `None` when it is not
    /// this pane's or is its only tab: a pane never runs empty.
    pub fn remove(&self, tab: &Rc<Tab>) -> Option<usize> {
        let index = self.index_of(tab)?;
        let next = active_after_removal(self.len(), index, self.active_index())?;
        let mut tabs = self.tabs.borrow_mut();
        tabs.remove(index);
        let shown = Rc::clone(tabs.get(next)?);
        drop(tabs);
        self.active.replace(shown);
        tracing::debug!(pane = ?self.role, tab = tab.id.raw(), index, active = self.active.borrow().id.raw(), tabs = ?self.tab_ids(), "pane model: tab removed");
        Some(index)
    }

    /// Moves `tab` to `index` in the strip (a drag reorder).
    pub fn reorder(&self, tab: &Rc<Tab>, index: usize) -> bool {
        let Some(from) = self.index_of(tab) else {
            return false;
        };
        let mut tabs = self.tabs.borrow_mut();
        let moved = tabs.remove(from);
        let at = index.min(tabs.len());
        tabs.insert(at, moved);
        drop(tabs);
        tracing::debug!(pane = ?self.role, tab = tab.id.raw(), from, index = at, tabs = ?self.tab_ids(), "pane model: tab reordered");
        true
    }
}

/// Whether a pane of `len` tabs shows its strip: from its second tab on,
/// or always with `always`; while split (`other` is the other pane's tab
/// count) also when the other pane has two tabs or more, so both panes show
/// a strip or neither does.
pub(crate) fn strip_shown(len: usize, other: Option<usize>, always: bool) -> bool {
    always || len > 1 || other.is_some_and(|o| o > 1)
}

/// A closed tab on the window's stack: its id, the state a reopen rebuilds
/// it from, its home pane, and the pane it stood in and where. The tab
/// itself, its widgets and its listing are gone.
pub struct ClosedTab {
    pub id: TabId,
    pub state: super::tabs::TabState,
    pub home: PaneRole,
    pub from: PaneRole,
    pub index: usize,
}

/// Where a tab moved by [`Panes::move_tab`] or a drag goes in its new pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Right of the target pane's active tab (keys and the context menu).
    AfterActive,
    /// At this strip position (a drop on the strip).
    At(usize),
    /// At the end (a drop on the pane's file list).
    End,
}

/// The window's panes: the primary pane, always there, and the secondary
/// pane while the window is split. One of them is the focused pane.
pub struct Panes {
    primary: Rc<Pane>,
    secondary: Option<Rc<Pane>>,
    focused: PaneRole,
    /// The tab the secondary showed when it was hidden and the primary's
    /// active tab then, so showing it again restores the same split.
    restore: Option<(Weak<Tab>, Weak<Tab>)>,
}

impl Panes {
    pub fn new(primary: Rc<Pane>) -> Self {
        Self {
            primary,
            secondary: None,
            focused: PaneRole::Primary,
            restore: None,
        }
    }

    /// The focused pane; always one of the shown panes.
    pub fn focused(&self) -> Rc<Pane> {
        match (self.focused, &self.secondary) {
            (PaneRole::Secondary, Some(secondary)) => Rc::clone(secondary),
            _ => Rc::clone(&self.primary),
        }
    }

    pub fn focused_role(&self) -> PaneRole {
        self.focused().role
    }

    /// Makes the pane of `role` the focused pane; false when that pane is
    /// not shown or is focused already.
    pub fn set_focused(&mut self, role: PaneRole) -> bool {
        if self.get(role).is_none() || self.focused_role() == role {
            return false;
        }
        self.focused = role;
        true
    }

    pub fn primary(&self) -> Rc<Pane> {
        Rc::clone(&self.primary)
    }

    pub fn secondary(&self) -> Option<Rc<Pane>> {
        self.secondary.clone()
    }

    /// The shown pane of `role`.
    pub fn get(&self, role: PaneRole) -> Option<Rc<Pane>> {
        match role {
            PaneRole::Primary => Some(self.primary()),
            PaneRole::Secondary => self.secondary(),
        }
    }

    pub fn is_split(&self) -> bool {
        self.secondary.is_some()
    }

    /// Every shown pane of the window, left to right.
    pub fn all(&self) -> Vec<Rc<Pane>> {
        std::iter::once(self.primary())
            .chain(self.secondary())
            .collect()
    }

    /// Every tab of the window, each pane in strip order.
    pub fn all_tabs(&self) -> Vec<Rc<Tab>> {
        self.all().iter().flat_map(|p| p.tabs()).collect()
    }

    /// The open tab with this id, if any.
    pub fn find(&self, id: TabId) -> Option<Rc<Tab>> {
        self.all().iter().find_map(|p| p.find(id))
    }

    /// The pane that holds `tab`.
    pub fn pane_of(&self, tab: &Tab) -> Option<Rc<Pane>> {
        self.all().into_iter().find(|p| p.index_of(tab).is_some())
    }

    /// Whether `tab` is the shown tab of a shown pane.
    pub fn is_visible(&self, tab: &Rc<Tab>) -> bool {
        self.all().iter().any(|p| Rc::ptr_eq(&p.active(), tab))
    }

    /// Whether showing the secondary by `Ctrl+P` takes the primary's active
    /// tab along: no tab waits to return to the secondary and the primary
    /// keeps a tab.
    pub fn split_moves_active(&self) -> bool {
        self.secondary.is_none() && self.returning().is_empty() && self.primary.len() > 1
    }

    /// Whether moving the focused pane's active tab to `to` merges the
    /// panes instead: the primary's only tab moving right while split.
    pub fn merges_on_move_right(&self, to: PaneRole) -> bool {
        to == PaneRole::Secondary
            && self.secondary.is_some()
            && self.focused == PaneRole::Primary
            && self.primary.len() == 1
    }

    /// The primary's tabs whose home is the secondary, in their order.
    pub fn returning(&self) -> Vec<Rc<Tab>> {
        self.primary
            .tabs()
            .into_iter()
            .filter(|t| t.home.get() == PaneRole::Secondary)
            .collect()
    }

    /// Makes the primary the home of every tab it holds when none of them
    /// has the primary as home: tabs that came in from the secondary stay
    /// in the primary for good once it has no tab of its own, so `Ctrl+P`
    /// afterwards splits as it would on any single pane. Nothing changes
    /// while the window is split or while the primary keeps a tab of its
    /// own. Returns the ids of the tabs whose home changed.
    pub fn adopt_when_primary_has_none(&self) -> Vec<u64> {
        if self.secondary.is_some()
            || self
                .primary
                .tabs()
                .iter()
                .any(|t| t.home.get() == PaneRole::Primary)
        {
            return Vec::new();
        }
        let adopted: Vec<u64> = self
            .primary
            .tabs()
            .iter()
            .map(|t| {
                t.home.set(PaneRole::Primary);
                t.id.raw()
            })
            .collect();
        tracing::debug!(
            ?adopted,
            "pane model: the primary has no tab of its own left, its tabs take it as their home"
        );
        adopted
    }

    /// Hides the secondary: its tabs are appended behind the primary's, in
    /// their order, keeping their home. When `keep_shown` (focus was in the
    /// secondary) the tab it showed becomes the primary's active tab. The
    /// primary becomes the focused pane. Returns the moved tabs; `None` when
    /// the window is not split.
    pub fn hide_secondary(&mut self, keep_shown: bool) -> Option<Vec<Rc<Tab>>> {
        let secondary = self.secondary.take()?;
        let moved = secondary.tabs();
        let shown = secondary.active();
        let primary_before = self.primary.active();
        for tab in &moved {
            self.primary.insert(usize::MAX, Rc::clone(tab));
        }
        if keep_shown {
            self.primary.set_active(&shown);
        }
        self.restore = Some((Rc::downgrade(&shown), Rc::downgrade(&primary_before)));
        self.focused = PaneRole::Primary;
        tracing::debug!(
            keep_shown,
            moved = ?moved.iter().map(|t| t.id.raw()).collect::<Vec<_>>(),
            primary = ?self.primary.tab_ids(),
            active = self.primary.active().id.raw(),
            "pane model: secondary hidden, its tabs keep their home"
        );
        Some(moved)
    }

    /// Shows the secondary: the primary's tabs whose home is the secondary
    /// go back to it, in their order; `moving` (a tab of the primary) goes
    /// along, right of the secondary's active tab, makes the secondary its
    /// home and becomes active. With neither, the secondary opens with
    /// `fresh()`. Nothing changes, and `None` comes back, when the primary
    /// would be left empty. The secondary becomes the focused pane.
    pub fn show_secondary(
        &mut self,
        moving: Option<&Rc<Tab>>,
        fresh: impl FnOnce() -> Rc<Tab>,
    ) -> Option<Rc<Pane>> {
        if let Some(secondary) = self.secondary() {
            return Some(secondary);
        }
        let moving = moving.filter(|t| self.primary.index_of(t).is_some());
        let returning: Vec<Rc<Tab>> = self
            .returning()
            .into_iter()
            .filter(|t| moving.is_none_or(|m| !Rc::ptr_eq(t, m)))
            .collect();
        let leaving = returning.len() + usize::from(moving.is_some());
        if leaving >= self.primary.len() {
            return None;
        }
        let (shown_then, primary_then) = self
            .restore
            .take()
            .map_or_default(|(s, p)| (s.upgrade(), p.upgrade()));
        let active_before = self.primary.active();
        for tab in returning.iter().chain(moving) {
            self.primary.remove(tab);
        }
        let active_left = self.primary.index_of(&active_before).is_none();
        if let Some(before) = primary_then.filter(|t| active_left && self.primary.set_active(t)) {
            tracing::trace!(tab = before.id.raw(), "panes: primary shows its tab again");
        }
        let first = match (returning.first(), moving) {
            (Some(first), _) => Rc::clone(first),
            (None, Some(moving)) => Rc::clone(moving),
            (None, None) => {
                let tab = fresh();
                tab.home.set(PaneRole::Secondary);
                tab
            }
        };
        let secondary = Pane::new(first, PaneRole::Secondary);
        for tab in returning.iter().skip(1) {
            secondary.insert(usize::MAX, Rc::clone(tab));
        }
        if let Some(shown) = shown_then.filter(|t| returning.iter().any(|r| Rc::ptr_eq(r, t))) {
            secondary.set_active(&shown);
        }
        if let Some(moving) = moving {
            if !returning.is_empty() {
                secondary.insert_after_active(Rc::clone(moving));
            }
            moving.home.set(PaneRole::Secondary);
            secondary.set_active(moving);
        }
        self.secondary = Some(Rc::clone(&secondary));
        self.focused = PaneRole::Secondary;
        tracing::debug!(
            returning = ?returning.iter().map(|t| t.id.raw()).collect::<Vec<_>>(),
            moving = moving.map(|t| t.id.raw()),
            secondary = ?secondary.tab_ids(),
            active = secondary.active().id.raw(),
            primary = ?self.primary.tab_ids(),
            "pane model: secondary shown"
        );
        Some(secondary)
    }

    /// Moves `tab` into the pane of `to` at `place`: that pane becomes its
    /// home and the focused pane, and it becomes that pane's active tab. The
    /// source pane shows a neighbour by the removal rule; the secondary's
    /// last tab moving away hides it; a move towards a hidden secondary shows
    /// it first. The primary's only tab does not move. False when nothing
    /// moved.
    pub fn move_tab(&mut self, tab: &Rc<Tab>, to: PaneRole, place: Place) -> bool {
        let Some(from) = self.pane_of(tab) else {
            return false;
        };
        if from.role == to {
            return false;
        }
        let target = match to {
            PaneRole::Secondary if self.secondary.is_none() => {
                return self.show_secondary(Some(tab), || Rc::clone(tab)).is_some();
            }
            PaneRole::Secondary => self.secondary(),
            PaneRole::Primary => Some(self.primary()),
        };
        let Some(target) = target else {
            return false;
        };
        if from.len() == 1 {
            if from.role == PaneRole::Primary {
                return false;
            }
            self.secondary = None;
            self.restore = None;
        } else if from.remove(tab).is_none() {
            return false;
        }
        match place {
            Place::AfterActive => target.insert_after_active(Rc::clone(tab)),
            Place::At(index) => target.insert(index, Rc::clone(tab)),
            Place::End => target.insert(usize::MAX, Rc::clone(tab)),
        };
        target.set_active(tab);
        tab.home.set(to);
        self.focused = to;
        tracing::debug!(
            tab = tab.id.raw(),
            from = ?from.role,
            to = ?to,
            ?place,
            home = ?tab.home.get(),
            target_tabs = ?target.tab_ids(),
            source_tabs = ?from.tab_ids(),
            source_active = from.active().id.raw(),
            secondary = self.secondary.is_some(),
            "pane model: tab moved"
        );
        true
    }
}

impl Panes {
    /// Drops the secondary whose only tab is closing: the primary becomes
    /// the focused pane.
    pub fn drop_secondary(&mut self) -> Option<Rc<Pane>> {
        let secondary = self.secondary.take()?;
        self.restore = None;
        self.focused = PaneRole::Primary;
        Some(secondary)
    }
}

impl Default for Panes {
    fn default() -> Self {
        Self::new(Pane::new(Tab::new(), PaneRole::Primary))
    }
}

#[cfg(test)]
mod tests {
    use super::{active_after_removal, Pane, PaneRole, Panes, Place, Tab};
    use std::rc::Rc;

    #[test]
    fn tabs_share_the_strip_up_to_their_cap() {
        use super::strip_layout;
        assert_eq!(strip_layout(1000, 3, 32, 180), (180, 1000 - 32 - 540));
        assert_eq!(strip_layout(332, 3, 32, 180), (100, 0));
        assert_eq!(strip_layout(332, 0, 32, 180), (180, 300 - 180));
        assert_eq!(strip_layout(10, 3, 32, 180), (0, 0));
    }

    #[test]
    fn a_leaving_active_tab_hands_over_to_its_right_neighbour() {
        assert_eq!(active_after_removal(3, 1, 1), Some(1));
        assert_eq!(active_after_removal(3, 0, 0), Some(0));
    }

    #[test]
    fn a_leaving_last_active_tab_hands_over_to_its_left_neighbour() {
        assert_eq!(active_after_removal(3, 2, 2), Some(1));
        assert_eq!(active_after_removal(2, 1, 1), Some(0));
    }

    #[test]
    fn a_leaving_background_tab_keeps_the_active_tab() {
        assert_eq!(active_after_removal(4, 0, 2), Some(1));
        assert_eq!(active_after_removal(4, 3, 2), Some(2));
    }

    #[test]
    fn the_only_tab_cannot_leave_and_bad_indices_change_nothing() {
        assert_eq!(active_after_removal(1, 0, 0), None);
        assert_eq!(active_after_removal(0, 0, 0), None);
        assert_eq!(active_after_removal(3, 3, 0), None);
        assert_eq!(active_after_removal(3, 0, 5), None);
    }

    fn pane_of(n: usize) -> (Rc<Pane>, Vec<Rc<Tab>>) {
        let tabs: Vec<_> = (0..n).map(|_| Tab::new()).collect();
        let pane = Pane::new(Rc::clone(&tabs[0]), PaneRole::Primary);
        for t in &tabs[1..] {
            pane.insert(usize::MAX, Rc::clone(t));
        }
        (pane, tabs)
    }

    #[test]
    fn new_tabs_open_right_of_the_active_tab() {
        let (pane, tabs) = pane_of(3);
        assert!(pane.set_active(&tabs[1]));
        let fresh = Tab::new();
        assert_eq!(pane.insert_after_active(Rc::clone(&fresh)), 2);
        assert_eq!(pane.index_of(&fresh), Some(2));
        assert_eq!(pane.index_of(&tabs[2]), Some(3));
    }

    #[test]
    fn removing_follows_the_neighbour_rule_and_never_empties_a_pane() {
        let (pane, tabs) = pane_of(3);
        assert!(pane.set_active(&tabs[2]));
        assert_eq!(pane.remove(&tabs[2]), Some(2));
        assert!(Rc::ptr_eq(&pane.active(), &tabs[1]));
        assert_eq!(pane.remove(&tabs[0]), Some(0));
        assert!(Rc::ptr_eq(&pane.active(), &tabs[1]));
        assert_eq!(pane.remove(&tabs[1]), None);
        assert_eq!(pane.len(), 1);
    }

    #[test]
    fn a_reopened_tab_goes_back_to_its_place_or_the_end() {
        let (pane, _) = pane_of(2);
        assert_eq!(pane.insert(1, Tab::new()), 1);
        assert_eq!(pane.insert(9, Tab::new()), 4 - 1);
    }

    #[test]
    fn reordering_moves_one_tab() {
        let (pane, tabs) = pane_of(3);
        assert!(pane.reorder(&tabs[0], 2));
        assert_eq!(pane.index_of(&tabs[0]), Some(2));
        assert_eq!(pane.index_of(&tabs[1]), Some(0));
        assert!(!pane.reorder(&Tab::new(), 0));
    }

    #[test]
    fn a_foreign_tab_is_not_made_active() {
        let (pane, _) = pane_of(2);
        assert!(!pane.set_active(&Tab::new()));
    }

    #[test]
    fn tab_ids_are_never_reused() {
        let a = Tab::new();
        let b = Tab::new();
        assert_ne!(a.id, b.id);
        let a_id = a.id;
        drop(a);
        assert_ne!(Tab::new().id, a_id);
    }

    #[test]
    fn a_new_pane_shows_its_only_tab() {
        let tab = Tab::new();
        assert_eq!(tab.home.get(), PaneRole::Primary);
        let pane = Pane::new(Rc::clone(&tab), PaneRole::Primary);
        assert!(Rc::ptr_eq(&pane.active(), &tab));
        assert_eq!(pane.tabs().len(), 1);
    }

    #[test]
    fn a_single_pane_window_focuses_its_only_pane() {
        let panes = Panes::default();
        assert!(Rc::ptr_eq(&panes.focused(), &panes.primary));
        assert_eq!(panes.all_tabs().len(), 1);
    }

    /// A window whose primary holds `n` tabs, the first active.
    fn window_of(n: usize) -> (Panes, Vec<Rc<Tab>>) {
        let (pane, tabs) = pane_of(n);
        (Panes::new(pane), tabs)
    }

    fn ids(tabs: &[Rc<Tab>]) -> Vec<u64> {
        tabs.iter().map(|t| t.id.raw()).collect()
    }

    fn secondary_tabs(panes: &Panes) -> Vec<Rc<Tab>> {
        panes.secondary().map_or_default(|p| p.tabs())
    }

    #[test]
    fn splitting_without_secondary_tabs_opens_a_fresh_focused_secondary() {
        let (mut panes, tabs) = window_of(2);
        let fresh = Tab::new();
        let shown = panes.show_secondary(None, || Rc::clone(&fresh));
        assert!(shown.is_some_and(|p| Rc::ptr_eq(&p.active(), &fresh)));
        assert_eq!(fresh.home.get(), PaneRole::Secondary);
        assert_eq!(panes.focused_role(), PaneRole::Secondary);
        assert_eq!(ids(&panes.primary().tabs()), ids(&tabs));
    }

    #[test]
    fn unsplitting_appends_the_secondary_tabs_keeping_their_home() {
        let (mut panes, tabs) = window_of(2);
        let a = Tab::new();
        panes.show_secondary(None, || Rc::clone(&a));
        let b = Tab::new();
        panes
            .secondary()
            .map(|p| p.insert(usize::MAX, Rc::clone(&b)));
        let moved = panes.hide_secondary(false).unwrap_or_default();
        assert_eq!(ids(&moved), ids(&[Rc::clone(&a), Rc::clone(&b)]));
        assert!(!panes.is_split());
        assert_eq!(
            ids(&panes.primary().tabs()),
            ids(&[
                Rc::clone(&tabs[0]),
                Rc::clone(&tabs[1]),
                Rc::clone(&a),
                Rc::clone(&b)
            ])
        );
        assert_eq!(a.home.get(), PaneRole::Secondary);
        assert!(
            Rc::ptr_eq(&panes.primary().active(), &tabs[0]),
            "focus was not in the secondary: the primary's active tab stays"
        );
        assert_eq!(panes.focused_role(), PaneRole::Primary);
    }

    #[test]
    fn unsplitting_from_the_secondary_shows_its_tab_in_the_primary() {
        let (mut panes, _) = window_of(1);
        let a = Tab::new();
        panes.show_secondary(None, || Rc::clone(&a));
        panes.hide_secondary(true);
        assert!(Rc::ptr_eq(&panes.primary().active(), &a));
    }

    #[test]
    fn splitting_again_restores_the_same_split() {
        let (mut panes, tabs) = window_of(2);
        panes.primary().set_active(&tabs[1]);
        let a = Tab::new();
        panes.show_secondary(None, || Rc::clone(&a));
        let b = Tab::new();
        b.home.set(PaneRole::Secondary);
        panes
            .secondary()
            .map(|p| p.insert(usize::MAX, Rc::clone(&b)));
        panes.secondary().map(|p| p.set_active(&b));
        panes.hide_secondary(true);
        assert!(Rc::ptr_eq(&panes.primary().active(), &b));
        let again = panes.show_secondary(None, Tab::new);
        assert!(again.is_some());
        assert_eq!(
            ids(&secondary_tabs(&panes)),
            ids(&[Rc::clone(&a), Rc::clone(&b)])
        );
        assert!(panes
            .secondary()
            .is_some_and(|p| Rc::ptr_eq(&p.active(), &b)));
        assert!(
            Rc::ptr_eq(&panes.primary().active(), &tabs[1]),
            "the primary shows what it showed before the unsplit"
        );
    }

    #[test]
    fn both_panes_show_a_strip_or_neither_does() {
        use super::strip_shown;
        assert!(!strip_shown(1, None, false), "one tab, unsplit: no strip");
        assert!(strip_shown(2, None, false));
        assert!(strip_shown(1, None, true), "always_show_strip");
        assert!(!strip_shown(1, Some(1), false), "two one-tab panes: none");
        assert!(strip_shown(1, Some(2), false), "next to a strip: one too");
        assert!(strip_shown(3, Some(1), false));
    }

    #[test]
    fn the_primarys_only_tab_moving_right_merges_the_panes() {
        let (mut panes, tabs) = window_of(1);
        assert!(
            !panes.merges_on_move_right(PaneRole::Secondary),
            "not split"
        );
        let a = Tab::new();
        panes.show_secondary(None, || Rc::clone(&a));
        panes.set_focused(PaneRole::Primary);
        assert!(panes.merges_on_move_right(PaneRole::Secondary));
        assert!(!panes.merges_on_move_right(PaneRole::Primary));
        let b = Tab::new();
        panes.primary().insert(usize::MAX, Rc::clone(&b));
        assert!(
            !panes.merges_on_move_right(PaneRole::Secondary),
            "a tab to spare moves"
        );
        panes.primary().remove(&b);
        panes.hide_secondary(false);
        assert_eq!(
            ids(&panes.primary().tabs()),
            ids(&[Rc::clone(&tabs[0]), Rc::clone(&a)])
        );
        assert!(Rc::ptr_eq(&panes.primary().active(), &tabs[0]));
    }

    #[test]
    fn ctrl_p_takes_the_active_tab_along_only_with_tabs_to_spare_and_none_waiting() {
        let (panes, _) = window_of(1);
        assert!(!panes.split_moves_active(), "a single tab stays");
        let (mut panes, tabs) = window_of(2);
        assert!(panes.split_moves_active());
        tabs[1].home.set(PaneRole::Secondary);
        assert!(
            !panes.split_moves_active(),
            "waiting tabs come back instead"
        );
        tabs[1].home.set(PaneRole::Primary);
        panes.primary().set_active(&tabs[1]);
        assert!(panes.move_tab(&tabs[1], PaneRole::Secondary, Place::AfterActive));
        assert!(!panes.split_moves_active(), "already split");
        assert!(Rc::ptr_eq(&panes.primary().active(), &tabs[0]));
        assert_eq!(ids(&secondary_tabs(&panes)), ids(&[Rc::clone(&tabs[1])]));
        assert_eq!(panes.focused_role(), PaneRole::Secondary);
    }

    #[test]
    fn a_primary_without_a_tab_of_its_own_adopts_the_tabs_that_moved_in() {
        let (mut panes, tabs) = window_of(1);
        let a = Tab::new();
        panes.show_secondary(None, || Rc::clone(&a));
        let b = Tab::new();
        b.home.set(PaneRole::Secondary);
        panes
            .secondary()
            .map(|p| p.insert(usize::MAX, Rc::clone(&b)));
        assert!(
            panes.adopt_when_primary_has_none().is_empty(),
            "nothing changes while split"
        );
        panes.hide_secondary(false);
        assert!(
            panes.adopt_when_primary_has_none().is_empty(),
            "the primary still has a tab of its own"
        );
        assert_eq!(a.home.get(), PaneRole::Secondary);
        panes.primary().remove(&tabs[0]);
        assert_eq!(
            panes.adopt_when_primary_has_none(),
            vec![a.id.raw(), b.id.raw()]
        );
        assert_eq!(
            (a.home.get(), b.home.get()),
            (PaneRole::Primary, PaneRole::Primary)
        );
        assert!(
            panes.split_moves_active(),
            "Ctrl+P takes the active tab along again"
        );
        assert!(panes.move_tab(
            &panes.primary().active(),
            PaneRole::Secondary,
            Place::AfterActive
        ));
        assert_eq!(ids(&secondary_tabs(&panes)), ids(&[Rc::clone(&a)]));
        assert_eq!(ids(&panes.primary().tabs()), ids(&[Rc::clone(&b)]));
    }

    #[test]
    fn splitting_stays_refused_when_the_primary_would_run_empty() {
        let (mut panes, tabs) = window_of(1);
        tabs[0].home.set(PaneRole::Secondary);
        assert!(panes.show_secondary(None, Tab::new).is_none());
        assert!(!panes.is_split());
        assert_eq!(panes.primary().len(), 1);
    }

    #[test]
    fn moving_right_from_a_single_pane_brings_the_home_tabs_back_too() {
        let (mut panes, tabs) = window_of(3);
        tabs[2].home.set(PaneRole::Secondary);
        panes.primary().set_active(&tabs[0]);
        assert!(panes.move_tab(&tabs[0], PaneRole::Secondary, Place::AfterActive));
        assert_eq!(
            ids(&secondary_tabs(&panes)),
            ids(&[Rc::clone(&tabs[2]), Rc::clone(&tabs[0])])
        );
        assert!(panes
            .secondary()
            .is_some_and(|p| Rc::ptr_eq(&p.active(), &tabs[0])));
        assert_eq!(tabs[0].home.get(), PaneRole::Secondary);
        assert_eq!(ids(&panes.primary().tabs()), ids(&[Rc::clone(&tabs[1])]));
        assert_eq!(panes.focused_role(), PaneRole::Secondary);
    }

    #[test]
    fn the_primary_only_tab_does_not_move() {
        let (mut panes, tabs) = window_of(1);
        assert!(!panes.move_tab(&tabs[0], PaneRole::Secondary, Place::AfterActive));
        assert!(!panes.is_split());
        let (mut panes, tabs) = window_of(2);
        panes.show_secondary(None, Tab::new);
        panes.primary().remove(&tabs[1]);
        assert!(!panes.move_tab(&tabs[0], PaneRole::Secondary, Place::AfterActive));
    }

    #[test]
    fn a_move_lands_right_of_the_active_tab_and_takes_focus() {
        let (mut panes, tabs) = window_of(3);
        let a = Tab::new();
        panes.show_secondary(None, || Rc::clone(&a));
        let b = Tab::new();
        panes
            .secondary()
            .map(|p| p.insert(usize::MAX, Rc::clone(&b)));
        panes.set_focused(PaneRole::Primary);
        panes.primary().set_active(&tabs[1]);
        assert!(panes.move_tab(&tabs[1], PaneRole::Secondary, Place::AfterActive));
        assert_eq!(
            ids(&secondary_tabs(&panes)),
            ids(&[Rc::clone(&a), Rc::clone(&tabs[1]), Rc::clone(&b)])
        );
        assert!(
            Rc::ptr_eq(&panes.primary().active(), &tabs[2]),
            "the source shows the right neighbour"
        );
        assert_eq!(panes.focused_role(), PaneRole::Secondary);
        assert!(panes.move_tab(&b, PaneRole::Primary, Place::End));
        assert_eq!(panes.primary().index_of(&b), Some(2));
        assert_eq!(b.home.get(), PaneRole::Primary);
        assert!(panes.move_tab(&a, PaneRole::Primary, Place::At(0)));
        assert_eq!(panes.primary().index_of(&a), Some(0));
    }

    #[test]
    fn moving_the_secondary_last_tab_away_hides_it() {
        let (mut panes, _) = window_of(1);
        let a = Tab::new();
        panes.show_secondary(None, || Rc::clone(&a));
        assert!(panes.move_tab(&a, PaneRole::Primary, Place::AfterActive));
        assert!(!panes.is_split());
        assert_eq!(panes.focused_role(), PaneRole::Primary);
        assert!(Rc::ptr_eq(&panes.primary().active(), &a));
    }

    #[test]
    fn a_move_within_one_pane_changes_nothing() {
        let (mut panes, tabs) = window_of(2);
        assert!(!panes.move_tab(&tabs[0], PaneRole::Primary, Place::End));
        assert_eq!(ids(&panes.primary().tabs()), ids(&tabs));
    }

    #[test]
    fn the_focused_pane_is_always_a_shown_pane() {
        let (mut panes, _) = window_of(1);
        assert!(!panes.set_focused(PaneRole::Secondary));
        panes.show_secondary(None, Tab::new);
        assert_eq!(panes.focused_role(), PaneRole::Secondary);
        assert!(panes.set_focused(PaneRole::Primary));
        panes.set_focused(PaneRole::Secondary);
        panes.hide_secondary(false);
        assert_eq!(panes.focused_role(), PaneRole::Primary);
        assert_eq!(panes.all().len(), 1);
    }
}
