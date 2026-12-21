use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use crate::ops::edit::FileEdit;
use crate::ops::reversal;
use crate::ops::transfer::{self, Progress};
use crate::ops::undo::Direction;

use super::wire::{Command, Event, Phase};

const TICK: Duration = crate::tuning::jobs::PROGRESS_TICK;

pub fn run() -> i32 {
    drake_core::stop::ignore_termination();
    #[cfg(feature = "test-hooks")]
    crate::ops::crash_test::enable();
    let stdin = std::io::stdin();
    let start = {
        let mut lock = stdin.lock();
        match Command::read(&mut lock) {
            Ok(Some(cmd @ Command::Start { .. })) => cmd,
            Ok(Some(_)) => return emit_startup_error("first reversal-job frame was not Start"),
            Ok(None) => return emit_startup_error("reversal-job received no request"),
            Err(e) => return emit_startup_error(&format!("cannot read reversal-job request: {e}")),
        }
    };
    let Command::Start {
        id,
        direction,
        edit,
        retry,
    } = start
    else {
        unreachable!("matched Start above");
    };
    #[cfg(feature = "test-hooks")]
    crate::ops::crash_test::enable_job(id);

    run_reversal(id, direction, edit, retry, stdin, std::io::stdout())
}

fn emit_startup_error(msg: &str) -> i32 {
    let mut out = std::io::stdout().lock();
    let _ = Event::Failed {
        message: msg.into(),
        recovery_retained: false,
        edit: None,
        retry: None,
    }
    .write(&mut out);
    let _ = out.flush();
    0
}

