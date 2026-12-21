use rustix::fd::AsFd;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use std::{fs, io, path::Path};

fn context(path: &Path, error: &io::Error) -> io::Error {
    let unsupported = matches!(error.raw_os_error(), Some(22 | 95 | 38));
    io::Error::new(
        if unsupported {
            io::ErrorKind::Unsupported
        } else {
            error.kind()
        },
        format!(
            "durability sync {}: {}{error}",
            path.display(),
            if unsupported {
                "filesystem does not support the required barrier: "
            } else {
                ""
            }
        ),
    )
}

pub(crate) fn sync_dir_fd(fd: impl AsFd, path: &Path) -> io::Result<()> {
    checkpoint(path)?;
    rustix::fs::fsync(fd).map_err(|e| context(path, &io::Error::from(e)))
}

pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| context(path, &io::Error::from(e)))?;
    sync_dir_fd(fd, path)
}

pub(crate) fn sync_file(file: &fs::File, path: &Path) -> io::Result<()> {
    checkpoint(path)?;
    file.sync_all().map_err(|e| context(path, &e))
}

pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    sync_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
}

pub(crate) fn sync_existing_parent(path: &Path) -> io::Result<()> {
    for parent in path.ancestors().skip(1) {
        match fs::symlink_metadata(parent) {
            Ok(meta) if meta.is_dir() => return sync_dir(parent),
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(e) => return Err(context(parent, &e)),
        }
    }
    sync_dir(Path::new("."))
}

pub(crate) fn sync_rename(src: &Path, dst: &Path) -> io::Result<()> {
    // Destination first: make the surviving name durable before forgetting source.
    sync_parent(dst)?;
    if src.parent() != dst.parent() {
        sync_parent(src)?;
    }
    Ok(())
}

pub(crate) fn create_dir_all(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path).map_err(|e| context(path, &e))?;
    for dir in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let fd = match rustix::fs::open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            // Without write permission this process cannot have created an entry
            // in `dir`, in this call or an earlier failed one: nothing of ours
            // needs its barrier.
            Err(rustix::io::Errno::ACCESS)
                if rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_err() =>
            {
                continue
            }
            Err(e) => return Err(context(dir, &io::Error::from(e))),
        };
        sync_dir_fd(fd, dir)?;
    }
    Ok(())
}

pub(crate) fn sync_node(path: &Path) -> io::Result<()> {
    sync_contents(path)?;
    sync_parent(path)
}

pub(crate) fn sync_contents(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| context(path, &e))?;
    if meta.is_dir() {
        let fd = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| context(path, &io::Error::from(e)))?;
        sync_dir_fd(fd, path)?;
    } else if meta.is_file() {
        let fd = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| context(path, &io::Error::from(e)))?;
        checkpoint(path)?;
        rustix::fs::fsync(fd).map_err(|e| context(path, &io::Error::from(e)))?;
    } else if !meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("cannot durably copy special file {}", path.display()),
        ));
    }
    Ok(())
}

pub(crate) fn sync_tree(path: &Path) -> io::Result<()> {
    let mut fs_synced = false;
    sync_tree_at(rustix::fs::CWD, path, path, 0, &mut fs_synced)?;
    sync_parent(path)
}

/// Covers a node this process cannot open or list with one filesystem-wide
/// barrier per tree, at least as strong as the per-file `fsync` it replaces.
/// `parent` is the directory holding `path`, except at the root of the walk,
/// where the root's parent directory is opened so the barrier reaches the
/// filesystem that holds `path`.
fn sync_unreadable(
    parent: impl AsFd,
    path: &Path,
    depth: usize,
    fs_synced: &mut bool,
) -> io::Result<()> {
    if *fs_synced {
        return Ok(());
    }
    checkpoint(path)?;
    let synced = if depth == 0 {
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let fd = rustix::fs::open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| context(dir, &io::Error::from(e)))?;
        rustix::fs::syncfs(fd)
    } else {
        rustix::fs::syncfs(parent)
    };
    synced.map_err(|e| context(path, &io::Error::from(e)))?;
    *fs_synced = true;
    Ok(())
}

