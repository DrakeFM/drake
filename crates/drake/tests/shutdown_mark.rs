//! The app's shutdown mark through real
//! children, for the job kinds beside undo/redo (which `reversal_abandon`
//! covers): queued copy, mkdir and trash are dequeued without spawning; a
//! running copy whose child does not exit after the kill is abandoned within
//! the reap grace, its write lock kept by a reaper until the child is gone; a
//! running trash batch is stopped at once instead of at its stall watchdog.
//!
//! One test on purpose: the shutdown mark is process-wide, so the scenarios
//! run in sequence, each in a fresh cohort.
#![cfg(all(feature = "gui", feature = "test-hooks"))]

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use drake::core::ConflictPolicy;
use drake::ops::jobs::{JobManager, JobMsg, JobPlan, WorkerOutcome};
use drake::ops::reversal_helper::client;
use drake::ops::transfer::Progress;
use drake::ops::transfer_helper::client::{ChildObservation, ClientFault, TestControl};
use drake::ops::trash_batch::report::{OperandStatus, TrashEnd};

const DEADLINE: Duration = Duration::from_secs(30);
const REAP_GRACE: Duration = drake::tuning::jobs::SHUTDOWN_REAP_GRACE;

fn collect(
    rx: &async_channel::Receiver<JobMsg>,
    n: usize,
    limit: Duration,
) -> HashMap<uuid::Uuid, WorkerOutcome> {
    let mut outcomes = HashMap::new();
    for _ in 0..n {
        let msg = drake::TOKIO
            .block_on(async { tokio::time::timeout(limit, rx.recv()).await })
            .expect("the job ends in time")
            .expect("job channel open");
        let JobMsg::Finished { id, outcome, .. } = msg;
        outcomes.insert(id, outcome);
    }
    outcomes
}

/// Accept one checkpoint connection and hold it unanswered.
fn reached(listener: &UnixListener) -> UnixStream {
    let end = Instant::now() + DEADLINE;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_read_timeout(Some(DEADLINE)).unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                assert!(line.contains("leaf-committed"), "{line}");
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => panic!("checkpoint not reached: {other:?}"),
        }
    }
}

