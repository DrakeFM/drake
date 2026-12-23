use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use std::sync::LazyLock;
use uuid::Uuid;

use crate::core::{ConflictPolicy, JobKind};

const MAX_JOB_WORKERS: usize = crate::tuning::jobs::MAX_WORKERS;

static JOB_WORKER_SLOTS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(MAX_JOB_WORKERS)));

async fn slot_unless_cancelled(
    progress: &Progress,
    cancel_rx: &mut tokio::sync::mpsc::UnboundedReceiver<()>,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    if progress.is_cancelled() {
        return None;
    }
    let mut cancel_open = true;
    let permit = loop {
        tokio::select! {
            biased;
            c = cancel_rx.recv(), if cancel_open => match c {
                Some(()) => return None,
                None => cancel_open = false,
            },
            p = JOB_WORKER_SLOTS.clone().acquire_owned() => break p.ok()?,
        }
    };
    if progress.is_cancelled() {
        return None;
    }
    Some(permit)
}

/// Wait for a worker slot unless the job is cancelled or a shutdown mark
/// covers its cohort first; the mark is checked first, so a mark and a free
/// slot in the same poll never start the job.
async fn slot_or_stop(
    progress: &Progress,
    cancel_rx: &mut tokio::sync::mpsc::UnboundedReceiver<()>,
    cohort: u64,
) -> Result<tokio::sync::OwnedSemaphorePermit, NotStartedBy> {
    use crate::ops::reversal_helper::client;
    let mut quit = client::shutdown().subscribe();
    tokio::select! {
        biased;
        () = client::until_doomed(&mut quit, cohort) => Err(NotStartedBy::Shutdown),
        permit = slot_unless_cancelled(progress, cancel_rx) => permit.ok_or(NotStartedBy::Cancel),
    }
}

#[derive(Debug, Clone, Copy)]
enum NotStartedBy {
    Shutdown,
    Cancel,
}

#[cfg(feature = "test-hooks")]
pub fn hold_worker_slots() -> Vec<tokio::sync::OwnedSemaphorePermit> {
    let mut held = Vec::new();
    while let Ok(permit) = JOB_WORKER_SLOTS.clone().try_acquire_owned() {
        held.push(permit);
    }
    held
}

#[cfg(feature = "test-hooks")]
static HELD_SLOTS: LazyLock<std::sync::Mutex<Vec<tokio::sync::OwnedSemaphorePermit>>> =
    LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

#[cfg(feature = "test-hooks")]
pub fn hold_slots(on: bool) -> Result<usize, String> {
    let mut held = HELD_SLOTS.lock().map_err(|_| "slot hold lock poisoned")?;
    if on {
        held.extend(hold_worker_slots());
    } else {
        held.clear();
    }
    Ok(held.len())
}
use crate::ops::edit::Leaf;
use crate::ops::handover::{CloseJob, HandOverCtx, JobPhase, Offer};
use crate::ops::transfer::{self, Progress};
pub use crate::ops::undo::Direction;
use drake_core::ipc::HeldKind;

#[derive(Debug, Clone)]
pub struct JobPlan {
    pub kind: JobKind,
    pub sources: Vec<PathBuf>,
    pub destination: Option<PathBuf>,
    pub conflict: ConflictPolicy,
    pub consume_cut_clipboard: bool,
    pub mutation: Option<crate::ops::mutate_helper::MutationReq>,
    pub bytes: Option<(PathBuf, Arc<Vec<u8>>)>,
    pub unique_bytes: Option<(PathBuf, String, Arc<Vec<u8>>)>,
    pub trash: Option<Vec<crate::ops::trash_batch::wire::Operand>>,
}

impl JobPlan {
    pub fn copy(sources: Vec<PathBuf>, destination: PathBuf, conflict: ConflictPolicy) -> Self {
        Self {
            kind: JobKind::Copy,
            sources,
            destination: Some(destination),
            conflict,
            consume_cut_clipboard: false,
            mutation: None,
            bytes: None,
            unique_bytes: None,
            trash: None,
        }
    }
    pub fn move_(
        sources: Vec<PathBuf>,
        destination: PathBuf,
        conflict: ConflictPolicy,
        consume_cut_clipboard: bool,
    ) -> Self {
        Self {
            kind: JobKind::Move,
            sources,
            destination: Some(destination),
            conflict,
            consume_cut_clipboard,
            mutation: None,
            bytes: None,
            unique_bytes: None,
            trash: None,
        }
    }
    pub fn delete(paths: Vec<PathBuf>) -> Self {
        Self {
            kind: JobKind::Delete,
            sources: paths,
            destination: None,
            conflict: ConflictPolicy::KeepBoth,
            consume_cut_clipboard: false,
            mutation: None,
            bytes: None,
            unique_bytes: None,
            trash: None,
        }
    }
    pub fn trash(paths: Vec<PathBuf>) -> Self {
        Self::trash_expecting(paths.into_iter().map(|path| (path, None)).collect())
    }

    pub fn trash_expecting(operands: Vec<(PathBuf, Option<(u64, u64)>)>) -> Self {
        use crate::ops::trash_batch::wire::{Identity, Operand};
        let sources = operands.iter().map(|(p, _)| p.clone()).collect();
        let trash = operands
            .into_iter()
            .map(|(path, id)| Operand {
                path,
                expect: id.map(|(dev, ino)| Identity { dev, ino }),
            })
            .collect();
        Self {
            kind: JobKind::Trash,
            sources,
            destination: None,
            conflict: ConflictPolicy::KeepBoth,
            consume_cut_clipboard: false,
            mutation: None,
            bytes: None,
            unique_bytes: None,
            trash: Some(trash),
        }
    }

