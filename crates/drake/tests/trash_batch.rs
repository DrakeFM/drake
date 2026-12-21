//! Real `--trash-batch` children: the
//! watchdog, the go handshake, the in-flight check and the report, with the
//! child held at named checkpoints (`DRAKE_TEST_TRASH_HOLD=<point>:<k>`).
#![cfg(all(feature = "gui", feature = "test-hooks"))]

use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use drake::ops::transfer::Progress;
use drake::ops::trash_batch::client::{self, Config};
use drake::ops::trash_batch::report::{FailCode, InFlight, OperandStatus, TrashEnd, TrashReport};
use drake::ops::trash_batch::wire::{Identity, Operand};

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("trash-batch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("work")).unwrap();
        Self { root }
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn files(&self, n: usize) -> Vec<PathBuf> {
        (0..n)
            .map(|i| {
                let p = self.work().join(format!("f{i:03}"));
                std::fs::write(&p, "x").unwrap();
                p
            })
            .collect()
    }

    fn cfg(&self, hold: Option<&str>, release: Option<&Path>) -> Config {
        let mut env: Vec<(OsString, OsString)> = vec![
            (
                "XDG_DATA_HOME".into(),
                self.root.join("data").into_os_string(),
            ),
            ("HOME".into(), self.root.join("home").into_os_string()),
        ];
        if let Some(h) = hold {
            env.push(("DRAKE_TEST_TRASH_HOLD".into(), h.into()));
        }
        if let Some(r) = release {
            env.push(("DRAKE_TEST_TRASH_RELEASE".into(), r.as_os_str().to_owned()));
        }
        Config {
            exe: env!("CARGO_BIN_EXE_drake").into(),
            stall: Duration::from_millis(600),
            grace: Duration::from_secs(2),
            env,
            cohort: None,
        }
    }

    fn trash_count(&self) -> usize {
        std::fs::read_dir(self.root.join("data/Trash/files")).map_or(0, Iterator::count)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn ops(paths: &[PathBuf]) -> Vec<Operand> {
    paths
        .iter()
        .map(|p| Operand {
            path: p.clone(),
            expect: None,
        })
        .collect()
}

fn run(cfg: Config, operands: Vec<Operand>) -> TrashReport {
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    drake::TOKIO.block_on(client::run_with(
        cfg,
        uuid::Uuid::new_v4(),
        operands,
        Arc::new(Progress::new()),
        rx,
    ))
}

fn statuses(r: &TrashReport) -> Vec<OperandStatus> {
    r.operands.iter().map(|o| o.status.clone()).collect()
}

#[test]
fn a_complete_batch_trashes_everything() {
    let f = Fixture::new();
    let files = f.files(40);
    let r = run(f.cfg(None, None), ops(&files));
    assert_eq!(r.end, TrashEnd::Complete, "{r:?}");
    assert!(statuses(&r).iter().all(|s| *s == OperandStatus::Trashed));
    assert_eq!(r.trashed().len(), 40);
    assert_eq!(f.trash_count(), 40);
    assert!(files.iter().all(|p| !p.exists()));
}

// A killed child that does not exit within the grace is abandoned. It can still
// touch only its in-flight operand, so only that one stays locked under the
// reaper: the job's finish frees the confirmed and the not-started paths at
// once, and the in-flight one is freed when the child is finally reaped.
#[test]
fn an_abandoned_child_keeps_only_its_in_flight_operand_locked() {
    let f = Fixture::new();
    let files = f.files(6);
    let job = uuid::Uuid::new_v4();
    assert!(drake::WRITE_LOCK.try_register_job(job, &files));
    client::test_hooks::stall_reap(Some(job));
    let mut cfg = f.cfg(Some("after-go:3"), None);
    cfg.grace = Duration::from_millis(500);
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let r = drake::TOKIO.block_on(client::run_with(
        cfg,
        job,
        ops(&files),
        Arc::new(Progress::new()),
        rx,
    ));
    assert_eq!(r.end, TrashEnd::Stalled, "{r:?}");
    let s = statuses(&r);
    assert!(s[..3].iter().all(|s| *s == OperandStatus::Trashed), "{s:?}");
    assert!(
        matches!(s[3], OperandStatus::InFlight(InFlight::Unknown { .. })),
        "abandoned, not checked: {s:?}"
    );
    // The job's own finish (the fold releases the job id).
    drake::WRITE_LOCK.release_job(job);
    assert!(
        drake::WRITE_LOCK.is_blocked(std::slice::from_ref(&files[3])),
        "the in-flight operand stays locked"
    );
    for (i, p) in files.iter().enumerate().filter(|(i, _)| *i != 3) {
        assert!(
            !drake::WRITE_LOCK.is_blocked(std::slice::from_ref(p)),
            "operand {i} is free after the job's finish"
        );
    }
    // The child exits after all: the reaper frees the in-flight operand.
    client::test_hooks::stall_reap(None);
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while drake::WRITE_LOCK.is_blocked(std::slice::from_ref(&files[3])) {
        assert!(
            std::time::Instant::now() < end,
            "the reaper did not release the in-flight operand"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The pid of this process's `--trash-batch` child whose environment names
/// `release` (tests run in parallel, each with its own release path).
fn trash_child(release: &Path) -> Option<i32> {
    let me = std::process::id().to_string();
    let mut marker = b"DRAKE_TEST_TRASH_RELEASE=".to_vec();
    marker.extend_from_slice(release.as_os_str().as_encoded_bytes());
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|e| {
        let pid: i32 = e.file_name().to_str()?.parse().ok()?;
        let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
        let ppid = stat
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .to_owned();
        let environ = std::fs::read(e.path().join("environ")).ok()?;
        (ppid == me && environ.split(|b| *b == 0).any(|v| v == marker.as_slice())).then_some(pid)
    })
}

// Termination signals to the child alone (a session stop reaches it before the
// parent's own stop has run) neither end it nor stop the batch: only the
// parent's `stop` or its death does. Held after a `go`, then released.
#[test]
fn termination_signals_leave_a_running_trash_batch_to_its_parent() {
    let f = Fixture::new();
    let files = f.files(6);
    let release = f.root.join("release");
    let mut cfg = f.cfg(Some("after-go:3"), Some(&release));
    cfg.stall = Duration::from_secs(20);
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = drake::TOKIO.spawn(client::run_with(
        cfg,
        uuid::Uuid::new_v4(),
        ops(&files),
        Arc::new(Progress::new()),
        rx,
    ));
    let end = std::time::Instant::now() + Duration::from_secs(10);
    let pid = loop {
        // Held: operand 3 got its go and stays present until the release.
        if let Some(pid) = trash_child(&release).filter(|_| !files[2].exists() && files[3].exists())
        {
            break pid;
        }
        assert!(
            std::time::Instant::now() < end,
            "the child never reached its hold"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    std::thread::sleep(Duration::from_millis(100));
    let child = rustix::process::Pid::from_raw(pid).unwrap();
    for signal in [
        rustix::process::Signal::TERM,
        rustix::process::Signal::INT,
        rustix::process::Signal::HUP,
    ] {
        rustix::process::kill_process(child, signal).unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(!task.is_finished(), "the batch ended on a signal");
    std::fs::write(&release, b"").unwrap();
    let r = drake::TOKIO
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), task).await })
        .expect("the batch completes after the release")
        .unwrap();
    assert_eq!(r.end, TrashEnd::Complete, "{r:?}");
    assert!(
        statuses(&r).iter().all(|s| *s == OperandStatus::Trashed),
        "{r:?}"
    );
    assert!(files.iter().all(|p| !p.exists()));
}

// Abandonment follows only an accepted kill. With the kill refused and the
// wait failing, the child may still run userspace code: the job keeps waiting
// past the grace instead of abandoning it, and settles on the real exit.
#[test]
fn a_failed_kill_and_wait_never_abandon_the_child() {
    let f = Fixture::new();
    let files = f.files(6);
    let job = uuid::Uuid::new_v4();
    assert!(drake::WRITE_LOCK.try_register_job(job, &files));
    client::test_hooks::fail_kill(Some(job));
    client::test_hooks::fail_wait(Some(job));
    let release = f.root.join("release");
    let mut cfg = f.cfg(Some("after-go:3"), Some(&release));
    cfg.grace = Duration::from_millis(500);
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = drake::TOKIO.spawn(client::run_with(
        cfg,
        job,
        ops(&files),
        Arc::new(Progress::new()),
        rx,
    ));
    // The stall (600 ms) plus far more than the grace: still waiting.
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        !task.is_finished(),
        "abandoned a child whose kill was refused"
    );
    // The wait works again and the child, released, ends on its own (EOF).
    client::test_hooks::fail_wait(None);
    std::fs::write(&release, b"").unwrap();
    let r = drake::TOKIO
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), task).await })
        .expect("settles once the child exits")
        .unwrap();
    client::test_hooks::fail_kill(None);
    let s = statuses(&r);
    assert!(s[..3].iter().all(|s| *s == OperandStatus::Trashed), "{s:?}");
    assert!(
        !matches!(&s[3], OperandStatus::InFlight(InFlight::Unknown { reason }) if reason.contains("did not exit")),
        "settled on the exit, not abandoned: {s:?}"
    );
    drake::WRITE_LOCK.release_job(job);
    assert!(
        !drake::WRITE_LOCK.is_blocked(&files),
        "no operand moved to a reaper"
    );
}

