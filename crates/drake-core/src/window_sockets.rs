//! Window sockets a crashed window left behind in the control socket folder.

/// The process id a window socket name `window-<pid>-<token>-<id>.sock`
/// carries; none for any other name.
fn window_socket_pid(name: &std::ffi::OsStr) -> Option<u32> {
    let rest = name
        .to_str()?
        .strip_prefix("window-")?
        .strip_suffix(".sock")?;
    let mut fields = rest.split('-');
    let pid = fields.next()?.parse().ok()?;
    let token = fields.next()?;
    let id = fields.next()?;
    (fields.next().is_none()
        && !token.is_empty()
        && token.bytes().all(|b| b.is_ascii_hexdigit())
        && id.parse::<u32>().is_ok())
    .then_some(pid)
}

/// Removes the window sockets in `dir` that a crashed window left: the name's
/// process no longer exists and the socket refuses connections. A live
/// window's socket fails both tests, and a reused pid keeps a socket rather
/// than risk it. Returns how many went. Blocking: run it off the main loop.
pub fn sweep_orphan(dir: &std::path::Path) -> usize {
    use std::os::unix::fs::FileTypeExt;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Some(pid) = window_socket_pid(&entry.file_name()) else {
            continue;
        };
        if pid == std::process::id() || process_exists(pid) {
            continue;
        }
        let path = entry.path();
        let is_socket = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket());
        if !is_socket {
            continue;
        }
        match std::os::unix::net::UnixStream::connect(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
            _ => continue,
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "removed the socket of a window that is gone");
                removed += 1;
            }
            Err(e) => tracing::warn!(path = %path.display(), "orphaned window socket stays: {e}"),
        }
    }
    removed
}

/// Whether a process `pid` exists (possibly another user's, or a zombie).
fn process_exists(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    !matches!(
        rustix::process::test_kill_process(pid),
        Err(rustix::io::Errno::SRCH)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_window_socket_names_carry_a_pid() {
        let pid = |n: &str| window_socket_pid(std::ffi::OsStr::new(n));
        assert_eq!(pid("window-42-0123abcd-1.sock"), Some(42));
        assert_eq!(pid("daemon.sock"), None);
        assert_eq!(pid("window-42-0123abcd-1.sock.tmp"), None);
        assert_eq!(pid("window-x-0123abcd-1.sock"), None);
        assert_eq!(pid("window-42-not+hex-1.sock"), None);
        assert_eq!(pid("window-42-0123abcd-1-2.sock"), None);
    }

    /// A socket named for a process that is gone and refusing connections is
    /// removed; one whose process lives, one still accepting, and a plain
    /// file with a socket's name stay.
    #[test]
    fn only_orphaned_window_sockets_are_swept() {
        // `sun_path` holds about 100 bytes: a short directory, whatever TMPDIR is.
        let dir = std::path::PathBuf::from(format!(
            "/tmp/drake-sweep-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir(&dir).expect("scratch dir");
        let mut child = std::process::Command::new("true").spawn().expect("spawn");
        let dead = child.id();
        child.wait().expect("reap");
        let orphan = dir.join(format!("window-{dead}-00ff-1.sock"));
        drop(std::os::unix::net::UnixListener::bind(&orphan).expect("bind orphan"));
        let accepting = dir.join(format!("window-{dead}-00ff-2.sock"));
        let _listener = std::os::unix::net::UnixListener::bind(&accepting).expect("bind live");
        let own = dir.join(format!("window-{}-00ff-1.sock", std::process::id()));
        drop(std::os::unix::net::UnixListener::bind(&own).expect("bind own"));
        let plain = dir.join(format!("window-{dead}-00ff-3.sock"));
        std::fs::write(&plain, b"").expect("plain file");
        assert_eq!(sweep_orphan(&dir), 1);
        assert!(!orphan.exists());
        assert!(accepting.exists() && own.exists() && plain.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