    fn single(req: crate::ops::mutate_helper::MutationReq, label_src: PathBuf) -> Self {
        Self {
            kind: JobKind::Mutate,
            sources: vec![label_src],
            destination: None,
            conflict: ConflictPolicy::KeepBoth,
            consume_cut_clipboard: false,
            mutation: Some(req),
            bytes: None,
            unique_bytes: None,
            trash: None,
        }
    }
    pub fn paste_bytes(path: PathBuf, bytes: Vec<u8>) -> Self {
        Self {
            kind: JobKind::Mutate,
            sources: vec![path.clone()],
            destination: None,
            conflict: ConflictPolicy::KeepBoth,
            consume_cut_clipboard: false,
            mutation: None,
            bytes: Some((path, Arc::new(bytes))),
            unique_bytes: None,
            trash: None,
        }
    }
    pub fn create_unique(dir: PathBuf, stem: String, kind: crate::core::UniqueCreateKind) -> Self {
        use crate::core::UniqueCreateKind;
        if let UniqueCreateKind::Bytes { bytes } = kind {
            return Self {
                kind: JobKind::Mutate,
                sources: vec![dir.join(&stem)],
                destination: None,
                conflict: ConflictPolicy::KeepBoth,
                consume_cut_clipboard: false,
                mutation: None,
                bytes: None,
                unique_bytes: Some((dir, stem, Arc::new(bytes))),
                trash: None,
            };
        }
        let req = crate::ops::mutate_helper::MutationReq::CreateUnique {
            dir: dir.clone(),
            stem: stem.clone(),
            kind,
        };
        Self::single(req, dir.join(stem))
    }
    pub fn rename(src: PathBuf, new_name: String) -> Self {
        let label = src.clone();
        Self::single(
            crate::ops::mutate_helper::MutationReq::Rename { src, new_name },
            label,
        )
    }
    pub fn mkdir(path: PathBuf) -> Self {
        Self::single(
            crate::ops::mutate_helper::MutationReq::Mkdir { path: path.clone() },
            path,
        )
    }
    pub fn touch(path: PathBuf) -> Self {
        Self::single(
            crate::ops::mutate_helper::MutationReq::Touch { path: path.clone() },
            path,
        )
    }
    pub fn symlink(target: PathBuf, link_path: PathBuf) -> Self {
        let label = link_path.clone();
        Self::single(
            crate::ops::mutate_helper::MutationReq::Symlink { target, link_path },
            label,
        )
    }
    pub fn edit_link(
        link_path: PathBuf,
        old_target: PathBuf,
        new_link_path: PathBuf,
        new_target: PathBuf,
    ) -> Self {
        let label = new_link_path.clone();
        Self::single(
            crate::ops::mutate_helper::MutationReq::EditLink {
                link_path,
                old_target,
                new_link_path,
                new_target,
                tag: uuid::Uuid::new_v4().to_string(),
            },
            label,
        )
    }
    pub fn hardlink(target: PathBuf, link_path: PathBuf) -> Self {
        let label = link_path.clone();
        Self::single(
            crate::ops::mutate_helper::MutationReq::Hardlink { target, link_path },
            label,
        )
    }

    pub fn lock_paths(&self) -> Vec<PathBuf> {
        if let Some((path, _)) = &self.bytes {
            return vec![path.clone()];
        }
        if let Some((dir, _, _)) = &self.unique_bytes {
            return vec![dir.clone()];
        }
        if let Some(req) = &self.mutation {
            return req.lock_paths();
        }
        if let Some(ops) = &self.trash {
            return ops.iter().map(|o| o.path.clone()).collect();
        }
        let mut paths = Vec::new();
        if matches!(self.kind, JobKind::Move | JobKind::Delete) {
            paths.extend(self.sources.iter().cloned());
        }
        if matches!(self.kind, JobKind::Copy | JobKind::Move) {
            if let Some(dest) = &self.destination {
                for src in &self.sources {
                    if let Some(name) = src.file_name() {
                        paths.push(dest.join(name));
                    }
                }
            }
        }
        paths
    }
}

impl JobPlan {
    /// The paths job `id` reads and writes, for the conflict check of undo and
    /// redo: its write lock, a transfer's staging folder, a copy's sources and
    /// a hard link's target as reads.
    pub fn claims(&self, id: Uuid) -> Vec<crate::write_lock::Claim> {
        use crate::write_lock::Claim;
        let mut claims: Vec<Claim> = self.lock_paths().into_iter().map(Claim::write).collect();
        if let Some(crate::ops::mutate_helper::MutationReq::Hardlink { target, .. }) =
            &self.mutation
        {
            claims.push(Claim::read(target));
        }
        if self.is_transfer() {
            if self.kind == JobKind::Copy {
                claims.extend(self.sources.iter().map(Claim::read));
            }
            if matches!(self.kind, JobKind::Copy | JobKind::Move) {
                claims.push(Claim::write(crate::ops::recovery::staging_dir_for(id)));
            }
        }
        claims
    }

    /// Whether the job runs in a transfer child.
    pub fn is_transfer(&self) -> bool {
        self.mutation.is_none()
            && self.bytes.is_none()
            && self.unique_bytes.is_none()
            && self.trash.is_none()
            && matches!(self.kind, JobKind::Copy | JobKind::Move | JobKind::Delete)
    }
}

#[derive(Debug)]
pub enum WorkerOutcome {
    WrittenBytes {
        path: PathBuf,
        data: Arc<Vec<u8>>,
    },
    Ok {
        committed: Vec<PathBuf>,
        leaves: Vec<Leaf>,
        staging: PathBuf,
        ack: Option<crate::ops::transfer_helper::client::TransferChild>,
    },
    Mutated {
        commit: crate::core::effect::MutationCommit,
        error: Option<String>,
        no_trash: bool,
    },
    Trashed {
        report: crate::ops::trash_batch::report::TrashReport,
    },
    Reverted {
        breakage: crate::ops::history::Breakage,
        message: Option<String>,
        edit: Option<crate::ops::edit::FileEdit>,
        retry: Option<Uuid>,
        ack: Option<crate::ops::reversal_helper::client::ReversalChild>,
    },
    ReversalCancelled {
        edit: crate::ops::edit::FileEdit,
        ack: Option<crate::ops::reversal_helper::client::ReversalChild>,
    },
    Cancelled,
    Failed {
        message: String,
        no_trash: bool,
        /// Whether the job is known to have changed nothing. False for a
        /// mutation killed at its deadline without a reply and for a transfer
        /// whose recovery data may hold committed work.
        known: bool,
    },
    /// The last window closed and draked took the running job over.
    HandedOver,
}

