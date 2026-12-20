use drake::ops::{
    edit::{self, JobKind, Leaf},
    transfer::{self, LeafResult, Progress, TransferOpts},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Per-test hermetic fixture rooted under Cargo's target tmp dir, so runs are
/// isolated and leave nothing behind the build tree. `name` must be unique per
/// test — it is the only thing separating one test's tree from another's.
fn fixture(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    // A stale tree from a prior run would poison assertions; start clean.
    let _ = fs::remove_dir_all(&root);
    let source = root.join("source");
    let dest = root.join("destination");
    let staging = root.join("staging");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&dest).unwrap();
    fs::create_dir_all(&staging).unwrap();
    (source, dest, staging)
}
/// Copy one source, sharing `progress` across every call in the same job. Real
/// Drake uses a single `Progress` per job (`JobManager::spawn` creates it), and the
/// staging slot counter lives on it — a fresh `Progress` per leaf resets the
/// counter to 0, so two overwrites in one job would both stage into slot
/// `000000` and clobber each other. The shared handle is what makes the
/// multi-source cases exercise the real code path.
fn copy(src: &Path, dst: &Path, staging: &Path, progress: &Progress) -> Leaf {
    let opts = TransferOpts {
        allow_overwrite: true,
        ..Default::default()
    };
    match transfer::copy_source(src, dst, opts, staging, progress) {
        LeafResult::Done { dst, provenance } => Leaf {
            src: src.into(),
            dst,
            provenance,
        },
        other => panic!("copy failed: {other:?}"),
    }
}

#[test]
fn single_overwrite_first_undo_restores_original() {
    let (src, dst, staging) = fixture("single");
    fs::write(src.join("a"), b"NEW").unwrap();
    fs::write(dst.join("a"), b"OLD").unwrap();
    let leaf = copy(&src.join("a"), &dst, &staging, &Progress::new());
    edit::rollback_job(JobKind::Copy, &[leaf], &staging).unwrap();
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"OLD");
}

#[test]
fn failed_conflict_preserves_existing_destination() {
    let (src, dst, staging) = fixture("conflict");
    fs::write(src.join("a"), b"NEW").unwrap();
    fs::write(dst.join("a"), b"OLD").unwrap();
    assert!(matches!(
        transfer::copy_source(
            &src.join("a"),
            &dst,
            TransferOpts::default(),
            &staging,
            &Progress::new()
        ),
        LeafResult::Failed { .. }
    ));
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"OLD");
}

#[test]
fn two_overwrites_in_same_job_restore_both_originals() {
    let (src, dst, staging) = fixture("two");
    for (name, old) in [("a", "OLD_A"), ("b", "OLD_B")] {
        fs::write(src.join(name), b"NEW").unwrap();
        fs::write(dst.join(name), old).unwrap();
    }
    let progress = Progress::new();
    let leaves = vec![
        copy(&src.join("a"), &dst, &staging, &progress),
        copy(&src.join("b"), &dst, &staging, &progress),
    ];
    println!("two-source records: {leaves:?}");
    edit::rollback_job(JobKind::Copy, &leaves, &staging).unwrap();
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"OLD_A");
    assert_eq!(fs::read(dst.join("b")).unwrap(), b"OLD_B");
}

#[test]
fn additive_merge_undo_preserves_existing_directory() {
    let (src, dst, staging) = fixture("additive");
    fs::create_dir(src.join("folder")).unwrap();
    fs::create_dir(dst.join("folder")).unwrap();
    fs::write(src.join("folder/new"), b"NEW").unwrap();
    fs::write(dst.join("folder/keep"), b"KEEP").unwrap();
    let leaf = copy(&src.join("folder"), &dst, &staging, &Progress::new());
    println!("additive merge record: {leaf:?}");
    edit::rollback_job(JobKind::Copy, &[leaf], &staging).unwrap();
    assert_eq!(fs::read(dst.join("folder/keep")).unwrap(), b"KEEP");
    assert!(!dst.join("folder/new").exists());
}

#[test]
fn replacement_only_merge_undo_preserves_directory_shape() {
    let (src, dst, staging) = fixture("nested");
    fs::create_dir(src.join("folder")).unwrap();
    fs::create_dir(dst.join("folder")).unwrap();
    fs::write(src.join("folder/a"), b"NEW").unwrap();
    fs::write(dst.join("folder/a"), b"OLD").unwrap();
    fs::write(dst.join("folder/keep"), b"KEEP").unwrap();
    let leaf = copy(&src.join("folder"), &dst, &staging, &Progress::new());
    println!("replacement-only merge record: {leaf:?}");
    edit::rollback_job(JobKind::Copy, &[leaf], &staging).unwrap();
    assert!(
        dst.join("folder").is_dir(),
        "undo replaced the directory with a file"
    );
    assert_eq!(fs::read(dst.join("folder/a")).unwrap(), b"OLD");
    assert_eq!(fs::read(dst.join("folder/keep")).unwrap(), b"KEEP");
}

#[test]
fn overwrite_undo_redo_undo_restores_original_again() {
    let (src, dst, staging) = fixture("redo");
    fs::write(src.join("a"), b"NEW").unwrap();
    fs::write(dst.join("a"), b"OLD").unwrap();
    let leaves = vec![copy(&src.join("a"), &dst, &staging, &Progress::new())];
    edit::rollback_job(JobKind::Copy, &leaves, &staging).unwrap();
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"OLD");
    edit::replay_job(JobKind::Copy, &leaves, &staging).unwrap();
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"NEW");
    edit::rollback_job(JobKind::Copy, &leaves, &staging).unwrap();
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"OLD");
}
