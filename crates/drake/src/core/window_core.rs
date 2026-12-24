use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tokio::sync::broadcast;

use uuid::Uuid;

use crate::core::binding::{ModeId, DRAKE};
use crate::core::{
    event::{FileOp, JobResult, PathChange},
    state::{ClipKind, ClipboardView, StateView},
    Command, CommandResult, ConflictPolicy, Event, JobKind as CoreJobKind, ViewKind,
};
use crate::ops::edit::{self as ops_edit, FileEdit, JobKind};
use crate::ops::jobs::{Direction, JobManager, JobPlan, WorkerOutcome};

/// An event as the window's own adapter receives it: tab-scoped events carry
/// the tab they belong to. The tab stays in the process; the wire form of
/// [`Event`] has no tab.
#[derive(Clone, Debug)]
pub struct CoreEvent {
    pub tab: Option<u64>,
    pub event: Event,
}

/// What the core mirrors of one tab's file list.
#[derive(Clone, Debug)]
pub struct TabView {
    pub cwd: PathBuf,
    pub view: ViewKind,
    pub flat: bool,
    pub selection: Vec<PathBuf>,
}

impl TabView {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            view: ViewKind::Detail,
            flat: false,
            selection: Vec::new(),
        }
    }
}

pub struct WindowCore {
    pub window_id: u32,
    /// Every open tab's mirror, by tab id.
    tabs: std::collections::HashMap<u64, TabView>,
    /// The tab the window shows: snapshots report it.
    active_tab: u64,
    /// The tab the command being dispatched acts for: its mirror changes and
    /// its events carry it.
    acting_tab: u64,
    /// The newest closed tabs' ids, so that a command naming one fails as a
    /// closed tab rather than as no tab of this window.
    retired_tabs: std::collections::VecDeque<u64>,
    pub clipboard: Option<ClipboardView>,
    pub shelf: Vec<PathBuf>,
    pub shelf_jobs: std::collections::HashMap<Uuid, crate::core::ShelfAfter>,
    pub undo: crate::ops::history::History<FileEdit>,
    /// A reversal that failed transiently with its recovery data kept: its
    /// pinned target and its journal.
    pending_reversal: Option<(crate::ops::history::Pin, Uuid)>,
    /// The running reversal's job and the target pinned when it started.
    reversal_pin: Option<(Uuid, crate::ops::history::Pin)>,
    /// Information a finished reversal leaves for the status bar.
    notice: Option<String>,
    pub trash_reports:
        std::collections::VecDeque<(Uuid, crate::ops::trash_batch::report::TrashReport)>,
    pub jobs: JobManager,
    mode: ModeId,
    events: broadcast::Sender<CoreEvent>,
}

impl WindowCore {
    pub fn new(window_id: u32, cwd: PathBuf) -> Rc<RefCell<Self>> {
        Self::with_tab(window_id, cwd, 0)
    }

    /// A window core whose first tab is `tab`.
    pub fn with_tab(window_id: u32, cwd: PathBuf, tab: u64) -> Rc<RefCell<Self>> {
        let (tx, _rx) = broadcast::channel(64);
        Rc::new(RefCell::new(Self {
            window_id,
            tabs: std::iter::once((tab, TabView::new(cwd))).collect(),
            active_tab: tab,
            acting_tab: tab,
            retired_tabs: std::collections::VecDeque::new(),
            clipboard: None,
            shelf: Vec::new(),
            shelf_jobs: std::collections::HashMap::new(),
            undo: crate::ops::history::History::new(),
            pending_reversal: None,
            reversal_pin: None,
            notice: None,
            trash_reports: std::collections::VecDeque::new(),
            jobs: JobManager::new(),
            mode: start_mode(),
            events: tx,
        }))
    }

    pub fn mode(&self) -> ModeId {
        self.mode
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.events.subscribe()
    }

    /// Adds a tab's mirror (a new or a reopened tab).
    pub fn open_tab(&mut self, tab: u64, view: TabView) {
        self.retired_tabs.retain(|t| *t != tab);
        self.tabs.insert(tab, view);
    }

    /// Drops a closed tab's mirror. The shown tab is never dropped: the
    /// window shows another tab before it closes this one.
    pub fn close_tab(&mut self, tab: u64) {
        if tab != self.active_tab && self.tabs.remove(&tab).is_some() {
            self.retired_tabs.push_back(tab);
            let over = self
                .retired_tabs
                .len()
                .saturating_sub(crate::tuning::tabs::RETIRED_IDS_MAX);
            self.retired_tabs.drain(..over);
        }
    }

    /// Whether `tab` was a tab of this window that is closed now.
    pub fn tab_was_closed(&self, tab: u64) -> bool {
        !self.tabs.contains_key(&tab) && self.retired_tabs.contains(&tab)
    }

    /// Makes `tab` the shown tab.
    pub fn activate_tab(&mut self, tab: u64) {
        if self.tabs.contains_key(&tab) {
            self.active_tab = tab;
        }
    }

    /// Names the tab the next commands act for.
    pub fn set_acting_tab(&mut self, tab: u64) {
        self.acting_tab = tab;
    }

    /// The folder tab `tab` lists or is on its way to.
    pub fn tab_cwd(&self, tab: u64) -> Option<PathBuf> {
        self.tabs
            .get(&tab)
            .map(|t| t.cwd.clone())
            .filter(|p| !p.as_os_str().is_empty())
    }

    /// The mirror of the tab commands act for.
    pub fn tab_view(&self) -> Option<&TabView> {
        self.tabs.get(&self.acting_tab)
    }

    fn tab_view_mut(&mut self) -> &mut TabView {
        let fallback = self
            .tabs
            .get(&self.active_tab)
            .map_or_else(PathBuf::new, |t| t.cwd.clone());
        self.tabs
            .entry(self.acting_tab)
            .or_insert_with(|| TabView::new(fallback))
    }

    /// The window's state with the shown tab's view. The panes are the
    /// window's to fill in: the core mirrors tabs, not their panes.
    pub fn snapshot(&self) -> StateView {
        let shown = self
            .tabs
            .get(&self.active_tab)
            .cloned()
            .unwrap_or_else(|| TabView::new(PathBuf::new()));
        self.state_with(self.active_tab, shown)
    }

    /// The window's state with tab `tab`'s view; `None` when the core
    /// mirrors no such tab.
    pub fn snapshot_of(&self, tab: u64) -> Option<StateView> {
        let view = self.tabs.get(&tab).cloned()?;
        Some(self.state_with(tab, view))
    }

    fn state_with(&self, tab: u64, view: TabView) -> StateView {
        StateView {
            window_id: self.window_id,
            cwd: view.cwd,
            view: view.view,
            flat: view.flat,
            selection: view.selection,
            undo_depth: self.undo.len(),
            clipboard: self.clipboard.clone(),
            shelf: self.shelf.clone(),
            mode: DRAKE.mode_def(self.mode).name.to_string(),
            tab,
            focused_pane: crate::core::state::PaneRole::Primary,
            panes: Vec::new(),
        }
    }

    fn emit(&self, event: Event) {
        let tab = matches!(
            event,
            Event::FolderChanged { .. }
                | Event::FolderRefreshed { .. }
                | Event::ViewChanged { .. }
                | Event::FlatViewChanged { .. }
                | Event::SelectionChanged { .. }
        )
        .then_some(self.acting_tab);
        let _ = self.events.send(CoreEvent { tab, event });
    }
}

pub fn dispatch(core: &Rc<RefCell<WindowCore>>, cmd: Command) -> CommandResult {
    let window_id = core.borrow().window_id;
    let _span = tracing::info_span!("dispatch", window_id = window_id).entered();

    // Undo and redo plan their own fence, so the decision is logged.
    if is_history_mutation(&cmd)
        && !matches!(cmd, Command::Undo { .. } | Command::Redo { .. })
        && core.borrow().jobs.reversal_active()
    {
        tracing::warn!("an undo/redo is in progress — please wait");
        return CommandResult::error(crate::strings::MSG_UNDO_REDO_IN_PROGRESS);
    }
    if is_history_mutation(&cmd)
        && core.borrow().pending_reversal.is_some()
        && !matches!(cmd, Command::Undo { .. } | Command::Redo { .. })
    {
        return CommandResult::error(
            "Retry or recover the pending reversal before another file operation",
        );
    }

    match cmd {
        Command::Trash { paths } => trash(core, paths),
        Command::TrashExpecting { operands } => start_job(core, JobPlan::trash_expecting(operands)),
        Command::Delete { paths } => delete(core, paths),

        Command::ClipCut { paths, .. } => set_clipboard(core, ClipKind::Cut, paths),
        Command::ClipCopy { paths, .. } => set_clipboard(core, ClipKind::Copy, paths),
        Command::Paste { destination, .. } => paste(core, destination),
        Command::ClearClipboard { .. } => clear_clipboard(core),
        Command::PasteBytes { path, bytes, .. } => paste_bytes(core, path, bytes),

        Command::ShelfAdd { paths, .. } => {
            change_shelf(core, crate::ops::shelf::ShelfOp::Add(paths))
        }
        Command::ShelfRemove { paths, .. } => {
            change_shelf(core, crate::ops::shelf::ShelfOp::Remove(paths))
        }
        Command::ShelfClear { .. } => change_shelf(core, crate::ops::shelf::ShelfOp::Clear),
        Command::ShelfSync { paths, .. } => sync_shelf(core, paths),

        Command::Copy {
            sources,
            destination,
            conflict,
            shelf,
        } => {
            let result = copy(core, sources, destination, conflict);
            note_shelf_job(core, &result, shelf);
            result
        }
        Command::Move {
            sources,
            destination,
            conflict,
            shelf,
        } => {
            let result = mv(core, sources, destination, conflict, false);
            note_shelf_job(core, &result, shelf);
            result
        }
        Command::Rename { path, new_name } => rename(core, path, &new_name),
        Command::Mkdir { path } => mkdir(core, path),
        Command::Touch { path } => touch(core, path),
        Command::Symlink { target, link_path } => symlink(core, target, link_path),
        Command::EditLink {
            link_path,
            old_target,
            new_link_path,
            new_target,
            ..
        } => edit_link(core, link_path, old_target, new_link_path, new_target),
        Command::Hardlink { target, link_path } => hardlink(core, target, link_path),
        Command::CreateUnique { dir, stem, kind } => create_unique(core, dir, stem, kind),

        Command::Navigate { .. } => {
            CommandResult::error("navigation requires the asynchronous window dispatcher")
        }
        Command::ShowTab { .. } | Command::OpenTab { .. } => {
            CommandResult::error("tab commands require the window, not its core")
        }
        Command::Refresh { .. } => refresh(core),
        Command::SetView { kind, .. } => set_view(core, kind),
        Command::SetFlatView { on, .. } => set_flat_view(core, on),
        Command::FocusFile { path, .. } => focus_file(core, path),
        Command::SetSelection { paths, .. } => set_selection(core, paths),
        Command::ModeTransition { action, .. } => mode_transition(core, &action),

        Command::CancelJob { id, .. } => {
            use crate::ops::jobs::CancelRequest;
            match core.borrow().jobs.cancel(id) {
                CancelRequest::Requested => CommandResult::Text {
                    text: format!("cancelling job {id}"),
                },
                CancelRequest::Repeated => CommandResult::Text {
                    text: format!("job {id} is already cancelling"),
                },
                CancelRequest::Ended => CommandResult::error(format!(
                    "job {id} already ended; its result is being applied"
                )),
                CancelRequest::Unknown => CommandResult::error(format!("no such job: {id}")),
            }
        }
        Command::ListJobs { .. } => CommandResult::Text {
            text: core.borrow().jobs.summary(),
        },

        Command::Undo { .. } => undo(core),
        Command::Redo { .. } => redo(core),

        Command::Snapshot { .. } => CommandResult::State {
            snapshot: core.borrow().snapshot(),
        },
        Command::UndoHistory { .. } => CommandResult::Text {
            text: format!("{}", core.borrow().undo.display()),
        },

        Command::OpenWindow { .. } | Command::CloseWindow { .. } => {
            CommandResult::error("lifecycle command sent to window dispatcher")
        }
        Command::Action { .. } => CommandResult::error(crate::strings::MSG_ACTION_NOT_ROUTED),
    }
}

