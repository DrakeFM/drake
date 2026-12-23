//! A running job's helper detached from its pump at a frame boundary, to be
//! adopted by another process (`draked`) through file descriptors passed over
//! a Unix socket, or resumed by the pump that detached it.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;

pub use tokio::net::unix::pipe;

use crate::ops::child_control::ChildControl;

/// The helper of a detached job: its kill guard, its pipes, the pump's state
/// at the frame boundary and the bytes read but not yet decoded.
#[derive(Debug)]
pub struct Parts<S> {
    pub control: ChildControl,
    pub stdin: pipe::Sender,
    pub stdout: pipe::Receiver,
    pub stderr: Option<pipe::Receiver>,
    pub state: S,
    pub tail: Vec<u8>,
}

/// The descriptors a hand-over passes, in this order.
pub struct Fds<'a> {
    pub stdin: BorrowedFd<'a>,
    pub stdout: BorrowedFd<'a>,
    pub stderr: Option<BorrowedFd<'a>>,
}

impl<S> Parts<S> {
    pub fn pid(&self) -> Option<u32> {
        self.control.id()
    }

    pub fn pidfd(&self) -> std::io::Result<OwnedFd> {
        self.control.pidfd()
    }

    pub fn fds(&self) -> Fds<'_> {
        Fds {
            stdin: self.stdin.as_fd(),
            stdout: self.stdout.as_fd(),
            stderr: self.stderr.as_ref().map(AsFd::as_fd),
        }
    }

    /// After the point of no return: this process never writes to the helper
    /// again; its pipe ends close and the helper keeps running.
    pub fn release(self) {
        self.control.release();
    }

    /// Takes over a helper from passed descriptors. Must run inside the
    /// Tokio runtime.
    pub fn adopt(
        pid: u32,
        pidfd: OwnedFd,
        stdin: OwnedFd,
        stdout: OwnedFd,
        stderr: Option<OwnedFd>,
        state: S,
        tail: Vec<u8>,
    ) -> std::io::Result<Self> {
        Ok(Self {
            control: ChildControl::adopted(pid, pidfd)?,
            stdin: pipe::Sender::from_owned_fd(stdin)?,
            stdout: pipe::Receiver::from_owned_fd(stdout)?,
            stderr: stderr.map(pipe::Receiver::from_owned_fd).transpose()?,
            state,
            tail,
        })
    }
}

/// Moves a spawned child's pipes onto the pipe types a detach can hand over.
pub(crate) fn pipes(
    stdin: Option<tokio::process::ChildStdin>,
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
) -> std::io::Result<(
    Option<pipe::Sender>,
    Option<pipe::Receiver>,
    Option<pipe::Receiver>,
)> {
    Ok((
        stdin
            .map(|s| pipe::Sender::from_owned_fd(s.into_owned_fd()?))
            .transpose()?,
        stdout
            .map(|s| pipe::Receiver::from_owned_fd(s.into_owned_fd()?))
            .transpose()?,
        stderr
            .map(|s| pipe::Receiver::from_owned_fd(s.into_owned_fd()?))
            .transpose()?,
    ))
}

/// Logs a helper's stderr line by line until it ends, or until a detach takes
/// the pipe back.
pub(crate) struct StderrLog {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Option<pipe::Receiver>>>,
}

impl StderrLog {
    pub(crate) fn start(stderr: Option<pipe::Receiver>, label: &'static str) -> Self {
        let Some(mut rx) = stderr else {
            return Self {
                stop: None,
                task: None,
            };
        };
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let task = drake_core::TOKIO.spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut line: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            let flush = |line: &mut Vec<u8>| {
                if !line.is_empty() {
                    tracing::warn!("{label}: {}", String::from_utf8_lossy(line));
                    line.clear();
                }
            };
            let mut stoppable = true;
            loop {
                tokio::select! {
                    biased;
                    r = &mut stopped, if stoppable => {
                        if r.is_ok() {
                            flush(&mut line);
                            return Some(rx);
                        }
                        stoppable = false;
                    }
                    r = rx.read(&mut buf) => match r {
                        Ok(0) | Err(_) => {
                            flush(&mut line);
                            return None;
                        }
                        Ok(n) => {
                            for &b in &buf[..n] {
                                if b == b'\n' {
                                    flush(&mut line);
                                } else {
                                    line.push(b);
                                }
                            }
                        }
                    },
                }
            }
        });
        Self {
            stop: Some(stop),
            task: Some(task),
        }
    }

    /// Stops logging and returns the pipe, unless the helper's stderr ended.
    pub(crate) async fn take(mut self) -> Option<pipe::Receiver> {
        let stop = self.stop.take()?;
        let task = self.task.take()?;
        let _ = stop.send(());
        task.await.ok().flatten()
    }
}

