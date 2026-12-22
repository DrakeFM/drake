use std::{
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, net::UnixStream},
    path::Path,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

static ENABLED: AtomicBool = AtomicBool::new(false);
static JOB: std::sync::OnceLock<uuid::Uuid> = std::sync::OnceLock::new();
static OCCURRENCE: AtomicUsize = AtomicUsize::new(0);
static SECOND_OCCURRENCE: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn enable() {
    ENABLED.store(true, Ordering::SeqCst);
}

pub(crate) fn enable_job(id: uuid::Uuid) {
    let _ = JOB.set(id);
    enable();
}
pub(crate) fn force_no_syncfs() -> bool {
    ENABLED.load(Ordering::SeqCst)
        && std::env::var_os("DRAKE_TEST_NO_SYNCFS").is_some_and(|v| v == "1")
}

pub(crate) fn force_copy_delete() -> bool {
    ENABLED.load(Ordering::SeqCst)
        && std::env::var_os("DRAKE_TEST_FORCE_COPY_DELETE").is_some_and(|v| v == "1")
}
pub(crate) fn compensation_delay() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if !ENABLED.load(Ordering::SeqCst) || DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(ms) = std::env::var("DRAKE_TEST_COMPENSATION_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

pub(crate) fn hit(name: &str, operand: &Path) {
    if !ENABLED.load(Ordering::SeqCst) {
        return;
    }
    let (suffix, counter) = if std::env::var_os("DRAKE_TEST_CHECKPOINT").is_some_and(|v| v == name)
    {
        ("", &OCCURRENCE)
    } else if std::env::var_os("DRAKE_TEST_CHECKPOINT_2").is_some_and(|v| v == name) {
        ("_2", &SECOND_OCCURRENCE)
    } else {
        return;
    };
    if std::env::var_os(format!("DRAKE_TEST_OPERAND{suffix}"))
        .is_some_and(|v| v != operand.as_os_str())
    {
        return;
    }
    let result = (|| -> io::Result<()> {
        let target = std::env::var(format!("DRAKE_TEST_OCCURRENCE{suffix}"))
            .unwrap_or_else(|_| "1".into())
            .parse::<usize>()
            .map_err(io::Error::other)?;
        if target == 0 {
            return Err(io::Error::other("checkpoint occurrence must be positive"));
        }
        let occurrence = counter
            .fetch_add(1, Ordering::SeqCst)
            .checked_add(1)
            .ok_or_else(|| io::Error::other("checkpoint occurrence overflow"))?;
        if occurrence != target {
            return Ok(());
        }
        let socket = std::env::var_os(format!("DRAKE_TEST_SOCKET{suffix}"))
            .ok_or_else(|| io::Error::other("checkpoint socket missing"))?;
        let mut stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        let event = serde_json::json!({
            "checkpoint": name, "pid": std::process::id(), "occurrence": occurrence,
            "job": JOB.get().map(std::string::ToString::to_string).or_else(|| std::env::var("DRAKE_TEST_JOB_ID").ok()).ok_or_else(|| io::Error::other("checkpoint job missing"))?,
            "operand": operand.as_os_str().as_bytes(),
        });
        serde_json::to_writer(&mut stream, &event).map_err(io::Error::other)?;
        stream.write_all(b"\n")?;
        let mut response = [0];
        stream.read_exact(&mut response)?;
        if response != *b"C" {
            return Err(io::Error::other("invalid checkpoint release"));
        }
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!(
            "test checkpoint {name} at {} failed: {e}",
            operand.display()
        );
        std::process::exit(90);
    }
}
pub fn driver(argv: &[std::ffi::OsString]) -> Option<i32> {
    let mode = argv.get(1)?;
    if mode == "--transfer-job" {
        if let Some(case) = std::env::var_os("DRAKE_TEST_PEER") {
            return Some(match peer(&case) {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("test peer: {e}");
                    91
                }
            });
        }
    }
    if mode == "--test-parent" {
        return Some(match parent(argv) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("test parent: {e}");
                92
            }
        });
    }
    if mode != "--test-reversal" && mode != "--test-recovery" {
        return None;
    }
    let result = run_driver(argv);
    Some(match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("crash-test driver: {e}");
            1
        }
    })
}

