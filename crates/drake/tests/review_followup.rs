//! Failure paths of copy, move and staging and of their undo/redo: an existing
//! destination and every staged backup survive each failure.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use drake::ops::{
    edit::{self, JobKind, Leaf, Provenance},
    staging,
    transfer::{self, LeafResult, Progress, TransferOpts},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("review-followup-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("failed fixture retained at {}", self.0.display());
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn write(path: &Path, contents: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

#[test]
fn source_open_failure_preserves_existing_destination() {
    let f = Fixture::new();
    let src = f.path("src/a");
    let dst = f.path("dst/a");
    write(&src, b"NEW");
    write(&dst, b"OLD");
    fs::set_permissions(&src, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = fs::File::open(&src).is_err();
    if !denied {
        fs::set_permissions(&src, fs::Permissions::from_mode(0o600)).unwrap();
        panic!("this permission-failure test must run without DAC override privileges");
    }
    let result = transfer::copy_source(
        &src,
        &f.path("dst"),
        TransferOpts::default(),
        &f.path("staging"),
        &Progress::new(),
    );
    fs::set_permissions(&src, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(result, LeafResult::Failed { .. }));
    assert_eq!(
        fs::read(&dst).unwrap(),
        b"OLD",
        "failed source open must not delete dst"
    );
}

#[test]
fn redo_refuses_to_overwrite_when_backup_staging_fails() {
    let f = Fixture::new();
    let src = f.path("src");
    let dst = f.path("dst");
    let store = f.path("staging");
    write(&src, b"NEW");
    write(&dst, b"OLD");
    let staged = staging::stage_victim(&store, &dst, "000000".into()).unwrap();
    write(&dst, b"NEW");
    let leaf = Leaf {
        src,
        dst: dst.clone(),
        provenance: Provenance::Replaced { staged },
    };
    edit::rollback_job(JobKind::Copy, std::slice::from_ref(&leaf), &store).unwrap();
    // An ordinary file at the staging-dir path makes restaging fail on every UID.
    fs::remove_dir(&store).unwrap();
    fs::write(&store, b"not a directory").unwrap();
    let result = edit::replay_job(JobKind::Copy, &[leaf], &store);
    assert!(
        result.is_err(),
        "redo must propagate backup failure, got {result:?}"
    );
    assert_eq!(fs::read(&dst).unwrap(), b"OLD");
}

fn copied_leaf(f: &Fixture) -> Leaf {
    match transfer::copy_source(
        &f.path("src/tree"),
        &f.path("dst"),
        TransferOpts {
            allow_overwrite: true,
            ..Default::default()
        },
        &f.path("staging"),
        &Progress::new(),
    ) {
        LeafResult::Done { dst, provenance } => Leaf {
            src: f.path("src/tree"),
            dst,
            provenance,
        },
        other => panic!("fixture copy failed: {other:?}"),
    }
}

#[test]
fn move_merge_undo_handles_created_directories_and_children() {
    let f = Fixture::new();
    write(&f.path("src/tree/sub/a"), b"MOVED");
    write(&f.path("dst/tree/keep"), b"KEEP");
    let leaf = copied_leaf(&f);
    // Model the copy-then-delete move state using real transfer provenance.
    fs::remove_dir_all(f.path("src/tree")).unwrap();
    edit::rollback_job(JobKind::Move, &[leaf], &f.path("staging")).unwrap();
    assert_eq!(fs::read(f.path("src/tree/sub/a")).unwrap(), b"MOVED");
    assert_eq!(fs::read(f.path("dst/tree/keep")).unwrap(), b"KEEP");
    assert!(!f.path("dst/tree/sub").exists());
}

#[test]
fn move_merge_undo_restores_overwriting_source_contents_too() {
    let f = Fixture::new();
    write(&f.path("src/tree/a"), b"MOVED");
    write(&f.path("dst/tree/a"), b"OLD");
    let leaf = copied_leaf(&f);
    fs::remove_dir_all(f.path("src/tree")).unwrap();
    edit::rollback_job(JobKind::Move, &[leaf], &f.path("staging")).unwrap();
    assert_eq!(fs::read(f.path("src/tree/a")).unwrap(), b"MOVED");
    assert_eq!(fs::read(f.path("dst/tree/a")).unwrap(), b"OLD");
}

#[test]
fn real_move_merge_survives_two_undo_cycles() {
    let f = Fixture::new();
    write(&f.path("src/tree/sub/a"), b"ADDED");
    write(&f.path("src/tree/replaced"), b"MOVED");
    write(&f.path("dst/tree/replaced"), b"OLD");
    write(&f.path("dst/tree/keep"), b"KEEP");
    let store = f.path("staging");
    let leaf = match transfer::move_source(
        &f.path("src/tree"),
        &f.path("dst"),
        TransferOpts {
            allow_overwrite: true,
            ..Default::default()
        },
        &store,
        &Progress::new(),
    ) {
        LeafResult::Done { dst, provenance } => Leaf {
            src: f.path("src/tree"),
            dst,
            provenance,
        },
        other => panic!("move failed: {other:?}"),
    };
    for cycle in 0..2 {
        assert!(!leaf.src.exists());
        edit::rollback_job(JobKind::Move, std::slice::from_ref(&leaf), &store).unwrap();
        assert_eq!(fs::read(f.path("src/tree/sub/a")).unwrap(), b"ADDED");
        assert_eq!(fs::read(f.path("src/tree/replaced")).unwrap(), b"MOVED");
        assert_eq!(fs::read(f.path("dst/tree/replaced")).unwrap(), b"OLD");
        assert_eq!(fs::read(f.path("dst/tree/keep")).unwrap(), b"KEEP");
        assert!(!f.path("dst/tree/sub").exists());
        if cycle == 0 {
            edit::replay_job(JobKind::Move, std::slice::from_ref(&leaf), &store).unwrap();
        }
    }
}

#[test]
fn staging_slot_conflict_preserves_both_files() {
    let f = Fixture::new();
    write(&f.path("staging/000000"), b"BACKUP");
    write(&f.path("victim"), b"VICTIM");
    assert!(staging::stage_victim(&f.path("staging"), &f.path("victim"), "000000".into()).is_err());
    assert_eq!(fs::read(f.path("staging/000000")).unwrap(), b"BACKUP");
    assert_eq!(fs::read(f.path("victim")).unwrap(), b"VICTIM");
}

#[test]
fn failed_second_redo_backup_restores_first_victim() {
    let f = Fixture::new();
    write(&f.path("src/tree/a"), b"NEW A");
    write(&f.path("src/tree/b"), b"NEW B");
    write(&f.path("dst/tree/a"), b"OLD A");
    write(&f.path("dst/tree/b"), b"OLD B");
    let leaf = copied_leaf(&f);
    let store = f.path("staging");
    edit::rollback_job(JobKind::Copy, std::slice::from_ref(&leaf), &store).unwrap();
    let Provenance::Merged { staged, .. } = &leaf.provenance else {
        panic!("expected merge");
    };
    assert_eq!(staged.len(), 2);
    let first = staged[0].victim.clone();
    let original = fs::read(&first).unwrap();
    fs::remove_file(&staged[1].victim).unwrap();
    assert!(edit::replay_job(JobKind::Copy, &[leaf], &store).is_err());
    assert_eq!(fs::read(first).unwrap(), original);
}

#[test]
fn missing_redo_source_does_not_park_restored_victim() {
    let f = Fixture::new();
    write(&f.path("src/tree/a"), b"NEW");
    write(&f.path("dst/tree/a"), b"OLD");
    let leaf = copied_leaf(&f);
    let store = f.path("staging");
    edit::rollback_job(JobKind::Copy, std::slice::from_ref(&leaf), &store).unwrap();
    fs::remove_dir_all(&leaf.src).unwrap();
    assert!(edit::replay_job(JobKind::Copy, &[leaf], &store).is_err());
    assert_eq!(fs::read(f.path("dst/tree/a")).unwrap(), b"OLD");
}

#[test]
fn cleanup_retry_preserves_restored_directory_children() {
    let f = Fixture::new();
    let dst = f.path("dst");
    let child = dst.join("child");
    let store = f.path("staging");
    write(&child, b"OLD");
    let staged = staging::stage_victim(&store, &dst, "000000".into()).unwrap();
    write(&child, b"NEW");
    let leaf = Leaf {
        src: f.path("src"),
        dst: dst.clone(),
        provenance: Provenance::Cleanup {
            staged: vec![staged],
            added: vec![dst, child.clone()],
        },
    };
    for _ in 0..2 {
        edit::rollback_job(JobKind::Copy, std::slice::from_ref(&leaf), &store).unwrap();
        assert_eq!(fs::read(&child).unwrap(), b"OLD");
    }
}

#[test]
fn replaced_move_undo_conflict_keeps_both_data_and_backup_for_retry() {
    let f = Fixture::new();
    let src = f.path("src/a");
    let dst = f.path("dst/a");
    let store = f.path("staging");
    write(&src, b"MOVED");
    write(&dst, b"OLD");
    let leaf = match transfer::move_source(
        &src,
        &f.path("dst"),
        TransferOpts {
            allow_overwrite: true,
            ..Default::default()
        },
        &store,
        &Progress::new(),
    ) {
        LeafResult::Done { dst, provenance } => Leaf {
            src: src.clone(),
            dst,
            provenance,
        },
        other => panic!("move failed: {other:?}"),
    };
    write(&src, b"RECREATED");
    assert!(edit::rollback_job(JobKind::Move, std::slice::from_ref(&leaf), &store).is_err());
    assert_eq!(fs::read(&src).unwrap(), b"RECREATED");
    assert_eq!(fs::read(&dst).unwrap(), b"MOVED");
    let Provenance::Replaced { staged } = &leaf.provenance else {
        panic!("expected replacement");
    };
    assert_eq!(fs::read(staged.blob_path(&store)).unwrap(), b"OLD");
    fs::remove_file(&src).unwrap();
    edit::rollback_job(JobKind::Move, &[leaf], &store).unwrap();
    assert_eq!(fs::read(&src).unwrap(), b"MOVED");
    assert_eq!(fs::read(&dst).unwrap(), b"OLD");
}

/// End-to-end tests of the `--transfer-job` killable child, driving the real
/// subprocess boundary against the freshly built `drake` binary. Fault
/// injection (a wedged syscall) can't cross a process boundary, so those cases
/// live in the in-process unit tests (`drake_fsio::ops::transfer_helper::child`);
/// here we prove the wire, the cancel path, the commit-but-die handshake, and
/// journal recovery after a real kill.
///
/// Gated on `gui`: these spawn the `drake` binary via `CARGO_BIN_EXE_drake`, and
/// that binary requires the `gui` feature. The crash cases included below also
/// need `test-hooks`: `cargo test -p drake --no-default-features --features
/// gui,test-hooks --test review_followup`.
#[cfg(feature = "gui")]
mod transfer_child {
    use super::{write, Fixture};
    use drake::core::{ConflictPolicy, JobKind};
    use drake::ops::transfer::Progress;
    use drake::ops::transfer_helper::client::{self, TransferRequest, TransferResult};
    use std::sync::Arc;

    fn exe() -> std::path::PathBuf {
        env!("CARGO_BIN_EXE_drake").into()
    }

    /// The child's env, pinned so its recovery journals land inside `f`'s scratch
    /// dir (auto-removed on `Fixture` drop) instead of the developer's real
    /// `~/.local/share/drake/jobs`. Applied per-spawn, so parallel tests are
    /// isolated without touching the process-global env.
    fn child_env(f: &Fixture) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        let data = f.path("xdg-data");
        std::fs::create_dir_all(&data).unwrap();
        vec![("XDG_DATA_HOME".into(), data.into_os_string())]
    }

    fn request(
        id: uuid::Uuid,
        kind: JobKind,
        sources: Vec<std::path::PathBuf>,
        dest: std::path::PathBuf,
    ) -> TransferRequest {
        TransferRequest {
            id,
            kind,
            sources,
            dest,
            conflict: ConflictPolicy::KeepBoth,
            cohort: None,
        }
    }

    /// Drive a child to completion with no cancel, acking on success.
    fn run_to_end(f: &Fixture, req: TransferRequest) -> TransferResult {
        let (_cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (result, child) = drake::TOKIO.block_on(client::run_with_exe(
            exe(),
            child_env(f),
            req,
            Arc::new(Progress::new()),
            cancel_rx,
        ));
        child.ack();
        result
    }

    #[test]
    fn copy_through_child_commits_and_is_undoable() {
        let f = Fixture::new();
        let src = f.path("src/a.txt");
        write(&src, b"hello");
        let dest = f.path("dst");
        std::fs::create_dir_all(&dest).unwrap();

        let id = uuid::Uuid::new_v4();
        match run_to_end(
            &f,
            request(id, JobKind::Copy, vec![src.clone()], dest.clone()),
        ) {
            TransferResult::Ok {
                committed, leaves, ..
            } => {
                assert_eq!(committed, vec![dest.join("a.txt")]);
                assert_eq!(leaves.len(), 1);
                assert_eq!(leaves[0].dst, dest.join("a.txt"));
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"hello");
    }

    #[test]
    fn move_through_child_removes_source() {
        let f = Fixture::new();
        let src = f.path("src/m.txt");
        write(&src, b"x");
        let dest = f.path("dst");
        std::fs::create_dir_all(&dest).unwrap();

        assert!(matches!(
            run_to_end(
                &f,
                request(
                    uuid::Uuid::new_v4(),
                    JobKind::Move,
                    vec![src.clone()],
                    dest.clone()
                )
            ),
            TransferResult::Ok { .. }
        ));
        assert!(!src.exists());
        assert_eq!(std::fs::read(dest.join("m.txt")).unwrap(), b"x");
    }

    #[test]
    fn delete_through_child_removes_and_reports_each_entry() {
        let f = Fixture::new();
        let a = f.path("a.txt");
        let b = f.path("b.txt");
        write(&a, b"a");
        write(&b, b"b");

        match run_to_end(
            &f,
            request(
                uuid::Uuid::new_v4(),
                JobKind::Delete,
                vec![a.clone(), b.clone()],
                f.path("."),
            ),
        ) {
            TransferResult::Ok { committed, .. } => assert_eq!(committed.len(), 2),
            other => panic!("expected Ok, got {other:?}"),
        }
        assert!(!a.exists() && !b.exists());
    }

    #[test]
    fn cancel_before_start_commits_nothing() {
        let f = Fixture::new();
        let src = f.path("src/a.txt");
        write(&src, b"hello");
        let dest = f.path("dst");
        std::fs::create_dir_all(&dest).unwrap();

        // Fire cancel immediately, before the child gets going.
        let (cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let _ = cancel_tx.send(());
        let (result, child) = drake::TOKIO.block_on(client::run_with_exe(
            exe(),
            child_env(&f),
            request(
                uuid::Uuid::new_v4(),
                JobKind::Copy,
                vec![src.clone()],
                dest.clone(),
            ),
            Arc::new(Progress::new()),
            cancel_rx,
        ));
        child.ack();
        // Either Cancelled (child saw the flag first) or Ok (it won the race on a
        // tiny file). If it committed, the file exists; if cancelled, it must not.
        match result {
            TransferResult::Cancelled => assert!(!dest.join("a.txt").exists()),
            TransferResult::Ok { .. } => assert!(dest.join("a.txt").exists()),
            TransferResult::Failed { message, .. } => panic!("unexpected failure: {message}"),
            TransferResult::Detached(_) => panic!("detached without a request"),
        }
        // The source is never touched by a copy regardless.
        assert_eq!(std::fs::read(&src).unwrap(), b"hello");
    }

    #[test]
    fn success_without_ack_leaves_journal_for_recovery() {
        // If the parent never acks (it crashed before folding the undo entry), the
        // child must leave the journal on disk so the recovery scan can reconcile
        // it — journal-absent must imply acked.
        let f = Fixture::new();
        let src = f.path("src/a.txt");
        write(&src, b"hello");
        let dest = f.path("dst");
        std::fs::create_dir_all(&dest).unwrap();

        let id = uuid::Uuid::new_v4();
        let env = child_env(&f);
        let (_cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (result, child) = drake::TOKIO.block_on(client::run_with_exe(
            exe(),
            env.clone(),
            request(id, JobKind::Copy, vec![src.clone()], dest.clone()),
            Arc::new(Progress::new()),
            cancel_rx,
        ));
        assert!(matches!(result, TransferResult::Ok { .. }));
        // Drop the ack handle WITHOUT acking → the child's stdin closes, it
        // abandons the latch and exits, keeping the journal.
        drop(child);

        // The journal for this id must survive (the child kept it because it was
        // never acked). It lives under the child's pinned $XDG_DATA_HOME (inside
        // the fixture), so read that back — never the developer's real dir.
        let data = &env[0].1;
        let journal = std::path::Path::new(data)
            .join("drake/jobs")
            .join(format!("{id}.journal"));
        // Give the child a beat to exit and flush.
        for _ in 0..50 {
            if journal.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            journal.exists(),
            "an un-acked committed job must keep its journal for recovery"
        );
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"hello");
        // It was written before `Done`, so recovery can name the job completed.
        let bytes = std::fs::read(&journal).unwrap();
        assert!(
            bytes.ends_with(b"done\0\0"),
            "journal does not end in a done record: {:?}",
            String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(64)..])
        );
    }
    include!("support/crash_cases.rs");
}

/// The undo/redo reversal runs in the killable `--reversal-job` child. These
/// drive the real binary through `reversal_helper::client`, proving the wire,
/// child, Ack, retire and engine-split path end to end. Gated on `gui`, like
/// `transfer_child`.
#[cfg(feature = "gui")]
mod reversal_child {
    use super::Fixture;
    use drake::ops::edit::FileEdit;
    use drake::ops::history::Breakage;
    use drake::ops::jobs::Direction;
    use drake::ops::reversal_helper::client::{self, ReversalRequest, ReversalResult};
    use drake::ops::transfer::Progress;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn exe() -> std::path::PathBuf {
        env!("CARGO_BIN_EXE_drake").into()
    }

    /// Pin the child's recovery journals into `f`'s scratch dir (auto-removed on
    /// drop) instead of the developer's real `~/.local/share`.
    fn child_env(f: &Fixture) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        let data = f.path("xdg-data");
        std::fs::create_dir_all(&data).unwrap();
        vec![("XDG_DATA_HOME".into(), data.into_os_string())]
    }

    fn jobs_dir(f: &Fixture) -> std::path::PathBuf {
        f.path("xdg-data").join("drake/jobs")
    }

    #[test]
    fn undo_through_child_removes_dir_and_retires_journal() {
        let f = Fixture::new();
        let dir = f.path("made");
        std::fs::create_dir_all(&dir).unwrap();
        let id = uuid::Uuid::new_v4();
        let edit = FileEdit::MkDir {
            path: dir.clone(),
            created: std::cell::Cell::new(true),
        };
        let req = ReversalRequest {
            id,
            direction: Direction::Undo,
            edit,
            retry: None,
            cohort: 0,
        };

        let (_cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (result, child) = drake::TOKIO.block_on(client::run_with_exe(
            exe(),
            child_env(&f),
            req,
            Arc::new(Progress::new()),
            cancel_rx,
        ));
        match &result {
            ReversalResult::Done {
                breakage, retry, ..
            } => {
                assert_eq!(*breakage, Breakage::None);
                assert!(retry.is_none(), "a committed reversal is settled");
            }
            other => panic!("expected Done, got {other:?}"),
        }
        // The reversal's filesystem effect is durable before Done is sent.
        assert!(
            !dir.exists(),
            "undo of mkdir removed the directory through the child"
        );

        // Ack → the child retires the settled journal and exits.
        child.ack();
        let journal = jobs_dir(&f).join(format!("{id}.journal"));
        let end = Instant::now() + Duration::from_secs(5);
        while journal.exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !journal.exists(),
            "an acked settled reversal must retire its journal"
        );
    }

    /// The child's pre-scan totals and transferred counters reach the parent's
    /// `Progress`, and its final snapshot lands before `Done`.
    #[test]
    fn redo_through_child_mirrors_progress_into_parent() {
        let f = Fixture::new();
        let src = f.path("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a"), vec![1u8; 64 * 1024]).unwrap();
        std::fs::write(src.join("sub/b"), vec![2u8; 3000]).unwrap();
        let edit = FileEdit::Job {
            kind: drake::ops::edit::JobKind::Copy,
            leaves: vec![drake::ops::edit::Leaf::created(src, f.path("dst"))],
            staging: f.path("staging"),
            shelf: vec![],
        };
        let req = ReversalRequest {
            id: uuid::Uuid::new_v4(),
            direction: Direction::Redo,
            edit,
            retry: None,
            cohort: 0,
        };
        let progress = Arc::new(Progress::new());
        let (_cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (result, child) = drake::TOKIO.block_on(client::run_with_exe(
            exe(),
            child_env(&f),
            req,
            progress.clone(),
            cancel_rx,
        ));
        assert!(
            matches!(
                result,
                ReversalResult::Done {
                    breakage: Breakage::None,
                    ..
                }
            ),
            "{result:?}"
        );
        assert!(progress.scan_done());
        assert!(
            !progress.preparing(),
            "transfer phase after the last backup"
        );
        assert_eq!(
            (progress.total_bytes(), progress.total_items()),
            (64 * 1024 + 3000, 2)
        );
        assert_eq!((progress.bytes(), progress.items()), (64 * 1024 + 3000, 2));
        child.ack();
    }

    #[test]
    fn metadata_undo_through_child_reports_no_total() {
        let f = Fixture::new();
        let dir = f.path("made");
        std::fs::create_dir_all(&dir).unwrap();
        let edit = FileEdit::MkDir {
            path: dir.clone(),
            created: std::cell::Cell::new(true),
        };
        let req = ReversalRequest {
            id: uuid::Uuid::new_v4(),
            direction: Direction::Undo,
            edit,
            retry: None,
            cohort: 0,
        };
        let progress = Arc::new(Progress::new());
        let (_cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (result, child) = drake::TOKIO.block_on(client::run_with_exe(
            exe(),
            child_env(&f),
            req,
            progress.clone(),
            cancel_rx,
        ));
        assert!(matches!(result, ReversalResult::Done { .. }), "{result:?}");
        assert!(progress.scan_done());
        assert!(
            progress.preparing(),
            "no measurable total mirrors as indeterminate"
        );
        assert_eq!((progress.total_bytes(), progress.total_items()), (0, 0));
        assert!(!dir.exists());
        child.ack();
    }

    /// A worker panic must emit `Failed` and exit without parking on `Ack` — the
    /// parent reaps a failure without acking, so a park would deadlock both sides
    /// (no cancellation deadline is armed here). A deadlock hangs forever, so the
    /// bounded timeout turns a regression into a fast failure rather than a hang.
    #[test]
    fn panicking_child_does_not_deadlock_on_ack() {
        let f = Fixture::new();
        std::fs::create_dir_all(f.path("made")).unwrap();
        let id = uuid::Uuid::new_v4();
        let edit = FileEdit::MkDir {
            path: f.path("made"),
            created: std::cell::Cell::new(true),
        };
        let req = ReversalRequest {
            id,
            direction: Direction::Undo,
            edit,
            retry: None,
            cohort: 0,
        };
        let mut env = child_env(&f);
        env.push(("DRAKE_TEST_REVERSAL_PANIC".into(), "1".into()));
        let (_cancel_tx, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (result, _child) = drake::TOKIO
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    client::run_with_exe(exe(), env, req, Arc::new(Progress::new()), cancel_rx),
                )
                .await
            })
            .expect("a panicking child must not deadlock the parent");
        // The panic fires before `Log::begin`: no journal exists to retry, and the
        // edit stays in history.
        assert!(
            matches!(
                result,
                ReversalResult::Failed {
                    retry: None,
                    edit: Some(_),
                    ..
                }
            ),
            "a child that panicked before its journal reports Failed without a retry, got {result:?}"
        );
    }
}

/// Worker completion only; run in release with --ignored --nocapture.
/// Includes copy publication and a same-device move of the resulting tree.
#[test]
#[ignore = "opt-in release timing; not a latency gate"]
fn directory_durability_worker_timing() {
    let mut copies = Vec::new();
    let mut moves = Vec::new();
    for _ in 0..7 {
        let f = Fixture::new();
        let source = f.path("src/tree");
        let dest = f.path("dst");
        let moved = f.path("moved");
        fs::create_dir_all(&dest).unwrap();
        fs::create_dir_all(&moved).unwrap();
        for i in 0..64 {
            write(&source.join(format!("file-{i}")), &[42; 4096]);
        }
        let t = std::time::Instant::now();
        let result = transfer::copy_source(
            &source,
            &dest,
            TransferOpts::default(),
            &f.path("copy-store"),
            &Progress::new(),
        );
        copies.push(t.elapsed().as_secs_f64() * 1000.0);
        assert!(matches!(result, LeafResult::Done { .. }));
        let t = std::time::Instant::now();
        let result = transfer::move_source(
            &dest.join("tree"),
            &moved,
            TransferOpts::default(),
            &f.path("move-store"),
            &Progress::new(),
        );
        moves.push(t.elapsed().as_secs_f64() * 1000.0);
        assert!(matches!(result, LeafResult::Done { .. }));
        assert_eq!(fs::read(moved.join("tree/file-63")).unwrap(), [42; 4096]);
    }
    copies.sort_by(f64::total_cmp);
    moves.sort_by(f64::total_cmp);
    eprintln!("directory durability: 64 x 4096-byte files, 7 warm samples; copy median {:.3} ms; same-device move median {:.3} ms", copies[3], moves[3]);
}
