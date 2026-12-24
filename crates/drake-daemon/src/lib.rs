pub mod jobs;
mod notify;

use std::{path::PathBuf, sync::Arc};

use tokio::sync::Mutex;

use drake_core::ipc::{
    ensure_socket_dir, sock_path, DaemonReply, Request, WindowInfo, WireCmd, DAEMON_PROTOCOL,
};

#[derive(Debug, Clone)]
pub struct WindowEntry {
    pub id: u32,
    pub pid: u32,
    pub local_id: u32,
    pub sock: PathBuf,
    /// When the window registered or last became the active toplevel, on
    /// the daemon's focus clock: the highest is the most recently focused.
    pub focused: u64,
}

fn fresh_window_id(live: &[WindowEntry]) -> u32 {
    loop {
        let bytes = uuid::Uuid::new_v4().into_bytes();
        let id = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if id != 0 && !live.iter().any(|w| w.id == id) {
            return id;
        }
    }
}

pub struct DaemonState {
    pub jobs: Arc<jobs::Jobs>,
    windows: Mutex<Vec<WindowEntry>>,
    /// The open tokens being waited for, with the window each one registered.
    /// Only a waiter adds a token and it removes it when its wait ends, so a
    /// window that registers late or with a stray token leaves nothing behind.
    opened: Mutex<std::collections::HashMap<String, Option<u32>>>,
    window_registered: tokio::sync::Notify,
    focus_clock: std::sync::atomic::AtomicU64,
}

impl Default for DaemonState {
    fn default() -> Self {
        Self::new()
    }
}

impl DaemonState {
    pub fn stopping(&self) -> bool {
        self.jobs.stopping()
    }

    pub fn new() -> Self {
        Self::with_jobs(Arc::new(jobs::Jobs::default()))
    }

    pub fn with_jobs(jobs: Arc<jobs::Jobs>) -> Self {
        Self {
            jobs,
            windows: Mutex::new(vec![]),
            opened: Mutex::new(std::collections::HashMap::new()),
            window_registered: tokio::sync::Notify::new(),
            focus_clock: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn focus_tick(&self) -> u64 {
        self.focus_clock
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1)
    }

    pub async fn register(
        &self,
        pid: u32,
        local_id: u32,
        sock: PathBuf,
        open_token: Option<String>,
    ) -> u32 {
        let id = {
            let mut wins = self.windows.lock().await;
            wins.retain(|w| w.sock != sock);
            let id = fresh_window_id(&wins);
            let focused = self.focus_tick();
            tracing::debug!(id, pid, local_id, sock = %sock.display(), focused, "window registered");
            wins.push(WindowEntry {
                id,
                pid,
                local_id,
                sock,
                focused,
            });
            id
        };
        if let Some(token) = open_token {
            if let Some(slot) = self.opened.lock().await.get_mut(&token) {
                *slot = Some(id);
            }
        }
        self.window_registered.notify_waiters();
        id
    }

    pub async fn unregister(&self, sock: &std::path::Path) {
        self.windows.lock().await.retain(|w| w.sock != sock);
    }

    /// The window at `sock` became the active toplevel. False for a socket
    /// that is not registered.
    pub async fn focused(&self, sock: &std::path::Path) -> bool {
        let mut wins = self.windows.lock().await;
        let Some(window) = wins.iter_mut().find(|w| w.sock == sock) else {
            tracing::debug!(sock = %sock.display(), "focus reported by a window that is not registered; ignored");
            return false;
        };
        window.focused = self.focus_tick();
        tracing::debug!(id = window.id, focused = window.focused, "window focused");
        true
    }

    /// The registered windows, the most recently focused first.
    pub async fn by_focus(&self) -> Vec<WindowEntry> {
        let mut wins = self.windows.lock().await.clone();
        wins.sort_by_key(|w| std::cmp::Reverse(w.focused));
        wins
    }

    /// "Show in folder": `path` opens as a new tab of the most recently
    /// focused window, selecting `select`, through the window's `open_tab`
    /// (the window decides pane and fit). A window whose socket is gone is
    /// dropped and the next one tried; a window that refuses ends the
    /// attempt, so the caller opens a window of its own.
    pub async fn show_in_folder(
        &self,
        path: PathBuf,
        select: Option<PathBuf>,
        activation_token: Option<String>,
    ) -> DaemonReply {
        use drake_core::command::{Command, CommandResult};
        let candidates = self.by_focus().await;
        if candidates.is_empty() {
            tracing::info!(path = %path.display(), "show in folder: no window is open; the caller opens one");
            return DaemonReply::err("no drake window is open");
        }
        for w in candidates {
            tracing::info!(id = w.id, focused = w.focused, path = %path.display(), select = ?select,
                token = activation_token.is_some(), "show in folder: routed to the most recently focused window");
            let cmd = Command::OpenTab {
                window_id: w.local_id,
                path: path.clone(),
                pane: None,
                activate: true,
                select: select.clone(),
                activation_token: activation_token.clone(),
            };
            match send_window_cmd(&w.sock, &cmd).await {
                Ok(CommandResult::TabId { id }) => {
                    tracing::info!(
                        id = w.id,
                        tab = id,
                        "show in folder: the window opened the tab"
                    );
                    return DaemonReply::Shown {
                        window_id: w.id,
                        tab: id,
                    };
                }
                Ok(CommandResult::Error { message }) => {
                    tracing::info!(id = w.id, %message, "show in folder: the window refused; the caller opens a window");
                    return DaemonReply::err(format!("window {} refused: {message}", w.id));
                }
                Ok(other) => {
                    tracing::warn!(
                        id = w.id,
                        ?other,
                        "show in folder: open_tab answered something other than a tab id"
                    );
                    return DaemonReply::err(format!("window {} gave no tab", w.id));
                }
                Err(WindowSendError::Unreachable(e)) => {
                    tracing::info!(id = w.id, error = %e, "show in folder: window unreachable; dropping its registration, trying the next");
                    self.unregister(&w.sock).await;
                }
                Err(WindowSendError::NoReply) => {
                    tracing::warn!(id = w.id, "show in folder: the window did not reply");
                    return DaemonReply::err(format!("window {} did not reply", w.id));
                }
            }
        }
        tracing::info!(path = %path.display(), "show in folder: no window was reachable; the caller opens one");
        DaemonReply::err("no drake window is reachable")
    }

    pub async fn list(&self) -> Vec<WindowInfo> {
        self.windows
            .lock()
            .await
            .iter()
            .map(|w| WindowInfo { id: w.id })
            .collect()
    }

    pub async fn find_window(&self, window_id: u32) -> Option<WindowEntry> {
        let wins = self.windows.lock().await;
        wins.iter().find(|w| w.id == window_id).cloned()
    }

    pub async fn dispatch_to_window(
        &self,
        window_id: u32,
        mut cmd: drake_core::command::Command,
    ) -> drake_core::command::CommandResult {
        use drake_core::command::CommandResult;
        let Some(w) = self.find_window(window_id).await else {
            return CommandResult::error(format!("no drake window with id {window_id}"));
        };
        cmd.set_window_id(w.local_id);
        match send_window_cmd(&w.sock, &cmd).await {
            Ok(CommandResult::State { mut snapshot }) => {
                snapshot.window_id = w.id;
                CommandResult::State { snapshot }
            }
            Ok(result) => result,
            Err(WindowSendError::Unreachable(e)) => {
                tracing::debug!(id = w.id, sock = %w.sock.display(), error = %e, "window unreachable; dropping its registration");
                self.unregister(&w.sock).await;
                CommandResult::error("window not reachable")
            }
            Err(WindowSendError::NoReply) => CommandResult::error("window did not reply"),
        }
    }

    pub async fn close(&self, window_id: u32) -> drake_core::command::CommandResult {
        self.dispatch_to_window(
            window_id,
            drake_core::command::Command::CloseWindow { window_id },
        )
        .await
    }

    pub async fn open(&self, path: Option<PathBuf>) -> drake_core::command::CommandResult {
        use drake_core::command::CommandResult;

        let drake = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("drake")));

