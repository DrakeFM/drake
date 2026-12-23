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
    /// `link_path` → `old_target` becomes `new_link_path` → `new_target`
    /// (same folder); `tag` names the temporary link.
    EditLink {
        link_path: PathBuf,
        old_target: PathBuf,
        new_link_path: PathBuf,
        new_target: PathBuf,
        tag: String,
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
            MutationReq::EditLink {
                link_path,
                new_link_path,
                ..
            } => {
                let mut v = vec![link_path.clone()];
                if new_link_path != link_path {
                    v.push(new_link_path.clone());
                }
                v
            }
        }
    }

    fn verb(&self) -> &'static str {
        match self {
            MutationReq::Rename { .. } => "rename",
            MutationReq::Mkdir { .. } => "mkdir",
            MutationReq::Touch { .. } => "touch",
            MutationReq::Symlink { .. } => "symlink",
            MutationReq::Hardlink { .. } => "hardlink",
            MutationReq::EditLink { .. } => "edit-link",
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
            MutationReq::EditLink {
                link_path,
                old_target,
                new_link_path,
                new_target,
                ..
            } => MutationCommit::LinkReplaced {
                dir: link_path.parent()?.to_path_buf(),
                old_name: link_path.file_name()?.to_owned(),
                old_target: old_target.clone(),
                new_name: new_link_path.file_name()?.to_owned(),
                new_target: new_target.clone(),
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
            MutationReq::EditLink {
                link_path,
                old_target,
                new_link_path,
                new_target,
                tag,
            } => {
                push(path_bytes(link_path));
                push(path_bytes(old_target));
                push(path_bytes(new_link_path));
                push(path_bytes(new_target));
                push(tag.as_bytes());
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
        /// False when the helper was killed at the deadline without a reply:
        /// whether the mutation committed is unknown.
        known: bool,
    },
}

impl MutationDone {
    fn err(message: impl Into<String>) -> Self {
        MutationDone::Err {
            message: message.into(),
            no_trash: false,
            known: true,
        }
    }

    fn unknown(message: impl Into<String>) -> Self {
        MutationDone::Err {
            message: message.into(),
            no_trash: false,
            known: false,
        }
    }
}

const CODE_NO_TRASH: &[u8] = b"no-trash";

pub async fn mutate_one(job: uuid::Uuid, req: MutationReq) -> MutationDone {
    mutate_one_with_exe(crate::headless::headless_exe(), job, req).await
}

/// `mutate_one` in a helper started from `exe`.
pub async fn mutate_one_with_exe(exe: PathBuf, job: uuid::Uuid, req: MutationReq) -> MutationDone {
    use tokio::process::Command;

    let child = match Command::new(exe)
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
    exchange(job, child, &req).await
}

async fn exchange(
    job: uuid::Uuid,
    mut child: tokio::process::Child,
    req: &MutationReq,
) -> MutationDone {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let deadline = tokio::time::Instant::now() + mutate_deadline();
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let payload = crate::ops::frame::frame(&req.encode());
    let mut out = Vec::new();

    // The deadline covers request and reply only. A complete reply proves the
    // effect committed, whatever the exit takes afterwards.
    let read = async {
        if let Some(mut si) = stdin {
            let _ = si.write_all(&payload).await;
            let _ = si.shutdown().await;
        }
        if let Some(so) = stdout.as_mut() {
            let _ = so.read_to_end(&mut out).await;
        }
    };
    if tokio::time::timeout_at(deadline, read).await.is_ok() {
        let reply = match crate::ops::frame::unframe(&out) {
            Ok(reply) => parse_reply(reply, req),
            Err(_) => MutationDone::err(crate::ops::messages::msg_mutate_no_reply(req.verb())),
        };
        if tokio::time::timeout_at(deadline, child.wait())
            .await
            .is_err()
        {
            settle_killed(job, child).await;
        }
        return reply;
    }
    if !settle_killed(job, child).await {
        return MutationDone::unknown(crate::ops::messages::msg_mutate_outcome_unknown(
            req.verb(),
            &req.lock_paths(),
        ));
    }
    // The helper is gone; what it wrote before the kill is all there is.
    if let Some(so) = stdout.as_mut() {
        let _ = tokio::time::timeout(DRAIN_BOUND, so.read_to_end(&mut out)).await;
    }
    match crate::ops::frame::unframe(&out).map(|reply| parse_reply(reply, req)) {
        Ok(MutationDone::Ok {
            commit, no_trash, ..
        }) => MutationDone::Ok {
            commit,
            error: Some(crate::ops::messages::MSG_MUTATE_LATE.to_string()),
            no_trash,
        },
        _ => MutationDone::unknown(crate::ops::messages::msg_mutate_outcome_unknown(
            req.verb(),
            &req.lock_paths(),
        )),
    }
}

/// How long the pipe of a killed helper is drained: its writes are already in
/// the pipe once its exit is confirmed, so this only bounds a descendant that
/// still holds the write end.
const DRAIN_BOUND: std::time::Duration = std::time::Duration::from_millis(100);

/// Kills the helper and reaps it. Returns whether its exit was confirmed; a
/// helper that does not exit within the grace is abandoned to a reaper task.
async fn settle_killed(job: uuid::Uuid, mut child: tokio::process::Child) -> bool {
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
            return true;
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
    false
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
            MutationDone::Err {
                message,
                no_trash,
                known: true,
            }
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
        b"edit-link" => {
            let [link, old_target, new_link, new_target, tag] = ops.as_slice() else {
                return write_err("edit-link requires link, old target, new link, new target, tag");
            };
            crate::ops::link_edit::edit_link(
                link,
                old_target,
                new_link,
                new_target,
                &tag.to_string_lossy(),
            )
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
    // Framed, so the client tells a complete reply from one cut short by a kill.
    if out.write_all(&crate::ops::frame::frame(buf)).is_err() || out.flush().is_err() {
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
    fn complete_reply_with_slow_exit_commits() {
        let root = std::env::temp_dir().join(format!("drake-mutate-slow-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let made = root.join("made");
        let mut reply = b"ok\0".to_vec();
        reply.extend_from_slice(path_bytes(&made));
        reply.push(0);
        let reply_file = root.join("reply");
        std::fs::write(&reply_file, crate::ops::frame::frame(&reply)).unwrap();
        crate::ops::deadlines::set(crate::ops::deadlines::Deadlines {
            mutate: std::time::Duration::from_millis(200),
            ..crate::ops::deadlines::Deadlines::default()
        });
        let req = MutationReq::Mkdir { path: made.clone() };
        let done = drake_core::TOKIO.block_on(async {
            let child = tokio::process::Command::new("sh")
                .arg("-c")
                .arg(r#"cat "$1"; exec 1>&-; exec sleep 30"#)
                .arg("sh")
                .arg(&reply_file)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            exchange(uuid::Uuid::new_v4(), child, &req).await
        });
        crate::ops::deadlines::set(crate::ops::deadlines::Deadlines::default());
        let _ = std::fs::remove_dir_all(&root);
        match done {
            MutationDone::Ok { commit, .. } => {
                assert!(matches!(commit, MutationCommit::Mkdir { path } if path == made));
            }
            MutationDone::Err { message, .. } => panic!("{message}"),
        }
    }

    #[test]
    fn a_helper_killed_without_a_reply_leaves_the_outcome_unknown() {
        crate::ops::deadlines::set(crate::ops::deadlines::Deadlines {
            mutate: std::time::Duration::from_millis(200),
            ..crate::ops::deadlines::Deadlines::default()
        });
        let req = MutationReq::Mkdir {
            path: PathBuf::from("/nonexistent-drake-test/made"),
        };
        let done = drake_core::TOKIO.block_on(async {
            let child = tokio::process::Command::new("sh")
                .arg("-c")
                .arg("exec sleep 300")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            exchange(uuid::Uuid::new_v4(), child, &req).await
        });
        crate::ops::deadlines::set(crate::ops::deadlines::Deadlines::default());
        match done {
            MutationDone::Err { known, message, .. } => {
                assert!(!known, "{message}");
                assert!(message.contains("outcome unknown"), "{message}");
            }
            MutationDone::Ok { .. } => panic!("a silent helper committed nothing it reported"),
        }
    }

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
    fn an_edit_link_request_encodes_every_operand_and_commits_one_edit() {
        use std::os::unix::ffi::OsStrExt;
        let raw = |b: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(b));
        let req = MutationReq::EditLink {
            link_path: raw(b"/d/caf\xe9"),
            old_target: raw(b"../t\xfe"),
            new_link_path: raw(b"/d/new"),
            new_target: raw(b"/abs"),
            tag: "tag".into(),
        };
        let enc = req.encode();
        let fields: Vec<&[u8]> = enc.split(|&b| b == 0).filter(|f| !f.is_empty()).collect();
        assert_eq!(
            fields,
            vec![
                &b"edit-link"[..],
                b"/d/caf\xe9",
                b"../t\xfe",
                b"/d/new",
                b"/abs",
                b"tag"
            ]
        );
        assert_eq!(req.lock_paths(), vec![raw(b"/d/caf\xe9"), raw(b"/d/new")]);
        match parse_reply(b"ok\0/d/new\0", &req) {
            MutationDone::Ok {
                commit:
                    MutationCommit::LinkReplaced {
                        dir,
                        old_name,
                        old_target,
                        new_name,
                        new_target,
                    },
                ..
            } => {
                assert_eq!(dir, raw(b"/d"));
                assert_eq!(old_name.as_bytes(), b"caf\xe9");
                assert_eq!(old_target, raw(b"../t\xfe"));
                assert_eq!(new_name.as_bytes(), b"new");
                assert_eq!(new_target, raw(b"/abs"));
            }
            _ => panic!("expected a link edit commit"),
        }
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
                known: true,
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
                known: true,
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