fn run_reversal(
    id: uuid::Uuid,
    direction: Direction,
    edit: FileEdit,
    retry: Option<uuid::Uuid>,
    mut stdin: impl Read + Send + 'static,
    out: impl Write + Send + 'static,
) -> i32 {
    let (ev_tx, ev_rx) = mpsc::channel::<Event>();
    #[cfg(feature = "test-hooks")]
    if let Some(name) = std::env::var_os("DRAKE_TEST_WAYLAND_REVERSAL") {
        if let Err(e) =
            crate::ops::wayland_test::arm_reversal_child(ev_tx.clone(), &name.to_string_lossy())
        {
            return emit_startup_error(&e);
        }
    }
    let ack = Arc::new(AckLatch::new());
    let progress = Arc::new(Progress::new());
    {
        let ack = ack.clone();
        let progress = progress.clone();
        std::thread::spawn(move || loop {
            match Command::read(&mut stdin) {
                Ok(Some(Command::Cancel)) => {
                    progress.request_cancel();
                    #[cfg(feature = "test-hooks")]
                    {
                        crate::ops::crash_test::signal("cancel-received");
                        let _ = crate::ops::wayland_test::release_checkpoint("reversal");
                    }
                }
                #[cfg(feature = "test-hooks")]
                Ok(Some(Command::TestGateRelease { fail })) => {
                    let _ = crate::ops::wayland_test::release(fail);
                }
                Ok(Some(Command::Ack)) => ack.signal(),
                Ok(Some(Command::Start { .. })) => {}
                Ok(None) | Err(_) => {
                    progress.request_cancel();
                    #[cfg(feature = "test-hooks")]
                    let _ = crate::ops::wayland_test::release(false);
                    ack.abandon();
                    break;
                }
            }
        });
    }

    // One writer serializes progress and terminal frames.
    let writer = std::thread::spawn(move || {
        let mut out = out;
        while let Ok(ev) = ev_rx.recv() {
            if ev.write(&mut out).is_err() {
                break;
            }
        }
    });

    // Join the ticker before the final snapshot so progress cannot follow the terminal.
    let ticker = {
        let progress = progress.clone();
        Ticker::spawn(
            ev_tx.clone(),
            move || Snapshot::of(&progress),
            Snapshot::event,
        )
    };

    // The scan runs before `Log::begin`, so a panic there has created no journal:
    // it keeps the edit and names no journal beyond the one a retry already had.
    let scanned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        #[cfg(feature = "test-hooks")]
        assert!(
            std::env::var_os("DRAKE_TEST_REVERSAL_PANIC").is_none(),
            "injected reversal panic"
        );
        transfer::scan(&scan_targets(&edit, direction), &progress);
    }));
    let executed = match scanned {
        Err(panic) => Ok(Run::ScanPanicked(edit, panic_message(&*panic))),
        Ok(()) if progress.is_cancelled() && retry.is_none() => Ok(Run::ScanCancelled(edit)),
        Ok(()) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (log, info) = reversal::execute(id, direction, edit, retry, Some(progress.clone()));
            Run::Executed(log, info)
        })),
    };

    #[cfg(feature = "test-hooks")]
    let _ = crate::ops::wayland_test::release_checkpoint("reversal");

    ticker.stop();
    let _ = ev_tx.send(Snapshot::of(&progress).event());

    let (park, event) = match executed {
        Ok(Run::ScanCancelled(edit)) => (Park::Wait, Event::Cancelled { edit }),
        Ok(Run::ScanPanicked(edit, what)) => (
            Park::No,
            Event::Failed {
                message: format!("reversal worker panicked: {what}"),
                recovery_retained: retry.is_some(),
                edit: Some(edit),
                retry,
            },
        ),
        Ok(Run::Executed(Some(mut log), info)) if info.cancelled => {
            let journal_id = info.retry.unwrap_or(id);
            eprintln!("reversal cancelled; compensating journal {journal_id}");
            let _ = ev_tx.send(Event::Compensating);
            let counter = Arc::new(reversal::Compensation::default());
            let compensating = {
                let counter = counter.clone();
                Ticker::spawn(
                    ev_tx.clone(),
                    move || CompensationSnapshot::of(&counter),
                    CompensationSnapshot::event,
                )
            };
            let compensated = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                reversal::finish_cancel(&mut log, &counter)
            }));
            compensating.stop();
            let _ = ev_tx.send(CompensationSnapshot::of(&counter).event());
            match compensated {
                Ok(Ok(original)) => (Park::Retire(log), Event::Cancelled { edit: original }),
                Ok(Err(e)) => {
                    reversal::record_cancel_failure(&mut log, &info.edit, journal_id);
                    (
                        Park::No,
                        Event::Done {
                            breakage: info.breakage,
                            message: Some(format!(
                                "cancel could not restore the previous state: {e}; recovery retained"
                            )),
                            edit: Some(info.edit),
                            retry: Some(journal_id),
                        },
                    )
                }
                Err(panic) => (Park::No, panicked(&*panic, journal_id)),
            }
        }
        Ok(Run::Executed(log, info)) => {
            let settled = info.retry.is_none();
            let event = Event::Done {
                breakage: info.breakage,
                message: info.message,
                edit: Some(info.edit),
                retry: info.retry,
            };
            let park = match log {
                Some(log) if settled => Park::Retire(log),
                _ => Park::No,
            };
            (park, event)
        }
        Err(panic) => (Park::No, panicked(&*panic, retry.unwrap_or(id))),
    };
    #[cfg(feature = "test-hooks")]
    let _ = crate::ops::wayland_test::release(false);
    let _ = ev_tx.send(event);

    match park {
        Park::Retire(log) => {
            if ack.wait() {
                if let Err(e) = log.retire() {
                    eprintln!("settled reversal cleanup pending: {e}");
                }
            }
        }
        Park::Wait => {
            ack.wait();
        }
        Park::No => {}
    }
    drop(ev_tx);
    let _ = writer.join();
    0
}

struct Ticker {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Ticker {
    fn spawn<S: PartialEq + Copy + Send + 'static>(
        ev_tx: mpsc::Sender<Event>,
        sample: impl Fn() -> S + Send + 'static,
        event: fn(S) -> Event,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut last = None;
                while !stop.load(Ordering::Relaxed) {
                    let snap = sample();
                    if last != Some(snap) {
                        let _ = ev_tx.send(event(snap));
                        last = Some(snap);
                    }
                    std::thread::park_timeout(TICK);
                }
            })
        };
        Self { stop, thread }
    }

    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.thread().unpark();
        let _ = self.thread.join();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CompensationSnapshot {
    done_units: u64,
    total_units: Option<u64>,
    bytes: u64,
}

