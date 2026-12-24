//! Closing the last window while operations run: with `draked` running and
//! able to take them, the running transfers, trash batches and reversals are
//! handed over to it; otherwise the close cancels them as "Close & cancel"
//! does.

use drake_core::ipc::{AdoptSend, DaemonReply, HeldKind, JobOrigin, WireCmd, DAEMON_PROTOCOL};
use uuid::Uuid;

/// Where a job stands when its window closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobPhase {
    /// Waiting for a worker slot: dropped by the close.
    Queued,
    Running,
    /// Its pump has ended; its result waits for the fold.
    Ended,
}

/// One job of the closing window, as the close plan sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseJob {
    pub id: Uuid,
    /// Its work lives in a killable helper `draked` can adopt.
    pub capable: Option<HeldKind>,
    pub phase: JobPhase,
}

/// What a fresh `hello` to `draked` said, or that none came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonView {
    Absent,
    Answered {
        protocol: u32,
        helper_abi: String,
        stopping: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    NotLastWindow,
    Stopping,
    NoDaemon,
    ProtocolDiffers,
    AbiDiffers,
    DaemonStopping,
    NoCapableJob,
    AllEnded,
}

impl CancelReason {
    pub fn describe(self) -> &'static str {
        match self {
            CancelReason::NotLastWindow => "another window stays open",
            CancelReason::Stopping => "Drake is stopping",
            CancelReason::NoDaemon => "draked is not running",
            CancelReason::ProtocolDiffers => "draked speaks another protocol",
            CancelReason::AbiDiffers => "draked links another helper ABI",
            CancelReason::DaemonStopping => "draked is stopping",
            CancelReason::NoCapableJob => "no running job can be handed over",
            CancelReason::AllEnded => "every job has already ended",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClosePlan {
    /// No jobs: the window closes.
    Plain,
    /// These running jobs go to `draked`; queued jobs are dropped and the
    /// rest finish in the window's hold.
    HandOver(Vec<Uuid>),
    /// The close asks, and "Close & cancel" cancels, as without `draked`.
    Cancel(CancelReason),
}

/// The close plan of a window whose close was requested: `windows_left` other
/// open windows of this process, `stopping` when the process stops.
pub fn close_plan(
    windows_left: usize,
    stopping: bool,
    daemon: &DaemonView,
    helper_abi: &str,
    jobs: &[CloseJob],
) -> ClosePlan {
    if jobs.is_empty() {
        return ClosePlan::Plain;
    }
    if windows_left > 0 {
        return ClosePlan::Cancel(CancelReason::NotLastWindow);
    }
    if stopping {
        return ClosePlan::Cancel(CancelReason::Stopping);
    }
    match daemon {
        DaemonView::Absent => return ClosePlan::Cancel(CancelReason::NoDaemon),
        DaemonView::Answered { protocol, .. } if *protocol != DAEMON_PROTOCOL => {
            return ClosePlan::Cancel(CancelReason::ProtocolDiffers)
        }
        DaemonView::Answered {
            helper_abi: theirs, ..
        } if theirs != helper_abi => return ClosePlan::Cancel(CancelReason::AbiDiffers),
        DaemonView::Answered { stopping: true, .. } => {
            return ClosePlan::Cancel(CancelReason::DaemonStopping)
        }
        DaemonView::Answered { .. } => {}
    }
    let handed: Vec<Uuid> = jobs
        .iter()
        .filter(|j| j.capable.is_some() && j.phase == JobPhase::Running)
        .map(|j| j.id)
        .collect();
    if !handed.is_empty() {
        return ClosePlan::HandOver(handed);
    }
    if jobs.iter().all(|j| j.phase == JobPhase::Ended) {
        ClosePlan::Cancel(CancelReason::AllEnded)
    } else {
        ClosePlan::Cancel(CancelReason::NoCapableJob)
    }
}

/// A fresh `hello`, bounded by the hand-over connect limit; run off the main loop.
pub async fn probe_daemon() -> DaemonView {
    let hello = drake_core::ipc::request(&WireCmd::Hello);
    match tokio::time::timeout(drake_core::tuning::daemon::ADOPT_CONNECT, hello).await {
        Ok(Ok(DaemonReply::Hello {
            protocol,
            helper_abi,
            stopping,
            ..
        })) => DaemonView::Answered {
            protocol,
            helper_abi,
            stopping,
        },
        _ => DaemonView::Absent,
    }
}

/// What the closing window gives each handed-over job.
#[derive(Debug, Clone)]
pub struct HandOverCtx {
    pub window_id: u32,
    pub stop_grace_secs: u64,
}

/// What a job sends along with its descriptors.
pub struct Offer<'a> {
    pub job: Uuid,
    pub kind: HeldKind,
    pub label: String,
    pub paths: Vec<String>,
    pub journal: Option<String>,
    pub state: serde_json::Value,
    pub tail: &'a [u8],
    /// The job's claims, display only.
    pub claims: serde_json::Value,
}

/// Sends a detached job's helper to `draked`. `Ok` means the point of no
/// return passed: `draked` holds the descriptors and the job is no longer
/// this process's. `Err` means nothing reached it and the job stays here.
pub async fn hand_over<S>(
    ctx: &HandOverCtx,
    offer: Offer<'_>,
    parts: &drake_fsio::ops::handover::Parts<S>,
) -> Result<(), String> {
    let job = offer.job;
    let Some(pid) = parts.pid() else {
        return Err("the helper already exited".into());
    };
    let pidfd = parts
        .pidfd()
        .map_err(|e| format!("cannot open the helper's pidfd: {e}"))?;
    let fds = parts.fds();
    let mut passed = vec![fds.stdin, fds.stdout];
    if let Some(stderr) = fds.stderr {
        passed.push(stderr);
    }
    passed.push(std::os::fd::AsFd::as_fd(&pidfd));
    let cmd = WireCmd::AdoptJob {
        job,
        kind: offer.kind,
        label: offer.label,
        paths: offer.paths,
        journal: offer.journal,
        helper_pid: pid,
        helper_abi: drake_fsio::HELPER_ABI.to_string(),
        stderr: fds.stderr.is_some(),
        state: offer.state,
        tail: offer.tail.to_vec(),
        claims: Some(offer.claims),
        origin: JobOrigin {
            pid: std::process::id(),
            window: ctx.window_id,
            build: drake_core::version::marker(),
        },
        stop_grace_secs: ctx.stop_grace_secs,
    };
    match drake_core::ipc::send_with_fds(
        &cmd,
        &passed,
        drake_core::tuning::daemon::ADOPT_CONNECT,
        drake_core::tuning::daemon::ADOPT_REPLY,
    )
    .await
    {
        AdoptSend::NotSent(reason) => {
            tracing::warn!(target: "drake::handover", %job, pid, "hand-over not sent: {reason}; the job stays and is cancelled");
            Err(reason)
        }
        AdoptSend::Sent(reply) => {
            tracing::info!(target: "drake::handover", %job, pid, kind = offer.kind.name(),
                "point of no return: draked holds the helper's descriptors");
            #[cfg(feature = "test-hooks")]
            held_after_send(job).await;
            match reply {
                Ok(DaemonReply::Adopted { job: adopted }) if adopted == job => {
                    tracing::info!(target: "drake::handover", %job, "adopted by draked");
                }
                Ok(DaemonReply::Error { message }) => {
                    tracing::warn!(target: "drake::handover", %job,
                        "draked refused after receipt ({message}); the helper sees its input end and cancels by itself");
                }
                other => {
                    tracing::warn!(target: "drake::handover", %job, reply = ?other,
                        "adoption unconfirmed; the helper is no longer this process's");
                }
            }
            Ok(())
        }
    }
}

/// The helper ABI the close plan compares with draked's; a test-hooks build
/// can pretend another (`DRAKE_TEST_HELPER_ABI`).
pub fn own_helper_abi() -> String {
    #[cfg(feature = "test-hooks")]
    if let Some(abi) = std::env::var_os("DRAKE_TEST_HELPER_ABI") {
        return abi.to_string_lossy().into_owned();
    }
    drake_fsio::HELPER_ABI.to_string()
}

/// Test gate `handover`: holds a job right after its point of no return
/// until the file `DRAKE_TEST_HANDOVER_HOLD` names exists.
#[cfg(feature = "test-hooks")]
async fn held_after_send(job: Uuid) {
    let Some(release) = std::env::var_os("DRAKE_TEST_HANDOVER_HOLD") else {
        return;
    };
    let release = std::path::PathBuf::from(release);
    tracing::info!(target: "drake::handover", %job, "test gate handover: held after the send");
    while !tokio::fs::try_exists(&release).await.unwrap_or(false) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tracing::info!(target: "drake::handover", %job, "test gate handover: released");
}

/// Lossy display strings of `paths`, for draked's job list; draked never acts on them.
pub fn display_paths(paths: &[std::path::PathBuf]) -> Vec<String> {
    paths.iter().map(|p| p.display().to_string()).collect()
}

/// A job's claims for `draked`'s display: `[{"path", "access"}]`, paths
/// lossily as text.
pub fn display_claims(claims: &[crate::write_lock::Claim]) -> serde_json::Value {
    use crate::write_lock::Access;
    claims
        .iter()
        .map(|c| {
            serde_json::json!({
                "path": c.path.display().to_string(),
                "access": match c.access {
                    Access::Read => "read",
                    Access::Write => "write",
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_travel_as_display_text() {
        use crate::write_lock::Claim;
        use std::os::unix::ffi::OsStrExt;
        let raw = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(b"/a/\xff"));
        let shown = display_claims(&[Claim::read("/s/a"), Claim::write(raw)]);
        assert_eq!(
            shown[0],
            serde_json::json!({"path": "/s/a", "access": "read"})
        );
        assert_eq!(shown[1]["access"], "write");
        assert_eq!(shown[1]["path"], "/a/\u{fffd}");
    }

    const ABI: &str = "abi-1";

    fn daemon() -> DaemonView {
        DaemonView::Answered {
            protocol: DAEMON_PROTOCOL,
            helper_abi: ABI.into(),
            stopping: false,
        }
    }

    fn job(n: u128, capable: Option<HeldKind>, phase: JobPhase) -> CloseJob {
        CloseJob {
            id: Uuid::from_u128(n),
            capable,
            phase,
        }
    }

    #[test]
    fn close_plan_per_state() {
        let copy = job(1, Some(HeldKind::Transfer), JobPhase::Running);
        let trash = job(2, Some(HeldKind::Trash), JobPhase::Running);
        let queued = job(3, Some(HeldKind::Transfer), JobPhase::Queued);
        let rename = job(4, None, JobPhase::Running);
        let ended = job(5, Some(HeldKind::Reversal), JobPhase::Ended);
        let plan = |left, stopping, d: &DaemonView, jobs: &[CloseJob]| {
            close_plan(left, stopping, d, ABI, jobs)
        };
        assert_eq!(plan(0, false, &daemon(), &[]), ClosePlan::Plain, "no jobs");
        assert_eq!(
            plan(0, false, &DaemonView::Absent, &[]),
            ClosePlan::Plain,
            "no jobs, no daemon"
        );
        assert_eq!(
            plan(1, false, &daemon(), &[copy]),
            ClosePlan::Cancel(CancelReason::NotLastWindow)
        );
        assert_eq!(
            plan(0, true, &daemon(), &[copy]),
            ClosePlan::Cancel(CancelReason::Stopping)
        );
        assert_eq!(
            plan(0, false, &DaemonView::Absent, &[copy]),
            ClosePlan::Cancel(CancelReason::NoDaemon)
        );
        let old = DaemonView::Answered {
            protocol: DAEMON_PROTOCOL - 1,
            helper_abi: ABI.into(),
            stopping: false,
        };
        assert_eq!(
            plan(0, false, &old, &[copy]),
            ClosePlan::Cancel(CancelReason::ProtocolDiffers)
        );
        let other_abi = DaemonView::Answered {
            protocol: DAEMON_PROTOCOL,
            helper_abi: "abi-2".into(),
            stopping: false,
        };
        assert_eq!(
            plan(0, false, &other_abi, &[copy]),
            ClosePlan::Cancel(CancelReason::AbiDiffers)
        );
        let stopping = DaemonView::Answered {
            protocol: DAEMON_PROTOCOL,
            helper_abi: ABI.into(),
            stopping: true,
        };
        assert_eq!(
            plan(0, false, &stopping, &[copy]),
            ClosePlan::Cancel(CancelReason::DaemonStopping)
        );
        assert_eq!(
            plan(0, false, &daemon(), &[copy, trash, queued, rename, ended]),
            ClosePlan::HandOver(vec![copy.id, trash.id]),
            "only running capable jobs go; queued, mutate-one and ended stay"
        );
        assert_eq!(
            plan(0, false, &daemon(), &[rename, queued]),
            ClosePlan::Cancel(CancelReason::NoCapableJob)
        );
        assert_eq!(
            plan(0, false, &daemon(), &[ended]),
            ClosePlan::Cancel(CancelReason::AllEnded)
        );
    }
}
