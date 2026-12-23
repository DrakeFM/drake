use std::cell::Cell;
use std::io::{self, Read, Write};

use crate::ops::wire_codec::{
    get_leaf_vec, get_path_vec, invalid, put_bool, put_bytes, put_leaf_vec, put_opt_str,
    put_opt_uuid, put_osstr, put_path, put_path_vec, put_str, put_u32, put_u64, Cursor,
};
use crate::ops::wire_frame::{read_msg, read_msg_async, write_msg, write_msg_async};
use std::sync::Arc;

use uuid::Uuid;

use crate::ops::edit::{FileEdit, JobKind, TrashRef};
use crate::ops::undo::Breakage;
use crate::ops::undo::Direction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Scanning,
    Determinate,
    Indeterminate,
}

#[derive(Debug, Clone)]
pub enum Command {
    Start {
        id: Uuid,
        direction: Direction,
        edit: FileEdit,
        retry: Option<Uuid>,
    },
    Cancel,
    Ack,
    #[cfg(feature = "test-hooks")]
    TestGateRelease {
        fail: bool,
    },
}

#[derive(Debug, Clone)]
pub enum Event {
    #[cfg(feature = "test-hooks")]
    TestGateReached,
    Progress {
        phase: Phase,
        done_bytes: u64,
        done_items: u64,
        total_bytes: u64,
        total_items: u64,
        scan_done: bool,
    },
    Done {
        breakage: Breakage,
        message: Option<String>,
        edit: Option<FileEdit>,
        retry: Option<Uuid>,
    },
    Cancelled {
        edit: FileEdit,
    },
    Compensating,
    CompensationProgress {
        done_units: u64,
        total_units: Option<u64>,
        bytes: u64,
    },
    Failed {
        message: String,
        recovery_retained: bool,
        edit: Option<FileEdit>,
        retry: Option<Uuid>,
    },
}

const T_START: u8 = 1;
const T_CANCEL: u8 = 2;
const T_ACK: u8 = 3;
#[cfg(feature = "test-hooks")]
const T_TEST_GATE_RELEASE: u8 = 4;
#[cfg(feature = "test-hooks")]
const T_TEST_GATE_REACHED: u8 = 16;

const T_PROGRESS: u8 = 10;
const T_DONE: u8 = 11;
const T_CANCELLED: u8 = 12;
const T_FAILED: u8 = 13;
const T_COMPENSATING: u8 = 14;
const T_COMPENSATION_PROGRESS: u8 = 15;

fn put_trash_ref(buf: &mut Vec<u8>, t: &TrashRef) {
    put_path(buf, &t.src);
    put_path(buf, &t.info);
    put_path(buf, &t.payload);
    put_u64(buf, t.dev);
    put_u64(buf, t.ino);
}

fn get_trash_ref(c: &mut Cursor) -> io::Result<TrashRef> {
    Ok(TrashRef {
        src: c.path()?,
        info: c.path()?,
        payload: c.path()?,
        dev: c.u64()?,
        ino: c.u64()?,
    })
}

fn job_kind_byte(k: JobKind) -> u8 {
    match k {
        JobKind::Copy => 0,
        JobKind::Move => 1,
    }
}

fn job_kind_from(b: u8) -> io::Result<JobKind> {
    Ok(match b {
        0 => JobKind::Copy,
        1 => JobKind::Move,
        other => return Err(invalid(format!("unknown job kind {other}"))),
    })
}

fn direction_byte(d: Direction) -> u8 {
    match d {
        Direction::Undo => 0,
        Direction::Redo => 1,
    }
}

fn direction_from(b: u8) -> io::Result<Direction> {
    Ok(match b {
        0 => Direction::Undo,
        1 => Direction::Redo,
        other => return Err(invalid(format!("unknown direction {other}"))),
    })
}

fn breakage_byte(b: Breakage) -> u8 {
    match b {
        Breakage::None => 0,
        Breakage::Transient => 1,
        Breakage::Permanent => 2,
    }
}

fn breakage_from(b: u8) -> io::Result<Breakage> {
    Ok(match b {
        0 => Breakage::None,
        1 => Breakage::Transient,
        2 => Breakage::Permanent,
        other => return Err(invalid(format!("unknown breakage {other}"))),
    })
}

