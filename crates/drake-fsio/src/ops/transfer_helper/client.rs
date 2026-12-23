use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::ops::edit::Leaf;
use crate::ops::transfer::Progress;
use drake_core::command::{ConflictPolicy, JobKind};

use super::wire::{Command, Event};
use crate::ops::child_control::Exit;
use crate::ops::handover::{pipe, Parts, StderrLog};
use crate::ops::wire_frame::FrameDecoder;

const CANCEL_GRACE: Duration = crate::tuning::jobs::CANCEL_GRACE;

#[derive(Debug)]
pub enum TransferResult {
    Ok {
        committed: Vec<PathBuf>,
        leaves: Vec<Leaf>,
        staging: PathBuf,
    },
    Cancelled,
    Failed {
        message: String,
        /// Whether the transfer is known to have changed nothing: the child
        /// reported its failure with nothing retained for recovery, or never
        /// started. False when recovery data may hold committed work.
        known: bool,
    },
    /// The helper was detached at a frame boundary for a hand-over; it keeps
    /// running and this process still owns it until [`Detached::release`].
    Detached(Box<Detached>),
}

/// The pump's state at the frame boundary where it detached.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TransferState {
    pub progress: crate::ops::transfer::ProgressSnapshot,
    /// What was left of the cancel grace when a cancel had been sent.
    pub cancel_left_ms: Option<u64>,
}

/// Asks a running pump to detach its helper at the next frame boundary.
pub type DetachRx = tokio::sync::oneshot::Receiver<()>;
pub type DetachTx = tokio::sync::oneshot::Sender<()>;

/// A transfer detached from its pump: handed over by [`Detached::release`]
/// once the receiver holds its descriptors, or resumed here.
pub struct Detached {
    pub parts: Parts<TransferState>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    born: Option<u64>,
    id: uuid::Uuid,
    #[cfg(feature = "test-hooks")]
    observation: Observation,
}

impl std::fmt::Debug for Detached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Detached")
            .field("id", &self.id)
            .field("parts", &self.parts)
            .finish_non_exhaustive()
    }
}

impl Detached {
    pub fn id(&self) -> uuid::Uuid {
        self.id
    }

    /// The point of no return has passed: this process never writes to the
    /// helper again and gives it up without a kill.
    pub fn release(self) {
        tracing::info!(target: "drake::handover", job_id = %self.id, pid = ?self.parts.pid(),
            "transfer helper released: handed over");
        self.parts.release();
    }

    /// Takes the helper back, cancelling it when `cancel` is set.
    pub async fn resume(self, cancel: bool) -> (TransferResult, TransferChild) {
        let Detached {
            parts,
            progress,
            cancel_rx,
            born,
            id,
            #[cfg(feature = "test-hooks")]
            observation,
        } = self;
        tracing::info!(target: "drake::handover", job_id = %id, cancel, "transfer helper taken back");
        resume_parts(
            id,
            parts,
            progress,
            cancel_rx,
            born,
            #[cfg(feature = "test-hooks")]
            observation,
            cancel,
        )
        .await
    }
}

/// Runs the pump of a helper handed over by another process.
pub async fn adopt(
    id: uuid::Uuid,
    parts: Parts<TransferState>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
) -> (TransferResult, TransferChild) {
    progress.restore(&parts.state.progress);
    resume_parts(
        id,
        parts,
        progress,
        cancel_rx,
        None,
        #[cfg(feature = "test-hooks")]
        Observation::default(),
        false,
    )
    .await
}

