//! The one handle a job pump holds on its helper process: a child this
//! process spawned, or a helper adopted from another process through a pidfd.
//!
//! The handle is a kill guard: dropping it kills the helper, unless
//! [`ChildControl::release`] gave it up after a completed hand-over.

use std::os::fd::{AsFd, OwnedFd};

/// How a helper ended.
#[derive(Debug, Clone, Copy)]
pub enum Exit {
    Status(std::process::ExitStatus),
    /// An adopted helper is not this process's child: the kernel reports that
    /// it exited, not how.
    NoStatus,
}

impl Exit {
    /// Without an exit status the helper's terminal event is the only result,
    /// so an exit without a status counts as clean.
    pub fn success(&self) -> bool {
        match self {
            Exit::Status(status) => status.success(),
            Exit::NoStatus => true,
        }
    }
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Exit::Status(status) => status.fmt(f),
            Exit::NoStatus => f.write_str("exited (no status: not this process's child)"),
        }
    }
}

enum Control {
    Spawned(tokio::process::Child),
    Adopted {
        pid: u32,
        pidfd: tokio::io::unix::AsyncFd<OwnedFd>,
        exited: bool,
    },
}

pub struct ChildControl {
    control: Control,
    armed: bool,
}

impl std::fmt::Debug for ChildControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildControl")
            .field("pid", &self.id())
            .field("adopted", &matches!(self.control, Control::Adopted { .. }))
            .field("armed", &self.armed)
            .finish()
    }
}

impl ChildControl {
    /// Takes a child spawned without `kill_on_drop`; this guard kills it instead.
    pub fn spawned(child: tokio::process::Child) -> Self {
        Self {
            control: Control::Spawned(child),
            armed: true,
        }
    }

    /// Adopts the helper `pid` through `pidfd`, which must refer to it. Must
    /// run inside the Tokio runtime.
    pub fn adopted(pid: u32, pidfd: OwnedFd) -> std::io::Result<Self> {
        let pidfd = tokio::io::unix::AsyncFd::with_interest(pidfd, tokio::io::Interest::READABLE)?;
        Ok(Self {
            control: Control::Adopted {
                pid,
                pidfd,
                exited: false,
            },
            armed: true,
        })
    }

    pub fn id(&self) -> Option<u32> {
        match &self.control {
            Control::Spawned(child) => child.id(),
            Control::Adopted { pid, exited, .. } => (!exited).then_some(*pid),
        }
    }

    pub fn is_adopted(&self) -> bool {
        matches!(self.control, Control::Adopted { .. })
    }

    /// Sends SIGKILL. A pidfd signal reaches only the process it refers to,
    /// never a later process with a reused pid.
    pub fn start_kill(&mut self) -> std::io::Result<()> {
        match &mut self.control {
            Control::Spawned(child) => child.start_kill(),
            Control::Adopted { exited: true, .. } => Ok(()),
            Control::Adopted { pidfd, .. } => {
                match rustix::process::pidfd_send_signal(
                    pidfd.get_ref(),
                    rustix::process::Signal::KILL,
                ) {
                    Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
                    Err(e) => Err(e.into()),
                }
            }
        }
    }

    /// Waits for the helper to exit; cancel-safe.
    pub async fn wait(&mut self) -> std::io::Result<Exit> {
        match &mut self.control {
            Control::Spawned(child) => child.wait().await.map(Exit::Status),
            Control::Adopted { exited: true, .. } => Ok(Exit::NoStatus),
            Control::Adopted { pidfd, exited, .. } => {
                // A pidfd turns readable once its process has exited and stays so.
                let mut ready = pidfd.readable().await?;
                ready.retain_ready();
                *exited = true;
                Ok(Exit::NoStatus)
            }
        }
    }

    /// A new pidfd for the helper, for handing it to another process. For a
    /// spawned child it is opened while this process still owns the unreaped
    /// child, so the pid cannot have been reused.
    pub fn pidfd(&self) -> std::io::Result<OwnedFd> {
        match &self.control {
            Control::Spawned(child) => {
                let pid = child
                    .id()
                    .and_then(|pid| i32::try_from(pid).ok())
                    .and_then(rustix::process::Pid::from_raw)
                    .ok_or_else(|| std::io::Error::other("the helper was already reaped"))?;
                Ok(rustix::process::pidfd_open(
                    pid,
                    rustix::process::PidfdFlags::empty(),
                )?)
            }
            Control::Adopted { pidfd, .. } => Ok(pidfd.get_ref().as_fd().try_clone_to_owned()?),
        }
    }

