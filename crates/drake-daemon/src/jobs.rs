//! Jobs handed over by a closing window: draked runs their pumps over the
//! adopted helpers, settles their journals the way the window would (minus
//! history), keeps them listed for a while after they end and cancels them
//! when it stops.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use drake_core::ipc::{HeldJob, HeldKind, HeldProgress, HeldState, JobOrigin};
use drake_fsio::ops::handover::Parts;
use drake_fsio::ops::transfer::Progress;
use uuid::Uuid;

/// Ended jobs stay listed this long, and at most [`KEEP_ENDED`] of them.
pub const KEEP_FOR: Duration = Duration::from_secs(3600);
pub const KEEP_ENDED: usize = 32;

/// After the stop deadline kills a helper, the time its pump gets to see it
/// exit before draked exits anyway.
const REAP_GRACE: Duration = Duration::from_secs(1);

/// What a closing window sends along with a helper's descriptors.
pub struct Adoption {
    pub job: Uuid,
    pub kind: HeldKind,
    pub label: String,
    pub paths: Vec<String>,
    pub journal: Option<String>,
    pub helper_pid: u32,
    pub helper_abi: String,
    pub stderr: bool,
    pub state: serde_json::Value,
    pub tail: Vec<u8>,
    pub origin: JobOrigin,
    pub stop_grace: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Status {
    Running,
    Cancelling,
    Ended {
        outcome: String,
        failed: bool,
        at: Instant,
    },
}

struct Entry {
    id: Uuid,
    kind: HeldKind,
    label: String,
    paths: Vec<String>,
    origin: JobOrigin,
    progress: Arc<Progress>,
    cancel: Option<tokio::sync::mpsc::UnboundedSender<()>>,
    /// A second pidfd of the helper, for the stop deadline's kill.
    pidfd: Option<OwnedFd>,
    stop_grace: Duration,
    status: Status,
}

impl Entry {
    fn held(&self, now: Instant) -> HeldJob {
        let p = &self.progress;
        HeldJob {
            id: self.id,
            kind: self.kind,
            label: self.label.clone(),
            paths: self.paths.clone(),
            progress: HeldProgress {
                bytes: p.bytes(),
                items: p.items() as u64,
                total_bytes: p.total_bytes(),
                total_items: p.total_items() as u64,
            },
            state: match &self.status {
                Status::Running => HeldState::Running,
                Status::Cancelling => HeldState::Cancelling,
                Status::Ended {
                    outcome,
                    failed,
                    at,
                } => HeldState::Ended {
                    outcome: outcome.clone(),
                    failed: *failed,
                    secs_ago: now.saturating_duration_since(*at).as_secs(),
                },
            },
            origin: self.origin.clone(),
        }
    }

    fn live(&self) -> bool {
        !matches!(self.status, Status::Ended { .. })
    }

    fn cancel(&mut self, cause: &str) -> bool {
        if !self.live() {
            return false;
        }
        self.progress.request_cancel();
        if let Some(tx) = &self.cancel {
            let _ = tx.send(());
        }
        if self.status == Status::Running {
            tracing::info!(target: "draked::jobs", job = %self.id, kind = self.kind.name(), cause, "cancel");
            self.status = Status::Cancelling;
        }
        true
    }
}

/// How a job ended, for the registry, the log and a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub outcome: String,
    pub failed: bool,
}

#[derive(Default)]
struct Registry {
    entries: Vec<Entry>,
    stopping: bool,
}