#[derive(Debug)]
pub struct TransferChild {
    ack_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl TransferChild {
    pub fn ack(mut self) {
        if let Some(tx) = self.ack_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub type CancelRx = tokio::sync::mpsc::UnboundedReceiver<()>;
pub type CancelTx = tokio::sync::mpsc::UnboundedSender<()>;

pub struct TransferRequest {
    pub id: uuid::Uuid,
    pub kind: JobKind,
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
    pub conflict: ConflictPolicy,
    pub cohort: Option<u64>,
}

pub async fn run(
    request: TransferRequest,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
) -> (TransferResult, TransferChild) {
    pump(
        crate::headless::headless_exe(),
        Vec::new(),
        request,
        progress,
        cancel_rx,
        None,
        #[cfg(feature = "test-hooks")]
        None,
    )
    .await
}

/// [`run`], detaching the helper when `detach` fires while it runs.
pub async fn run_detachable(
    request: TransferRequest,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    detach: DetachRx,
) -> (TransferResult, TransferChild) {
    pump(
        crate::headless::headless_exe(),
        Vec::new(),
        request,
        progress,
        cancel_rx,
        Some(detach),
        #[cfg(feature = "test-hooks")]
        None,
    )
    .await
}

pub async fn run_with_exe(
    exe: std::path::PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    request: TransferRequest,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
) -> (TransferResult, TransferChild) {
    pump(
        exe,
        env,
        request,
        progress,
        cancel_rx,
        None,
        #[cfg(feature = "test-hooks")]
        None,
    )
    .await
}

/// [`run_with_exe`], detaching the helper when `detach` fires while it runs.
pub async fn run_with_exe_detachable(
    exe: std::path::PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    request: TransferRequest,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    detach: DetachRx,
) -> (TransferResult, TransferChild) {
    pump(
        exe,
        env,
        request,
        progress,
        cancel_rx,
        Some(detach),
        #[cfg(feature = "test-hooks")]
        None,
    )
    .await
}

#[cfg(feature = "test-hooks")]
pub struct ChildObservation {
    pub spawned: tokio::sync::oneshot::Sender<(u32, rustix::fd::OwnedFd)>,
    pub reaped: tokio::sync::oneshot::Sender<std::process::ExitStatus>,
    pub control: TestControl,
}

#[cfg(feature = "test-hooks")]
pub async fn run_with_exe_observed(
    exe: PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    request: TransferRequest,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    spawned: ChildObservation,
) -> (TransferResult, TransferChild) {
    pump(exe, env, request, progress, cancel_rx, None, Some(spawned)).await
}

struct Owner {
    child: crate::ops::child_control::ChildControl,
    progress: Arc<Progress>,
    id: uuid::Uuid,
    killed: bool,
    kill_accepted: bool,
    born: Option<u64>,
    quit: tokio::sync::watch::Receiver<u64>,
    #[cfg(feature = "test-hooks")]
    observation: Observation,
}

impl Owner {
    fn kill(&mut self) {
        if self.kill_accepted {
            return;
        }
        let first = !self.killed;
        self.killed = true;
        self.progress.request_cancel();
        #[cfg(feature = "test-hooks")]
        let sent = if self.observation.fault == Some(ClientFault::KillFails) {
            Err(std::io::Error::other("injected kill failure"))
        } else {
            self.child.start_kill()
        };
        #[cfg(not(feature = "test-hooks"))]
        let sent = self.child.start_kill();
        match sent {
            Ok(()) => self.kill_accepted = true,
            Err(e) if first => self.diagnostic(&format!(
                "Cannot stop transfer worker: {e}; files remain locked until exit is confirmed"
            )),
            Err(_) => {}
        }
        #[cfg(feature = "test-hooks")]
        if first {
            self.observation.send(Lifecycle::KillSent);
        }
    }

    fn diagnostic(&self, message: &str) {
        self.progress.request_cancel();
        self.progress.set_stop_diagnostic(message.to_owned());
        tracing::warn!(job_id = %self.id, "{message}");
    }

    async fn reap_with(
        &mut self,
        mut deadline: Option<tokio::time::Instant>,
        observe_quit: bool,
    ) -> Option<Exit> {
        enum Attempt {
            Exited(Exit),
            Transient,
            Deadline,
            Doomed,
            Grace,
        }
        #[cfg(feature = "test-hooks")]
        self.observation.send(Lifecycle::BeforeReap);
        let mut backoff = Duration::from_millis(100);
        let mut grace_end: Option<tokio::time::Instant> = None;
        let mut quit = self.quit.clone();
        let born = self.born;
        loop {
            // One wait attempt, raced against the deadline. The attempt owns the
            // `&mut self` borrow (wait + diagnostics); the deadline arm borrows
            // nothing of `self`, so the deadline can preempt a blocked wait or a
            // post-error backoff. The attempt is scoped so its borrow is released
            // before the deadline branch escalates with `self.kill()`.
            let outcome = {
                let attempt = async {
                    #[cfg(feature = "test-hooks")]
                    if self.observation.fault == Some(ClientFault::StallReap) {
                        std::future::pending::<()>().await;
                    }
                    #[cfg(feature = "test-hooks")]
                    if self.observation.fault == Some(ClientFault::WaitOnce) {
                        self.observation.fault = None;
                        self.diagnostic(
                            "Cannot confirm transfer worker exit: injected wait error; files remain locked",
                        );
                        self.observation.send(Lifecycle::WaitError);
                        tokio::time::sleep(backoff).await;
                        return Attempt::Transient;
                    }
                    match self.child.wait().await {
                        Ok(status) => Attempt::Exited(status),
                        Err(e) => {
                            self.diagnostic(&format!(
                                "Cannot confirm transfer worker exit: {e}; files remain locked; retrying"
                            ));
                            #[cfg(feature = "test-hooks")]
                            self.observation.send(Lifecycle::WaitError);
                            tokio::time::sleep(backoff).await;
                            Attempt::Transient
                        }
                    }
                };
                tokio::pin!(attempt);
                tokio::select! {
                    a = &mut attempt => a,
                    () = sleep_until_opt(deadline) => Attempt::Deadline,
                    () = crate::ops::reversal_helper::client::until_doomed_opt(&mut quit, born),
                        if observe_quit && grace_end.is_none() => Attempt::Doomed,
                    () = sleep_until_opt(grace_end) => Attempt::Grace,
                }
            };
            match outcome {
                // Deadline expired: escalate once (idempotent), then wait for the
                // confirmed exit without a deadline; this arm never returns on a timer.
                Attempt::Deadline => {
                    self.kill();
                    deadline = None;
                }
                Attempt::Doomed => {
                    tracing::warn!(job_id = %self.id, "transfer worker stopped by the shutdown deadline");
                    self.kill();
                    grace_end = Some(
                        tokio::time::Instant::now() + crate::tuning::jobs::SHUTDOWN_REAP_GRACE,
                    );
                }
                Attempt::Grace if self.kill_accepted => return None,
                Attempt::Grace => {
                    tracing::warn!(job_id = %self.id, pid = ?self.child.id(), "transfer worker could not be killed at shutdown; still waiting for it");
                    self.kill();
                    grace_end = Some(tokio::time::Instant::now() + Duration::from_secs(1));
                }
                Attempt::Transient => {
                    backoff = (backoff * 2).min(Duration::from_secs(1));
                }
                Attempt::Exited(status) => {
                    #[cfg(feature = "test-hooks")]
                    if let Some(gate) = self.observation.reap_gate.take() {
                        let _ = gate.await;
                    }
                    #[cfg(feature = "test-hooks")]
                    if let (Some(sender), Exit::Status(status)) =
                        (self.observation.reaped.take(), status)
                    {
                        let _ = sender.send(status);
                    }
                    return Some(status);
                }
            }
        }
    }

    async fn fail(self, message: String) -> (TransferResult, TransferChild) {
        self.fail_reported(message, false).await
    }

    /// Stops the child after a failure; `known` (nothing changed) holds only
    /// once the child's exit is confirmed.
    async fn fail_reported(
        mut self,
        message: String,
        known: bool,
    ) -> (TransferResult, TransferChild) {
        self.kill();
        let (message, known) = if self.reap_with(None, true).await.is_some() {
            (message, known)
        } else {
            abandon(self);
            (format!("{message}; {ABANDONED}"), false)
        };
        (
            TransferResult::Failed { message, known },
            TransferChild { ack_tx: None },
        )
    }
}

const STOPPED_AT_SHUTDOWN: &str =
    "Transfer stopped: Drake was closing before it finished; check recovery data";

const ABANDONED: &str = "the stopped transfer worker had not exited when Drake closed; \
    its journal is recovered at the next start";

async fn sleep_until_opt(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

fn abandon(mut owner: Owner) {
    let reaper = uuid::Uuid::new_v4();
    crate::WRITE_LOCK.rekey(owner.id, reaper);
    tracing::warn!(job_id = %owner.id, pid = ?owner.child.id(),
        "transfer worker killed at shutdown but not yet exited; abandoned, its paths stay locked until it does");
    drake_core::TOKIO.spawn(async move {
        while owner.child.wait().await.is_err() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        tracing::info!(job_id = %owner.id, "abandoned transfer worker exited; releasing its write locks");
        crate::WRITE_LOCK.release_job(reaper);
    });
}

#[cfg(feature = "test-hooks")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    OwnershipReleased,
    CancelSent,
    KillSent,
    BeforeReap,
    WaitError,
    ReadBytes(usize),
}

#[cfg(feature = "test-hooks")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientFault {
    MissingStdin,
    MissingStdout,
    StartWrite,
    WaitOnce,
    StallReap,
    KillFails,
}

#[cfg(feature = "test-hooks")]
#[derive(Default)]
pub struct TestControl {
    pub events: Option<tokio::sync::mpsc::UnboundedSender<Lifecycle>>,
    pub reap_gate: Option<tokio::sync::oneshot::Receiver<()>>,
    pub fault: Option<ClientFault>,
}

#[cfg(feature = "test-hooks")]
#[derive(Default)]
struct Observation {
    reaped: Option<tokio::sync::oneshot::Sender<std::process::ExitStatus>>,
    events: Option<tokio::sync::mpsc::UnboundedSender<Lifecycle>>,
    reap_gate: Option<tokio::sync::oneshot::Receiver<()>>,
    fault: Option<ClientFault>,
}
#[cfg(feature = "test-hooks")]
impl Observation {
    fn send(&self, event: Lifecycle) {
        if let Some(tx) = &self.events {
            let _ = tx.send(event);
        }
    }
}

#[cfg(feature = "test-hooks")]
struct ObservedReader<R> {
    inner: R,
    events: Option<tokio::sync::mpsc::UnboundedSender<Lifecycle>>,
}
#[cfg(feature = "test-hooks")]
impl<R: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for ObservedReader<R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = std::pin::Pin::new(&mut this.inner).poll_read(cx, buf);
        let count = buf.filled().len().saturating_sub(before);
        if count > 0 {
            if let Some(tx) = &this.events {
                let _ = tx.send(Lifecycle::ReadBytes(count));
            }
        }
        result
    }
}