#[test]
fn a_stall_after_go_leaves_the_operand_present_and_the_rest_not_started() {
    let f = Fixture::new();
    let files = f.files(6);
    let r = run(f.cfg(Some("after-go:3"), None), ops(&files));
    assert_eq!(r.end, TrashEnd::Stalled, "{r:?}");
    let s = statuses(&r);
    assert!(s[..3].iter().all(|s| *s == OperandStatus::Trashed), "{s:?}");
    assert_eq!(s[3], OperandStatus::InFlight(InFlight::Present));
    assert!(s[4..].iter().all(|s| *s == OperandStatus::NotStarted));
    assert!(
        r.operands[4..].iter().all(|o| o.identity.is_some()),
        "identified before the stall"
    );
    assert_eq!(f.trash_count(), 3);
    assert_eq!(
        r.retry().len(),
        3,
        "the in-flight present one and the two not started"
    );
}

#[test]
fn a_stall_after_the_trash_call_is_checked_as_trashed_and_recorded_once() {
    let f = Fixture::new();
    let files = f.files(4);
    let r = run(f.cfg(Some("after-trash:1"), None), ops(&files));
    assert_eq!(r.end, TrashEnd::Stalled, "{r:?}");
    assert_eq!(
        r.operands[1].status,
        OperandStatus::InFlight(InFlight::Trashed),
        "{r:?}"
    );
    assert_eq!(r.trashed(), vec![files[0].clone(), files[1].clone()]);
    assert_eq!(f.trash_count(), 2);
}