fn phase_byte(p: Phase) -> u8 {
    match p {
        Phase::Scanning => 0,
        Phase::Determinate => 1,
        Phase::Indeterminate => 2,
    }
}

fn phase_from(b: u8) -> io::Result<Phase> {
    Ok(match b {
        0 => Phase::Scanning,
        1 => Phase::Determinate,
        2 => Phase::Indeterminate,
        other => return Err(invalid(format!("unknown phase {other}"))),
    })
}

const E_RENAME: u8 = 0;
const E_TRASH: u8 = 1;
const E_TRASH_BATCH: u8 = 2;
const E_TRASH_EXACT: u8 = 3;
const E_JOB: u8 = 4;
const E_MKDIR: u8 = 5;
const E_TOUCH: u8 = 6;
const E_SYMLINK: u8 = 7;
const E_HARDLINK: u8 = 8;
const E_PASTED_BYTES: u8 = 9;
const E_LINK_REPLACED: u8 = 10;

// A length past u32 makes the payload exceed the frame limit, which write_msg refuses,
// or the journal limit, which `Log::append` refuses.
#[allow(clippy::cast_possible_truncation)]
fn put_edit(buf: &mut Vec<u8>, edit: &FileEdit) {
    match edit {
        FileEdit::Rename { dir, old, new } => {
            buf.push(E_RENAME);
            put_path(buf, dir);
            put_osstr(buf, old);
            put_osstr(buf, new);
        }
        FileEdit::Trash { src } => {
            buf.push(E_TRASH);
            put_path(buf, src);
        }
        FileEdit::TrashBatch { srcs } => {
            buf.push(E_TRASH_BATCH);
            put_path_vec(buf, srcs);
        }
        FileEdit::TrashExact { entries } => {
            buf.push(E_TRASH_EXACT);
            put_u32(buf, entries.len() as u32);
            for e in entries {
                put_trash_ref(buf, e);
            }
        }
        FileEdit::Job {
            kind,
            leaves,
            staging,
            shelf,
        } => {
            buf.push(E_JOB);
            buf.push(job_kind_byte(*kind));
            put_leaf_vec(buf, leaves);
            put_path(buf, staging);
            put_path_vec(buf, shelf);
        }
        FileEdit::MkDir { path, created } => {
            buf.push(E_MKDIR);
            put_path(buf, path);
            put_bool(buf, created.get());
        }
        FileEdit::Touch { path, created } => {
            buf.push(E_TOUCH);
            put_path(buf, path);
            put_bool(buf, created.get());
        }
        FileEdit::Symlink {
            target,
            link_path,
            created,
        } => {
            buf.push(E_SYMLINK);
            put_path(buf, target);
            put_path(buf, link_path);
            put_bool(buf, created.get());
        }
        FileEdit::Hardlink {
            target,
            link_path,
            created,
        } => {
            buf.push(E_HARDLINK);
            put_path(buf, target);
            put_path(buf, link_path);
            put_bool(buf, created.get());
        }
        FileEdit::PastedBytes {
            path,
            data,
            created,
        } => {
            buf.push(E_PASTED_BYTES);
            put_path(buf, path);
            put_bytes(buf, data);
            put_bool(buf, created.get());
        }
        FileEdit::LinkReplaced {
            dir,
            old_name,
            old_target,
            new_name,
            new_target,
        } => {
            buf.push(E_LINK_REPLACED);
            put_path(buf, dir);
            put_osstr(buf, old_name);
            put_path(buf, old_target);
            put_osstr(buf, new_name);
            put_path(buf, new_target);
        }
    }
}