fn run_driver(argv: &[std::ffi::OsString]) -> io::Result<()> {
    if argv.len() != 5 {
        return Err(io::Error::other(
            "expected mode, action, fixture root, job UUID",
        ));
    }
    let action = argv[2]
        .to_str()
        .ok_or_else(|| io::Error::other("non-UTF-8 driver action"))?;
    let root = Path::new(&argv[3]);
    if !root.is_absolute() {
        return Err(io::Error::other("fixture root must be absolute"));
    }
    let id = argv[4]
        .to_str()
        .ok_or_else(|| io::Error::other("invalid UUID"))?
        .parse::<uuid::Uuid>()
        .map_err(io::Error::other)?;
    if argv[1] == "--test-recovery" {
        enable();
        if action == "takeover" {
            let result = match super::reversal::take_over(id) {
                super::reversal::TakeOver::Resolved(o) => serde_json::json!({
                    "state": "resolved", "disposition": o.disposition,
                    "breakage": format!("{:?}", o.breakage), "retry": o.retry,
                    "edit": o.edit.map(|edit| format!("{edit:?}")),
                }),
                super::reversal::TakeOver::Absent => serde_json::json!({"state": "absent"}),
                super::reversal::TakeOver::Retained => serde_json::json!({"state": "retained"}),
                super::reversal::TakeOver::Contended => serde_json::json!({"state": "contended"}),
            };
            println!("{result}");
            return Ok(());
        }
        let jobs = super::recovery::scan_incomplete().jobs;
        if action == "scan" {
            println!("{}", jobs.len());
            return Ok(());
        }
        let job = jobs.iter().find(|job| {
            job.journal
                .file_stem()
                .is_some_and(|stem| stem == id.to_string().as_str())
        });
        if let Some(job) = job {
            match action {
                "revert" => job.revert().map_err(io::Error::other)?,
                "keep" => job.discard().map_err(io::Error::other)?,
                _ => return Err(io::Error::other("unknown recovery action")),
            }
        } else if super::recovery::jobs_dir()
            .join(format!("{id}.journal"))
            .exists()
        {
            return Err(io::Error::other(
                "journal is locked or unreadable; retained for manual recovery",
            ));
        } else if action != "revert" && action != "keep" {
            return Err(io::Error::other("unknown recovery action"));
        }
        println!("{}", jobs.len());
        return Ok(());
    }
    use super::{
        edit::{FileEdit, JobKind},
        transfer::{LeafResult, Progress, TransferOpts},
        undo::Direction,
    };
    // A link edit in the fixture root: `link` → `old-target` becomes `link`
    // → `../new-target` (same), or `old` becomes `new` (rename).
    let link_names = |action: &str| {
        if action.ends_with("same") {
            ("link", "link")
        } else {
            ("old", "new")
        }
    };
    if let Some(case) = action.strip_prefix("link-forward-") {
        let (old, new) = link_names(case);
        enable_job(id);
        let swap = super::link_edit::LinkSwap {
            dir: root,
            from: std::ffi::OsStr::new(old),
            from_target: Path::new("old-target"),
            to: std::ffi::OsStr::new(new),
            to_target: Path::new("../new-target"),
        };
        return super::link_edit::replace_link(&swap, &id.to_string(), |_| Ok(()));
    }
    // A case-only rename in the fixture root: `photo.jpg` becomes `Photo.JPG`.
    if action == "case-rename-forward" {
        enable_job(id);
        let outcome =
            super::transfer::rename_tagged(&root.join("photo.jpg"), "Photo.JPG", &id.to_string());
        return outcome.error.map_or(Ok(()), |e| Err(io::Error::other(e)));
    }
    let source = root.join("src/file");
    let dest = root.join("dst");
    let store = root.join("original-staging");
    let (edit, direction, kind) = match action {
        "atomic" | "replay-copy" | "overwrite" | "redo-overwrite" => {
            let kind = if action == "atomic" || action == "replay-copy" {
                JobKind::Move
            } else {
                JobKind::Copy
            };
            let opts = TransferOpts {
                allow_overwrite: true,
                ..Default::default()
            };
            let result = if kind == JobKind::Move {
                super::transfer::move_source(&source, &dest, opts, &store, &Progress::new())
            } else {
                super::transfer::copy_source(&source, &dest, opts, &store, &Progress::new())
            };
            let leaf = match result {
                LeafResult::Done { dst, provenance } => super::edit::Leaf {
                    src: source.clone(),
                    dst,
                    provenance,
                },
                other => {
                    return Err(io::Error::other(format!(
                        "fixture transfer failed: {other:?}"
                    )))
                }
            };
            let edit = FileEdit::Job {
                kind,
                leaves: vec![leaf],
                staging: store,
                shelf: vec![],
            };
            let direction = if action == "redo-overwrite" {
                if let FileEdit::Job {
                    leaves, staging, ..
                } = &edit
                {
                    super::edit::rollback_job(kind, leaves, staging).map_err(io::Error::other)?;
                }
                Direction::Redo
            } else {
                Direction::Undo
            };
            (edit, direction, kind)
        }
        "directory-move" => (
            FileEdit::Job {
                kind: JobKind::Move,
                leaves: vec![super::edit::Leaf {
                    src: root.join("src/tree"),
                    dst: root.join("dst/tree"),
                    provenance: super::edit::Provenance::Merged {
                        staged: vec![],
                        added: vec![],
                    },
                }],
                staging: store,
                shelf: vec![],
            },
            Direction::Redo,
            JobKind::Move,
        ),
        "pasted" => (
            FileEdit::PastedBytes {
                path: root.join("pasted"),
                data: std::sync::Arc::new(b"clipboard".to_vec()),
                created: std::cell::Cell::new(true),
            },
            Direction::Undo,
            JobKind::Copy,
        ),
        "link-undo-same" | "link-undo-rename" => {
            let (old, new) = link_names(action);
            (
                FileEdit::LinkReplaced {
                    dir: root.to_path_buf(),
                    old_name: old.into(),
                    old_target: "old-target".into(),
                    new_name: new.into(),
                    new_target: "../new-target".into(),
                },
                Direction::Undo,
                JobKind::Copy,
            )
        }
        // The undo of a case-only rename in the fixture root: `Photo.JPG`
        // becomes `photo.jpg` again.
        "case-rename-undo" => (
            FileEdit::Rename {
                dir: root.to_path_buf(),
                old: "photo.jpg".into(),
                new: "Photo.JPG".into(),
            },
            Direction::Undo,
            JobKind::Copy,
        ),
        _ => return Err(io::Error::other("unknown reversal fixture")),
    };
    enable_job(id);
    let _ = kind;
    let result = super::reversal::run(id, direction, edit, None);
    if result.breakage == super::undo::Breakage::None {
        if let Some(message) = result.message {
            eprintln!("{message}");
        }
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "reversal driver failed: breakage={:?} message={:?}",
            result.breakage, result.message
        )))
    }
}
pub(crate) fn signal(name: &str) {
    let Some(socket) = std::env::var_os("DRAKE_TEST_NOTIFY_SOCKET") else {
        return;
    };
    let result = (|| -> io::Result<()> {
        let mut stream = UnixStream::connect(socket)?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        serde_json::to_writer(
            &mut stream,
            &serde_json::json!({"event": name, "pid": std::process::id()}),
        )
        .map_err(io::Error::other)?;
        stream.write_all(b"\n")
    })();
    if let Err(e) = result {
        eprintln!("test notification {name}: {e}");
        std::process::exit(93);
    }
}

