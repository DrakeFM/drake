use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use drake_core::effect::MutationCommit;

pub(crate) fn mutate_deadline() -> Duration {
    crate::ops::deadlines::current().mutate
}

#[derive(Debug, Clone)]
pub enum MutationReq {
    Rename {
        src: PathBuf,
        new_name: String,
    },
    Mkdir {
        path: PathBuf,
    },
    Touch {
        path: PathBuf,
    },
    Symlink {
        target: PathBuf,
        link_path: PathBuf,
    },
    Hardlink {
        target: PathBuf,
        link_path: PathBuf,
    },
    CreateUnique {
        dir: PathBuf,
        stem: String,
        kind: drake_core::command::UniqueCreateKind,
    },
}

impl MutationReq {
    pub fn lock_paths(&self) -> Vec<PathBuf> {
        match self {
            MutationReq::Rename { src, new_name } => {
                let mut v = vec![src.clone()];
                if let Some(parent) = src.parent() {
                    v.push(parent.join(new_name));
                }
                v
            }
            MutationReq::Mkdir { path } | MutationReq::Touch { path } => vec![path.clone()],
            MutationReq::Symlink { link_path, .. } | MutationReq::Hardlink { link_path, .. } => {
                vec![link_path.clone()]
            }
            MutationReq::CreateUnique { dir, .. } => vec![dir.clone()],
        }
    }

    fn verb(&self) -> &'static str {
        match self {
            MutationReq::Rename { .. } => "rename",
            MutationReq::Mkdir { .. } => "mkdir",
            MutationReq::Touch { .. } => "touch",
            MutationReq::Symlink { .. } => "symlink",
            MutationReq::Hardlink { .. } => "hardlink",
            MutationReq::CreateUnique { kind, .. } => match kind {
                drake_core::command::UniqueCreateKind::Folder => "mkdir-unique",
                drake_core::command::UniqueCreateKind::File => "touch-unique",
                drake_core::command::UniqueCreateKind::Symlink { .. } => "symlink-unique",
                drake_core::command::UniqueCreateKind::Hardlink { .. } => "hardlink-unique",
                drake_core::command::UniqueCreateKind::Bytes { .. } => "invalid-unique-bytes",
            },
        }
    }

    fn commit_for(&self, committed: &[PathBuf]) -> Result<MutationCommit, String> {
        match self {
            MutationReq::CreateUnique { kind, .. } => {
                let [path] = committed else {
                    return Err("unique helper did not return one created path".into());
                };
                let path = path.clone();
                match kind {
                    drake_core::command::UniqueCreateKind::Folder => {
                        Ok(MutationCommit::Mkdir { path })
                    }
                    drake_core::command::UniqueCreateKind::File => {
                        Ok(MutationCommit::Touch { path })
                    }
                    drake_core::command::UniqueCreateKind::Symlink { target } => {
                        Ok(MutationCommit::Symlink {
                            target: target.clone(),
                            link_path: path,
                        })
                    }
                    drake_core::command::UniqueCreateKind::Hardlink { target } => {
                        Ok(MutationCommit::Hardlink {
                            target: target.clone(),
                            link_path: path,
                        })
                    }
                    drake_core::command::UniqueCreateKind::Bytes { .. } => {
                        Err("a byte paste is no helper mutation".into())
                    }
                }
            }
            _ => self
                .to_commit()
                .ok_or_else(|| "no commit for this request".into()),
        }
    }

    fn to_commit(&self) -> Option<MutationCommit> {
        Some(match self {
            MutationReq::Rename { src, new_name } => {
                let dir = src.parent().map_or_default(Path::to_path_buf);
                let old = src.file_name().map_or_default(Into::into);
                MutationCommit::Rename {
                    dir,
                    old,
                    new: new_name.into(),
                }
            }
            MutationReq::Mkdir { path } => MutationCommit::Mkdir { path: path.clone() },
            MutationReq::Touch { path } => MutationCommit::Touch { path: path.clone() },
            MutationReq::Symlink { target, link_path } => MutationCommit::Symlink {
                target: target.clone(),
                link_path: link_path.clone(),
            },
            MutationReq::Hardlink { target, link_path } => MutationCommit::Hardlink {
                target: target.clone(),
                link_path: link_path.clone(),
            },
            MutationReq::CreateUnique { .. } => return None,
        })
    }

    fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(self.verb().as_bytes());
        buf.push(0);
        let mut push = |p: &[u8]| {
            buf.extend_from_slice(p);
            buf.push(0);
        };
        match self {
            MutationReq::Rename { src, new_name } => {
                push(path_bytes(src));
                push(new_name.as_bytes());
            }
            MutationReq::Mkdir { path } | MutationReq::Touch { path } => push(path_bytes(path)),
            MutationReq::Symlink { target, link_path }
            | MutationReq::Hardlink { target, link_path } => {
                push(path_bytes(target));
                push(path_bytes(link_path));
            }
            MutationReq::CreateUnique { dir, stem, kind } => {
                push(path_bytes(dir));
                push(stem.as_bytes());
                match kind {
                    drake_core::command::UniqueCreateKind::Symlink { target }
                    | drake_core::command::UniqueCreateKind::Hardlink { target } => {
                        push(path_bytes(target));
                    }
                    _ => {}
                }
            }
        }
        buf
    }
}

