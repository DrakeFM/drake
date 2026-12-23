use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;

use super::check::{self, Probe, Verdict};
use super::report::{InFlight, OperandReport, OperandStatus, TrashEnd, TrashReport};
use super::wire::{self, Code, Control, EndReason, Frame, FrameParser, OpState, Operand, Tracker};
use crate::ops::child_control::{ChildControl, Exit};
use crate::ops::handover::{pipe, Parts, StderrLog};
use crate::ops::transfer::Progress;

pub type CancelRx = tokio::sync::mpsc::UnboundedReceiver<()>;
pub type CancelTx = tokio::sync::mpsc::UnboundedSender<()>;

#[derive(Clone)]
pub struct Config {
    pub exe: PathBuf,
    pub stall: Duration,
    pub grace: Duration,
    pub env: Vec<(OsString, OsString)>,
    pub cohort: Option<u64>,
}

impl Config {
    pub fn current() -> Self {
        #[cfg(feature = "test-hooks")]
        let env = crate::ops::wayland_test::take_trash_hold();
        #[cfg(not(feature = "test-hooks"))]
        let env = Vec::new();
        Self {
            exe: crate::headless::headless_exe(),
            stall: crate::ops::mutate_helper::mutate_deadline(),
            grace: crate::tuning::jobs::CANCEL_GRACE,
            env,
            cohort: None,
        }
    }
}

pub async fn run(
    job: uuid::Uuid,
    operands: Vec<Operand>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    cohort: u64,
) -> TrashReport {
    let cfg = Config {
        cohort: Some(cohort),
        ..Config::current()
    };
    run_with(cfg, job, operands, progress, cancel_rx).await
}

pub async fn run_with(
    cfg: Config,
    job: uuid::Uuid,
    operands: Vec<Operand>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
) -> TrashReport {
    match run_detachable_with(cfg, job, operands, progress, cancel_rx, None).await {
        TrashOutcome::Report(report) => report,
        TrashOutcome::Detached(detached) => undetached(&detached),
    }
}

/// [`run`], detaching the helper when `detach` fires while it runs.
pub async fn run_detachable(
    job: uuid::Uuid,
    operands: Vec<Operand>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    cohort: u64,
    detach: DetachRx,
) -> TrashOutcome {
    let cfg = Config {
        cohort: Some(cohort),
        ..Config::current()
    };
    run_detachable_with(cfg, job, operands, progress, cancel_rx, Some(detach)).await
}

/// A pump without a detach request never detaches; should one come back
/// anyway, its helper is killed by the guard and the batch reported broken.
fn undetached(detached: &Detached) -> TrashReport {
    tracing::warn!(job = %detached.job, "trash pump detached without a request; helper killed");
    let tracker = Tracker::restore(detached.parts.state.tracker.clone());
    let report = match tracker {
        Ok(t) => report(
            &t,
            TrashEnd::Broken {
                reason: "detached without a request".into(),
            },
            None,
        ),
        Err(_) => TrashReport::not_started(&detached.operands),
    };
    detached.remap(report)
}

pub async fn run_detachable_with(
    cfg: Config,
    job: uuid::Uuid,
    operands: Vec<Operand>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    detach: Option<DetachRx>,
) -> TrashOutcome {
    let mut first: HashMap<PathBuf, usize> = HashMap::new();
    let mut unique: Vec<Operand> = Vec::new();
    let mut map = Vec::with_capacity(operands.len());
    for op in &operands {
        let k = *first.entry(op.path.clone()).or_insert_with(|| {
            unique.push(op.clone());
            unique.len() - 1
        });
        map.push(k);
    }
    match pump(
        cfg.clone(),
        job,
        unique,
        progress.clone(),
        cancel_rx,
        detach,
    )
    .await
    {
        Pumped::Report(report) => TrashOutcome::Report(remap(&operands, &map, report)),
        Pumped::Detached(d) => TrashOutcome::Detached(Box::new(Detached {
            parts: d.parts,
            job,
            cfg,
            progress,
            cancel_rx: d.cancel_rx,
            operands,
            map,
        })),
    }
}