fn is_history_mutation(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Trash { .. }
            | Command::TrashExpecting { .. }
            | Command::Delete { .. }
            | Command::Copy { .. }
            | Command::Move { .. }
            | Command::Rename { .. }
            | Command::Mkdir { .. }
            | Command::Touch { .. }
            | Command::Symlink { .. }
            | Command::Hardlink { .. }
            | Command::EditLink { .. }
            | Command::Paste { .. }
            | Command::PasteBytes { .. }
            | Command::CreateUnique { .. }
            | Command::Undo { .. }
            | Command::Redo { .. }
    )
}

fn trash(core: &Rc<RefCell<WindowCore>>, paths: Vec<PathBuf>) -> CommandResult {
    if paths.is_empty() {
        return CommandResult::Ok;
    }
    start_job(core, JobPlan::trash(paths))
}

fn copy(
    core: &Rc<RefCell<WindowCore>>,
    sources: Vec<PathBuf>,
    dst_dir: PathBuf,
    conflict: ConflictPolicy,
) -> CommandResult {
    if sources.is_empty() {
        return CommandResult::Ok;
    }
    start_job(core, JobPlan::copy(sources, dst_dir, conflict))
}

fn mv(
    core: &Rc<RefCell<WindowCore>>,
    sources: Vec<PathBuf>,
    dst_dir: PathBuf,
    conflict: ConflictPolicy,
    consume_cut_clipboard: bool,
) -> CommandResult {
    if sources.is_empty() {
        return CommandResult::Ok;
    }
    start_job(
        core,
        JobPlan::move_(sources, dst_dir, conflict, consume_cut_clipboard),
    )
}

fn delete(core: &Rc<RefCell<WindowCore>>, paths: Vec<PathBuf>) -> CommandResult {
    if paths.is_empty() {
        return CommandResult::Ok;
    }
    start_job(core, JobPlan::delete(paths))
}

fn start_job(core: &Rc<RefCell<WindowCore>>, plan: JobPlan) -> CommandResult {
    let mut c = core.borrow_mut();
    let window_id = c.window_id;
    let kind = plan.kind;
    let sources = plan.sources.clone();
    let destination = plan.destination.clone();

    let lock_paths = plan.lock_paths();
    let id = crate::core::window_core::next_job_id();
    let claims = plan.claims(id);
    let label = crate::ops::jobs::label(kind, &sources, destination.as_deref());
    let holder = crate::write_lock::Holder {
        kind: format!("{kind:?}").to_lowercase(),
        label: label.clone(),
    };
    if (!lock_paths.is_empty() || !claims.is_empty())
        && !crate::WRITE_LOCK.try_register_claimed(id, &lock_paths, &claims, holder)
    {
        tracing::warn!("write-lock: {:?} refused, scope busy", kind);
        return CommandResult::error(crate::strings::msg_scope_busy(&lock_paths));
    }
    let entered = enters_history(&plan);
    let spawned = c.jobs.spawn_with_id(id, plan);
    debug_assert_eq!(spawned, id);
    if entered {
        c.undo.start_entry(id, label, std::time::Instant::now());
    }
    tracing::info!("job {id}: {:?} {} item(s) started", kind, sources.len());
    c.emit(Event::JobStarted {
        window_id,
        id,
        kind,
        sources,
        destination,
    });
    CommandResult::JobStarted { id }
}

pub(crate) fn next_job_id() -> uuid::Uuid {
    uuid::Uuid::new_v4()
}

/// Every job that can commit undoable work enters the history when it
/// starts; a permanent delete never does.
fn enters_history(plan: &JobPlan) -> bool {
    plan.kind != CoreJobKind::Delete
}

/// Ends job `id`'s history entry; returns the seq of its `Done` entry. A job
/// that never entered the history (a permanent delete) changes nothing here.
fn fold_entry(
    c: &mut WindowCore,
    id: Uuid,
    finish: crate::ops::history::Finish<FileEdit>,
) -> Option<u64> {
    use crate::ops::history::Finish;
    if c.undo.running_seq(id).is_none() && !matches!(finish, Finish::Done(_)) {
        return None;
    }
    let before = c.undo.len();
    let seq = c.undo.finish_entry(id, finish);
    let depth = c.undo.len();
    if seq.is_none() && depth != before {
        let window_id = c.window_id;
        c.emit(Event::UndoMoved { window_id, depth });
    }
    seq
}

pub fn handle_job_finished(
    core: &Rc<RefCell<WindowCore>>,
    id: Uuid,
    outcome: WorkerOutcome,
) -> Option<JobResult> {
    let mut c = core.borrow_mut();
    let window_id = c.window_id;
    let _span = tracing::info_span!("job", window_id = window_id).entered();
    crate::WRITE_LOCK.release_job(id);
    let handle = c.jobs.remove(id)?;
    let op = match handle.kind {
        CoreJobKind::Copy => FileOp::Copy,
        CoreJobKind::Move => FileOp::Move,
        CoreJobKind::Trash => FileOp::Trash,
        CoreJobKind::Delete => FileOp::Delete,
        CoreJobKind::Mutate => FileOp::Rename,
    };

    if let Some(direction) = handle.reversal {
        return Some(finalize_reversal(&mut c, id, direction, outcome));
    }

    match outcome {
        WorkerOutcome::WrittenBytes { path, data } => {
            let seq = fold_entry(
                &mut c,
                id,
                crate::ops::history::Finish::Done(FileEdit::PastedBytes {
                    path: path.clone(),
                    data,
                    created: std::cell::Cell::new(true),
                }),
            );
            let edit = edit_ref(&c, seq);
            let changes = vec![PathChange::Created { path: path.clone() }];
            c.emit(Event::FileOpDone {
                window_id,
                op: FileOp::PasteBytes,
                paths: vec![path],
                edit,
                changes,
            });
            c.emit(Event::UndoMoved {
                window_id,
                depth: c.undo.len(),
            });
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: JobResult::Ok,
            });
            Some(JobResult::Ok)
        }
        WorkerOutcome::Ok {
            committed,
            leaves,
            staging,
            ack,
        } => {
            let undoable = match handle.kind {
                CoreJobKind::Copy => Some(JobKind::Copy),
                CoreJobKind::Move => Some(JobKind::Move),
                _ => None,
            };
            let sources: Vec<PathBuf> = leaves.iter().map(|l| l.src.clone()).collect();
            let taken = match c.shelf_jobs.remove(&id) {
                Some(crate::core::ShelfAfter::Clear) => shelf_entries_under(&c.shelf, &sources),
                _ => Vec::new(),
            };
            if !taken.is_empty() {
                tracing::debug!(%id, n = taken.len(), "shelf: transfer takes its entries off");
                shelf_apply(&mut c, crate::ops::shelf::ShelfOp::Remove(taken.clone()));
            }
            match handle.kind {
                CoreJobKind::Move => {
                    let moved = leaves
                        .iter()
                        .map(|l| (l.src.clone(), l.dst.clone()))
                        .collect();
                    shelf_apply(
                        &mut c,
                        crate::ops::shelf::ShelfOp::Follow {
                            moved,
                            deleted: Vec::new(),
                        },
                    );
                }
                CoreJobKind::Delete => {
                    shelf_apply(
                        &mut c,
                        crate::ops::shelf::ShelfOp::Follow {
                            moved: Vec::new(),
                            deleted: committed.clone(),
                        },
                    );
                }
                _ => {}
            }
            let changes = job_changes(handle.kind, &leaves, &committed);
            let finish = match undoable {
                Some(edit_kind) if !leaves.is_empty() => crate::ops::history::Finish::Done(
                    ops_edit::job_edit(edit_kind, leaves, staging, taken),
                ),
                _ => crate::ops::history::Finish::Nothing,
            };
            let seq = fold_entry(&mut c, id, finish);
            if seq.is_some() {
                let depth = c.undo.len();
                c.emit(Event::UndoMoved { window_id, depth });
            }
            let edit = edit_ref(&c, seq);
            if let Some(ack) = ack {
                ack.ack();
            }
            tracing::info!("job {id}: done, {} item(s)", committed.len());
            c.emit(Event::FileOpDone {
                window_id,
                op,
                paths: committed,
                edit,
                changes,
            });
            if handle.consume_cut_clipboard {
                c.clipboard = None;
                c.emit(Event::ClipboardChanged {
                    window_id,
                    kind: None,
                    paths: Vec::new(),
                });
            }
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: JobResult::Ok,
            });
            Some(JobResult::Ok)
        }
        WorkerOutcome::Mutated {
            commit,
            error,
            no_trash,
        } => {
            let committed = mutation_committed_paths(&commit);
            let changes = mutation_changes(&commit);
            let n = committed.len();
            let op = mutation_file_op(&commit);
            let edit = ops_edit::committed_mutation_edit(commit);
            shelf_follow_edit(&mut c, &edit, true);
            let seq = fold_entry(&mut c, id, crate::ops::history::Finish::Done(edit));
            let edit = edit_ref(&c, seq);
            let depth = c.undo.len();
            tracing::info!("job {id}: {op:?} done, {n} path(s) → depth {depth}");
            c.emit(Event::FileOpDone {
                window_id,
                op,
                paths: committed,
                edit,
                changes,
            });
            c.emit(Event::UndoMoved { window_id, depth });
            let result = match error {
                None => JobResult::Ok,
                Some(message) => {
                    tracing::warn!("{message}");
                    JobResult::Partial {
                        trashed: n,
                        message,
                        no_trash,
                    }
                }
            };
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: result.clone(),
            });
            Some(result)
        }
        WorkerOutcome::Trashed { report } => Some(finish_trash(&mut c, window_id, id, report)),
        WorkerOutcome::Cancelled => {
            fold_entry(&mut c, id, crate::ops::history::Finish::Nothing);
            tracing::info!("job {id}: cancelled");
            c.emit(Event::FileOpDone {
                window_id,
                op,
                paths: Vec::new(),
                edit: None,
                changes: Vec::new(),
            });
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: JobResult::Cancelled,
            });
            Some(JobResult::Cancelled)
        }
        WorkerOutcome::Failed {
            message,
            no_trash,
            known,
        } => {
            let finish = if known {
                crate::ops::history::Finish::Nothing
            } else {
                crate::ops::history::Finish::Unknown
            };
            fold_entry(&mut c, id, finish);
            tracing::warn!("{message}");
            let result = JobResult::Failed { message, no_trash };
            c.emit(Event::FileOpDone {
                window_id,
                op,
                paths: Vec::new(),
                edit: None,
                changes: Vec::new(),
            });
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: result.clone(),
            });
            Some(result)
        }
        WorkerOutcome::HandedOver => {
            fold_entry(&mut c, id, crate::ops::history::Finish::Unknown);
            Some(handed_over(&mut c, window_id, id))
        }
        WorkerOutcome::Reverted { .. } | WorkerOutcome::ReversalCancelled { .. } => {
            fold_entry(&mut c, id, crate::ops::history::Finish::Unknown);
            tracing::error!("non-reversal job {id} produced a Reverted outcome");
            let result = JobResult::failed("internal: unexpected reversal outcome");
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: result.clone(),
            });
            Some(result)
        }
    }
}

