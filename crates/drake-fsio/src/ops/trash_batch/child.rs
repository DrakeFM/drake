use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use gio::prelude::FileExt;

use super::wire::{
    self, Code, Control, ControlParser, EndReason, FieldReader, Frame, Identity, Operand,
    RequestParser,
};

const EXIT_PROTOCOL: i32 = 2;
const EXIT_WRITE: i32 = 3;

struct Io {
    input: File,
    output: File,
    fields: FieldReader,
    eof: bool,
}

enum Next {
    Control(Control),
    Eof,
    Nothing,
}

impl Io {
    fn write(&mut self, frame: &Frame) {
        if self.output.write_all(&wire::encode_frame(frame)).is_err() {
            std::process::exit(EXIT_WRITE);
        }
    }

    fn fill(&mut self) -> std::io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        let mut chunk = [0u8; 8192];
        match self.input.read(&mut chunk) {
            Ok(0) => {
                self.eof = true;
                Ok(false)
            }
            Ok(n) => {
                self.fields.push(&chunk[..n]);
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(true),
            Err(e) => Err(e),
        }
    }

    fn control(
        &mut self,
        parser: &mut ControlParser,
        n: usize,
        block: bool,
    ) -> Result<Next, wire::WireError> {
        loop {
            if let Some(field) = self.fields.field(wire::MAX_FIELD)? {
                if let Some(c) = parser.field(&field, n)? {
                    return Ok(Next::Control(c));
                }
                continue;
            }
            match self.fill() {
                Ok(false) if self.eof => return Ok(Next::Eof),
                Ok(false) if !block => return Ok(Next::Nothing),
                Ok(_) => {}
                Err(_) => return Ok(Next::Eof),
            }
        }
    }
}

fn set_nonblocking(file: &File, on: bool) -> bool {
    let Ok(flags) = rustix::fs::fcntl_getfl(file) else {
        return false;
    };
    let flags = if on {
        flags | rustix::fs::OFlags::NONBLOCK
    } else {
        flags - rustix::fs::OFlags::NONBLOCK
    };
    rustix::fs::fcntl_setfl(file, flags).is_ok()
}

fn identity(meta: &std::fs::Metadata) -> Identity {
    Identity {
        dev: meta.dev(),
        ino: meta.ino(),
    }
}

fn code_of(e: &std::io::Error) -> Code {
    match e.kind() {
        std::io::ErrorKind::NotFound => Code::Gone,
        std::io::ErrorKind::PermissionDenied => Code::Perm,
        _ => Code::Other,
    }
}

fn gio_code(e: &gio::glib::Error) -> Code {
    if e.matches(gio::IOErrorEnum::NotSupported) {
        Code::NoTrash
    } else if e.matches(gio::IOErrorEnum::PermissionDenied) {
        Code::Perm
    } else if e.matches(gio::IOErrorEnum::NotFound) {
        Code::Gone
    } else {
        Code::Other
    }
}

fn failed(path: &Path, cause: impl Into<crate::ops::messages::OpCause>) -> String {
    crate::ops::messages::msg_op_path_failed(crate::ops::messages::OpVerb::Trash, path, cause)
}

// Intermediate components must be real directories, so symlinks cannot imply nesting.
fn container(ops: &[Operand], by_path: &HashMap<&[u8], usize>, i: usize) -> Option<usize> {
    let path = &ops[i].path;
    let mut cur = path.parent();
    let mut between: Vec<&Path> = Vec::new();
    while let Some(dir) = cur {
        between.push(dir);
        if let Some(&j) = by_path.get(dir.as_os_str().as_bytes()) {
            if j != i && wire::lexically_below(dir, path) {
                let real = between
                    .iter()
                    .all(|d| std::fs::symlink_metadata(d).is_ok_and(|m| m.file_type().is_dir()));
                return real.then_some(j);
            }
        }
        cur = dir.parent();
    }
    None
}

fn resolved_parent(
    path: &Path,
    cache: &mut HashMap<PathBuf, (PathBuf, Identity)>,
) -> std::io::Result<(PathBuf, Identity)> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| std::io::Error::other("has no parent folder"))?;
    if let Some(hit) = cache.get(parent) {
        return Ok(hit.clone());
    }
    let real = std::fs::canonicalize(parent)?;
    let meta = std::fs::metadata(&real)?;
    let value = (real, identity(&meta));
    cache.insert(parent.to_path_buf(), value.clone());
    Ok(value)
}