fn remap(operands: &[Operand], map: &[usize], report: TrashReport) -> TrashReport {
    let mut out = Vec::with_capacity(map.len());
    for (orig, &k) in operands.iter().zip(map) {
        let Some(r) = report.operands.get(k) else {
            tracing::warn!(
                k,
                n = report.operands.len(),
                "trash report misses a deduplicated operand"
            );
            continue;
        };
        let mut r = r.clone();
        r.path.clone_from(&orig.path);
        out.push(r);
    }
    TrashReport {
        end: report.end,
        operands: out,
    }
}

pub type DetachRx = tokio::sync::oneshot::Receiver<()>;

/// The pump's state at the frame boundary where it detached.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrashState {
    pub progress: crate::ops::transfer::ProgressSnapshot,
    pub tracker: super::wire::TrackerSnapshot,
    /// Whole control frames queued but not yet written, with the operand a
    /// `go` authorises.
    pub outbound: Vec<(Option<usize>, Vec<u8>)>,
    pub request_sent: bool,
    pub stopping: bool,
    pub finished: usize,
    pub cancel_open: bool,
    pub stall_left_ms: u64,
    pub stall_ms: u64,
    pub grace_ms: u64,
}

pub enum TrashOutcome {
    Report(TrashReport),
    Detached(Box<Detached>),
}

/// A trash batch detached from its pump: handed over by
/// [`Detached::release`] once the receiver holds its descriptors, or resumed.
pub struct Detached {
    pub parts: Parts<TrashState>,
    job: uuid::Uuid,
    cfg: Config,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    operands: Vec<Operand>,
    map: Vec<usize>,
}

impl Detached {
    pub fn job(&self) -> uuid::Uuid {
        self.job
    }

    pub fn release(self) {
        tracing::info!(target: "drake::handover", job = %self.job, pid = ?self.parts.pid(),
            "trash helper released: handed over");
        self.parts.release();
    }

    fn remap(&self, report: TrashReport) -> TrashReport {
        remap(&self.operands, &self.map, report)
    }

    /// Takes the helper back, stopping the batch when `cancel` is set.
    pub async fn resume(self, cancel: bool) -> TrashReport {
        tracing::info!(target: "drake::handover", job = %self.job, cancel, "trash helper taken back");
        let Detached {
            parts,
            job,
            cfg,
            progress,
            cancel_rx,
            operands,
            map,
        } = self;
        match drive_parts(cfg, job, parts, progress, cancel_rx, cancel).await {
            Ok(report) => remap(&operands, &map, report),
            Err(reason) => {
                tracing::warn!(%job, "trash helper not resumed: {reason}");
                TrashReport {
                    end: TrashEnd::Broken { reason },
                    operands: TrashReport::not_started(&operands).operands,
                }
            }
        }
    }
}

/// Runs the pump of a trash helper handed over by another process. Its
/// report covers the deduplicated operands the helper was given.
pub async fn adopt(
    job: uuid::Uuid,
    parts: Parts<TrashState>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
) -> Result<TrashReport, String> {
    progress.restore(&parts.state.progress);
    let cfg = Config {
        exe: crate::headless::headless_exe(),
        stall: Duration::from_millis(parts.state.stall_ms),
        grace: Duration::from_millis(parts.state.grace_ms),
        env: Vec::new(),
        cohort: None,
    };
    drive_parts(cfg, job, parts, progress, cancel_rx, false).await
}

/// A partly written frame cannot be dropped or resent without corrupting the protocol.
struct Outbound {
    frames: VecDeque<(Option<usize>, Vec<u8>)>,
    off: usize,
}

impl Outbound {
    fn front(&self) -> Option<&[u8]> {
        self.frames.front().map(|(_, b)| &b[self.off..])
    }

    fn wrote(&mut self, n: usize) {
        self.off += n;
        if self
            .frames
            .front()
            .is_some_and(|(_, b)| self.off >= b.len())
        {
            self.frames.pop_front();
            self.off = 0;
        }
    }
}

