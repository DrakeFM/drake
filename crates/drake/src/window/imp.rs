use gtk4::glib;
use gtk4::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use crate::core::window_core::WindowCore;

#[derive(Clone, Default)]
#[allow(clippy::struct_excessive_bools)] // independent facts captured at one moment, read once by the restore
pub struct RestoreState {
    pub dir: PathBuf,
    pub generation: u64,
    pub selection: Vec<PathBuf>,
    pub select_all: bool,
    pub focus_path: Option<PathBuf>,
    pub focus_index: u32,
    pub landing_after: Option<PathBuf>,
    pub landing_before: Option<PathBuf>,
    pub had_view_focus: bool,
    pub focus_region: glib::WeakRef<gtk4::Widget>,
    pub intent: bool,
    pub cursor_gen: u64,
    pub marks_gen: u64,
    pub marks_exact: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MarksPlan {
    Leave,
    All,
    Exact,
    Add,
}

impl RestoreState {
    pub fn marks_plan(&self, marks_gen_now: u64) -> MarksPlan {
        if self.marks_gen != marks_gen_now {
            MarksPlan::Leave
        } else if self.select_all {
            MarksPlan::All
        } else if self.intent || self.marks_exact {
            MarksPlan::Exact
        } else if self.selection.is_empty() {
            MarksPlan::Leave
        } else {
            MarksPlan::Add
        }
    }
}

#[cfg(test)]
mod marks_plan_tests {
    use super::{MarksPlan, RestoreState};
    use std::path::PathBuf;

    fn state(marks_gen: u64) -> RestoreState {
        RestoreState {
            marks_gen,
            ..Default::default()
        }
    }

    #[test]
    fn a_user_mark_change_after_the_snapshot_leaves_the_marks() {
        let intent = RestoreState {
            intent: true,
            selection: vec![PathBuf::from("/a/r.txt")],
            ..state(3)
        };
        let all = RestoreState {
            select_all: true,
            ..state(3)
        };
        let plain = RestoreState {
            selection: vec![PathBuf::from("/a/x")],
            ..state(3)
        };
        for s in [intent, all, plain] {
            assert_eq!(s.marks_plan(4), MarksPlan::Leave);
        }
    }

    #[test]
    fn current_marks_restore_as_captured() {
        let intent = RestoreState {
            intent: true,
            selection: vec![PathBuf::from("/a/r.txt")],
            ..state(3)
        };
        assert_eq!(intent.marks_plan(3), MarksPlan::Exact);
        assert_eq!(
            RestoreState {
                select_all: true,
                ..state(3)
            }
            .marks_plan(3),
            MarksPlan::All
        );
        let plain = RestoreState {
            selection: vec![PathBuf::from("/a/x")],
            ..state(3)
        };
        assert_eq!(plain.marks_plan(3), MarksPlan::Add);
        assert_eq!(state(3).marks_plan(3), MarksPlan::Leave);
    }