pub enum MutationDone {
    Ok {
        commit: MutationCommit,
        error: Option<String>,
        no_trash: bool,
    },
    Err {
        message: String,
        no_trash: bool,
    },
}

impl MutationDone {
    fn err(message: impl Into<String>) -> Self {
        MutationDone::Err {
            message: message.into(),
            no_trash: false,
        }
    }
}

const CODE_NO_TRASH: &[u8] = b"no-trash";

pub async fn mutate_one(job: uuid::Uuid, req: MutationReq) -> MutationDone {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    let mut child = match Command::new(crate::headless::headless_exe())
        .arg("--mutate-one")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return MutationDone::err(format!("mutate helper spawn failed: {e}")),
    };

    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let payload = crate::ops::frame::frame(&req.encode());

    let exchange = async {
        if let Some(mut si) = stdin.take() {
            let _ = si.write_all(&payload).await;
            let _ = si.shutdown().await;
        }
        let mut out = Vec::new();
        if let Some(mut so) = stdout.take() {
            let _ = so.read_to_end(&mut out).await;
        }
        let _ = child.wait().await;
        out
    };

    let reply = tokio::time::timeout(mutate_deadline(), exchange).await;
    if let Ok(out) = reply {
        parse_reply(&out, &req)
    } else {
        settle_killed(job, child).await;
        MutationDone::err(crate::ops::messages::msg_mutate_timed_out(req.verb()))
    }
}

