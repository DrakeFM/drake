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
use std::rc::Rc;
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
}

impl Pane {
    pub fn new(first: Rc<Tab>) -> Rc<Self> {
        Rc::new(Self {
            tabs: RefCell::new(vec![Rc::clone(&first)]),
            active: RefCell::new(first),
            notebook: RefCell::new(None),
            strip_probe: RefCell::new(None),
            strip_rest: RefCell::new(None),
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

    /// Makes `tab` the shown tab; false when it is not one of this pane's.
    pub fn set_active(&self, tab: &Rc<Tab>) -> bool {
        if self.index_of(tab).is_none() {
            return false;
        }
        self.active.replace(Rc::clone(tab));
        true
    }

    /// Inserts `tab` at `index`, clamped to the end; returns where it went.
    pub fn insert(&self, index: usize, tab: Rc<Tab>) -> usize {
        let mut tabs = self.tabs.borrow_mut();
        let at = index.min(tabs.len());
        tabs.insert(at, tab);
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
        true
    }
}

/// A closed tab on the window's stack: its id, the state a reopen rebuilds
/// it from, the pane it came from and where it stood there. The tab itself,
/// its widgets and its listing are gone.
pub struct ClosedTab {
    pub id: TabId,
    pub state: super::tabs::TabState,
    pub pane: std::rc::Weak<Pane>,
    pub index: usize,
}

/// The window's panes. A window has only its primary pane until it can be
/// split; that pane is the focused one.
pub struct Panes {
    primary: Rc<Pane>,
}

impl Panes {
    pub fn new(primary: Rc<Pane>) -> Self {
        Self { primary }
    }

    pub fn focused(&self) -> Rc<Pane> {
        Rc::clone(&self.primary)
    }

    /// Every pane of the window, left to right.
    pub fn all(&self) -> Vec<Rc<Pane>> {
        vec![Rc::clone(&self.primary)]
    }

    /// Every tab of the window, each pane in strip order.
    pub fn all_tabs(&self) -> Vec<Rc<Tab>> {
        self.primary.tabs()
    }

    /// The open tab with this id, if any.
    pub fn find(&self, id: TabId) -> Option<Rc<Tab>> {
        self.all().iter().find_map(|p| p.find(id))
    }

    /// The pane that holds `tab`.
    pub fn pane_of(&self, tab: &Tab) -> Option<Rc<Pane>> {
        self.all().into_iter().find(|p| p.index_of(tab).is_some())
    }

    /// Whether `pane` is still one of the window's panes.
    pub fn holds(&self, pane: &Rc<Pane>) -> bool {
        self.all().iter().any(|p| Rc::ptr_eq(p, pane))
    }
}

impl Default for Panes {
    fn default() -> Self {
        Self::new(Pane::new(Tab::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::{active_after_removal, Pane, Panes, Tab};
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
        let pane = Pane::new(Rc::clone(&tabs[0]));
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
        assert_eq!(tab.home.get(), super::PaneRole::Primary);
        let pane = Pane::new(Rc::clone(&tab));
        assert!(Rc::ptr_eq(&pane.active(), &tab));
        assert_eq!(pane.tabs().len(), 1);
    }

    #[test]
    fn a_single_pane_window_focuses_its_only_pane() {
        let panes = Panes::default();
        assert!(Rc::ptr_eq(&panes.focused(), &panes.primary));
        assert_eq!(panes.all_tabs().len(), 1);
    }
}
