//! Bounded undo/redo shutdown through real `--reversal-job` children: a child
//! that does not exit after the shutdown kill is abandoned within the reap
//! grace, keeps its write locks until it is reaped, and leaves an abandonment
//! record; a failed kill is never abandoned; a reap that began before the mark
//! still ends within the grace; a queued reversal is dequeued without spawning;
//! termination signals to a running child leave its cancel to the parent.
//!
//! One test on purpose: the shutdown mark and the fault hooks are process-wide,
//! so the scenarios run in sequence, each in a fresh cohort.
#![cfg(all(feature = "gui", feature = "test-hooks"))]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use drake::ops::edit::FileEdit;
use drake::ops::jobs::{Direction, JobManager, JobMsg, WorkerOutcome};
use drake::ops::journal_claim::{claim_journal, Claim};
use drake::ops::reversal_helper::client::{self, test_hooks, ReversalRequest, ReversalResult};
use drake::ops::transfer::Progress;

const DEADLINE: Duration = Duration::from_secs(30);
const REAP_GRACE: Duration = drake::tuning::jobs::SHUTDOWN_REAP_GRACE;

/// Accept one child's checkpoint connection and hold it: the child stays
/// blocked at its first journal intent until the stream is answered or dropped.
fn reached(listener: &UnixListener) -> UnixStream {
    let end = Instant::now() + DEADLINE;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_read_timeout(Some(DEADLINE)).unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                assert!(line.contains("reversal-intent"), "{line}");
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => panic!("checkpoint not reached: {other:?}"),
        }
    }
}

fn mkdir_undo(path: &Path) -> ReversalRequest {
    ReversalRequest {
        id: uuid::Uuid::new_v4(),
        direction: Direction::Undo,
        edit: FileEdit::MkDir {
            path: path.into(),
            created: std::cell::Cell::new(true),
        },
        retry: None,
        cohort: client::current_cohort(),
    }
}

fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn proc_state(pid: u32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The state follows the parenthesised command name.
    stat.rsplit_once(')')?.1.trim_start().chars().next()
}

type Task = tokio::task::JoinHandle<(ReversalResult, client::ReversalChild)>;

struct Bench {
    root: PathBuf,
    socket: PathBuf,
    listener: UnixListener,
}

impl Bench {
    fn jobs_dir(&self) -> PathBuf {
        self.root.join("xdg").join("drake").join("jobs")
    }