/// A path that crosses JSON losslessly: text when it is UTF-8, else its bytes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum WirePath {
    Text(String),
    Bytes(Vec<u8>),
}

impl From<&std::path::Path> for WirePath {
    fn from(p: &std::path::Path) -> Self {
        use std::os::unix::ffi::OsStrExt;
        match p.to_str() {
            Some(text) => WirePath::Text(text.to_owned()),
            None => WirePath::Bytes(p.as_os_str().as_bytes().to_vec()),
        }
    }
}

impl From<WirePath> for PathBuf {
    fn from(p: WirePath) -> Self {
        use std::os::unix::ffi::OsStringExt;
        match p {
            WirePath::Text(text) => PathBuf::from(text),
            WirePath::Bytes(bytes) => PathBuf::from(std::ffi::OsString::from_vec(bytes)),
        }
    }
}

pub(crate) fn duration_ms(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Time left until `at`, in milliseconds; zero once it passed.
pub(crate) fn left_ms(at: tokio::time::Instant) -> u64 {
    duration_ms(at.saturating_duration_since(tokio::time::Instant::now()))
}

pub(crate) fn instant_in(ms: u64) -> tokio::time::Instant {
    tokio::time::Instant::now() + std::time::Duration::from_millis(ms)
}

/// Stand-in helpers for the pumps' detach tests.
#[cfg(test)]
pub(crate) mod fake {
    use super::Parts;
    use std::path::PathBuf;

    pub(crate) struct Helper {
        _dir: crate::scratch::Scratch,
        pub(crate) exe: PathBuf,
        fifo: PathBuf,
    }

    /// A helper that writes `first` to its stdout, then copies what the test
    /// feeds it, then exits 0. It never reads its stdin.
    pub(crate) fn helper(first: &[u8]) -> Helper {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::scratch::Scratch::new("drake-fake-helper");
        let first_path = dir.join("first.bin");
        std::fs::write(&first_path, first).expect("first frames");
        let fifo = dir.join("more");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .expect("fifo");
        let exe = dir.join("helper.sh");
        std::fs::write(
            &exe,
            format!(
                "#!/bin/sh\ncat '{}'\ncat '{}'\nexit 0\n",
                first_path.display(),
                fifo.display()
            ),
        )
        .expect("script");
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Helper {
            _dir: dir,
            exe,
            fifo,
        }
    }

    impl Helper {
        /// Hands `bytes` to the helper, which writes them to its stdout.
        pub(crate) fn feed(&self, bytes: &[u8]) {
            let fifo = self.fifo.clone();
            let bytes = bytes.to_vec();
            std::thread::spawn(move || {
                let _ = std::fs::write(fifo, bytes);
            });
        }
    }

    /// What `draked` does with a hand-over, inside this process: a fresh
    /// pidfd and duplicated pipe ends, adopted; the original is released.
    pub(crate) fn reparent<S>(parts: Parts<S>) -> Parts<S> {
        let pid = parts.pid().expect("a running helper");
        let pidfd = parts.pidfd().expect("pidfd");
        let fds = parts.fds();
        let stdin = fds.stdin.try_clone_to_owned().expect("dup stdin");
        let stdout = fds.stdout.try_clone_to_owned().expect("dup stdout");
        let stderr = fds
            .stderr
            .map(|e| e.try_clone_to_owned().expect("dup stderr"));
        let Parts {
            control,
            state,
            tail,
            ..
        } = parts;
        control.release();
        Parts::adopt(pid, pidfd, stdin, stdout, stderr, state, tail).expect("adopt")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wire_path_keeps_text_and_raw_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let text = PathBuf::from("/a/b c");
        let raw = PathBuf::from(std::ffi::OsStr::from_bytes(b"/a/\xff\xfe"));
        for p in [text, raw] {
            let json = serde_json::to_string(&WirePath::from(p.as_path())).unwrap();
            let back: WirePath = serde_json::from_str(&json).unwrap();
            assert_eq!(PathBuf::from(back), p, "{json}");
        }
    }

    #[test]
    fn a_stopped_stderr_log_returns_its_pipe_and_an_ended_one_does_not() {
        drake_core::TOKIO.block_on(async {
            use tokio::io::AsyncWriteExt;
            let (mut tx, rx) = pipe::pipe().expect("pipe");
            let log = StderrLog::start(Some(rx), "test child");
            tx.write_all(b"one line\npartial").await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let rx = log.take().await.expect("the pipe comes back");
            drop(rx);
            let (tx, rx) = pipe::pipe().expect("pipe");
            let log = StderrLog::start(Some(rx), "test child");
            drop(tx);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(
                log.take().await.is_none(),
                "an ended stderr has nothing to hand on"
            );
        });
    }
}
