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
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

pub struct Tab {
    pub id: TabId,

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
}

impl Tab {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            id: TabId::next(),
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
        })
    }

    /// Stops everything the tab still has running: its pending listing, its
    /// model's loads, its watchers and their debounces. Late results then find
    /// a retired generation and change nothing.
    pub fn retire(&self) {
        let fresh = crate::SCHEDULER.next_id();
        crate::SCHEDULER.cancel(self.nav_generation.replace(fresh));
        self.dir_model.retire();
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
        }
    }
}

/// One pane: its tabs in strip order and the one it shows.
pub struct Pane {
    tabs: RefCell<Vec<Rc<Tab>>>,
    /// Always one of `tabs`: the active tab is read without an index, so the
    /// read cannot fail.
    active: RefCell<Rc<Tab>>,
}

impl Pane {
    pub fn new(first: Rc<Tab>) -> Rc<Self> {
        Rc::new(Self {
            tabs: RefCell::new(vec![Rc::clone(&first)]),
            active: RefCell::new(first),
        })
    }

    pub fn active(&self) -> Rc<Tab> {
        Rc::clone(&self.active.borrow())
    }

    pub fn tabs(&self) -> Vec<Rc<Tab>> {
        self.tabs.borrow().clone()
    }
}

/// The window's panes. A window has exactly one pane until it can be split;
/// that pane is the focused one.
pub struct Panes {
    left: Rc<Pane>,
}

impl Panes {
    pub fn new(left: Rc<Pane>) -> Self {
        Self { left }
    }

    pub fn focused(&self) -> Rc<Pane> {
        Rc::clone(&self.left)
    }

    /// Every tab of the window, each pane in strip order.
    pub fn all_tabs(&self) -> Vec<Rc<Tab>> {
        self.left.tabs()
    }
}

impl Default for Panes {
    fn default() -> Self {
        Self::new(Pane::new(Tab::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::{Pane, Panes, Tab};
    use std::rc::Rc;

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
        let pane = Pane::new(Rc::clone(&tab));
        assert!(Rc::ptr_eq(&pane.active(), &tab));
        assert_eq!(pane.tabs().len(), 1);
    }

    #[test]
    fn a_single_pane_window_focuses_its_only_pane() {
        let panes = Panes::default();
        assert!(Rc::ptr_eq(&panes.focused(), &panes.left));
        assert_eq!(panes.all_tabs().len(), 1);
    }
}