async fn settle_killed(job: uuid::Uuid, mut child: tokio::process::Child) {
    async fn exited(job: uuid::Uuid, child: &mut tokio::process::Child) {
        while let Err(e) = child.wait().await {
            tracing::warn!(%job, "cannot confirm the mutate helper's exit: {e}; retrying");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    let grace = crate::tuning::jobs::SHUTDOWN_REAP_GRACE;
    let mut warned = false;
    loop {
        let accepted = child.start_kill().is_ok();
        if tokio::time::timeout(grace, exited(job, &mut child))
            .await
            .is_ok()
        {
            return;
        }
        if accepted {
            break;
        }
        // Keep job write locks until the child cannot run userspace code.
        if !warned {
            warned = true;
            tracing::warn!(%job, pid = ?child.id(), "cannot stop the mutate helper; its files stay locked until it exits");
        }
    }
    let reaper = uuid::Uuid::new_v4();
    crate::WRITE_LOCK.rekey(job, reaper);
    tracing::warn!(%job, pid = ?child.id(), "mutate helper killed but not exited; abandoned, its paths stay locked until it exits");
    drake_core::TOKIO.spawn(async move {
        while child.wait().await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        tracing::info!(%job, "abandoned mutate helper exited; releasing its paths");
        crate::WRITE_LOCK.release_job(reaper);
    });
}

fn parse_reply(out: &[u8], req: &MutationReq) -> MutationDone {
    let mut fields = out.split(|&b| b == 0);
    match fields.next() {
        Some(b"ok") => {
            let committed = collect_paths(fields);
            match req.commit_for(&committed) {
                Ok(commit) => MutationDone::Ok {
                    commit,
                    error: None,
                    no_trash: false,
                },
                Err(message) => MutationDone::err(message),
            }
        }
        Some(b"err") => {
            let no_trash = fields.next() == Some(CODE_NO_TRASH);
            let message = fields.next().map_or_else(
                || "mutation failed".into(),
                |m| String::from_utf8_lossy(m).into_owned(),
            );
            MutationDone::Err { message, no_trash }
        }
        _ => MutationDone::err(crate::ops::messages::msg_mutate_no_reply(req.verb())),
    }
}

fn collect_paths<'a>(fields: impl Iterator<Item = &'a [u8]>) -> Vec<PathBuf> {
    fields
        .filter(|f| !f.is_empty())
        .map(bytes_to_path)
        .collect()
}

pub fn run() -> i32 {
    drake_core::stop::ignore_termination();
    let mut input = Vec::new();
    if std::io::stdin().read_to_end(&mut input).is_err() {
        return write_err("cannot read request");
    }
    let request = match crate::ops::frame::unframe(&input) {
        Ok(request) => request,
        Err(e) => return write_err(&e),
    };

    let mut fields = request.split(|&b| b == 0);
    let Some(verb) = fields.next() else {
        return write_err("empty request");
    };
    let ops: Vec<PathBuf> = fields
        .filter(|f| !f.is_empty())
        .map(bytes_to_path)
        .collect();

    use crate::ops::transfer;
    let outcome = match verb {
        b"rename" => {
            let (Some(src), Some(new)) = (ops.first(), ops.get(1)) else {
                return write_err("rename requires src and new_name");
            };
            let new_name = new.to_string_lossy();
            transfer::rename(src, &new_name)
        }
        b"mkdir" => match ops.first() {
            Some(p) => transfer::mkdir(p),
            None => return write_err("mkdir requires a path"),
        },
        b"touch" => match ops.first() {
            Some(p) => transfer::touch(p),
            None => return write_err("touch requires a path"),
        },
        b"symlink" => {
            let (Some(t), Some(l)) = (ops.first(), ops.get(1)) else {
                return write_err("symlink requires target and link_path");
            };
            transfer::symlink(t, l)
        }
        b"hardlink" => {
            let (Some(t), Some(l)) = (ops.first(), ops.get(1)) else {
                return write_err("hardlink requires target and link_path");
            };
            transfer::hardlink(t, l)
        }
        b"mkdir-unique" | b"touch-unique" | b"symlink-unique" | b"hardlink-unique" => {
            let (Some(dir), Some(stem)) = (ops.first(), ops.get(1)) else {
                return write_err("unique create requires dir and stem");
            };
            let kind = match verb {
                b"mkdir-unique" => drake_core::command::UniqueCreateKind::Folder,
                b"touch-unique" => drake_core::command::UniqueCreateKind::File,
                b"symlink-unique" | b"hardlink-unique" => {
                    let Some(target) = ops.get(2) else {
                        return write_err("unique link requires target");
                    };
                    if verb == b"symlink-unique" {
                        drake_core::command::UniqueCreateKind::Symlink {
                            target: target.clone(),
                        }
                    } else {
                        drake_core::command::UniqueCreateKind::Hardlink {
                            target: target.clone(),
                        }
                    }
                }
                _ => unreachable!(),
            };
            transfer::create_unique(dir, &stem.to_string_lossy(), &kind)
        }
        other => return write_err(&format!("unknown verb: {}", String::from_utf8_lossy(other))),
    };

    let code: &[u8] = if outcome.no_trash { CODE_NO_TRASH } else { b"" };
    match outcome.error {
        None => write_ok(&outcome.committed),
        Some(msg) => write_failure(code, &msg),
    }
}

fn write_ok(committed: &[PathBuf]) -> i32 {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"ok");
    buf.push(0);
    for p in committed {
        buf.extend_from_slice(path_bytes(p));
        buf.push(0);
    }
    flush(&buf)
}

fn write_err(msg: &str) -> i32 {
    write_failure(b"", msg)
}

fn write_failure(code: &[u8], msg: &str) -> i32 {
    flush(&err_frame(code, msg))
}

fn err_frame(code: &[u8], msg: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    for field in [&b"err"[..], code, msg.as_bytes()] {
        buf.extend_from_slice(field);
        buf.push(0);
    }
    buf
}

