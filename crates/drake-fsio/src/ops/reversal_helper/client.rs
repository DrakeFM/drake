use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

use crate::ops::edit::FileEdit;
use crate::ops::transfer::Progress;
use crate::ops::undo::Breakage;
use crate::ops::undo::Direction;

use super::wire::{Command, Event, Phase};

const CANCEL_GRACE: Duration = crate::tuning::jobs::CANCEL_GRACE;

const SHUTDOWN_REAP_GRACE: Duration = crate::tuning::jobs::SHUTDOWN_REAP_GRACE;

static COHORT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn shutdown() -> &'static tokio::sync::watch::Sender<u64> {
    static SHUTDOWN: std::sync::OnceLock<tokio::sync::watch::Sender<u64>> =
        std::sync::OnceLock::new();
    SHUTDOWN.get_or_init(|| tokio::sync::watch::channel(0).0)
}

pub fn current_cohort() -> u64 {
    COHORT.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn shutdown_cohort() -> u64 {
    COHORT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

pub fn kill_for_shutdown(mark: u64) {
    tracing::warn!(
        mark,
        "app shutdown deadline passed; killing the workers of closed windows' jobs"
    );
    shutdown().send_modify(|killed| *killed = (*killed).max(mark));
}

#[derive(Debug, Default)]
pub struct ShutdownDeadlines {
    pending: Vec<(std::time::Instant, u64)>,
    covered: u64,
}

impl ShutdownDeadlines {
    pub fn observe(
        &mut self,
        windowless: bool,
        now: std::time::Instant,
        grace: Duration,
        live_from: impl FnOnce(u64) -> usize,
        mark: impl FnOnce() -> u64,
    ) -> Vec<u64> {
        if windowless && live_from(self.covered) > 0 {
            let mark = mark();
            tracing::info!(?grace, mark, "job shutdown deadline started");
            self.pending.push((now + grace, mark));
            self.covered = mark;
        }
        let (due, pending): (Vec<_>, Vec<_>) = self.pending.iter().partition(|(at, _)| *at <= now);
        self.pending = pending;
        due.into_iter().map(|(_, mark)| mark).collect()
    }
}

fn doomed(born: u64, killed: u64) -> bool {
    born < killed
}

pub(crate) fn is_doomed(born: u64) -> bool {
    doomed(born, *shutdown().borrow())
}

pub async fn until_doomed(quit: &mut tokio::sync::watch::Receiver<u64>, born: u64) {
    if quit.wait_for(|killed| doomed(born, *killed)).await.is_err() {
        std::future::pending::<()>().await;
    }
}

pub(crate) async fn until_doomed_opt(
    quit: &mut tokio::sync::watch::Receiver<u64>,
    born: Option<u64>,
) {
    match born {
        Some(born) => until_doomed(quit, born).await,
        None => std::future::pending::<()>().await,
    }
}

#[cfg(feature = "test-hooks")]
pub mod test_hooks {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    pub(super) static STALL_REAP: AtomicBool = AtomicBool::new(false);
    pub(super) static FAIL_KILL: AtomicBool = AtomicBool::new(false);
    pub(super) static SPAWNS: AtomicUsize = AtomicUsize::new(0);

    pub fn stall_reap(on: bool) {
        STALL_REAP.store(on, Ordering::SeqCst);
    }

    pub fn fail_kill(on: bool) {
        FAIL_KILL.store(on, Ordering::SeqCst);
    }

    pub fn spawns() -> usize {
        SPAWNS.load(Ordering::SeqCst)
    }
}

#[cfg_attr(not(feature = "test-hooks"), allow(unused_variables))]
fn compensation_idle(env: &[(std::ffi::OsString, std::ffi::OsString)]) -> Duration {
    #[cfg(feature = "test-hooks")]
    if let Some(ms) = env
        .iter()
        .find(|(k, _)| k == "DRAKE_TEST_COMPENSATION_IDLE_MS")
        .and_then(|(_, v)| v.to_str()?.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    crate::tuning::jobs::COMPENSATION_IDLE
}

#[derive(Debug, Default)]
struct Escalation {
    cancelled: bool,
    compensating: bool,
    deadline: Option<tokio::time::Instant>,
    work: Option<(u64, u64)>,
    total: Option<u64>,
}

impl Escalation {
    fn cancel(&mut self, now: tokio::time::Instant, grace: Duration) {
        if !self.cancelled {
            self.cancelled = true;
            self.deadline = Some(now + grace);
        }
    }

    #[cfg(feature = "test-hooks")]
    fn held_at_gate(&mut self) {
        if self.compensating {
            self.deadline = None;
        }
    }

    #[cfg(feature = "test-hooks")]
    fn released_from_gate(&mut self, now: tokio::time::Instant, idle: Duration) {
        if self.compensating {
            self.deadline = Some(now + idle);
        }
    }

    fn transfer_progress(&self) -> Result<(), String> {
        if self.compensating {
            return Err("reversal worker reported transfer progress while compensating".into());
        }
        Ok(())
    }

    fn compensating(&mut self, now: tokio::time::Instant, idle: Duration) -> Result<(), String> {
        if !self.cancelled || self.compensating {
            return Err("reversal worker started an unrequested or repeated compensation".into());
        }
        self.compensating = true;
        self.deadline = Some(now + idle);
        Ok(())
    }

    fn compensation_progress(
        &mut self,
        now: tokio::time::Instant,
        idle: Duration,
        done_units: u64,
        total_units: Option<u64>,
        bytes: u64,
    ) -> Result<(), String> {
        if !self.compensating {
            return Err("reversal worker reported compensation before compensating".into());
        }
        match (self.total, total_units) {
            (Some(known), Some(t)) if known != t => {
                return Err("reversal worker changed its compensation total".into())
            }
            (Some(_), None) => return Err("reversal worker lost its compensation total".into()),
            _ => self.total = total_units.or(self.total),
        }
        let (last_units, last_bytes) = self.work.unwrap_or((0, 0));
        if done_units < last_units || bytes < last_bytes {
            return Err("reversal worker compensation counters ran backwards".into());
        }
        // Only real work renews the compensation stall deadline.
        if done_units > last_units || bytes > last_bytes {
            self.deadline = Some(now + idle);
        }
        self.work = Some((done_units, bytes));
        Ok(())
    }
}

pub struct ReversalRequest {
    pub id: Uuid,
    pub direction: Direction,
    pub edit: FileEdit,
    pub retry: Option<Uuid>,
    pub cohort: u64,
}

#[derive(Debug)]
pub enum ReversalResult {
    Done {
        breakage: Breakage,
        message: Option<String>,
        edit: Option<FileEdit>,
        retry: Option<Uuid>,
    },
    Failed {
        message: String,
        edit: Option<FileEdit>,
        retry: Option<Uuid>,
    },
    Cancelled {
        edit: FileEdit,
    },
    Died {
        message: String,
        abandoned: bool,
    },
    Protocol {
        message: String,
    },
    NotStarted {
        edit: FileEdit,
    },
}

#[derive(Debug)]
pub struct ReversalChild {
    ack_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl ReversalChild {
    pub fn none() -> Self {
        Self { ack_tx: None }
    }

    pub fn ack(mut self) {
        if let Some(tx) = self.ack_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub type CancelRx = tokio::sync::mpsc::UnboundedReceiver<()>;
pub type CancelTx = tokio::sync::mpsc::UnboundedSender<()>;

pub async fn run(
    request: ReversalRequest,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
) -> (ReversalResult, ReversalChild) {
    pump(
        crate::headless::headless_exe(),
        Vec::new(),
        request,
        progress,
        cancel_rx,
        #[cfg(feature = "test-hooks")]
        None,
    )
    .await
}

pub async fn run_with_exe(
    exe: std::path::PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    request: ReversalRequest,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
) -> (ReversalResult, ReversalChild) {
    pump(
        exe,
        env,
        request,
        progress,
        cancel_rx,
        #[cfg(feature = "test-hooks")]
        None,
    )
    .await
}

#[cfg(feature = "test-hooks")]
pub async fn run_with_exe_observed(
    exe: std::path::PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    request: ReversalRequest,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    spawned: tokio::sync::oneshot::Sender<u32>,
) -> (ReversalResult, ReversalChild) {
    pump(exe, env, request, progress, cancel_rx, Some(spawned)).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KillState {
    NotSent,
    Sent,
    Failed,
}

enum Reaped {
    Exited,
    Abandoned,
}

struct Owner {
    child: crate::ops::child_control::ChildControl,
    progress: Arc<Progress>,
    id: Uuid,
    journal_id: Uuid,
    born: u64,
    quit: tokio::sync::watch::Receiver<u64>,
    kill: KillState,
    killed_at: Option<std::time::SystemTime>,
}

impl Owner {
    fn kill(&mut self) {
        if self.kill == KillState::Sent {
            return;
        }
        self.progress.request_cancel();
        #[cfg(feature = "test-hooks")]
        let sent = if test_hooks::FAIL_KILL.load(std::sync::atomic::Ordering::SeqCst) {
            Err(std::io::Error::other("injected kill failure"))
        } else {
            self.child.start_kill()
        };
        #[cfg(not(feature = "test-hooks"))]
        let sent = self.child.start_kill();
        match sent {
            Ok(()) => {
                self.kill = KillState::Sent;
                self.killed_at = Some(std::time::SystemTime::now());
            }
            Err(e) => {
                if self.kill == KillState::NotSent {
                    tracing::warn!(job_id = %self.id, pid = ?self.child.id(), "cannot stop reversal worker: {e}; files locked until exit confirmed");
                }
                self.kill = KillState::Failed;
            }
        }
    }

    async fn wait_once(
        child: &mut crate::ops::child_control::ChildControl,
        id: Uuid,
        backoff: Duration,
    ) -> Option<crate::ops::child_control::Exit> {
        #[cfg(feature = "test-hooks")]
        while test_hooks::STALL_REAP.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        match child.wait().await {
            Ok(status) => Some(status),
            Err(e) => {
                tracing::warn!(job_id = %id, "cannot confirm reversal worker exit: {e}; retrying");
                tokio::time::sleep(backoff).await;
                None
            }
        }
    }

    async fn reap_with(
        &mut self,
        mut deadline: Option<tokio::time::Instant>,
        observe_quit: bool,
    ) -> Reaped {
        enum Step {
            Wait(Option<crate::ops::child_control::Exit>),
            Deadline,
            Doomed,
            Grace,
        }
        let mut backoff = Duration::from_millis(100);
        let mut grace_end: Option<tokio::time::Instant> = None;
        let mut retry_logged = false;
        loop {
            let born = self.born;
            let step = {
                let attempt = Self::wait_once(&mut self.child, self.id, backoff);
                tokio::pin!(attempt);
                tokio::select! {
                    status = &mut attempt => Step::Wait(status),
                    () = sleep_until_opt(deadline) => Step::Deadline,
                    () = until_doomed(&mut self.quit, born), if observe_quit && grace_end.is_none() => Step::Doomed,
                    () = sleep_until_opt(grace_end) => Step::Grace,
                }
            };
            match step {
                Step::Wait(Some(_)) => return Reaped::Exited,
                Step::Wait(None) => backoff = (backoff * 2).min(Duration::from_secs(1)),
                Step::Deadline => {
                    self.kill();
                    deadline = None;
                }
                Step::Doomed => {
                    self.kill();
                    grace_end = Some(tokio::time::Instant::now() + SHUTDOWN_REAP_GRACE);
                }
                Step::Grace if self.kill == KillState::Sent => return Reaped::Abandoned,
                Step::Grace => {
                    if !retry_logged {
                        retry_logged = true;
                        tracing::warn!(job_id = %self.id, pid = ?self.child.id(), "reversal worker could not be killed at shutdown; still waiting for it");
                    }
                    self.kill();
                    grace_end = Some(tokio::time::Instant::now() + Duration::from_secs(1));
                }
            }
        }
    }

    async fn finish(
        mut self,
        deadline: Option<tokio::time::Instant>,
        mut result: ReversalResult,
    ) -> (ReversalResult, ReversalChild) {
        if let Reaped::Abandoned = self.reap_with(deadline, true).await {
            abandon(self);
            if let ReversalResult::Died { abandoned, .. } = &mut result {
                *abandoned = true;
            }
        }
        (result, ReversalChild { ack_tx: None })
    }

    async fn fail(mut self, result: ReversalResult) -> (ReversalResult, ReversalChild) {
        self.kill();
        self.finish(None, result).await
    }
}

async fn sleep_until_opt(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

fn abandon(mut owner: Owner) {
    let reaper = Uuid::new_v4();
    crate::WRITE_LOCK.rekey(owner.id, reaper);
    let pid = owner.child.id();
    tracing::warn!(job_id = %owner.id, journal_id = %owner.journal_id, ?pid,
        "reversal worker killed at shutdown but not yet exited; abandoned, its journal stays locked until it does");
    drake_core::TOKIO.spawn(async move {
        if let (Some(pid), Some(killed_at)) = (pid, owner.killed_at) {
            let record = crate::ops::journal_claim::AbandonRecord { pid, job_id: owner.id, killed_at };
            let journal_id = owner.journal_id;
            let _ = tokio::task::spawn_blocking(move || crate::ops::journal_claim::write_abandon_record(journal_id, &record)).await;
        }
        let mut backoff = Duration::from_millis(100);
        while Owner::wait_once(&mut owner.child, owner.id, backoff).await.is_none() {
            backoff = (backoff * 2).min(Duration::from_secs(1));
        }
        tracing::info!(job_id = %owner.id, "abandoned reversal worker exited; releasing its write locks");
        crate::WRITE_LOCK.release_job(reaper);
    });
}

fn parked(
    mut owner: Owner,
    mut stdin: tokio::process::ChildStdin,
    result: ReversalResult,
) -> (ReversalResult, ReversalChild) {
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<()>();
    drake_core::TOKIO.spawn(async move {
        if ack_rx.await.is_ok() {
            if let Err(e) = Command::Ack.write_async(&mut stdin).await {
                tracing::warn!("cannot acknowledge reversal: {e}; recovery journal retained");
                owner.kill();
            }
        }
        drop(stdin);
        owner.reap_with(None, false).await;
    });
    (
        result,
        ReversalChild {
            ack_tx: Some(ack_tx),
        },
    )
}

fn mirror(
    progress: &Progress,
    phase: Phase,
    done_bytes: u64,
    done_items: u64,
    total_bytes: u64,
    total_items: u64,
    scan_done: bool,
) {
    let items = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
    progress.set_bytes(done_bytes);
    progress.set_items(items(done_items));
    progress.set_total_bytes(total_bytes);
    progress.set_total_items(items(total_items));
    progress.set_scan_done(scan_done);
    progress.set_preparing(phase == Phase::Indeterminate);
}

async fn pump(
    exe: std::path::PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    request: ReversalRequest,
    progress: Arc<Progress>,
    mut cancel_rx: CancelRx,
    #[cfg(feature = "test-hooks")] spawned: Option<tokio::sync::oneshot::Sender<u32>>,
) -> (ReversalResult, ReversalChild) {
    use std::process::Stdio;
    let no_child = || ReversalChild { ack_tx: None };
    let born = request.cohort;
    // Subscribe before checking shutdown so no mark can fall between them.
    let mut quitting = shutdown().subscribe();
    if is_doomed(born) {
        return (
            ReversalResult::NotStarted { edit: request.edit },
            no_child(),
        );
    }
    #[cfg(feature = "test-hooks")]
    let gate = match crate::ops::wayland_test::reserve_reversal() {
        Ok(gate) => gate,
        Err(message) => return (ReversalResult::Protocol { message }, no_child()),
    };
    let mut cmd = tokio::process::Command::new(&exe);
    cmd.arg("--reversal-job")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let idle = compensation_idle(&env);
    cmd.envs(env);
    #[cfg(feature = "test-hooks")]
    {
        cmd.env("DRAKE_TEST_JOB_ID", request.id.to_string());
        cmd.env_remove("DRAKE_TEST_WAYLAND_REVERSAL");
        if let Some((_, _, name)) = &gate {
            cmd.env("DRAKE_TEST_WAYLAND_REVERSAL", name);
        }
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return (
                ReversalResult::Protocol {
                    message: format!("reversal helper spawn failed: {e}"),
                },
                no_child(),
            );
        }
    };
    #[cfg(feature = "test-hooks")]
    test_hooks::SPAWNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    #[cfg(feature = "test-hooks")]
    if let (Some(tx), Some(pid)) = (spawned, child.id()) {
        let _ = tx.send(pid);
    }
    let (child_stdin, child_stdout, child_stderr) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let owner = Owner {
        child: crate::ops::child_control::ChildControl::spawned(child),
        progress: progress.clone(),
        id: request.id,
        journal_id: request.retry.unwrap_or(request.id),
        born,
        quit: shutdown().subscribe(),
        kill: KillState::NotSent,
        killed_at: None,
    };
    if let Some(stderr) = child_stderr {
        drake_core::TOKIO.spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::warn!("reversal child: {line}");
            }
        });
    }
    let Some(mut stdin) = child_stdin else {
        return owner
            .fail(ReversalResult::Protocol {
                message: "reversal helper stdin unavailable".into(),
            })
            .await;
    };
    let Some(mut stdout) = child_stdout else {
        return owner
            .fail(ReversalResult::Protocol {
                message: "reversal helper stdout unavailable".into(),
            })
            .await;
    };

    let start = Command::Start {
        id: request.id,
        direction: request.direction,
        edit: request.edit,
        retry: request.retry,
    };
    let mut cancel_at = None;
    let start_result = {
        let write = start.write_async(&mut stdin);
        tokio::pin!(write);
        loop {
            tokio::select! {
                result = &mut write => break result.map_err(|e| format!("cannot send reversal request: {e}")),
                _ = cancel_rx.recv(), if cancel_at.is_none() => {
                    progress.request_cancel();
                    cancel_at = Some(tokio::time::Instant::now() + CANCEL_GRACE);
                }
                () = async {
                    if let Some(d) = cancel_at { tokio::time::sleep_until(d).await; }
                    else { std::future::pending::<()>().await; }
                } => break Err("reversal interrupted: Start write did not stop after cancellation".into()),
                () = until_doomed(&mut quitting, born) => {
                    break Err("reversal interrupted: the app quit before it finished".into())
                }
            }
        }
    };
    if let Err(message) = start_result {
        return owner
            .fail(ReversalResult::Died {
                message,
                abandoned: false,
            })
            .await;
    }
    let mut esc = Escalation::default();
    if let Some(deadline) = cancel_at {
        esc.cancelled = true;
        esc.deadline = Some(deadline);
        // A shutdown mark during this write is handled again by the event loop.
        tokio::select! {
            _ = tokio::time::timeout_at(deadline, Command::Cancel.write_async(&mut stdin)) => {}
            () = until_doomed(&mut quitting, born) => {}
        }
    }

    let gate_release = async {
        #[cfg(feature = "test-hooks")]
        if let Some((_, rx, _)) = &gate {
            return rx.recv().await.map_err(|e| e.to_string());
        }
        std::future::pending::<Result<bool, String>>().await
    };
    tokio::pin!(gate_release);
    let mut gate_released = false;
    let terminal: Result<Option<Event>, Result<String, String>> = 'events: loop {
        let read = Event::read_async(&mut stdout);
        tokio::pin!(read);
        loop {
            let deadline = esc.deadline;
            tokio::select! {
                released = &mut gate_release, if !gate_released => {
                    gate_released = true;
                    let fail = match released {
                        Ok(fail) => fail,
                        Err(message) => break 'events Err(Err(message)),
                    };
                    #[cfg(feature = "test-hooks")]
                    match tokio::time::timeout(CANCEL_GRACE,
                        (Command::TestGateRelease { fail }).write_async(&mut stdin)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => break 'events Err(Err(format!("cannot release reversal test gate: {e}"))),
                        Err(_) => break 'events Err(Err("reversal test gate release timed out".into())),
                    }
                    #[cfg(feature = "test-hooks")]
                    esc.released_from_gate(tokio::time::Instant::now(), idle);
                    #[cfg(not(feature = "test-hooks"))]
                    let _ = fail;
                }
                () = until_doomed(&mut quitting, born) => {
                    break 'events Err(Ok("reversal interrupted: the app quit before it finished".to_string()))
                }
                _ = cancel_rx.recv(), if !esc.cancelled => {
                    progress.request_cancel();
                    esc.cancel(tokio::time::Instant::now(), CANCEL_GRACE);
                    if let Some(d) = esc.deadline {
                        tokio::select! {
                            _ = tokio::time::timeout_at(d, Command::Cancel.write_async(&mut stdin)) => {}
                            () = until_doomed(&mut quitting, born) => {
                                break 'events Err(Ok("reversal interrupted: the app quit before it finished".to_string()))
                            }
                        }
                    }
                }
                () = async {
                    if let Some(d) = deadline { tokio::time::sleep_until(d).await; }
                    else { std::future::pending::<()>().await; }
                } => break 'events Err(Ok(if esc.compensating {
                    "reversal interrupted: compensation stalled".to_string()
                } else {
                    "reversal interrupted: worker did not stop after Cancel".to_string()
                })),
                event = &mut read => {
                    let now = tokio::time::Instant::now();
                    let checked = match event {
                        #[cfg(feature = "test-hooks")]
                        Ok(Some(Event::TestGateReached)) => match &gate {
                            Some((id, _, _)) => {
                                esc.held_at_gate();
                                crate::ops::wayland_test::reversal_reached(*id)
                            }
                            None => Err("unarmed reversal test gate reached".into()),
                        },
                        Ok(Some(Event::Progress { phase, done_bytes, done_items, total_bytes, total_items, scan_done })) => {
                            esc.transfer_progress().map(|()| {
                                mirror(&progress, phase, done_bytes, done_items, total_bytes, total_items, scan_done);
                            })
                        }
                        Ok(Some(Event::Compensating)) => {
                            tracing::debug!(job_id = %owner.id, "reversal compensating");
                            esc.compensating(now, idle).map(|()| progress.set_compensating())
                        }
                        Ok(Some(Event::CompensationProgress { done_units, total_units, bytes })) => {
                            esc.compensation_progress(now, idle, done_units, total_units, bytes)
                                .map(|()| progress.set_compensation(done_units, total_units))
                        }
                        Ok(Some(event)) => break 'events Ok(Some(event)),
                        Ok(None) => break 'events Ok(None),
                        Err(e) => break 'events Err(Err(format!("reversal helper wire error: {e}"))),
                    };
                    match checked {
                        Ok(()) => break,
                        Err(message) => break 'events Err(Err(message)),
                    }
                }
            }
        }
    };
    let cancel_at = esc.deadline;

    match terminal {
        #[cfg(feature = "test-hooks")]
        Ok(Some(Event::TestGateReached)) => {
            owner
                .fail(ReversalResult::Protocol {
                    message: "unexpected terminal test gate event".into(),
                })
                .await
        }
        Err(Ok(message)) => {
            owner
                .fail(ReversalResult::Died {
                    message,
                    abandoned: false,
                })
                .await
        }
        Err(Err(message)) => owner.fail(ReversalResult::Protocol { message }).await,
        Ok(Some(Event::Done {
            breakage,
            message,
            edit,
            retry,
        })) => parked(
            owner,
            stdin,
            ReversalResult::Done {
                breakage,
                message,
                edit,
                retry,
            },
        ),
        Ok(Some(Event::Failed {
            message,
            edit,
            retry,
            ..
        })) => {
            owner
                .finish(
                    cancel_at,
                    ReversalResult::Failed {
                        message,
                        edit,
                        retry,
                    },
                )
                .await
        }
        Ok(Some(Event::Cancelled { edit })) => {
            parked(owner, stdin, ReversalResult::Cancelled { edit })
        }
        Ok(Some(Event::Compensating | Event::CompensationProgress { .. })) => {
            unreachable!("compensation events are consumed in the loop")
        }
        Ok(Some(Event::Progress { .. })) => unreachable!("Progress is consumed in the loop"),
        Ok(None) => {
            owner
                .finish(
                    cancel_at,
                    ReversalResult::Died {
                        message: "reversal worker exited before reporting a result".into(),
                        abandoned: false,
                    },
                )
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_kills_only_the_cohort_it_covers() {
        let before = 3;
        let mark = before + 1;
        assert!(doomed(before, mark));
        assert!(!doomed(mark, mark), "born after the mark");
        assert!(!doomed(before, 0), "no shutdown yet");
    }

    #[test]
    fn every_uncovered_cohort_gets_its_own_shutdown_deadline() {
        let g = Duration::from_secs(30);
        let t0 = std::time::Instant::now();
        let mut d = ShutdownDeadlines::default();
        let mut live: std::collections::BTreeMap<u64, usize> = [(0, 1)].into();
        let mut cohort = 0;
        let observe = |d: &mut ShutdownDeadlines,
                       windowless,
                       now,
                       live: &std::collections::BTreeMap<u64, usize>,
                       cohort: &mut u64| {
            d.observe(
                windowless,
                now,
                g,
                |c| live.range(c..).map(|(_, n)| n).sum(),
                || {
                    *cohort += 1;
                    *cohort
                },
            )
        };
        assert!(
            observe(&mut d, false, t0, &live, &mut cohort).is_empty(),
            "windows open: no deadline"
        );
        assert!(
            observe(&mut d, true, t0, &live, &mut cohort).is_empty(),
            "close starts deadline 1 (mark 1)"
        );
        assert!(
            observe(
                &mut d,
                true,
                t0 + Duration::from_secs(5),
                &live,
                &mut cohort
            )
            .is_empty(),
            "nothing new uncovered"
        );
        live.insert(1, 1);
        let t1 = t0 + Duration::from_secs(10);
        assert!(
            observe(&mut d, true, t1, &live, &mut cohort).is_empty(),
            "deadline 2 (mark 2) for cohort 1"
        );
        assert_eq!(
            observe(&mut d, true, t0 + g, &live, &mut cohort),
            vec![1],
            "deadline 1 unchanged"
        );
        assert!(
            observe(
                &mut d,
                true,
                t0 + g + Duration::from_secs(1),
                &live,
                &mut cohort
            )
            .is_empty(),
            "due once"
        );
        assert_eq!(observe(&mut d, true, t1 + g, &live, &mut cohort), vec![2]);
        assert_eq!(
            observe(&mut d, true, t1 + g + g, &live, &mut cohort),
            Vec::<u64>::new()
        );
        assert_eq!(cohort, 2, "no deadline without an uncovered worker");
    }

    const GRACE: Duration = Duration::from_secs(4);
    const IDLE: Duration = Duration::from_secs(10);

    fn compensating() -> (Escalation, tokio::time::Instant) {
        let t0 = tokio::time::Instant::now();
        let mut esc = Escalation::default();
        esc.cancel(t0, GRACE);
        esc.compensating(t0, IDLE).unwrap();
        (esc, t0)
    }

    #[test]
    fn stop_deadline_ends_at_compensating_and_stall_clock_begins() {
        let t0 = tokio::time::Instant::now();
        let mut esc = Escalation::default();
        esc.cancel(t0, GRACE);
        assert_eq!(esc.deadline, Some(t0 + GRACE));
        esc.cancel(t0 + Duration::from_secs(1), GRACE);
        assert_eq!(
            esc.deadline,
            Some(t0 + GRACE),
            "a repeated cancel starts no new deadline"
        );
        let t1 = t0 + Duration::from_secs(2);
        esc.compensating(t1, IDLE).unwrap();
        assert_eq!(esc.deadline, Some(t1 + IDLE));
    }

    #[test]
    fn only_compensation_work_renews_the_stall_clock() {
        let (mut esc, t0) = compensating();
        let t1 = t0 + Duration::from_secs(5);
        esc.compensation_progress(t1, IDLE, 0, Some(4), 0).unwrap();
        assert_eq!(
            esc.deadline,
            Some(t0 + IDLE),
            "a frame without work renews nothing"
        );
        esc.compensation_progress(t1, IDLE, 0, Some(4), 4096)
            .unwrap();
        assert_eq!(esc.deadline, Some(t1 + IDLE));
        let t2 = t1 + Duration::from_secs(5);
        esc.compensation_progress(t2, IDLE, 0, Some(4), 4096)
            .unwrap();
        assert_eq!(
            esc.deadline,
            Some(t1 + IDLE),
            "identical frames are no heartbeat"
        );
        esc.compensation_progress(t2, IDLE, 1, Some(4), 4096)
            .unwrap();
        assert_eq!(esc.deadline, Some(t2 + IDLE));
    }

    #[test]
    fn out_of_order_and_backward_frames_are_protocol_errors() {
        let t0 = tokio::time::Instant::now();
        let mut esc = Escalation::default();
        assert!(
            esc.compensating(t0, IDLE).is_err(),
            "compensation without a cancel"
        );
        assert!(
            esc.compensation_progress(t0, IDLE, 0, None, 0).is_err(),
            "progress before compensating"
        );
        let (mut esc, t0) = compensating();
        assert!(esc.compensating(t0, IDLE).is_err(), "repeated compensating");
        assert!(
            esc.transfer_progress().is_err(),
            "transfer progress while compensating"
        );
        esc.compensation_progress(t0, IDLE, 2, Some(4), 100)
            .unwrap();
        assert!(
            esc.compensation_progress(t0, IDLE, 1, Some(4), 100)
                .is_err(),
            "units ran backwards"
        );
        let (mut esc, t0) = compensating();
        esc.compensation_progress(t0, IDLE, 0, Some(4), 100)
            .unwrap();
        assert!(
            esc.compensation_progress(t0, IDLE, 0, Some(4), 50).is_err(),
            "bytes ran backwards"
        );
        let (mut esc, t0) = compensating();
        esc.compensation_progress(t0, IDLE, 0, Some(4), 0).unwrap();
        assert!(
            esc.compensation_progress(t0, IDLE, 0, Some(5), 0).is_err(),
            "total changed"
        );
        let (mut esc, t0) = compensating();
        esc.compensation_progress(t0, IDLE, 0, Some(4), 0).unwrap();
        assert!(
            esc.compensation_progress(t0, IDLE, 0, None, 0).is_err(),
            "total lost"
        );
    }
}
