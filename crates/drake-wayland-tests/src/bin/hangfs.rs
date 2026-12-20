//! hangfs: a FUSE passthrough over a backing directory whose writes hang once a
//! file reaches `HANGFS_AFTER_MB` (default 64). Listing, stat, read, unlink and
//! rename keep working, so a file manager can browse it, start a copy into it
//! and watch that copy wedge mid-file: the blocked write on a dead mount that
//! Drake's killable transfer helper exists for.
//!
//! A hung write waits until `<backing>/.release` exists. It does not honour FUSE
//! interrupts on purpose: the writer must be killed. The hung write waits on a
//! thread of its own, so every other request is still answered meanwhile.
//!
//! Run: `HANGFS_AFTER_MB=64 hangfs <backing-dir> <mountpoint> [-f]`. It always
//! stays in the foreground (`-f` is accepted and ignored) and ends when the
//! mount is unmounted (`fusermount3 -u <mountpoint>`).

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use fuser::{
    Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo,
    LockOwner, MountOption, OpenFlags, Owner, RenameFlags, ReplyAttr, ReplyCreate, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, ReplyXattr,
    Request, SecurityContext, SetAttr, TimeOrNow, WriteFlags,
};
use rustix::fs::{OFlags, Timespec, Timestamps, CWD, UTIME_NOW, UTIME_OMIT};

/// What the kernel may cache of an entry or its attributes; libfuse's default.
const TTL: Duration = Duration::from_secs(1);
/// The name a hung write waits for; hidden from listings.
const RELEASE: &str = ".release";

/// Inode numbers and the backing-relative paths they stand for. The root is
/// inode 1 and the empty path. Forgets are ignored: a test mount lives briefly.
struct Inodes {
    paths: HashMap<u64, PathBuf>,
    numbers: HashMap<PathBuf, u64>,
    next: u64,
}

impl Inodes {
    fn number(&mut self, path: &Path) -> u64 {
        if let Some(number) = self.numbers.get(path) {
            return *number;
        }
        let number = self.next;
        self.next += 1;
        self.paths.insert(number, path.to_path_buf());
        self.numbers.insert(path.to_path_buf(), number);
        number
    }

    /// The path loses its number, so a file created there later gets a new one.
    fn detach(&mut self, path: &Path) {
        self.numbers.remove(path);
    }

    /// Moves `from` and everything below it to `to`.
    fn rename(&mut self, from: &Path, to: &Path) {
        self.detach(to);
        let moved: Vec<(PathBuf, u64)> = self
            .numbers
            .iter()
            .filter(|(path, _)| path.starts_with(from))
            .map(|(path, number)| (path.clone(), *number))
            .collect();
        for (old, number) in moved {
            self.numbers.remove(&old);
            // Joining an empty rest would append a trailing slash.
            let new = match old.strip_prefix(from) {
                Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
                _ => to.to_path_buf(),
            };
            self.paths.insert(number, new.clone());
            self.numbers.insert(new, number);
        }
    }
}

struct HangFs {
    backing: PathBuf,
    hang_after: u64,
    inodes: Mutex<Inodes>,
    files: Mutex<HashMap<u64, Arc<File>>>,
    next_handle: AtomicU64,
}

fn errno(error: &io::Error) -> Errno {
    error.raw_os_error().map_or(Errno::EIO, Errno::from_i32)
}

fn rustix_errno(error: rustix::io::Errno) -> Errno {
    Errno::from_i32(error.raw_os_error())
}

fn kind_of(file_type: fs::FileType) -> FileType {
    if file_type.is_dir() {
        FileType::Directory
    } else if file_type.is_symlink() {
        FileType::Symlink
    } else if file_type.is_fifo() {
        FileType::NamedPipe
    } else if file_type.is_socket() {
        FileType::Socket
    } else if file_type.is_char_device() {
        FileType::CharDevice
    } else if file_type.is_block_device() {
        FileType::BlockDevice
    } else {
        FileType::RegularFile
    }
}

fn timestamp(time: Option<TimeOrNow>) -> Timespec {
    match time {
        None => Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        Some(TimeOrNow::Now) => Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_NOW,
        },
        Some(TimeOrNow::SpecificTime(time)) => {
            let since = time
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default();
            Timespec {
                tv_sec: i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
                tv_nsec: since.subsec_nanos().into(),
            }
        }
    }
}

impl HangFs {
    fn relative(&self, ino: INodeNo) -> Result<PathBuf, Errno> {
        self.inodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .paths
            .get(&ino.0)
            .cloned()
            .ok_or(Errno::ENOENT)
    }