/// The job went to draked with the last window's close: it leaves this
/// process's history, which ends with the process.
fn handed_over(c: &mut WindowCore, window_id: u32, id: Uuid) -> JobResult {
    tracing::info!(target: "drake::handover", window_id, %id, "job handed over to draked; folded");
    c.emit(Event::JobFinished {
        window_id,
        id,
        result: JobResult::HandedOver,
    });
    JobResult::HandedOver
}

fn edit_ref(c: &WindowCore, seq: Option<u64>) -> Option<crate::core::event::EditRef> {
    seq.map(|seq| crate::core::event::EditRef {
        window_id: c.window_id,
        seq,
    })
}

const TRASH_REPORTS: usize = 16;

fn finish_trash(
    c: &mut WindowCore,
    window_id: u32,
    id: Uuid,
    report: crate::ops::trash_batch::report::TrashReport,
) -> JobResult {
    use crate::ops::trash_batch::report::{FailCode, OperandStatus, TrashEnd};
    let trashed = report.trashed();
    let n = report.trashed_count();
    let (edit, changes) = if trashed.is_empty() {
        fold_entry(c, id, crate::ops::history::Finish::Nothing);
        (None, Vec::new())
    } else {
        let commit = crate::core::effect::MutationCommit::Trash {
            srcs: trashed.clone(),
        };
        let changes = mutation_changes(&commit);
        let edit = ops_edit::committed_mutation_edit(commit);
        shelf_follow_edit(c, &edit, true);
        let seq = fold_entry(c, id, crate::ops::history::Finish::Done(edit));
        (edit_ref(c, seq), changes)
    };
    let depth = c.undo.len();
    tracing::info!(
        "job {id}: trash {:?}, {n} of {} trashed → depth {depth}",
        report.end,
        report.operands.len()
    );
    c.emit(Event::FileOpDone {
        window_id,
        op: FileOp::Trash,
        paths: trashed.clone(),
        edit,
        changes,
    });
    if !trashed.is_empty() {
        c.emit(Event::UndoMoved { window_id, depth });
    }
    let failures: Vec<_> = report.failures().collect();
    let no_trash = !failures.is_empty()
        && failures.iter().all(|o| {
            matches!(
                o.status,
                OperandStatus::Failed {
                    code: FailCode::NoTrash,
                    ..
                }
            )
        });
    let first_failure = failures.iter().find_map(|o| match &o.status {
        OperandStatus::Failed { message, .. } => Some(message.clone()),
        _ => None,
    });
    let result = match &report.end {
        TrashEnd::Complete => match first_failure {
            None => JobResult::Ok,
            Some(message) if n > 0 => JobResult::Partial {
                trashed: n,
                message,
                no_trash,
            },
            Some(message) => JobResult::Failed { message, no_trash },
        },
        TrashEnd::Stopped => JobResult::Cancelled,
        TrashEnd::Stalled | TrashEnd::Broken { .. } => {
            let message = match &report.end {
                TrashEnd::Broken { reason } => {
                    crate::strings::msg_trash_broken(n, report.operands.len(), reason)
                }
                _ => crate::strings::msg_trash_stalled(n, report.operands.len()),
            };
            tracing::warn!("{message}");
            if n > 0 {
                JobResult::Partial {
                    trashed: n,
                    message,
                    no_trash: false,
                }
            } else {
                JobResult::Failed {
                    message,
                    no_trash: false,
                }
            }
        }
    };
    if c.trash_reports.len() >= TRASH_REPORTS {
        c.trash_reports.pop_front();
    }
    c.trash_reports.push_back((id, report));
    c.emit(Event::JobFinished {
        window_id,
        id,
        result: result.clone(),
    });
    result
}

fn mutation_changes(commit: &crate::core::effect::MutationCommit) -> Vec<PathChange> {
    use crate::core::effect::MutationCommit as MC;
    match commit {
        MC::Trash { srcs } => srcs
            .iter()
            .map(|p| PathChange::Left { path: p.clone() })
            .collect(),
        MC::Rename { dir, old, new } => vec![PathChange::Renamed {
            from: dir.join(old),
            to: dir.join(new),
        }],
        MC::Mkdir { path } | MC::Touch { path } => vec![PathChange::Created { path: path.clone() }],
        MC::Symlink { link_path, .. } | MC::Hardlink { link_path, .. } => {
            vec![PathChange::Created {
                path: link_path.clone(),
            }]
        }
        MC::LinkReplaced {
            dir,
            old_name,
            new_name,
            ..
        } => link_replaced_changes(&dir.join(old_name), &dir.join(new_name)),
    }
}

/// A replaced link is a new entry: a kept name is created again so its row
/// shows the new target, a new name leaves the old one.
fn link_replaced_changes(from: &Path, to: &Path) -> Vec<PathChange> {
    let created = PathChange::Created {
        path: to.to_path_buf(),
    };
    if from == to {
        vec![created]
    } else {
        vec![
            PathChange::Left {
                path: from.to_path_buf(),
            },
            created,
        ]
    }
}

fn job_changes(
    kind: CoreJobKind,
    leaves: &[ops_edit::Leaf],
    committed: &[PathBuf],
) -> Vec<PathChange> {
    match kind {
        CoreJobKind::Move => leaves
            .iter()
            .flat_map(|l| {
                [
                    PathChange::Left {
                        path: l.src.clone(),
                    },
                    PathChange::Created {
                        path: l.dst.clone(),
                    },
                ]
            })
            .collect(),
        CoreJobKind::Copy => leaves
            .iter()
            .map(|l| PathChange::Created {
                path: l.dst.clone(),
            })
            .collect(),
        CoreJobKind::Delete | CoreJobKind::Trash => committed
            .iter()
            .map(|p| PathChange::Left { path: p.clone() })
            .collect(),
        CoreJobKind::Mutate => Vec::new(),
    }
}

fn reversal_changes(edit: &ops_edit::FileEdit, undo: bool) -> Vec<PathChange> {
    use ops_edit::FileEdit as E;
    let left = |p: &PathBuf| PathChange::Left { path: p.clone() };
    let created = |p: &PathBuf| PathChange::Created { path: p.clone() };
    let restored = |p: &PathBuf| PathChange::Restored {
        path: p.clone(),
        subtree_complete: true,
    };
    match edit {
        E::Rename { dir, old, new } => {
            let (from, to) = if undo {
                (dir.join(new), dir.join(old))
            } else {
                (dir.join(old), dir.join(new))
            };
            vec![PathChange::Renamed { from, to }]
        }
        E::Trash { src } => vec![if undo { restored(src) } else { left(src) }],
        E::TrashBatch { srcs } => srcs
            .iter()
            .map(|s| if undo { restored(s) } else { left(s) })
            .collect(),
        E::TrashExact { entries } => entries
            .iter()
            .map(|e| if undo { restored(&e.src) } else { left(&e.src) })
            .collect(),
        E::Job {
            kind: JobKind::Move,
            leaves,
            ..
        } => leaves
            .iter()
            .flat_map(|l| {
                if undo {
                    [left(&l.dst), restored(&l.src)]
                } else {
                    [left(&l.src), created(&l.dst)]
                }
            })
            .collect(),
        E::Job { leaves, .. } => leaves
            .iter()
            .map(|l| if undo { left(&l.dst) } else { created(&l.dst) })
            .collect(),
        E::MkDir { path, .. } | E::Touch { path, .. } | E::PastedBytes { path, .. } => {
            vec![if undo { left(path) } else { created(path) }]
        }
        E::Symlink { link_path, .. } | E::Hardlink { link_path, .. } => {
            vec![if undo {
                left(link_path)
            } else {
                created(link_path)
            }]
        }
        E::LinkReplaced {
            dir,
            old_name,
            new_name,
            ..
        } => {
            let (old, new) = (dir.join(old_name), dir.join(new_name));
            if undo {
                link_replaced_changes(&new, &old)
            } else {
                link_replaced_changes(&old, &new)
            }
        }
    }
}

fn mutation_committed_paths(commit: &crate::core::effect::MutationCommit) -> Vec<PathBuf> {
    use crate::core::effect::MutationCommit as MC;
    match commit {
        MC::Trash { srcs } => srcs.clone(),
        MC::Mkdir { path } | MC::Touch { path } => vec![path.clone()],
        MC::Symlink { link_path, .. } | MC::Hardlink { link_path, .. } => vec![link_path.clone()],
        MC::Rename { dir, new, .. } => vec![dir.join(new)],
        MC::LinkReplaced { dir, new_name, .. } => vec![dir.join(new_name)],
    }
}

fn mutation_file_op(commit: &crate::core::effect::MutationCommit) -> FileOp {
    use crate::core::effect::MutationCommit as MC;
    match commit {
        MC::Trash { .. } => FileOp::Trash,
        MC::Rename { .. } => FileOp::Rename,
        MC::Mkdir { .. } => FileOp::Mkdir,
        MC::Touch { .. } => FileOp::Touch,
        MC::Symlink { .. } => FileOp::Symlink,
        MC::Hardlink { .. } => FileOp::Hardlink,
        MC::LinkReplaced { .. } => FileOp::EditLink,
    }
}