impl WorkerOutcome {
    pub(crate) fn failed(message: impl Into<String>) -> Self {
        WorkerOutcome::Failed {
            message: message.into(),
            no_trash: false,
            known: true,
        }
    }

    /// A failure after which what the job changed is unknown.
    pub(crate) fn unknown(message: impl Into<String>) -> Self {
        WorkerOutcome::Failed {
            message: message.into(),
            no_trash: false,
            known: false,
        }
    }
}

static LIVE_WORKERS: std::sync::Mutex<std::collections::BTreeMap<u64, usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn live_counts() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<u64, usize>> {
    LIVE_WORKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn live_workers() -> usize {
    live_counts().values().sum()
}

pub fn live_workers_from(cohort: u64) -> usize {
    live_counts().range(cohort..).map(|(_, n)| n).sum()
}

struct LiveWorker(u64);
impl LiveWorker {
    fn enter(cohort: u64) -> Self {
        *live_counts().entry(cohort).or_default() += 1;
        Self(cohort)
    }
}
impl Drop for LiveWorker {
    fn drop(&mut self) {
        let mut counts = live_counts();
        if let Some(n) = counts.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                counts.remove(&self.0);
            }
        }
    }
}

#[derive(Debug)]
pub enum JobMsg {
    Finished {
        id: Uuid,
        outcome: WorkerOutcome,
        completion: CompletedJob,
    },
}

#[derive(Debug)]
pub struct CompletedJob {
    id: Option<Uuid>,
    #[cfg(feature = "test-hooks")]
    events:
        Option<tokio::sync::mpsc::UnboundedSender<crate::ops::transfer_helper::client::Lifecycle>>,
}
impl Drop for CompletedJob {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            crate::WRITE_LOCK.release_job(id);
        }
        #[cfg(feature = "test-hooks")]
        if let Some(events) = &self.events {
            let _ = events.send(crate::ops::transfer_helper::client::Lifecycle::OwnershipReleased);
        }
    }
}
impl JobMsg {
    fn finished(
        id: Uuid,
        outcome: WorkerOutcome,
        release_on_drop: bool,
        #[cfg(feature = "test-hooks")] events: Option<
            tokio::sync::mpsc::UnboundedSender<crate::ops::transfer_helper::client::Lifecycle>,
        >,
    ) -> Self {
        Self::Finished {
            id,
            outcome,
            completion: CompletedJob {
                id: release_on_drop.then_some(id),
                #[cfg(feature = "test-hooks")]
                events,
            },
        }
    }
}

/// What [`JobManager::cancel`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelRequest {
    Requested,
    /// The job was already asked to stop.
    Repeated,
    /// Its pump has ended; its result waits for the fold.
    Ended,
    Unknown,
}

pub struct JobHandle {
    pub id: Uuid,
    pub kind: JobKind,
    pub sources: Vec<PathBuf>,
    pub destination: Option<PathBuf>,
    pub progress: Arc<Progress>,
    pub consume_cut_clipboard: bool,
    pub reversal: Option<Direction>,
    pub cancel: Option<crate::ops::transfer_helper::client::CancelTx>,
    pub phase: Phase,
    /// Set for a job whose helper draked can adopt.
    handover: Option<(HeldKind, Arc<HandOverSlot>)>,
}

/// Where a job's task stands, shared with the task.
#[derive(Debug, Clone, Default)]
pub struct Phase(Arc<std::sync::atomic::AtomicU8>);

impl Phase {
    const RUNNING: u8 = 1;
    const ENDED: u8 = 2;