        let Some(exe) = drake.filter(|p| p.exists()) else {
            return CommandResult::error("drake binary not found");
        };
        if let Err(message) = check_sibling_protocol(&exe).await {
            return CommandResult::error(message);
        }

        // A terminal launch can detach through setsid and change PID.
        let token = uuid::Uuid::new_v4().simple().to_string();
        // Awaited before the spawn, so an early registration is not missed.
        self.opened.lock().await.insert(token.clone(), None);
        let mut cmd = tokio::process::Command::new(&exe);
        cmd.arg("--open-token").arg(&token);
        if let Some(p) = &path {
            cmd.arg("--").arg(p);
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                self.opened.lock().await.remove(&token);
                return CommandResult::error(format!("failed to spawn drake: {e}"));
            }
        };
        tokio::spawn(async move {
            let _ = child.wait().await;
        });

        match self
            .wait_for_open(&token, std::time::Duration::from_secs(3))
            .await
        {
            Some(id) => CommandResult::WindowId { id },
            None => CommandResult::error("timeout: window did not register"),
        }
    }

    async fn wait_for_open(&self, token: &str, limit: std::time::Duration) -> Option<u32> {
        self.opened
            .lock()
            .await
            .entry(token.to_owned())
            .or_insert(None);
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            // Arm before checking to avoid missing a registration before waiting.
            let notified = self.window_registered.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(id) = self.registered(token).await {
                return Some(id);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                // Check once more for registration at the deadline; either way
                // the token is no longer awaited.
                return self.opened.lock().await.remove(token).flatten();
            }
        }
    }

    /// The window `token` registered, ending its wait.
    async fn registered(&self, token: &str) -> Option<u32> {
        let mut opened = self.opened.lock().await;
        let id = opened.get(token).copied().flatten()?;
        opened.remove(token);
        Some(id)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RequestRead {
    TooLong,
    /// Closed, unreadable or not sent in time.
    Failed,
}

/// A client's one request line: at most `limit` bytes, sent within `deadline`.
async fn read_request(
    stream: impl tokio::io::AsyncRead + Unpin,
    limit: usize,
    deadline: std::time::Duration,
) -> Result<String, RequestRead> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let mut reader = BufReader::new(stream.take(limit as u64 + 1));
    let mut line = Vec::new();
    tokio::time::timeout(deadline, reader.read_until(b'\n', &mut line))
        .await
        .map_err(|_| RequestRead::Failed)?
        .map_err(|_| RequestRead::Failed)?;
    if line.len() > limit {
        return Err(RequestRead::TooLong);
    }
    String::from_utf8(line).map_err(|_| RequestRead::Failed)
}

