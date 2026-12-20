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

pub async fn ensure_socket_dir(dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        tracing::warn!(
            "XDG_RUNTIME_DIR unset — control sockets go under {} (protected only by 0700 dir perms)",
            dir.display()
        );
    }
    let _ = tokio::fs::create_dir_all(dir).await;
    let _ = tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await;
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
}

pub async fn request(cmd: &WireCmd) -> Result<DaemonReply, RequestError> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let send = async {
        let mut stream = UnixStream::connect(sock_path())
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
    let mut buf = String::new();
    BufReader::new(&mut stream)
        .read_line(&mut buf)
        .await
        .map_err(|_| RequestError::NoReply)?;
    serde_json::from_str(buf.trim()).map_err(|_| RequestError::NoReply)
}

pub async fn send_cmd(cmd: &WireCmd) -> Option<DaemonReply> {
    tokio::time::timeout(crate::tuning::daemon::IPC, request(cmd))
        .await
        .ok()?
        .ok()
}