fn sync_tree_at(
    parent: impl AsFd,
    name: &Path,
    path: &Path,
    depth: usize,
    fs_synced: &mut bool,
) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    if depth >= 128 {
        return Err(io::Error::other(format!(
            "durability traversal depth exceeded at {}",
            path.display()
        )));
    }
    let st = rustix::fs::statat(parent.as_fd(), name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| context(path, &io::Error::from(e)))?;
    let kind = FileType::from_raw_mode(st.st_mode);
    // Symlinks, FIFOs, sockets and devices hold no data to sync; their entry is
    // covered by the parent's `fsync`.
    if kind != FileType::Directory && kind != FileType::RegularFile {
        return Ok(());
    }
    let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    if kind == FileType::Directory {
        flags |= OFlags::DIRECTORY;
    }
    let fd = match rustix::fs::openat(parent.as_fd(), name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::ACCESS) => return sync_unreadable(parent, path, depth, fs_synced),
        Err(e) => return Err(context(path, &io::Error::from(e))),
    };
    let opened = rustix::fs::fstat(&fd).map_err(|e| context(path, &io::Error::from(e)))?;
    if opened.st_dev != st.st_dev || opened.st_ino != st.st_ino || opened.st_mode != st.st_mode {
        return Err(io::Error::other(format!(
            "entry changed during durability traversal: {}",
            path.display()
        )));
    }
    if kind == FileType::Directory {
        let entries = match rustix::fs::Dir::read_from(&fd) {
            Ok(entries) => entries,
            Err(rustix::io::Errno::ACCESS) => {
                return sync_unreadable(parent, path, depth, fs_synced)
            }
            Err(e) => return Err(context(path, &io::Error::from(e))),
        };
        for entry in entries {
            let entry = entry.map_err(|e| context(path, &io::Error::from(e)))?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let child = path.join(std::ffi::OsStr::from_bytes(name.to_bytes()));
            sync_tree_at(
                &fd,
                Path::new(std::ffi::OsStr::from_bytes(name.to_bytes())),
                &child,
                depth + 1,
                fs_synced,
            )?;
        }
    }
    checkpoint(path)?;
    rustix::fs::fsync(fd).map_err(|e| context(path, &io::Error::from(e)))
}

#[cfg(test)]
thread_local! {
    static PROBE: std::cell::RefCell<Option<Probe>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
struct Probe {
    fail: Option<(std::path::PathBuf, i32, usize)>,
    trace: Vec<TestEvent>,
}
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TestEvent {
    Barrier(std::path::PathBuf),
    Record(Vec<u8>),
}
#[cfg(test)]
pub(crate) fn note_record(tag: &[u8]) {
    PROBE.with(|p| {
        if let Some(p) = p.borrow_mut().as_mut() {
            p.trace.push(TestEvent::Record(tag.to_vec()));
        }
    });
}

// Outside tests this is the no-op seam where the test probe injects barrier failures.
#[cfg_attr(not(test), allow(clippy::unnecessary_wraps, unused_variables))]
fn checkpoint(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    return PROBE.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(p) = p.as_mut() {
            p.trace.push(TestEvent::Barrier(path.to_path_buf()));
            if let Some((fail_path, _, skip)) = p.fail.as_mut() {
                if fail_path == path {
                    if *skip > 0 {
                        *skip -= 1;
                    } else if let Some((_, errno, _)) = p.fail.take() {
                        return Err(context(path, &io::Error::from_raw_os_error(errno)));
                    }
                }
            }
        }
        Ok(())
    });
    #[cfg(not(test))]
    Ok(())
}

