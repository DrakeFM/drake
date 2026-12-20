//! The app's shutdown kill for undo/redo workers, through real `--reversal-job`
//! children. A separate test binary on purpose: the shutdown signal is
//! process-wide, so it must not share a process with other reversal tests.
#![cfg(all(feature = "gui", feature = "test-hooks"))]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use drake::ops::edit::FileEdit;
use drake::ops::jobs::Direction;
use drake::ops::reversal_helper::client::{self, ReversalRequest, ReversalResult};
use drake::ops::transfer::Progress;

const DEADLINE: Duration = Duration::from_secs(30);

/// Accept one child's checkpoint connection and hold it: the child stays
/// blocked inside the reversal until the stream is answered or dropped.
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

fn mkdir_undo(path: &Path, cohort: u64) -> ReversalRequest {
    ReversalRequest {
        id: uuid::Uuid::new_v4(),
        direction: Direction::Undo,
        edit: FileEdit::MkDir {
            path: path.into(),
            created: std::cell::Cell::new(true),
        },
        retry: None,
        cohort,
    }
}

#[test]
fn shutdown_kills_the_covered_cohort_and_spares_a_later_one() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("reversal-shutdown-{}", uuid::Uuid::new_v4()));
    let (made_a, made_b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&made_a).unwrap();
    std::fs::create_dir_all(&made_b).unwrap();
    std::fs::create_dir_all(root.join("xdg")).unwrap();
    // Linux socket paths are short; the target dir may be long.
    let socket = PathBuf::from(format!("/tmp/drake-shutdown-{}.sock", uuid::Uuid::new_v4()));
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let env = || -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        vec![
            ("XDG_DATA_HOME".into(), root.join("xdg").into_os_string()),
            ("DRAKE_TEST_SOCKET".into(), socket.clone().into_os_string()),
            ("DRAKE_TEST_CHECKPOINT".into(), "reversal-intent".into()),
        ]
    };
    let start = |request: ReversalRequest| {
        let env = env();
        // A dropped sender would read as a cancel; keep it for the whole run.
        let (cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        drake::TOKIO.spawn(async move {
            let _cancel_tx = cancel_tx;
            client::run_with_exe(
                env!("CARGO_BIN_EXE_drake").into(),
                env,
                request,
                Arc::new(Progress::new()),
                cancel_rx,
            )
            .await
        })
    };

    // A registers before the deadline starts, but its child only spawns after:
    // the deadline must still cover it.
    let request_a = mkdir_undo(&made_a, client::current_cohort());
    let mark = client::shutdown_cohort();
    let request_b = mkdir_undo(&made_b, client::current_cohort());

    let task_a = start(request_a);
    let _held_a = reached(&listener);
    let task_b = start(request_b);
    let mut held_b = reached(&listener);

    client::kill_for_shutdown(mark);
    let (result_a, _) = drake::TOKIO
        .block_on(async { tokio::time::timeout(DEADLINE, task_a).await })
        .expect("the covered worker is killed")
        .unwrap();
    match &result_a {
        ReversalResult::Died { message, .. } => assert!(message.contains("quit"), "{message}"),
        other => panic!("expected the covered worker killed, got {other:?}"),
    }
    assert!(made_a.exists(), "killed at its intent, before the mutation");

    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !task_b.is_finished(),
        "the later cohort is not covered by this deadline"
    );
    held_b.write_all(b"C").unwrap();
    let (result_b, child_b) = drake::TOKIO
        .block_on(async { tokio::time::timeout(DEADLINE, task_b).await })
        .expect("the spared worker finishes")
        .unwrap();
    assert!(
        matches!(result_b, ReversalResult::Done { .. }),
        "{result_b:?}"
    );
    assert!(!made_b.exists(), "the spared undo completed");
    child_b.ack();

    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_dir_all(&root);
}