#[cfg(feature = "test-hooks")]
type Stdout = ObservedReader<pipe::Receiver>;
#[cfg(not(feature = "test-hooks"))]
type Stdout = pipe::Receiver;

fn observed(stdout: pipe::Receiver, owner: &Owner) -> Stdout {
    #[cfg(feature = "test-hooks")]
    return ObservedReader {
        inner: stdout,
        events: owner.observation.events.clone(),
    };
    #[cfg(not(feature = "test-hooks"))]
    {
        let _ = owner;
        stdout
    }
}

fn unobserved(stdout: Stdout) -> pipe::Receiver {
    #[cfg(feature = "test-hooks")]
    return stdout.inner;
    #[cfg(not(feature = "test-hooks"))]
    stdout
}

async fn recv_detach(detach: &mut Option<DetachRx>) -> bool {
    match detach.as_mut() {
        Some(rx) => rx.await.is_ok(),
        None => std::future::pending().await,
    }
}

async fn send_cancel(
    stdin: &mut pipe::Sender,
    deadline: tokio::time::Instant,
    #[cfg(feature = "test-hooks")] owner: &Owner,
) -> Result<(), String> {
    match tokio::time::timeout_at(deadline, Command::Cancel.write_async(stdin)).await {
        Ok(Ok(())) => {
            #[cfg(feature = "test-hooks")]
            owner.observation.send(Lifecycle::CancelSent);
            Ok(())
        }
        Ok(Err(e)) => Err(format!(
            "cannot cancel transfer worker: {e}; check recovery data"
        )),
        Err(_) => {
            Err("Transfer interrupted: cancellation write timed out; check recovery data".into())
        }
    }
}