#[cfg(feature = "test-hooks")]
mod gate {
    pub(super) fn hold(point: &str, k: usize) -> bool {
        let Ok(spec) = std::env::var("DRAKE_TEST_TRASH_HOLD") else {
            return false;
        };
        let Some((p, n)) = spec.split_once(':') else {
            return false;
        };
        if p != point || n.parse::<usize>().ok() != Some(k) {
            return false;
        }
        let release = std::env::var_os("DRAKE_TEST_TRASH_RELEASE").map(std::path::PathBuf::from);
        loop {
            if release.as_ref().is_some_and(|r| r.exists()) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

#[cfg(not(feature = "test-hooks"))]
mod gate {
    pub(super) fn hold(_point: &str, _k: usize) -> bool {
        false
    }
}

/// Checks that `path` still names the identified operand, and reports `Fail`
/// for operand `i` when it does not.
fn still_identified(io: &mut Io, i: usize, path: &Path, id: Identity) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(m) if identity(&m) == id => true,
        Ok(_) => {
            io.write(&Frame::Fail {
                i,
                code: Code::Changed,
                message: crate::ops::messages::msg_trash_changed(path),
            });
            false
        }
        Err(e) => {
            io.write(&Frame::Fail {
                i,
                code: code_of(&e),
                message: failed(path, e),
            });
            false
        }
    }
}

pub fn run() -> i32 {
    drake_core::stop::ignore_termination();
    let (Ok(input), Ok(output)) = (
        std::io::stdin().as_fd().try_clone_to_owned(),
        std::io::stdout().as_fd().try_clone_to_owned(),
    ) else {
        return EXIT_PROTOCOL;
    };
    let mut io = Io {
        input: File::from(input),
        output: File::from(output),
        fields: FieldReader::new(),
        eof: false,
    };

    let mut parser = RequestParser::new();
    let ops = loop {
        match io.fields.field(wire::MAX_FIELD) {
            Ok(Some(field)) => match parser.field(&field) {
                Ok(Some(ops)) => break ops,
                Ok(None) => {}
                Err(_) => return EXIT_PROTOCOL,
            },
            Ok(None) => match io.fill() {
                Ok(true) => {}
                _ => return EXIT_PROTOCOL,
            },
            Err(_) => return EXIT_PROTOCOL,
        }
    };
    let n = ops.len();
    let mut control = ControlParser::new();

    let by_path: HashMap<&[u8], usize> = ops
        .iter()
        .enumerate()
        .map(|(i, o)| (o.path.as_os_str().as_bytes(), i))
        .collect();
    let mut parents = HashMap::new();
    let mut identified: Vec<Option<Identity>> = vec![None; n];
    let nonblocking = set_nonblocking(&io.input, true);
    for (i, op) in ops.iter().enumerate() {
        if nonblocking {
            match io.control(&mut control, n, false) {
                Ok(Next::Nothing) => {}
                Ok(Next::Control(Control::Stop) | Next::Eof) => {
                    io.write(&Frame::End(EndReason::Stopped));
                    return 0;
                }
                Ok(Next::Control(Control::Go(_))) | Err(_) => return EXIT_PROTOCOL,
            }
        }
        gate::hold("lstat1", i);
        let meta = match std::fs::symlink_metadata(&op.path) {
            Ok(m) => m,
            Err(e) => {
                io.write(&Frame::Fail {
                    i,
                    code: code_of(&e),
                    message: failed(&op.path, e),
                });
                continue;
            }
        };
        let id = identity(&meta);
        if op.expect.is_some_and(|x| x != id) {
            io.write(&Frame::Fail {
                i,
                code: Code::Changed,
                message: crate::ops::messages::msg_trash_changed(&op.path),
            });
            continue;
        }
        let (rparent, parent) = match resolved_parent(&op.path, &mut parents) {
            Ok(v) => v,
            Err(e) => {
                io.write(&Frame::Fail {
                    i,
                    code: Code::Other,
                    message: failed(&op.path, e),
                });
                continue;
            }
        };
        let under = container(&ops, &by_path, i);
        identified[i] = Some(id);
        io.write(&Frame::Id {
            i,
            id,
            parent,
            rparent,
            under,
        });
    }
    if nonblocking && !set_nonblocking(&io.input, false) {
        // The go handshake requires restoring blocking reads after phase 1.
        return EXIT_PROTOCOL;
    }

    for (i, op) in ops.iter().enumerate() {
        let Some(id) = identified[i] else { continue };
        gate::hold("lstat2", i);
        if !still_identified(&mut io, i, &op.path, id) {
            continue;
        }
        io.write(&Frame::Begin { i });
        gate::hold("before-read-go", i);
        match io.control(&mut control, n, true) {
            Ok(Next::Control(Control::Go(j))) if j == i => {}
            Ok(Next::Control(Control::Stop) | Next::Eof) => {
                io.write(&Frame::End(EndReason::Stopped));
                return 0;
            }
            _ => return EXIT_PROTOCOL,
        }
        gate::hold("after-go", i);
        // The wait for `Go` is unbounded, so the operand is checked again right
        // before the trash call: no IPC round trip separates that check from it.
        if !still_identified(&mut io, i, &op.path, id) {
            continue;
        }
        let result = gio::File::for_path(&op.path).trash(gio::Cancellable::NONE);
        gate::hold("after-trash", i);
        match result {
            Ok(()) => {
                #[cfg(feature = "test-hooks")]
                if std::env::var("DRAKE_TEST_TRASH_HOLD")
                    .is_ok_and(|s| s == format!("partial-done:{i}"))
                {
                    let frame = wire::encode_frame(&Frame::Done { i });
                    let _ = io.output.write_all(&frame[..frame.len() / 2]);
                    gate::hold("partial-done", i);
                }
                io.write(&Frame::Done { i });
            }
            Err(e) => io.write(&Frame::Fail {
                i,
                code: gio_code(&e),
                message: failed(&op.path, e),
            }),
        }
        gate::hold("after-done", i);
    }
    io.write(&Frame::End(EndReason::Complete));
    0
}