    /// Gives the helper up without killing it: only after a completed hand-over.
    pub fn release(mut self) {
        self.armed = false;
        tracing::debug!(pid = ?self.id(), "helper released without a kill: handed over");
    }
}

impl Drop for ChildControl {
    fn drop(&mut self) {
        if self.armed {
            if let Err(e) = self.start_kill() {
                tracing::debug!(pid = ?self.id(), "kill guard: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn block<F: std::future::Future>(f: F) -> F::Output {
        drake_core::TOKIO.block_on(f)
    }

    fn alive(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
            !s.rsplit(')')
                .next()
                .unwrap_or("")
                .trim_start()
                .starts_with('Z')
        })
    }

    /// A shell that starts `sleep` in the background, prints its pid and
    /// waits: the sleep is a grandchild of this test, never its child.
    fn grandchild() -> (tokio::process::Child, u32) {
        block(async {
            use tokio::io::AsyncBufReadExt;
            let mut sh = tokio::process::Command::new("sh")
                .args(["-c", "sleep 30 & echo $!; wait"])
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("spawn sh");
            let out = sh.stdout.take().expect("stdout");
            let mut line = String::new();
            tokio::io::BufReader::new(out)
                .read_line(&mut line)
                .await
                .expect("pid line");
            (sh, line.trim().parse().expect("a pid"))
        })
    }

    fn open(pid: u32) -> OwnedFd {
        let raw = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
        rustix::process::pidfd_open(raw, rustix::process::PidfdFlags::empty()).unwrap()
    }

    #[test]
    fn an_adopted_grandchild_is_killed_and_its_exit_seen_through_the_pidfd() {
        let (_sh, pid) = grandchild();
        let exit = block(async {
            let mut control = ChildControl::adopted(pid, open(pid)).expect("adopt");
            assert_eq!(control.id(), Some(pid));
            assert!(
                tokio::time::timeout(Duration::from_millis(200), control.wait())
                    .await
                    .is_err(),
                "a running helper must not read as exited"
            );
            control.start_kill().expect("kill");
            let exit = tokio::time::timeout(Duration::from_secs(5), control.wait())
                .await
                .expect("exit seen")
                .expect("wait");
            assert_eq!(control.id(), None, "an exited helper has no pid");
            control
                .start_kill()
                .expect("a kill after the exit is no error");
            control.release();
            exit
        });
        assert!(matches!(exit, Exit::NoStatus));
        assert!(exit.success(), "no status: the terminal event decides");
    }

    #[test]
    fn dropping_an_armed_adopted_guard_kills_and_a_released_one_does_not() {
        let (_sh, pid) = grandchild();
        block(async {
            let control = ChildControl::adopted(pid, open(pid)).expect("adopt");
            control.release();
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(alive(pid), "a released helper must keep running");
        block(async {
            drop(ChildControl::adopted(pid, open(pid)).expect("adopt"));
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while alive(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid), "an armed guard kills on drop");
    }

    #[test]
    fn a_spawned_child_reports_its_status_and_its_guard_kills_on_drop() {
        let status = block(async {
            let child = tokio::process::Command::new("sh")
                .args(["-c", "exit 3"])
                .spawn()
                .expect("spawn");
            let mut control = ChildControl::spawned(child);
            control.wait().await.expect("wait")
        });
        assert!(matches!(status, Exit::Status(s) if s.code() == Some(3)));
        assert!(!status.success());
        let pid = block(async {
            let child = tokio::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .expect("spawn");
            let control = ChildControl::spawned(child);
            let pid = control.id().expect("pid");
            let fd = control.pidfd().expect("pidfd of an unreaped child");
            drop(control);
            let mut adopted = ChildControl::adopted(pid, fd).expect("adopt");
            tokio::time::timeout(Duration::from_secs(5), adopted.wait())
                .await
                .expect("the dropped guard killed it")
                .expect("wait");
            adopted.release();
            pid
        });
        assert!(!alive(pid));
    }
}