// The pump's arguments are the job's whole context; a struct would only rename them.
#[allow(clippy::too_many_arguments)]
async fn pump(
    exe: PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    request: TransferRequest,
    progress: Arc<Progress>,
    mut cancel_rx: CancelRx,
    detach: Option<DetachRx>,
    #[cfg(feature = "test-hooks")] spawned: Option<ChildObservation>,
) -> (TransferResult, TransferChild) {
    use std::process::Stdio;
    let no_child = || TransferChild { ack_tx: None };
    let born = request.cohort;
    // Subscribed before the spawn check, so no mark falls between them.
    let mut quit = crate::ops::reversal_helper::client::shutdown().subscribe();
    if born.is_some_and(crate::ops::reversal_helper::client::is_doomed) {
        tracing::info!(job_id = %request.id, "app quitting: transfer not started");
        return (TransferResult::Cancelled, no_child());
    }
    let mut cmd = tokio::process::Command::new(&exe);
    cmd.arg("--transfer-job")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(feature = "test-hooks")]
    if let Some((_, path)) = env.iter().find(|(key, _)| key == "DRAKE_TEST_STDERR") {
        match tokio::fs::File::create(path).await {
            Ok(file) => {
                cmd.stderr(Stdio::from(file.into_std().await));
            }
            Err(e) => {
                return (
                    TransferResult::Failed {
                        message: format!("test stderr: {e}"),
                        known: true,
                    },
                    no_child(),
                )
            }
        }
    }
    cmd.envs(env);
    #[cfg(feature = "test-hooks")]
    cmd.env("DRAKE_TEST_JOB_ID", request.id.to_string());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return (
                TransferResult::Failed {
                    message: format!("transfer helper spawn failed: {e}"),
                    known: true,
                },
                no_child(),
            )
        }
    };
    let (child_stdin, child_stdout, child_stderr) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take());
    #[cfg(feature = "test-hooks")]
    let observation = match spawned {
        Some(observer) => {
            let pidfd = child.id().and_then(|pid| {
                let raw = rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)?;
                let fd =
                    rustix::process::pidfd_open(raw, rustix::process::PidfdFlags::empty()).ok()?;
                Some((pid, fd))
            });
            if let Some(spawned) = pidfd {
                let _ = observer.spawned.send(spawned);
            }
            Observation {
                reaped: Some(observer.reaped),
                events: observer.control.events,
                reap_gate: observer.control.reap_gate,
                fault: observer.control.fault,
            }
        }
        None => Observation::default(),
    };
    let owner = Owner {
        child: crate::ops::child_control::ChildControl::spawned(child),
        progress: progress.clone(),
        id: request.id,
        killed: false,
        kill_accepted: false,
        born,
        quit: quit.clone(),
        #[cfg(feature = "test-hooks")]
        observation,
    };
    let (child_stdin, child_stdout, child_stderr) =
        match crate::ops::handover::pipes(child_stdin, child_stdout, child_stderr) {
            Ok(pipes) => pipes,
            Err(e) => {
                return owner
                    .fail(format!(
                        "transfer helper pipes unavailable: {e}; check recovery data"
                    ))
                    .await
            }
        };
    let stderr = StderrLog::start(child_stderr, "transfer child");
    #[cfg(feature = "test-hooks")]
    let (child_stdin, child_stdout) = match owner.observation.fault {
        Some(ClientFault::MissingStdin) => (None, child_stdout),
        Some(ClientFault::MissingStdout) => (child_stdin, None),
        _ => (child_stdin, child_stdout),
    };
    let Some(mut stdin) = child_stdin else {
        return owner
            .fail("transfer helper stdin unavailable; check recovery data".into())
            .await;
    };
    let Some(stdout) = child_stdout else {
        return owner
            .fail("transfer helper stdout unavailable; check recovery data".into())
            .await;
    };
    let stdout = observed(stdout, &owner);
    let start = Command::Start {
        id: request.id,
        kind: request.kind,
        sources: request.sources,
        dest: request.dest,
        conflict: request.conflict,
    };
    #[cfg(feature = "test-hooks")]
    if owner.observation.fault == Some(ClientFault::StartWrite) {
        return owner
            .fail(
                "cannot send transfer request: injected write failure; check recovery data".into(),
            )
            .await;
    }
    // A peer may stop reading while a large Start fills its pipe. Cancellation
    // must still reach the stop deadline; never interleave Cancel into that frame.
    let mut cancel_at = None;
    let start_result = {
        let write = start.write_async(&mut stdin);
        tokio::pin!(write);
        loop {
            tokio::select! {
                result = &mut write => break result.map_err(|e| format!("cannot send transfer request: {e}; check recovery data")),
                _ = cancel_rx.recv(), if cancel_at.is_none() => {
                    progress.request_cancel();
                    cancel_at = Some(tokio::time::Instant::now() + CANCEL_GRACE);
                }
                () = async {
                    if let Some(deadline) = cancel_at { tokio::time::sleep_until(deadline).await; }
                    else { std::future::pending::<()>().await; }
                } => break Err("Transfer interrupted: Start write did not stop after cancellation; check recovery data".into()),
                () = crate::ops::reversal_helper::client::until_doomed_opt(&mut quit, born) =>
                    break Err(STOPPED_AT_SHUTDOWN.into()),
            }
        }
    };
    if let Err(message) = start_result {
        return owner.fail(message).await;
    }
    if let Some(deadline) = cancel_at {
        if let Err(message) = send_cancel(
            &mut stdin,
            deadline,
            #[cfg(feature = "test-hooks")]
            &owner,
        )
        .await
        {
            return owner.fail(message).await;
        }
    }
    events(
        Events {
            owner,
            stdin,
            stdout,
            decoder: FrameDecoder::default(),
            cancel_at,
            cancel_rx,
            stderr,
        },
        detach,
    )
    .await
}

