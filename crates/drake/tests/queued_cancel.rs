//! A job cancelled while it waits for a worker slot never starts: no child is
//! spawned and no file is touched, for every kind that queues (copy/move/
//! delete in the transfer child, a single mutation, a trash batch, an
//! undo/redo, fresh or retry). A cancel whose flag is set but whose channel
//! message never arrives is still seen when the slot comes free. After the
//! app's stop latch, a new job is born cancelled and ends without a slot.
//!
//! One test on purpose: the worker slots are process-wide, so the scenarios
//! run in sequence while this test holds every slot.
#![cfg(all(feature = "gui", feature = "test-hooks"))]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use drake::core::ConflictPolicy;
use drake::ops::edit::FileEdit;
use drake::ops::jobs::{Direction, JobManager, JobMsg, JobPlan, WorkerOutcome};
use drake::ops::reversal_helper::client::test_hooks;
use drake::ops::transfer_helper::client::{ChildObservation, TestControl};
use drake::ops::trash_batch::report::OperandStatus;

/// Wait for `n` finished jobs and return their outcomes by id.
fn collect(rx: &async_channel::Receiver<JobMsg>, n: usize) -> HashMap<uuid::Uuid, WorkerOutcome> {
    let mut outcomes = HashMap::new();
    for _ in 0..n {
        let msg = drake::TOKIO
            .block_on(async { tokio::time::timeout(Duration::from_secs(5), rx.recv()).await })
            .expect("a cancelled queued job finishes promptly, without a slot")
            .expect("job channel open");
        let JobMsg::Finished { id, outcome, .. } = msg;
        outcomes.insert(id, outcome);
    }
    outcomes
}

