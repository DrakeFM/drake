use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::ops::edit::Leaf;
use crate::ops::transfer::Progress;
use drake_core::command::{ConflictPolicy, JobKind};

use super::wire::{Command, Event};
use crate::ops::child_control::Exit;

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
    },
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
    pump(exe, env, request, progress, cancel_rx, Some(spawned)).await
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

    async fn fail(mut self, message: String) -> (TransferResult, TransferChild) {
        self.kill();
        let message = if self.reap_with(None, true).await.is_some() {
            message
        } else {
            abandon(self);
            format!("{message}; {ABANDONED}")
        };
        (
            TransferResult::Failed { message },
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

async fn pump(
    exe: PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    request: TransferRequest,
    progress: Arc<Progress>,
    mut cancel_rx: CancelRx,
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
    let mut owner = Owner {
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
    if let Some(stderr) = child_stderr {
        drake_core::TOKIO.spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::warn!("transfer child: {line}");
            }
        });
    }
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
    #[cfg(feature = "test-hooks")]
    let mut stdout = ObservedReader {
        inner: stdout,
        events: owner.observation.events.clone(),
    };
    #[cfg(not(feature = "test-hooks"))]
    let mut stdout = stdout;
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
        match tokio::time::timeout_at(deadline, Command::Cancel.write_async(&mut stdin)).await {
            Ok(Ok(())) => {
                #[cfg(feature = "test-hooks")]
                owner.observation.send(Lifecycle::CancelSent);
            }
            Ok(Err(e)) => {
                return owner
                    .fail(format!(
                        "cannot cancel transfer worker: {e}; check recovery data"
                    ))
                    .await
            }
            Err(_) => {
                return owner
                    .fail(
                        "Transfer interrupted: cancellation write timed out; check recovery data"
                            .into(),
                    )
                    .await
            }
        }
    }

    let terminal = 'events: loop {
        // read_exact is not cancellation-safe. Pin ONE read for this frame and
        // keep polling it after Cancel; only teardown may discard partial bytes.
        let read = Event::read_async(&mut stdout);
        tokio::pin!(read);
        loop {
            tokio::select! {
                _ = cancel_rx.recv(), if cancel_at.is_none() => {
                    progress.request_cancel();
                    let deadline = tokio::time::Instant::now() + CANCEL_GRACE;
                    cancel_at = Some(deadline);
                    match tokio::time::timeout_at(deadline, Command::Cancel.write_async(&mut stdin)).await {
                        Ok(Ok(())) => {
                            #[cfg(feature = "test-hooks")]
                            owner.observation.send(Lifecycle::CancelSent);
                        }
                        Ok(Err(e)) => break 'events Err(format!("cannot cancel transfer worker: {e}; check recovery data")),
                        Err(_) => break 'events Err("Transfer interrupted: cancellation write timed out; check recovery data".into()),
                    }
                }
                () = async {
                    if let Some(deadline) = cancel_at { tokio::time::sleep_until(deadline).await; }
                    else { std::future::pending::<()>().await; }
                } => break 'events Err("Transfer interrupted: worker did not stop after Cancel; recovery data may require attention".into()),
                () = crate::ops::reversal_helper::client::until_doomed_opt(&mut quit, born) =>
                    break 'events Err(STOPPED_AT_SHUTDOWN.into()),
                event = &mut read => {
                    match event {
                        Ok(Some(Event::Progress { bytes, items })) => {
                            progress.set_bytes(bytes);
                            progress.set_items(usize::try_from(items).unwrap_or(usize::MAX));
                            break;
                        }
                        Ok(Some(Event::LeafCommitted { .. })) => break,
                        Ok(Some(event)) => break 'events Ok(event),
                        Ok(None) => break 'events Err(format!("{}; check recovery data", crate::ops::messages::MSG_TRANSFER_CHILD_DIED)),
                        Err(e) => break 'events Err(format!("transfer helper wire error: {e}; check recovery data")),
                    }
                }
            }
        }
    };
    match terminal {
        Err(message) | Ok(Event::Failed { message, .. }) => owner.fail(message).await,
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