fn finalize_reversal(
    c: &mut WindowCore,
    id: Uuid,
    direction: Direction,
    outcome: WorkerOutcome,
) -> JobResult {
    use crate::ops::history::Breakage;
    let window_id = c.window_id;
    let pin = match c.reversal_pin.take() {
        Some((job, pin)) if job == id => Some(pin),
        other => {
            tracing::warn!(target: "drake::undo", %id, ?direction, "reversal finished without its pinned target");
            c.reversal_pin = other;
            None
        }
    };
    let (breakage, message, ack) = match outcome {
        WorkerOutcome::Reverted {
            breakage,
            message,
            edit,
            retry,
            ack,
        } => {
            if let (Some(edit), Some(pin)) = (edit, &pin) {
                c.undo.replace_prepared_at(pin.target, edit);
            }
            c.pending_reversal = retry.and_then(|id| pin.clone().map(|pin| (pin, id)));
            (breakage, message, ack)
        }
        WorkerOutcome::ReversalCancelled { edit, ack } => {
            if let Some(pin) = &pin {
                c.undo.replace_prepared_at(pin.target, edit);
            }
            c.pending_reversal = None;
            if let Some(ack) = ack {
                ack.ack();
            }
            tracing::info!("job {id}: {direction:?} cancelled; history unchanged");
            c.emit(Event::FileOpDone {
                window_id,
                op: FileOp::Move,
                paths: Vec::new(),
                edit: None,
                changes: Vec::new(),
            });
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: JobResult::Cancelled,
            });
            return JobResult::Cancelled;
        }
        WorkerOutcome::HandedOver => {
            c.pending_reversal = None;
            return handed_over(c, window_id, id);
        }
        other => {
            tracing::error!("reversal job {id} produced non-reversal outcome: {other:?}");
            let result = JobResult::failed("internal: bad reversal outcome");
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: result.clone(),
            });
            return result;
        }
    };

    let edit = pin.as_ref().and_then(|p| c.undo.edit_at(p.target).cloned());
    let edit_id = edit_ref(c, pin.as_ref().map(|p| p.target));
    let committed = match (&pin, direction) {
        (Some(pin), Direction::Undo) => c.undo.commit_undo_at(pin.target, &pin.skipped, breakage),
        (Some(pin), Direction::Redo) => c.undo.commit_redo_at(pin.target, breakage),
        (None, _) => None,
    };
    if let Some(ack) = ack {
        ack.ack();
    }
    let depth = c.undo.len();
    let changes = match (&edit, committed) {
        (Some(e), Some(Breakage::None)) => reversal_changes(e, direction == Direction::Undo),
        _ => Vec::new(),
    };
    let edit_id = edit_id.filter(|_| !changes.is_empty());
    c.emit(Event::FileOpDone {
        window_id,
        op: FileOp::Move,
        paths: Vec::new(),
        edit: edit_id,
        changes,
    });
    match committed {
        Some(Breakage::None) => {
            if let Some(message) = &message {
                tracing::warn!("{message}");
            }
            tracing::info!("job {id}: {direction:?} done → depth {depth}");
            if let Some(edit) = &edit {
                shelf_after_reversal(c, edit, direction);
                let skipped = pin.as_ref().map_or(0, |p| p.skipped.len());
                if direction == Direction::Undo && skipped > 0 {
                    c.notice = Some(crate::strings::msg_undid_skipping(edit, skipped));
                }
            }
            c.emit(Event::UndoMoved { window_id, depth });
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: JobResult::Ok,
            });
            JobResult::Ok
        }
        Some(Breakage::Transient | Breakage::Permanent) => {
            let msg = message.unwrap_or_else(|| format!("{direction:?} failed"));
            tracing::warn!("{direction:?} failed: {msg}");
            let result = JobResult::failed(msg);
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: result.clone(),
            });
            result
        }
        None => {
            tracing::warn!("{direction:?}: nothing left to finalize");
            c.emit(Event::JobFinished {
                window_id,
                id,
                result: JobResult::Ok,
            });
            JobResult::Ok
        }
    }
}

fn set_clipboard(
    core: &Rc<RefCell<WindowCore>>,
    kind: ClipKind,
    paths: Vec<PathBuf>,
) -> CommandResult {
    if paths.is_empty() {
        return clear_clipboard(core);
    }
    tracing::info!("clipboard {:?}: {} item(s)", kind, paths.len());
    let mut c = core.borrow_mut();
    c.clipboard = Some(ClipboardView {
        kind,
        paths: paths.clone(),
    });
    let window_id = c.window_id;
    c.emit(Event::ClipboardChanged {
        window_id,
        kind: Some(kind),
        paths,
    });
    CommandResult::Ok
}

fn clear_clipboard(core: &Rc<RefCell<WindowCore>>) -> CommandResult {
    tracing::info!("clipboard cleared");
    let mut c = core.borrow_mut();
    c.clipboard = None;
    let window_id = c.window_id;
    c.emit(Event::ClipboardChanged {
        window_id,
        kind: None,
        paths: Vec::new(),
    });
    CommandResult::Ok
}

fn change_shelf(core: &Rc<RefCell<WindowCore>>, op: crate::ops::shelf::ShelfOp) -> CommandResult {
    shelf_apply(&mut core.borrow_mut(), op);
    CommandResult::Ok
}

fn shelf_apply(c: &mut WindowCore, op: crate::ops::shelf::ShelfOp) {
    let before = c.shelf.clone();
    crate::ops::shelf::apply_to(&mut c.shelf, &op);
    if c.shelf == before {
        return;
    }
    tracing::info!("shelf: {} → {} item(s)", before.len(), c.shelf.len());
    let window_id = c.window_id;
    let paths = c.shelf.clone();
    c.emit(Event::ShelfChanged { window_id, paths });
    crate::TOKIO.spawn_blocking(move || {
        if let Err(e) = crate::ops::shelf::apply(&op) {
            tracing::warn!("Couldn't save the shelf: {e}");
        }
    });
}

fn note_shelf_job(
    core: &Rc<RefCell<WindowCore>>,
    result: &CommandResult,
    shelf: Option<crate::core::ShelfAfter>,
) {
    if let (CommandResult::JobStarted { id }, Some(after)) = (result, shelf) {
        tracing::debug!(%id, ?after, "shelf: transfer job noted");
        core.borrow_mut().shelf_jobs.insert(*id, after);
    }
}

fn edit_path_changes(edit: &FileEdit, forward: bool) -> (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>) {
    use crate::ops::edit::Provenance;
    let mut moved = Vec::new();
    let mut deleted = Vec::new();
    match edit {
        FileEdit::Rename { dir, old, new } => {
            let (a, b) = (dir.join(old), dir.join(new));
            moved.push(if forward { (a, b) } else { (b, a) });
        }
        FileEdit::LinkReplaced {
            dir,
            old_name,
            new_name,
            ..
        } => {
            if old_name != new_name {
                let (a, b) = (dir.join(old_name), dir.join(new_name));
                moved.push(if forward { (a, b) } else { (b, a) });
            }
        }
        FileEdit::Trash { src } if forward => deleted.push(src.clone()),
        FileEdit::TrashBatch { srcs } if forward => deleted.extend(srcs.iter().cloned()),
        FileEdit::TrashExact { entries } if forward => {
            deleted.extend(entries.iter().map(|e| e.src.clone()));
        }
        FileEdit::Trash { .. } | FileEdit::TrashBatch { .. } | FileEdit::TrashExact { .. } => {}
        FileEdit::Job {
            kind: JobKind::Move,
            leaves,
            ..
        } => {
            for leaf in leaves {
                if forward {
                    moved.push((leaf.src.clone(), leaf.dst.clone()));
                } else if matches!(
                    leaf.provenance,
                    Provenance::Created | Provenance::Replaced { .. }
                ) {
                    moved.push((leaf.dst.clone(), leaf.src.clone()));
                }
            }
        }
        FileEdit::Job { leaves, .. } => {
            if !forward {
                deleted.extend(
                    leaves
                        .iter()
                        .filter(|l| matches!(l.provenance, Provenance::Created))
                        .map(|l| l.dst.clone()),
                );
            }
        }
        FileEdit::MkDir { path, .. }
        | FileEdit::Touch { path, .. }
        | FileEdit::PastedBytes { path, .. } => {
            if !forward {
                deleted.push(path.clone());
            }
        }
        FileEdit::Symlink { link_path, .. } | FileEdit::Hardlink { link_path, .. } => {
            if !forward {
                deleted.push(link_path.clone());
            }
        }
    }
    (moved, deleted)
}

fn shelf_after_reversal(c: &mut WindowCore, edit: &FileEdit, direction: Direction) {
    let taken = match edit {
        FileEdit::Job { shelf, .. } => shelf.clone(),
        _ => Vec::new(),
    };
    match direction {
        Direction::Undo => {
            shelf_follow_edit(c, edit, false);
            let back: Vec<PathBuf> = taken.into_iter().filter(|p| !c.shelf.contains(p)).collect();
            if !back.is_empty() {
                tracing::debug!(n = back.len(), "shelf: undo offers taken entries back");
                let window_id = c.window_id;
                c.emit(Event::ShelfRestore {
                    window_id,
                    paths: back,
                });
            }
        }
        Direction::Redo => {
            if !taken.is_empty() {
                shelf_apply(c, crate::ops::shelf::ShelfOp::Remove(taken));
            }
            shelf_follow_edit(c, edit, true);
        }
    }
}

fn shelf_follow_edit(c: &mut WindowCore, edit: &FileEdit, forward: bool) {
    let (moved, deleted) = edit_path_changes(edit, forward);
    if !moved.is_empty() || !deleted.is_empty() {
        shelf_apply(c, crate::ops::shelf::ShelfOp::Follow { moved, deleted });
    }
}

fn shelf_entries_under(shelf: &[PathBuf], sources: &[PathBuf]) -> Vec<PathBuf> {
    shelf
        .iter()
        .filter(|p| sources.iter().any(|s| p.starts_with(s)))
        .cloned()
        .collect()
}

fn sync_shelf(core: &Rc<RefCell<WindowCore>>, paths: Vec<PathBuf>) -> CommandResult {
    let mut c = core.borrow_mut();
    if c.shelf == paths {
        return CommandResult::Ok;
    }
    tracing::debug!(items = paths.len(), "shelf: synced from the store");
    c.shelf.clone_from(&paths);
    let window_id = c.window_id;
    c.emit(Event::ShelfChanged { window_id, paths });
    CommandResult::Ok
}