fn get_edit(c: &mut Cursor) -> io::Result<FileEdit> {
    Ok(match c.byte()? {
        E_RENAME => FileEdit::Rename {
            dir: c.path()?,
            old: c.osstr()?,
            new: c.osstr()?,
        },
        E_TRASH => FileEdit::Trash { src: c.path()? },
        E_TRASH_BATCH => FileEdit::TrashBatch {
            srcs: get_path_vec(c)?,
        },
        E_TRASH_EXACT => {
            let n = c.u32()?;
            let entries = (0..n)
                .map(|_| get_trash_ref(c))
                .collect::<io::Result<Vec<_>>>()?;
            FileEdit::TrashExact { entries }
        }
        E_JOB => FileEdit::Job {
            kind: job_kind_from(c.byte()?)?,
            leaves: get_leaf_vec(c)?,
            staging: c.path()?,
            shelf: get_path_vec(c)?,
        },
        E_MKDIR => FileEdit::MkDir {
            path: c.path()?,
            created: Cell::new(c.bool()?),
        },
        E_TOUCH => FileEdit::Touch {
            path: c.path()?,
            created: Cell::new(c.bool()?),
        },
        E_SYMLINK => FileEdit::Symlink {
            target: c.path()?,
            link_path: c.path()?,
            created: Cell::new(c.bool()?),
        },
        E_HARDLINK => FileEdit::Hardlink {
            target: c.path()?,
            link_path: c.path()?,
            created: Cell::new(c.bool()?),
        },
        E_PASTED_BYTES => FileEdit::PastedBytes {
            path: c.path()?,
            data: Arc::new(c.bytes()?.to_vec()),
            created: Cell::new(c.bool()?),
        },
        E_LINK_REPLACED => {
            let edit = FileEdit::LinkReplaced {
                dir: c.path()?,
                old_name: c.osstr()?,
                old_target: c.path()?,
                new_name: c.osstr()?,
                new_target: c.path()?,
            };
            validate_link_edit(&edit)?;
            edit
        }
        other => return Err(invalid(format!("unknown edit variant {other}"))),
    })
}

/// A decoded link edit names one link in one folder: both names a single
/// path component, both targets non-empty, and something changed.
fn validate_link_edit(edit: &FileEdit) -> io::Result<()> {
    let FileEdit::LinkReplaced {
        dir,
        old_name,
        old_target,
        new_name,
        new_target,
    } = edit
    else {
        return Ok(());
    };
    let names =
        crate::ops::link_edit::valid_name(old_name) && crate::ops::link_edit::valid_name(new_name);
    let targets = !old_target.as_os_str().is_empty() && !new_target.as_os_str().is_empty();
    let changed = old_name != new_name || old_target != new_target;
    if dir.as_os_str().is_empty() || !names || !targets || !changed {
        return Err(invalid("invalid link edit"));
    }
    Ok(())
}

pub(crate) fn encode_edit(edit: &FileEdit) -> Vec<u8> {
    let mut buf = Vec::new();
    put_edit(&mut buf, edit);
    buf
}

pub(crate) fn decode_edit(bytes: &[u8]) -> io::Result<FileEdit> {
    let mut c = Cursor::new(bytes);
    let edit = get_edit(&mut c)?;
    if !c.finished() {
        return Err(invalid("trailing bytes after encoded edit"));
    }
    Ok(edit)
}

fn put_opt_edit(buf: &mut Vec<u8>, edit: Option<&FileEdit>) {
    match edit {
        Some(edit) => {
            buf.push(1);
            put_edit(buf, edit);
        }
        None => buf.push(0),
    }
}

fn get_opt_edit(c: &mut Cursor) -> io::Result<Option<FileEdit>> {
    Ok(if c.byte()? != 0 {
        Some(get_edit(c)?)
    } else {
        None
    })
}

impl Command {
    fn encode(&self) -> (u8, Vec<u8>) {
        match self {
            Command::Start {
                id,
                direction,
                edit,
                retry,
            } => {
                let mut buf = Vec::new();
                buf.extend_from_slice(id.as_bytes());
                buf.push(direction_byte(*direction));
                put_opt_uuid(&mut buf, retry.as_ref());
                put_edit(&mut buf, edit);
                (T_START, buf)
            }
            Command::Cancel => (T_CANCEL, Vec::new()),
            Command::Ack => (T_ACK, Vec::new()),
            #[cfg(feature = "test-hooks")]
            Command::TestGateRelease { fail } => (T_TEST_GATE_RELEASE, vec![u8::from(*fail)]),
        }
    }