    #[test]
    fn recaptured_marks_replace_exactly_even_when_empty() {
        let recaptured = RestoreState {
            marks_exact: true,
            ..state(5)
        };
        assert_eq!(recaptured.marks_plan(5), MarksPlan::Exact);
    }
}

pub struct DrakeWindow {
    pub window_id: Cell<u32>,
    pub panes: RefCell<super::pane::Panes>,
    /// The tabs code is running for, innermost last: a handler or a late
    /// result bound to one tab acts on that tab even while another is shown.
    pub acting: RefCell<Vec<Rc<super::pane::Tab>>>,
    pub closed_tabs: RefCell<Vec<super::pane::ClosedTab>>,
    /// The two panes side by side, each pane's region root (its border,
    /// ring and binding scope), and the box the secondary's strip and pages
    /// sit in while the window is split.
    pub pane_split: RefCell<Option<gtk4::Paned>>,
    pub primary_root: RefCell<Option<gtk4::Overlay>>,
    pub secondary_root: RefCell<Option<gtk4::Overlay>>,
    pub secondary_slot: RefCell<Option<gtk4::Box>>,
    /// True while the panes are rearranged: the notebooks' own signals then
    /// change nothing, the rearrangement settles every pane itself.
    pub reshaping: Cell<bool>,
    /// The primary's share of the two panes' width, as the user last set it
    /// by dragging the divider between them.
    pub split_ratio: Cell<f64>,
    /// Whether a press on the panes' own divider holds it.
    pub pane_divider_held: Cell<bool>,
    /// The secondary is hidden for lack of space and comes back with room.
    pub secondary_folded: Cell<bool>,
    /// The preview is hidden for lack of space beside two panes and comes
    /// back with room.
    pub preview_folded: Cell<bool>,
    /// The row's width at the last folding decision: a change says the
    /// window, not the preview, made the panes narrower.
    pub fold_row_width: Cell<i32>,
    #[cfg(feature = "test-hooks")]
    pub folds: RefCell<Vec<&'static str>>,
    /// The pending decision on folding or unfolding the secondary, taken
    /// once the widths have stopped moving.
    pub fold_settle: RefCell<Option<gtk4::TickCallbackId>>,
    /// Whether `split_ratio` comes from the user's drag rather than the
    /// default half.
    pub split_ratio_by_user: Cell<bool>,
    /// Why the pane divider's next position change happens, for the log.
    pub pane_divider_cause: Cell<&'static str>,
    /// The divider position last warned about as off its ratio.
    pub pane_divider_warned: Cell<i32>,
    /// The sidebar decision a split or unsplit waits on until the file
    /// view's width and need have settled.
    pub split_sidebar_settle: RefCell<Option<gtk4::TickCallbackId>>,

    pub core: RefCell<Option<Rc<RefCell<WindowCore>>>>,

    pub back_btn: RefCell<Option<gtk4::Button>>,
    pub forward_btn: RefCell<Option<gtk4::Button>>,
    pub up_btn: RefCell<Option<gtk4::Button>>,
    pub view_btn: RefCell<Option<gtk4::Button>>,
    pub flat_btn: RefCell<Option<gtk4::Button>>,
    pub split_btn: RefCell<Option<gtk4::Button>>,
    pub preview_btn: RefCell<Option<gtk4::Button>>,
    pub preview_paned: RefCell<Option<gtk4::Paned>>,
    pub preview_panel: RefCell<Option<super::preview::PreviewPanel>>,
    pub sidebar: RefCell<Option<super::sidebar::Sidebar>>,
    pub sidebar_scroll: RefCell<Option<gtk4::ScrolledWindow>>,
    pub regions: RefCell<Vec<Rc<super::focus::RegionNode>>>,
    pub sidebar_paned: RefCell<Option<gtk4::Paned>>,
    pub popup_layer: RefCell<Option<gtk4::Overlay>>,
    pub popup_depth: Cell<u32>,
    pub theater_opened_preview: Cell<bool>,
    pub open_with_menu: RefCell<Option<gtk4::gio::Menu>>,
    pub path_bar: RefCell<Option<super::path_bar::PathBar>>,