fn report(tracker: &Tracker, end: TrashEnd, in_flight: Option<&InFlight>) -> TrashReport {
    let operands = tracker
        .ops
        .iter()
        .enumerate()
        .map(|(i, op)| {
            let status = match &op.state {
                OpState::Done => OperandStatus::Trashed,
                OpState::Failed {
                    code: Code::Gone,
                    phase2: true,
                    ..
                } if tracker.covered(i) => OperandStatus::TrashedWithFolder,
                OpState::Failed { code, message, .. } => OperandStatus::Failed {
                    code: (*code).into(),
                    message: message.clone(),
                },
                OpState::Authorised if tracker.in_flight() == Some(i) => {
                    OperandStatus::InFlight(in_flight.cloned().unwrap_or(InFlight::Unknown {
                        reason: "not checked".into(),
                    }))
                }
                _ => OperandStatus::NotStarted,
            };
            OperandReport {
                path: op.path.clone(),
                status,
                identity: op.id.map(|id| (id.dev, id.ino)),
            }
        })
        .collect();
    TrashReport { end, operands }
}

fn ingest(
    bytes: &[u8],
    parser: &mut FrameParser,
    tracker: &mut Tracker,
    out: Option<&mut Outbound>,
    finished: &mut usize,
) -> Result<bool, String> {
    parser.push(bytes);
    let mut renewed = false;
    let mut out = out;
    while let Some(frame) = parser
        .next()
        .map_err(|e| format!("trash helper sent a malformed frame: {e}"))?
    {
        let finishes = matches!(frame, Frame::Done { .. } | Frame::Fail { .. });
        renewed |= tracker
            .accept(frame)
            .map_err(|e| format!("trash helper broke the protocol: {e}"))?;
        if finishes {
            *finished = finished.saturating_add(1);
        }
        if let (Some(out), Some(i)) = (out.as_deref_mut(), tracker.awaiting_go()) {
            // Authorization precedes the first byte so cancellation still treats a partial go as in flight.
            if tracker.authorise(i).is_ok() {
                out.frames
                    .push_back((Some(i), wire::encode_control(Control::Go(i))));
            }
        }
    }
    Ok(renewed)
}

enum Pumped {
    Report(TrashReport),
    Detached(Box<PumpDetached>),
}

struct PumpDetached {
    parts: Parts<TrashState>,
    cancel_rx: CancelRx,
}

async fn recv_detach(detach: &mut Option<DetachRx>) -> bool {
    match detach.as_mut() {
        Some(rx) => rx.await.is_ok(),
        None => std::future::pending().await,
    }
}

async fn pump(
    cfg: Config,
    job: uuid::Uuid,
    operands: Vec<Operand>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    detach: Option<DetachRx>,
) -> Pumped {
    let paths: Vec<PathBuf> = operands.iter().map(|o| o.path.clone()).collect();
    let n = paths.len();
    let tracker = Tracker::new(&paths);
    progress.set_total_items(n);
    progress.set_scan_done(true);
    let mut cancel_rx = cancel_rx;
    let doomed = cfg
        .cohort
        .is_some_and(crate::ops::reversal_helper::client::is_doomed);
    if progress.is_cancelled() || cancel_rx.try_recv().is_ok() || doomed {
        return Pumped::Report(report(&tracker, TrashEnd::Stopped, None));
    }

    let mut cmd = tokio::process::Command::new(&cfg.exe);
    cmd.arg("--trash-batch")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .envs(cfg.env.iter().cloned());
    let mut spawned = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Pumped::Report(report(
                &tracker,
                TrashEnd::Broken {
                    reason: format!("trash helper spawn failed: {e}"),
                },
                None,
            ))
        }
    };
    let pipes = crate::ops::handover::pipes(
        spawned.stdin.take(),
        spawned.stdout.take(),
        spawned.stderr.take(),
    );
    let child = ChildControl::spawned(spawned);
    let Ok((Some(stdin), Some(stdout), stderr)) = pipes else {
        return Pumped::Report(
            settle(
                cfg,
                job,
                child,
                None,
                FrameParser::new(n),
                tracker,
                TrashEnd::Broken {
                    reason: "trash helper pipes unavailable".into(),
                },
            )
            .await,
        );
    };
    let deadline = Instant::now() + cfg.stall;
    drive(
        Drive {
            cfg,
            job,
            child,
            stdin: Some(stdin),
            stdout,
            stderr: StderrLog::start(stderr, "trash child"),
            out: Outbound {
                frames: VecDeque::from([(None, wire::encode_request(&operands))]),
                off: 0,
            },
            request_sent: false,
            parser: FrameParser::new(n),
            tracker,
            deadline,
            stopping: false,
            finished: 0,
            cancel_open: true,
            progress,
            cancel_rx,
        },
        detach,
    )
    .await
}