    fn decode(tag: u8, payload: &[u8]) -> io::Result<Command> {
        Ok(match tag {
            T_START => {
                let mut c = Cursor::new(payload);
                let id = c.uuid()?;
                let direction = direction_from(c.byte()?)?;
                let retry = c.opt_uuid()?;
                let edit = get_edit(&mut c)?;
                Command::Start {
                    id,
                    direction,
                    edit,
                    retry,
                }
            }
            T_CANCEL => Command::Cancel,
            T_ACK => Command::Ack,
            #[cfg(feature = "test-hooks")]
            T_TEST_GATE_RELEASE if payload.len() == 1 => Command::TestGateRelease {
                fail: Cursor::new(payload).bool()?,
            },
            other => return Err(invalid(format!("unknown command tag {other}"))),
        })
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let (tag, payload) = self.encode();
        write_msg(w, tag, &payload)
    }

    pub fn read(r: &mut impl Read) -> io::Result<Option<Command>> {
        let Some((tag, payload)) = read_msg(r)? else {
            return Ok(None);
        };
        Ok(Some(Command::decode(tag, &payload)?))
    }
}

impl Event {
    fn encode(&self) -> (u8, Vec<u8>) {
        match self {
            #[cfg(feature = "test-hooks")]
            Event::TestGateReached => (T_TEST_GATE_REACHED, Vec::new()),
            Event::Progress {
                phase,
                done_bytes,
                done_items,
                total_bytes,
                total_items,
                scan_done,
            } => {
                let mut buf = Vec::with_capacity(34);
                buf.push(phase_byte(*phase));
                put_u64(&mut buf, *done_bytes);
                put_u64(&mut buf, *done_items);
                put_u64(&mut buf, *total_bytes);
                put_u64(&mut buf, *total_items);
                put_bool(&mut buf, *scan_done);
                (T_PROGRESS, buf)
            }
            Event::Done {
                breakage,
                message,
                edit,
                retry,
            } => {
                let mut buf = Vec::new();
                buf.push(breakage_byte(*breakage));
                put_opt_str(&mut buf, message.as_deref());
                put_opt_edit(&mut buf, edit.as_ref());
                put_opt_uuid(&mut buf, retry.as_ref());
                (T_DONE, buf)
            }
            Event::Cancelled { edit } => {
                let mut buf = Vec::new();
                put_opt_edit(&mut buf, Some(edit));
                (T_CANCELLED, buf)
            }
            Event::Compensating => (T_COMPENSATING, Vec::new()),
            Event::CompensationProgress {
                done_units,
                total_units,
                bytes,
            } => {
                let mut buf = Vec::with_capacity(25);
                put_u64(&mut buf, *done_units);
                put_bool(&mut buf, total_units.is_some());
                put_u64(&mut buf, total_units.unwrap_or(0));
                put_u64(&mut buf, *bytes);
                (T_COMPENSATION_PROGRESS, buf)
            }
            Event::Failed {
                message,
                recovery_retained,
                edit,
                retry,
            } => {
                let mut buf = Vec::new();
                put_bool(&mut buf, *recovery_retained);
                put_str(&mut buf, message);
                put_opt_edit(&mut buf, edit.as_ref());
                put_opt_uuid(&mut buf, retry.as_ref());
                (T_FAILED, buf)
            }
        }
    }