    fn child(&self, parent: INodeNo, name: &OsStr) -> Result<PathBuf, Errno> {
        Ok(self.relative(parent)?.join(name))
    }

    fn absolute(&self, relative: &Path) -> PathBuf {
        self.backing.join(relative)
    }

    fn number(&self, relative: &Path) -> u64 {
        self.inodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .number(relative)
    }

    fn file(&self, fh: FileHandle) -> Result<Arc<File>, Errno> {
        self.files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&fh.0)
            .cloned()
            .ok_or(Errno::EBADF)
    }

    fn keep(&self, file: File) -> FileHandle {
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(handle, Arc::new(file));
        FileHandle(handle)
    }

    fn attr_of(metadata: &fs::Metadata, number: u64) -> Result<FileAttr, Errno> {
        let mut attr = FileAttr::try_from(metadata).map_err(|e| errno(&e))?;
        attr.ino = INodeNo(number);
        Ok(attr)
    }

    /// Attributes of a backing path, without following a final symlink.
    fn attr(&self, relative: &Path) -> Result<FileAttr, Errno> {
        let metadata = fs::symlink_metadata(self.absolute(relative)).map_err(|e| errno(&e))?;
        Self::attr_of(&metadata, self.number(relative))
    }

    fn open_backing(&self, relative: &Path, flags: OFlags, mode: u32) -> Result<File, Errno> {
        let mode = rustix::fs::Mode::from_bits_truncate(mode);
        rustix::fs::openat(CWD, self.absolute(relative), flags, mode)
            .map(File::from)
            .map_err(rustix_errno)
    }

    fn setattr_inner(
        &self,
        ino: INodeNo,
        changes: &SetAttr,
        fh: Option<FileHandle>,
    ) -> Result<FileAttr, Errno> {
        let relative = self.relative(ino)?;
        let path = self.absolute(&relative);
        let file = fh.map(|fh| self.file(fh)).transpose()?;
        if let Some(mode) = changes.mode {
            let permissions = fs::Permissions::from_mode(mode.bits().into());
            match &file {
                Some(file) => file.set_permissions(permissions),
                None => fs::set_permissions(&path, permissions),
            }
            .map_err(|e| errno(&e))?;
        }
        if changes.uid.is_some() || changes.gid.is_some() {
            return Err(Errno::ENOSYS);
        }
        if let Some(size) = changes.size {
            match &file {
                Some(file) => file.set_len(size),
                None => fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .and_then(|f| f.set_len(size)),
            }
            .map_err(|e| errno(&e))?;
        }
        if changes.atime.is_some() || changes.mtime.is_some() {
            let times = Timestamps {
                last_access: timestamp(changes.atime),
                last_modification: timestamp(changes.mtime),
            };
            match &file {
                Some(file) => rustix::fs::futimens(file, &times),
                None => {
                    rustix::fs::utimensat(CWD, &path, &times, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                }
            }
            .map_err(rustix_errno)?;
        }
        match &file {
            Some(file) => {
                let metadata = file.metadata().map_err(|e| errno(&e))?;
                Self::attr_of(&metadata, ino.0)
            }
            None => self.attr(&relative),
        }
    }

    /// Blocks until `<backing>/.release` exists, polling once a second.
    fn hang(&self, relative: &Path, offset: u64) {
        let release = self.backing.join(RELEASE);
        eprintln!(
            "hangfs: write to /{} at {} MiB — hanging until {} exists",
            relative.display(),
            offset >> 20,
            release.display()
        );
        while !release.exists() {
            std::thread::sleep(Duration::from_secs(1));
        }
        eprintln!("hangfs: released /{}", relative.display());
    }
}

/// The filesystem shared with the threads that hold hung writes.
struct Shared(Arc<HangFs>);

impl Filesystem for Shared {
    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        match self.0.child(parent, name).and_then(|p| self.0.attr(&p)) {
            Ok(attr) => reply.entry(&TTL, &attr, Generation(0)),
            Err(e) => reply.error(e),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, fh: Option<FileHandle>, reply: ReplyAttr) {
        let attr = match fh {
            Some(fh) => self.0.file(fh).and_then(|file| {
                let metadata = file.metadata().map_err(|e| errno(&e))?;
                HangFs::attr_of(&metadata, ino.0)
            }),
            None => self.0.relative(ino).and_then(|p| self.0.attr(&p)),
        };
        match attr {
            Ok(attr) => reply.attr(&TTL, &attr),
            Err(e) => reply.error(e),
        }
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        changes: SetAttr,
        fh: Option<FileHandle>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        match self.0.setattr_inner(ino, &changes, fh) {
            Ok(attr) => reply.attr(&TTL, &attr),
            Err(e) => reply.error(e),
        }
    }