// The parts are the whole job; a struct would only rename them.
#[allow(clippy::too_many_arguments)]
async fn resume_parts(
    id: uuid::Uuid,
    parts: Parts<TransferState>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    born: Option<u64>,
    #[cfg(feature = "test-hooks")] observation: Observation,
    cancel: bool,
) -> (TransferResult, TransferChild) {
    let Parts {
        control,
        mut stdin,
        stdout,
        stderr,
        state,
        tail,
    } = parts;
    let owner = Owner {
        child: control,
        progress,
        id,
        killed: false,
        kill_accepted: false,
        born,
        quit: crate::ops::reversal_helper::client::shutdown().subscribe(),
        #[cfg(feature = "test-hooks")]
        observation,
    };
    let stderr = StderrLog::start(stderr, "transfer child");
    let stdout = observed(stdout, &owner);
    let mut cancel_at = state.cancel_left_ms.map(crate::ops::handover::instant_in);
    if cancel && cancel_at.is_none() {
        owner.progress.request_cancel();
        let deadline = tokio::time::Instant::now() + CANCEL_GRACE;
        cancel_at = Some(deadline);
        if let Err(message) = send_cancel(
            &mut stdin,
            deadline,
            #[cfg(feature = "test-hooks")]
            &owner,
        )
        .await
        {
            return owner.fail(message).await;
        }
    }
    events(
        Events {
            owner,
            stdin,
            stdout,
            decoder: FrameDecoder::with_tail(tail),
            cancel_at,
            cancel_rx,
            stderr,
        },
        None,
    )
    .await
}