async fn drive_parts(
    cfg: Config,
    job: uuid::Uuid,
    parts: Parts<TrashState>,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
    cancel: bool,
) -> Result<TrashReport, String> {
    let Parts {
        control,
        stdin,
        stdout,
        stderr,
        state,
        tail,
    } = parts;
    let tracker = Tracker::restore(state.tracker)?;
    let n = tracker.ops.len();
    let mut parser = FrameParser::new(n);
    parser.push(&tail);
    if let Some(bad) = state
        .outbound
        .iter()
        .find_map(|(go, _)| go.filter(|&i| i >= n))
    {
        return Err(format!("queued go for operand {bad} of {n}"));
    }
    let mut d = Drive {
        cfg,
        job,
        child: control,
        stdin: Some(stdin),
        stdout,
        stderr: StderrLog::start(stderr, "trash child"),
        out: Outbound {
            frames: state.outbound.into(),
            off: 0,
        },
        request_sent: state.request_sent,
        parser,
        tracker,
        deadline: crate::ops::handover::instant_in(state.stall_left_ms),
        stopping: state.stopping,
        finished: state.finished,
        cancel_open: state.cancel_open,
        progress,
        cancel_rx,
    };
    if cancel && !d.stopping {
        d.stop();
    }
    match drive(d, None).await {
        Pumped::Report(report) => Ok(report),
        Pumped::Detached(_) => Err("detached without a request".into()),
    }
}

struct Drive {
    cfg: Config,
    job: uuid::Uuid,
    child: ChildControl,
    stdin: Option<pipe::Sender>,
    stdout: pipe::Receiver,
    stderr: StderrLog,
    out: Outbound,
    request_sent: bool,
    parser: FrameParser,
    tracker: Tracker,
    deadline: Instant,
    stopping: bool,
    finished: usize,
    cancel_open: bool,
    progress: Arc<Progress>,
    cancel_rx: CancelRx,
}

impl Drive {
    /// Stops the batch: revokes every queued `go` and sends `stop` after the
    /// request, never into a partly written frame.
    fn stop(&mut self) {
        self.stopping = true;
        self.progress.request_cancel();
        self.tracker.stop_sent();
        let started = self.out.off > 0;
        let mut keep = VecDeque::new();
        for (k, (go, bytes)) in self.out.frames.drain(..).enumerate() {
            if k == 0 && started {
                keep.push_back((go, bytes));
            } else if let Some(i) = go {
                self.tracker.revoke(i);
            }
        }
        self.out.frames = keep;
        match self.out.frames.front() {
            // Never splice a stop into a partial frame; close the pipe to preserve framing.
            Some((go, _)) => {
                if go.is_some() {
                    self.tracker.go_partial();
                }
                self.stdin = None;
                self.out.frames.clear();
            }
            None if self.request_sent => self
                .out
                .frames
                .push_back((None, wire::encode_control(Control::Stop))),
            None => self.stdin = None,
        }
    }
}

