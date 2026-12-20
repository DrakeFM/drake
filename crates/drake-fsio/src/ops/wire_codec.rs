//! Field codecs shared by the transfer and reversal helper wires: length-prefixed
//! bytes, paths and counts, and the leaf, provenance and staging records both carry.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::ops::edit::{Leaf, Provenance};
use crate::ops::staging::StagedRef;

// A length past u32 makes the payload exceed the frame limit, which write_msg refuses,
// or the journal limit, which `Log::append` refuses.
#[allow(clippy::cast_possible_truncation)]
pub(super) fn put_bytes(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    buf.extend_from_slice(bytes);
}

pub(super) fn put_path(buf: &mut Vec<u8>, p: &Path) {
    put_bytes(buf, path_bytes(p));
}

pub(super) fn put_osstr(buf: &mut Vec<u8>, s: &OsString) {
    put_bytes(buf, osstr_bytes(s));
}

pub(super) fn put_str(buf: &mut Vec<u8>, s: &str) {
    put_bytes(buf, s.as_bytes());
}

pub(super) fn put_u32(buf: &mut Vec<u8>, n: u32) {
    buf.extend_from_slice(&n.to_le_bytes());
}

pub(super) fn put_u64(buf: &mut Vec<u8>, n: u64) {
    buf.extend_from_slice(&n.to_le_bytes());
}

pub(super) fn put_bool(buf: &mut Vec<u8>, b: bool) {
    buf.push(u8::from(b));
}

pub(super) fn put_opt_str(buf: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(s) => {
            buf.push(1);
            put_str(buf, s);
        }
        None => buf.push(0),
    }
}

pub(super) fn put_opt_uuid(buf: &mut Vec<u8>, id: Option<&Uuid>) {
    match id {
        Some(id) => {
            buf.push(1);
            buf.extend_from_slice(id.as_bytes());
        }
        None => buf.push(0),
    }
}

pub(super) struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// True once every byte has been read.
    pub(super) fn finished(&self) -> bool {
        self.pos == self.buf.len()
    }

    pub(super) fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|e| *e <= self.buf.len());
        match end {
            Some(end) => {
                let slice = &self.buf[self.pos..end];
                self.pos = end;
                Ok(slice)
            }
            None => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "payload truncated",
            )),
        }
    }

    pub(super) fn byte(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub(super) fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub(super) fn bool(&mut self) -> io::Result<bool> {
        Ok(self.byte()? != 0)
    }

    pub(super) fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let len = self.u32()? as usize;
        self.take(len)
    }

    pub(super) fn path(&mut self) -> io::Result<PathBuf> {
        Ok(bytes_to_path(self.bytes()?))
    }

    pub(super) fn osstr(&mut self) -> io::Result<OsString> {
        Ok(bytes_to_osstr(self.bytes()?))
    }

    pub(super) fn string(&mut self) -> io::Result<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }

    pub(super) fn uuid(&mut self) -> io::Result<Uuid> {
        Uuid::from_slice(self.take(16)?).map_err(|_| invalid("bad uuid"))
    }

    pub(super) fn opt_str(&mut self) -> io::Result<Option<String>> {
        Ok(if self.byte()? != 0 {
            Some(self.string()?)
        } else {
            None
        })
    }

    pub(super) fn opt_uuid(&mut self) -> io::Result<Option<Uuid>> {
        Ok(if self.byte()? != 0 {
            Some(self.uuid()?)
        } else {
            None
        })
    }
}

pub(super) fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

pub(super) fn put_staged(buf: &mut Vec<u8>, s: &StagedRef) {
    put_str(buf, &s.slot);
    put_path(buf, &s.victim);
}

pub(super) fn get_staged(c: &mut Cursor) -> io::Result<StagedRef> {
    Ok(StagedRef {
        slot: c.string()?,
        victim: c.path()?,
    })
}

// A length past u32 makes the payload exceed the frame limit, which write_msg refuses,
// or the journal limit, which `Log::append` refuses.
#[allow(clippy::cast_possible_truncation)]
pub(super) fn put_staged_vec(buf: &mut Vec<u8>, v: &[StagedRef]) {
    put_u32(buf, v.len() as u32);
    for s in v {
        put_staged(buf, s);
    }
}

