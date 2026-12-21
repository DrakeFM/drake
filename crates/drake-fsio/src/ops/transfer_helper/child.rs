use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

use crate::ops::edit::{self, Leaf};
#[cfg(test)]
use crate::ops::recovery;
use crate::ops::recovery::RecoveryLog;
use crate::ops::transfer::{self, LeafResult, Progress, TransferOpts};
use drake_core::command::{ConflictPolicy, JobKind};

use super::wire::{Command, Event};

const TICK: Duration = crate::tuning::jobs::PROGRESS_TICK;

struct Job {
    id: Uuid,
    kind: JobKind,
    sources: Vec<PathBuf>,
    dest: PathBuf,
    conflict: ConflictPolicy,
}

#[derive(Clone, Copy)]
struct TransferFns {
    copy: TransferFn,
    r#move: TransferFn,
}

enum Outcome {
    Ok {
        committed: Vec<PathBuf>,
        leaves: Vec<Leaf>,
        staging: PathBuf,
        journal: Option<RecoveryLog>,
    },
    Cancelled {
        recovery_retained: bool,
    },
    Failed {
        message: String,
        recovery_retained: bool,
    },
}

fn opts_for(conflict: ConflictPolicy) -> TransferOpts {
    match conflict {
        ConflictPolicy::KeepBoth => TransferOpts {
            rename_on_conflict: true,
            ..TransferOpts::default()
        },
        ConflictPolicy::Overwrite => TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        },
        ConflictPolicy::Skip => TransferOpts::default(),
    }
}

/// True when `Skip` leaves `src` alone because its name already exists in `dest`.
fn skips_existing(conflict: ConflictPolicy, src: &Path, dest: &Path) -> bool {
    conflict == ConflictPolicy::Skip
        && src
            .file_name()
            .is_some_and(|name| std::fs::symlink_metadata(dest.join(name)).is_ok())
}

pub fn run() -> i32 {
    drake_core::stop::ignore_termination();
    #[cfg(feature = "test-hooks")]
    super::super::crash_test::enable();
    // `StdinLock` is not `Send`; keep the `Send` handle across the thread boundary.
    let stdin = std::io::stdin();
    let start = {
        let mut lock = stdin.lock();
        match Command::read(&mut lock) {
            Ok(Some(cmd @ Command::Start { .. })) => cmd,
            Ok(Some(_)) => return emit_startup_error("first transfer-job frame was not Start"),
            Ok(None) => return emit_startup_error("transfer-job received no request"),
            Err(e) => return emit_startup_error(&format!("cannot read transfer-job request: {e}")),
        }
    };
    let Command::Start {
        id,
        kind,
        sources,
        dest,
        conflict,
    } = start
    else {
        unreachable!("matched Start above");
    };

    #[cfg(feature = "test-hooks")]
    super::super::crash_test::enable_job(id);
    let job = Job {
        id,
        kind,
        sources,
        dest,
        conflict,
    };
    let fns = TransferFns {
        copy: transfer::copy_source_journaled,
        r#move: transfer::move_source_journaled,
    };
    run_job(&job, stdin, fns)
}

fn emit_startup_error(msg: &str) -> i32 {
    let mut out = std::io::stdout().lock();
    let _ = Event::Failed {
        message: msg.into(),
        recovery_retained: false,
    }
    .write(&mut out);
    let _ = out.flush();
    0
}