async fn drive(mut d: Drive, mut detach: Option<DetachRx>) -> Pumped {
    let mut quit = crate::ops::reversal_helper::client::shutdown().subscribe();
    let mut eof = false;
    let mut buf = vec![0u8; 64 * 1024];
    let job = d.job;

    let end: Result<TrashEnd, TrashEnd> = loop {
        if eof {
            break tokio::select! {
                status = d.child.wait() => match (status, d.tracker.ended()) {
                    (Ok(s), Some(EndReason::Complete)) if s.success() => Ok(TrashEnd::Complete),
                    (Ok(s), Some(EndReason::Stopped)) if s.success() => Ok(TrashEnd::Stopped),
                    (Ok(_), None) if d.stopping && !d.request_sent => Ok(TrashEnd::Stopped),
                    (Ok(s), _) => Err(TrashEnd::Broken { reason: format!("trash helper ended without finishing ({s})") }),
                    (Err(e), _) => Err(TrashEnd::Broken { reason: format!("cannot confirm the trash helper's exit: {e}") }),
                },
                () = tokio::time::sleep_until(d.deadline) => Err(TrashEnd::Stalled),
            };
        }
        let writable = d.stdin.is_some() && !d.out.frames.is_empty();
        // A detach leaves only between whole outbound frames, with the input open.
        let detachable = d.out.off == 0 && d.stdin.is_some();
        tokio::select! {
            r = tokio::io::AsyncReadExt::read(&mut d.stdout, &mut buf) => match r {
                Ok(0) => eof = true,
                Ok(k) => {
                    let queue = if d.stopping { None } else { Some(&mut d.out) };
                    match ingest(&buf[..k], &mut d.parser, &mut d.tracker, queue, &mut d.finished) {
                        Ok(renewed) => {
                            if renewed {
                                d.deadline = Instant::now() + d.cfg.stall;
                            }
                            d.progress.set_items(d.finished);
                        }
                        Err(reason) => break Err(TrashEnd::Broken { reason }),
                    }
                }
                Err(e) => break Err(TrashEnd::Broken { reason: format!("cannot read from the trash helper: {e}") }),
            },
            r = async {
                match (d.stdin.as_mut(), d.out.front()) {
                    (Some(w), Some(bytes)) => tokio::io::AsyncWriteExt::write(w, bytes).await,
                    _ => std::future::pending().await,
                }
            }, if writable => match r {
                Ok(0) => break Err(TrashEnd::Broken { reason: "the trash helper closed its input".into() }),
                Ok(k) => {
                    let was_request = d.out.frames.front().is_some_and(|(go, _)| go.is_none()) && !d.request_sent;
                    d.out.wrote(k);
                    if was_request && (d.out.off == 0) {
                        d.request_sent = true;
                    }
                }
                // A stop may race with completion; the child's terminal frame decides the outcome.
                Err(_) if d.stopping => {
                    d.stdin = None;
                    d.out.frames.clear();
                }
                Err(e) => break Err(TrashEnd::Broken { reason: format!("cannot write to the trash helper: {e}") }),
            },
            c = d.cancel_rx.recv(), if !d.stopping && d.cancel_open => {
                if c.is_none() {
                    d.cancel_open = false;
                    continue;
                }
                d.stop();
            },
            () = tokio::time::sleep_until(d.deadline) => break Err(TrashEnd::Stalled),
            () = crate::ops::reversal_helper::client::until_doomed_opt(&mut quit, d.cfg.cohort) => {
                tracing::warn!(%job, "trash helper stopped by the shutdown deadline");
                d.progress.request_cancel();
                break Err(TrashEnd::Stopped);
            }
            asked = recv_detach(&mut detach), if detachable => {
                if !asked {
                    detach = None;
                    continue;
                }
                let Some(stdin) = d.stdin.take() else {
                    continue;
                };
                return Pumped::Detached(Box::new(detach_now(d, stdin).await));
            }
        }
    };
    let Drive {
        cfg,
        child,
        stdin,
        stdout,
        parser,
        tracker,
        ..
    } = d;
    drop(stdin);
    match end {
        Ok(end) => Pumped::Report(report(&tracker, end, None)),
        Err(end) => {
            Pumped::Report(settle(cfg, job, child, Some(stdout), parser, tracker, end).await)
        }
    }
}