    fn decode(tag: u8, payload: &[u8]) -> io::Result<Event> {
        Ok(match tag {
            T_PROGRESS => {
                let mut c = Cursor::new(payload);
                Event::Progress {
                    phase: phase_from(c.byte()?)?,
                    done_bytes: c.u64()?,
                    done_items: c.u64()?,
                    total_bytes: c.u64()?,
                    total_items: c.u64()?,
                    scan_done: c.bool()?,
                }
            }
            T_DONE => {
                let mut c = Cursor::new(payload);
                Event::Done {
                    breakage: breakage_from(c.byte()?)?,
                    message: c.opt_str()?,
                    edit: get_opt_edit(&mut c)?,
                    retry: c.opt_uuid()?,
                }
            }
            T_CANCELLED => {
                let mut c = Cursor::new(payload);
                let edit = get_opt_edit(&mut c)?
                    .ok_or_else(|| invalid("cancelled event without its original edit"))?;
                Event::Cancelled { edit }
            }
            T_COMPENSATING => Event::Compensating,
            #[cfg(feature = "test-hooks")]
            T_TEST_GATE_REACHED if payload.is_empty() => Event::TestGateReached,
            T_COMPENSATION_PROGRESS => {
                let mut c = Cursor::new(payload);
                let done_units = c.u64()?;
                let known = c.bool()?;
                let total = c.u64()?;
                let bytes = c.u64()?;
                let total_units = known.then_some(total);
                if total_units.is_some_and(|t| done_units > t) || (!known && total != 0) {
                    return Err(invalid("invalid compensation unit counts"));
                }
                Event::CompensationProgress {
                    done_units,
                    total_units,
                    bytes,
                }
            }
            T_FAILED => {
                let mut c = Cursor::new(payload);
                let recovery_retained = c.bool()?;
                let message = c.string()?;
                let edit = get_opt_edit(&mut c)?;
                let retry = c.opt_uuid()?;
                Event::Failed {
                    message,
                    recovery_retained,
                    edit,
                    retry,
                }
            }
            other => return Err(invalid(format!("unknown event tag {other}"))),
        })
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let (tag, payload) = self.encode();
        write_msg(w, tag, &payload)
    }

    pub fn read(r: &mut impl Read) -> io::Result<Option<Event>> {
        let Some((tag, payload)) = read_msg(r)? else {
            return Ok(None);
        };
        Ok(Some(Event::decode(tag, &payload)?))
    }
}

use tokio::io::{AsyncReadExt, AsyncWriteExt};

impl Command {
    /// Takes ownership so the future stays `Send`; encoding precedes the await.
    pub async fn write_async(self, w: &mut (impl AsyncWriteExt + Unpin)) -> io::Result<()> {
        let (tag, payload) = self.encode();
        write_msg_async(w, tag, &payload).await
    }
}

impl Event {
    pub(crate) fn from_frame(tag: u8, payload: &[u8]) -> io::Result<Event> {
        Event::decode(tag, payload)
    }