fn flush(buf: &[u8]) -> i32 {
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    if out.write_all(buf).is_err() || out.flush().is_err() {
        return 1;
    }
    0
}

#[cfg(unix)]
fn path_bytes(p: &Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes()
}

#[cfg(unix)]
fn bytes_to_path(raw: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_roundtrips_verb_and_operands() {
        let req = MutationReq::Symlink {
            target: PathBuf::from("/a/b"),
            link_path: PathBuf::from("/c/d"),
        };
        let enc = req.encode();
        let fields: Vec<&[u8]> = enc.split(|&b| b == 0).filter(|f| !f.is_empty()).collect();
        assert_eq!(fields, vec![&b"symlink"[..], &b"/a/b"[..], &b"/c/d"[..]]);
    }

    #[test]
    fn rename_commit_derives_dir_and_old_from_src() {
        let req = MutationReq::Rename {
            src: PathBuf::from("/home/x/old.txt"),
            new_name: "new.txt".into(),
        };
        match req.to_commit() {
            Some(MutationCommit::Rename { dir, old, new }) => {
                assert_eq!(dir, PathBuf::from("/home/x"));
                assert_eq!(old, std::ffi::OsString::from("old.txt"));
                assert_eq!(new, std::ffi::OsString::from("new.txt"));
            }
            other => panic!("expected Rename, got {other:?}"),
        }
    }

    #[test]
    fn parse_reply_ok_builds_commit_from_intent() {
        let req = MutationReq::Mkdir {
            path: PathBuf::from("/tmp/z"),
        };
        match parse_reply(b"ok\0", &req) {
            MutationDone::Ok {
                commit: MutationCommit::Mkdir { path },
                error: None,
                ..
            } => {
                assert_eq!(path, PathBuf::from("/tmp/z"));
            }
            _ => panic!("expected Ok(Mkdir), no error"),
        }
    }

    #[test]
    fn unique_reply_records_created_name_for_undo() {
        let req = MutationReq::CreateUnique {
            dir: "/tmp/d".into(),
            stem: "new-file.txt".into(),
            kind: drake_core::command::UniqueCreateKind::File,
        };
        match parse_reply(b"ok\0/tmp/d/new-file-2.txt\0", &req) {
            MutationDone::Ok {
                commit: MutationCommit::Touch { path },
                error: None,
                ..
            } => {
                assert_eq!(path, PathBuf::from("/tmp/d/new-file-2.txt"));
            }
            _ => panic!("expected created path"),
        }
    }

    #[test]
    fn unique_reply_without_a_path_is_an_error() {
        let req = MutationReq::CreateUnique {
            dir: "/tmp/d".into(),
            stem: "n".into(),
            kind: drake_core::command::UniqueCreateKind::Folder,
        };
        assert!(matches!(
            parse_reply(b"ok\0", &req),
            MutationDone::Err { .. }
        ));
        assert!(matches!(
            parse_reply(b"ok\0/a\0/b\0", &req),
            MutationDone::Err { .. }
        ));
        assert!(matches!(
            parse_reply(b"partial\0\0x\0/a\0", &req),
            MutationDone::Err { .. }
        ));
    }

    #[test]
    fn parse_reply_err_surfaces_message() {
        let req = MutationReq::Touch {
            path: PathBuf::from("/tmp/z"),
        };
        match parse_reply(&err_frame(b"", "permission denied"), &req) {
            MutationDone::Err {
                message,
                no_trash: false,
            } => assert_eq!(message, "permission denied"),
            _ => panic!("expected Err"),
        }
    }

    #[test]
    fn parse_reply_err_carries_no_trash() {
        let req = MutationReq::Touch {
            path: PathBuf::from("/mnt/usb/x"),
        };
        match parse_reply(&err_frame(CODE_NO_TRASH, "this drive has no trash"), &req) {
            MutationDone::Err {
                message,
                no_trash: true,
            } => assert_eq!(message, "this drive has no trash"),
            _ => panic!("expected Err with no_trash"),
        }
    }

    #[test]
    fn parse_reply_empty_is_error() {
        let req = MutationReq::Touch {
            path: PathBuf::from("/tmp/z"),
        };
        assert!(matches!(parse_reply(b"", &req), MutationDone::Err { .. }));
    }
}
