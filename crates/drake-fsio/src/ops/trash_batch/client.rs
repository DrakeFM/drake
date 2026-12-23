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
    let report = pump(cfg, job, unique, progress, cancel_rx).await;
    let mut out = Vec::with_capacity(map.len());
    for (orig, k) in operands.iter().zip(map) {
        let mut r = report.operands[k].clone();
        r.path.clone_from(&orig.path);
        out.push(r);
    }
    TrashReport {
        end: report.end,
        operands: out,
    }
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

async fn pump(
    cfg: Config,
    job: uuid::Uuid,
    operands: Vec<Operand>,
    progress: Arc<Progress>,
    mut cancel_rx: CancelRx,
) -> TrashReport {
    let paths: Vec<PathBuf> = operands.iter().map(|o| o.path.clone()).collect();
    let n = paths.len();
    let mut tracker = Tracker::new(&paths);
    progress.set_total_items(n);
    progress.set_scan_done(true);
    let mut quit = crate::ops::reversal_helper::client::shutdown().subscribe();
    let doomed = cfg
        .cohort
        .is_some_and(crate::ops::reversal_helper::client::is_doomed);
    if progress.is_cancelled() || cancel_rx.try_recv().is_ok() || doomed {
        return report(&tracker, TrashEnd::Stopped, None);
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
            return report(
                &tracker,
                TrashEnd::Broken {
                    reason: format!("trash helper spawn failed: {e}"),
                },
                None,
            )
        }
    };
    let (child_stdin, child_stdout) = (spawned.stdin.take(), spawned.stdout.take());
    if let Some(stderr) = spawned.stderr.take() {
        drake_core::TOKIO.spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::warn!("trash child: {line}");
            }
        });
    }
    let mut child = ChildControl::spawned(spawned);
    let (Some(stdin), Some(mut stdout)) = (child_stdin, child_stdout) else {
        return settle(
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
        .await;
    };
    let mut stdin = Some(stdin);
    let mut out = Outbound {
        frames: VecDeque::from([(None, wire::encode_request(&operands))]),
        off: 0,
    };
    let mut request_sent = false;
    let mut parser = FrameParser::new(n);
    let mut deadline = Instant::now() + cfg.stall;
    let mut stopping = false;
    let mut finished = 0usize;
    let mut eof = false;
    let mut cancel_open = true;
    let mut buf = vec![0u8; 64 * 1024];

    let end: Result<TrashEnd, TrashEnd> = loop {
        if eof {
            break tokio::select! {
                status = child.wait() => match (status, tracker.ended()) {
                    (Ok(s), Some(EndReason::Complete)) if s.success() => Ok(TrashEnd::Complete),
                    (Ok(s), Some(EndReason::Stopped)) if s.success() => Ok(TrashEnd::Stopped),
                    (Ok(_), None) if stopping && !request_sent => Ok(TrashEnd::Stopped),
                    (Ok(s), _) => Err(TrashEnd::Broken { reason: format!("trash helper ended without finishing ({s})") }),
                    (Err(e), _) => Err(TrashEnd::Broken { reason: format!("cannot confirm the trash helper's exit: {e}") }),
                },
                () = tokio::time::sleep_until(deadline) => Err(TrashEnd::Stalled),
            };
        }
        let writable = stdin.is_some() && !out.frames.is_empty();
        tokio::select! {
            r = stdout.read(&mut buf) => match r {
                Ok(0) => eof = true,
                Ok(k) => {
                    let queue = if stopping { None } else { Some(&mut out) };
                    match ingest(&buf[..k], &mut parser, &mut tracker, queue, &mut finished) {
                        Ok(renewed) => {
                            if renewed {
                                deadline = Instant::now() + cfg.stall;
                            }
                            progress.set_items(finished);
                        }
                        Err(reason) => break Err(TrashEnd::Broken { reason }),
                    }
                }
                Err(e) => break Err(TrashEnd::Broken { reason: format!("cannot read from the trash helper: {e}") }),
            },
            r = async {
                match (stdin.as_mut(), out.front()) {
                    (Some(w), Some(bytes)) => w.write(bytes).await,
                    _ => std::future::pending().await,
                }
            }, if writable => match r {
                Ok(0) => break Err(TrashEnd::Broken { reason: "the trash helper closed its input".into() }),
                Ok(k) => {
                    let was_request = out.frames.front().is_some_and(|(go, _)| go.is_none()) && !request_sent;
                    out.wrote(k);
                    if was_request && (out.off == 0) {
                        request_sent = true;
                    }
                }
                // A stop may race with completion; the child's terminal frame decides the outcome.
                Err(_) if stopping => {
                    stdin = None;
                    out.frames.clear();
                }
                Err(e) => break Err(TrashEnd::Broken { reason: format!("cannot write to the trash helper: {e}") }),
            },
            c = cancel_rx.recv(), if !stopping && cancel_open => {
                if c.is_none() {
                    cancel_open = false;
                    continue;
                }
                stopping = true;
                progress.request_cancel();
                tracker.stop_sent();
                let started = out.off > 0;
                let mut keep = VecDeque::new();
                for (k, (go, bytes)) in out.frames.drain(..).enumerate() {
                    if k == 0 && started {
                        keep.push_back((go, bytes));
                    } else if let Some(i) = go {
                        tracker.revoke(i);
                    }
                }
                out.frames = keep;
                match out.frames.front() {
                    // Never splice a stop into a partial frame; close the pipe to preserve framing.
                    Some((go, _)) => {
                        if go.is_some() {
                            tracker.go_partial();
                        }
                        stdin = None;
                        out.frames.clear();
                    }
                    None if request_sent => out.frames.push_back((None, wire::encode_control(Control::Stop))),
                    None => stdin = None,
                }
            },
            () = tokio::time::sleep_until(deadline) => break Err(TrashEnd::Stalled),
            () = crate::ops::reversal_helper::client::until_doomed_opt(&mut quit, cfg.cohort) => {
                tracing::warn!(%job, "trash helper stopped by the shutdown deadline");
                progress.request_cancel();
                break Err(TrashEnd::Stopped);
            }
        }
    };
    drop(stdin);
    match end {
        Ok(end) => report(&tracker, end, None),
        Err(end) => settle(cfg, job, child, Some(stdout), parser, tracker, end).await,
    }
}

async fn settle(
    cfg: Config,
    job: uuid::Uuid,
    mut child: ChildControl,
    mut stdout: Option<tokio::process::ChildStdout>,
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