fn paste(core: &Rc<RefCell<WindowCore>>, destination: PathBuf) -> CommandResult {
    let clip = core.borrow().clipboard.clone();
    let Some(clip) = clip else {
        tracing::warn!("paste with empty clipboard");
        return CommandResult::error("clipboard is empty");
    };
    tracing::info!(
        "paste {:?}: {} item(s) → {}",
        clip.kind,
        clip.paths.len(),
        destination.display()
    );
    match clip.kind {
        ClipKind::Copy => copy(core, clip.paths, destination, ConflictPolicy::KeepBoth),
        ClipKind::Cut => mv(
            core,
            clip.paths,
            destination,
            ConflictPolicy::KeepBoth,
            true,
        ),
    }
}

fn rename(core: &Rc<RefCell<WindowCore>>, path: PathBuf, new_name: &str) -> CommandResult {
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return CommandResult::error("new name is empty");
    }
    let old = path.file_name().unwrap_or_default().to_owned();
    let new = std::ffi::OsString::from(new_name);
    if old == new {
        return CommandResult::Ok;
    }
    start_job(core, JobPlan::rename(path, new_name.to_string()))
}

fn mkdir(core: &Rc<RefCell<WindowCore>>, path: PathBuf) -> CommandResult {
    start_job(core, JobPlan::mkdir(path))
}

fn touch(core: &Rc<RefCell<WindowCore>>, path: PathBuf) -> CommandResult {
    start_job(core, JobPlan::touch(path))
}

fn symlink(core: &Rc<RefCell<WindowCore>>, target: PathBuf, link_path: PathBuf) -> CommandResult {
    start_job(core, JobPlan::symlink(target, link_path))
}

fn edit_link(
    core: &Rc<RefCell<WindowCore>>,
    link_path: PathBuf,
    old_target: PathBuf,
    new_link_path: PathBuf,
    new_target: PathBuf,
) -> CommandResult {
    if let Err(e) =
        crate::ops::link_edit::check_request(&link_path, &old_target, &new_link_path, &new_target)
    {
        return CommandResult::error(e);
    }
    start_job(
        core,
        JobPlan::edit_link(link_path, old_target, new_link_path, new_target),
    )
}

fn hardlink(core: &Rc<RefCell<WindowCore>>, target: PathBuf, link_path: PathBuf) -> CommandResult {
    start_job(core, JobPlan::hardlink(target, link_path))
}

fn paste_bytes(core: &Rc<RefCell<WindowCore>>, path: PathBuf, bytes: Vec<u8>) -> CommandResult {
    start_job(core, JobPlan::paste_bytes(path, bytes))
}

fn create_unique(
    core: &Rc<RefCell<WindowCore>>,
    dir: PathBuf,
    stem: String,
    kind: crate::core::UniqueCreateKind,
) -> CommandResult {
    if stem.is_empty() || stem == "." || stem == ".." || stem.contains('/') {
        return CommandResult::error("invalid new item name");
    }
    start_job(core, JobPlan::create_unique(dir, stem, kind))
}

#[cfg(any(feature = "gui", test))]
pub(crate) fn commit_navigate(core: &Rc<RefCell<WindowCore>>, resolved: PathBuf) -> CommandResult {
    let mut c = core.borrow_mut();
    c.tab_view_mut().cwd.clone_from(&resolved);
    let window_id = c.window_id;
    c.emit(Event::FolderChanged {
        window_id,
        path: resolved,
    });
    CommandResult::Ok
}

fn refresh(core: &Rc<RefCell<WindowCore>>) -> CommandResult {
    let c = core.borrow();
    let window_id = c.window_id;
    let path = c.tab_view().map_or_else(PathBuf::new, |t| t.cwd.clone());
    // debug, not info: the auto-refresh watcher fires this often. The GUI
    // already coalesces a storm into one dispatch (refresh_pending + debounce),
    // so one line per actual reload is the signal you want at DRAKE_LOG=debug.
    tracing::debug!("refresh: reloading {}", path.display());
    c.emit(Event::FolderRefreshed { window_id, path });
    CommandResult::Ok
}

fn set_view(core: &Rc<RefCell<WindowCore>>, kind: ViewKind) -> CommandResult {
    let mut c = core.borrow_mut();
    if c.tab_view_mut().view == kind {
        return CommandResult::Ok;
    }
    c.tab_view_mut().view = kind;
    let window_id = c.window_id;
    c.emit(Event::ViewChanged { window_id, kind });
    CommandResult::Ok
}

fn set_flat_view(core: &Rc<RefCell<WindowCore>>, on: bool) -> CommandResult {
    let mut c = core.borrow_mut();
    if c.tab_view_mut().flat == on {
        return CommandResult::Ok;
    }
    c.tab_view_mut().flat = on;
    let window_id = c.window_id;
    c.emit(Event::FlatViewChanged { window_id, on });
    CommandResult::Ok
}

fn focus_file(core: &Rc<RefCell<WindowCore>>, path: PathBuf) -> CommandResult {
    let mut c = core.borrow_mut();
    c.tab_view_mut().selection = vec![path.clone()];
    let window_id = c.window_id;
    c.emit(Event::SelectionChanged {
        window_id,
        paths: vec![path],
    });
    CommandResult::Ok
}

fn set_selection(core: &Rc<RefCell<WindowCore>>, paths: Vec<PathBuf>) -> CommandResult {
    let mut c = core.borrow_mut();
    c.tab_view_mut().selection.clone_from(&paths);
    let window_id = c.window_id;
    c.emit(Event::SelectionChanged { window_id, paths });
    CommandResult::Ok
}

fn start_mode() -> ModeId {
    let name = crate::config::get().drake.mode.clone();
    DRAKE
        .mode(&name)
        .or_else(|| DRAKE.first_mode())
        .unwrap_or(ModeId(0))
}

fn mode_transition(core: &Rc<RefCell<WindowCore>>, action: &str) -> CommandResult {
    let mut c = core.borrow_mut();
    let from = c.mode;
    let from_name = DRAKE.mode_def(from).name;
    let Some(to) = DRAKE
        .declared(action)
        .and_then(|a| DRAKE.transition(from, a))
    else {
        tracing::debug!(target: "drake::mode", action, from = from_name, "mode: transition refused");
        return CommandResult::error(crate::strings::msg_mode_transition_refused(
            action, from_name,
        ));
    };
    c.mode = to;
    let to_name = DRAKE.mode_def(to).name;
    tracing::debug!(target: "drake::mode", action, from = from_name, to = to_name, "mode: changed");
    let window_id = c.window_id;
    c.emit(Event::ModeChanged {
        window_id,
        from: from_name.to_string(),
        to: to_name.to_string(),
    });
    CommandResult::Ok
}

impl WindowCore {
    fn fence(&self) -> crate::ops::history::Fence {
        crate::ops::history::Fence {
            reversal_running: self.jobs.reversal_active(),
            pending: self.pending_reversal.as_ref().map(|(pin, _)| pin.clone()),
        }
    }

    /// The information a finished reversal leaves for the window's status
    /// bar, taken once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
}

/// What an undo request does now.
#[derive(Debug)]
pub enum UndoStep {
    /// Decided: a reversal started, or the reason none did.
    Done(CommandResult),
    /// Job `job` (entry `seq`) started less than the job-row grace ago; ask
    /// again once it finishes or at `until`, whichever comes first.
    Wait {
        job: Uuid,
        seq: u64,
        until: std::time::Instant,
    },
}

fn job_grace() -> std::time::Duration {
    std::time::Duration::from_millis(crate::config::get().jobs_bar.job_grace_ms)
}

fn conflict_of(edit: &FileEdit) -> Option<crate::write_lock::Conflict> {
    crate::WRITE_LOCK.conflict(&edit.claims(), None)
}

/// Plans an undo at `now` and starts it, or says why not, or asks the caller
/// to wait for a job younger than the job-row grace.
pub fn request_undo(core: &Rc<RefCell<WindowCore>>, now: std::time::Instant) -> UndoStep {
    let window_id = core.borrow().window_id;
    let _span = tracing::info_span!("dispatch", window_id).entered();
    let plan = {
        let c = core.borrow();
        crate::ops::history::plan_undo(&c.undo, &c.fence(), &conflict_of, now, job_grace())
    };
    log_decision(Direction::Undo, &plan);
    match plan {
        crate::ops::history::Plan::Wait { job, seq, until } => UndoStep::Wait { job, seq, until },
        other => UndoStep::Done(reversal_from_plan(core, Direction::Undo, other)),
    }
}

/// Plans a redo and starts it, or says why not. A redo never waits.
pub fn request_redo(core: &Rc<RefCell<WindowCore>>) -> CommandResult {
    let window_id = core.borrow().window_id;
    let _span = tracing::info_span!("dispatch", window_id).entered();
    let plan = {
        let c = core.borrow();
        crate::ops::history::plan_redo(&c.undo, &c.fence(), &conflict_of)
    };
    log_decision(Direction::Redo, &plan);
    reversal_from_plan(core, Direction::Redo, plan)
}

/// The core alone cannot wait: a young job reads as still running, so no
/// older entry is undone in its place.
fn undo(core: &Rc<RefCell<WindowCore>>) -> CommandResult {
    match request_undo(core, std::time::Instant::now()) {
        UndoStep::Done(result) => result,
        UndoStep::Wait { seq, .. } => {
            let label = core
                .borrow()
                .undo
                .running_at(seq)
                .map_or_default(|r| r.label.clone());
            CommandResult::Text {
                text: crate::strings::msg_nothing_to_undo_yet(&label),
            }
        }
    }
}

fn redo(core: &Rc<RefCell<WindowCore>>) -> CommandResult {
    request_redo(core)
}

fn log_decision(direction: Direction, plan: &crate::ops::history::Plan) {
    use crate::ops::history::Plan;
    match plan {
        Plan::Target { seq, skipped } => {
            let decision = if skipped.is_empty() { "target" } else { "skip" };
            tracing::info!(target: "drake::undo", decision, ?direction, target_seq = seq, ?skipped, "undo decision");
        }
        Plan::Wait { job, seq, until } => {
            let ms = until
                .saturating_duration_since(std::time::Instant::now())
                .as_millis();
            tracing::info!(target: "drake::undo", decision = "wait", ?direction, cause = %job, waiting_for_seq = seq, at_most_ms = ms, "undo decision");
        }
        Plan::Refuse { seq, conflict: c } => {
            tracing::info!(target: "drake::undo", decision = "refuse", ?direction, target_seq = seq, cause = %c.job, kind = %c.kind,
                path = %c.path.display(), claimed = %c.claimed.display(), claimed_access = ?c.claimed_access, "undo decision");
        }
        Plan::Nothing { running } => {
            tracing::info!(target: "drake::undo", decision = "nothing", ?direction, running = ?running, "undo decision");
        }
        Plan::Fenced(reason) => {
            tracing::info!(target: "drake::undo", decision = "fenced", ?direction, cause = ?reason, "undo decision");
        }
    }
}