/// A client's one request line and the descriptors passed with its first
/// bytes. A line that carries descriptors may be up to `adopt_limit` bytes,
/// any other up to `limit`.
async fn read_request_with_fds(
    stream: &mut tokio::net::UnixStream,
    limit: usize,
    adopt_limit: usize,
    deadline: std::time::Duration,
) -> Result<(String, Vec<std::os::fd::OwnedFd>), RequestRead> {
    let read = async {
        let mut first = vec![0u8; 64 * 1024];
        let (n, fds) = drake_core::ipc::recv_with_fds(&*stream, &mut first)
            .await
            .map_err(|_| RequestRead::Failed)?;
        if n == 0 {
            return Err(RequestRead::Failed);
        }
        first.truncate(n);
        let limit = if fds.is_empty() { limit } else { adopt_limit };
        if first.contains(&b'\n') || first.len() > limit {
            return finish_line(first, limit).map(|line| (line, fds));
        }
        let rest = read_request(&mut *stream, limit - first.len(), deadline).await;
        match rest {
            Ok(rest) => {
                first.extend_from_slice(rest.as_bytes());
                finish_line(first, limit).map(|line| (line, fds))
            }
            Err(RequestRead::TooLong) => Err(RequestRead::TooLong),
            Err(RequestRead::Failed) => Err(RequestRead::Failed),
        }
    };
    tokio::time::timeout(deadline, read)
        .await
        .map_err(|_| RequestRead::Failed)?
}

fn finish_line(mut bytes: Vec<u8>, limit: usize) -> Result<String, RequestRead> {
    if let Some(end) = bytes.iter().position(|&b| b == b'\n') {
        bytes.truncate(end + 1);
    }
    if bytes.len() > limit {
        return Err(RequestRead::TooLong);
    }
    String::from_utf8(bytes).map_err(|_| RequestRead::Failed)
}

pub async fn serve_socket(state: Arc<DaemonState>) {
    use tokio::io::AsyncWriteExt;
    use tokio::net::UnixListener;

    let path = sock_path();
    if let Some(parent) = path.parent() {
        if let Err(e) = ensure_socket_dir(parent).await {
            tracing::error!("daemon socket not bound: {e}");
            return;
        }
        let dir = parent.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || drake_core::window_sockets::sweep_orphan(&dir))
            .await;
    }
    let _ = tokio::fs::remove_file(&path).await;

    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("daemon socket bind error: {e}");
            return;
        }
    };

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        let state = state.clone();

        tokio::spawn(async move {
            let mut stream = stream;
            let (line, fds) = match read_request_with_fds(
                &mut stream,
                drake_core::tuning::daemon::REQUEST_BYTES,
                drake_core::tuning::daemon::ADOPT_BYTES,
                drake_core::tuning::daemon::REQUEST_READ,
            )
            .await
            {
                Ok(read) => read,
                Err(RequestRead::TooLong) => {
                    let s = serde_json::to_string(&DaemonReply::err("request too long"))
                        .unwrap_or_default();
                    let _ = stream.write_all(format!("{s}\n").as_bytes()).await;
                    return;
                }
                Err(RequestRead::Failed) => return,
            };

            let reply = reply_for(line.trim(), &state, fds).await;

            let s = serde_json::to_string(&reply).unwrap_or_default();
            let _ = stream.write_all(format!("{s}\n").as_bytes()).await;
        });
    }
}