    pub async fn read_async(r: &mut (impl AsyncReadExt + Unpin)) -> io::Result<Option<Event>> {
        let Some((tag, payload)) = read_msg_async(r).await? else {
            return Ok(None);
        };
        Ok(Some(Event::decode(tag, &payload)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::edit::{Leaf, Provenance};
    use crate::ops::staging::StagedRef;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    fn staged(slot: &str, victim: &str) -> StagedRef {
        StagedRef {
            slot: slot.into(),
            victim: victim.into(),
        }
    }

    fn weird() -> PathBuf {
        PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe-weird\tname"))
    }

    fn all_edits() -> Vec<FileEdit> {
        vec![
            FileEdit::Rename {
                dir: weird(),
                old: std::ffi::OsStr::from_bytes(b"\xffold").to_os_string(),
                new: "new".into(),
            },
            FileEdit::Trash { src: weird() },
            FileEdit::TrashBatch {
                srcs: vec![weird(), "/a/b".into()],
            },
            FileEdit::TrashExact {
                entries: vec![TrashRef {
                    src: weird(),
                    info: "/t/info".into(),
                    payload: weird(),
                    dev: 0,
                    ino: u64::MAX,
                }],
            },
            FileEdit::Job {
                kind: JobKind::Move,
                leaves: vec![
                    Leaf {
                        src: weird(),
                        dst: "/d/a".into(),
                        provenance: Provenance::Created,
                    },
                    Leaf {
                        src: "/s/b".into(),
                        dst: "/d/b".into(),
                        provenance: Provenance::Replaced {
                            staged: staged("000001", "/d/b"),
                        },
                    },
                    Leaf {
                        src: "/s/c".into(),
                        dst: "/d/c".into(),
                        provenance: Provenance::Merged {
                            staged: vec![staged("000002", "/d/c/x")],
                            added: vec!["/d/c/y".into()],
                        },
                    },
                    Leaf {
                        src: "/s/d".into(),
                        dst: "/d/d".into(),
                        provenance: Provenance::PartialMove {
                            staged: vec![staged("000003", "/d/d/z")],
                            added: vec!["/d/d/w".into()],
                            deleted: vec![weird()],
                        },
                    },
                ],
                staging: "/staging/x".into(),
                shelf: vec![weird()],
            },
            FileEdit::MkDir {
                path: weird(),
                created: Cell::new(true),
            },
            FileEdit::Touch {
                path: "/t/f".into(),
                created: Cell::new(false),
            },
            FileEdit::Symlink {
                target: weird(),
                link_path: "/l".into(),
                created: Cell::new(true),
            },
            FileEdit::Hardlink {
                target: "/t".into(),
                link_path: weird(),
                created: Cell::new(false),
            },
            FileEdit::PastedBytes {
                path: weird(),
                data: Arc::new(vec![0u8, 0xff, 0x00, 0x42]),
                created: Cell::new(true),
            },
            link_edit(b"\xffold", b"../t\xfe", b"new", b"/abs"),
        ]
    }

    fn link_edit(old: &[u8], old_target: &[u8], new: &[u8], new_target: &[u8]) -> FileEdit {
        let os = |b: &[u8]| std::ffi::OsStr::from_bytes(b).to_os_string();
        FileEdit::LinkReplaced {
            dir: weird(),
            old_name: os(old),
            old_target: os(old_target).into(),
            new_name: os(new),
            new_target: os(new_target).into(),
        }
    }

    #[test]
    fn a_decoded_link_edit_names_one_link_and_a_change() {
        for (e, why) in [
            (link_edit(b"", b"t", b"n", b"u"), "empty old name"),
            (
                link_edit(b"a", b"t", b"x/y", b"u"),
                "a path as the new name",
            ),
            (link_edit(b"a", b"t", b"..", b"u"), "dot-dot"),
            (link_edit(b"a", b"", b"b", b"u"), "empty old target"),
            (link_edit(b"a", b"t", b"b", b""), "empty new target"),
            (link_edit(b"a", b"t", b"a", b"t"), "nothing changed"),
        ] {
            assert!(decode_edit(&edit_bytes(&e)).is_err(), "{why} decoded");
        }
        let raw = |b: &[u8]| std::ffi::OsStr::from_bytes(b).to_os_string();
        let e = FileEdit::LinkReplaced {
            dir: weird(),
            old_name: raw(b"\xfe"),
            old_target: raw(b"\xfd").into(),
            new_name: raw(b"\xfe"),
            new_target: raw(b"t\xfc").into(),
        };
        let FileEdit::LinkReplaced {
            old_name,
            old_target,
            new_target,
            ..
        } = decode_edit(&edit_bytes(&e)).unwrap()
        else {
            panic!()
        };
        assert_eq!(old_name.as_bytes(), b"\xfe");
        assert_eq!(old_target.as_os_str().as_bytes(), b"\xfd");
        assert_eq!(new_target.as_os_str().as_bytes(), b"t\xfc");
    }

    fn edit_bytes(e: &FileEdit) -> Vec<u8> {
        let mut b = Vec::new();
        put_edit(&mut b, e);
        b
    }

    #[test]
    fn every_file_edit_variant_roundtrips_byte_exact() {
        for e in all_edits() {
            let bytes = edit_bytes(&e);
            let mut c = Cursor::new(&bytes);
            let back = get_edit(&mut c).unwrap();
            assert!(c.finished(), "codec left trailing bytes for {e}");
            assert_eq!(edit_bytes(&back), bytes, "round-trip changed {e}");
        }
    }

    #[test]
    fn non_utf8_path_survives_exactly() {
        let e = FileEdit::Trash { src: weird() };
        let bytes = edit_bytes(&e);
        let mut c = Cursor::new(&bytes);
        let FileEdit::Trash { src } = get_edit(&mut c).unwrap() else {
            panic!()
        };
        assert_eq!(src.as_os_str().as_bytes(), b"/tmp/\xff\xfe-weird\tname");
    }

    fn cmd_bytes(c: &Command) -> Vec<u8> {
        let mut b = Vec::new();
        c.write(&mut b).unwrap();
        b
    }

    fn ev_bytes(e: &Event) -> Vec<u8> {
        let mut b = Vec::new();
        e.write(&mut b).unwrap();
        b
    }

    #[test]
    fn command_roundtrips() {
        let cmds = vec![
            Command::Start {
                id: Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788),
                direction: Direction::Redo,
                edit: FileEdit::Trash { src: weird() },
                retry: Some(Uuid::from_u128(1)),
            },
            Command::Start {
                id: Uuid::from_u128(9),
                direction: Direction::Undo,
                edit: FileEdit::TrashBatch {
                    srcs: vec!["/a".into()],
                },
                retry: None,
            },
            Command::Cancel,
            Command::Ack,
            #[cfg(feature = "test-hooks")]
            Command::TestGateRelease { fail: false },
            #[cfg(feature = "test-hooks")]
            Command::TestGateRelease { fail: true },
        ];
        let mut buf = Vec::new();
        for c in &cmds {
            c.write(&mut buf).unwrap();
        }
        let mut cur = &buf[..];
        for c in &cmds {
            let back = Command::read(&mut cur).unwrap().expect("a command");
            assert_eq!(cmd_bytes(&back), cmd_bytes(c));
        }
        assert!(Command::read(&mut cur).unwrap().is_none());
    }

    #[test]
    fn event_roundtrips_all_terminals_and_progress() {
        let events = vec![
            Event::Progress {
                phase: Phase::Determinate,
                done_bytes: 1 << 40,
                done_items: 3,
                total_bytes: 1 << 41,
                total_items: 9,
                scan_done: true,
            },
            Event::Progress {
                phase: Phase::Indeterminate,
                done_bytes: 0,
                done_items: 0,
                total_bytes: 0,
                total_items: 0,
                scan_done: false,
            },
            Event::Done {
                breakage: Breakage::None,
                message: None,
                edit: Some(FileEdit::TrashExact {
                    entries: vec![TrashRef {
                        src: weird(),
                        info: "/i".into(),
                        payload: "/p".into(),
                        dev: 7,
                        ino: 8,
                    }],
                }),
                retry: None,
            },
            Event::Done {
                breakage: Breakage::Transient,
                message: Some("retained".into()),
                edit: None,
                retry: Some(Uuid::from_u128(42)),
            },
            Event::Cancelled {
                edit: FileEdit::Trash { src: "/x".into() },
            },
            Event::Compensating,
            #[cfg(feature = "test-hooks")]
            Event::TestGateReached,
            Event::CompensationProgress {
                done_units: 0,
                total_units: None,
                bytes: 0,
            },
            Event::CompensationProgress {
                done_units: 3,
                total_units: Some(7),
                bytes: 1 << 40,
            },
            Event::Failed {
                message: "disk full".into(),
                recovery_retained: true,
                edit: None,
                retry: Some(Uuid::from_u128(5)),
            },
        ];
        let mut buf = Vec::new();
        for e in &events {
            e.write(&mut buf).unwrap();
        }
        let mut cur = &buf[..];
        for e in &events {
            let back = Event::read(&mut cur).unwrap().expect("an event");
            assert_eq!(ev_bytes(&back), ev_bytes(e));
        }
        assert!(Event::read(&mut cur).unwrap().is_none());
    }

    #[test]
    fn unknown_tags_and_truncation_error() {
        let buf = [99u8, 0, 0, 0, 0];
        assert!(Command::read(&mut &buf[..]).is_err());
        assert!(Event::read(&mut &buf[..]).is_err());
        let buf = [T_DONE, 4, 0, 0, 0, 1, 2];
        assert!(Event::read(&mut &buf[..]).is_err());
    }

    #[test]
    fn invalid_cancel_contracts_are_rejected() {
        let mut payload = Vec::new();
        put_opt_edit(&mut payload, None);
        let mut buf = Vec::new();
        write_msg(&mut buf, T_CANCELLED, &payload).unwrap();
        assert!(Event::read(&mut &buf[..]).is_err());
        for (done, known, total) in [(8u64, true, 7u64), (0, false, 5)] {
            let mut payload = Vec::new();
            put_u64(&mut payload, done);
            put_bool(&mut payload, known);
            put_u64(&mut payload, total);
            put_u64(&mut payload, 0);
            let mut buf = Vec::new();
            write_msg(&mut buf, T_COMPENSATION_PROGRESS, &payload).unwrap();
            assert!(
                Event::read(&mut &buf[..]).is_err(),
                "{done}/{known}/{total}"
            );
        }
    }
}