fn reversal_from_plan(
    core: &Rc<RefCell<WindowCore>>,
    direction: Direction,
    plan: crate::ops::history::Plan,
) -> CommandResult {
    use crate::ops::history::{Fenced, Plan};
    match plan {
        Plan::Target { seq, skipped } => start_reversal(core, direction, seq, skipped),
        Plan::Nothing {
            running: Some(label),
        } if direction == Direction::Undo => CommandResult::Text {
            text: crate::strings::msg_nothing_to_undo_yet(&label),
        },
        Plan::Nothing { .. } | Plan::Wait { .. } => CommandResult::Text {
            text: match direction {
                Direction::Undo => crate::strings::MSG_NOTHING_LEFT_TO_UNDO,
                Direction::Redo => crate::strings::MSG_NOTHING_LEFT_TO_REDO,
            }
            .into(),
        },
        Plan::Refuse { seq, conflict } => {
            let edit = core.borrow().undo.edit_at(seq).cloned();
            refusal(direction, edit.as_ref(), &conflict)
        }
        Plan::Fenced(Fenced::ReversalRunning) => {
            CommandResult::error(crate::strings::MSG_UNDO_REDO_IN_PROGRESS)
        }
        Plan::Fenced(Fenced::PendingOtherDirection) => {
            CommandResult::error("Resolve the pending reversal before changing direction")
        }
    }
}

/// The refusal of an undo or redo of `edit` whose paths a running job uses.
fn refusal(
    direction: Direction,
    edit: Option<&FileEdit>,
    conflict: &crate::write_lock::Conflict,
) -> CommandResult {
    let what = edit.map_or_default(ToString::to_string);
    CommandResult::error(match direction {
        Direction::Undo => crate::strings::msg_cant_undo(&what, &conflict.label, &conflict.claimed),
        Direction::Redo => crate::strings::msg_cant_redo(&what, &conflict.label, &conflict.claimed),
    })
}

