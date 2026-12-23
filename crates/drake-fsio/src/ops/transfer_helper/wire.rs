//! ```text
//! [u8 tag][u32 le length][length bytes payload]
//! ```

use std::io::{self, Read, Write};

use crate::ops::wire_codec::{
    get_leaf_vec, get_path_vec, invalid, put_leaf_vec, put_path, put_path_vec, put_str, Cursor,
};
use crate::ops::wire_frame::{read_msg, read_msg_async, write_msg, write_msg_async};
use std::path::PathBuf;

use crate::ops::edit::Leaf;
use drake_core::command::{ConflictPolicy, JobKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Start {
        id: uuid::Uuid,
        kind: JobKind,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        conflict: ConflictPolicy,
    },
    Cancel,
    Ack,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Progress {
        bytes: u64,
        items: u64,
    },
    LeafCommitted {
        index: u32,
    },
    Done {
        committed: Vec<PathBuf>,
        leaves: Vec<Leaf>,
        staging: PathBuf,
    },
    Cancelled {
        recovery_retained: bool,
    },
    Failed {
        message: String,
        recovery_retained: bool,
    },
}

const T_START: u8 = 1;
const T_CANCEL: u8 = 2;
const T_ACK: u8 = 3;

const T_PROGRESS: u8 = 10;
const T_LEAF_COMMITTED: u8 = 11;
const T_DONE: u8 = 12;
const T_CANCELLED: u8 = 13;
const T_FAILED: u8 = 14;

fn job_kind_byte(k: JobKind) -> u8 {
    match k {
        JobKind::Copy => 0,
        JobKind::Move => 1,
        JobKind::Trash => 2,
        JobKind::Delete => 3,
        JobKind::Mutate => 4,
    }
}

fn job_kind_from(b: u8) -> io::Result<JobKind> {
    Ok(match b {
        0 => JobKind::Copy,
        1 => JobKind::Move,
        2 => JobKind::Trash,
        3 => JobKind::Delete,
        4 => JobKind::Mutate,
        other => return Err(invalid(format!("unknown job kind {other}"))),
    })
}

fn conflict_byte(c: ConflictPolicy) -> u8 {
    match c {
        ConflictPolicy::KeepBoth => 0,
        ConflictPolicy::Overwrite => 1,
        ConflictPolicy::Skip => 2,
    }
}

fn conflict_from(b: u8) -> io::Result<ConflictPolicy> {
    Ok(match b {
        0 => ConflictPolicy::KeepBoth,
        1 => ConflictPolicy::Overwrite,
        2 => ConflictPolicy::Skip,
        other => return Err(invalid(format!("unknown conflict policy {other}"))),
    })
}

impl Command {
    fn encode(&self) -> (u8, Vec<u8>) {
        match self {
            Command::Start {
                id,
                kind,
                sources,
                dest,
                conflict,
            } => {
                let mut buf = Vec::new();
                buf.extend_from_slice(id.as_bytes());
                buf.push(job_kind_byte(*kind));
                buf.push(conflict_byte(*conflict));
                put_path_vec(&mut buf, sources);
                put_path(&mut buf, dest);
                (T_START, buf)
            }
            Command::Cancel => (T_CANCEL, Vec::new()),
            Command::Ack => (T_ACK, Vec::new()),
        }
    }