    fn set(&self, phase: JobPhase) {
        let value = match phase {
            JobPhase::Queued => 0,
            JobPhase::Running => Self::RUNNING,
            JobPhase::Ended => Self::ENDED,
        };
        self.0.store(value, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn get(&self) -> JobPhase {
        match self.0.load(std::sync::atomic::Ordering::SeqCst) {
            Self::RUNNING => JobPhase::Running,
            Self::ENDED => JobPhase::Ended,
            _ => JobPhase::Queued,
        }
    }
}

/// A capable job's way to its pump's detach, and what the closing window
/// gives the hand-over.
#[derive(Debug, Default)]
struct HandOverSlot {
    detach: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    ctx: std::sync::OnceLock<HandOverCtx>,
}

impl HandOverSlot {
    fn armed() -> (Arc<Self>, tokio::sync::oneshot::Receiver<()>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let slot = Self {
            detach: std::sync::Mutex::new(Some(tx)),
            ctx: std::sync::OnceLock::new(),
        };
        (Arc::new(slot), rx)
    }

    fn request(&self, ctx: HandOverCtx) -> bool {
        let _ = self.ctx.set(ctx);
        let tx = self
            .detach
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        tx.is_some_and(|tx| tx.send(()).is_ok())
    }
}

/// A job's display label in draked's list.
pub(crate) fn label(
    kind: JobKind,
    sources: &[PathBuf],
    destination: Option<&std::path::Path>,
) -> String {
    let verb = match kind {
        JobKind::Copy => "Copy",
        JobKind::Move => "Move",
        JobKind::Trash => "Trash",
        JobKind::Delete => "Delete",
        JobKind::Mutate => "Change",
    };
    let what = match sources {
        [one] => one.file_name().map_or_else(
            || one.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        many => format!("{} items", many.len()),
    };
    match destination {
        Some(dest) => format!("{verb} {what} to {}", dest.display()),
        None => format!("{verb} {what}"),
    }
}

impl JobHandle {
    pub fn primary_name(&self) -> String {
        self.sources
            .first()
            .and_then(|p| p.file_name())
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    }
}

pub struct JobManager {
    jobs: HashMap<Uuid, JobHandle>,
    tx: async_channel::Sender<JobMsg>,
    rx: Option<async_channel::Receiver<JobMsg>>,
    #[cfg(feature = "test-hooks")]
    test_child: Option<TestChild>,
}

/// The executable, extra environment and observer of the next transfer child.
#[cfg(feature = "test-hooks")]
type TestChild = (
    PathBuf,
    Vec<(std::ffi::OsString, std::ffi::OsString)>,
    crate::ops::transfer_helper::client::ChildObservation,
);

impl Default for JobManager {
    fn default() -> Self {
        Self::new()
    }
}

impl JobManager {
    pub fn new() -> Self {
        let (tx, rx) = async_channel::unbounded();
        Self {
            jobs: HashMap::new(),
            tx,
            rx: Some(rx),
            #[cfg(feature = "test-hooks")]
            test_child: None,
        }
    }

    #[cfg(feature = "test-hooks")]
    pub fn set_test_child(
        &mut self,
        exe: PathBuf,
        env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
        observer: crate::ops::transfer_helper::client::ChildObservation,
    ) {
        self.test_child = Some((exe, env, observer));
    }

    #[cfg(feature = "test-hooks")]
    pub fn close_test_cancel(&mut self, id: Uuid) {
        if let Some(handle) = self.jobs.get_mut(&id) {
            handle.cancel.take();
        }
    }

    pub fn take_receiver(&mut self) -> Option<async_channel::Receiver<JobMsg>> {
        self.rx.take()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }
    pub fn len(&self) -> usize {
        self.jobs.len()
    }
    pub fn get(&self, id: Uuid) -> Option<&JobHandle> {
        self.jobs.get(&id)
    }
    pub fn iter(&self) -> impl Iterator<Item = &JobHandle> {
        self.jobs.values()
    }

    /// Asks job `id` to stop. A job asked before is asked again: the
    /// request is idempotent. A job whose pump has ended keeps its result.
    pub fn cancel(&self, id: Uuid) -> CancelRequest {
        let Some(h) = self.jobs.get(&id) else {
            tracing::info!(job_id = %id, "job: cancel refused, no such job");
            return CancelRequest::Unknown;
        };
        if h.phase.get() == JobPhase::Ended {
            tracing::info!(job_id = %id, "job: cancel refused, its pump already ended");
            return CancelRequest::Ended;
        }
        let repeated = h.progress.is_cancelled();
        h.progress.request_cancel();
        if let Some(cancel) = &h.cancel {
            let _ = cancel.send(());
        }
        if repeated {
            tracing::debug!(job_id = %id, "job: cancel repeated");
            CancelRequest::Repeated
        } else {
            tracing::info!(job_id = %id, phase = ?h.phase.get(), "job: cancel requested");
            CancelRequest::Requested
        }
    }

    /// The jobs as a closing window's plan sees them.
    pub fn close_jobs(&self) -> Vec<CloseJob> {
        self.jobs
            .values()
            .map(|h| CloseJob {
                id: h.id,
                capable: h.handover.as_ref().map(|(kind, _)| *kind),
                phase: h.phase.get(),
            })
            .collect()
    }

    /// Asks job `id`'s pump to detach its helper for a hand-over to draked.
    /// False when the job is not capable or its pump already ended.
    pub fn hand_over(&self, id: Uuid, ctx: HandOverCtx) -> bool {
        self.jobs
            .get(&id)
            .and_then(|h| h.handover.as_ref())
            .is_some_and(|(_, slot)| slot.request(ctx))
    }

    /// Drops the jobs still waiting for a worker slot, as "Close & cancel" does.
    pub fn dequeue_queued(&self) {
        for h in self
            .jobs
            .values()
            .filter(|h| h.phase.get() == JobPhase::Queued)
        {
            h.progress.request_cancel();
            if let Some(cancel) = &h.cancel {
                let _ = cancel.send(());
            }
        }
    }

    pub fn reversal_active(&self) -> bool {
        self.jobs.values().any(|h| h.reversal.is_some())
    }

    pub fn cancel_all(&self) {
        for h in self.jobs.values() {
            h.progress.request_cancel();
            if let Some(cancel) = &h.cancel {
                let _ = cancel.send(());
            }
        }
    }

    pub fn remove(&mut self, id: Uuid) -> Option<JobHandle> {
        self.jobs.remove(&id)
    }

    #[cfg(test)]
    pub fn track_synthetic(&mut self, id: Uuid, kind: JobKind) {
        self.jobs.insert(
            id,
            JobHandle {
                id,
                kind,
                sources: Vec::new(),
                destination: None,
                progress: std::sync::Arc::new(Progress::new()),
                consume_cut_clipboard: false,
                reversal: None,
                cancel: None,
                phase: Phase::default(),
                handover: None,
            },
        );
    }

    pub fn summary(&self) -> String {
        if self.jobs.is_empty() {
            return "no active jobs".into();
        }
        let mut lines: Vec<String> = self
            .jobs
            .values()
            .map(|h| {
                let verb = match h.kind {
                    JobKind::Copy => "copy",
                    JobKind::Move => "move",
                    JobKind::Trash => "trash",
                    JobKind::Delete => "delete",
                    JobKind::Mutate => "mutate",
                };
                format!(
                    "{} {} [{}] {} items, {} bytes{}{}",
                    h.id,
                    verb,
                    h.primary_name(),
                    h.progress.items(),
                    h.progress.bytes(),
                    if h.progress.is_cancelled() {
                        " (cancelling)"
                    } else {
                        ""
                    },
                    h.progress
                        .stop_diagnostic()
                        .map_or_else(String::new, |s| format!(" — {s}"))
                )
            })
            .collect();
        lines.sort();
        lines.join("\n")
    }

    pub fn spawn(&mut self, plan: JobPlan) -> Uuid {
        self.spawn_with_id(Uuid::new_v4(), plan)
    }

    // Callers hand the plan over; the mutation worker keeps an owned copy of it.
    #[allow(clippy::needless_pass_by_value)]
    pub fn spawn_with_id(&mut self, id: Uuid, plan: JobPlan) -> Uuid {
        let progress = Arc::new(Progress::new());
        let stopping = crate::core::stop::stopping();
        if stopping {
            tracing::info!(job_id = %id, kind = ?plan.kind, "job: submitted while stopping; not started");
            progress.request_cancel();
        }
        let is_transfer = plan.is_transfer();

        let cohort = crate::ops::reversal_helper::client::current_cohort();
        let phase = Phase::default();
        let mut handover = None;
        let cancel = if let Some(operands) = plan.trash.clone() {
            let (cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
            let (slot, detach_rx) = HandOverSlot::armed();
            let task = Task {
                id,
                progress: progress.clone(),
                phase: phase.clone(),
                slot: slot.clone(),
                label: label(plan.kind, &plan.sources, None),
                claims: crate::ops::handover::display_claims(&plan.claims(id)),
            };
            self.spawn_trash_job(task, operands, cancel_rx, detach_rx, cohort);
            handover = Some((HeldKind::Trash, slot));
            Some(cancel_tx)
        } else if is_transfer {
            let (cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
            let (slot, detach_rx) = HandOverSlot::armed();
            let task = Task {
                id,
                progress: progress.clone(),
                phase: phase.clone(),
                slot: slot.clone(),
                label: label(plan.kind, &plan.sources, plan.destination.as_deref()),
                claims: crate::ops::handover::display_claims(&plan.claims(id)),
            };
            self.spawn_transfer_child(task, &plan, cancel_rx, detach_rx, cohort);
            handover = Some((HeldKind::Transfer, slot));
            Some(cancel_tx)
        } else {
            let (cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
            self.spawn_blocking_worker(
                id,
                plan.clone(),
                progress.clone(),
                phase.clone(),
                cancel_rx,
                cohort,
            );
            Some(cancel_tx)
        };

        self.jobs.insert(
            id,
            JobHandle {
                id,
                kind: plan.kind,
                sources: plan.sources.clone(),
                destination: plan.destination.clone(),
                progress: progress.clone(),
                consume_cut_clipboard: plan.consume_cut_clipboard,
                reversal: None,
                cancel,
                phase,
                handover,
            },
        );
        if plan.trash.is_none() && !stopping {
            let scan_progress = progress.clone();
            let sources = plan.sources.clone();
            crate::TOKIO.spawn_blocking(move || {
                transfer::scan(&sources, &scan_progress);
            });
        }
        id
    }

    fn spawn_transfer_child(
        &mut self,
        task: Task,
        plan: &JobPlan,
        mut cancel_rx: crate::ops::transfer_helper::client::CancelRx,
        detach_rx: crate::ops::transfer_helper::client::DetachRx,
        cohort: u64,
    ) {
        use crate::ops::transfer_helper::client::{self, TransferRequest};
        let tx = self.tx.clone();
        let id = task.id;
        let request = TransferRequest {
            id,
            kind: plan.kind,
            sources: plan.sources.clone(),
            dest: plan.destination.clone().unwrap_or_default(),
            conflict: plan.conflict,
            cohort: Some(cohort),
        };
        let mut paths = plan.sources.clone();
        paths.extend(plan.destination.clone());
        #[cfg(feature = "test-hooks")]
        let test_child = self.test_child.take();
        #[cfg(feature = "test-hooks")]
        let completion_events = test_child
            .as_ref()
            .and_then(|(_, _, observer)| observer.control.events.clone());
        let live = LiveWorker::enter(cohort);
        crate::TOKIO.spawn(async move {
            let progress = task.progress.clone();
            let _permit = match slot_or_stop(&progress, &mut cancel_rx, cohort).await {
                Ok(permit) => permit,
                Err(by) => {
                    tracing::info!(job_id = %id, ?by, "job: queued transfer dequeued before it started");
                    task.phase.set(JobPhase::Ended);
                    drop(live);
                    let _ = tx.send(JobMsg::finished(id, WorkerOutcome::Cancelled, true, #[cfg(feature = "test-hooks")] completion_events)).await;
                    return;
                }
            };
            task.phase.set(JobPhase::Running);
            #[cfg(feature = "test-hooks")]
            let (result, ack) = if let Some((exe, env, observer)) = test_child {
                client::run_with_exe_observed(exe, env, request, progress, cancel_rx, observer).await
            } else { client::run_detachable(request, progress, cancel_rx, detach_rx).await };
            #[cfg(not(feature = "test-hooks"))]
            let (result, ack) = client::run_detachable(request, progress, cancel_rx, detach_rx).await;
            let outcome = transfer_outcome(&task, paths, result, ack).await;
            task.phase.set(JobPhase::Ended);
            drop(live);
            #[cfg(feature = "test-hooks")]
            if matches!(outcome, WorkerOutcome::Ok { .. }) {
                if let Err(e) = crate::ops::wayland_test::transfer_done().await {
                    tracing::warn!(job_id = %id, "ack test gate: {e}");
                }
            }
            let _ = tx.send(JobMsg::finished(id, outcome, true, #[cfg(feature = "test-hooks")] completion_events)).await;
        });
    }

    fn spawn_trash_job(
        &self,
        task: Task,
        operands: Vec<crate::ops::trash_batch::wire::Operand>,
        mut cancel_rx: crate::ops::trash_batch::client::CancelRx,
        detach_rx: crate::ops::trash_batch::client::DetachRx,
        cohort: u64,
    ) {
        use crate::ops::trash_batch::client::{self, TrashOutcome};
        let tx = self.tx.clone();
        let live = LiveWorker::enter(cohort);
        crate::TOKIO.spawn(async move {
            let id = task.id;
            let progress = task.progress.clone();
            let permit = slot_or_stop(&progress, &mut cancel_rx, cohort).await;
            if let Err(by) = &permit {
                progress.request_cancel();
                tracing::info!(job_id = %id, ?by, "job: queued trash dequeued before it started");
            }
            let paths: Vec<PathBuf> = operands.iter().map(|o| o.path.clone()).collect();
            let outcome = match permit {
                Ok(permit) => {
                    task.phase.set(JobPhase::Running);
                    let outcome = client::run_detachable(
                        id, operands, progress, cancel_rx, cohort, detach_rx,
                    )
                    .await;
                    let outcome = match outcome {
                        TrashOutcome::Report(report) => WorkerOutcome::Trashed { report },
                        TrashOutcome::Detached(detached) => {
                            let offer = Offer {
                                job: id,
                                kind: HeldKind::Trash,
                                label: task.label.clone(),
                                paths: crate::ops::handover::display_paths(&paths),
                                journal: None,
                                state: serde_json::to_value(&detached.parts.state)
                                    .unwrap_or(serde_json::Value::Null),
                                tail: &detached.parts.tail,
                                claims: task.claims.clone(),
                            };
                            if task.send(offer, &detached.parts).await {
                                detached.release();
                                WorkerOutcome::HandedOver
                            } else {
                                WorkerOutcome::Trashed {
                                    report: detached.resume(true).await,
                                }
                            }
                        }
                    };
                    drop(permit);
                    outcome
                }
                Err(_) => WorkerOutcome::Trashed {
                    report: crate::ops::trash_batch::report::TrashReport::not_started(&operands),
                },
            };
            task.phase.set(JobPhase::Ended);
            drop(live);
            let _ = tx
                .send(JobMsg::finished(
                    id,
                    outcome,
                    true,
                    #[cfg(feature = "test-hooks")]
                    None,
                ))
                .await;
        });
    }

    fn spawn_blocking_worker(
        &self,
        id: Uuid,
        plan: JobPlan,
        progress: Arc<Progress>,
        phase: Phase,
        mut cancel_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
        cohort: u64,
    ) {
        let tx = self.tx.clone();
        let live = plan.mutation.is_some().then(|| LiveWorker::enter(cohort));
        crate::TOKIO.spawn(async move {
            let _permit = match slot_or_stop(&progress, &mut cancel_rx, cohort).await {
                Ok(permit) => permit,
                Err(by) => {
                    tracing::info!(job_id = %id, ?by, "job: queued mutation dequeued before it started");
                    phase.set(JobPhase::Ended);
                    drop(live);
                    let _ = tx.send(JobMsg::finished(id, WorkerOutcome::Cancelled, false, #[cfg(feature = "test-hooks")] None)).await;
                    return;
                }
            };
            phase.set(JobPhase::Running);
            let outcome = crate::TOKIO
                .spawn_blocking(move || run_worker(id, &plan, &progress))
                .await
                .unwrap_or_else(|_| WorkerOutcome::unknown("job worker panicked"));
            phase.set(JobPhase::Ended);
            drop(live);
            let _ = tx.send(JobMsg::finished(id, outcome, false, #[cfg(feature = "test-hooks")] None)).await;
        });
    }

    pub fn spawn_reversal(
        &mut self,
        id: Uuid,
        direction: Direction,
        label_kind: JobKind,
        edit: crate::ops::edit::FileEdit,
        retry: Option<Uuid>,
    ) -> Uuid {
        use crate::ops::history::Breakage;
        use crate::ops::reversal::TakeOver;
        use crate::ops::reversal_helper::client::{self, ReversalRequest, ReversalResult};
        let progress = Arc::new(Progress::new());
        if crate::core::stop::stopping() {
            tracing::info!(job_id = %id, ?direction, "job: undo/redo submitted while stopping; not started");
            progress.request_cancel();
        }
        let sources = edit.lock_paths();
        let (cancel_tx, mut cancel_rx) = tokio::sync::mpsc::unbounded_channel();
        let phase = Phase::default();
        let (slot, detach_rx) = HandOverSlot::armed();
        let verb = match direction {
            Direction::Undo => "Undo",
            Direction::Redo => "Redo",
        };
        let task = Task {
            id,
            progress: progress.clone(),
            phase: phase.clone(),
            slot: slot.clone(),
            label: format!("{verb}: {}", label(label_kind, &sources, None)),
            claims: crate::ops::handover::display_claims(&edit.claims()),
        };
        let paths = crate::ops::handover::display_paths(&sources);
        self.jobs.insert(
            id,
            JobHandle {
                id,
                kind: label_kind,
                sources,
                destination: None,
                progress: progress.clone(),
                consume_cut_clipboard: false,
                reversal: Some(direction),
                cancel: Some(cancel_tx),
                phase,
                handover: Some((HeldKind::Reversal, slot)),
            },
        );
        let tx = self.tx.clone();
        let journal_id = retry.unwrap_or(id);
        let cohort = client::current_cohort();
        let live = LiveWorker::enter(cohort);
        crate::TOKIO.spawn(async move {
            let mut quit = client::shutdown().subscribe();
            let permit = tokio::select! {
                biased;
                () = client::until_doomed(&mut quit, cohort) => Err(NotStartedBy::Shutdown),
                permit = slot_unless_cancelled(&progress, &mut cancel_rx) => permit.ok_or(NotStartedBy::Cancel),
            };
            let mut not_started_by = NotStartedBy::Shutdown;
            let (result, child) = match permit {
                Ok(_permit) => {
                    task.phase.set(JobPhase::Running);
                    let request = ReversalRequest { id, direction, edit, retry, cohort };
                    match client::run_detachable(request, progress, cancel_rx, detach_rx).await {
                        (ReversalResult::Detached(detached), _) => {
                            let offer = Offer {
                                job: id,
                                kind: HeldKind::Reversal,
                                label: task.label.clone(),
                                paths,
                                journal: Some(detached.parts.state.journal_id.to_string()),
                                state: serde_json::to_value(&detached.parts.state)
                                    .unwrap_or(serde_json::Value::Null),
                                tail: &detached.parts.tail,
                                claims: task.claims.clone(),
                            };
                            if task.send(offer, &detached.parts).await {
                                detached.release();
                                task.phase.set(JobPhase::Ended);
                                drop(live);
                                let _ = tx.send(JobMsg::finished(id, WorkerOutcome::HandedOver, true, #[cfg(feature = "test-hooks")] None)).await;
                                return;
                            }
                            detached.resume(true).await
                        }
                        other => other,
                    }
                }
                Err(by) => {
                    tracing::info!(job_id = %id, ?by, "job: queued undo/redo dequeued before it started");
                    not_started_by = by;
                    (ReversalResult::NotStarted { edit }, client::ReversalChild::none())
                }
            };
            task.phase.set(JobPhase::Ended);
            drop(live);
            let outcome = match result {
                ReversalResult::Done { breakage, message, edit, retry } => WorkerOutcome::Reverted {
                    breakage, message, edit, retry, ack: Some(child),
                },
                ReversalResult::Cancelled { edit } => WorkerOutcome::ReversalCancelled {
                    edit, ack: Some(child),
                },
                ReversalResult::Failed { message, edit, retry } => WorkerOutcome::Reverted {
                    breakage: Breakage::Transient, message: Some(message), edit, retry, ack: None,
                },
                ReversalResult::Died { message, abandoned } => {
                    let taken = crate::TOKIO
                        .spawn_blocking(move || crate::ops::reversal::take_over(journal_id))
                        .await
                        .unwrap_or(TakeOver::Contended);
                    match taken {
                        TakeOver::Resolved(o) if o.disposition == "cancelled" => match o.edit {
                            Some(edit) => WorkerOutcome::ReversalCancelled { edit, ack: None },
                            None => WorkerOutcome::Reverted {
                                breakage: Breakage::Transient, message: Some(message),
                                edit: None, retry: None, ack: None,
                            },
                        },
                        TakeOver::Resolved(o) => WorkerOutcome::Reverted {
                            breakage: o.breakage, message: Some(message),
                            edit: o.edit, retry: o.retry, ack: None,
                        },
                        TakeOver::Retained => WorkerOutcome::Reverted {
                            breakage: Breakage::Transient, message: Some(message),
                            edit: None, retry: Some(journal_id), ack: None,
                        },
                        TakeOver::Absent => WorkerOutcome::Reverted {
                            breakage: Breakage::Permanent,
                            message: Some(format!("{message}; result unknown (recovery data gone) — history sealed")),
                            edit: None, retry: None, ack: None,
                        },
                        TakeOver::Contended if abandoned => WorkerOutcome::Reverted {
                            breakage: Breakage::Permanent,
                            message: Some(format!("{message}; the stuck worker still holds its journal — recovered at the next start")),
                            edit: None, retry: None, ack: None,
                        },
                        TakeOver::Contended => WorkerOutcome::Reverted {
                            breakage: Breakage::Permanent,
                            message: Some(format!("{message}; outcome unknown — another process is recovering it")),
                            edit: None, retry: None, ack: None,
                        },
                    }
                }
                ReversalResult::Protocol { message } => WorkerOutcome::Reverted {
                    breakage: Breakage::Permanent, message: Some(message),
                    edit: None, retry: None, ack: None,
                },
                ReversalResult::Detached(detached) => {
                    tracing::warn!(job_id = %id, "job: undo/redo detached without a hand-over; its helper is stopped");
                    drop(detached);
                    WorkerOutcome::Reverted {
                        breakage: Breakage::Transient,
                        message: Some("undo/redo stopped: detached without a hand-over".into()),
                        edit: None, retry: Some(journal_id), ack: None,
                    }
                }
                ReversalResult::NotStarted { edit } => match retry {
                    None => WorkerOutcome::ReversalCancelled { edit, ack: None },
                    Some(journal) => WorkerOutcome::Reverted {
                        breakage: Breakage::Transient,
                        message: Some(match not_started_by {
                            NotStartedBy::Shutdown => "undo/redo not started: Drake was closing".into(),
                            NotStartedBy::Cancel => "undo/redo cancelled before it started".into(),
                        }),
                        edit: None, retry: Some(journal), ack: None,
                    },
                },
            };
            let _ = tx.send(JobMsg::finished(id, outcome, true, #[cfg(feature = "test-hooks")] None)).await;
        });
        id
    }
}

/// What a capable job's task keeps for a hand-over.
struct Task {
    /// The job's claims, for `draked`'s display.
    claims: serde_json::Value,
    id: Uuid,
    progress: Arc<Progress>,
    phase: Phase,
    slot: Arc<HandOverSlot>,
    label: String,
}

impl Task {
    /// True once draked holds the helper: the point of no return passed.
    async fn send<S>(&self, offer: Offer<'_>, parts: &drake_fsio::ops::handover::Parts<S>) -> bool {
        let Some(ctx) = self.slot.ctx.get() else {
            tracing::warn!(target: "drake::handover", job = %self.id, "detached without a hand-over context; cancelling");
            return false;
        };
        crate::ops::handover::hand_over(ctx, offer, parts)
            .await
            .is_ok()
    }
}

async fn transfer_outcome(
    task: &Task,
    paths: Vec<PathBuf>,
    result: crate::ops::transfer_helper::client::TransferResult,
    ack: crate::ops::transfer_helper::client::TransferChild,
) -> WorkerOutcome {
    use crate::ops::transfer_helper::client::TransferResult;
    let (result, ack) = match result {
        TransferResult::Detached(detached) => {
            let offer = Offer {
                job: task.id,
                kind: HeldKind::Transfer,
                label: task.label.clone(),
                paths: crate::ops::handover::display_paths(&paths),
                journal: Some(task.id.to_string()),
                state: serde_json::to_value(&detached.parts.state)
                    .unwrap_or(serde_json::Value::Null),
                tail: &detached.parts.tail,
                claims: task.claims.clone(),
            };
            if task.send(offer, &detached.parts).await {
                detached.release();
                return WorkerOutcome::HandedOver;
            }
            detached.resume(true).await
        }
        other => (other, ack),
    };
    match result {
        TransferResult::Ok {
            committed,
            leaves,
            staging,
        } => WorkerOutcome::Ok {
            committed,
            leaves,
            staging,
            ack: Some(ack),
        },
        TransferResult::Cancelled => WorkerOutcome::Cancelled,
        TransferResult::Failed { message, known } => WorkerOutcome::Failed {
            message,
            no_trash: false,
            known,
        },
        TransferResult::Detached(detached) => {
            tracing::warn!(job_id = %task.id, "job: a resumed transfer detached again; its helper is stopped");
            drop(detached);
            WorkerOutcome::unknown(
                "transfer stopped: detached without a hand-over; check recovery data",
            )
        }
    }
}

fn run_worker(id: Uuid, plan: &JobPlan, progress: &Progress) -> WorkerOutcome {
    if let Some((dir, stem, data)) = &plan.unique_bytes {
        if progress.is_cancelled() {
            return WorkerOutcome::Cancelled;
        }
        return match transfer::write_bytes_unique(dir, stem, data, &id.to_string()) {
            Ok(path) => WorkerOutcome::WrittenBytes {
                path,
                data: data.clone(),
            },
            Err(e) => WorkerOutcome::failed(e.to_string()),
        };
    }
    if let Some((path, data)) = &plan.bytes {
        if progress.is_cancelled() {
            return WorkerOutcome::Cancelled;
        }
        return match transfer::write_bytes_via_part(path, data, &id.to_string()) {
            Ok(()) => WorkerOutcome::WrittenBytes {
                path: path.clone(),
                data: data.clone(),
            },
            Err(e) => WorkerOutcome::failed(e.to_string()),
        };
    }
    if let Some(req) = plan.mutation.clone() {
        if progress.is_cancelled() {
            return WorkerOutcome::Cancelled;
        }
        #[cfg(feature = "test-hooks")]
        if let Err(e) = crate::ops::wayland_test::mutation() {
            return WorkerOutcome::failed(e);
        }
        return run_mutation(id, req);
    }
    WorkerOutcome::failed("transfer job reached the blocking worker (routing bug)")
}

fn run_mutation(id: Uuid, req: crate::ops::mutate_helper::MutationReq) -> WorkerOutcome {
    use crate::ops::mutate_helper::MutationDone;
    let done = crate::TOKIO.block_on(crate::ops::mutate_helper::mutate_one(id, req));
    #[cfg(feature = "test-hooks")]
    crate::ops::wayland_test::mutation_reply();
    match done {
        MutationDone::Ok {
            commit,
            error,
            no_trash,
        } => WorkerOutcome::Mutated {
            commit,
            error,
            no_trash,
        },
        MutationDone::Err {
            message,
            no_trash,
            known,
        } => WorkerOutcome::Failed {
            message,
            no_trash,
            known,
        },
    }
}

#[cfg(test)]
mod claim_tests {
    use super::*;
    use crate::write_lock::Claim;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn job_claims_follow_the_claims_table() {
        let id = Uuid::from_u128(5);
        let staging = crate::ops::recovery::staging_dir_for(id);
        let copy = JobPlan::copy(vec![p("/s/a")], p("/d"), ConflictPolicy::KeepBoth);
        assert_eq!(
            copy.claims(id),
            [
                Claim::write("/d/a"),
                Claim::read("/s/a"),
                Claim::write(&staging)
            ]
        );
        let moved = JobPlan::move_(vec![p("/s/a")], p("/d"), ConflictPolicy::KeepBoth, false);
        assert_eq!(
            moved.claims(id),
            [
                Claim::write("/s/a"),
                Claim::write("/d/a"),
                Claim::write(&staging)
            ]
        );
        assert_eq!(
            JobPlan::delete(vec![p("/s/a")]).claims(id),
            [Claim::write("/s/a")]
        );
        assert_eq!(
            JobPlan::trash(vec![p("/s/a")]).claims(id),
            [Claim::write("/s/a")]
        );
        assert_eq!(
            JobPlan::rename(p("/s/a"), "b".into()).claims(id),
            [Claim::write("/s/a"), Claim::write("/s/b")]
        );
        assert_eq!(
            JobPlan::hardlink(p("/s/t"), p("/s/l")).claims(id),
            [Claim::write("/s/l"), Claim::read("/s/t")]
        );
        assert_eq!(
            JobPlan::paste_bytes(p("/s/n"), Vec::new()).claims(id),
            [Claim::write("/s/n")]
        );
        assert_eq!(
            JobPlan::create_unique(
                p("/s"),
                "n".into(),
                crate::core::UniqueCreateKind::Bytes { bytes: Vec::new() }
            )
            .claims(id),
            [Claim::write("/s")]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancel_reaches_a_live_job_and_leaves_an_ended_one_alone() {
        let mut jobs = JobManager::new();
        let live = Uuid::from_u128(1);
        let ended = Uuid::from_u128(2);
        jobs.track_synthetic(live, JobKind::Copy);
        jobs.track_synthetic(ended, JobKind::Copy);
        jobs.jobs[&ended].phase.set(JobPhase::Ended);

        assert_eq!(jobs.cancel(live), CancelRequest::Requested);
        assert!(jobs.jobs[&live].progress.is_cancelled());
        assert_eq!(jobs.cancel(live), CancelRequest::Repeated);

        assert_eq!(jobs.cancel(ended), CancelRequest::Ended);
        assert!(
            !jobs.jobs[&ended].progress.is_cancelled(),
            "an ended job's result is not marked cancelled"
        );
        assert_eq!(jobs.cancel(Uuid::from_u128(3)), CancelRequest::Unknown);
    }
}