async fn detach_now(d: Drive, stdin: pipe::Sender) -> PumpDetached {
    let Drive {
        cfg,
        job,
        child,
        stdout,
        stderr,
        out,
        request_sent,
        parser,
        tracker,
        deadline,
        stopping,
        finished,
        cancel_open,
        progress,
        cancel_rx,
        stdin: _,
    } = d;
    let stderr = stderr.take().await;
    let state = TrashState {
        progress: progress.snapshot(),
        tracker: tracker.snapshot(),
        outbound: out.frames.into_iter().collect(),
        request_sent,
        stopping,
        finished,
        cancel_open,
        stall_left_ms: crate::ops::handover::left_ms(deadline),
        stall_ms: crate::ops::handover::duration_ms(cfg.stall),
        grace_ms: crate::ops::handover::duration_ms(cfg.grace),
    };
    let tail = parser.tail();
    tracing::info!(target: "drake::handover", %job, pid = ?child.id(), kind = "trash",
        in_flight = ?tracker.in_flight(), queued = state.outbound.len(), tail = tail.len(),
        stopping, "trash helper detached at a frame boundary");
    PumpDetached {
        parts: Parts {
            control: child,
            stdin,
            stdout,
            stderr,
            state,
            tail,
        },
        cancel_rx,
    }
}