#[cfg(test)]
pub(crate) struct TestProbe;
#[cfg(test)]
impl TestProbe {
    pub(crate) fn start(fail: Option<(std::path::PathBuf, i32)>) -> Self {
        PROBE.with(|p| {
            *p.borrow_mut() = Some(Probe {
                fail: fail.map(|(path, errno)| (path, errno, 0)),
                trace: Vec::new(),
            });
        });
        Self
    }
    pub(crate) fn start_after(path: std::path::PathBuf, errno: i32, skip: usize) -> Self {
        PROBE.with(|p| {
            *p.borrow_mut() = Some(Probe {
                fail: Some((path, errno, skip)),
                trace: Vec::new(),
            });
        });
        Self
    }
    // The trace lives in a thread-local; borrowing the probe ties reads to a live probe.
    #[allow(clippy::unused_self)]
    pub(crate) fn trace(&self) -> Vec<TestEvent> {
        PROBE.with(|p| {
            p.borrow()
                .as_ref()
                .map_or_else(Vec::new, |p| p.trace.clone())
        })
    }
}
#[cfg(test)]
impl Drop for TestProbe {
    fn drop(&mut self) {
        PROBE.with(|p| *p.borrow_mut() = None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("drake-durability-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn unreadable_unwritable_ancestor_is_not_a_barrier() {
        use std::os::unix::fs::PermissionsExt;
        if rustix::process::geteuid().is_root() {
            return;
        }
        let f = Fixture::new();
        let a = f.0.join("a");
        fs::create_dir_all(a.join("b")).unwrap();
        fs::set_permissions(&a, fs::Permissions::from_mode(0o111)).unwrap();
        let probe = TestProbe::start(None);
        let result = create_dir_all(&a.join("b/c"));
        let trace = probe.trace();
        drop(probe);
        fs::set_permissions(&a, fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
        assert!(
            trace.contains(&TestEvent::Barrier(a.join("b/c"))),
            "{trace:?}"
        );
        assert!(
            trace.contains(&TestEvent::Barrier(a.join("b"))),
            "{trace:?}"
        );
    }

    #[test]
    fn tree_barrier_accepts_fifos_and_unreadable_files() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        let tree = f.0.join("tree");
        fs::create_dir(&tree).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            tree.join("pipe"),
            FileType::Fifo,
            Mode::from_bits_truncate(0o600),
            0,
        )
        .unwrap();
        fs::write(tree.join("plain"), b"x").unwrap();
        sync_tree(&tree).unwrap();
        if !rustix::process::geteuid().is_root() {
            let locked = tree.join("locked");
            fs::write(&locked, b"secret").unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            let sealed = tree.join("sealed");
            fs::create_dir(&sealed).unwrap();
            fs::write(sealed.join("inner"), b"y").unwrap();
            fs::set_permissions(&sealed, fs::Permissions::from_mode(0o000)).unwrap();
            let result = sync_tree(&tree);
            fs::set_permissions(&sealed, fs::Permissions::from_mode(0o700)).unwrap();
            result.unwrap();
        }
    }

    #[test]
    fn ancestor_barriers_repeat_after_failed_initialization() {
        let f = Fixture::new();
        let path = f.0.join("a/b");
        let probe = TestProbe::start(Some((f.0.join("a"), 5)));
        assert!(create_dir_all(&path).is_err());
        drop(probe);
        let probe = TestProbe::start(None);
        create_dir_all(&path).unwrap();
        assert!(probe.trace().starts_with(&[
            TestEvent::Barrier(path),
            TestEvent::Barrier(f.0.join("a")),
            TestEvent::Barrier(f.0.clone())
        ]));
    }

    #[test]
    fn unsupported_and_io_failure_are_distinct_actionable_errors() {
        let f = Fixture::new();
        for errno in [95, 5] {
            let _probe = TestProbe::start(Some((f.0.clone(), errno)));
            let error = sync_dir(&f.0).unwrap_err();
            if errno == 95 {
                assert_eq!(error.kind(), io::ErrorKind::Unsupported);
            } else {
                assert_ne!(error.kind(), io::ErrorKind::Unsupported);
            }
            assert!(error.to_string().contains(&f.0.display().to_string()));
        }
    }

    #[test]
    fn tree_barriers_do_not_follow_links_and_preserve_raw_names() {
        use std::os::unix::ffi::OsStringExt;
        let f = Fixture::new();
        let outside = f.0.join("outside");
        fs::write(&outside, b"untouched").unwrap();
        let tree = f.0.join("tree");
        fs::create_dir(&tree).unwrap();
        let file = tree.join(std::ffi::OsString::from_vec(b"raw-\xff".to_vec()));
        fs::write(&file, b"raw").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("link")).unwrap();
        let probe = TestProbe::start(None);
        sync_tree(&tree).unwrap();
        assert!(probe.trace().contains(&TestEvent::Barrier(file)));
        assert!(!probe.trace().contains(&TestEvent::Barrier(outside.clone())));
        assert_eq!(fs::read(outside).unwrap(), b"untouched");
    }

    #[test]
    fn rename_syncs_destination_then_source_parent() {
        let f = Fixture::new();
        fs::create_dir(f.0.join("a")).unwrap();
        fs::create_dir(f.0.join("b")).unwrap();
        let probe = TestProbe::start(None);
        sync_rename(&f.0.join("a/x"), &f.0.join("b/x")).unwrap();
        assert_eq!(
            probe.trace(),
            vec![
                TestEvent::Barrier(f.0.join("b")),
                TestEvent::Barrier(f.0.join("a"))
            ]
        );
    }
}
