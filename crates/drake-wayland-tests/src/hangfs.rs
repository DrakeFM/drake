//! A private `hangfs` mount, run as its own process so a hung FUSE call never
//! blocks the suite.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::{output_with_timeout, require, wait_until, Binaries, Error, Result, DEFAULT_WAIT};

/// `hangfs` mounted at `<root>/mount` over `<root>/backing`: writes past
/// 64 MiB of a file hang until [`release`](Hangfs::release). Its output goes
/// to `<root>/hangfs.log`.
pub struct Hangfs {
    pub root: PathBuf,
    /// Where the files really are; reading and writing here never hangs.
    pub backing: PathBuf,
    /// The mountpoint.
    pub mount: PathBuf,
    /// The `hangfs` process, e.g. to stop it with SIGSTOP.
    pub process: Child,
    log_offset: u64,
}

/// Whether `path` is a mountpoint, from `/proc/self/mountinfo`: unlike a
/// `stat`, reading it never waits on the filesystem.
pub fn is_mountpoint(path: &Path) -> Result<bool> {
    let wanted = path.to_string_lossy();
    let info = fs::read_to_string("/proc/self/mountinfo")?;
    Ok(info.lines().any(|line| {
        line.split(' ')
            .nth(4)
            .is_some_and(|point| unescape(point) == wanted)
    }))
}

/// Undoes mountinfo's octal escapes (`\040` for a space).
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes
            .get(i + 1..i + 4)
            .filter(|_| bytes[i] == b'\\')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        if let Some(value) = octal {
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Hangfs {
    /// Mounts a new instance under `root`, an existing empty directory, and
    /// waits for the mount.
    pub fn new(root: &Path, binaries: &Binaries) -> Result<Self> {
        Self::with_threshold(root, binaries, None)
    }

    /// As `new`, with writes hanging once a file reaches `after_mb` MiB
    /// (hangfs's `HANGFS_AFTER_MB`, set on its own process only).
    pub fn with_threshold(
        root: &Path,
        binaries: &Binaries,
        after_mb: Option<&str>,
    ) -> Result<Self> {
        Self::with_options(root, binaries, after_mb, false)
    }

    /// As `with_threshold`; with `casefold`, names in the mount are
    /// case-insensitive the way vfat's are (hangfs's `--casefold`).
    pub fn with_options(
        root: &Path,
        binaries: &Binaries,
        after_mb: Option<&str>,
        casefold: bool,
    ) -> Result<Self> {
        let backing = root.join("backing");
        let mount = root.join("mount");
        fs::create_dir(&backing)?;
        fs::create_dir(&mount)?;
        let log = File::create(root.join("hangfs.log"))?;
        let mut command = Command::new(&binaries.hangfs);
        if let Some(after_mb) = after_mb {
            command.env("HANGFS_AFTER_MB", after_mb);
        }
        if casefold {
            command.arg("--casefold");
        }
        let process = command
            .arg(&backing)
            .arg(&mount)
            .arg("-f")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        let mut fs = Hangfs {
            root: root.to_path_buf(),
            backing,
            mount,
            process,
            log_offset: 0,
        };
        let mount = fs.mount.clone();
        if let Err(error) = wait_until("FUSE mount", DEFAULT_WAIT, || is_mountpoint(&mount)) {
            let _ = fs.stop();
            return Err(error);
        }
        Ok(fs)
    }

    /// Lets every hung write finish (they poll once a second).
    pub fn release(&self) {
        let _ = File::create(self.backing.join(".release"));
    }

    /// Makes the next write past the threshold hang again, and marks the log
    /// position [`reached`](Hangfs::reached) reads from.
    pub fn arm(&mut self) -> Result<()> {
        require(self.process.try_wait()?.is_none(), "hangfs exited")?;
        match fs::remove_file(self.backing.join(".release")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        self.log_offset = fs::metadata(self.root.join("hangfs.log"))?.len();
        Ok(())
    }

    /// Waits up to 45 s for a write that really blocks in the filesystem.
    pub fn reached(&self) -> Result<()> {
        let log = self.root.join("hangfs.log");
        wait_until("real blocked FUSE write", Duration::from_secs(45), || {
            let mut file = File::open(&log)?;
            file.seek(SeekFrom::Start(self.log_offset))?;
            let mut text = Vec::new();
            file.read_to_end(&mut text)?;
            Ok(text.windows(13).any(|w| w == b"hanging until"))
        })
    }

    /// Releases, unmounts with `fusermount3 -u` and waits for the process.
    /// A mount that does not go keeps its backing data and fails the step:
    /// it is never detached lazily with users outstanding.
    pub fn stop(&mut self) -> Result<()> {
        self.release();
        let result = output_with_timeout(
            Command::new("fusermount3").arg("-u").arg(&self.mount),
            Duration::from_secs(10),
        )?;
        if !result.status.success() {
            println!(
                "normal unmount failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        if result.status.success() && self.process.try_wait()?.is_none() {
            crate::wait_child(&mut self.process, Duration::from_secs(10))?
                .ok_or_else(|| Error::Timeout("hangfs did not exit after its unmount".into()))?;
        }
        require(
            result.status.success(),
            "FUSE mount remains; backing data retained",
        )
    }
}