fn run_job(job: &Job, mut stdin: impl Read + Send + 'static, fns: TransferFns) -> i32 {
    let progress = Arc::new(Progress::new());
    let ack = Arc::new(AckLatch::new());

    let (ev_tx, ev_rx) = mpsc::channel::<Event>();
    let writer = std::thread::spawn(move || {
        let mut out = std::io::stdout().lock();
        while let Ok(ev) = ev_rx.recv() {
            #[cfg(feature = "test-hooks")]
            let terminal = matches!(&ev, Event::Done { .. });
            if ev.write(&mut out).is_err() {
                break;
            }
            #[cfg(feature = "test-hooks")]
            if terminal {
                super::super::crash_test::hit("transfer-done", Path::new(""));
            }
        }
    });

    {
        let progress = progress.clone();
        let ack = ack.clone();
        std::thread::spawn(move || loop {
            match Command::read(&mut stdin) {
                Ok(Some(Command::Cancel)) => {
                    progress.request_cancel();
                    #[cfg(feature = "test-hooks")]
                    super::super::crash_test::signal("cancel-received");
                }
                Ok(Some(Command::Ack)) => ack.signal(),
                Ok(Some(Command::Start { .. })) => {}
                Ok(None) | Err(_) => {
                    progress.request_cancel();
                    #[cfg(feature = "test-hooks")]
                    super::super::crash_test::signal("parent-closed");
                    ack.abandon();
                    break;
                }
            }
        });
    }

    let done = Arc::new(AtomicBool::new(false));
    let ticker = {
        let progress = progress.clone();
        let done = done.clone();
        let ev_tx = ev_tx.clone();
        std::thread::spawn(move || {
            let mut last = (u64::MAX, u64::MAX);
            while !done.load(Ordering::Relaxed) {
                let snap = (progress.bytes(), progress.items() as u64);
                if snap != last {
                    let _ = ev_tx.send(Event::Progress {
                        bytes: snap.0,
                        items: snap.1,
                    });
                    last = snap;
                }
                std::thread::sleep(TICK);
            }
        })
    };

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_loop(job, &progress, &ev_tx, fns)
    }))
    .unwrap_or_else(|panic| {
        let what = panic
            .downcast_ref::<&str>()
            .map(std::string::ToString::to_string)
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".into());
        Outcome::Failed {
            message: crate::ops::messages::msg_transfer_child_panicked(&what),
            recovery_retained: true,
        }
    });

    done.store(true, Ordering::Relaxed);
    let _ = ev_tx.send(Event::Progress {
        bytes: progress.bytes(),
        items: progress.items() as u64,
    });

    let code = finish(outcome, job.id, job.kind, &ack, &ev_tx);

    drop(ev_tx);
    let _ = ticker.join();
    let _ = writer.join();
    code
}

fn finish(
    outcome: Outcome,
    _id: Uuid,
    _kind: JobKind,
    ack: &AckLatch,
    ev_tx: &mpsc::Sender<Event>,
) -> i32 {
    match outcome {
        Outcome::Ok {
            committed,
            leaves,
            staging,
            mut journal,
        } => {
            if let Some(journal) = journal.as_mut() {
                if let Err(e) = journal.record_done() {
                    eprintln!("completed transfer: cannot record completion: {e}");
                }
            }
            let _ = ev_tx.send(Event::Done {
                committed,
                leaves,
                staging: staging.clone(),
            });
            if ack.wait() {
                if let Some(journal) = journal {
                    if let Err(e) = journal.finish() {
                        eprintln!("committed transfer recovery cleanup pending: {e}");
                    }
                }
            }
            0
        }
        Outcome::Cancelled { recovery_retained } => {
            let _ = ev_tx.send(Event::Cancelled { recovery_retained });
            0
        }
        Outcome::Failed {
            message,
            recovery_retained,
        } => {
            let _ = ev_tx.send(Event::Failed {
                message,
                recovery_retained,
            });
            0
        }
    }
}

type TransferFn = fn(
    &Path,
    &Path,
    TransferOpts,
    &Path,
    &Progress,
    &std::cell::RefCell<RecoveryLog>,
) -> LeafResult;