impl CompensationSnapshot {
    fn of(c: &reversal::Compensation) -> Self {
        // Publish the total before readers observe the growing completed count.
        let total_units = c
            .known
            .load(Ordering::Acquire)
            .then(|| c.total.load(Ordering::Relaxed));
        Self {
            done_units: c.done.load(Ordering::Relaxed),
            total_units,
            bytes: c.bytes.bytes(),
        }
    }
    fn event(self) -> Event {
        Event::CompensationProgress {
            done_units: self.done_units,
            total_units: self.total_units,
            bytes: self.bytes,
        }
    }
}

// Short-lived and moved once per job; boxing the log buys nothing measurable.
#[allow(clippy::large_enum_variant)]
enum Run {
    ScanCancelled(FileEdit),
    ScanPanicked(FileEdit, String),
    Executed(Option<reversal::Log>, reversal::ResultInfo),
}

// One value per job decision; the retiring log is moved, never copied in bulk.
#[allow(clippy::large_enum_variant)]
enum Park {
    Retire(reversal::Log),
    Wait,
    No,
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(std::string::ToString::to_string)
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

fn panicked(panic: &(dyn std::any::Any + Send), retry: uuid::Uuid) -> Event {
    let what = panic_message(panic);
    Event::Failed {
        message: format!("reversal worker panicked: {what}"),
        recovery_retained: true,
        edit: None,
        retry: Some(retry),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Snapshot {
    phase: Phase,
    done_bytes: u64,
    done_items: u64,
    total_bytes: u64,
    total_items: u64,
    scan_done: bool,
}

impl Snapshot {
    fn of(p: &Progress) -> Self {
        let scan_done = p.scan_done();
        let total_bytes = p.total_bytes();
        let total_items = p.total_items() as u64;
        let phase = if !scan_done {
            Phase::Scanning
        } else if p.preparing() || (total_bytes == 0 && total_items == 0) {
            Phase::Indeterminate
        } else {
            Phase::Determinate
        };
        Self {
            phase,
            done_bytes: p.bytes(),
            done_items: p.items() as u64,
            total_bytes,
            total_items,
            scan_done,
        }
    }
    fn event(self) -> Event {
        Event::Progress {
            phase: self.phase,
            done_bytes: self.done_bytes,
            done_items: self.done_items,
            total_bytes: self.total_bytes,
            total_items: self.total_items,
            scan_done: self.scan_done,
        }
    }
}

fn scan_targets(edit: &FileEdit, direction: Direction) -> Vec<PathBuf> {
    use crate::ops::edit::{JobKind, Provenance};
    let FileEdit::Job { kind, leaves, .. } = edit else {
        return Vec::new();
    };
    let mut targets: Vec<PathBuf> = match (direction, kind) {
        (Direction::Redo, _) => leaves.iter().map(|l| l.src.clone()).collect(),
        (Direction::Undo, JobKind::Copy) => Vec::new(),
        (Direction::Undo, JobKind::Move) => leaves
            .iter()
            .flat_map(|l| match &l.provenance {
                Provenance::Created | Provenance::Replaced { .. } => vec![l.dst.clone()],
                Provenance::Merged { staged, added } => added
                    .iter()
                    .cloned()
                    .chain(staged.iter().map(|s| s.victim.clone()))
                    .collect(),
                Provenance::Cleanup { .. } => Vec::new(),
                // Directories are recreated, so their remaining children may still be at the source.
                Provenance::PartialMove { deleted, .. } => deleted
                    .iter()
                    .filter_map(|src| {
                        let rel = src.strip_prefix(&l.src).ok()?;
                        let dst = if rel.as_os_str().is_empty() {
                            l.dst.clone()
                        } else {
                            l.dst.join(rel)
                        };
                        let meta = std::fs::symlink_metadata(&dst).ok()?;
                        (!meta.is_dir()).then_some(dst)
                    })
                    .collect(),
            })
            .collect(),
    };
    targets.sort();
    targets.dedup();
    let all: std::collections::HashSet<PathBuf> = targets.iter().cloned().collect();
    targets.retain(|p| !p.ancestors().skip(1).any(|a| all.contains(a)));
    targets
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
    use super::*;
    use crate::ops::edit::{JobKind, Leaf, Provenance};
    use std::cell::Cell;
    use std::path::Path;

    fn job(kind: JobKind, leaves: Vec<Leaf>) -> FileEdit {
        FileEdit::Job {
            kind,
            leaves,
            staging: "/s".into(),
            shelf: vec![],
        }
    }
    fn leaf(src: &str, dst: &str, provenance: Provenance) -> Leaf {
        Leaf {
            src: src.into(),
            dst: dst.into(),
            provenance,
        }
    }
    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(|p| Path::new(p).to_path_buf()).collect()
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let p =
                std::env::temp_dir().join(format!("drake-reversal-child-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&p).unwrap();
            crate::ops::recovery::set_jobs_base_for_test(p.join("data"));
            Self(p)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Held {
        frames: std::io::Cursor<Vec<u8>>,
        hold: mpsc::Receiver<()>,
    }
    impl Read for Held {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.frames.read(buf)?;
            if n == 0 {
                let _ = self.hold.recv();
            }
            Ok(n)
        }
    }

    fn stream(direction: Direction, edit: FileEdit) -> Vec<Event> {
        let mut ack = Vec::new();
        Command::Ack.write(&mut ack).unwrap();
        let sink = Sink::default();
        let (_open, hold) = mpsc::channel();
        let stdin = Held {
            frames: std::io::Cursor::new(ack),
            hold,
        };
        let code = run_reversal(
            uuid::Uuid::new_v4(),
            direction,
            edit,
            None,
            stdin,
            sink.clone(),
        );
        assert_eq!(code, 0);
        let bytes = sink.0.lock().unwrap().clone();
        let mut r = bytes.as_slice();
        let mut events = Vec::new();
        while let Some(ev) = Event::read(&mut r).unwrap() {
            events.push(ev);
        }
        events
    }

    fn progress(ev: &Event) -> Option<Snapshot> {
        match *ev {
            Event::Progress {
                phase,
                done_bytes,
                done_items,
                total_bytes,
                total_items,
                scan_done,
            } => Some(Snapshot {
                phase,
                done_bytes,
                done_items,
                total_bytes,
                total_items,
                scan_done,
            }),
            _ => None,
        }
    }

    #[test]
    fn streams_determinate_progress_then_one_terminal() {
        let s = Scratch::new();
        let src = s.0.join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("a"), vec![1u8; 4096]).unwrap();
        std::fs::write(src.join("b"), vec![2u8; 100]).unwrap();
        let edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf::created(src, s.0.join("dst"))],
            staging: s.0.join("staging"),
            shelf: vec![],
        };
        let events = stream(Direction::Redo, edit);
        let (last, before) = events.split_last().unwrap();
        assert!(
            matches!(
                last,
                Event::Done {
                    breakage: crate::ops::undo::Breakage::None,
                    ..
                }
            ),
            "{last:?}"
        );
        let snaps: Vec<Snapshot> = before
            .iter()
            .map(|e| progress(e).expect("only progress precedes the terminal"))
            .collect();
        let fin = *snaps
            .last()
            .expect("a final snapshot precedes the terminal");
        assert_eq!(fin.phase, Phase::Determinate);
        assert!(fin.scan_done);
        assert_eq!((fin.total_bytes, fin.total_items), (4196, 2));
        assert_eq!((fin.done_bytes, fin.done_items), (4196, 2));
        assert!(snaps.windows(2).all(|w| w[0].done_bytes <= w[1].done_bytes));
        assert!(
            !s.0.join("data").read_dir().is_ok_and(|mut d| d
                .any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "journal")))),
            "a settled, acked reversal retires its journal"
        );
    }

    #[test]
    fn metadata_reversal_streams_indeterminate() {
        let s = Scratch::new();
        let dir = s.0.join("made");
        std::fs::create_dir(&dir).unwrap();
        let events = stream(
            Direction::Undo,
            FileEdit::MkDir {
                path: dir.clone(),
                created: Cell::new(true),
            },
        );
        let (last, before) = events.split_last().unwrap();
        assert!(matches!(last, Event::Done { .. }));
        let fin = before.last().and_then(progress).expect("final snapshot");
        assert_eq!(fin.phase, Phase::Indeterminate);
        assert_eq!((fin.total_bytes, fin.total_items), (0, 0));
        assert!(!dir.exists());
    }

    #[test]
    fn preparation_snapshot_is_indeterminate_despite_totals() {
        let p = Progress::new();
        transfer::scan(&[], &p);
        assert_eq!(Snapshot::of(&p).phase, Phase::Indeterminate);
        let fresh = Progress::new();
        assert_eq!(Snapshot::of(&fresh).phase, Phase::Scanning);
        let s = Scratch::new();
        std::fs::write(s.0.join("f"), b"12345").unwrap();
        let p = Progress::new();
        transfer::scan(&[s.0.join("f")], &p);
        assert_eq!(Snapshot::of(&p).phase, Phase::Determinate);
        p.set_preparing(true);
        assert_eq!(Snapshot::of(&p).phase, Phase::Indeterminate);
    }

    #[test]
    fn redo_scans_sources() {
        for kind in [JobKind::Copy, JobKind::Move] {
            let edit = job(
                kind,
                vec![
                    leaf("/a/x", "/b/x", Provenance::Created),
                    leaf(
                        "/a/y",
                        "/b/y",
                        Provenance::Merged {
                            staged: vec![],
                            added: vec!["/b/y/n".into()],
                        },
                    ),
                ],
            );
            assert_eq!(
                scan_targets(&edit, Direction::Redo),
                paths(&["/a/x", "/a/y"])
            );
        }
    }

    #[test]
    fn undo_move_scans_what_landed() {
        let edit = job(
            JobKind::Move,
            vec![
                leaf("/a/x", "/b/x", Provenance::Created),
                leaf(
                    "/a/m",
                    "/b/m",
                    Provenance::Merged {
                        staged: vec![crate::ops::staging::StagedRef {
                            slot: "000000".into(),
                            victim: "/b/m/overwritten".into(),
                        }],
                        added: vec![
                            "/b/m/new".into(),
                            "/b/m/new/child".into(),
                            "/b/m/other".into(),
                        ],
                    },
                ),
                leaf(
                    "/a/c",
                    "/b/c",
                    Provenance::Cleanup {
                        staged: vec![],
                        added: vec!["/b/c/partial".into()],
                    },
                ),
            ],
        );
        assert_eq!(
            scan_targets(&edit, Direction::Undo),
            paths(&["/b/m/new", "/b/m/other", "/b/m/overwritten", "/b/x"])
        );
    }

    #[test]
    fn undo_partial_move_scans_destination_copies_of_deleted_files() {
        let s = Scratch::new();
        let (src, dst) = (s.0.join("src"), s.0.join("dst"));
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        std::fs::write(dst.join("sub/gone"), b"moved").unwrap();
        std::fs::write(dst.join("kept"), b"still at source").unwrap();
        let edit = job(
            JobKind::Move,
            vec![Leaf {
                src: src.clone(),
                dst: dst.clone(),
                provenance: Provenance::PartialMove {
                    staged: vec![],
                    added: vec![dst.join("sub"), dst.join("kept")],
                    deleted: vec![src.join("sub"), src.join("sub/gone")],
                },
            }],
        );
        assert_eq!(
            scan_targets(&edit, Direction::Undo),
            vec![dst.join("sub/gone")]
        );
    }

    #[test]
    fn undo_copy_and_metadata_edits_have_no_targets() {
        let copy = job(
            JobKind::Copy,
            vec![leaf("/a/x", "/b/x", Provenance::Created)],
        );
        assert_eq!(scan_targets(&copy, Direction::Undo), Vec::<PathBuf>::new());
        let others = [
            FileEdit::Trash { src: "/t".into() },
            FileEdit::TrashBatch {
                srcs: vec!["/t".into()],
            },
            FileEdit::Rename {
                dir: "/d".into(),
                old: "a".into(),
                new: "b".into(),
            },
            FileEdit::MkDir {
                path: "/d".into(),
                created: Cell::new(true),
            },
            FileEdit::Touch {
                path: "/f".into(),
                created: Cell::new(true),
            },
        ];
        for edit in &others {
            for direction in [Direction::Undo, Direction::Redo] {
                assert!(scan_targets(edit, direction).is_empty(), "{edit}");
            }
        }
    }
}