#[test]
fn the_shutdown_mark_bounds_every_job_kind() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("shutdown-mark-{}", uuid::Uuid::new_v4()));
    for dir in ["xdg", "home", "src", "dst"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::env::set_var("XDG_DATA_HOME", root.join("xdg"));
    let source = root.join("src/file");
    std::fs::write(&source, b"NEW").unwrap();
    let second = root.join("src/second");
    std::fs::write(&second, b"SECOND").unwrap();
    let doomed = root.join("doomed.txt");
    std::fs::write(&doomed, b"keep me").unwrap();
    let dest = root.join("dst");

    // 1. Queued for a slot when the mark comes: dequeued, nothing spawned.
    let slots = drake::ops::jobs::hold_worker_slots();
    let mut jobs = JobManager::new();
    let rx = jobs.take_receiver().unwrap();
    let (spawned_tx, mut spawned_rx) = tokio::sync::oneshot::channel();
    let (reaped_tx, _reaped_rx) = tokio::sync::oneshot::channel();
    jobs.set_test_child(
        PathBuf::from(env!("CARGO_BIN_EXE_drake")),
        vec![("XDG_DATA_HOME".into(), root.join("xdg").into_os_string())],
        ChildObservation {
            spawned: spawned_tx,
            reaped: reaped_tx,
            control: TestControl::default(),
        },
    );
    let copy = jobs.spawn(JobPlan::copy(
        vec![source.clone()],
        dest.clone(),
        ConflictPolicy::Overwrite,
    ));
    let mkdir = jobs.spawn(JobPlan::mkdir(root.join("made")));
    let trash = jobs.spawn(JobPlan::trash(vec![doomed.clone()]));
    std::thread::sleep(Duration::from_millis(200));
    client::kill_for_shutdown(client::shutdown_cohort());
    let outcomes = collect(&rx, 3, Duration::from_secs(5));
    drop(slots);
    assert!(
        matches!(outcomes.get(&copy), Some(WorkerOutcome::Cancelled)),
        "copy: {:?}",
        outcomes.get(&copy)
    );
    assert!(
        matches!(outcomes.get(&mkdir), Some(WorkerOutcome::Cancelled)),
        "mkdir: {:?}",
        outcomes.get(&mkdir)
    );
    match outcomes.get(&trash) {
        Some(WorkerOutcome::Trashed { report }) => {
            assert!(
                report
                    .operands
                    .iter()
                    .all(|o| o.status == OperandStatus::NotStarted),
                "{report:?}"
            );
        }
        other => panic!("trash: {other:?}"),
    }
    let spawned = drake::TOKIO
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), &mut spawned_rx).await })
        .unwrap();
    assert!(spawned.is_err(), "no transfer child was spawned");
    assert!(!dest.join("file").exists() && !root.join("made").exists() && doomed.exists());
    assert_eq!(
        drake::ops::jobs::live_workers(),
        0,
        "nothing counts for the hold any more"
    );

    // 2. A running copy whose child is killed but never confirmed exited (a
    //    stalled wait, as in an uninterruptible kernel wait): abandoned within
    //    the reap grace, its write lock kept by a reaper until the real exit.
    let socket = PathBuf::from(format!("/tmp/drake-mark-{}.sock", uuid::Uuid::new_v4()));
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (spawned_tx, spawned_rx) = tokio::sync::oneshot::channel();
    let (reaped_tx, _reaped_rx) = tokio::sync::oneshot::channel();
    jobs.set_test_child(
        PathBuf::from(env!("CARGO_BIN_EXE_drake")),
        vec![
            ("XDG_DATA_HOME".into(), root.join("xdg").into_os_string()),
            ("HOME".into(), root.join("home").into_os_string()),
            ("DRAKE_TEST_SOCKET".into(), socket.clone().into_os_string()),
            ("DRAKE_TEST_CHECKPOINT".into(), "leaf-committed".into()),
            ("DRAKE_TEST_OCCURRENCE".into(), "1".into()),
        ],
        ChildObservation {
            spawned: spawned_tx,
            reaped: reaped_tx,
            control: TestControl {
                fault: Some(ClientFault::StallReap),
                ..TestControl::default()
            },
        },
    );
    let id = uuid::Uuid::new_v4();
    assert!(drake::WRITE_LOCK.try_register_job(id, std::slice::from_ref(&dest)));
    jobs.spawn_with_id(
        id,
        JobPlan::copy(
            vec![source.clone(), second.clone()],
            dest.clone(),
            ConflictPolicy::Overwrite,
        ),
    );
    let (pid, _pidfd) = drake::TOKIO
        .block_on(async { tokio::time::timeout(DEADLINE, spawned_rx).await })
        .unwrap()
        .unwrap();
    let _held = reached(&listener);
    assert_eq!(drake::ops::jobs::live_workers(), 1);
    let started = Instant::now();
    client::kill_for_shutdown(client::shutdown_cohort());
    let outcomes = collect(&rx, 1, REAP_GRACE + Duration::from_secs(5));
    assert!(
        started.elapsed() < REAP_GRACE + Duration::from_secs(2),
        "bounded by the reap grace: {:?}",
        started.elapsed()
    );
    match outcomes.get(&id) {
        Some(WorkerOutcome::Failed { message, .. }) => {
            assert!(message.contains("had not exited"), "{message}");
        }
        other => panic!("abandoned copy: {other:?}"),
    }
    assert_eq!(
        drake::ops::jobs::live_workers(),
        0,
        "an abandoned child no longer holds the app"
    );
    // The job's own finish released its id; the reaper still holds the path
    // until the killed child's exit is confirmed, then frees it.
    drake::WRITE_LOCK.release_job(id);
    let end = Instant::now() + Duration::from_secs(10);
    while drake::WRITE_LOCK.is_blocked(std::slice::from_ref(&dest)) {
        assert!(
            Instant::now() < end,
            "the reaper never released the destination"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "the killed child is gone"
    );
    assert!(
        root.join(format!("xdg/drake/jobs/{id}.journal")).exists(),
        "its journal stays for recovery"
    );
    let _ = std::fs::remove_file(&socket);

    // 3. A running trash batch held after a `go`, with a long stall watchdog:
    //    the mark stops it at once.
    let files: Vec<PathBuf> = (0..4)
        .map(|i| {
            let p = root.join(format!("t{i}"));
            std::fs::write(&p, "x").unwrap();
            p
        })
        .collect();
    let cfg = drake::ops::trash_batch::client::Config {
        exe: env!("CARGO_BIN_EXE_drake").into(),
        stall: Duration::from_secs(30),
        grace: Duration::from_secs(2),
        env: vec![
            ("XDG_DATA_HOME".into(), root.join("xdg").into_os_string()),
            ("HOME".into(), root.join("home").into_os_string()),
            ("DRAKE_TEST_TRASH_HOLD".into(), "after-go:2".into()),
        ],
        cohort: Some(client::current_cohort()),
    };
    let operands = files
        .iter()
        .map(|p| drake::ops::trash_batch::wire::Operand {
            path: p.clone(),
            expect: None,
        })
        .collect();
    let (_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
    let task = drake::TOKIO.spawn(drake::ops::trash_batch::client::run_with(
        cfg,
        uuid::Uuid::new_v4(),
        operands,
        Arc::new(Progress::new()),
        cancel_rx,
    ));
    let end = Instant::now() + Duration::from_secs(10);
    while files[1].exists() {
        assert!(
            Instant::now() < end,
            "the trash batch never reached its hold"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    let started = Instant::now();
    client::kill_for_shutdown(client::shutdown_cohort());
    let report = drake::TOKIO
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), task).await })
        .expect("stopped well before the stall watchdog")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "stopped by the mark: {:?}",
        started.elapsed()
    );
    assert_eq!(report.end, TrashEnd::Stopped, "{report:?}");
    assert!(
        files[3].exists(),
        "nothing after the in-flight operand was trashed"
    );

    let _ = std::fs::remove_dir_all(&root);
}