fn start_reversal(
    core: &Rc<RefCell<WindowCore>>,
    direction: Direction,
    target: u64,
    skipped: Vec<u64>,
) -> CommandResult {
    let retry = core.borrow().pending_reversal.as_ref().map(|(_, id)| *id);
    let Some(edit) = core.borrow().undo.edit_at(target).cloned() else {
        tracing::warn!(target: "drake::undo", target_seq = target, ?direction, "the planned target is not a finished entry");
        return CommandResult::error(match direction {
            Direction::Undo => crate::strings::MSG_NOTHING_LEFT_TO_UNDO,
            Direction::Redo => crate::strings::MSG_NOTHING_LEFT_TO_REDO,
        });
    };
    let paths = edit.lock_paths();
    let id = next_job_id();
    let verb = match direction {
        Direction::Undo => "undo",
        Direction::Redo => "redo",
    };
    let holder = crate::write_lock::Holder {
        kind: verb.into(),
        label: format!("{verb} of {edit}"),
    };
    if let Err(conflict) = crate::WRITE_LOCK.try_register_reversal(id, &edit.claims(), holder) {
        tracing::info!(target: "drake::undo", decision = "refuse", ?direction, target_seq = target,
            cause = %conflict.job, kind = %conflict.kind, path = %conflict.path.display(),
            claimed = %conflict.claimed.display(), "undo decision at registration");
        return refusal(direction, Some(&edit), &conflict);
    }
    let kind = match &edit {
        FileEdit::Job {
            kind: JobKind::Copy,
            ..
        } => CoreJobKind::Copy,
        FileEdit::Job {
            kind: JobKind::Move,
            ..
        } => CoreJobKind::Move,
        FileEdit::Trash { .. } | FileEdit::TrashBatch { .. } | FileEdit::TrashExact { .. } => {
            CoreJobKind::Trash
        }
        _ => CoreJobKind::Mutate,
    };
    let mut c = core.borrow_mut();
    c.jobs.spawn_reversal(id, direction, kind, edit, retry);
    c.reversal_pin = Some((
        id,
        crate::ops::history::Pin {
            direction,
            target,
            skipped,
        },
    ));
    let window_id = c.window_id;
    c.emit(Event::JobStarted {
        window_id,
        id,
        kind,
        sources: paths,
        destination: None,
    });
    CommandResult::JobStarted { id }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn forward_operations_report_what_they_committed() {
        let leaves = [ops_edit::Leaf::created(p("/a/x"), p("/b/x"))];
        assert_eq!(
            job_changes(CoreJobKind::Move, &leaves, &[p("/b/x")]),
            [
                PathChange::Left { path: p("/a/x") },
                PathChange::Created { path: p("/b/x") }
            ],
            "a move: the source leaves, distinct from a rename"
        );
        assert_eq!(
            job_changes(CoreJobKind::Copy, &leaves, &[p("/b/x")]),
            [PathChange::Created { path: p("/b/x") }]
        );
        assert_eq!(
            job_changes(CoreJobKind::Delete, &[], &[p("/a/y")]),
            [PathChange::Left { path: p("/a/y") }]
        );
        use crate::core::effect::MutationCommit as MC;
        assert_eq!(
            mutation_changes(&MC::Rename {
                dir: p("/d"),
                old: "a".into(),
                new: "b".into()
            }),
            [PathChange::Renamed {
                from: p("/d/a"),
                to: p("/d/b")
            }]
        );
        assert_eq!(
            mutation_changes(&MC::Trash {
                srcs: vec![p("/d/t")]
            }),
            [PathChange::Left { path: p("/d/t") }]
        );
        assert_eq!(
            mutation_changes(&MC::Touch { path: p("/d/n") }),
            [PathChange::Created { path: p("/d/n") }]
        );
    }

    #[test]
    fn a_reversal_reports_the_inverse_and_restores_only_by_undo() {
        let rename = FileEdit::Rename {
            dir: p("/d"),
            old: "a".into(),
            new: "b".into(),
        };
        assert_eq!(
            reversal_changes(&rename, true),
            [PathChange::Renamed {
                from: p("/d/b"),
                to: p("/d/a")
            }]
        );
        assert_eq!(
            reversal_changes(&rename, false),
            [PathChange::Renamed {
                from: p("/d/a"),
                to: p("/d/b")
            }]
        );
        let trash = FileEdit::TrashBatch {
            srcs: vec![p("/d/t"), p("/d/u")],
        };
        assert_eq!(
            reversal_changes(&trash, true),
            [
                PathChange::Restored {
                    path: p("/d/t"),
                    subtree_complete: true
                },
                PathChange::Restored {
                    path: p("/d/u"),
                    subtree_complete: true
                }
            ]
        );
        assert_eq!(
            reversal_changes(&trash, false),
            [
                PathChange::Left { path: p("/d/t") },
                PathChange::Left { path: p("/d/u") }
            ]
        );
        let moved = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![ops_edit::Leaf::created(p("/a/x"), p("/b/x"))],
            staging: p("/s"),
            shelf: Vec::new(),
        };
        assert_eq!(
            reversal_changes(&moved, true),
            [
                PathChange::Left { path: p("/b/x") },
                PathChange::Restored {
                    path: p("/a/x"),
                    subtree_complete: true
                }
            ]
        );
        assert_eq!(
            reversal_changes(&moved, false),
            [
                PathChange::Left { path: p("/a/x") },
                PathChange::Created { path: p("/b/x") }
            ]
        );
        let touched = FileEdit::Touch {
            path: p("/d/n"),
            created: std::cell::Cell::new(true),
        };
        assert_eq!(
            reversal_changes(&touched, true),
            [PathChange::Left { path: p("/d/n") }]
        );
        assert_eq!(
            reversal_changes(&touched, false),
            [PathChange::Created { path: p("/d/n") }],
            "a redo creates, never restores"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nonexistent_dir() -> PathBuf {
        PathBuf::from("/drake-test-does-not-exist-xyz/subdir")
    }

    #[test]
    fn a_snapshot_names_the_tab_it_describes() {
        let core = WindowCore::with_tab(0, PathBuf::from("/a"), 1);
        core.borrow_mut()
            .open_tab(2, TabView::new(PathBuf::from("/b")));
        let shown = core.borrow().snapshot();
        assert_eq!((shown.tab, shown.cwd), (1, PathBuf::from("/a")));
        let named = core.borrow().snapshot_of(2).expect("tab 2 is open");
        assert_eq!((named.tab, named.cwd), (2, PathBuf::from("/b")));
        assert!(core.borrow().snapshot_of(3).is_none(), "no fallback");
    }

    #[test]
    fn a_closed_tab_is_known_as_closed_until_it_reopens() {
        let core = WindowCore::with_tab(0, PathBuf::from("/a"), 1);
        core.borrow_mut()
            .open_tab(2, TabView::new(PathBuf::from("/b")));
        assert!(!core.borrow().tab_was_closed(2), "an open tab");
        assert!(!core.borrow().tab_was_closed(9), "never a tab here");
        core.borrow_mut().close_tab(2);
        assert!(core.borrow().tab_was_closed(2));
        core.borrow_mut()
            .open_tab(2, TabView::new(PathBuf::from("/b")));
        assert!(!core.borrow().tab_was_closed(2), "reopened");
        core.borrow_mut().close_tab(1);
        assert!(
            !core.borrow().tab_was_closed(1),
            "the shown tab's mirror stays"
        );
    }

    #[test]
    fn only_the_newest_closed_ids_are_remembered() {
        let max = crate::tuning::tabs::RETIRED_IDS_MAX as u64;
        let core = WindowCore::with_tab(0, PathBuf::from("/a"), 1);
        for id in 2..=max + 2 {
            core.borrow_mut()
                .open_tab(id, TabView::new(PathBuf::from("/b")));
            core.borrow_mut().close_tab(id);
        }
        assert!(!core.borrow().tab_was_closed(2), "the oldest is dropped");
        assert!(core.borrow().tab_was_closed(3));
        assert!(core.borrow().tab_was_closed(max + 2));
    }

    #[test]
    fn mode_transitions_follow_the_table() {
        let core = WindowCore::new(0, PathBuf::from("/tmp"));
        let mut rx = core.borrow().subscribe();
        let transition = |action: &str| {
            dispatch(
                &core,
                Command::ModeTransition {
                    window_id: 0,
                    action: action.into(),
                },
            )
        };
        assert_eq!(core.borrow().snapshot().mode, "shallow");
        assert!(matches!(
            transition("mode.normal-shallow"),
            CommandResult::Error { .. }
        ));
        assert!(rx.try_recv().is_err(), "a refused transition emits nothing");
        assert_eq!(core.borrow().snapshot().mode, "shallow");
        assert!(matches!(
            transition("mode.shallow-normal"),
            CommandResult::Ok
        ));
        assert_eq!(core.borrow().snapshot().mode, "normal");
        match rx.try_recv().map(|e| e.event) {
            Ok(Event::ModeChanged { from, to, .. }) => {
                assert_eq!((from.as_str(), to.as_str()), ("shallow", "normal"));
            }
            other => panic!("expected ModeChanged, got {other:?}"),
        }
        assert!(matches!(
            transition("mode.shallow-normal"),
            CommandResult::Error { .. }
        ));
        assert!(matches!(
            transition("view.refresh"),
            CommandResult::Error { .. }
        ));
        assert!(matches!(
            transition("no.such.action"),
            CommandResult::Error { .. }
        ));
        assert_eq!(core.borrow().snapshot().mode, "normal");
        assert!(matches!(
            transition("mode.normal-shallow"),
            CommandResult::Ok
        ));
        assert_eq!(core.borrow().snapshot().mode, "shallow");
    }

    #[test]
    fn navigate_already_resolved_skips_reprobe_and_commits() {
        let core = WindowCore::new(0, PathBuf::from("/tmp"));
        let mut rx = core.borrow().subscribe();
        let target = nonexistent_dir();

        let res = commit_navigate(&core, target.clone());

        assert!(
            matches!(res, CommandResult::Ok),
            "pre-resolved navigate must commit"
        );
        assert_eq!(
            core.borrow().snapshot().cwd,
            target,
            "cwd must be the trusted path, unre-probed"
        );
        match rx.try_recv().map(|e| e.event) {
            Ok(Event::FolderChanged { path, .. }) => assert_eq!(path, target),
            other => panic!("expected FolderChanged, got {other:?}"),
        }
    }

    #[test]
    fn navigate_unresolved_rejects_bad_path_and_stays_put() {
        let core = WindowCore::new(0, PathBuf::from("/tmp"));
        let mut rx = core.borrow().subscribe();

        let res = dispatch(
            &core,
            Command::Navigate {
                tab: None,
                window_id: 0,
                path: nonexistent_dir(),
                already_resolved: false,
            },
        );

        assert!(
            matches!(res, CommandResult::Error { .. }),
            "unresolved navigate to a bad path must error"
        );
        assert_eq!(
            core.borrow().snapshot().cwd,
            PathBuf::from("/tmp"),
            "cwd must not move on a failed navigate"
        );
        assert!(
            rx.try_recv().is_err(),
            "no FolderChanged should fire on a failed navigate"
        );
        let forged = dispatch(
            &core,
            Command::Navigate {
                tab: None,
                window_id: 0,
                path: nonexistent_dir(),
                already_resolved: true,
            },
        );
        assert!(matches!(forged, CommandResult::Error { .. }));
        assert!(
            rx.try_recv().is_err(),
            "wire flags cannot bypass the asynchronous probe"
        );
    }

    #[test]
    fn an_invalid_link_edit_is_refused_before_any_job() {
        let core = WindowCore::new(0, PathBuf::from("/tmp"));
        let edit = |new_link: &str, new_target: &str| Command::EditLink {
            window_id: 0,
            link_path: PathBuf::from("/tmp/a"),
            old_target: PathBuf::from("t"),
            new_link_path: PathBuf::from(new_link),
            new_target: PathBuf::from(new_target),
        };
        for (cmd, why) in [
            (edit("/var/a", "u"), "another folder"),
            (edit("/tmp/a", "t"), "no change"),
            (edit("/tmp/b", ""), "empty target"),
        ] {
            assert!(
                matches!(dispatch(&core, cmd), CommandResult::Error { .. }),
                "{why}"
            );
        }
        assert!(
            core.borrow().jobs.is_empty(),
            "a refused edit started a job"
        );
    }

    #[test]
    fn navigate_deserializes_without_already_resolved_as_false() {
        let json = r#"{"op":"navigate","window_id":0,"path":"/tmp"}"#;
        let cmd: Command = serde_json::from_str(json)
            .expect("a navigate message without already_resolved must parse");
        match cmd {
            Command::Navigate {
                already_resolved,
                path,
                ..
            } => {
                assert!(!already_resolved, "absent field must default to false");
                assert_eq!(path, PathBuf::from("/tmp"));
            }
            other => panic!("expected Navigate, got {other:?}"),
        }
    }

    use crate::core::effect::MutationCommit;
    use crate::core::event::{FileOp, JobResult};

    #[test]
    fn reversal_locks_and_folds_terminal_results() {
        use crate::ops::history::Breakage;
        use crate::ops::jobs::WorkerOutcome;
        let base = crate::scratch::Scratch::new("drake-reversal");
        let path = base.join("created");
        std::fs::create_dir_all(&path).unwrap();
        crate::ops::recovery::set_jobs_base_for_test(base.join("data"));
        let core = WindowCore::new(0, base.to_path_buf());
        core.borrow_mut().undo.record(FileEdit::MkDir {
            path: path.clone(),
            created: std::cell::Cell::new(true),
        });
        let reverted = |breakage, retry| WorkerOutcome::Reverted {
            breakage,
            message: None,
            edit: None,
            retry,
            ack: None,
        };

        let CommandResult::JobStarted { id } = undo(&core) else {
            panic!("undo must be asynchronous");
        };
        assert!(crate::WRITE_LOCK.is_blocked(std::slice::from_ref(&path)));
        assert!(matches!(
            handle_job_finished(&core, id, reverted(Breakage::None, None)),
            Some(JobResult::Ok)
        ));
        assert!(!crate::WRITE_LOCK.is_blocked(std::slice::from_ref(&path)));
        assert!(core.borrow().jobs.is_empty());
        assert_eq!(core.borrow().undo.len(), 0);

        let CommandResult::JobStarted { id } = redo(&core) else {
            panic!("redo must be asynchronous");
        };
        assert!(matches!(
            handle_job_finished(&core, id, reverted(Breakage::None, None)),
            Some(JobResult::Ok)
        ));
        assert_eq!(core.borrow().undo.len(), 1);

        let CommandResult::JobStarted { id } = undo(&core) else {
            panic!("undo must start");
        };
        assert!(matches!(
            handle_job_finished(&core, id, reverted(Breakage::Transient, Some(id))),
            Some(JobResult::Failed { .. })
        ));
        assert_eq!(core.borrow().undo.len(), 1);
        assert!(
            core.borrow().pending_reversal.is_some(),
            "a transient retained failure fences until resolved"
        );
        assert!(!crate::WRITE_LOCK.is_blocked(&[path]));
        drop(base);
    }

    #[test]
    fn reversal_cancel_keeps_the_cursor_and_folds_the_original_edit() {
        use crate::ops::history::Breakage;
        use crate::ops::jobs::WorkerOutcome;
        let base = crate::scratch::Scratch::new("drake-reversal-cancel");
        let path = base.join("created");
        std::fs::create_dir_all(&path).unwrap();
        crate::ops::recovery::set_jobs_base_for_test(base.join("data"));
        let core = WindowCore::new(0, base.to_path_buf());
        core.borrow_mut().undo.record(FileEdit::MkDir {
            path: path.clone(),
            created: std::cell::Cell::new(true),
        });
        let original = base.join("original");

        let CommandResult::JobStarted { id } = undo(&core) else {
            panic!("undo must start");
        };
        handle_job_finished(
            &core,
            id,
            WorkerOutcome::Reverted {
                breakage: Breakage::Transient,
                message: None,
                edit: None,
                retry: Some(id),
                ack: None,
            },
        );
        assert!(core.borrow().pending_reversal.is_some());

        let mut rx = core.borrow().subscribe();
        let CommandResult::JobStarted { id } = undo(&core) else {
            panic!("retry must start");
        };
        let cancelled = WorkerOutcome::ReversalCancelled {
            edit: FileEdit::MkDir {
                path: original.clone(),
                created: std::cell::Cell::new(true),
            },
            ack: None,
        };
        assert!(matches!(
            handle_job_finished(&core, id, cancelled),
            Some(JobResult::Cancelled)
        ));
        assert_eq!(core.borrow().undo.len(), 1, "the cursor stays");
        assert!(
            core.borrow().pending_reversal.is_none(),
            "a completed cancel resolves the journal"
        );
        assert!(
            matches!(core.borrow().undo.peek_undo(), Some(FileEdit::MkDir { path, .. }) if *path == original)
        );
        assert!(!crate::WRITE_LOCK.is_blocked(std::slice::from_ref(&path)));
        let events = drain(&mut rx);
        assert!(
            !events.iter().any(|e| matches!(e, Event::UndoMoved { .. })),
            "history did not move"
        );
        assert!(
            events.iter().any(|e| matches!(e, Event::FileOpDone { .. })),
            "views refresh"
        );
        let finished: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Event::JobFinished { result, .. } => Some(result.clone()),
                _ => None,
            })
            .collect();
        assert!(
            matches!(finished.as_slice(), [JobResult::Cancelled]),
            "{finished:?}"
        );
        drop(base);
    }

    fn drain(rx: &mut tokio::sync::broadcast::Receiver<CoreEvent>) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev.event);
        }
        out
    }

    /// A job of kind `kind` running for a while, with `claims`, as `start_job`
    /// registers it, without a worker.
    fn running_job(
        core: &Rc<RefCell<WindowCore>>,
        kind: CoreJobKind,
        label: &str,
        claims: &[crate::write_lock::Claim],
    ) -> Uuid {
        let id = Uuid::new_v4();
        let holder = crate::write_lock::Holder {
            kind: "copy".into(),
            label: label.into(),
        };
        assert!(crate::WRITE_LOCK.try_register_claimed(id, &[], claims, holder));
        let mut c = core.borrow_mut();
        c.jobs.track_synthetic(id, kind);
        let started = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(5))
            .unwrap_or_else(std::time::Instant::now);
        c.undo.start_entry(id, label.into(), started);
        id
    }

    #[test]
    fn undo_skips_a_running_copy_and_its_finish_stays_undoable_in_place() {
        use crate::ops::history::Breakage;
        use crate::write_lock::Claim;
        let base = crate::scratch::Scratch::new("drake-undo-skip");
        crate::ops::recovery::set_jobs_base_for_test(base.join("data"));
        let made = base.join("made");
        std::fs::create_dir_all(&made).unwrap();
        let core = WindowCore::new(0, base.to_path_buf());
        core.borrow_mut().undo.record(FileEdit::MkDir {
            path: made.clone(),
            created: std::cell::Cell::new(true),
        });
        let (src, dst) = (base.join("src"), base.join("dst/src"));
        let copy = running_job(
            &core,
            CoreJobKind::Copy,
            "Copy src to dst",
            &[Claim::read(&src), Claim::write(&dst)],
        );

        let CommandResult::JobStarted { id } = undo(&core) else {
            panic!("the undo starts beside the running copy");
        };
        assert!(crate::WRITE_LOCK.is_blocked(std::slice::from_ref(&made)));
        let copy_seq = core
            .borrow()
            .undo
            .running_seq(copy)
            .expect("a running entry");
        let mut rx = core.borrow().subscribe();
        let leaf = ops_edit::Leaf::created(src.clone(), dst.clone());
        handle_job_finished(
            &core,
            copy,
            WorkerOutcome::Ok {
                committed: vec![dst.clone()],
                leaves: vec![leaf],
                staging: base.join("staging"),
                ack: None,
            },
        );
        assert_eq!(
            core.borrow().undo.len(),
            2,
            "the copy finished during the undo"
        );
        let events = drain(&mut rx);
        let done = events.iter().position(
            |e| matches!(e, Event::FileOpDone { edit: Some(r), .. } if r.seq == copy_seq),
        );
        let finished = events
            .iter()
            .position(|e| matches!(e, Event::JobFinished { id: j, .. } if *j == copy));
        assert!(
            done.is_some() && done < finished,
            "a transfer that finishes during a reversal folds into its entry first: {events:?}"
        );
        handle_job_finished(
            &core,
            id,
            WorkerOutcome::Reverted {
                breakage: Breakage::None,
                message: None,
                edit: None,
                retry: None,
                ack: None,
            },
        );
        assert_eq!(core.borrow().undo.len(), 1, "only the copy is left to undo");
        let notice = core.borrow_mut().take_notice().expect("a notice");
        assert!(notice.starts_with("Undid mkdir"), "{notice}");
        assert!(notice.ends_with("1 running operation skipped"), "{notice}");
        let history = core.borrow().undo.display().to_string();
        assert!(
            history.lines().nth(1).is_some_and(|l| l.contains("copy")),
            "{history}"
        );
        drop(base);
    }

    #[test]
    fn undo_is_refused_while_a_running_job_reads_its_paths() {
        use crate::write_lock::Claim;
        let base = crate::scratch::Scratch::new("drake-undo-refused");
        let core = WindowCore::new(0, base.to_path_buf());
        core.borrow_mut().undo.record(FileEdit::Rename {
            dir: base.to_path_buf(),
            old: "A".into(),
            new: "B".into(),
        });
        let b = base.join("B");
        let copy = running_job(
            &core,
            CoreJobKind::Copy,
            "Copy B to dst",
            &[Claim::read(&b), Claim::write(base.join("dst/B"))],
        );
        let CommandResult::Error { message } = undo(&core) else {
            panic!("the undo is refused");
        };
        assert!(message.starts_with("Can't undo rename"), "{message}");
        assert!(
            message.ends_with(&format!("Copy B to dst is using {}", b.display())),
            "{message}"
        );
        assert!(
            !crate::WRITE_LOCK.is_blocked(&[base.join("A")]),
            "nothing registered"
        );
        assert_eq!(core.borrow().undo.len(), 1, "nothing changed");
        crate::WRITE_LOCK.release_job(copy);
        drop(base);
    }

    #[test]
    fn an_unknown_outcome_becomes_a_barrier_and_a_cancel_leaves_no_entry() {
        let core = WindowCore::new(0, PathBuf::from("/tmp"));
        core.borrow_mut().undo.record(FileEdit::MkDir {
            path: PathBuf::from("/tmp/drake-test-never-made"),
            created: std::cell::Cell::new(true),
        });
        let cancelled = running_job(&core, CoreJobKind::Copy, "Copy a", &[]);
        handle_job_finished(&core, cancelled, WorkerOutcome::Cancelled);
        assert_eq!(core.borrow().undo.len(), 1);
        assert!(!core.borrow().undo.display().to_string().contains("Copy a"));

        let unknown = running_job(&core, CoreJobKind::Mutate, "Change x", &[]);
        handle_job_finished(
            &core,
            unknown,
            WorkerOutcome::Failed {
                message: "rename timed out; outcome unknown".into(),
                no_trash: false,
                known: false,
            },
        );
        assert_eq!(core.borrow().undo.len(), 0, "the barrier stops undo");
        assert!(core
            .borrow()
            .undo
            .display()
            .to_string()
            .contains("Change x (outcome unknown)"));
        assert!(matches!(undo(&core), CommandResult::Text { .. }));
    }

    #[test]
    fn a_young_running_job_reads_as_still_running_without_the_window() {
        let core = WindowCore::new(0, PathBuf::from("/tmp"));
        core.borrow_mut().undo.record(FileEdit::MkDir {
            path: PathBuf::from("/tmp/drake-test-never-made-2"),
            created: std::cell::Cell::new(true),
        });
        let id = Uuid::new_v4();
        core.borrow_mut()
            .jobs
            .track_synthetic(id, CoreJobKind::Mutate);
        core.borrow_mut()
            .undo
            .start_entry(id, "Change y".into(), std::time::Instant::now());
        match request_undo(&core, std::time::Instant::now()) {
            UndoStep::Wait { job, .. } => assert_eq!(job, id),
            UndoStep::Done(other) => panic!("expected a wait, got {other:?}"),
        }
        let CommandResult::Text { text } = undo(&core) else {
            panic!("a text");
        };
        assert_eq!(text, "Nothing to undo yet: Change y is still running");
    }

    #[test]
    fn partial_trash_records_committed_subset_and_reports_partial() {
        let core = WindowCore::new(0, PathBuf::from("/tmp"));
        let mut rx = core.borrow().subscribe();
        let id = Uuid::new_v4();
        core.borrow_mut()
            .jobs
            .track_synthetic(id, CoreJobKind::Mutate);

        let before = core.borrow().snapshot().undo_depth;
        handle_job_finished(
            &core,
            id,
            WorkerOutcome::Mutated {
                commit: MutationCommit::Trash {
                    srcs: vec![PathBuf::from("/a/x")],
                },
                error: Some("could not trash 2 items".into()),
                no_trash: true,
            },
        );

        assert_eq!(
            core.borrow().snapshot().undo_depth,
            before + 1,
            "committed subset must be undoable"
        );

        let events = drain(&mut rx);
        let done = events
            .iter()
            .find_map(|e| match e {
                Event::FileOpDone { op, paths, .. } => Some((op, paths)),
                _ => None,
            })
            .expect("FileOpDone must fire");
        assert_eq!(*done.0, FileOp::Trash);
        assert_eq!(
            *done.1,
            vec![PathBuf::from("/a/x")],
            "only the committed path is reported"
        );

        assert!(
            events.iter().any(|e| matches!(e, Event::UndoMoved { .. })),
            "UndoMoved must fire"
        );

        let finished = events
            .iter()
            .find_map(|e| match e {
                Event::JobFinished { result, .. } => Some(result),
                _ => None,
            })
            .expect("JobFinished must fire");
        match finished {
            JobResult::Partial {
                trashed,
                message,
                no_trash,
            } => {
                assert_eq!(*trashed, 1);
                assert_eq!(message, "could not trash 2 items");
                assert!(*no_trash, "the no-trash kind reaches the GUI");
            }
            other => panic!("expected Partial, got {other:?}"),
        }
    }

    #[test]
    fn full_trash_records_all_and_reports_ok() {
        let core = WindowCore::new(0, PathBuf::from("/tmp"));
        let mut rx = core.borrow().subscribe();
        let id = Uuid::new_v4();
        core.borrow_mut()
            .jobs
            .track_synthetic(id, CoreJobKind::Mutate);

        let before = core.borrow().snapshot().undo_depth;
        handle_job_finished(
            &core,
            id,
            WorkerOutcome::Mutated {
                commit: MutationCommit::Trash {
                    srcs: vec![PathBuf::from("/a/x"), PathBuf::from("/a/y")],
                },
                error: None,
                no_trash: false,
            },
        );

        assert_eq!(core.borrow().snapshot().undo_depth, before + 1);
        let events = drain(&mut rx);
        let done_paths = events
            .iter()
            .find_map(|e| match e {
                Event::FileOpDone { paths, .. } => Some(paths.clone()),
                _ => None,
            })
            .expect("FileOpDone must fire");
        assert_eq!(
            done_paths,
            vec![PathBuf::from("/a/x"), PathBuf::from("/a/y")]
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::JobFinished {
                    result: JobResult::Ok,
                    ..
                }
            )),
            "a clean trash reports Ok, not Partial"
        );
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn move_job(taken: Vec<PathBuf>) -> FileEdit {
        ops_edit::job_edit(
            JobKind::Move,
            vec![ops_edit::Leaf::created(p("/src/a"), p("/z/a"))],
            p("/staging"),
            taken,
        )
    }

    #[test]
    fn undo_merges_into_a_refilled_shelf() {
        let core = WindowCore::new(0, p("/tmp"));
        let mut rx = core.borrow().subscribe();
        core.borrow_mut().shelf = vec![p("/c"), p("/z/a")];
        shelf_after_reversal(
            &mut core.borrow_mut(),
            &move_job(vec![p("/src/a"), p("/src/b")]),
            Direction::Undo,
        );
        assert_eq!(
            core.borrow().shelf,
            vec![p("/c"), p("/src/a")],
            "the moved file's entry followed it back"
        );
        let offered = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|e| match e.event {
            Event::ShelfRestore { paths, .. } => Some(paths),
            _ => None,
        });
        assert_eq!(
            offered,
            Some(vec![p("/src/b")]),
            "only what the shelf lacks is offered back"
        );
    }

    #[test]
    fn redo_takes_again_then_follows() {
        let core = WindowCore::new(0, p("/tmp"));
        core.borrow_mut().shelf = vec![p("/src/a"), p("/c")];
        shelf_after_reversal(
            &mut core.borrow_mut(),
            &move_job(vec![p("/src/a")]),
            Direction::Redo,
        );
        assert_eq!(core.borrow().shelf, vec![p("/c")]);
        core.borrow_mut().shelf = vec![p("/src/a")];
        shelf_after_reversal(
            &mut core.borrow_mut(),
            &move_job(Vec::new()),
            Direction::Redo,
        );
        assert_eq!(core.borrow().shelf, vec![p("/z/a")]);
    }

    #[test]
    fn copy_undo_drops_only_created_copies() {
        use crate::ops::edit::{Leaf, Provenance};
        let leaves = vec![
            Leaf::created(p("/src/a"), p("/z/a")),
            Leaf {
                src: p("/src/d"),
                dst: p("/z/d"),
                provenance: Provenance::Merged {
                    staged: vec![],
                    added: vec![],
                },
            },
        ];
        let edit = ops_edit::job_edit(JobKind::Copy, leaves, p("/staging"), Vec::new());
        let (moved, deleted) = edit_path_changes(&edit, false);
        assert_eq!(moved, [] as [(PathBuf, PathBuf); 0]);
        assert_eq!(deleted, vec![p("/z/a")]);
    }
}