struct Events {
    owner: Owner,
    stdin: pipe::Sender,
    stdout: Stdout,
    decoder: FrameDecoder,
    cancel_at: Option<tokio::time::Instant>,
    cancel_rx: CancelRx,
    stderr: StderrLog,
}

async fn events(ev: Events, mut detach: Option<DetachRx>) -> (TransferResult, TransferChild) {
    let Events {
        mut owner,
        mut stdin,
        mut stdout,
        mut decoder,
        mut cancel_at,
        mut cancel_rx,
        stderr,
    } = ev;
    let no_child = || TransferChild { ack_tx: None };
    let progress = owner.progress.clone();
    let born = owner.born;
    let mut quit = owner.quit.clone();
    let mut buf = vec![0u8; 64 * 1024];
    let terminal = 'events: loop {
        // Every whole frame already read is handled before the next wait, so
        // a detach always leaves at a frame boundary with only a partial
        // frame as its tail.
        loop {
            match decoder.next() {
                Ok(Some((tag, payload))) => match Event::from_frame(tag, &payload) {
                    Ok(Event::Progress { bytes, items }) => {
                        progress.set_bytes(bytes);
                        progress.set_items(usize::try_from(items).unwrap_or(usize::MAX));
                    }
                    Ok(Event::LeafCommitted { .. }) => {}
                    Ok(event) => break 'events Ok(event),
                    Err(e) => {
                        break 'events Err(format!(
                            "transfer helper wire error: {e}; check recovery data"
                        ))
                    }
                },
                Ok(None) => break,
                Err(e) => {
                    break 'events Err(format!(
                        "transfer helper wire error: {e}; check recovery data"
                    ))
                }
            }
        }
        tokio::select! {
            _ = cancel_rx.recv(), if cancel_at.is_none() => {
                progress.request_cancel();
                let deadline = tokio::time::Instant::now() + CANCEL_GRACE;
                cancel_at = Some(deadline);
                if let Err(message) = send_cancel(
                    &mut stdin,
                    deadline,
                    #[cfg(feature = "test-hooks")]
                    &owner,
                ).await {
                    break 'events Err(message);
                }
            }
            () = async {
                if let Some(deadline) = cancel_at { tokio::time::sleep_until(deadline).await; }
                else { std::future::pending::<()>().await; }
            } => break 'events Err("Transfer interrupted: worker did not stop after Cancel; recovery data may require attention".into()),
            () = crate::ops::reversal_helper::client::until_doomed_opt(&mut quit, born) =>
                break 'events Err(STOPPED_AT_SHUTDOWN.into()),
            asked = recv_detach(&mut detach) => {
                if !asked {
                    detach = None;
                    continue;
                }
                let stderr = stderr.take().await;
                let state = TransferState {
                    progress: progress.snapshot(),
                    cancel_left_ms: cancel_at.map(crate::ops::handover::left_ms),
                };
                tracing::info!(target: "drake::handover", job_id = %owner.id, pid = ?owner.child.id(),
                    kind = "transfer", tail = decoder.tail().len(), cancel_sent = cancel_at.is_some(),
                    "transfer helper detached at a frame boundary");
                let Owner { child, progress, id, born, #[cfg(feature = "test-hooks")] observation, .. } = owner;
                let detached = Detached {
                    parts: Parts {
                        control: child,
                        stdin,
                        stdout: unobserved(stdout),
                        stderr,
                        state,
                        tail: decoder.tail().to_vec(),
                    },
                    progress,
                    cancel_rx,
                    born,
                    id,
                    #[cfg(feature = "test-hooks")]
                    observation,
                };
                return (TransferResult::Detached(Box::new(detached)), no_child());
            }
            read = tokio::io::AsyncReadExt::read(&mut stdout, &mut buf) => match read {
                Ok(0) => break 'events match decoder.finish() {
                    Ok(()) => Err(format!("{}; check recovery data", crate::ops::messages::MSG_TRANSFER_CHILD_DIED)),
                    Err(e) => Err(format!("transfer helper wire error: {e}; check recovery data")),
                },
                Ok(n) => decoder.push(&buf[..n]),
                Err(e) => break 'events Err(format!("transfer helper wire error: {e}; check recovery data")),
            },
        }
    };
    drop(stdout);
    match terminal {
        Err(message) => owner.fail(message).await,
        Ok(Event::Failed {
            message,
            recovery_retained,
        }) => owner.fail_reported(message, !recovery_retained).await,
        Ok(Event::Done {
            committed,
            leaves,
            staging,
        }) => {
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<()>();
            drake_core::TOKIO.spawn(async move {
                if ack_rx.await.is_ok() {
                    if let Err(e) = Command::Ack.write_async(&mut stdin).await {
                        owner.diagnostic(&format!(
                            "Cannot acknowledge completed transfer: {e}; recovery journal retained"
                        ));
                        owner.kill();
                    }
                }
                drop(stdin);
                // Parked on Ack, the child no longer touches user files and no longer
                // counts for the app's hold: no shutdown bound here.
                owner.reap_with(None, false).await;
            });
            (
                TransferResult::Ok {
                    committed,
                    leaves,
                    staging,
                },
                TransferChild {
                    ack_tx: Some(ack_tx),
                },
            )
        }
        Ok(Event::Cancelled { recovery_retained }) => {
            let solicited = cancel_at.is_some();
            // A child that reported `Cancelled` gets at least the reap grace to
            // exit, however little of the cancel grace is left; an unsolicited
            // report is stopped at once.
            let now = tokio::time::Instant::now();
            let deadline = cancel_at.map_or(now, |at| {
                at.max(now + crate::tuning::jobs::SHUTDOWN_REAP_GRACE)
            });
            let Some(status) = owner.reap_with(Some(deadline), true).await else {
                abandon(owner);
                return (
                    TransferResult::Failed {
                        message: format!("Cancellation did not finish cleanly; {ABANDONED}"),
                        known: false,
                    },
                    no_child(),
                );
            };
            let clean = solicited && !owner.killed && status.success() && !recovery_retained;
            if clean {
                (TransferResult::Cancelled, no_child())
            } else {
                let message = if solicited {
                    "Cancellation did not finish cleanly; check retained recovery data"
                } else {
                    "Transfer worker reported a cancellation that was never requested; \
                     stopped it — check retained recovery data"
                };
                (
                    TransferResult::Failed {
                        message: message.into(),
                        known: false,
                    },
                    no_child(),
                )
            }
        }
        Ok(_) => {
            owner
                .fail("Unexpected transfer terminal event; check recovery data".into())
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::handover::fake;
    use std::time::Duration;

    fn frames(events: &[Event]) -> Vec<u8> {
        let mut out = Vec::new();
        for e in events {
            e.write(&mut out).expect("encode");
        }
        out
    }

    fn request() -> TransferRequest {
        TransferRequest {
            id: uuid::Uuid::new_v4(),
            kind: JobKind::Copy,
            sources: vec!["/s/a".into()],
            dest: "/d".into(),
            conflict: ConflictPolicy::KeepBoth,
            cohort: None,
        }
    }

    fn done() -> Vec<u8> {
        frames(&[Event::Done {
            committed: vec!["/d/a".into()],
            leaves: Vec::new(),
            staging: "/d/.staging".into(),
        }])
    }

    async fn until(what: &str, check: impl Fn() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn detached(helper: &fake::Helper, progress: &Arc<Progress>, cancel: bool) -> Detached {
        let (cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
        let (detach_tx, detach_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(run_with_exe_detachable(
            helper.exe.clone(),
            Vec::new(),
            request(),
            progress.clone(),
            cancel_rx,
            detach_rx,
        ));
        until("first progress", || progress.bytes() == 10).await;
        if cancel {
            cancel_tx.send(()).expect("cancel");
            until("cancel seen", || progress.is_cancelled()).await;
        }
        // The first bytes arrive in one read; let it finish before asking.
        tokio::time::sleep(Duration::from_millis(50)).await;
        detach_tx.send(()).expect("detach");
        let (result, _) = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the pump detaches")
            .expect("pump task");
        drop(cancel_tx);
        match result {
            TransferResult::Detached(d) => *d,
            other => panic!("expected a detach, got {other:?}"),
        }
    }

    #[test]
    fn a_reported_failure_is_known_only_without_retained_recovery_data() {
        for retained in [false, true] {
            let helper = fake::helper(&frames(&[Event::Failed {
                message: "disk full".into(),
                recovery_retained: retained,
            }]));
            helper.feed(&[]);
            let result = drake_core::TOKIO.block_on(async {
                let (_cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
                let (_detach_tx, detach_rx) = tokio::sync::oneshot::channel();
                tokio::time::timeout(
                    Duration::from_secs(5),
                    run_with_exe_detachable(
                        helper.exe.clone(),
                        Vec::new(),
                        request(),
                        Arc::new(Progress::new()),
                        cancel_rx,
                        detach_rx,
                    ),
                )
                .await
                .expect("the pump ends")
                .0
            });
            match result {
                TransferResult::Failed { known, .. } => assert_eq!(known, !retained),
                other => panic!("expected a failure, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_detach_between_frames_hands_on_its_tail_and_the_adopter_finishes() {
        let done = done();
        let mut first = frames(&[Event::Progress {
            bytes: 10,
            items: 1,
        }]);
        first.extend_from_slice(&done[..3]);
        let helper = fake::helper(&first);
        drake_core::TOKIO.block_on(async {
            let progress = Arc::new(Progress::new());
            let d = detached(&helper, &progress, false).await;
            assert_eq!(d.parts.tail, done[..3], "the partial frame is the tail");
            assert_eq!(d.parts.state.progress.bytes, 10);
            assert_eq!(d.parts.state.cancel_left_ms, None);
            let id = d.id();
            let parts = fake::reparent(d.parts);
            let adopted = Arc::new(Progress::new());
            let (_cancel, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(adopt(id, parts, adopted.clone(), cancel_rx));
            helper.feed(&done[3..]);
            let (result, child) = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the adopter finishes")
                .expect("adopt task");
            match result {
                TransferResult::Ok { committed, .. } => {
                    assert_eq!(committed, vec![PathBuf::from("/d/a")]);
                }
                other => panic!("expected the transfer's result, got {other:?}"),
            }
            assert_eq!(adopted.bytes(), 10, "the progress came along");
            child.ack();
        });
    }

    #[test]
    fn a_detach_at_a_frame_boundary_keeps_a_sent_cancel_and_its_deadline() {
        let helper = fake::helper(&frames(&[Event::Progress {
            bytes: 10,
            items: 1,
        }]));
        drake_core::TOKIO.block_on(async {
            let progress = Arc::new(Progress::new());
            let d = detached(&helper, &progress, true).await;
            assert_eq!(d.parts.tail, Vec::<u8>::new(), "at a frame boundary");
            let left = d.parts.state.cancel_left_ms.expect("the cancel was sent");
            assert!(left <= crate::ops::handover::duration_ms(CANCEL_GRACE));
            assert!(d.parts.state.progress.cancelled);
            let id = d.id();
            let parts = fake::reparent(d.parts);
            let adopted = Arc::new(Progress::new());
            let (_cancel, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(adopt(id, parts, adopted.clone(), cancel_rx));
            helper.feed(&frames(&[Event::Cancelled {
                recovery_retained: false,
            }]));
            let (result, _) = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the adopter finishes")
                .expect("adopt task");
            assert!(
                matches!(result, TransferResult::Cancelled),
                "a solicited cancel of an adopted helper is clean: {result:?}"
            );
            assert!(adopted.is_cancelled());
        });
    }

    #[test]
    fn a_resumed_transfer_cancels_and_a_dropped_detach_kills_its_helper() {
        let helper = fake::helper(&frames(&[Event::Progress {
            bytes: 10,
            items: 1,
        }]));
        drake_core::TOKIO.block_on(async {
            let progress = Arc::new(Progress::new());
            let d = detached(&helper, &progress, false).await;
            let task = tokio::spawn(d.resume(true));
            until("resumed with a cancel", || progress.is_cancelled()).await;
            helper.feed(&frames(&[Event::Cancelled {
                recovery_retained: false,
            }]));
            let (result, _) = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the resumed pump finishes")
                .expect("resume task");
            assert!(matches!(result, TransferResult::Cancelled), "{result:?}");
        });
        let helper = fake::helper(&frames(&[Event::Progress {
            bytes: 10,
            items: 1,
        }]));
        drake_core::TOKIO.block_on(async {
            let progress = Arc::new(Progress::new());
            let d = detached(&helper, &progress, false).await;
            let pid = d.parts.pid().expect("pid");
            let mut watch = crate::ops::child_control::ChildControl::adopted(
                pid,
                d.parts.pidfd().expect("pidfd"),
            )
            .expect("watch");
            drop(d);
            tokio::time::timeout(Duration::from_secs(5), watch.wait())
                .await
                .expect("the kill guard of a dropped detach kills the helper")
                .expect("wait");
            watch.release();
        });
    }
}