fn run_loop(
    job: &Job,
    progress: &Progress,
    ev_tx: &mpsc::Sender<Event>,
    fns: TransferFns,
) -> Outcome {
    match job.kind {
        JobKind::Copy => run_transfer(job, edit::JobKind::Copy, progress, ev_tx, fns.copy),
        JobKind::Move => run_transfer(job, edit::JobKind::Move, progress, ev_tx, fns.r#move),
        JobKind::Delete => run_delete(&job.sources, progress, ev_tx),
        JobKind::Trash | JobKind::Mutate => Outcome::Failed {
            message: format!("transfer-job child cannot run {:?}", job.kind),
            recovery_retained: false,
        },
    }
}

fn run_transfer(
    job: &Job,
    edit_kind: edit::JobKind,
    progress: &Progress,
    ev_tx: &mpsc::Sender<Event>,
    transfer_fn: TransferFn,
) -> Outcome {
    let opts = opts_for(job.conflict);
    let log = RecoveryLog::begin(job.id, job.kind);
    if let Err(message) = log.ensure_ready() {
        return Outcome::Failed {
            message,
            recovery_retained: false,
        };
    }
    let staging = log.staging_dir();
    let log = std::cell::RefCell::new(log);
    let mut committed = Vec::new();
    let mut leaves = Vec::new();
    for (index, src) in job.sources.iter().enumerate() {
        // Checked per leaf, here in the child, so the window's command handler stats
        // nothing; skipping keeps every later leaf's index.
        if skips_existing(job.conflict, src, &job.dest) {
            continue;
        }
        match transfer_fn(src, &job.dest, opts, &staging, progress, &log) {
            LeafResult::Done { dst, provenance } => {
                let leaf = Leaf {
                    src: src.clone(),
                    dst: dst.clone(),
                    provenance,
                };
                let recorded = log.borrow_mut().record_leaf(&leaf);
                leaves.push(leaf);
                committed.push(dst);
                if let Err(e) = recorded {
                    let (retained, suffix) =
                        rollback(log.into_inner(), &staging, edit_kind, &leaves, &[]);
                    return Outcome::Failed {
                        message: format!("cannot record recovery: {e}{suffix}"),
                        recovery_retained: retained,
                    };
                }
                // Sent only once the leaf is durable.
                // `sources` was decoded with a u32 count, so every index fits.
                #[allow(clippy::cast_possible_truncation)]
                let index = index as u32;
                let _ = ev_tx.send(Event::LeafCommitted { index });
                #[cfg(feature = "test-hooks")]
                super::super::crash_test::hit("leaf-committed", src);
            }
            LeafResult::Cancelled { residual } => {
                let (retained, suffix) =
                    rollback(log.into_inner(), &staging, edit_kind, &leaves, &residual);
                return if retained {
                    Outcome::Failed {
                        message: format!("Cancellation cleanup failed{suffix}"),
                        recovery_retained: true,
                    }
                } else {
                    Outcome::Cancelled {
                        recovery_retained: false,
                    }
                };
            }
            LeafResult::Failed { message, residual } => {
                let (retained, suffix) =
                    rollback(log.into_inner(), &staging, edit_kind, &leaves, &residual);
                return Outcome::Failed {
                    message: format!("{message}{suffix}"),
                    recovery_retained: retained,
                };
            }
        }
    }
    Outcome::Ok {
        committed,
        leaves,
        staging,
        journal: Some(log.into_inner()),
    }
}

fn rollback(
    mut log: RecoveryLog,
    staging: &Path,
    kind: edit::JobKind,
    leaves: &[Leaf],
    residual: &[Leaf],
) -> (bool, String) {
    let mut journal_error = None;
    for leaf in residual {
        if let Err(e) = log.record_leaf(leaf) {
            journal_error = Some(e);
        }
    }
    if let Some(e) = journal_error {
        return (
            true,
            format!(
                "; cannot journal unfinished work: {e}; staging retained at {}",
                staging.display()
            ),
        );
    }
    match edit::rollback_job(kind, leaves, staging) {
        Ok(()) if residual.is_empty() => match log.finish_rolled_back() {
            Ok(()) => (false, String::new()),
            Err(e) => (true, format!("; rollback recovery cleanup pending: {e}")),
        },
        Ok(()) => {
            tracing::warn!(
                "rollback of committed leaves ok but {} victim(s) left unrestored; keeping recovery journal + staging",
                residual.len()
            );
            (
                true,
                "; rollback incomplete; remaining work saved for recovery".into(),
            )
        }
        Err(e) => {
            tracing::warn!("rollback incomplete, keeping recovery journal + staging: {e}");
            (
                true,
                format!("; rollback incomplete; recovery retained: {e}"),
            )
        }
    }
}

fn run_delete(sources: &[PathBuf], progress: &Progress, ev_tx: &mpsc::Sender<Event>) -> Outcome {
    let mut committed = Vec::new();
    for (index, p) in sources.iter().enumerate() {
        match transfer::delete_path(p, progress) {
            LeafResult::Done { dst, .. } => {
                committed.push(dst);
                // `sources` was decoded with a u32 count, so every index fits.
                #[allow(clippy::cast_possible_truncation)]
                let index = index as u32;
                let _ = ev_tx.send(Event::LeafCommitted { index });
            }
            LeafResult::Cancelled { .. } => {
                return Outcome::Cancelled {
                    recovery_retained: false,
                }
            }
            LeafResult::Failed { message, .. } => {
                return Outcome::Failed {
                    message,
                    recovery_retained: false,
                }
            }
        }
    }
    Outcome::Ok {
        committed,
        leaves: Vec::new(),
        staging: PathBuf::new(),
        journal: None,
    }
}

struct AckLatch {
    mutex: std::sync::Mutex<AckState>,
    cvar: std::sync::Condvar,
}

#[derive(Clone, Copy, PartialEq)]
enum AckState {
    Waiting,
    Acked,
    Abandoned,
}

impl AckLatch {
    fn new() -> Self {
        Self {
            mutex: std::sync::Mutex::new(AckState::Waiting),
            cvar: std::sync::Condvar::new(),
        }
    }
    fn signal(&self) {
        let mut s = self.mutex.lock().unwrap();
        if *s == AckState::Waiting {
            *s = AckState::Acked;
        }
        self.cvar.notify_all();
    }
    fn abandon(&self) {
        let mut s = self.mutex.lock().unwrap();
        if *s == AckState::Waiting {
            *s = AckState::Abandoned;
        }
        self.cvar.notify_all();
    }
    fn wait(&self) -> bool {
        let mut s = self.mutex.lock().unwrap();
        while *s == AckState::Waiting {
            s = self.cvar.wait(s).unwrap();
        }
        *s == AckState::Acked
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn skip_leaves_alone_only_names_that_exist_at_the_destination() {
        let root = std::env::temp_dir().join(format!("drake-skip-{}", std::process::id()));
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("taken"), b"kept").unwrap();
        let taken = root.join("src/taken");
        let free = root.join("src/free");
        assert!(skips_existing(ConflictPolicy::Skip, &taken, &dest));
        assert!(!skips_existing(ConflictPolicy::Skip, &free, &dest));
        assert!(!skips_existing(ConflictPolicy::KeepBoth, &taken, &dest));
        assert!(!skips_existing(ConflictPolicy::Overwrite, &taken, &dest));
        let _ = std::fs::remove_dir_all(&root);
    }

    use super::*;
    use crate::ops::edit::Provenance;
    use crate::ops::staging::{slot_name, StagedRef};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "drake-child-test-{}-{}-{}",
            tag,
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        recovery::set_jobs_base_for_test(dir.join("data"));
        dir
    }

    fn sink() -> mpsc::Sender<Event> {
        let (tx, rx) = mpsc::channel::<Event>();
        std::mem::forget(rx);
        tx
    }

    fn job(
        id: Uuid,
        kind: JobKind,
        sources: &[PathBuf],
        dest: &Path,
        conflict: ConflictPolicy,
    ) -> Job {
        Job {
            id,
            kind,
            sources: sources.to_vec(),
            dest: dest.to_path_buf(),
            conflict,
        }
    }

    fn copy_loop(id: Uuid, sources: &[PathBuf], dest: &Path, conflict: ConflictPolicy) -> Outcome {
        run_transfer(
            &job(id, JobKind::Copy, sources, dest, conflict),
            edit::JobKind::Copy,
            &Progress::new(),
            &sink(),
            transfer::copy_source_journaled,
        )
    }

    #[test]
    fn cancellation_cleanup_failure_reports_recovery_path() {
        fn cancel_with_corrupt_store(
            _: &Path,
            _: &Path,
            _: TransferOpts,
            staging: &Path,
            _: &Progress,
            _: &std::cell::RefCell<RecoveryLog>,
        ) -> LeafResult {
            std::fs::write(staging, b"unexpected entry").unwrap();
            LeafResult::Cancelled {
                residual: Vec::new(),
            }
        }
        let base = scratch("cancel-cleanup-error");
        let id = Uuid::new_v4();
        let src = base.join("source");
        let dest = base.join("dest");
        std::fs::write(&src, b"source intact").unwrap();
        std::fs::create_dir(&dest).unwrap();
        let outcome = run_transfer(
            &job(
                id,
                JobKind::Copy,
                std::slice::from_ref(&src),
                &dest,
                ConflictPolicy::KeepBoth,
            ),
            edit::JobKind::Copy,
            &Progress::new(),
            &sink(),
            cancel_with_corrupt_store,
        );
        let Outcome::Failed {
            message,
            recovery_retained,
        } = outcome
        else {
            panic!("cleanup failure was hidden");
        };
        assert!(recovery_retained);
        assert!(message.contains("Cancellation cleanup failed"));
        assert!(message.contains(&id.to_string()));
        assert!(message.contains("journal retained"));
        assert_eq!(std::fs::read(src).unwrap(), b"source intact");
        assert!(recovery::jobs_dir_for_test()
            .join(format!("{id}.journal"))
            .exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn committed_transfer_retains_journal_lock_until_ack_or_abandon() {
        let base = scratch("await-ack-lock");
        let id = Uuid::new_v4();
        let src = base.join("source");
        let dest = base.join("dest");
        std::fs::write(&src, b"committed").unwrap();
        std::fs::create_dir(&dest).unwrap();
        let outcome = copy_loop(id, &[src], &dest, ConflictPolicy::KeepBoth);
        assert!(matches!(outcome, Outcome::Ok { .. }));
        assert!(!recovery::scan_incomplete()
            .jobs
            .iter()
            .any(|j| j.journal.file_stem().unwrap() == id.to_string().as_str()));
        drop(outcome);
        let jobs = recovery::scan_after_drop().jobs;
        assert!(jobs
            .iter()
            .any(|j| j.journal.file_stem().unwrap() == id.to_string().as_str()));
        drop(jobs);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn copy_commits_and_reports_leaves() {
        let base = scratch("copy");
        let src = base.join("a.txt");
        std::fs::write(&src, b"hello").unwrap();
        let dest = base.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        match copy_loop(
            Uuid::new_v4(),
            std::slice::from_ref(&src),
            &dest,
            ConflictPolicy::KeepBoth,
        ) {
            Outcome::Ok {
                committed, leaves, ..
            } => {
                assert_eq!(committed, vec![dest.join("a.txt")]);
                assert_eq!(leaves.len(), 1);
                assert_eq!(leaves[0].src, src);
                assert_eq!(leaves[0].dst, dest.join("a.txt"));
            }
            _ => panic!("expected Ok"),
        }
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copy_cancel_before_first_source_commits_nothing() {
        let base = scratch("copy-cancel");
        let a = base.join("a.txt");
        std::fs::write(&a, b"a").unwrap();
        let dest = base.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let progress = Progress::new();
        progress.request_cancel();
        let out = run_transfer(
            &job(
                Uuid::new_v4(),
                JobKind::Copy,
                std::slice::from_ref(&a),
                &dest,
                ConflictPolicy::KeepBoth,
            ),
            edit::JobKind::Copy,
            &progress,
            &sink(),
            transfer::copy_source_journaled,
        );
        assert!(matches!(out, Outcome::Cancelled { .. }));
        assert!(!dest.join("a.txt").exists());
        assert!(a.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copy_cancel_rolls_back_committed() {
        let base = scratch("cancel-committed");
        let a = base.join("a.txt");
        let b = base.join("b.txt");
        let dest = base.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&a, b"NEW").unwrap();
        std::fs::write(&b, b"SECOND").unwrap();
        std::fs::write(dest.join("a.txt"), b"ORIGINAL").unwrap();

        fn copy_then_cancel(
            src: &Path,
            dst: &Path,
            opts: TransferOpts,
            staging: &Path,
            progress: &Progress,
            journal: &std::cell::RefCell<RecoveryLog>,
        ) -> LeafResult {
            let result =
                transfer::copy_source_journaled(src, dst, opts, staging, progress, journal);
            if matches!(result, LeafResult::Done { .. }) {
                progress.request_cancel();
            }
            result
        }
        let out = run_transfer(
            &job(
                Uuid::new_v4(),
                JobKind::Copy,
                &[a.clone(), b.clone()],
                &dest,
                ConflictPolicy::Overwrite,
            ),
            edit::JobKind::Copy,
            &Progress::new(),
            &sink(),
            copy_then_cancel,
        );
        assert!(matches!(out, Outcome::Cancelled { .. }));
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"ORIGINAL");
        assert!(!dest.join("b.txt").exists());
        assert_eq!(std::fs::read(&a).unwrap(), b"NEW");
        assert_eq!(std::fs::read(&b).unwrap(), b"SECOND");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn move_and_delete_loops() {
        let base = scratch("move-del");
        let src = base.join("m.txt");
        std::fs::write(&src, b"x").unwrap();
        let dest = base.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let out = run_transfer(
            &job(
                Uuid::new_v4(),
                JobKind::Move,
                std::slice::from_ref(&src),
                &dest,
                ConflictPolicy::KeepBoth,
            ),
            edit::JobKind::Move,
            &Progress::new(),
            &sink(),
            transfer::move_source_journaled,
        );
        assert!(matches!(out, Outcome::Ok { .. }));
        assert!(!src.exists());
        assert!(dest.join("m.txt").exists());

        let out = run_delete(&[dest.join("m.txt")], &Progress::new(), &sink());
        assert!(matches!(out, Outcome::Ok { .. }));
        assert!(!dest.join("m.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn successful_rollback_sweeps_journal_and_staging() {
        let base = scratch("rollback-ok");
        recovery::set_jobs_base_for_test(base.clone());
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        let staging = log.staging_dir();
        std::fs::create_dir_all(&staging).unwrap();
        let leaf = Leaf::created(base.join("src/x"), base.join("gone/x"));
        log.record_leaf(&leaf).unwrap();

        let (retained, _) = rollback(log, &staging, edit::JobKind::Copy, &[leaf], &[]);
        assert!(!retained);
        assert!(!staging.exists());
        let journal = recovery::jobs_dir_for_test().join(format!("{id}.journal"));
        assert!(!journal.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn failed_rollback_keeps_journal_and_staging() {
        let base = scratch("rollback-fail");
        recovery::set_jobs_base_for_test(base.clone());
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Move);
        let staging = log.staging_dir();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("000000"), b"VICTIM").unwrap();
        let leaf = Leaf::created(base.join("missing-src"), base.join("missing-dst"));
        log.record_leaf(&leaf).unwrap();

        let (retained, _) = rollback(log, &staging, edit::JobKind::Move, &[leaf], &[]);
        assert!(retained);
        assert!(staging.join("000000").exists());
        let journal = recovery::jobs_dir_for_test().join(format!("{id}.journal"));
        assert!(journal.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rollback_ok_but_residual_keeps_journal_and_staging() {
        let base = scratch("rollback-residual");
        recovery::set_jobs_base_for_test(base.clone());
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        let staging = log.staging_dir();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("000000"), b"VICTIM").unwrap();
        let residual = vec![Leaf {
            src: base.join("source"),
            dst: base.join("gone/over.txt"),
            provenance: Provenance::Cleanup {
                staged: vec![StagedRef {
                    slot: slot_name(0),
                    victim: base.join("gone/over.txt"),
                }],
                added: vec![],
            },
        }];
        let leaf = Leaf::created(base.join("src/x"), base.join("gone/x"));
        log.record_leaf(&leaf).unwrap();

        let (retained, _) = rollback(log, &staging, edit::JobKind::Copy, &[leaf], &residual);
        assert!(retained);
        assert!(staging.join("000000").exists());
        let journal = recovery::jobs_dir_for_test().join(format!("{id}.journal"));
        assert!(journal.exists());
        std::fs::create_dir_all(base.join("gone")).unwrap();
        let recovered = recovery::scan_after_drop()
            .jobs
            .into_iter()
            .find(|job| job.journal == journal)
            .unwrap();
        assert_eq!(recovered.leaves.len(), 2);
        recovered.revert().unwrap();
        assert_eq!(
            std::fs::read(base.join("gone/over.txt")).unwrap(),
            b"VICTIM"
        );
        assert!(!journal.exists());
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