    pub status_bar: RefCell<Option<gtk4::Label>>,
    pub mode_indicator: RefCell<Option<gtk4::Label>>,
    pub command_line: RefCell<Option<super::command_line::CommandLine>>,
    #[cfg(feature = "git")]
    pub git_label: RefCell<Option<gtk4::Label>>,
    pub bottom_bar: RefCell<Option<gtk4::Box>>,
    pub jobs_overlay: RefCell<Option<gtk4::Box>>,
    pub job_rows: RefCell<std::collections::HashMap<uuid::Uuid, super::jobs_bar::JobRow>>,
    pub job_grace: RefCell<std::collections::HashMap<uuid::Uuid, gtk4::glib::SourceId>>,
    pub jobs_pulse: RefCell<Option<gtk4::glib::SourceId>>,
    pub effect_rows: RefCell<
        std::collections::HashMap<crate::core::effect::EffectKind, super::jobs_bar::JobRow>,
    >,
    pub effect_inflight: RefCell<
        std::collections::HashMap<
            crate::core::effect::EffectKind,
            std::collections::HashSet<crate::core::effect::EffectId>,
        >,
    >,
    pub effect_grace:
        RefCell<std::collections::HashMap<crate::core::effect::EffectKind, gtk4::glib::SourceId>>,
    pub force_close: Cell<bool>,
    pub close_prompt_open: Cell<bool>,
    /// A close with jobs waits for its plan (draked's hello).
    pub close_planning: Cell<bool>,
    /// `close_window` requests waiting for that plan to close the window or ask.
    pub close_replies: RefCell<Vec<tokio::sync::oneshot::Sender<crate::core::CommandResult>>>,
    pub outside_commit_watcher: RefCell<Option<gtk4::GestureClick>>,
    pub last_was_perm_delete: Cell<bool>,
    /// The pending undo, waiting for an operation younger than the job-row
    /// grace, and the source of its unique ids.
    pub(crate) undo_wait: RefCell<Option<crate::window::undo_wait::UndoWait>>,
    pub undo_wait_ids: Cell<u64>,
    pub cut_paste_jobs: RefCell<std::collections::HashSet<uuid::Uuid>>,
    pub shelf: RefCell<Option<crate::window::shelf::Shelf>>,
    pub shelf_split: RefCell<Option<gtk4::Paned>>,
    pub shelf_split_applying: Cell<bool>,
    pub shelf_split_total: Cell<i32>,
    pub shelf_height_debounce: RefCell<Option<glib::SourceId>>,
    pub shelf_monitor: RefCell<Option<gio::FileMonitor>>,
    pub trash_jobs: RefCell<std::collections::HashMap<uuid::Uuid, super::trash_end::TrashStart>>,
    pub trash_remark: RefCell<Option<super::trash_end::Remark>>,
    pub new_item_jobs: RefCell<
        std::collections::HashMap<
            uuid::Uuid,
            (
                std::path::PathBuf,
                super::NewItemFollowUp,
                super::tabs::TabRef,
            ),
        >,
    >,
    pub last_preview_path: RefCell<Option<PathBuf>>,
    pub preview_monitor: RefCell<Option<gtk4::gio::FileMonitor>>,
    pub preview_refresh_debounce: RefCell<Option<glib::SourceId>>,
    #[cfg(feature = "git")]
    pub git_label_effect: Cell<crate::core::effect::EffectId>,
    pub key_state: RefCell<crate::core::binding::KeyState>,
    pub(super) named_action_reply: RefCell<Option<super::key_router::NamedActionReply>>,
    pub bubble_stash: Cell<Option<(u32, crate::core::binding::Hit)>>,
    pub binding_scopes: RefCell<Vec<(glib::WeakRef<gtk4::Widget>, crate::core::binding::ScopeId)>>,
    #[cfg(feature = "test-hooks")]
    pub key_presses_seen: RefCell<std::collections::BTreeMap<String, u64>>,
    #[cfg(feature = "test-hooks")]
    pub actions_run: RefCell<std::collections::BTreeMap<&'static str, u64>>,
    #[cfg(feature = "test-hooks")]
    pub last_file_op: RefCell<Option<serde_json::Value>>,
    pub closed: Cell<bool>,
    pub daemon_sock: RefCell<Option<PathBuf>>,
    pub(crate) socket_control: RefCell<Option<super::WindowSocketControl>>,
    pub status_registration: Cell<Option<crate::log::StatusRegistration>>,
    #[cfg(feature = "test-hooks")]
    pub disposed: Cell<bool>,
    pub preview_width_debounce: RefCell<Option<glib::SourceId>>,
    /// The preview divider's position when the pending debounce was armed.
    pub preview_rest_anchor: Cell<i32>,
    pub preview_paned_total: Cell<i32>,
    pub preview_width_applying: Cell<bool>,
    pub sidebar_hidden: Cell<bool>,
    pub sidebar_hidden_for_theater: Cell<bool>,
    pub sidebar_width: Cell<i32>,
    pub sidebar_slide: RefCell<Option<gtk4::TickCallbackId>>,
    pub sidebar_dragging: Cell<bool>,
    pub preview_divider_held: Cell<bool>,
    pub sidebar_drag_limit: Cell<i32>,
    pub sidebar_slide_ready: Cell<bool>,
    pub sidebar_settle: RefCell<Option<gtk4::TickCallbackId>>,
    pub sidebar_fitted: Cell<bool>,
    pub file_view_probe: RefCell<Option<super::width_probe::WidthProbe>>,
    pub menu_targets: RefCell<Option<Vec<std::path::PathBuf>>>,
    pub menu_row: RefCell<Option<std::path::PathBuf>>,
    /// The latest "Edit link…" request: a target read for an older one is stale.
    pub link_edit_gen: Cell<u64>,
    pub status_msg_gen: Cell<u64>,
    pub status_active: Cell<bool>,
    pub status_hovered: Cell<bool>,
    pub status_expired: Cell<bool>,
    pub status_action: RefCell<Option<gtk4::Button>>,
    pub status_action_handler: RefCell<Option<glib::SignalHandlerId>>,
}

impl Default for DrakeWindow {
    fn default() -> Self {
        Self {
            window_id: Cell::new(0),
            panes: RefCell::default(),
            acting: RefCell::new(Vec::new()),
            closed_tabs: RefCell::new(Vec::new()),
            pane_split: RefCell::new(None),
            primary_root: RefCell::new(None),
            secondary_root: RefCell::new(None),
            secondary_slot: RefCell::new(None),
            reshaping: Cell::new(false),
            split_ratio: Cell::new(0.5),
            pane_divider_held: Cell::new(false),
            secondary_folded: Cell::new(false),
            preview_folded: Cell::new(false),
            fold_row_width: Cell::new(0),
            #[cfg(feature = "test-hooks")]
            folds: RefCell::new(Vec::new()),
            fold_settle: RefCell::new(None),
            split_ratio_by_user: Cell::new(false),
            pane_divider_cause: Cell::new("layout"),
            pane_divider_warned: Cell::new(-1),
            split_sidebar_settle: RefCell::new(None),
            core: RefCell::new(None),

            back_btn: RefCell::new(None),
            forward_btn: RefCell::new(None),
            up_btn: RefCell::new(None),
            view_btn: RefCell::new(None),
            flat_btn: RefCell::new(None),
            split_btn: RefCell::new(None),
            preview_btn: RefCell::new(None),
            preview_paned: RefCell::new(None),
            preview_panel: RefCell::new(None),
            sidebar: RefCell::new(None),
            sidebar_scroll: RefCell::new(None),
            regions: RefCell::new(Vec::new()),
            sidebar_paned: RefCell::new(None),
            popup_layer: RefCell::new(None),
            popup_depth: Cell::new(0),
            theater_opened_preview: Cell::new(false),
            open_with_menu: RefCell::new(None),
            path_bar: RefCell::new(None),

            status_bar: RefCell::new(None),
            mode_indicator: RefCell::new(None),
            command_line: RefCell::new(None),
            #[cfg(feature = "git")]
            git_label: RefCell::new(None),
            bottom_bar: RefCell::new(None),
            jobs_overlay: RefCell::new(None),
            job_rows: RefCell::new(std::collections::HashMap::new()),
            job_grace: RefCell::new(std::collections::HashMap::new()),
            jobs_pulse: RefCell::new(None),
            effect_rows: RefCell::new(std::collections::HashMap::new()),
            effect_inflight: RefCell::new(std::collections::HashMap::new()),
            effect_grace: RefCell::new(std::collections::HashMap::new()),
            force_close: Cell::new(false),
            close_prompt_open: Cell::new(false),
            close_planning: Cell::new(false),
            close_replies: RefCell::new(Vec::new()),
            outside_commit_watcher: RefCell::new(None),
            last_was_perm_delete: Cell::new(false),
            undo_wait: RefCell::new(None),
            undo_wait_ids: Cell::new(0),
            cut_paste_jobs: RefCell::new(std::collections::HashSet::new()),
            shelf: RefCell::new(None),
            shelf_split: RefCell::new(None),
            shelf_split_applying: Cell::new(false),
            shelf_split_total: Cell::new(0),
            shelf_height_debounce: RefCell::new(None),
            shelf_monitor: RefCell::new(None),
            trash_jobs: RefCell::new(std::collections::HashMap::new()),
            trash_remark: RefCell::new(None),
            new_item_jobs: RefCell::new(std::collections::HashMap::new()),
            last_preview_path: RefCell::new(None),
            preview_monitor: RefCell::new(None),
            preview_refresh_debounce: RefCell::new(None),
            #[cfg(feature = "git")]
            git_label_effect: Cell::new(crate::core::effect::EffectId(0)),
            key_state: RefCell::new(crate::core::binding::KeyState::default()),
            named_action_reply: RefCell::new(None),
            bubble_stash: Cell::new(None),
            binding_scopes: RefCell::new(Vec::new()),
            #[cfg(feature = "test-hooks")]
            key_presses_seen: RefCell::new(std::collections::BTreeMap::new()),
            #[cfg(feature = "test-hooks")]
            last_file_op: RefCell::new(None),
            closed: Cell::new(false),
            daemon_sock: RefCell::new(None),
            status_registration: Cell::new(None),
            socket_control: RefCell::new(None),
            #[cfg(feature = "test-hooks")]
            disposed: Cell::new(false),
            #[cfg(feature = "test-hooks")]
            actions_run: RefCell::new(std::collections::BTreeMap::new()),
            preview_width_debounce: RefCell::new(None),
            preview_rest_anchor: Cell::new(0),
            preview_paned_total: Cell::new(0),
            preview_width_applying: Cell::new(false),
            sidebar_hidden: Cell::new(false),
            sidebar_hidden_for_theater: Cell::new(false),
            sidebar_width: Cell::new(0),
            sidebar_slide: RefCell::new(None),
            sidebar_dragging: Cell::new(false),
            preview_divider_held: Cell::new(false),
            sidebar_drag_limit: Cell::new(0),
            sidebar_slide_ready: Cell::new(false),
            sidebar_settle: RefCell::new(None),
            sidebar_fitted: Cell::new(false),
            file_view_probe: RefCell::new(None),
            menu_targets: RefCell::new(None),
            menu_row: RefCell::new(None),
            link_edit_gen: Cell::new(0),
            status_msg_gen: Cell::new(0),
            status_active: Cell::new(false),
            status_hovered: Cell::new(false),
            status_expired: Cell::new(false),
            status_action: RefCell::new(None),
            status_action_handler: RefCell::new(None),
        }
    }
}

impl DrakeWindow {
    /// The focused pane: the one the window's shared parts work for.
    pub fn pane(&self) -> Rc<super::pane::Pane> {
        self.panes.borrow().focused()
    }