#[test]
fn a_stall_in_the_identity_pass_mutates_nothing() {
    let f = Fixture::new();
    let files = f.files(5);
    let r = run(f.cfg(Some("lstat1:2"), None), ops(&files));
    assert_eq!(r.end, TrashEnd::Stalled, "{r:?}");
    assert!(statuses(&r).iter().all(|s| *s == OperandStatus::NotStarted));
    assert!(r.operands[..2].iter().all(|o| o.identity.is_some()));
    assert!(r.operands[2..].iter().all(|o| o.identity.is_none()));
    assert_eq!(r.retry().len(), 2, "no retry without an identity");
    assert_eq!(f.trash_count(), 0);
    assert!(files.iter().all(|p| p.exists()));
}

#[test]
fn a_go_written_but_unread_counts_as_in_flight() {
    let f = Fixture::new();
    let files = f.files(3);
    let r = run(f.cfg(Some("before-read-go:1"), None), ops(&files));
    assert_eq!(r.end, TrashEnd::Stalled, "{r:?}");
    assert_eq!(
        r.operands[1].status,
        OperandStatus::InFlight(InFlight::Present),
        "{r:?}"
    );
    assert!(files[1].exists());
}

#[test]
fn a_swap_while_waiting_for_go_is_not_trashed() {
    let f = Fixture::new();
    let files = f.files(1);
    let release = f.root.join("release");
    let mut cfg = f.cfg(Some("before-read-go:0"), Some(&release));
    cfg.stall = Duration::from_secs(30);
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = drake::TOKIO.spawn(client::run_with(
        cfg,
        uuid::Uuid::new_v4(),
        ops(&files),
        Arc::new(Progress::new()),
        rx,
    ));
    // The identity pass of one file is done long before this; the child then
    // waits at the hold with the operand begun.
    std::thread::sleep(Duration::from_secs(1));
    let moved = f.work().join("moved");
    std::fs::rename(&files[0], &moved).unwrap();
    std::fs::write(&files[0], "newcomer").unwrap();
    std::fs::write(&release, "").unwrap();
    let r = drake::TOKIO.block_on(task).unwrap();
    assert_eq!(r.end, TrashEnd::Complete, "{r:?}");
    assert!(
        matches!(
            r.operands[0].status,
            OperandStatus::Failed {
                code: FailCode::Changed,
                ..
            }
        ),
        "{r:?}"
    );
    assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), "newcomer");
    assert!(moved.exists());
    assert_eq!(f.trash_count(), 0);
}