async fn sibling_protocol(exe: &std::path::Path) -> Result<u32, String> {
    let probe = tokio::process::Command::new(exe)
        .arg("--daemon-protocol")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(drake_core::tuning::daemon::IPC, probe)
        .await
        .map_err(|_| "it did not answer in time".to_string())?
        .map_err(|e| format!("it could not be started: {e}"))?;
    if !output.status.success() {
        return Err("it does not know --daemon-protocol".into());
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .map_err(|_| "it printed no protocol version".into())
}

async fn check_sibling_protocol(exe: &std::path::Path) -> Result<(), String> {
    match sibling_protocol(exe).await {
        Ok(protocol) if protocol == DAEMON_PROTOCOL => Ok(()),
        Ok(protocol) => Err(format!(
            "draked is outdated: {} speaks protocol {protocol}, draked speaks {DAEMON_PROTOCOL}; restart draked",
            exe.display()
        )),
        Err(reason) => Err(format!(
            "draked cannot use {}: {reason}; install matching builds and restart draked",
            exe.display()
        )),
    }
}

/// Descriptors passed with any request but `AdoptJob` close when they drop.
async fn reply_for(line: &str, state: &DaemonState, fds: Vec<std::os::fd::OwnedFd>) -> DaemonReply {
    let request = serde_json::from_str::<Request>(line);
    if !fds.is_empty()
        && !matches!(
            request,
            Ok(Request {
                cmd: WireCmd::AdoptJob { .. },
                ..
            })
        )
    {
        tracing::warn!(
            target: "draked::jobs",
            fds = fds.len(),
            "descriptors passed with a request that is no hand-over; closed"
        );
    }
    match request {
        Err(e) => DaemonReply::err(format!("parse error: {e}")),
        Ok(Request {
            cmd: WireCmd::Hello,
            ..
        }) => dispatch(WireCmd::Hello, state, Vec::new()).await,
        Ok(Request { protocol, .. }) if protocol != DAEMON_PROTOCOL => DaemonReply::err(format!(
            "protocol mismatch: client speaks {protocol}, draked speaks {DAEMON_PROTOCOL}; \
             install matching builds (`cargo xtask install-daemon`)"
        )),
        Ok(Request { cmd, .. }) => dispatch(cmd, state, fds).await,
    }
}

async fn dispatch(
    cmd: WireCmd,
    state: &DaemonState,
    fds: Vec<std::os::fd::OwnedFd>,
) -> DaemonReply {
    use drake_core::command::Command;
    match cmd {
        WireCmd::Hello => DaemonReply::Hello {
            git_sha: drake_core::version::GIT_SHA.to_string(),
            semver: drake_core::version::SEMVER.to_string(),
            protocol: DAEMON_PROTOCOL,
            helper_abi: drake_fsio::HELPER_ABI.to_string(),
            stopping: state.stopping(),
        },

        WireCmd::AdoptJob {
            job,
            kind,
            label,
            paths,
            journal,
            helper_pid,
            helper_abi,
            stderr,
            state: job_state,
            tail,
            claims: _,
            origin,
            stop_grace_secs,
        } => {
            let adoption = jobs::Adoption {
                job,
                kind,
                label,
                paths,
                journal,
                helper_pid,
                helper_abi,
                stderr,
                state: job_state,
                tail,
                origin,
                stop_grace: std::time::Duration::from_secs(stop_grace_secs.min(3600)),
            };
            match state.jobs.adopt(adoption, fds) {
                Ok(job) => DaemonReply::Adopted { job },
                Err(jobs::Refused(why)) => DaemonReply::err(format!("hand-over refused: {why}")),
            }
        }
        WireCmd::ListHeldJobs => DaemonReply::HeldJobs {
            jobs: state.jobs.list(),
        },
        WireCmd::CancelHeldJob { id } => match state.jobs.cancel(id) {
            Ok(()) => DaemonReply::Ack,
            Err(message) => DaemonReply::err(message),
        },

        WireCmd::ListWindows => DaemonReply::Windows {
            windows: state.list().await,
        },

        WireCmd::RegisterWindow {
            pid,
            local_id,
            sock,
            open_token,
        } => {
            state.register(pid, local_id, sock, open_token).await;
            DaemonReply::Ack
        }
        WireCmd::UnregisterWindow { sock } => {
            state.unregister(&sock).await;
            DaemonReply::Ack
        }
        WireCmd::WindowFocused { sock } => {
            state.focused(&sock).await;
            DaemonReply::Ack
        }
        WireCmd::ShowInFolder {
            path,
            select,
            activation_token,
        } => state.show_in_folder(path, select, activation_token).await,

        WireCmd::Mutating { .. } | WireCmd::Done { .. } => DaemonReply::Ack,

        WireCmd::Cmd {
            command: Command::OpenWindow { path },
        } => DaemonReply::Cmd {
            result: state.open(path).await,
        },
        WireCmd::Cmd {
            command: Command::CloseWindow { window_id },
        } => DaemonReply::Cmd {
            result: state.close(window_id).await,
        },

        // A command that names no window is refused: routing it to whichever
        // window registered last would act on a window the caller never chose.
        WireCmd::Cmd { command } => match command.window_id() {
            Some(id) => DaemonReply::Cmd {
                result: state.dispatch_to_window(id, command).await,
            },
            None => DaemonReply::Cmd {
                result: drake_core::command::CommandResult::error(
                    "this command names no window; draked routes only window commands",
                ),
            },
        },
    }
}

pub enum WindowSendError {
    Unreachable(std::io::Error),
    NoReply,
}

pub async fn send_window_cmd(
    sock: &std::path::Path,
    cmd: &drake_core::command::Command,
) -> Result<drake_core::command::CommandResult, WindowSendError> {
    send_window_cmd_within(
        sock,
        cmd,
        drake_core::tuning::daemon::ROUTE_REPLY,
        drake_core::tuning::daemon::REPLY_BYTES,
    )
    .await
}

/// Routes `cmd` to the window at `sock`; its reply line must arrive within
/// `deadline` and be at most `limit` bytes.
async fn send_window_cmd_within(
    sock: &std::path::Path,
    cmd: &drake_core::command::Command,
    deadline: std::time::Duration,
    limit: usize,
) -> Result<drake_core::command::CommandResult, WindowSendError> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let send = async {
        let mut stream = UnixStream::connect(sock)
            .await
            .map_err(WindowSendError::Unreachable)?;
        let line = serde_json::to_string(cmd).map_err(|_| WindowSendError::NoReply)?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|_| WindowSendError::NoReply)?;
        Ok(stream)
    };
    let mut stream = tokio::time::timeout(drake_core::tuning::daemon::ROUTE_SEND, send)
        .await
        .map_err(|_| WindowSendError::NoReply)??;
    let mut buf = Vec::new();
    let mut reader = BufReader::new((&mut stream).take(limit as u64 + 1));
    tokio::time::timeout(deadline, reader.read_until(b'\n', &mut buf))
        .await
        .map_err(|_| WindowSendError::NoReply)?
        .map_err(|_| WindowSendError::NoReply)?;
    if buf.len() > limit {
        return Err(WindowSendError::NoReply);
    }
    serde_json::from_slice(buf.trim_ascii()).map_err(|_| WindowSendError::NoReply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use drake_core::command::{Command, CommandResult};

    fn block<F: std::future::Future>(f: F) -> F::Output {
        drake_core::TOKIO.block_on(f)
    }

    /// A test folder removed when the guard drops, whether the test passes or fails.
    struct Scratch(PathBuf);

    impl std::ops::Deref for Scratch {
        type Target = std::path::Path;

        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(name: &str) -> Scratch {
        // Short: a socket path inside must fit `sun_path`.
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!(
            "drake-daemon-test-{name}-{}",
            unique.get(..8).unwrap_or(&unique)
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Scratch(dir)
    }

    fn stand_in(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn the_sibling_must_speak_the_daemons_protocol() {
        let dir = scratch("sibling-probe");
        let same = stand_in(&dir, "same", &format!("echo {DAEMON_PROTOCOL}"));
        assert_eq!(block(check_sibling_protocol(&same)), Ok(()));
        let newer = stand_in(&dir, "newer", &format!("echo {}", DAEMON_PROTOCOL + 1));
        let message = block(check_sibling_protocol(&newer)).unwrap_err();
        assert!(message.contains("draked is outdated"), "{message}");
        let old = stand_in(
            &dir,
            "old",
            "echo 'drake: unknown option: --daemon-protocol' >&2; exit 1",
        );
        let message = block(check_sibling_protocol(&old)).unwrap_err();
        assert!(
            message.contains("does not know --daemon-protocol"),
            "{message}"
        );
        let silent = stand_in(&dir, "silent", "exit 0");
        assert!(block(check_sibling_protocol(&silent))
            .unwrap_err()
            .contains("no protocol version"));
    }
    #[test]
    fn requests_are_answered_only_in_the_same_protocol() {
        let state = DaemonState::new();
        let current = format!(r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"ListWindows"}}"#);
        assert!(matches!(
            block(reply_for(&current, &state, Vec::new())),
            DaemonReply::Windows { .. }
        ));
        let unversioned = r#"{"cmd":"ListWindows"}"#;
        let DaemonReply::Error { message } = block(reply_for(unversioned, &state, Vec::new()))
        else {
            panic!()
        };
        assert!(
            message.contains("protocol mismatch: client speaks 0"),
            "{message}"
        );
        let future = format!(
            r#"{{"protocol":{},"cmd":"ListWindows"}}"#,
            DAEMON_PROTOCOL + 1
        );
        assert!(matches!(
            block(reply_for(&future, &state, Vec::new())),
            DaemonReply::Error { .. }
        ));
    }

    #[test]
    fn hello_answers_any_protocol_and_reports_its_own() {
        let state = DaemonState::new();
        let DaemonReply::Hello { protocol, .. } =
            block(reply_for(r#"{"cmd":"Hello"}"#, &state, Vec::new()))
        else {
            panic!()
        };
        assert_eq!(protocol, DAEMON_PROTOCOL);
    }
    #[test]
    fn a_window_registers_once_per_socket_and_reregistering_gets_a_fresh_id() {
        let state = DaemonState::new();
        let first = block(state.register(10, 1, "/s/a".into(), None));
        let again = block(state.register(10, 1, "/s/a".into(), None));
        assert_ne!(first, again, "a re-registration must not keep the old id");
        let ids: Vec<u32> = block(state.list()).into_iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![again]);
        assert!(block(state.find_window(first)).is_none());
    }

    #[test]
    fn unregister_removes_only_that_window_of_a_process() {
        let state = DaemonState::new();
        let a = block(state.register(10, 1, "/s/a".into(), None));
        let b = block(state.register(10, 2, "/s/b".into(), None));
        block(state.unregister(std::path::Path::new("/s/a")));
        let ids: Vec<u32> = block(state.list()).into_iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![b]);
        assert!(block(state.find_window(a)).is_none());
    }

    #[test]
    fn fresh_ids_are_never_zero_or_live() {
        let live: Vec<WindowEntry> = (1..=50)
            .map(|i| WindowEntry {
                id: i,
                pid: 1,
                local_id: i,
                sock: format!("/s/{i}").into(),
                focused: u64::from(i),
            })
            .collect();
        for _ in 0..1000 {
            let id = fresh_window_id(&live);
            assert!(id != 0 && !live.iter().any(|w| w.id == id));
        }
    }

    #[test]
    fn an_unreachable_window_is_dropped() {
        let dir = scratch("unreachable");
        let state = DaemonState::new();
        let id = block(state.register(10, 1, dir.join("gone.sock"), None));
        let result = block(state.dispatch_to_window(
            id,
            Command::Refresh {
                window_id: id,
                tab: None,
            },
        ));
        assert!(matches!(result, CommandResult::Error { .. }));
        assert!(block(state.list()).is_empty());
    }

    #[test]
    fn a_command_without_a_window_id_is_refused_not_routed() {
        let dir = scratch("no-window-id");
        let state = DaemonState::new();
        // Routing to this window would fail to reach it and drop its registration.
        let id = block(state.register(10, 7, dir.join("w.sock"), None));
        let undo =
            format!(r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"Cmd","command":{{"op":"undo"}}}}"#);
        let reply = block(reply_for(&undo, &state, Vec::new()));
        assert!(matches!(reply, DaemonReply::Error { .. }), "{reply:?}");
        let trash = format!(
            r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"Cmd","command":{{"op":"trash","paths":["/x"]}}}}"#
        );
        let reply = block(reply_for(&trash, &state, Vec::new()));
        let DaemonReply::Cmd {
            result: CommandResult::Error { message },
        } = reply
        else {
            panic!("expected a refusal, got {reply:?}");
        };
        assert!(message.contains("names no window"), "{message}");
        let ids: Vec<u32> = block(state.list()).into_iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![id], "a window was contacted");
    }

    #[test]
    fn an_unknown_id_is_an_error_not_the_active_window() {
        let state = DaemonState::new();
        let id = block(state.register(10, 1, "/s/a".into(), None));
        let result = block(state.close(id.wrapping_add(1)));
        assert!(matches!(result, CommandResult::Error { .. }), "{result:?}");
    }

    fn fake_window(
        sock: &std::path::Path,
        local: u32,
        cwd: PathBuf,
    ) -> std::thread::JoinHandle<Option<Command>> {
        let listener = std::os::unix::net::UnixListener::bind(sock).expect("bind fake window");
        let snapshot = drake_core::state::StateView {
            window_id: local,
            cwd,
            view: drake_core::command::ViewKind::Detail,
            flat: false,
            selection: Vec::new(),
            undo_depth: 0,
            clipboard: None,
            shelf: Vec::new(),
            mode: "shallow".into(),
            tab: 4,
            focused_pane: drake_core::state::PaneRole::Secondary,
            panes: vec![drake_core::state::PaneView {
                role: drake_core::state::PaneRole::Primary,
                active_tab: 4,
                tabs: vec![drake_core::state::TabInfo {
                    id: 4,
                    cwd: PathBuf::from("/x"),
                    home: drake_core::state::PaneRole::Secondary,
                }],
            }],
        };
        std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            let (stream, _) = listener.accept().ok()?;
            let mut line = String::new();
            std::io::BufReader::new(&stream).read_line(&mut line).ok()?;
            let cmd: Command = serde_json::from_str(line.trim()).ok()?;
            let reply = match &cmd {
                Command::Snapshot { .. } => CommandResult::State { snapshot },
                Command::OpenTab { .. } => CommandResult::TabId { id: 5 },
                other => CommandResult::Text {
                    text: format!("{:?}", other.window_id()),
                },
            };
            let mut stream = stream;
            writeln!(stream, "{}", serde_json::to_string(&reply).ok()?).ok()?;
            Some(cmd)
        })
    }

    #[test]
    fn routed_commands_reach_the_window_with_its_local_id() {
        let dir = scratch("rewrite");
        let state = DaemonState::new();
        let sock = dir.join("w.sock");
        let server = fake_window(&sock, 7, dir.to_path_buf());
        let public = block(state.register(10, 7, sock, None));
        let result = block(state.close(public));
        let got = server.join().expect("fake window").expect("a command");
        assert!(
            matches!(got, Command::CloseWindow { window_id: 7 }),
            "{got:?}"
        );
        assert!(matches!(result, CommandResult::Text { .. }));
    }

    #[test]
    fn a_cancel_from_the_wire_reaches_the_window_with_its_local_id_and_job() {
        let dir = scratch("cancel");
        let state = DaemonState::new();
        let sock = dir.join("w.sock");
        let server = fake_window(&sock, 7, dir.to_path_buf());
        let public = block(state.register(10, 7, sock, None));
        let job = uuid::Uuid::from_u128(42);
        let line = format!(
            r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"Cmd","command":{{"op":"cancel_job","window_id":{public},"id":"{job}"}}}}"#
        );
        let reply = block(reply_for(&line, &state, Vec::new()));
        let got = server.join().expect("fake window").expect("a command");
        assert!(
            matches!(got, Command::CancelJob { window_id: 7, id } if id == job),
            "{got:?}"
        );
        assert!(
            matches!(
                reply,
                DaemonReply::Cmd {
                    result: CommandResult::Text { .. }
                }
            ),
            "{reply:?}"
        );
    }

    #[test]
    fn a_held_cancel_for_an_unknown_job_is_refused_by_name() {
        let state = DaemonState::new();
        let job = uuid::Uuid::from_u128(42);
        let line =
            format!(r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"CancelHeldJob","id":"{job}"}}"#);
        let DaemonReply::Error { message } = block(reply_for(&line, &state, Vec::new())) else {
            panic!("an unknown held job was cancelled")
        };
        assert_eq!(message, format!("draked holds no job {job}"));
    }

    #[test]
    fn a_snapshot_reports_the_public_id() {
        let dir = scratch("snapshot");
        let state = DaemonState::new();
        let sock = dir.join("w.sock");
        let server = fake_window(&sock, 7, dir.to_path_buf());
        let public = block(state.register(10, 7, sock, None));
        let result = block(state.dispatch_to_window(
            public,
            Command::Snapshot {
                window_id: public,
                tab: None,
            },
        ));
        let _ = server.join();
        match result {
            CommandResult::State { snapshot } => {
                assert_eq!(snapshot.window_id, public);
                assert_eq!(
                    (snapshot.tab, snapshot.focused_pane, snapshot.panes.len()),
                    (4, drake_core::state::PaneRole::Secondary, 1),
                    "the panes and tabs pass through unchanged"
                );
            }
            other => panic!("expected a snapshot, got {other:?}"),
        }
    }

    #[test]
    fn a_named_tab_reaches_the_window_unchanged() {
        let dir = scratch("tab");
        let state = DaemonState::new();
        let sock = dir.join("w.sock");
        let server = fake_window(&sock, 7, dir.to_path_buf());
        let public = block(state.register(10, 7, sock, None));
        let _ = block(state.dispatch_to_window(
            public,
            Command::SetView {
                window_id: public,
                kind: drake_core::command::ViewKind::Thumb,
                tab: Some(9),
            },
        ));
        let got = server.join().expect("fake window").expect("a command");
        assert!(
            matches!(
                got,
                Command::SetView {
                    window_id: 7,
                    tab: Some(9),
                    ..
                }
            ),
            "{got:?}"
        );
    }

    #[test]
    fn show_tab_and_open_tab_reach_the_window_with_their_tab_and_pane() {
        let dir = scratch("tab-commands");
        let state = DaemonState::new();
        let sock = dir.join("w.sock");
        let server = fake_window(&sock, 7, dir.to_path_buf());
        let public = block(state.register(10, 7, sock, None));
        let line = format!(
            r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"Cmd","command":{{"op":"show_tab","window_id":{public},"tab":9}}}}"#
        );
        let _ = block(reply_for(&line, &state, Vec::new()));
        let got = server.join().expect("fake window").expect("a command");
        assert!(
            matches!(
                got,
                Command::ShowTab {
                    window_id: 7,
                    tab: 9
                }
            ),
            "{got:?}"
        );

        let sock = dir.join("w2.sock");
        let server = fake_window(&sock, 8, dir.to_path_buf());
        let public = block(state.register(10, 8, sock, None));
        let line = format!(
            r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"Cmd","command":{{"op":"open_tab","window_id":{public},"path":"/x","pane":"secondary","activate":false}}}}"#
        );
        let _ = block(reply_for(&line, &state, Vec::new()));
        let got = server.join().expect("fake window").expect("a command");
        assert!(
            matches!(
                &got,
                Command::OpenTab {
                    window_id: 8,
                    pane: Some(drake_core::state::PaneRole::Secondary),
                    activate: false,
                    path,
                    select: None,
                    activation_token: None,
                } if path == std::path::Path::new("/x")
            ),
            "{got:?}"
        );
    }

    /// "Show in folder" goes to the most recently focused window as its
    /// `open_tab`, carrying the file and the token; a window whose socket
    /// is gone is dropped and the next one is tried.
    #[test]
    fn show_in_folder_goes_to_the_most_recently_focused_reachable_window() {
        let dir = scratch("show-in-folder");
        let state = DaemonState::new();
        let sock = dir.join("w1.sock");
        let server = fake_window(&sock, 7, dir.to_path_buf());
        let used = block(state.register(10, 7, sock.clone(), None));
        let idle = block(state.register(11, 1, dir.join("idle.sock"), None));
        assert!(
            block(state.focused(&sock)),
            "a registered window takes focus"
        );
        let gone = block(state.register(12, 1, dir.join("gone.sock"), None));
        let order: Vec<u32> = block(state.by_focus()).iter().map(|w| w.id).collect();
        assert_eq!(
            order,
            vec![gone, used, idle],
            "the newest registration counts as focused"
        );
        let line = format!(
            r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"ShowInFolder","path":"/d","select":"/d/f","activation_token":"tok"}}"#
        );
        let reply = block(reply_for(&line, &state, Vec::new()));
        let got = server.join().expect("fake window").expect("a command");
        assert!(
            matches!(
                &got,
                Command::OpenTab {
                    window_id: 7,
                    pane: None,
                    activate: true,
                    path,
                    select: Some(select),
                    activation_token: Some(token),
                } if path == std::path::Path::new("/d")
                    && select == std::path::Path::new("/d/f")
                    && token == "tok"
            ),
            "{got:?}"
        );
        assert!(
            matches!(reply, DaemonReply::Shown { window_id, tab: 5 } if window_id == used),
            "{reply:?}"
        );
        let left: Vec<u32> = block(state.list()).into_iter().map(|w| w.id).collect();
        assert_eq!(left, vec![used, idle], "the unreachable window was dropped");
        assert!(
            !block(state.focused(&dir.join("gone.sock"))),
            "a dropped window's focus is ignored"
        );
    }

    #[test]
    fn show_in_folder_without_a_window_is_refused() {
        let state = DaemonState::new();
        let line = format!(r#"{{"protocol":{DAEMON_PROTOCOL},"cmd":"ShowInFolder","path":"/d"}}"#);
        let DaemonReply::Error { message } = block(reply_for(&line, &state, Vec::new())) else {
            panic!("routed without a window")
        };
        assert_eq!(message, "no drake window is open");
    }

    #[test]
    fn a_client_of_the_previous_protocol_is_refused_before_its_tab_command() {
        let state = DaemonState::new();
        let line = format!(
            r#"{{"protocol":{},"cmd":"Cmd","command":{{"op":"show_tab","window_id":1,"tab":9}}}}"#,
            DAEMON_PROTOCOL - 1
        );
        let DaemonReply::Error { message } = block(reply_for(&line, &state, Vec::new())) else {
            panic!("an old client's request was answered")
        };
        assert!(
            message.contains(&format!(
                "protocol mismatch: client speaks {}, draked speaks {DAEMON_PROTOCOL}",
                DAEMON_PROTOCOL - 1
            )),
            "{message}"
        );
    }

    #[test]
    fn open_waits_for_its_own_token() {
        let state = std::sync::Arc::new(DaemonState::new());
        let waiter = {
            let state = state.clone();
            drake_core::TOKIO.spawn(async move {
                state
                    .wait_for_open("mine", std::time::Duration::from_secs(2))
                    .await
            })
        };
        block(async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            state
                .register(11, 1, "/s/other".into(), Some("theirs".into()))
                .await;
            state.register(12, 1, "/s/plain".into(), None).await;
        });
        let mine = block(state.register(13, 1, "/s/mine".into(), Some("mine".into())));
        let got = block(waiter).expect("waiter task");
        assert_eq!(got, Some(mine));
    }

    #[test]
    fn a_silent_client_ends_its_request_at_the_deadline() {
        let got = block(async {
            let (_client, server) = tokio::net::UnixStream::pair().expect("pair");
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                read_request(server, 64, std::time::Duration::from_millis(100)),
            )
            .await
        });
        assert_eq!(
            got,
            Ok(Err(RequestRead::Failed)),
            "the read waited past its deadline"
        );
    }

    #[test]
    fn a_request_longer_than_the_limit_is_refused_without_reading_it_all() {
        let got = block(async {
            use tokio::io::AsyncWriteExt;
            let (mut client, server) = tokio::net::UnixStream::pair().expect("pair");
            // Keeps writing without a newline, as long as the reader takes it.
            let writer = tokio::spawn(async move {
                let chunk = vec![b'x'; 4096];
                while client.write_all(&chunk).await.is_ok() {}
            });
            let got = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                read_request(server, 64, std::time::Duration::from_secs(10)),
            )
            .await;
            writer.abort();
            got
        });
        assert_eq!(got, Ok(Err(RequestRead::TooLong)));
    }

    #[test]
    fn a_request_line_within_the_limit_is_read() {
        let got = block(async {
            use tokio::io::AsyncWriteExt;
            let (mut client, server) = tokio::net::UnixStream::pair().expect("pair");
            client.write_all(b"{\"x\":1}\n").await.expect("write");
            read_request(server, 64, std::time::Duration::from_secs(1)).await
        });
        assert_eq!(got.as_deref().map(str::trim), Ok("{\"x\":1}"));
    }

    #[test]
    fn a_silent_window_ends_the_routed_command_at_its_deadline() {
        let dir = scratch("silent-window");
        let sock = dir.join("w.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        let holder = std::thread::spawn(move || {
            // Takes the command and never answers until the test is done.
            let held = listener.accept().ok();
            std::thread::sleep(std::time::Duration::from_secs(3));
            drop(held);
        });
        let got = block(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                send_window_cmd_within(
                    &sock,
                    &Command::Snapshot {
                        window_id: 1,
                        tab: None,
                    },
                    std::time::Duration::from_millis(100),
                    1 << 20,
                ),
            )
            .await
        });
        let _ = holder.join();
        assert!(
            matches!(got, Ok(Err(WindowSendError::NoReply))),
            "the route waited past its deadline"
        );
    }

    #[test]
    fn a_token_that_registers_after_its_wait_is_not_kept() {
        let state = DaemonState::new();
        let got = block(state.wait_for_open("late", std::time::Duration::from_millis(20)));
        assert_eq!(got, None);
        block(state.register(14, 1, "/s/late".into(), Some("late".into())));
        block(state.register(15, 1, "/s/stray".into(), Some("stray".into())));
        let kept = block(state.opened.lock()).len();
        assert_eq!(
            kept, 0,
            "tokens nobody waits for stay for the process lifetime"
        );
    }

    /// Descriptors passed with a request that is no hand-over close once
    /// the request is answered: the pipe they name sees its end.
    #[test]
    fn descriptors_with_another_request_are_closed() {
        use std::io::Read;
        let (mut read_end, write_end) = std::io::pipe().expect("pipe");
        let state = DaemonState::new();
        let reply = block(async {
            let (client, mut server) = tokio::net::UnixStream::pair().expect("pair");
            let line = format!("{{\"protocol\":{DAEMON_PROTOCOL},\"cmd\":\"ListWindows\"}}\n");
            let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut control = rustix::net::SendAncillaryBuffer::new(&mut space);
            let fds = [std::os::fd::AsFd::as_fd(&write_end)];
            assert!(control.push(rustix::net::SendAncillaryMessage::ScmRights(&fds)));
            rustix::net::sendmsg(
                &client,
                &[std::io::IoSlice::new(line.as_bytes())],
                &mut control,
                rustix::net::SendFlags::empty(),
            )
            .expect("sendmsg");
            let (line, fds) =
                read_request_with_fds(&mut server, 64, 1024, std::time::Duration::from_secs(1))
                    .await
                    .expect("read");
            assert_eq!(fds.len(), 1, "the descriptor arrived");
            reply_for(line.trim(), &state, fds).await
        });
        assert!(matches!(reply, DaemonReply::Windows { .. }), "{reply:?}");
        drop(write_end);
        let mut rest = Vec::new();
        read_end
            .read_to_end(&mut rest)
            .expect("the passed copy was closed, so the pipe ends");
    }

    #[test]
    fn open_gives_up_after_its_limit() {
        let state = DaemonState::new();
        let got = block(state.wait_for_open("never", std::time::Duration::from_millis(50)));
        assert_eq!(got, None);
    }
}