pub(super) fn get_staged_vec(c: &mut Cursor) -> io::Result<Vec<StagedRef>> {
    let n = c.u32()?;
    (0..n).map(|_| get_staged(c)).collect()
}

// A length past u32 makes the payload exceed the frame limit, which write_msg refuses,
// or the journal limit, which `Log::append` refuses.
#[allow(clippy::cast_possible_truncation)]
pub(super) fn put_path_vec(buf: &mut Vec<u8>, v: &[PathBuf]) {
    put_u32(buf, v.len() as u32);
    for p in v {
        put_path(buf, p);
    }
}

pub(super) fn get_path_vec(c: &mut Cursor) -> io::Result<Vec<PathBuf>> {
    let n = c.u32()?;
    (0..n).map(|_| c.path()).collect()
}

pub(super) const P_CREATED: u8 = 0;

pub(super) const P_REPLACED: u8 = 1;

pub(super) const P_MERGED: u8 = 2;

pub(super) const P_CLEANUP: u8 = 3;

pub(super) const P_PARTIAL_MOVE: u8 = 4;

pub(super) fn put_provenance(buf: &mut Vec<u8>, p: &Provenance) {
    match p {
        Provenance::Created => buf.push(P_CREATED),
        Provenance::Replaced { staged } => {
            buf.push(P_REPLACED);
            put_staged(buf, staged);
        }
        Provenance::Merged { staged, added } => {
            buf.push(P_MERGED);
            put_staged_vec(buf, staged);
            put_path_vec(buf, added);
        }
        Provenance::Cleanup { staged, added } => {
            buf.push(P_CLEANUP);
            put_staged_vec(buf, staged);
            put_path_vec(buf, added);
        }
        Provenance::PartialMove {
            staged,
            added,
            deleted,
        } => {
            buf.push(P_PARTIAL_MOVE);
            put_staged_vec(buf, staged);
            put_path_vec(buf, added);
            put_path_vec(buf, deleted);
        }
    }
}

pub(super) fn get_provenance(c: &mut Cursor) -> io::Result<Provenance> {
    Ok(match c.byte()? {
        P_CREATED => Provenance::Created,
        P_REPLACED => Provenance::Replaced {
            staged: get_staged(c)?,
        },
        P_MERGED => Provenance::Merged {
            staged: get_staged_vec(c)?,
            added: get_path_vec(c)?,
        },
        P_CLEANUP => Provenance::Cleanup {
            staged: get_staged_vec(c)?,
            added: get_path_vec(c)?,
        },
        P_PARTIAL_MOVE => Provenance::PartialMove {
            staged: get_staged_vec(c)?,
            added: get_path_vec(c)?,
            deleted: get_path_vec(c)?,
        },
        other => return Err(invalid(format!("unknown provenance discriminant {other}"))),
    })
}

pub(super) fn put_leaf(buf: &mut Vec<u8>, leaf: &Leaf) {
    put_path(buf, &leaf.src);
    put_path(buf, &leaf.dst);
    put_provenance(buf, &leaf.provenance);
}

pub(super) fn get_leaf(c: &mut Cursor) -> io::Result<Leaf> {
    Ok(Leaf {
        src: c.path()?,
        dst: c.path()?,
        provenance: get_provenance(c)?,
    })
}

// A length past u32 makes the payload exceed the frame limit, which write_msg refuses,
// or the journal limit, which `Log::append` refuses.
#[allow(clippy::cast_possible_truncation)]
pub(super) fn put_leaf_vec(buf: &mut Vec<u8>, v: &[Leaf]) {
    put_u32(buf, v.len() as u32);
    for l in v {
        put_leaf(buf, l);
    }
}

pub(super) fn get_leaf_vec(c: &mut Cursor) -> io::Result<Vec<Leaf>> {
    let n = c.u32()?;
    (0..n).map(|_| get_leaf(c)).collect()
}

#[cfg(unix)]
pub(super) fn path_bytes(p: &Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes()
}

#[cfg(unix)]
pub(super) fn osstr_bytes(s: &OsString) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    s.as_os_str().as_bytes()
}

#[cfg(unix)]
pub(super) fn bytes_to_path(raw: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(raw))
}

#[cfg(unix)]
pub(super) fn bytes_to_osstr(raw: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(raw).to_os_string()
}
