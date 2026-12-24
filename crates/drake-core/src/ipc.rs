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
        /// The helper ABI of the `drake-fsio` draked links: it adopts only
        /// helpers of that ABI.
        #[serde(default)]
        helper_abi: String,
        /// draked is stopping and adopts nothing.
        #[serde(default)]
        stopping: bool,
    },
    /// draked runs the pump of a handed-over job.
    Adopted {
        job: uuid::Uuid,
    },
    HeldJobs {
        jobs: Vec<HeldJob>,
    },
    Windows {
        windows: Vec<WindowInfo>,
    },
    /// `ShowInFolder` opened the folder as tab `tab` of window `window_id`.
    Shown {
        window_id: u32,
        tab: u64,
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
    /// A registered window became the active toplevel; draked keeps the
    /// order for [`WireCmd::ShowInFolder`].
    WindowFocused {
        sock: PathBuf,
    },

    // ── "Show in folder" from other programs (FileManager1) ─────────────────
    /// Opens the folder `path` as a new tab of the most recently focused
    /// window, selecting `select` once listed, through that window's
    /// `open_tab`. Answers [`DaemonReply::Shown`], or an error when no
    /// window is open or the window refused; the caller then opens a window
    /// of its own.
    ShowInFolder {
        path: PathBuf,
        #[serde(default)]
        select: Option<PathBuf>,
        #[serde(default)]
        activation_token: Option<String>,
    },

    Mutating {
        paths: Vec<PathBuf>,
    },
    Done {
        paths: Vec<PathBuf>,
    },

    // ── Jobs handed over by a closing window ─────────────────────────────────
    /// Drake's own request: a running job's helper, whose descriptors ride
    /// with the request's first bytes in this order: stdin, stdout, stderr
    /// (only when `stderr` is set), pidfd.
    AdoptJob {
        job: uuid::Uuid,
        kind: HeldKind,
        label: String,
        /// For display only: draked never acts on a path.
        paths: Vec<String>,
        /// For display only: the helper keeps its journal's lock.
        #[serde(default)]
        journal: Option<String>,
        helper_pid: u32,
        helper_abi: String,
        stderr: bool,
        /// The pump's state at the frame boundary where it detached.
        state: serde_json::Value,
        /// Bytes read from the helper, not yet decoded.
        #[serde(default)]
        tail: Vec<u8>,
        #[serde(default)]
        claims: Option<serde_json::Value>,
        origin: JobOrigin,
        /// `jobs.shutdown_grace_secs` of the window's drake.toml: how long
        /// a stopping draked lets this job cancel before it kills the helper.
        stop_grace_secs: u64,
    },
    ListHeldJobs,
    CancelHeldJob {
        id: uuid::Uuid,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HeldKind {
    Transfer,
    Trash,
    Reversal,
}

impl HeldKind {
    pub fn name(self) -> &'static str {
        match self {
            HeldKind::Transfer => "transfer",
            HeldKind::Trash => "trash",
            HeldKind::Reversal => "reversal",
        }
    }
}

/// The window that handed a job over.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct JobOrigin {
    pub pid: u32,
    pub window: u32,
    pub build: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct HeldProgress {
    pub bytes: u64,
    pub items: u64,
    pub total_bytes: u64,
    pub total_items: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HeldState {
    Running,
    Cancelling,
    Ended {
        outcome: String,
        failed: bool,
        secs_ago: u64,
    },
}

/// A job draked holds, as `ListHeldJobs` reports it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct HeldJob {
    pub id: uuid::Uuid,
    pub kind: HeldKind,
    pub label: String,
    pub paths: Vec<String>,
    pub progress: HeldProgress,
    #[serde(flatten)]
    pub state: HeldState,
    pub origin: JobOrigin,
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

/// How far a hand-over got.
#[derive(Debug)]
pub enum AdoptSend {
    /// Nothing reached draked: the sender still owns the job.
    NotSent(String),
    /// The descriptors sit in draked's socket queue: the point of no return
    /// passed. Holds draked's reply, when it came within the wait.
    Sent(Result<DaemonReply, RequestError>),
}

/// Sends `cmd` with `fds` attached to its first bytes. The single `sendmsg`
/// that carries them is the point of no return; every failure before it is
/// [`AdoptSend::NotSent`].
pub async fn send_with_fds(
    cmd: &WireCmd,
    fds: &[std::os::fd::BorrowedFd<'_>],
    connect: std::time::Duration,
    reply: std::time::Duration,
) -> AdoptSend {
    send_with_fds_at(&sock_path(), cmd, fds, connect, reply).await
}

async fn send_with_fds_at(
    sock: &std::path::Path,
    cmd: &WireCmd,
    fds: &[std::os::fd::BorrowedFd<'_>],
    connect: std::time::Duration,
    reply: std::time::Duration,
) -> AdoptSend {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let mut line = match serde_json::to_vec(&OutgoingRequest {
        protocol: DAEMON_PROTOCOL,
        cmd,
    }) {
        Ok(line) => line,
        Err(e) => return AdoptSend::NotSent(format!("cannot encode the request: {e}")),
    };
    line.push(b'\n');
    let first = async {
        let stream = tokio::net::UnixStream::connect(sock)
            .await
            .map_err(|e| format!("cannot reach draked: {e}"))?;
        loop {
            stream
                .writable()
                .await
                .map_err(|e| format!("draked's socket failed: {e}"))?;
            match stream.try_io(tokio::io::Interest::WRITABLE, || {
                send_fds(&stream, &line, fds)
            }) {
                Ok(0) => return Err("draked's socket took no bytes".to_string()),
                Ok(n) => return Ok((stream, n)),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(format!("cannot pass the descriptors: {e}")),
            }
        }
    };
    let (mut stream, sent) = match tokio::time::timeout(connect, first).await {
        Ok(Ok(sent)) => sent,
        Ok(Err(reason)) => return AdoptSend::NotSent(reason),
        Err(_) => return AdoptSend::NotSent("draked did not take the request in time".into()),
    };
    let rest = async {
        stream
            .write_all(line.get(sent..).unwrap_or_default())
            .await
            .map_err(|_| RequestError::NoReply)?;
        let mut buf = Vec::new();
        let limit = crate::tuning::daemon::REPLY_BYTES;
        let mut reader = BufReader::new((&mut stream).take(limit as u64 + 1));
        reader
            .read_until(b'\n', &mut buf)
            .await
            .map_err(|_| RequestError::NoReply)?;
        if buf.len() > limit {
            return Err(RequestError::TooLarge);
        }
        serde_json::from_slice(buf.trim_ascii()).map_err(|_| RequestError::NoReply)
    };
    AdoptSend::Sent(
        tokio::time::timeout(reply, rest)
            .await
            .unwrap_or(Err(RequestError::NoReply)),
    )
}

fn send_fds(
    stream: &tokio::net::UnixStream,
    bytes: &[u8],
    fds: &[std::os::fd::BorrowedFd<'_>],
) -> std::io::Result<usize> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if fds.len() > MAX_FDS || !control.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(std::io::Error::other("too many descriptors"));
    }
    Ok(rustix::net::sendmsg(
        stream,
        &[std::io::IoSlice::new(bytes)],
        &mut control,
        SendFlags::NOSIGNAL,
    )?)
}

/// The most descriptors one request carries.
pub const MAX_FDS: usize = 4;

/// Reads the first bytes of a request into `buf`, with the descriptors
/// passed along with them.
pub async fn recv_with_fds(
    stream: &tokio::net::UnixStream,
    buf: &mut [u8],
) -> std::io::Result<(usize, Vec<std::os::fd::OwnedFd>)> {
    loop {
        stream.readable().await?;
        match stream.try_io(tokio::io::Interest::READABLE, || recv_fds(stream, buf)) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => return other,
        }
    }
}

fn recv_fds(
    stream: &tokio::net::UnixStream,
    buf: &mut [u8],
) -> std::io::Result<(usize, Vec<std::os::fd::OwnedFd>)> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = rustix::net::recvmsg(
        stream,
        &mut [std::io::IoSliceMut::new(buf)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    let mut fds = Vec::new();
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(passed) = message {
            fds.extend(passed);
        }
    }
    if got.flags.contains(ReturnFlags::CTRUNC) {
        // The kernel closed the descriptors that did not fit; the rest close here.
        return Err(std::io::Error::other(
            "more descriptors than a request carries",
        ));
    }
    Ok((got.bytes, fds))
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

    fn adopt_request() -> WireCmd {
        WireCmd::AdoptJob {
            job: uuid::Uuid::from_u128(7),
            kind: HeldKind::Trash,
            label: "Trash 2 items".into(),
            paths: vec!["/t/a".into(), "/t/b".into()],
            journal: None,
            helper_pid: 42,
            helper_abi: "abi".into(),
            stderr: true,
            state: serde_json::json!({"finished": 1}),
            tail: vec![0, 1, 2],
            claims: None,
            origin: JobOrigin {
                pid: 41,
                window: 1,
                build: "test".into(),
            },
            stop_grace_secs: 30,
        }
    }

    #[test]
    fn a_hand_over_request_round_trips_with_its_protocol() {
        let line = serde_json::to_string(&OutgoingRequest {
            protocol: DAEMON_PROTOCOL,
            cmd: &adopt_request(),
        })
        .unwrap();
        let back: Request = serde_json::from_str(&line).unwrap();
        assert_eq!(back.protocol, DAEMON_PROTOCOL);
        let WireCmd::AdoptJob {
            kind, tail, state, ..
        } = back.cmd
        else {
            panic!("{line}");
        };
        assert_eq!((kind, tail), (HeldKind::Trash, vec![0, 1, 2]));
        assert_eq!(state["finished"], 1);
        let held = HeldJob {
            id: uuid::Uuid::from_u128(7),
            kind: HeldKind::Transfer,
            label: "Copy".into(),
            paths: Vec::new(),
            progress: HeldProgress {
                bytes: 1,
                items: 2,
                total_bytes: 3,
                total_items: 4,
            },
            state: HeldState::Ended {
                outcome: "done".into(),
                failed: false,
                secs_ago: 5,
            },
            origin: JobOrigin {
                pid: 1,
                window: 2,
                build: "b".into(),
            },
        };
        let reply = serde_json::to_string(&DaemonReply::HeldJobs {
            jobs: vec![held.clone()],
        })
        .unwrap();
        let DaemonReply::HeldJobs { jobs } = serde_json::from_str(&reply).unwrap() else {
            panic!("{reply}");
        };
        assert_eq!(jobs, vec![held]);
    }

    /// The descriptors arrive with the first bytes and still name the same
    /// pipe; the rest of the line follows; a missing daemon is `NotSent`.
    #[test]
    fn descriptors_pass_with_the_first_bytes_of_a_request() {
        use std::io::{Read, Write};
        let sock = scratch_sock("fds");
        let (mut read_end, write_end) = std::io::pipe().expect("pipe");
        let fds = [std::os::fd::AsFd::as_fd(&write_end)];
        let got = crate::TOKIO.block_on(async {
            let listener = tokio::net::UnixListener::bind(&sock).expect("bind");
            let server = tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut first = vec![0u8; 16];
                let (n, fds) = recv_with_fds(&stream, &mut first).await.expect("recv");
                let mut line = first[..n].to_vec();
                let mut reader = tokio::io::BufReader::new(&mut stream);
                reader.read_until(b'\n', &mut line).await.expect("rest");
                let reply = serde_json::to_string(&DaemonReply::Ack).unwrap();
                stream
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("reply");
                (line, fds)
            });
            let sent = send_with_fds_at(
                &sock,
                &adopt_request(),
                &fds,
                std::time::Duration::from_secs(5),
                std::time::Duration::from_secs(5),
            )
            .await;
            (sent, server.await.expect("server"))
        });
        let (sent, (line, passed)) = got;
        assert!(
            matches!(sent, AdoptSend::Sent(Ok(DaemonReply::Ack))),
            "{sent:?}"
        );
        let request: Request = serde_json::from_slice(line.trim_ascii()).expect("whole line");
        assert!(matches!(request.cmd, WireCmd::AdoptJob { .. }));
        assert_eq!(passed.len(), 1);
        let mut passed_end = std::fs::File::from(passed.into_iter().next().unwrap());
        drop(write_end);
        passed_end.write_all(b"through the passed end").unwrap();
        drop(passed_end);
        let mut text = String::new();
        read_end.read_to_string(&mut text).unwrap();
        assert_eq!(text, "through the passed end");
        let missing = crate::TOKIO.block_on(send_with_fds_at(
            &sock.with_file_name("absent.sock"),
            &adopt_request(),
            &[],
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(1),
        ));
        assert!(matches!(missing, AdoptSend::NotSent(_)), "{missing:?}");
        let _ = std::fs::remove_dir_all(sock.parent().expect("scratch dir"));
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