    fn readlink(&self, _req: &Request, ino: INodeNo, reply: ReplyData) {
        match self
            .0
            .relative(ino)
            .and_then(|p| fs::read_link(self.0.absolute(&p)).map_err(|e| errno(&e)))
        {
            Ok(target) => reply.data(target.as_os_str().as_bytes()),
            Err(e) => reply.error(e),
        }
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: fuser::Mode,
        umask: fuser::Mode,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyEntry,
    ) {
        let made = self.0.child(parent, name).and_then(|relative| {
            fs::DirBuilder::new()
                .mode(u32::from((mode - umask).bits()))
                .create(self.0.absolute(&relative))
                .map_err(|e| errno(&e))?;
            self.0.attr(&relative)
        });
        match made {
            Ok(attr) => reply.entry(&TTL, &attr, Generation(0)),
            Err(e) => reply.error(e),
        }
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let removed = self.0.child(parent, name).and_then(|relative| {
            fs::remove_file(self.0.absolute(&relative)).map_err(|e| errno(&e))?;
            self.0
                .inodes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .detach(&relative);
            Ok(())
        });
        match removed {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let removed = self.0.child(parent, name).and_then(|relative| {
            fs::remove_dir(self.0.absolute(&relative)).map_err(|e| errno(&e))?;
            self.0
                .inodes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .detach(&relative);
            Ok(())
        });
        match removed {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn symlink(
        &self,
        _req: &Request,
        parent: INodeNo,
        link_name: &OsStr,
        target: &Path,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyEntry,
    ) {
        let made = self.0.child(parent, link_name).and_then(|relative| {
            std::os::unix::fs::symlink(target, self.0.absolute(&relative))
                .map_err(|e| errno(&e))?;
            self.0.attr(&relative)
        });
        match made {
            Ok(attr) => reply.entry(&TTL, &attr, Generation(0)),
            Err(e) => reply.error(e),
        }
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        let renamed = self.0.child(parent, name).and_then(|from| {
            let to = self.0.child(newparent, newname)?;
            rustix::fs::renameat_with(
                CWD,
                self.0.absolute(&from),
                CWD,
                self.0.absolute(&to),
                rustix::fs::RenameFlags::from_bits_retain(flags.bits()),
            )
            .map_err(rustix_errno)?;
            self.0
                .inodes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .rename(&from, &to);
            Ok(())
        });
        match renamed {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn link(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _newparent: INodeNo,
        _newname: &OsStr,
        reply: ReplyEntry,
    ) {
        reply.error(Errno::ENOSYS);
    }

    fn open(
        &self,
        _req: &Request,
        ino: INodeNo,
        flags: OpenFlags,
        _kill_suid_gid: bool,
        reply: ReplyOpen,
    ) {
        let flags = OFlags::from_bits_retain(flags.0.cast_unsigned()) - OFlags::NOFOLLOW;
        match self
            .0
            .relative(ino)
            .and_then(|p| self.0.open_backing(&p, flags, 0))
        {
            Ok(file) => reply.opened(self.0.keep(file), FopenFlags::FOPEN_DIRECT_IO),
            Err(e) => reply.error(e),
        }
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: fuser::Mode,
        umask: fuser::Mode,
        flags: OpenFlags,
        _kill_suid_gid: bool,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyCreate,
    ) {
        let created = self.0.child(parent, name).and_then(|relative| {
            let flags = OFlags::from_bits_retain(flags.0.cast_unsigned()) | OFlags::CREATE;
            let file = self
                .0
                .open_backing(&relative, flags, u32::from((mode - umask).bits()))?;
            let attr = self.0.attr(&relative)?;
            Ok((attr, file))
        });
        match created {
            Ok((attr, file)) => reply.created(
                &TTL,
                &attr,
                Generation(0),
                self.0.keep(file),
                FopenFlags::FOPEN_DIRECT_IO,
            ),
            Err(e) => reply.error(e),
        }
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let read = self.0.file(fh).and_then(|file| {
            let mut buffer = vec![0; size as usize];
            let n = file.read_at(&mut buffer, offset).map_err(|e| errno(&e))?;
            buffer.truncate(n);
            Ok(buffer)
        });
        match read {
            Ok(data) => reply.data(&data),
            Err(e) => reply.error(e),
        }
    }

    fn write(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let file = match self.0.file(fh) {
            Ok(file) => file,
            Err(e) => return reply.error(e),
        };
        let write = move |data: &[u8]| match file.write_at(data, offset) {
            Ok(n) => reply.written(u32::try_from(n).unwrap_or(u32::MAX)),
            Err(e) => reply.error(errno(&e)),
        };
        if offset + data.len() as u64 > self.0.hang_after {
            let fs = Arc::clone(&self.0);
            let data = data.to_vec();
            let relative = self.0.relative(ino).unwrap_or_default();
            std::thread::spawn(move || {
                fs.hang(&relative, offset);
                write(&data);
            });
        } else {
            write(data);
        }
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.0
            .files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&fh.0);
        reply.ok();
    }

    fn fsync(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        datasync: bool,
        reply: ReplyEmpty,
    ) {
        let synced = self.0.file(fh).and_then(|file| {
            if datasync {
                file.sync_data()
            } else {
                file.sync_all()
            }
            .map_err(|e| errno(&e))
        });
        match synced {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let relative = match self.0.relative(ino) {
            Ok(relative) => relative,
            Err(e) => return reply.error(e),
        };
        let listing = match fs::read_dir(self.0.absolute(&relative)) {
            Ok(listing) => listing,
            Err(e) => return reply.error(errno(&e)),
        };
        let parent = relative
            .parent()
            .map_or(INodeNo::ROOT.0, |p| self.0.number(p));
        let mut entries: Vec<(u64, FileType, OsString)> = vec![
            (ino.0, FileType::Directory, ".".into()),
            (parent, FileType::Directory, "..".into()),
        ];
        for entry in listing.flatten() {
            let name = entry.file_name();
            if name == RELEASE {
                continue;
            }
            let kind = entry.file_type().map_or(FileType::RegularFile, kind_of);
            entries.push((self.0.number(&relative.join(&name)), kind, name));
        }
        for (index, (number, kind, name)) in entries
            .into_iter()
            .enumerate()
            .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        {
            if reply.add(INodeNo(number), index as u64 + 1, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        match rustix::fs::statvfs(&self.0.backing) {
            Ok(st) => reply.statfs(
                st.f_blocks,
                st.f_bfree,
                st.f_bavail,
                st.f_files,
                st.f_ffree,
                u32::try_from(st.f_bsize).unwrap_or(u32::MAX),
                u32::try_from(st.f_namemax).unwrap_or(u32::MAX),
                u32::try_from(st.f_frsize).unwrap_or(u32::MAX),
            ),
            Err(e) => reply.error(rustix_errno(e)),
        }
    }

    fn getxattr(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _name: &OsStr,
        _size: u32,
        reply: ReplyXattr,
    ) {
        reply.error(Errno::ENOSYS);
    }

    fn listxattr(&self, _req: &Request, _ino: INodeNo, _size: u32, reply: ReplyXattr) {
        reply.error(Errno::ENOSYS);
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os()
        .skip(1)
        .filter(|a| !a.as_bytes().starts_with(b"-"))
        .collect();
    let [backing, mountpoint] = args.as_slice() else {
        eprintln!("usage: hangfs <backing-dir> <mountpoint> [-f]");
        return ExitCode::from(2);
    };
    let backing = match fs::canonicalize(backing) {
        Ok(path) if path.is_dir() => path,
        Ok(path) => {
            eprintln!("{}: not a directory", path.display());
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("{}: {e}", Path::new(backing).display());
            return ExitCode::FAILURE;
        }
    };
    let after_mb: u64 = std::env::var("HANGFS_AFTER_MB")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(64);
    eprintln!(
        "hangfs: {}, writes hang past {after_mb} MiB",
        backing.display()
    );
    let mut paths = HashMap::new();
    let mut numbers = HashMap::new();
    paths.insert(INodeNo::ROOT.0, PathBuf::new());
    numbers.insert(PathBuf::new(), INodeNo::ROOT.0);
    let fs = HangFs {
        backing,
        hang_after: after_mb * 1024 * 1024,
        inodes: Mutex::new(Inodes {
            paths,
            numbers,
            next: INodeNo::ROOT.0 + 1,
        }),
        files: Mutex::new(HashMap::new()),
        next_handle: AtomicU64::new(1),
    };
    let mut config = Config::default();
    config.mount_options = vec![MountOption::FSName("hangfs".into())];
    config.n_threads = Some(4);
    match fuser::mount(Shared(Arc::new(fs)), mountpoint, &config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hangfs: {e}");
            ExitCode::FAILURE
        }
    }
}