#[test]
fn queued_jobs_cancelled_before_a_slot_never_start() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("queued-cancel-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("xdg")).unwrap();
    // Journals of any child that did start stay out of the real data dir.
    std::env::set_var("XDG_DATA_HOME", root.join("xdg"));
    let source = root.join("source.txt");
    std::fs::write(&source, b"queued").unwrap();
    let doomed = root.join("doomed.txt");
    std::fs::write(&doomed, b"keep me").unwrap();
    let dest = root.join("dest");
    std::fs::create_dir_all(&dest).unwrap();

    let slots = drake::ops::jobs::hold_worker_slots();
    let mut jobs = JobManager::new();
    let rx = jobs.take_receiver().unwrap();

    // A transfer child that starts reports it through the observer.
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
        ConflictPolicy::KeepBoth,
    ));
    let mkdir = jobs.spawn(JobPlan::mkdir(root.join("made")));
    let trash = jobs.spawn(JobPlan::trash(vec![doomed.clone()]));
    let reversal_spawns = test_hooks::spawns();
    let (fresh, retry, retry_journal) = (
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
    );
    let edit = |name: &str| FileEdit::MkDir {
        path: root.join(name),
        created: std::cell::Cell::new(true),
    };
    jobs.spawn_reversal(
        fresh,
        Direction::Undo,
        drake::core::JobKind::Mutate,
        edit("undo-fresh"),
        None,
    );
    jobs.spawn_reversal(
        retry,
        Direction::Undo,
        drake::core::JobKind::Mutate,
        edit("undo-retry"),
        Some(retry_journal),
    );
    std::fs::create_dir_all(root.join("undo-fresh")).unwrap();
    std::fs::create_dir_all(root.join("undo-retry")).unwrap();

    // Let every job reach its slot wait, then cancel them all while queued.
    std::thread::sleep(Duration::from_millis(200));
    jobs.cancel_all();
    let outcomes = collect(&rx, 5);

    assert!(
        matches!(outcomes.get(&copy), Some(WorkerOutcome::Cancelled)),
        "copy: {:?}",
        outcomes.get(&copy)
    );
    // The observer is dropped with the job's task, after its outcome went out.
    let spawned = drake::TOKIO
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), &mut spawned_rx).await })
        .expect("the transfer task ended");
    assert!(spawned.is_err(), "no transfer child was spawned");
    assert!(!dest.join("source.txt").exists(), "nothing copied");

    assert!(
        matches!(outcomes.get(&mkdir), Some(WorkerOutcome::Cancelled)),
        "mkdir: {:?}",
        outcomes.get(&mkdir)
    );
    assert!(!root.join("made").exists(), "the queued mkdir did not run");

    match outcomes.get(&trash) {
        Some(WorkerOutcome::Trashed { report }) => assert!(
            report
                .operands
                .iter()
                .all(|o| o.status == OperandStatus::NotStarted),
            "trash: {report:?}"
        ),
        other => panic!("trash: {other:?}"),
    }
    assert!(doomed.exists(), "nothing trashed");

    assert!(
        matches!(
            outcomes.get(&fresh),
            Some(WorkerOutcome::ReversalCancelled { ack: None, .. })
        ),
        "fresh undo: {:?}",
        outcomes.get(&fresh)
    );
    match outcomes.get(&retry) {
        Some(WorkerOutcome::Reverted {
            retry: Some(kept),
            message: Some(message),
            ..
        }) => {
            assert_eq!(*kept, retry_journal, "the retry keeps its fence");
            assert!(message.contains("cancelled before it started"), "{message}");
        }
        other => panic!("retry undo: {other:?}"),
    }
    assert_eq!(
        test_hooks::spawns(),
        reversal_spawns,
        "no reversal child was spawned"
    );
    assert!(
        root.join("undo-fresh").exists() && root.join("undo-retry").exists(),
        "no undo ran"
    );

    // A cancel whose channel is gone only sets the flag; the free slot must
    // still not start the job.
    let late = jobs.spawn(JobPlan::mkdir(root.join("late")));
    std::thread::sleep(Duration::from_millis(100));
    jobs.close_test_cancel(late);
    jobs.cancel(late);
    drop(slots);
    let outcomes = collect(&rx, 1);
    assert!(
        matches!(outcomes.get(&late), Some(WorkerOutcome::Cancelled)),
        "late: {:?}",
        outcomes.get(&late)
    );
    assert!(
        !root.join("late").exists(),
        "the flagged mkdir did not run once the slot came free"
    );

    // Once the app stops, a new job is born cancelled: it ends at once, even
    // with every slot taken, and spawns nothing. Last, since the latch stays.
    let slots = drake::ops::jobs::hold_worker_slots();
    assert!(drake::core::stop::begin(), "first stop sets the latch");
    assert!(
        !drake::core::stop::begin(),
        "a repeat reports the latch already set"
    );
    let reversal_spawns = test_hooks::spawns();
    let after_mkdir = jobs.spawn(JobPlan::mkdir(root.join("after-stop")));
    let after_copy = jobs.spawn(JobPlan::copy(
        vec![source.clone()],
        dest.clone(),
        ConflictPolicy::KeepBoth,
    ));
    let after_undo = uuid::Uuid::new_v4();
    jobs.spawn_reversal(
        after_undo,
        Direction::Undo,
        drake::core::JobKind::Mutate,
        edit("undo-fresh"),
        None,
    );
    let outcomes = collect(&rx, 3);
    assert!(
        matches!(outcomes.get(&after_mkdir), Some(WorkerOutcome::Cancelled)),
        "{:?}",
        outcomes.get(&after_mkdir)
    );
    assert!(
        matches!(outcomes.get(&after_copy), Some(WorkerOutcome::Cancelled)),
        "{:?}",
        outcomes.get(&after_copy)
    );
    assert!(
        matches!(
            outcomes.get(&after_undo),
            Some(WorkerOutcome::ReversalCancelled { ack: None, .. })
        ),
        "{:?}",
        outcomes.get(&after_undo)
    );
    assert_eq!(
        test_hooks::spawns(),
        reversal_spawns,
        "no reversal child after the stop"
    );
    assert!(!root.join("after-stop").exists() && !dest.join("source.txt").exists());
    assert!(
        root.join("undo-fresh").exists(),
        "the undo after the stop did not run"
    );
    drop(slots);

    let _ = std::fs::remove_dir_all(&root);
}