    /// The tab code acts on: the tab a bound handler or late result runs
    /// for, else the focused pane's active tab.
    pub fn tab(&self) -> Rc<super::pane::Tab> {
        if let Some(tab) = self.acting.borrow().last() {
            return Rc::clone(tab);
        }
        self.pane().active()
    }

    /// The focused pane's active tab, whatever tab code acts on.
    pub fn shown_tab(&self) -> Rc<super::pane::Tab> {
        self.pane().active()
    }

    /// Whether the tab code acts on is the one the window's shared parts
    /// (header, preview, status, search line) work for: the focused pane's
    /// active tab.
    pub fn acting_drives_window(&self) -> bool {
        Rc::ptr_eq(&self.tab(), &self.shown_tab())
    }

    /// Whether the tab code acts on is on screen, the active tab of either
    /// pane: it may take focus and fit its columns.
    pub fn acting_is_visible(&self) -> bool {
        self.panes.borrow().is_visible(&self.tab())
    }
}

#[glib::object_subclass]
impl ObjectSubclass for DrakeWindow {
    const NAME: &'static str = "DrakeWindow";
    type Type = super::DrakeWindow;
    type ParentType = gtk4::ApplicationWindow;
}

impl ObjectImpl for DrakeWindow {
    fn constructed(&self) {
        self.parent_constructed();
        #[cfg(feature = "test-hooks")]
        super::lifecycle::constructed(&self.obj());
    }

    fn dispose(&self) {
        self.obj().teardown();
        #[cfg(feature = "test-hooks")]
        if !self.disposed.replace(true) {
            super::lifecycle::disposed();
        }
    }
}
impl WidgetImpl for DrakeWindow {}
impl WindowImpl for DrakeWindow {}
impl ApplicationWindowImpl for DrakeWindow {}