    fn decode(tag: u8, payload: &[u8]) -> io::Result<Command> {
        Ok(match tag {
            T_START => {
                let mut c = Cursor::new(payload);
                let id = uuid::Uuid::from_slice(c.take(16)?)
                    .map_err(|_| invalid("bad uuid in Start"))?;
                let kind = job_kind_from(c.take(1)?[0])?;
                let conflict = conflict_from(c.take(1)?[0])?;
                let sources = get_path_vec(&mut c)?;
                let dest = c.path()?;
                Command::Start {
                    id,
                    kind,
                    sources,
                    dest,
                    conflict,
                }
            }
            T_CANCEL => Command::Cancel,
            T_ACK => Command::Ack,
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
            Event::Progress { bytes, items } => {
                let mut buf = Vec::with_capacity(16);
                buf.extend_from_slice(&bytes.to_le_bytes());
                buf.extend_from_slice(&items.to_le_bytes());
                (T_PROGRESS, buf)
            }
            Event::LeafCommitted { index } => (T_LEAF_COMMITTED, index.to_le_bytes().to_vec()),
            Event::Done {
                committed,
                leaves,
                staging,
            } => {
                let mut buf = Vec::new();
                put_path_vec(&mut buf, committed);
                put_leaf_vec(&mut buf, leaves);
                put_path(&mut buf, staging);
                (T_DONE, buf)
            }
            Event::Cancelled { recovery_retained } => {
                (T_CANCELLED, vec![u8::from(*recovery_retained)])
            }
            Event::Failed {
                message,
                recovery_retained,
            } => {
                let mut buf = Vec::new();
                buf.push(u8::from(*recovery_retained));
                put_str(&mut buf, message);
                (T_FAILED, buf)
            }
        }
    }

    fn decode(tag: u8, payload: &[u8]) -> io::Result<Event> {
        Ok(match tag {
            T_PROGRESS => {
                let mut c = Cursor::new(payload);
                Event::Progress {
                    bytes: c.u64()?,
                    items: c.u64()?,
                }
            }
            T_LEAF_COMMITTED => {
                let mut c = Cursor::new(payload);
                Event::LeafCommitted { index: c.u32()? }
            }
            T_DONE => {
                let mut c = Cursor::new(payload);
                let committed = get_path_vec(&mut c)?;
                let leaves = get_leaf_vec(&mut c)?;
                let staging = c.path()?;
                Event::Done {
                    committed,
                    leaves,
                    staging,
                }
            }
            T_CANCELLED => {
                let mut c = Cursor::new(payload);
                Event::Cancelled {
                    recovery_retained: c.take(1)?[0] != 0,
                }
            }
            T_FAILED => {
                let mut c = Cursor::new(payload);
                let recovery_retained = c.take(1)?[0] != 0;
                let message = c.string()?;
                Event::Failed {
                    message,
                    recovery_retained,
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
    pub async fn write_async(&self, w: &mut (impl AsyncWriteExt + Unpin)) -> io::Result<()> {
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
    use crate::ops::edit::Provenance;
    use crate::ops::staging::StagedRef;

    fn staged(slot: &str, victim: &str) -> StagedRef {
        StagedRef {
            slot: slot.into(),
            victim: victim.into(),
        }
    }

    #[test]
    fn command_roundtrips() {
        let cmds = vec![
            Command::Start {
                id: uuid::Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788),
                kind: JobKind::Move,
                sources: vec!["/a/x".into(), "/a/weird\ttab\nnl".into()],
                dest: "/dst".into(),
                conflict: ConflictPolicy::Overwrite,
            },
            Command::Cancel,
            Command::Ack,
        ];
        let mut buf = Vec::new();
        for c in &cmds {
            c.write(&mut buf).unwrap();
        }
        let mut cur = &buf[..];
        for c in &cmds {
            assert_eq!(Command::read(&mut cur).unwrap().as_ref(), Some(c));
        }
        assert_eq!(Command::read(&mut cur).unwrap(), None);
    }

    #[test]
    fn event_roundtrips_all_provenance_shapes() {
        let leaves = vec![
            Leaf {
                src: "/s/a".into(),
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
                    deleted: vec!["/s/d/z".into()],
                },
            },
        ];
        let events = vec![
            Event::Progress {
                bytes: 1 << 40,
                items: 42,
            },
            Event::LeafCommitted { index: 7 },
            Event::Done {
                committed: vec!["/d/a".into(), "/d/b".into()],
                leaves,
                staging: "/staging/deadbeef".into(),
            },
            Event::Cancelled {
                recovery_retained: true,
            },
            Event::Failed {
                message: "disk full".into(),
                recovery_retained: false,
            },
        ];
        let mut buf = Vec::new();
        for e in &events {
            e.write(&mut buf).unwrap();
        }
        let mut cur = &buf[..];
        for e in &events {
            assert_eq!(Event::read(&mut cur).unwrap().as_ref(), Some(e));
        }
        assert_eq!(Event::read(&mut cur).unwrap(), None);
    }

    #[test]
    fn progress_payload_with_nul_bytes_roundtrips() {
        let e = Event::Progress { bytes: 0, items: 0 };
        let mut buf = Vec::new();
        e.write(&mut buf).unwrap();
        let mut cur = &buf[..];
        assert_eq!(Event::read(&mut cur).unwrap(), Some(e));
    }

    #[test]
    fn unknown_tags_error() {
        let buf = [99u8, 0, 0, 0, 0];
        assert!(Command::read(&mut &buf[..]).is_err());
        assert!(Event::read(&mut &buf[..]).is_err());
    }

    #[test]
    fn truncated_payload_is_error() {
        let buf = [T_DONE, 4, 0, 0, 0, 1, 2];
        assert!(Event::read(&mut &buf[..]).is_err());
    }
}