    /// Run `request` in a real child that stops at its first intent. Returns the
    /// task, the child's PID and the cancel sender (kept alive by the caller:
    /// a dropped sender reads as a cancel).
    fn start(
        &self,
        request: ReversalRequest,
    ) -> (Task, u32, tokio::sync::mpsc::UnboundedSender<()>) {
        let env = vec![
            (
                "XDG_DATA_HOME".into(),
                self.root.join("xdg").into_os_string(),
            ),
            (
                "DRAKE_TEST_SOCKET".into(),
                self.socket.clone().into_os_string(),
            ),
            ("DRAKE_TEST_CHECKPOINT".into(), "reversal-intent".into()),
        ];
        let (cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
        let task = drake::TOKIO.spawn(async move {
            client::run_with_exe_observed(
                env!("CARGO_BIN_EXE_drake").into(),
                env,
                request,
                Arc::new(Progress::new()),
                cancel_rx,
                pid_tx,
            )
            .await
        });
        let pid = drake::TOKIO
            .block_on(async { tokio::time::timeout(DEADLINE, pid_rx).await })
            .unwrap()
            .unwrap();
        (task, pid, cancel_tx)
    }
}

fn join(task: Task, limit: Duration) -> ReversalResult {
    drake::TOKIO
        .block_on(async { tokio::time::timeout(limit, task).await })
        .expect("the reversal task finishes in time")
        .unwrap()
        .0
}

#[test]
fn shutdown_bounds_every_reap_and_dequeues_queued_reversals() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("reversal-abandon-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("xdg")).unwrap();
    // The parent writes abandonment records under its own data dir. Set before
    // the runtime starts any thread.
    std::env::set_var("XDG_DATA_HOME", root.join("xdg"));
    // Linux socket paths are short; the target dir may be long.
    let socket = PathBuf::from(format!("/tmp/drake-abandon-{}.sock", uuid::Uuid::new_v4()));
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let bench = Bench {
        root: root.clone(),
        socket: socket.clone(),
        listener,
    };

    // 1. Shutdown during the run, child not reaped: abandoned at the grace, its
    //    write lock kept by the reaper, a record written. The journal lock ends
    //    with the child's exit, before any reap.
    let made = root.join("a");
    std::fs::create_dir_all(&made).unwrap();
    let request = mkdir_undo(&made);
    let (id, journal) = (
        request.id,
        bench.jobs_dir().join(format!("{}.journal", request.id)),
    );
    assert!(drake::WRITE_LOCK.try_register_job(id, std::slice::from_ref(&made)));
    let (task, pid, _cancel) = bench.start(request);
    let _held = reached(&bench.listener);
    assert!(
        matches!(claim_journal(&journal), Claim::Held),
        "the running child holds its journal"
    );
    test_hooks::stall_reap(true);
    let mark = client::shutdown_cohort();
    let started = Instant::now();
    client::kill_for_shutdown(mark);
    match join(task, REAP_GRACE + Duration::from_secs(3)) {
        ReversalResult::Died { message, abandoned } => {
            assert!(message.contains("quit"), "{message}");
            assert!(abandoned, "given up at the grace");
        }
        other => panic!("expected the killed worker, got {other:?}"),
    }
    let took = started.elapsed();
    assert!(
        took >= REAP_GRACE.saturating_sub(Duration::from_millis(100)),
        "abandoned only after the grace: {took:?}"
    );
    drake::WRITE_LOCK.release_job(id); // what the job's fold does
    assert!(
        drake::WRITE_LOCK.is_blocked(std::slice::from_ref(&made)),
        "the reaper keeps the job's lock"
    );
    let record = journal.with_extension("abandoned");
    wait_until("the abandonment record", Duration::from_secs(5), || {
        record.exists()
    });
    assert!(std::fs::read_to_string(&record)
        .unwrap()
        .contains(&format!("pid\t{pid}\n")));
    wait_until("the killed child to exit", Duration::from_secs(5), || {
        proc_state(pid) == Some('Z')
    });
    assert!(
        matches!(claim_journal(&journal), Claim::Claimed(_)),
        "exited but unreaped: the journal lock is gone"
    );
    test_hooks::stall_reap(false);
    wait_until(
        "the reaper to release the lock",
        Duration::from_secs(5),
        || !drake::WRITE_LOCK.is_blocked(std::slice::from_ref(&made)),
    );
    assert!(made.exists(), "killed at its intent, before the mutation");

    // 2. A kill that fails is never abandoned; once it succeeds, the reap ends.
    let made = root.join("b");
    std::fs::create_dir_all(&made).unwrap();
    let (task, pid, _cancel) = bench.start(mkdir_undo(&made));
    let _held = reached(&bench.listener);
    test_hooks::fail_kill(true);
    client::kill_for_shutdown(client::shutdown_cohort());
    std::thread::sleep(REAP_GRACE * 2 + Duration::from_millis(500));
    assert!(!task.is_finished(), "a failed kill keeps the guard");
    assert!(
        proc_state(pid).is_some_and(|s| s != 'Z'),
        "the child still runs"
    );
    test_hooks::fail_kill(false);
    assert!(matches!(
        join(task, Duration::from_secs(5)),
        ReversalResult::Died {
            abandoned: false,
            ..
        }
    ));

    // 3. A reap that began before the mark (a cancel escalated to a kill and
    //    the child did not exit) is bounded once the mark covers it.
    let made = root.join("c");
    std::fs::create_dir_all(&made).unwrap();
    let (task, _pid, cancel) = bench.start(mkdir_undo(&made));
    let _held = reached(&bench.listener);
    test_hooks::stall_reap(true);
    cancel.send(()).unwrap();
    std::thread::sleep(drake::tuning::jobs::CANCEL_GRACE + Duration::from_secs(1));
    assert!(
        !task.is_finished(),
        "killed after the cancel grace, reap stalled"
    );
    let started = Instant::now();
    client::kill_for_shutdown(client::shutdown_cohort());
    assert!(matches!(
        join(task, REAP_GRACE + Duration::from_secs(3)),
        ReversalResult::Died {
            abandoned: true,
            ..
        }
    ));
    assert!(started.elapsed() < REAP_GRACE + Duration::from_secs(2));
    test_hooks::stall_reap(false);

    // 4. Reversals queued for a slot are dequeued by the mark: nothing spawns.
    //    A fresh one folds as a cancel; a retry keeps its fence.
    let slots = drake::ops::jobs::hold_worker_slots();
    let spawned = test_hooks::spawns();
    let mut jobs = JobManager::new();
    let rx = jobs.take_receiver().unwrap();
    let (fresh, retry) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let retry_journal = uuid::Uuid::new_v4();
    let edit = |name: &str| FileEdit::MkDir {
        path: root.join(name),
        created: std::cell::Cell::new(true),
    };
    jobs.spawn_reversal(
        fresh,
        Direction::Undo,
        drake::core::JobKind::Mutate,
        edit("d"),
        None,
    );
    jobs.spawn_reversal(
        retry,
        Direction::Undo,
        drake::core::JobKind::Mutate,
        edit("e"),
        Some(retry_journal),
    );
    std::thread::sleep(Duration::from_millis(200));
    client::kill_for_shutdown(client::shutdown_cohort());
    let mut outcomes = std::collections::HashMap::new();
    for _ in 0..2 {
        let msg = drake::TOKIO
            .block_on(async { tokio::time::timeout(Duration::from_secs(5), rx.recv()).await })
            .expect("dequeued promptly")
            .unwrap();
        let JobMsg::Finished { id, outcome, .. } = msg;
        outcomes.insert(id, outcome);
    }
    drop(slots);
    assert!(
        matches!(
            outcomes.get(&fresh),
            Some(WorkerOutcome::ReversalCancelled { ack: None, .. })
        ),
        "{:?}",
        outcomes.get(&fresh)
    );
    match outcomes.get(&retry) {
        Some(WorkerOutcome::Reverted {
            retry: Some(kept), ..
        }) => assert_eq!(*kept, retry_journal),
        other => panic!("the retry keeps its fence: {other:?}"),
    }
    assert_eq!(test_hooks::spawns(), spawned, "no child spawned");
    assert!(!root.join("d").exists() && !root.join("e").exists());

    // 5. Termination signals to the running child alone (a session stop
    //    reaches it before the parent's own stop has run) change nothing: the
    //    child neither dies nor starts a compensation the parent never asked
    //    for, which the parent would kill as a protocol failure mid-restore.
    //    The parent's own cancel then settles as a clean cancel.
    let made = root.join("f");
    std::fs::create_dir_all(&made).unwrap();
    let (task, pid, cancel) = bench.start(mkdir_undo(&made));
    let mut held = reached(&bench.listener);
    let child = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    for signal in [
        rustix::process::Signal::TERM,
        rustix::process::Signal::INT,
        rustix::process::Signal::HUP,
    ] {
        rustix::process::kill_process(child, signal).unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        proc_state(pid).is_some_and(|s| s != 'Z'),
        "the child died of a termination signal"
    );
    assert!(
        !task.is_finished(),
        "the child reported something on its own"
    );
    cancel.send(()).unwrap();
    // Release the checkpoint (a dropped stream would read as a crash there).
    held.write_all(b"C").unwrap();
    match join(task, Duration::from_secs(10)) {
        ReversalResult::Cancelled { .. } => {}
        other => panic!("expected the parent's cancel to settle cleanly: {other:?}"),
    }
    assert!(made.exists(), "the undo of the mkdir did not remove it");

    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_dir_all(&root);
}