async fn settle(
    cfg: Config,
    job: uuid::Uuid,
    mut child: ChildControl,
    mut stdout: Option<pipe::Receiver>,
    mut parser: FrameParser,
    mut tracker: Tracker,
    end: TrashEnd,
) -> TrashReport {
    let killed = start_kill(job, &mut child);
    if !killed {
        tracing::warn!(%job, "cannot stop the trash helper; its files stay locked until it exits");
    }
    let grace_end = killed.then(|| Instant::now() + cfg.grace);
    let mut wait_retry: Option<Instant> = None;
    let mut buf = vec![0u8; 64 * 1024];
    let mut accepting = true;
    let mut finished = 0usize;
    let exited = loop {
        tokio::select! {
            r = async {
                match stdout.as_mut() {
                    Some(s) => s.read(&mut buf).await,
                    None => std::future::pending().await,
                }
            } => match r {
                Ok(0) | Err(_) => stdout = None,
                Ok(k) => {
                    if accepting && ingest(&buf[..k], &mut parser, &mut tracker, None, &mut finished).is_err() {
                        accepting = false;
                    }
                }
            },
            status = wait_exit(job, &mut child), if wait_retry.is_none() => match status {
                Ok(_) => break true,
                Err(e) => {
                    tracing::warn!(%job, error = %e, killed, "waiting for the trash helper failed; retrying");
                    wait_retry = Some(Instant::now() + Duration::from_millis(500));
                }
            },
            () = async {
                match wait_retry {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            } => wait_retry = None,
            () = async {
                match grace_end {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            } => break false,
        }
    };
    if exited {
        if let Some(mut s) = stdout.take() {
            let mut rest = Vec::new();
            let _ = tokio::time::timeout(cfg.grace, s.read_to_end(&mut rest)).await;
            if accepting {
                let _ = ingest(&rest, &mut parser, &mut tracker, None, &mut finished);
            }
        }
        let verdict = match tracker.in_flight() {
            Some(i) => Some(check_in_flight(&cfg, &tracker, i).await),
            None => None,
        };
        return report(&tracker, end, verdict.as_ref());
    }
    let reaper = uuid::Uuid::new_v4();
    let held: Vec<PathBuf> = tracker
        .in_flight()
        .map(|i| tracker.ops[i].path.clone())
        .into_iter()
        .collect();
    crate::WRITE_LOCK.rekey_paths(job, reaper, &held);
    tracing::warn!(%job, pid = ?child.id(), held = ?held, "trash helper killed but not exited; its in-flight operand stays locked until it exits");
    drake_core::TOKIO.spawn(async move {
        loop {
            match wait_exit(job, &mut child).await {
                Ok(_) => break,
                Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
        tracing::info!(%job, "abandoned trash helper exited; releasing its in-flight operand");
        crate::WRITE_LOCK.release_job(reaper);
    });
    let verdict = tracker.in_flight().map(|_| InFlight::Unknown {
        reason: "the trash helper did not exit".into(),
    });
    report(&tracker, end, verdict.as_ref())
}

#[cfg_attr(not(feature = "test-hooks"), allow(unused_variables))]
async fn wait_exit(job: uuid::Uuid, child: &mut ChildControl) -> std::io::Result<Exit> {
    #[cfg(feature = "test-hooks")]
    while test_hooks::reap_stalled(job) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    #[cfg(feature = "test-hooks")]
    if test_hooks::wait_fails(job) {
        return Err(std::io::Error::other("test: wait failed"));
    }
    child.wait().await
}

#[cfg_attr(not(feature = "test-hooks"), allow(unused_variables))]
fn start_kill(job: uuid::Uuid, child: &mut ChildControl) -> bool {
    #[cfg(feature = "test-hooks")]
    if test_hooks::kill_fails(job) {
        return false;
    }
    child.start_kill().is_ok()
}

#[cfg(feature = "test-hooks")]
pub mod test_hooks {
    static STALL_REAP: std::sync::Mutex<Option<uuid::Uuid>> = std::sync::Mutex::new(None);

    pub fn stall_reap(job: Option<uuid::Uuid>) {
        if let Ok(mut s) = STALL_REAP.lock() {
            *s = job;
        }
    }

    pub(super) fn reap_stalled(job: uuid::Uuid) -> bool {
        STALL_REAP.lock().is_ok_and(|s| *s == Some(job))
    }

    static FAIL_KILL: std::sync::Mutex<Option<uuid::Uuid>> = std::sync::Mutex::new(None);
    static FAIL_WAIT: std::sync::Mutex<Option<uuid::Uuid>> = std::sync::Mutex::new(None);

    pub fn fail_kill(job: Option<uuid::Uuid>) {
        if let Ok(mut s) = FAIL_KILL.lock() {
            *s = job;
        }
    }

    pub fn fail_wait(job: Option<uuid::Uuid>) {
        if let Ok(mut s) = FAIL_WAIT.lock() {
            *s = job;
        }
    }

    pub(super) fn kill_fails(job: uuid::Uuid) -> bool {
        FAIL_KILL.lock().is_ok_and(|s| *s == Some(job))
    }

    pub(super) fn wait_fails(job: uuid::Uuid) -> bool {
        FAIL_WAIT.lock().is_ok_and(|s| *s == Some(job))
    }
}

async fn check_in_flight(cfg: &Config, tracker: &Tracker, i: usize) -> InFlight {
    let op = &tracker.ops[i];
    let (Some(id), Some(parent), Some(rparent)) = (op.id, op.parent, op.rparent.clone()) else {
        return InFlight::Unknown {
            reason: "no identity to check against".into(),
        };
    };
    let probe = Probe {
        path: op.path.clone(),
        id,
        parent,
        rparent,
    };
    let mut cmd = tokio::process::Command::new(&cfg.exe);
    cmd.arg("--trash-check")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .envs(cfg.env.iter().cloned());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return InFlight::Unknown {
                reason: format!("cannot start the check: {e}"),
            }
        }
    };
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.start_kill();
        return InFlight::Unknown {
            reason: "check pipes unavailable".into(),
        };
    };
    let exchange = async {
        stdin.write_all(&check::encode_probe(&probe)).await?;
        drop(stdin);
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).await?;
        Ok::<_, std::io::Error>(out)
    };
    let out = tokio::time::timeout(cfg.stall, exchange).await;
    let verdict = match out {
        Ok(Ok(bytes)) => check::decode_verdict(&bytes),
        Ok(Err(e)) => Verdict::Unknown(format!("the check failed: {e}")),
        Err(_) => Verdict::Unknown("the check did not answer in time".into()),
    };
    if tokio::time::timeout(cfg.grace, child.wait()).await.is_err() {
        let _ = child.start_kill();
        if tokio::time::timeout(cfg.grace, child.wait()).await.is_err() {
            drake_core::TOKIO.spawn(async move {
                let _ = child.wait().await;
            });
        }
    }
    match verdict {
        Verdict::Present => InFlight::Present,
        Verdict::Trashed => InFlight::Trashed,
        Verdict::Unknown(reason) => InFlight::Unknown { reason },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::handover::fake;
    use crate::ops::trash_batch::wire::{Identity, TrackerSnapshot};

    fn id_frame(i: usize) -> Vec<u8> {
        wire::encode_frame(&Frame::Id {
            i,
            id: Identity { dev: 1, ino: 10 },
            parent: Identity { dev: 1, ino: 2 },
            rparent: "/t".into(),
            under: None,
        })
    }

    #[test]
    fn a_detach_with_a_go_in_flight_resumes_in_the_adopter() {
        let mut first = id_frame(0);
        first.extend(wire::encode_frame(&Frame::Begin { i: 0 }));
        let helper = fake::helper(&first);
        drake_core::TOKIO.block_on(async {
            let cfg = Config {
                exe: helper.exe.clone(),
                stall: Duration::from_secs(10),
                grace: Duration::from_secs(1),
                env: Vec::new(),
                cohort: None,
            };
            let operands = vec![Operand {
                path: "/t/f0".into(),
                expect: None,
            }];
            let progress = Arc::new(Progress::new());
            let (_cancel, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
            let (detach_tx, detach_rx) = tokio::sync::oneshot::channel();
            let job = uuid::Uuid::new_v4();
            let task = tokio::spawn(run_detachable_with(
                cfg,
                job,
                operands,
                progress.clone(),
                cancel_rx,
                Some(detach_rx),
            ));
            // The pump answers `begin 0` with `go 0`; the helper never reads it.
            tokio::time::sleep(Duration::from_millis(300)).await;
            detach_tx.send(()).expect("detach");
            let outcome = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the pump detaches")
                .expect("pump task");
            let TrashOutcome::Detached(d) = outcome else {
                panic!("expected a detach");
            };
            let state = &d.parts.state;
            assert!(state.request_sent);
            assert!(state.outbound.is_empty(), "the go was written");
            assert_eq!(state.tracker.open, Some(0));
            assert_eq!(
                state.tracker.ops[0].state,
                OpState::Authorised,
                "go in flight"
            );
            assert_eq!(d.parts.tail, Vec::<u8>::new());
            let parts = fake::reparent(d.parts);
            let adopted = Arc::new(Progress::new());
            let (_cancel, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(adopt(job, parts, adopted.clone(), cancel_rx));
            let mut rest = wire::encode_frame(&Frame::Done { i: 0 });
            rest.extend(wire::encode_frame(&Frame::End(EndReason::Complete)));
            helper.feed(&rest);
            let report = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the adopter finishes")
                .expect("adopt task")
                .expect("restored");
            assert_eq!(report.end, TrashEnd::Complete);
            assert!(matches!(report.operands[0].status, OperandStatus::Trashed));
            assert_eq!(adopted.items(), 1);
        });
    }

    #[test]
    fn a_snapshot_with_an_index_out_of_range_is_refused() {
        let mut t = Tracker::new(&[PathBuf::from("/t/a"), PathBuf::from("/t/b")]);
        t.accept(Frame::Id {
            i: 0,
            id: Identity { dev: 1, ino: 3 },
            parent: Identity { dev: 1, ino: 2 },
            rparent: "/t".into(),
            under: None,
        })
        .expect("id 0");
        let snap = t.snapshot();
        let back = Tracker::restore(snap.clone()).expect("a tracker's own snapshot");
        assert_eq!(back.snapshot(), snap, "a snapshot round-trips");
        for bad in [
            TrackerSnapshot {
                open: Some(2),
                ..snap.clone()
            },
            TrackerSnapshot {
                cursor2: 3,
                ..snap.clone()
            },
        ] {
            assert!(Tracker::restore(bad).is_err());
        }
        let mut bad = snap;
        bad.ops[1].under = Some(9);
        assert!(Tracker::restore(bad).is_err());
    }
}