fn peer(case: &std::ffi::OsStr) -> io::Result<i32> {
    use super::transfer_helper::wire::{Command, Event};
    enable();
    if case == "no-start" {
        hit("peer-before-start", Path::new(""));
        loop {
            std::thread::park();
        }
    }
    let mut input = std::io::stdin().lock();
    let Some(Command::Start { id, .. }) = Command::read(&mut input)? else {
        return Err(io::Error::other("peer expected Start"));
    };
    enable_job(id);
    hit("peer-ready", Path::new(""));
    if case == "ignore" {
        loop {
            std::thread::park();
        }
    }
    if case == "malformed" {
        std::io::stdout().write_all(&[255, 0, 0, 0, 0])?;
        std::io::stdout().flush()?;
        loop {
            std::thread::park();
        }
    }
    if case == "exit" {
        return Ok(17);
    }
    if case == "fragment" {
        let mut frame = Vec::new();
        Event::Progress {
            bytes: 42,
            items: 7,
        }
        .write(&mut frame)?;
        let (first, rest) = frame
            .split_first()
            .ok_or_else(|| io::Error::other("empty Progress frame"))?;
        std::io::stdout().write_all(&[*first])?;
        std::io::stdout().flush()?;
        hit("peer-fragment", Path::new(""));
        std::io::stdout().write_all(rest)?;
        std::io::stdout().flush()?;
    }
    if case == "cancelled-unsolicited" {
        Event::Cancelled {
            recovery_retained: false,
        }
        .write(&mut std::io::stdout())?;
        std::io::stdout().flush()?;
        hit("peer-cancelled", Path::new(""));
        return Ok(0);
    }
    match Command::read(&mut input)? {
        Some(Command::Cancel) => (),
        _ => return Err(io::Error::other("peer expected Cancel")),
    }
    hit("peer-cancel-received", Path::new(""));
    Event::Cancelled {
        recovery_retained: case == "retained",
    }
    .write(&mut std::io::stdout())?;
    std::io::stdout().flush()?;
    hit("peer-cancelled", Path::new(""));
    if case == "cancelled-slow-exit" {
        // A clean cancel whose exit takes longer than what is left of the grace.
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(0)
}

fn parent(argv: &[std::ffi::OsString]) -> io::Result<()> {
    if argv.len() != 5 {
        return Err(io::Error::other(
            "parent expects action, fixture root, UUID",
        ));
    }
    let root = Path::new(&argv[3]);
    if !root.is_absolute() {
        return Err(io::Error::other("parent fixture must be absolute"));
    }
    let id = argv[4]
        .to_str()
        .ok_or_else(|| io::Error::other("parent UUID invalid"))?
        .parse::<uuid::Uuid>()
        .map_err(io::Error::other)?;
    let (cancel, receiver) = tokio::sync::mpsc::unbounded_channel();
    let request = super::transfer_helper::client::TransferRequest {
        id,
        kind: drake_core::command::JobKind::Copy,
        sources: vec![root.join("src/file"), root.join("src/second")],
        dest: root.join("dst"),
        conflict: drake_core::command::ConflictPolicy::Overwrite,
        cohort: None,
    };
    let (result, ack) = drake_core::TOKIO.block_on(super::transfer_helper::client::run_with_exe(
        std::env::current_exe()?,
        Vec::new(),
        request,
        std::sync::Arc::new(super::transfer::Progress::new()),
        receiver,
    ));
    drop(cancel);
    match result {
        super::transfer_helper::client::TransferResult::Ok { .. } => {
            let _ack = ack;
            loop {
                std::thread::park();
            }
        }
        other => Err(io::Error::other(format!("parent transfer: {other:?}"))),
    }
}