impl Registry {
    /// Ended entries older than [`KEEP_FOR`] go, then all but the newest
    /// [`KEEP_ENDED`] of the rest.
    fn prune(&mut self, now: Instant) {
        self.entries.retain(|e| match e.status {
            Status::Ended { at, .. } => now.saturating_duration_since(at) < KEEP_FOR,
            _ => true,
        });
        let ended = self.entries.iter().filter(|e| !e.live()).count();
        let mut drop = ended.saturating_sub(KEEP_ENDED);
        if drop > 0 {
            let mut by_age: Vec<(Instant, Uuid)> = self
                .entries
                .iter()
                .filter_map(|e| match e.status {
                    Status::Ended { at, .. } => Some((at, e.id)),
                    _ => None,
                })
                .collect();
            by_age.sort();
            let oldest: Vec<Uuid> = by_age.iter().take(drop).map(|(_, id)| *id).collect();
            self.entries.retain(|e| {
                if drop > 0 && oldest.contains(&e.id) {
                    drop -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }
}

/// Sends a desktop notification for a handed-over job that failed.
pub type Notifier = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct Jobs {
    registry: std::sync::Mutex<Registry>,
    changed: tokio::sync::Notify,
    notify: Notifier,
}

impl Default for Jobs {
    fn default() -> Self {
        Self::new(Arc::new(crate::notify::send))
    }
}

/// Why a hand-over was not adopted; its descriptors are closed, so the helper
/// sees its input end and cancels by itself.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused(pub String);

impl Jobs {
    pub fn new(notify: Notifier) -> Self {
        Self {
            registry: std::sync::Mutex::new(Registry::default()),
            changed: tokio::sync::Notify::new(),
            notify,
        }
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn stopping(&self) -> bool {
        self.registry().stopping
    }

    pub fn list(&self) -> Vec<HeldJob> {
        let now = Instant::now();
        let mut r = self.registry();
        r.prune(now);
        r.entries.iter().map(|e| e.held(now)).collect()
    }

    /// Asks held job `id` to stop; a job already cancelling is asked again.
    pub fn cancel(&self, id: Uuid) -> Result<(), String> {
        let mut r = self.registry();
        let Some(e) = r.entries.iter_mut().find(|e| e.id == id) else {
            tracing::info!(target: "draked::jobs", job = %id, "cancel refused: no such held job");
            return Err(format!("draked holds no job {id}"));
        };
        if let Status::Ended { outcome, .. } = &e.status {
            tracing::info!(target: "draked::jobs", job = %id, outcome, "cancel refused: already ended");
            return Err(format!("held job {id} already ended: {outcome}"));
        }
        if e.status == Status::Cancelling {
            tracing::debug!(target: "draked::jobs", job = %id, "cancel repeated");
        }
        e.cancel("CancelHeldJob");
        Ok(())
    }

    /// Takes over a helper from a closing window. Once the descriptors are
    /// here every path ends cleanly: the job is adopted and runs, or is
    /// adopted and cancelled while draked stops, or the descriptors close
    /// and the helper cancels by itself.
    pub fn adopt(self: &Arc<Self>, a: Adoption, fds: Vec<OwnedFd>) -> Result<Uuid, Refused> {
        let refuse = |why: String| {
            tracing::warn!(target: "draked::jobs", job = %a.job, kind = a.kind.name(),
                pid = a.helper_pid, "hand-over refused, descriptors closed: {why}");
            Err(Refused(why))
        };
        if a.helper_abi != drake_fsio::HELPER_ABI {
            return refuse(format!(
                "helper ABI {} is not draked's {}",
                a.helper_abi,
                drake_fsio::HELPER_ABI
            ));
        }
        if self.registry().entries.iter().any(|e| e.id == a.job) {
            return refuse("a job with this id is already held".into());
        }
        let want = if a.stderr { 4 } else { 3 };
        if fds.len() != want {
            return refuse(format!("{} descriptors, expected {want}", fds.len()));
        }
        let mut fds = fds.into_iter();
        let (Some(stdin), Some(stdout)) = (fds.next(), fds.next()) else {
            return refuse("descriptors missing".into());
        };
        let stderr = if a.stderr { fds.next() } else { None };
        let Some(pidfd) = fds.next() else {
            return refuse("no pidfd".into());
        };
        let kill_fd = match pidfd.try_clone() {
            Ok(fd) => fd,
            Err(e) => return refuse(format!("cannot keep the pidfd: {e}")),
        };
        let progress = Arc::new(Progress::new());
        let (cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
        let job = a.job;
        let kind = a.kind;
        let pid = a.helper_pid;
        let run = match start(
            kind, job, pid, pidfd, stdin, stdout, stderr, a.state, a.tail, &progress, cancel_rx,
        ) {
            Ok(run) => run,
            Err(why) => return refuse(why),
        };
        let stopping = {
            let mut r = self.registry();
            r.entries.push(Entry {
                id: job,
                kind,
                label: a.label.clone(),
                paths: a.paths,
                origin: a.origin.clone(),
                progress,
                cancel: Some(cancel_tx),
                pidfd: Some(kill_fd),
                stop_grace: a.stop_grace,
                status: Status::Running,
            });
            r.stopping
        };
        tracing::info!(target: "draked::jobs", %job, kind = kind.name(), pid,
            journal = a.journal.as_deref().unwrap_or("-"), origin_pid = a.origin.pid,
            origin_window = a.origin.window, origin_build = %a.origin.build, label = %a.label,
            "adopted");
        let jobs = self.clone();
        let label = a.label;
        drake_core::TOKIO.spawn(async move {
            let ended = run.await;
            jobs.ended(job, &label, &ended);
        });
        if stopping {
            // Adopted while stopping: it is cancelled like every other held job.
            if let Some(e) = self.registry().entries.iter_mut().find(|e| e.id == job) {
                e.cancel("draked is stopping");
            }
        }
        self.changed.notify_waiters();
        Ok(job)
    }

    fn ended(&self, job: Uuid, label: &str, ended: &Ended) {
        let now = Instant::now();
        let kind = {
            let mut r = self.registry();
            let Some(e) = r.entries.iter_mut().find(|e| e.id == job) else {
                tracing::warn!(target: "draked::jobs", %job, "a job ended that the registry does not hold");
                return;
            };
            e.status = Status::Ended {
                outcome: ended.outcome.clone(),
                failed: ended.failed,
                at: now,
            };
            e.cancel = None;
            e.pidfd = None;
            let kind = e.kind;
            r.prune(now);
            kind
        };
        if ended.failed {
            tracing::warn!(target: "draked::jobs", %job, kind = kind.name(), outcome = %ended.outcome, "ended: failed");
            (self.notify)(&format!("Drake: {label} failed"), &ended.outcome);
        } else {
            tracing::info!(target: "draked::jobs", %job, kind = kind.name(), outcome = %ended.outcome, "ended");
        }
        self.changed.notify_waiters();
    }

    /// Stops every held job: cancels them all, waits up to each job's grace,
    /// kills the helpers still running by pidfd, gives their pumps
    /// [`REAP_GRACE`] and returns. A helper that cannot be killed keeps its
    /// journal for recovery at the next start.
    pub async fn stop(&self, cause: &str) -> StopSummary {
        let started = tokio::time::Instant::now();
        let held = {
            let mut r = self.registry();
            r.stopping = true;
            let mut held = 0;
            for e in &mut r.entries {
                if e.cancel(cause) {
                    held += 1;
                }
            }
            held
        };
        let mut killed = 0;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let now = tokio::time::Instant::now();
            let next = {
                let mut r = self.registry();
                let mut next: Option<tokio::time::Instant> = None;
                for e in r.entries.iter_mut().filter(|e| e.live()) {
                    let due = started + e.stop_grace;
                    if now >= due {
                        if let Some(fd) = e.pidfd.take() {
                            tracing::warn!(target: "draked::jobs", job = %e.id, kind = e.kind.name(),
                                grace = ?e.stop_grace, "stop deadline passed; killing the helper");
                            match rustix::process::pidfd_send_signal(
                                &fd,
                                rustix::process::Signal::KILL,
                            ) {
                                Ok(()) | Err(rustix::io::Errno::SRCH) => killed += 1,
                                Err(err) => tracing::warn!(target: "draked::jobs", job = %e.id,
                                    "cannot kill the helper: {err}; its journal stays for recovery"),
                            }
                        }
                    } else {
                        next = Some(next.map_or(due, |n| n.min(due)));
                    }
                }
                next
            };
            let live = self.registry().entries.iter().filter(|e| e.live()).count();
            if live == 0 {
                break;
            }
            if let Some(at) = next {
                let _ = tokio::time::timeout_at(at, notified).await;
                continue;
            }
            // Every live helper was killed: its pump gets the reap grace.
            let _ = tokio::time::timeout(REAP_GRACE, async {
                loop {
                    let notified = self.changed.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if self.registry().entries.iter().all(|e| !e.live()) {
                        return;
                    }
                    notified.await;
                }
            })
            .await;
            break;
        }
        let r = self.registry();
        let left = r.entries.iter().filter(|e| e.live()).count();
        let summary = StopSummary {
            held,
            cancelled: held.saturating_sub(killed).saturating_sub(left),
            killed,
            left,
        };
        tracing::info!(target: "draked::jobs", held = summary.held, cancelled = summary.cancelled,
            killed = summary.killed, left = summary.left, "stop summary");
        if left > 0 {
            tracing::warn!(target: "draked::jobs", left, "helpers still running at exit; their journals are offered at the next start");
        }
        summary
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopSummary {
    pub held: usize,
    pub cancelled: usize,
    pub killed: usize,
    pub left: usize,
}

type Run = std::pin::Pin<Box<dyn std::future::Future<Output = Ended> + Send>>;

// The descriptors and state are the whole hand-over; a struct would only rename them.
#[allow(clippy::too_many_arguments)]
fn start(
    kind: HeldKind,
    job: Uuid,
    pid: u32,
    pidfd: OwnedFd,
    stdin: OwnedFd,
    stdout: OwnedFd,
    stderr: Option<OwnedFd>,
    state: serde_json::Value,
    tail: Vec<u8>,
    progress: &Arc<Progress>,
    cancel_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
) -> Result<Run, String> {
    use drake_fsio::ops::{reversal_helper, transfer_helper, trash_batch};
    fn parts<S: serde::de::DeserializeOwned>(
        pid: u32,
        pidfd: OwnedFd,
        stdin: OwnedFd,
        stdout: OwnedFd,
        stderr: Option<OwnedFd>,
        state: serde_json::Value,
        tail: Vec<u8>,
    ) -> Result<Parts<S>, String> {
        let state: S = serde_json::from_value(state).map_err(|e| format!("bad state: {e}"))?;
        let _guard = drake_core::TOKIO.enter();
        Parts::adopt(pid, pidfd, stdin, stdout, stderr, state, tail)
            .map_err(|e| format!("cannot adopt the helper: {e}"))
    }
    let progress = progress.clone();
    Ok(match kind {
        HeldKind::Transfer => {
            let parts = parts::<transfer_helper::client::TransferState>(
                pid, pidfd, stdin, stdout, stderr, state, tail,
            )?;
            Box::pin(async move {
                use transfer_helper::client::TransferResult;
                let (result, child) =
                    transfer_helper::client::adopt(job, parts, progress, cancel_rx).await;
                match result {
                    TransferResult::Ok { committed, .. } => {
                        let outcome = format!("done: {} item(s) committed", committed.len());
                        // Recorded before the Ack, as the window folds before it.
                        child.ack();
                        tracing::info!(target: "draked::jobs", %job, "ack sent");
                        Ended {
                            outcome,
                            failed: false,
                        }
                    }
                    TransferResult::Cancelled => Ended {
                        outcome: "cancelled; rolled back".into(),
                        failed: false,
                    },
                    TransferResult::Failed { message, known } => Ended {
                        outcome: if known {
                            message
                        } else {
                            format!("ended without a result: {message}")
                        },
                        failed: true,
                    },
                    TransferResult::Detached(_) => Ended {
                        outcome: "ended without a result: detached without a request".into(),
                        failed: true,
                    },
                }
            })
        }
        HeldKind::Trash => {
            let parts = parts::<trash_batch::client::TrashState>(
                pid, pidfd, stdin, stdout, stderr, state, tail,
            )?;
            Box::pin(async move {
                match trash_batch::client::adopt(job, parts, progress, cancel_rx).await {
                    Ok(report) => trash_ended(&report),
                    Err(reason) => Ended {
                        outcome: format!("ended without a result: {reason}"),
                        failed: true,
                    },
                }
            })
        }
        HeldKind::Reversal => {
            let parts = parts::<reversal_helper::client::ReversalState>(
                pid, pidfd, stdin, stdout, stderr, state, tail,
            )?;
            Box::pin(async move {
                use reversal_helper::client::ReversalResult;
                let (result, child) =
                    reversal_helper::client::adopt(job, parts, progress, cancel_rx).await;
                let ended = match result {
                    ReversalResult::Done { message, .. } => Ended {
                        outcome: message.map_or_else(|| "done".into(), |m| format!("done: {m}")),
                        failed: false,
                    },
                    ReversalResult::Cancelled { .. } => Ended {
                        outcome: "cancelled; compensated".into(),
                        failed: false,
                    },
                    ReversalResult::Failed { message, .. } => Ended {
                        outcome: message,
                        failed: true,
                    },
                    ReversalResult::Died { message, .. } | ReversalResult::Protocol { message } => {
                        Ended {
                            outcome: format!(
                                "ended without a result: {message}; its journal is offered at the next start"
                            ),
                            failed: true,
                        }
                    }
                    ReversalResult::NotStarted { .. } | ReversalResult::Detached(_) => Ended {
                        outcome: "ended without a result".into(),
                        failed: true,
                    },
                };
                child.ack();
                ended
            })
        }
    })
}

fn trash_ended(report: &drake_fsio::ops::trash_batch::report::TrashReport) -> Ended {
    use drake_fsio::ops::trash_batch::report::TrashEnd;
    let trashed = report.trashed_count();
    let total = report.operands.len();
    match &report.end {
        TrashEnd::Complete if trashed == total => Ended {
            outcome: format!("done: {trashed} item(s) trashed"),
            failed: false,
        },
        TrashEnd::Complete => Ended {
            outcome: format!("{trashed} of {total} item(s) trashed; the rest failed"),
            failed: true,
        },
        TrashEnd::Stopped => Ended {
            outcome: format!("stopped: {trashed} of {total} item(s) trashed"),
            failed: false,
        },
        TrashEnd::Stalled => Ended {
            outcome: format!("stalled and stopped: {trashed} of {total} item(s) trashed"),
            failed: true,
        },
        TrashEnd::Broken { reason } => Ended {
            outcome: format!("{reason}: {trashed} of {total} item(s) trashed"),
            failed: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin() -> JobOrigin {
        JobOrigin {
            pid: 1,
            window: 1,
            build: "test".into(),
        }
    }

    fn entry(id: u128, status: Status) -> Entry {
        Entry {
            id: Uuid::from_u128(id),
            kind: HeldKind::Transfer,
            label: format!("job {id}"),
            paths: Vec::new(),
            origin: origin(),
            progress: Arc::new(Progress::new()),
            cancel: None,
            pidfd: None,
            stop_grace: Duration::from_secs(30),
            status,
        }
    }

    #[test]
    fn ended_jobs_stay_an_hour_and_only_the_newest_32() {
        let now = Instant::now();
        let mut r = Registry::default();
        r.entries.push(entry(0, Status::Running));
        r.entries.push(entry(
            1,
            Status::Ended {
                outcome: "old".into(),
                failed: false,
                at: now.checked_sub(KEEP_FOR + Duration::from_secs(1)).unwrap(),
            },
        ));
        for i in 0..40u32 {
            r.entries.push(entry(
                100 + u128::from(i),
                Status::Ended {
                    outcome: "done".into(),
                    failed: false,
                    at: now
                        .checked_sub(Duration::from_secs(u64::from(40 - i)))
                        .unwrap(),
                },
            ));
        }
        r.prune(now);
        assert!(
            r.entries.iter().any(|e| e.id == Uuid::from_u128(0)),
            "a running job always stays"
        );
        assert!(
            !r.entries.iter().any(|e| e.id == Uuid::from_u128(1)),
            "older than an hour"
        );
        let ended: Vec<u128> = r
            .entries
            .iter()
            .filter(|e| !e.live())
            .map(|e| e.id.as_u128())
            .collect();
        assert_eq!(ended.len(), KEEP_ENDED);
        assert_eq!(ended.first(), Some(&108), "the oldest eight went");
    }

    struct Fake {
        dir: PathBuf,
        child: std::process::Child,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    use std::path::PathBuf;

    /// A stand-in transfer helper running `script`, with `reply` written to
    /// `reply.bin` next to it, and the descriptors a hand-over passes.
    fn fake(script: &str, reply: &[u8]) -> (Fake, Vec<OwnedFd>) {
        use std::os::fd::OwnedFd;
        let dir = std::env::temp_dir().join(format!("draked-jobs-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("reply.bin"), reply).unwrap();
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .current_dir(&dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdin = OwnedFd::from(child.stdin.take().unwrap());
        let stdout = OwnedFd::from(child.stdout.take().unwrap());
        let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        let pidfd = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()).unwrap();
        (Fake { dir, child }, vec![stdin, stdout, pidfd])
    }

    fn adoption(job: Uuid, pid: u32) -> Adoption {
        Adoption {
            job,
            kind: HeldKind::Transfer,
            label: "Copy 1 item".into(),
            paths: vec!["/s/a".into()],
            journal: None,
            helper_pid: pid,
            helper_abi: drake_fsio::HELPER_ABI.into(),
            stderr: false,
            state: serde_json::to_value(drake_fsio::ops::transfer_helper::client::TransferState {
                progress: drake_fsio::ops::transfer::ProgressSnapshot {
                    bytes: 5,
                    ..Default::default()
                },
                cancel_left_ms: None,
            })
            .unwrap(),
            tail: Vec::new(),
            origin: origin(),
            stop_grace: Duration::from_secs(30),
        }
    }

    fn cancelled_frame() -> Vec<u8> {
        let mut out = Vec::new();
        drake_fsio::ops::transfer_helper::wire::Event::Cancelled {
            recovery_retained: false,
        }
        .write(&mut out)
        .unwrap();
        out
    }

    async fn until_ended(jobs: &Jobs, id: Uuid) -> HeldJob {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let held = jobs
                .list()
                .into_iter()
                .find(|j| j.id == id)
                .expect("listed");
            if matches!(held.state, HeldState::Ended { .. }) {
                return held;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "never ended: {held:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Adopted while draked stops: the job is cancelled, the helper answers
    /// the cancel, and nothing is notified for a clean cancel.
    #[test]
    fn a_job_adopted_while_stopping_is_adopted_and_cancelled() {
        let notified = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = notified.clone();
        let jobs = Arc::new(Jobs::new(Arc::new(move |s, _| {
            seen.lock().unwrap().push(s.to_owned());
        })));
        jobs.registry().stopping = true;
        let (fake, fds) = fake("head -c 1 >/dev/null; cat reply.bin", &cancelled_frame());
        let id = Uuid::new_v4();
        let held = drake_core::TOKIO.block_on(async {
            jobs.adopt(adoption(id, fake.child.id()), fds)
                .expect("adopted");
            until_ended(&jobs, id).await
        });
        assert_eq!(held.progress.bytes, 5, "the progress came along");
        assert!(
            matches!(&held.state, HeldState::Ended { failed: false, outcome, .. } if outcome.contains("cancelled")),
            "{held:?}"
        );
        assert!(
            notified.lock().unwrap().is_empty(),
            "no notification for a clean cancel"
        );
    }

    #[test]
    fn a_foreign_helper_abi_or_a_missing_descriptor_closes_the_hand_over() {
        let jobs = Arc::new(Jobs::new(Arc::new(|_, _| {})));
        let (first, fds) = fake("cat >/dev/null", b"");
        let mut a = adoption(Uuid::new_v4(), first.child.id());
        a.helper_abi = "another".into();
        let refused = drake_core::TOKIO.block_on(async { jobs.adopt(a, fds) });
        assert!(refused.is_err());
        let (fake2, mut fds) = fake("cat >/dev/null", b"");
        fds.pop();
        let refused = drake_core::TOKIO
            .block_on(async { jobs.adopt(adoption(Uuid::new_v4(), fake2.child.id()), fds) });
        assert!(refused.is_err());
        assert_eq!(jobs.list(), Vec::<HeldJob>::new());
        // The helpers' input closed with the refused descriptors: `cat` ends.
        let mut fake = first;
        let deadline = Instant::now() + Duration::from_secs(5);
        while fake.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the helper never saw its input end"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A stop cancels every held job; a helper that ignores the cancel is
    /// killed at its grace and the stop still returns, failure notified.
    #[test]
    fn a_stop_kills_a_helper_that_outlives_its_grace() {
        let notified = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = notified.clone();
        let jobs = Arc::new(Jobs::new(Arc::new(move |s, _| {
            seen.lock().unwrap().push(s.to_owned());
        })));
        let (fake, fds) = fake("exec sleep 60", b"");
        let id = Uuid::new_v4();
        let mut a = adoption(id, fake.child.id());
        a.stop_grace = Duration::from_millis(300);
        let (summary, took) = drake_core::TOKIO.block_on(async {
            jobs.adopt(a, fds).expect("adopted");
            let started = tokio::time::Instant::now();
            let summary = jobs.stop("test").await;
            (summary, started.elapsed())
        });
        assert_eq!(summary.held, 1);
        assert_eq!(summary.killed, 1);
        assert_eq!(
            summary.left, 0,
            "the killed helper's pump ended: {summary:?}"
        );
        assert!(took < Duration::from_secs(5), "{took:?}");
        assert!(jobs.stopping());
        let held = jobs.list().into_iter().find(|j| j.id == id).unwrap();
        assert!(
            matches!(held.state, HeldState::Ended { failed: true, .. }),
            "{held:?}"
        );
        assert_eq!(notified.lock().unwrap().len(), 1, "a failure is notified");
    }

    #[test]
    fn a_cancel_reaches_only_a_live_job() {
        let jobs = Jobs::new(Arc::new(|_, _| {}));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        {
            let mut r = jobs.registry();
            let mut running = entry(1, Status::Running);
            running.cancel = Some(tx);
            r.entries.push(running);
            r.entries.push(entry(
                2,
                Status::Ended {
                    outcome: "done".into(),
                    failed: false,
                    at: Instant::now(),
                },
            ));
        }
        assert_eq!(jobs.cancel(Uuid::from_u128(1)), Ok(()));
        assert!(rx.try_recv().is_ok(), "the pump got the cancel");
        assert!(matches!(jobs.list()[0].state, HeldState::Cancelling));
        assert_eq!(
            jobs.cancel(Uuid::from_u128(1)),
            Ok(()),
            "a repeat is no error"
        );
        assert!(rx.try_recv().is_ok(), "a repeat reaches the pump again");
        assert_eq!(
            jobs.cancel(Uuid::from_u128(2)),
            Err(format!(
                "held job {} already ended: done",
                Uuid::from_u128(2)
            ))
        );
        assert_eq!(
            jobs.cancel(Uuid::from_u128(3)),
            Err(format!("draked holds no job {}", Uuid::from_u128(3)))
        );
    }
}
