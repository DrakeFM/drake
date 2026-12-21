use gtk4::glib;
use gtk4::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use super::views::{DetailView, ThumbnailView, ViewKind};
use crate::core::window_core::WindowCore;
use crate::model::DirModel;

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

    pub nav_history: RefCell<Vec<PathBuf>>,
    pub nav_pos: Cell<usize>,
    pub nav_generation: Cell<crate::core::effect::EffectId>,

    pub hover_probe_gen: Cell<crate::core::effect::EffectId>,

    pub folder_memory_gen: Cell<crate::core::effect::EffectId>,

    pub core: RefCell<Option<Rc<RefCell<WindowCore>>>>,

    pub dir_model: DirModel,

    pub show_hidden: Cell<bool>,
    pub dir_filter: RefCell<Option<gtk4::CustomFilter>>,

    pub back_btn: RefCell<Option<gtk4::Button>>,
    pub forward_btn: RefCell<Option<gtk4::Button>>,
    pub up_btn: RefCell<Option<gtk4::Button>>,
    pub view_btn: RefCell<Option<gtk4::Button>>,
    pub flat_btn: RefCell<Option<gtk4::Button>>,
    pub preview_btn: RefCell<Option<gtk4::Button>>,
    pub flat_view: Cell<bool>,
    pub dot_entries: Cell<u32>,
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

    pub file_scroll: RefCell<Option<gtk4::ScrolledWindow>>,
    pub current_view: Cell<ViewKind>,
    pub detail_view: RefCell<Option<DetailView>>,
    pub thumbnail_view: RefCell<Option<ThumbnailView>>,
    pub thumb_cell_size: Cell<u32>,

    pub selection: RefCell<Option<gtk4::MultiSelection>>,
    pub sort_model: RefCell<Option<crate::model::sorted::SortedModel>>,

    pub status_bar: RefCell<Option<gtk4::Label>>,
    pub mode_indicator: RefCell<Option<gtk4::Label>>,
    pub command_line: RefCell<Option<super::command_line::CommandLine>>,
    pub search: RefCell<super::search::SearchState>,
    pub recursive: RefCell<super::recursive::RecursiveState>,
    pub recursive_keep_cursor: Cell<bool>,
    pub recursive_marks_quiet: Cell<bool>,
    pub search_keep_cursor: Cell<bool>,
    pub line_steps: RefCell<Vec<super::search::LineStep>>,
    pub line_nav: RefCell<Option<super::search::LineNav>>,
    pub zoxide_entered: RefCell<Option<PathBuf>>,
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
    pub outside_commit_watcher: RefCell<Option<gtk4::GestureClick>>,
    pub pending_rename: RefCell<
        Option<(
            PathBuf,
            super::views::SelectMode,
            glib::WeakRef<gtk4::Widget>,
        )>,
    >,
    pub last_was_perm_delete: Cell<bool>,
    pub cut_paste_jobs: RefCell<std::collections::HashSet<uuid::Uuid>>,
    pub shelf: RefCell<Option<crate::window::shelf::Shelf>>,
    pub shelf_split: RefCell<Option<gtk4::Paned>>,
    pub shelf_split_applying: Cell<bool>,
    pub shelf_split_total: Cell<i32>,
    pub shelf_height_debounce: RefCell<Option<glib::SourceId>>,
    pub shelf_monitor: RefCell<Option<gio::FileMonitor>>,
    pub trash_jobs: RefCell<std::collections::HashMap<uuid::Uuid, super::trash_end::TrashStart>>,
    pub nav_epoch: Cell<u64>,
    pub trash_remark: RefCell<Option<super::trash_end::Remark>>,
    pub new_item_jobs: RefCell<
        std::collections::HashMap<uuid::Uuid, (std::path::PathBuf, super::NewItemFollowUp)>,
    >,
    pub delete_focus_intent: Cell<bool>,
    pub nav_focus_intent: Cell<bool>,
    pub last_preview_path: RefCell<Option<PathBuf>>,
    pub pinned_preview: RefCell<Option<PathBuf>>,
    pub applying_sort: Cell<bool>,
    pub refresh_pending: Cell<bool>,
    pub pending_select_restore: RefCell<Option<RestoreState>>,
    pub refresh_after_load: Cell<Option<u64>>,
    pub focus_by_fallout: Cell<bool>,
    pub fold_had_view_focus: Cell<bool>,
    pub pending_reveal: RefCell<Option<(PathBuf, PathBuf, u64)>>,
    pub pending_rename_focus: RefCell<Option<(PathBuf, u8, std::time::Instant, u64)>>,
    pub renamed_marks: RefCell<Vec<(PathBuf, PathBuf, std::time::Instant)>>,
    pub file_monitor: RefCell<Option<gtk4::gio::FileMonitor>>,
    pub watch_debounce: RefCell<Option<glib::SourceId>>,
    pub preview_monitor: RefCell<Option<gtk4::gio::FileMonitor>>,
    pub preview_refresh_debounce: RefCell<Option<glib::SourceId>>,
    #[cfg(feature = "git")]
    pub git_monitor: RefCell<Option<gtk4::gio::FileMonitor>>,
    #[cfg(feature = "git")]
    pub git_watch_debounce: RefCell<Option<glib::SourceId>>,
    #[cfg(feature = "git")]
    pub git_dir_effect: Cell<crate::core::effect::EffectId>,
    #[cfg(feature = "git")]
    pub git_label_effect: Cell<crate::core::effect::EffectId>,
    #[cfg(feature = "git")]
    pub git_symbols_effect: Cell<crate::core::effect::EffectId>,
    pub key_state: RefCell<crate::core::binding::KeyState>,
    pub(super) named_action_reply: RefCell<Option<super::key_router::NamedActionReply>>,
    pub bubble_stash: Cell<Option<(u32, crate::core::binding::Hit)>>,
    pub header_ops: RefCell<Option<std::rc::Rc<crate::window::focus::BodyHeaderOps>>>,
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
    pub type_ahead_buf: RefCell<String>,
    pub type_ahead_reset: RefCell<Option<glib::SourceId>>,
    pub resort_timer: RefCell<Option<glib::SourceId>>,
    pub resort_pending: Cell<bool>,
    pub tier_resort_armed: Cell<bool>,
    pub sel_anchor: RefCell<Option<std::path::PathBuf>>,
    pub cursor_placed: Cell<bool>,
    pub cursor_gen: Cell<u64>,
    pub marks_gen: Cell<u64>,
    pub bulk: RefCell<Option<super::bulk::Bulk>>,
    pub header_return: RefCell<Option<std::path::PathBuf>>,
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
            nav_history: RefCell::new(vec![]),
            nav_pos: Cell::new(0),
            nav_generation: Cell::new(crate::core::effect::EffectId(0)),
            hover_probe_gen: Cell::new(crate::core::effect::EffectId(0)),
            folder_memory_gen: Cell::new(crate::core::effect::EffectId(0)),
            core: RefCell::new(None),
            dir_model: DirModel::default(),
            show_hidden: Cell::new(false),
            dir_filter: RefCell::new(None),

            back_btn: RefCell::new(None),
            forward_btn: RefCell::new(None),
            up_btn: RefCell::new(None),
            view_btn: RefCell::new(None),
            flat_btn: RefCell::new(None),
            preview_btn: RefCell::new(None),
            flat_view: Cell::new(false),
            dot_entries: Cell::new(0),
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

            file_scroll: RefCell::new(None),
            current_view: Cell::new(ViewKind::Detail),
            detail_view: RefCell::new(None),
            thumbnail_view: RefCell::new(None),
            thumb_cell_size: Cell::new(crate::config::get().thumbnails.cell_px),

            selection: RefCell::new(None),
            sort_model: RefCell::new(None),

            status_bar: RefCell::new(None),
            mode_indicator: RefCell::new(None),
            command_line: RefCell::new(None),
            search: RefCell::default(),
            recursive: RefCell::default(),
            recursive_keep_cursor: Cell::new(false),
            recursive_marks_quiet: Cell::new(false),
            search_keep_cursor: Cell::new(false),
            line_steps: RefCell::new(Vec::new()),
            line_nav: RefCell::new(None),
            zoxide_entered: RefCell::new(None),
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
            outside_commit_watcher: RefCell::new(None),
            pending_rename: RefCell::new(None),
            last_was_perm_delete: Cell::new(false),
            cut_paste_jobs: RefCell::new(std::collections::HashSet::new()),
            shelf: RefCell::new(None),
            shelf_split: RefCell::new(None),
            shelf_split_applying: Cell::new(false),
            shelf_split_total: Cell::new(0),
            shelf_height_debounce: RefCell::new(None),
            shelf_monitor: RefCell::new(None),
            trash_jobs: RefCell::new(std::collections::HashMap::new()),
            nav_epoch: Cell::new(0),
            trash_remark: RefCell::new(None),
            new_item_jobs: RefCell::new(std::collections::HashMap::new()),
            delete_focus_intent: Cell::new(false),
            nav_focus_intent: Cell::new(false),
            last_preview_path: RefCell::new(None),
            pinned_preview: RefCell::new(None),
            applying_sort: Cell::new(false),
            refresh_pending: Cell::new(false),
            pending_select_restore: RefCell::new(None),
            refresh_after_load: Cell::new(None),
            focus_by_fallout: Cell::new(false),
            fold_had_view_focus: Cell::new(false),
            pending_reveal: RefCell::new(None),
            pending_rename_focus: RefCell::new(None),
            renamed_marks: RefCell::new(Vec::new()),
            file_monitor: RefCell::new(None),
            watch_debounce: RefCell::new(None),
            preview_monitor: RefCell::new(None),
            preview_refresh_debounce: RefCell::new(None),
            #[cfg(feature = "git")]
            git_monitor: RefCell::new(None),
            #[cfg(feature = "git")]
            git_watch_debounce: RefCell::new(None),
            #[cfg(feature = "git")]
            git_dir_effect: Cell::new(crate::core::effect::EffectId(0)),
            #[cfg(feature = "git")]
            git_label_effect: Cell::new(crate::core::effect::EffectId(0)),
            #[cfg(feature = "git")]
            git_symbols_effect: Cell::new(crate::core::effect::EffectId(0)),
            key_state: RefCell::new(crate::core::binding::KeyState::default()),
            named_action_reply: RefCell::new(None),
            bubble_stash: Cell::new(None),
            header_ops: RefCell::new(None),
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
            type_ahead_buf: RefCell::new(String::new()),
            type_ahead_reset: RefCell::new(None),
            resort_timer: RefCell::new(None),
            resort_pending: Cell::new(false),
            tier_resort_armed: Cell::new(false),
            sel_anchor: RefCell::new(None),
            cursor_placed: Cell::new(false),
            cursor_gen: Cell::new(0),
            marks_gen: Cell::new(0),
            bulk: RefCell::new(None),
            header_return: RefCell::new(None),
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
