//! Whether another Drake process has a window open, without `draked`.
//!
//! Every process with an open window holds a shared lock on
//! `$XDG_RUNTIME_DIR/drake/windows.lock`; the kernel drops it when the
//! process ends, also by a crash. A window that `drake` opens without a path
//! asks first: an exclusive lock that cannot be taken means another process
//! holds the shared one. Two processes starting in the same instant may both
//! see none; both then restore, which costs a duplicate layout, nothing more.

use std::cell::Cell;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::PathBuf;
use std::sync::Mutex;

/// The shared lock of this process, with the sequence number of the change
/// that set it: a change applies only when it is newer than the last one.
static HELD: Mutex<(u64, Option<File>)> = Mutex::new((0, None));

thread_local! {
    static WINDOWS: Cell<usize> = const { Cell::new(0) };
    static SEQUENCE: Cell<u64> = const { Cell::new(0) };
}

fn lock_path() -> PathBuf {
    crate::core::ipc::sock_path().with_file_name("windows.lock")
}

async fn open_lock() -> std::io::Result<File> {
    open_lock_at(lock_path()).await
}

async fn open_lock_at(path: PathBuf) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        crate::core::ipc::ensure_socket_dir(dir).await?;
    }
    tokio::task::spawn_blocking(move || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Whether another process holds the lock, that is, has a window open.
/// An error counts as no other window, logged: restoring once too often
/// is the harmless side.
pub async fn other_window_open() -> bool {
    other_window_open_at(lock_path()).await
}

async fn other_window_open_at(path: PathBuf) -> bool {
    let file = match open_lock_at(path.clone()).await {
        Ok(file) => file,
        Err(e) => {
            tracing::warn!(path = %path.display(), "presence: cannot open the window lock ({e}); assuming no other window");
            return false;
        }
    };
    let answer = tokio::task::spawn_blocking(move || match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    })
    .await
    .map_err(std::io::Error::other)
    .and_then(|r| r);
    match answer {
        Ok(open) => {
            tracing::debug!(other_window_open = open, "presence: asked the window lock");
            open
        }
        Err(e) => {
            tracing::warn!("presence: cannot test the window lock ({e}); assuming no other window");
            false
        }
    }
}

/// A window of this process opened: the first one takes the shared lock.
pub fn window_opened() {
    let count = WINDOWS.with(|w| {
        let n = w.get().saturating_add(1);
        w.set(n);
        n
    });
    if count == 1 {
        apply(true);
    }
}

/// A window of this process closed: the last one drops the shared lock.
pub fn window_closed() {
    let count = WINDOWS.with(|w| {
        let Some(n) = w.get().checked_sub(1) else {
            tracing::warn!("presence: a window closed that never counted as open");
            return None;
        };
        w.set(n);
        Some(n)
    });
    if count == Some(0) {
        apply(false);
    }
}

fn apply(hold: bool) {
    let seq = SEQUENCE.with(|s| {
        let n = s.get().wrapping_add(1);
        s.set(n);
        n
    });
    tracing::debug!(hold, seq, "presence: window lock change submitted");
    crate::TOKIO.spawn(async move {
        let file = if hold {
            match open_lock().await {
                Ok(file) => Some(file),
                Err(e) => {
                    tracing::warn!("presence: cannot open the window lock ({e}); other launches will not see this window");
                    None
                }
            }
        } else {
            None
        };
        let _ = tokio::task::spawn_blocking(move || {
            let Ok(mut held) = HELD.lock() else {
                tracing::warn!("presence: the window lock state is poisoned; left as it is");
                return;
            };
            if held.0 >= seq {
                tracing::debug!(seq, newer = held.0, "presence: change superseded");
                return;
            }
            held.0 = seq;
            let file = file.and_then(|file| match file.lock_shared() {
                Ok(()) => Some(file),
                Err(e) => {
                    tracing::warn!("presence: cannot take the shared window lock ({e})");
                    None
                }
            });
            tracing::debug!(seq, held = file.is_some(), "presence: window lock applied");
            held.1 = file;
        })
        .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shared lock held through another open of the file (as another
    /// process holds it) counts as another window; once it is dropped, none.
    #[test]
    fn a_held_shared_lock_counts_as_another_window() {
        let dir =
            std::env::temp_dir().join(format!("drake-presence-{}", uuid::Uuid::new_v4().simple()));
        let path = dir.join("drake").join("windows.lock");
        let check = || crate::TOKIO.block_on(other_window_open_at(path.clone()));
        assert!(!check(), "no lock held, no other window");
        let holder = crate::TOKIO
            .block_on(open_lock_at(path.clone()))
            .expect("lock file");
        holder.lock_shared().expect("shared lock");
        assert!(check(), "a shared lock held elsewhere is another window");
        assert!(check(), "asking does not take the lock over");
        drop(holder);
        assert!(!check(), "the dropped lock leaves no window behind");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
