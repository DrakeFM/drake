use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use crate::protocol::DAEMON_PROTOCOL;

pub fn sock_path() -> PathBuf {
    let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(run).join("drake").join("daemon.sock")
}

static PROCESS_TOKEN: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| uuid::Uuid::new_v4().simple().to_string());

pub fn window_sock_path(local_id: u32) -> PathBuf {
    let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let pid = std::process::id();
    PathBuf::from(run)
        .join("drake")
        .join(format!("window-{pid}-{}-{local_id}.sock", *PROCESS_TOKEN))
}

/// Creates the control socket folder `dir` and proves it private: a real
/// directory (not a link) owned by this user with no access for group or
/// others, set to 0700 when this user owns it. Any other state is an error,
/// and no socket may be bound in it: under `/tmp` another user can create the
/// folder first and swap a socket in it.
pub async fn ensure_socket_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        tracing::warn!(
            "XDG_RUNTIME_DIR unset — control sockets go under {} (protected only by 0700 dir perms)",
            dir.display()
        );
    }
    let refuse = |why: &str| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("control socket folder {} {why}", dir.display()),
        )
    };
    match tokio::fs::create_dir(dir).await {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            match tokio::fs::create_dir(dir).await {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                other => other?,
            }
        }
        other => other?,
    }
    let meta = tokio::fs::symlink_metadata(dir).await?;
    if !meta.file_type().is_dir() {
        return Err(refuse("is not a directory"));
    }
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(refuse("belongs to another user"));
    }
    if meta.mode() & 0o077 != 0 {
        tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await?;
        let mode = tokio::fs::symlink_metadata(dir).await?.mode();
        if mode & 0o077 != 0 {
            return Err(refuse("stays open to other users"));
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WindowInfo {
    pub id: u32,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
// Internally tagged Serde enums require struct variants.
pub enum DaemonReply {
    Ack,
    Hello {
        git_sha: String,
        semver: String,
        #[serde(default)]
        protocol: u32,
    },
    Windows {
        windows: Vec<WindowInfo>,
    },
    Cmd {
        result: crate::command::CommandResult,
    },
    Error {
        message: String,
    },
}

impl DaemonReply {
    pub fn err(msg: impl Into<String>) -> Self {
        DaemonReply::Error {
            message: msg.into(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "cmd")]
pub enum WireCmd {
    Cmd {
        command: crate::command::Command,
    },

    Hello,

    ListWindows,

    // ── Window self-registration ─────────────────────────────────────────────
    RegisterWindow {
        pid: u32,
        local_id: u32,
        sock: PathBuf,
        #[serde(default)]
        open_token: Option<String>,
    },
    UnregisterWindow {
        sock: PathBuf,
    },

    Mutating {
        paths: Vec<PathBuf>,
    },
    Done {
        paths: Vec<PathBuf>,
    },
}

#[derive(Serialize)]
struct OutgoingRequest<'a> {
    protocol: u32,
    #[serde(flatten)]
    cmd: &'a WireCmd,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Request {
    #[serde(default)]
    pub protocol: u32,
    #[serde(flatten)]
    pub cmd: WireCmd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestError {
    NotRunning,
    NoReply,
    TooLarge,
}

pub async fn request(cmd: &WireCmd) -> Result<DaemonReply, RequestError> {
    request_at(
        &sock_path(),
        cmd,
        crate::tuning::daemon::REPLY,
        crate::tuning::daemon::REPLY_BYTES,
    )
    .await
}

/// One request to the daemon at `sock`: its reply line must arrive within `deadline`
/// and be at most `limit` bytes.
async fn request_at(
    sock: &std::path::Path,
    cmd: &WireCmd,
    deadline: std::time::Duration,
    limit: usize,
) -> Result<DaemonReply, RequestError> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let send = async {
        let mut stream = UnixStream::connect(sock)
            .await
            .map_err(|_| RequestError::NotRunning)?;
        let line = serde_json::to_string(&OutgoingRequest {
            protocol: DAEMON_PROTOCOL,
            cmd,
        })
        .map_err(|_| RequestError::NoReply)?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|_| RequestError::NoReply)?;
        Ok(stream)
    };
    let mut stream = tokio::time::timeout(crate::tuning::daemon::IPC, send)
        .await
        .map_err(|_| RequestError::NoReply)??;
    let mut buf = Vec::new();
    let mut reader = BufReader::new((&mut stream).take(limit as u64 + 1));
    let read = reader.read_until(b'\n', &mut buf);
    tokio::time::timeout(deadline, read)
        .await
        .map_err(|_| RequestError::NoReply)?
        .map_err(|_| RequestError::NoReply)?;
    if buf.len() > limit {
        return Err(RequestError::TooLarge);
    }
    serde_json::from_slice(buf.trim_ascii()).map_err(|_| RequestError::NoReply)
}

pub async fn send_cmd(cmd: &WireCmd) -> Option<DaemonReply> {
    tokio::time::timeout(crate::tuning::daemon::IPC, request(cmd))
        .await
        .ok()?
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_DEADLINE: std::time::Duration = std::time::Duration::from_millis(200);
    const TEST_LIMIT: usize = 1 << 20;

    /// The socket folder is made private when this user owns it, and
    /// refused when it is a link or not a directory.
    #[test]
    fn the_socket_folder_is_private_or_refused() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("drake-ipc-dir-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&base).expect("scratch dir");
        let check = |dir: &std::path::Path| crate::TOKIO.block_on(ensure_socket_dir(dir));
        let fresh = base.join("a/drake");
        check(&fresh).expect("a new folder");
        let mode = |p: &std::path::Path| std::fs::metadata(p).expect("stat").permissions().mode();
        assert_eq!(mode(&fresh) & 0o777, 0o700);
        let open = base.join("open");
        std::fs::create_dir(&open).expect("open dir");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        check(&open).expect("an open folder this user owns");
        assert_eq!(mode(&open) & 0o777, 0o700);
        let link = base.join("link");
        std::os::unix::fs::symlink(&open, &link).expect("symlink");
        assert!(check(&link).is_err(), "a link is refused");
        let file = base.join("file");
        std::fs::write(&file, b"").expect("file");
        assert!(check(&file).is_err(), "a file is refused");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn scratch_sock(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("drake-ipc-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir.join("daemon.sock")
    }

    /// A daemon that takes the request and never answers must not keep the caller
    /// waiting past the reply deadline.
    #[test]
    fn a_silent_daemon_ends_the_request() {
        let sock = scratch_sock("silent");
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let stream = listener.accept();
            let _ = released.recv();
            drop(stream);
        });
        let outcome = crate::TOKIO.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                request_at(&sock, &WireCmd::ListWindows, TEST_DEADLINE, TEST_LIMIT),
            )
            .await
        });
        drop(release);
        let _ = holder.join();
        let _ = std::fs::remove_dir_all(sock.parent().expect("scratch dir"));
        assert!(
            matches!(outcome, Ok(Err(RequestError::NoReply))),
            "{outcome:?}"
        );
    }

    /// A reply line longer than the limit is refused, not buffered whole.
    #[test]
    fn an_oversized_reply_is_refused() {
        use std::io::Write;
        let sock = scratch_sock("oversized");
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let chunk = vec![b'x'; 1 << 20];
            for _ in 0..=(TEST_LIMIT >> 20) {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
        let outcome = crate::TOKIO.block_on(request_at(
            &sock,
            &WireCmd::ListWindows,
            TEST_DEADLINE,
            TEST_LIMIT,
        ));
        let _ = server.join();
        let _ = std::fs::remove_dir_all(sock.parent().expect("scratch dir"));
        assert_eq!(outcome.err(), Some(RequestError::TooLarge));
    }
}