#[test]
fn a_half_written_done_keeps_the_operand_in_flight() {
    let f = Fixture::new();
    let files = f.files(3);
    let r = run(f.cfg(Some("partial-done:0"), None), ops(&files));
    assert_eq!(r.end, TrashEnd::Stalled, "{r:?}");
    assert_eq!(
        r.operands[0].status,
        OperandStatus::InFlight(InFlight::Trashed),
        "{r:?}"
    );
    assert_eq!(r.operands[1].status, OperandStatus::NotStarted);
}

#[test]
fn a_stop_ends_at_the_next_operand() {
    let f = Fixture::new();
    let files = f.files(5);
    let release = f.root.join("release");
    let cfg = f.cfg(Some("lstat2:2"), Some(&release));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let progress = Arc::new(Progress::new());
    let task = drake::TOKIO.spawn(client::run_with(
        cfg,
        uuid::Uuid::new_v4(),
        ops(&files),
        progress,
        rx,
    ));
    // Wait until the first two are trashed, then stop and release the hold.
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while f.trash_count() < 2 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    tx.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    std::fs::write(&release, "").unwrap();
    let r = drake::TOKIO.block_on(task).unwrap();
    assert_eq!(r.end, TrashEnd::Stopped, "{r:?}");
    let s = statuses(&r);
    assert_eq!(&s[..2], &[OperandStatus::Trashed, OperandStatus::Trashed]);
    assert!(
        s[2..].iter().all(|s| *s == OperandStatus::NotStarted),
        "{s:?}"
    );
    assert_eq!(f.trash_count(), 2);
}

#[test]
fn a_replaced_retry_operand_fails_changed_and_stays() {
    let f = Fixture::new();
    let files = f.files(2);
    let m = std::fs::symlink_metadata(&files[0]).unwrap();
    let wrong = Identity {
        dev: m.dev(),
        ino: m.ino() + 1_000_000,
    };
    let operands = vec![
        Operand {
            path: files[0].clone(),
            expect: Some(wrong),
        },
        Operand {
            path: files[1].clone(),
            expect: Some(Identity { dev: 0, ino: 0 }),
        },
    ];
    let r = run(f.cfg(None, None), operands);
    assert_eq!(r.end, TrashEnd::Complete, "{r:?}");
    assert!(r.operands.iter().all(|o| matches!(
        o.status,
        OperandStatus::Failed {
            code: FailCode::Changed,
            ..
        }
    )));
    assert!(files.iter().all(|p| p.exists()));
}

#[test]
fn nested_operands_in_both_orders() {
    let f = Fixture::new();
    let a = f.work().join("a");
    std::fs::create_dir_all(a.join("b")).unwrap();
    std::fs::write(a.join("b/x"), "x").unwrap();
    let b = a.join("b");
    // Folder first: the inner one goes with it.
    let r = run(f.cfg(None, None), ops(&[a.clone(), b.clone()]));
    assert_eq!(r.end, TrashEnd::Complete, "{r:?}");
    assert_eq!(
        statuses(&r),
        vec![OperandStatus::Trashed, OperandStatus::TrashedWithFolder]
    );
    assert_eq!(r.trashed(), vec![a.clone()]);
    // Inner first: both are trashed separately.
    std::fs::create_dir_all(a.join("b")).unwrap();
    let r = run(f.cfg(None, None), ops(&[b.clone(), a.clone()]));
    assert_eq!(
        statuses(&r),
        vec![OperandStatus::Trashed, OperandStatus::Trashed]
    );
    assert_eq!(r.trashed(), vec![b, a]);
}

#[test]
fn a_symlinked_intermediate_is_no_containment() {
    let f = Fixture::new();
    let a = f.work().join("a");
    let outside = f.work().join("outside");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("x"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, a.join("link")).unwrap();
    let through = a.join("link/x");
    let r = run(f.cfg(None, None), ops(&[a.clone(), through.clone()]));
    assert_eq!(r.operands[0].status, OperandStatus::Trashed, "{r:?}");
    // Trashing /a took the link, not the target: x is still in `outside`.
    assert!(
        matches!(
            r.operands[1].status,
            OperandStatus::Failed {
                code: FailCode::Gone,
                ..
            }
        ),
        "{r:?}"
    );
    assert!(outside.join("x").exists());
}

#[test]
fn duplicates_are_trashed_once_and_reported_for_each() {
    let f = Fixture::new();
    let files = f.files(1);
    let r = run(
        f.cfg(None, None),
        ops(&[files[0].clone(), files[0].clone()]),
    );
    assert_eq!(r.end, TrashEnd::Complete, "{r:?}");
    assert_eq!(
        statuses(&r),
        vec![OperandStatus::Trashed, OperandStatus::Trashed]
    );
    assert_eq!(f.trash_count(), 1);
}

#[test]
fn a_truncated_request_does_no_work() {
    let f = Fixture::new();
    let files = f.files(1);
    let mut request = drake::ops::trash_batch::wire::encode_request(&ops(&files));
    request.pop(); // the terminator
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_drake"))
        .arg("--trash-batch")
        .env("XDG_DATA_HOME", f.root.join("data"))
        .env("HOME", f.root.join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(&request).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "no frame for an invalid request");
    assert!(files[0].exists());
}

/// Undo, redo and undo of a batch that trashed `/a/b` and then `/a`, through
/// real `--reversal-job` children: undo restores the folder first, the rebuilt
/// `TrashExact` keeps the forward order, and redo trashes both again, each
/// with its own record.
#[test]
fn nested_trash_reverses_through_the_real_reversal_path() {
    use drake::ops::edit::FileEdit;
    use drake::ops::jobs::Direction;
    use drake::ops::reversal_helper::client::{self as rclient, ReversalRequest, ReversalResult};

    let f = Fixture::new();
    let a = f.work().join("a");
    let b = a.join("b");
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(b.join("x"), "x").unwrap();
    std::fs::write(a.join("y"), "y").unwrap();
    let r = run(f.cfg(None, None), ops(&[b.clone(), a.clone()]));
    assert_eq!(r.trashed(), vec![b.clone(), a.clone()]);

    let reverse = |edit: FileEdit, direction: Direction| -> FileEdit {
        let request = ReversalRequest {
            id: uuid::Uuid::new_v4(),
            direction,
            edit,
            retry: None,
            cohort: rclient::current_cohort(),
        };
        let env = f.cfg(None, None).env;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (result, child) = drake::TOKIO.block_on(async move {
            let _tx = tx;
            rclient::run_with_exe(
                env!("CARGO_BIN_EXE_drake").into(),
                env,
                request,
                Arc::new(Progress::new()),
                rx,
            )
            .await
        });
        child.ack();
        match result {
            ReversalResult::Done {
                breakage,
                edit: Some(edit),
                message,
                ..
            } => {
                assert_eq!(breakage, drake::ops::history::Breakage::None, "{message:?}");
                edit
            }
            other => panic!("reversal did not finish cleanly: {other:?}"),
        }
    };
    let order = |edit: &FileEdit| -> Vec<PathBuf> {
        match edit {
            FileEdit::TrashExact { entries } => entries.iter().map(|e| e.src.clone()).collect(),
            FileEdit::TrashBatch { srcs } => srcs.clone(),
            other => panic!("unexpected edit {other:?}"),
        }
    };

    let undone = reverse(FileEdit::TrashBatch { srcs: r.trashed() }, Direction::Undo);
    assert!(
        b.join("x").exists() && a.join("y").exists(),
        "undo restored both, folder first"
    );
    assert_eq!(
        order(&undone),
        vec![b.clone(), a.clone()],
        "forward order kept"
    );
    let redone = reverse(undone, Direction::Redo);
    assert!(!a.exists());
    assert_eq!(
        f.trash_count(),
        2,
        "both trashed again, each with its own record"
    );
    let _ = reverse(redone, Direction::Undo);
    assert!(b.join("x").exists() && a.join("y").exists());
}
