use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use drake_core::effect::DType;

const FLUSH_EVERY: usize = crate::tuning::listing::WALK_FLUSH_EVERY;
const MAX_PATH_BYTES: usize = 64 * 1024;
const MAX_REASON_BYTES: usize = 1024;
const MAX_RECORD_BYTES: usize = MAX_PATH_BYTES + MAX_REASON_BYTES + 128;
const QUEUE_ENTRY_OVERHEAD: usize = std::mem::size_of::<(PathBuf, u64)>();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueueLimits {
    pub max_dirs: usize,
    pub max_bytes: usize,
}

impl QueueLimits {
    pub(crate) fn tuned() -> Self {
        Self {
            max_dirs: crate::tuning::listing::WALK_QUEUE_DIRS,
            max_bytes: crate::tuning::listing::WALK_QUEUE_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkEntry {
    pub rel: PathBuf,
    pub size: u64,
    pub mtime: i64,
    pub dtype: DType,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unreadable {
    pub dirs: u64,
    pub entries: u64,
    pub first: Option<(PathBuf, String)>,
}

impl Unreadable {
    pub fn total(&self) -> u64 {
        self.dirs.saturating_add(self.entries)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalkEnd {
    Complete,
    Partial(Unreadable),
    Capped(CapCause),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapCause {
    Rows,
    Queue(String),
}

fn dtype_token(t: DType) -> u8 {
    match t {
        DType::File => b'f',
        DType::Dir => b'd',
        DType::Symlink => b'l',
        DType::Unknown => b'?',
    }
}

fn dtype_from_byte(b: u8) -> Option<DType> {
    match b {
        b'f' => Some(DType::File),
        b'd' => Some(DType::Dir),
        b'l' => Some(DType::Symlink),
        b'?' => Some(DType::Unknown),
        _ => None,
    }
}

fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.as_bytes().first() == Some(&b'.')
}

fn bounded_reason(text: &str) -> String {
    let text = text.replace('\0', " ");
    let mut end = text.len().min(MAX_REASON_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

enum WalkError {
    Output,
    Fatal(String),
}

impl From<std::io::Error> for WalkError {
    fn from(_: std::io::Error) -> Self {
        WalkError::Output
    }
}

#[derive(Default)]
struct Tally(Unreadable);

impl Tally {
    fn note(&mut self, dir: bool, rel: &Path, e: &std::io::Error) -> Result<(), WalkError> {
        let n = if dir {
            &mut self.0.dirs
        } else {
            &mut self.0.entries
        };
        *n = n
            .checked_add(1)
            .ok_or_else(|| WalkError::Fatal("too many unreadable items to count".into()))?;
        if self.0.first.is_none() {
            self.0.first = Some((rel.to_path_buf(), bounded_reason(&e.to_string())));
        }
        Ok(())
    }
}

struct QueueBudget {
    dirs: usize,
    bytes: usize,
    limits: QueueLimits,
}

impl QueueBudget {
    fn new(limits: QueueLimits) -> Self {
        Self {
            dirs: 0,
            bytes: 0,
            limits,
        }
    }

    fn cost(rel: &Path) -> Option<usize> {
        rel.as_os_str()
            .as_bytes()
            .len()
            .checked_add(QUEUE_ENTRY_OVERHEAD)
    }

    fn charge(&mut self, rel: &Path) -> Result<(), String> {
        let dirs = self
            .dirs
            .checked_add(1)
            .filter(|&d| d <= self.limits.max_dirs);
        let Some(dirs) = dirs else {
            return Err(format!(
                "more than {} folders waiting to be listed",
                self.limits.max_dirs
            ));
        };
        let bytes = Self::cost(rel)
            .and_then(|c| self.bytes.checked_add(c))
            .filter(|&b| b <= self.limits.max_bytes);
        let Some(bytes) = bytes else {
            return Err(format!(
                "more than {} bytes of folders waiting to be listed",
                self.limits.max_bytes
            ));
        };
        self.dirs = dirs;
        self.bytes = bytes;
        Ok(())
    }

    fn release(&mut self, rel: &Path) -> Result<(), WalkError> {
        let broken = || WalkError::Fatal("the walk queue's account is inconsistent".into());
        let cost = Self::cost(rel).ok_or_else(broken)?;
        self.dirs = self.dirs.checked_sub(1).ok_or_else(broken)?;
        self.bytes = self.bytes.checked_sub(cost).ok_or_else(broken)?;
        Ok(())
    }
}

pub(crate) trait FsGate {
    fn enter(&mut self, rel: &Path, dev: u64, ino: u64, region: u64) -> Option<u64>;
}

impl<F: FnMut(&Path, u64, u64, u64) -> Option<u64>> FsGate for F {
    fn enter(&mut self, rel: &Path, dev: u64, ino: u64, region: u64) -> Option<u64> {
        self(rel, dev, ino, region)
    }
}

#[cfg(test)]
fn strict(_rel: &Path, dev: u64, _ino: u64, region: u64) -> Option<u64> {
    (dev == region).then_some(region)
}

const PSEUDO_FILESYSTEMS: &[&str] = &[
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "cgroup",
    "cgroup2",
    "securityfs",
    "debugfs",
    "tracefs",
    "pstore",
    "bpf",
    "configfs",
    "fusectl",
    "mqueue",
    "hugetlbfs",
    "binfmt_misc",
    "efivarfs",
    "nsfs",
];
const MOUNTINFO_MAX_BYTES: u64 = 4 << 20;
const MOUNTINFO_MAX_LINES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mount {
    pub sb: (u32, u32),
    pub root: PathBuf,
    pub fstype: String,
}

#[derive(Debug, Default)]
pub(crate) struct MountTable {
    points: std::collections::HashMap<PathBuf, Mount>,
    pub skipped: usize,
}

impl MountTable {
    pub(crate) fn parse(text: &[u8]) -> Option<Self> {
        let mut table = Self::default();
        let mut lines = 0usize;
        for line in text.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            lines += 1;
            if lines > MOUNTINFO_MAX_LINES {
                return None;
            }
            match parse_mount_line(line) {
                Some((point, mount)) => {
                    table.points.insert(point, mount);
                }
                None => table.skipped += 1,
            }
        }
        Some(table)
    }

    fn read() -> Option<Self> {
        use std::io::Read;
        let file = std::fs::File::open("/proc/self/mountinfo").ok()?;
        let mut text = Vec::new();
        file.take(MOUNTINFO_MAX_BYTES + 1)
            .read_to_end(&mut text)
            .ok()?;
        if text.len() as u64 > MOUNTINFO_MAX_BYTES {
            return None;
        }
        Self::parse(&text)
    }

    fn at(&self, abs: &Path) -> Option<&Mount> {
        self.points.get(abs)
    }

    fn point_and_mount_of<'a>(&self, abs: &'a Path) -> Option<(&'a Path, &Mount)> {
        abs.ancestors()
            .find_map(|a| self.points.get(a).map(|m| (a, m)))
    }
}

fn parse_mount_line(line: &[u8]) -> Option<(PathBuf, Mount)> {
    let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
    let sep = fields.iter().position(|f| *f == b"-")?;
    if sep < 6 {
        return None;
    }
    let (major, minor) = std::str::from_utf8(fields.get(2)?).ok()?.split_once(':')?;
    let sb = (major.parse().ok()?, minor.parse().ok()?);
    let root = unescape_octal(fields.get(3)?)?;
    let point = unescape_octal(fields.get(4)?)?;
    if point.first() != Some(&b'/') || root.first() != Some(&b'/') {
        return None;
    }
    let fstype = std::str::from_utf8(fields.get(sep + 1)?).ok()?.to_string();
    let root = PathBuf::from(std::ffi::OsString::from_vec(root));
    Some((
        PathBuf::from(std::ffi::OsString::from_vec(point)),
        Mount { sb, root, fstype },
    ))
}

fn unescape_octal(field: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while let Some(&b) = field.get(i) {
        if b == b'\\' {
            let digits = field.get(i + 1..i + 4)?;
            if !digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                return None;
            }
            let value = digits.iter().fold(0u32, |v, d| v * 8 + u32::from(d - b'0'));
            out.push(u8::try_from(value).ok()?);
            i += 4;
        } else {
            out.push(b);
            i += 1;
        }
    }
    Some(out)
}

type FsFolder = ((u32, u32), PathBuf);

pub(crate) struct MountGate {
    canonical: Option<PathBuf>,
    table: Option<MountTable>,
    root_folder: Option<FsFolder>,
    entered: Vec<FsFolder>,
}

impl MountGate {
    pub(crate) fn new(root: &Path) -> Self {
        Self::from_parts(std::fs::canonicalize(root).ok(), MountTable::read())
    }

    fn from_parts(canonical: Option<PathBuf>, table: Option<MountTable>) -> Self {
        let root_folder = match (&canonical, &table) {
            (Some(c), Some(t)) => t.point_and_mount_of(c).map(|(point, m)| {
                let below = c.strip_prefix(point).unwrap_or(Path::new(""));
                (m.sb, m.root.join(below))
            }),
            _ => None,
        };
        let entered = root_folder.iter().cloned().collect();
        Self {
            canonical,
            table,
            root_folder,
            entered,
        }
    }

    #[cfg(test)]
    fn synthetic(canonical: &Path, table: MountTable) -> Self {
        Self::from_parts(Some(canonical.to_path_buf()), Some(table))
    }
}

impl FsGate for MountGate {
    fn enter(&mut self, rel: &Path, dev: u64, _ino: u64, region: u64) -> Option<u64> {
        if let (Some(canonical), Some(table)) = (&self.canonical, &self.table) {
            if let Some(mount) = table.at(&canonical.join(rel)) {
                // A mount point: checked against its mount, whatever its
                // device — the region's or another.
                if PSEUDO_FILESYSTEMS.contains(&mount.fstype.as_str()) {
                    return None;
                }
                let shows = (mount.sb, mount.root.clone());
                let loops = self
                    .root_folder
                    .as_ref()
                    .is_some_and(|(sb, path)| *sb == shows.0 && path.starts_with(&shows.1));
                let walked = self
                    .entered
                    .iter()
                    .any(|(sb, path)| *sb == shows.0 && shows.1.starts_with(path));
                if loops || walked {
                    return None;
                }
                self.entered.push(shows);
                return Some(dev);
            }
        }
        (dev == region).then_some(region)
    }
}

struct Records<'a, W: Write> {
    out: &'a mut W,
    written: usize,
}

impl<W: Write> Records<'_, W> {
    fn write(&mut self, rel: &Path, size: u64, mtime: i64, dtype: DType) -> std::io::Result<()> {
        self.out.write_all(rel.as_os_str().as_bytes())?;
        write!(self.out, "\0{size}\0{mtime}\0")?;
        self.out.write_all(&[dtype_token(dtype), 0])?;
        self.written = self.written.wrapping_add(1);
        if self.written.is_multiple_of(FLUSH_EVERY) {
            self.out.flush()?;
        }
        Ok(())
    }
}

fn walk_into(
    root: &Path,
    hidden: bool,
    limits: QueueLimits,
    out: &mut impl Write,
) -> Result<(), WalkError> {
    let fatal = |e: std::io::Error| WalkError::Fatal(bounded_reason(&e.to_string()));
    root_metadata(root).map_err(fatal)?;
    let mut gate = MountGate::new(root);
    walk_with(root, hidden, limits, &mut gate, out)
}

fn walk_with(
    root: &Path,
    hidden: bool,
    limits: QueueLimits,
    gate: &mut dyn FsGate,
    out: &mut impl Write,
) -> Result<(), WalkError> {
    let fatal = |e: std::io::Error| WalkError::Fatal(bounded_reason(&e.to_string()));
    let root_dev = root_metadata(root).map_err(fatal)?.dev();
    let mut tally = Tally::default();
    let mut budget = QueueBudget::new(limits);
    let mut pending: std::collections::VecDeque<(PathBuf, u64)> = std::collections::VecDeque::new();
    let mut records = Records { out, written: 0 };
    let start = PathBuf::new();
    if let Err(why) = budget.charge(&start) {
        return write_capped(records.out, &why);
    }
    pending.push_back((start, root_dev));
    while let Some((rel_dir, region)) = pending.pop_front() {
        budget.release(&rel_dir)?;
        let rd = match std::fs::read_dir(root.join(&rel_dir)) {
            Ok(rd) => rd,
            Err(e) if rel_dir.as_os_str().is_empty() => return Err(fatal(e)),
            Err(e) => {
                tally.note(true, &rel_dir, &e)?;
                continue;
            }
        };
        for entry in rd {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    tally.note(false, &rel_dir, &e)?;
                    continue;
                }
            };
            let name = entry.file_name();
            if !hidden && is_hidden(&name) {
                continue;
            }
            let rel = rel_dir.join(&name);
            let ft = match entry.file_type() {
                Ok(ft) => ft,
                Err(e) => {
                    tally.note(false, &rel, &e)?;
                    continue;
                }
            };
            if ft.is_dir() {
                let m = match entry.metadata() {
                    Ok(m) => m,
                    Err(e) => {
                        tally.note(false, &rel, &e)?;
                        continue;
                    }
                };
                records.write(&rel, 0, m.mtime(), DType::Dir)?;
                if let Some(region) = gate.enter(&rel, m.dev(), m.ino(), region) {
                    if let Err(why) = budget.charge(&rel) {
                        return write_capped(records.out, &why);
                    }
                    pending.push_back((rel, region));
                }
                continue;
            }
            let (size, mtime): (u64, i64) = match entry.metadata() {
                Ok(m) => (m.len(), m.mtime()),
                Err(_) => (0, 0),
            };
            let dtype = if ft.is_symlink() {
                DType::Symlink
            } else if ft.is_file() {
                DType::File
            } else {
                DType::Unknown
            };
            records.write(&rel, size, mtime, dtype)?;
        }
    }
    write_end(records.out, &tally.0)?;
    records.out.flush()?;
    Ok(())
}

fn root_metadata(root: &Path) -> std::io::Result<std::fs::Metadata> {
    std::fs::metadata(root)
}

fn write_capped(out: &mut impl Write, reason: &str) -> Result<(), WalkError> {
    out.write_all(b"\x000\x000\x00C\x00\x00")?;
    out.write_all(bounded_reason(reason).as_bytes())?;
    out.write_all(b"\x00")?;
    out.flush()?;
    Ok(())
}

fn write_end(out: &mut impl Write, u: &Unreadable) -> std::io::Result<()> {
    write!(out, "\0{}\0{}\0E\0", u.dirs, u.entries)?;
    if let Some((first, reason)) = &u.first {
        out.write_all(first.as_os_str().as_bytes())?;
        out.write_all(b"\0")?;
        out.write_all(reason.as_bytes())?;
    } else {
        out.write_all(b"\0")?;
    }
    out.write_all(b"\0")
}

fn write_fatal(out: &mut impl Write, reason: &str) -> std::io::Result<()> {
    write!(out, "\00\00\0F\0\0{reason}\0")
}

pub fn run_walk_dir(root: &Path, hidden: bool) -> i32 {
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    match walk_into(root, hidden, QueueLimits::tuned(), &mut out) {
        Ok(()) => 0,
        Err(WalkError::Fatal(reason)) => {
            let _ = write_fatal(&mut out, &reason).and_then(|()| out.flush());
            2
        }
        Err(WalkError::Output) => 1,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EndRecord {
    Finished(Unreadable),
    Capped(String),
    Fatal(String),
}

#[derive(Default)]
struct RecordParser {
    buf: Vec<u8>,
    end: Option<EndRecord>,
}

fn unsigned(field: &[u8], what: &str) -> Result<u64, String> {
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
        return Err(format!("invalid {what} in the walk stream"));
    }
    std::str::from_utf8(field)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("{what} out of range in the walk stream"))
}

fn signed(field: &[u8], what: &str) -> Result<i64, String> {
    let digits = field.strip_prefix(b"-").unwrap_or(field);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err(format!("invalid {what} in the walk stream"));
    }
    std::str::from_utf8(field)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("{what} out of range in the walk stream"))
}

fn relative(field: &[u8], allow_empty: bool) -> Result<PathBuf, String> {
    if field.is_empty() {
        return if allow_empty {
            Ok(PathBuf::new())
        } else {
            Err("empty path in the walk stream".into())
        };
    }
    if field.len() > MAX_PATH_BYTES {
        return Err("path too long in the walk stream".into());
    }
    if field
        .split(|&b| b == b'/')
        .any(|c| c.is_empty() || c == b"." || c == b"..")
    {
        return Err("path in the walk stream is not a plain relative path".into());
    }
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(field)))
}

fn reason(field: &[u8]) -> Result<String, String> {
    if field.len() > MAX_REASON_BYTES {
        return Err("reason too long in the walk stream".into());
    }
    std::str::from_utf8(field)
        .map(str::to_string)
        .map_err(|_| "reason in the walk stream is not UTF-8".into())
}

fn fields(buf: &[u8], n: usize) -> Option<(Vec<&[u8]>, usize)> {
    let mut out = Vec::with_capacity(n);
    let mut pos = 0;
    for _ in 0..n {
        let len = buf[pos..].iter().position(|&b| b == 0)?;
        out.push(&buf[pos..pos + len]);
        pos += len + 1;
    }
    Some((out, pos))
}

fn end_record(f: &[&[u8]]) -> Result<EndRecord, String> {
    match f[3] {
        b"E" => {
            let dirs = unsigned(f[1], "unreadable folder count")?;
            let entries = unsigned(f[2], "unreadable entry count")?;
            let first = relative(f[4], true)?;
            let why = reason(f[5])?;
            let first = match (dirs == 0 && entries == 0, why.is_empty()) {
                (true, true) if first.as_os_str().is_empty() => None,
                (false, false) => Some((first, why)),
                _ => return Err("inconsistent end record in the walk stream".into()),
            };
            Ok(EndRecord::Finished(Unreadable {
                dirs,
                entries,
                first,
            }))
        }
        kind @ (b"F" | b"C") => {
            let why = reason(f[5])?;
            if f[1] != b"0" || f[2] != b"0" || !f[4].is_empty() || why.is_empty() {
                return Err("inconsistent end record in the walk stream".into());
            }
            Ok(if kind == b"F" {
                EndRecord::Fatal(why)
            } else {
                EndRecord::Capped(why)
            })
        }
        _ => Err("unknown end record in the walk stream".into()),
    }
}

impl RecordParser {
    fn feed(&mut self, chunk: &[u8], out: &mut Vec<WalkEntry>) -> Result<(), String> {
        self.buf.extend_from_slice(chunk);
        let mut start = 0;
        let result = loop {
            let rest = &self.buf[start..];
            if rest.is_empty() {
                break Ok(());
            }
            if self.end.is_some() {
                break Err("data after the end record of the walk stream".into());
            }
            let is_end = rest[0] == 0;
            let Some((f, used)) = fields(rest, if is_end { 6 } else { 4 }) else {
                if rest.len() > MAX_RECORD_BYTES {
                    break Err("record too long in the walk stream".into());
                }
                break Ok(());
            };
            if used > MAX_RECORD_BYTES {
                break Err("record too long in the walk stream".into());
            }
            if is_end {
                match end_record(&f) {
                    Ok(end) => self.end = Some(end),
                    Err(e) => break Err(e),
                }
            } else {
                let entry = (|| {
                    let dtype = match f[3] {
                        [b] => dtype_from_byte(*b),
                        _ => None,
                    }
                    .ok_or("invalid type in the walk stream")?;
                    let size = unsigned(f[1], "size")?;
                    if dtype == DType::Dir && size != 0 {
                        return Err("a folder with a size in the walk stream".into());
                    }
                    Ok::<_, String>(WalkEntry {
                        rel: relative(f[0], false)?,
                        size,
                        mtime: signed(f[2], "modification time")?,
                        dtype,
                    })
                })();
                match entry {
                    Ok(entry) => out.push(entry),
                    Err(e) => break Err(e),
                }
            }
            start += used;
        };
        self.buf.drain(..start);
        result
    }

    fn finish(&self) -> Result<EndRecord, String> {
        if !self.buf.is_empty() {
            return Err("the walk stream ended inside a record".into());
        }
        self.end
            .clone()
            .ok_or_else(|| "the walk stream ended without its end record".into())
    }
}

const BATCH_INTERVAL: std::time::Duration = crate::tuning::listing::WALK_BATCH_INTERVAL;
const BATCH_MAX: usize = crate::tuning::listing::WALK_BATCH_MAX;

pub async fn walk_via_helper(
    root: &Path,
    hidden: bool,
    cap: usize,
    tx: async_channel::Sender<Vec<WalkEntry>>,
) -> WalkEnd {
    let mut command = tokio::process::Command::new(crate::headless::headless_exe());
    command
        .arg("--walk-dir")
        .arg(if hidden { "all" } else { "visible" })
        .arg(root);
    walk_child(command, root, cap, tx).await
}

fn failed(why: String) -> WalkEnd {
    tracing::warn!(reason = %why, "walk: failed");
    WalkEnd::Failed(why)
}

async fn walk_child(
    mut command: tokio::process::Command,
    root: &Path,
    cap: usize,
    tx: async_channel::Sender<Vec<WalkEntry>>,
) -> WalkEnd {
    use tokio::io::AsyncReadExt;

    let spawned = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => return failed(format!("cannot start the walk helper: {e}")),
    };
    let Some(mut stdout) = child.stdout.take() else {
        return failed("the walk helper has no output pipe".into());
    };

    let mut parser = RecordParser::default();
    let mut batch: Vec<WalkEntry> = Vec::new();
    let mut sent = 0usize;
    #[cfg(feature = "test-hooks")]
    let mut gated = false;
    let mut last_send = std::time::Instant::now();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let wait = BATCH_INTERVAL.saturating_sub(last_send.elapsed());
        let read = if batch.is_empty() {
            Some(stdout.read(&mut chunk).await)
        } else {
            tokio::time::timeout(wait, stdout.read(&mut chunk))
                .await
                .ok()
        };
        let eof = match read {
            Some(Ok(0)) => true,
            Some(Ok(n)) => {
                if let Err(why) = parser.feed(&chunk[..n], &mut batch) {
                    return failed(why);
                }
                false
            }
            Some(Err(e)) => return failed(format!("reading the walk failed: {e}")),
            None => false,
        };
        let Some(total) = sent.checked_add(batch.len()) else {
            return failed("too many records to count in the walk".into());
        };
        // Exactly `cap` rows followed by a valid end record is a complete walk;
        // only a row beyond the cap proves there is more.
        let capped = total > cap;
        if capped {
            batch.truncate(cap.saturating_sub(sent));
        }
        if !batch.is_empty()
            && (eof || capped || batch.len() >= BATCH_MAX || last_send.elapsed() >= BATCH_INTERVAL)
        {
            sent += batch.len();
            if tx.send(std::mem::take(&mut batch)).await.is_err() {
                return failed("the flat view stopped taking records".into());
            }
            last_send = std::time::Instant::now();
        }
        if capped {
            return WalkEnd::Capped(CapCause::Rows);
        }
        if eof {
            let status = match child.wait().await {
                Ok(status) => status,
                Err(e) => return failed(format!("waiting for the walk helper failed: {e}")),
            };
            return match parser.finish() {
                Err(why) => failed(format!("{why} (helper {status})")),
                Ok(EndRecord::Fatal(why)) => {
                    failed(format!("cannot read {}: {why}", root.display()))
                }
                Ok(_) if !status.success() => {
                    failed(format!("the walk helper ended with {status}"))
                }
                Ok(EndRecord::Capped(why)) => {
                    tracing::info!(reason = %why, "walk: capped by its queue");
                    WalkEnd::Capped(CapCause::Queue(why))
                }
                Ok(EndRecord::Finished(u)) if u.total() == 0 => WalkEnd::Complete,
                Ok(EndRecord::Finished(u)) => {
                    tracing::info!(dirs = u.dirs, entries = u.entries, first = ?u.first, "walk: partial");
                    WalkEnd::Partial(u)
                }
            };
        }
        #[cfg(feature = "test-hooks")]
        if sent > 0 && !gated {
            gated = true;
            if let Err(e) = crate::ops::wayland_test::walk().await {
                return failed(format!("walk test gate: {e}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNBOUNDED: QueueLimits = QueueLimits {
        max_dirs: usize::MAX,
        max_bytes: usize::MAX,
    };

    fn stream(root: &Path, hidden: bool) -> Vec<u8> {
        stream_with(root, hidden, UNBOUNDED, &mut strict)
    }

    fn stream_with(
        root: &Path,
        hidden: bool,
        limits: QueueLimits,
        same: &mut dyn FsGate,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        walk_with(root, hidden, limits, same, &mut out)
            .ok()
            .expect("walk succeeded");
        out
    }

    fn parse_unsorted(bytes: &[u8]) -> (Vec<WalkEntry>, EndRecord) {
        let mut parser = RecordParser::default();
        let mut entries = Vec::new();
        parser.feed(bytes, &mut entries).unwrap();
        (entries, parser.finish().unwrap())
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "drake-walk-{name}-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn parse(bytes: &[u8]) -> Result<(Vec<WalkEntry>, EndRecord), String> {
        let mut parser = RecordParser::default();
        let mut entries = Vec::new();
        parser.feed(bytes, &mut entries)?;
        let end = parser.finish()?;
        entries.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok((entries, end))
    }

    fn walk(root: &Path, hidden: bool) -> Vec<WalkEntry> {
        let (entries, end) = parse(&stream(root, hidden)).unwrap();
        assert_eq!(end, EndRecord::Finished(Unreadable::default()));
        entries
    }

    fn rels(entries: &[WalkEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| e.rel.to_string_lossy().into_owned())
            .collect()
    }

    fn tree() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "drake-walk-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join("top.txt"), b"12345").unwrap();
        std::fs::write(root.join("a/one.txt"), b"").unwrap();
        std::fs::write(root.join("a/b/two.txt"), b"").unwrap();
        std::fs::write(root.join(".dot"), b"").unwrap();
        std::fs::write(root.join(".hidden/inside.txt"), b"").unwrap();
        std::os::unix::fs::symlink("..", root.join("a/loop")).unwrap();
        root
    }

    fn rand_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    fn running_as_root() -> bool {
        std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
    }

    #[test]
    fn files_and_folders_are_listed() {
        let root = tree();
        let entries = walk(&root, false);
        assert_eq!(
            rels(&entries),
            ["a", "a/b", "a/b/two.txt", "a/loop", "a/one.txt", "top.txt"]
        );
        let top = entries
            .iter()
            .find(|e| e.rel == Path::new("top.txt"))
            .unwrap();
        assert_eq!(top.size, 5);
        assert!(top.mtime > 0);
        assert_eq!(top.dtype, DType::File);
        let a = entries.iter().find(|e| e.rel == Path::new("a")).unwrap();
        assert_eq!(
            (a.dtype, a.size),
            (DType::Dir, 0),
            "a folder carries no size"
        );
        assert!(a.mtime > 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_walk_is_breadth_first_and_a_folder_precedes_its_contents() {
        let root = scratch("bfs");
        for dir in ["d1/d2/d3", "x/y", "z"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "top.txt",
            "d1/f1",
            "d1/d2/f2",
            "d1/d2/d3/f3",
            "x/y/fy",
            "x/fx",
        ] {
            std::fs::write(root.join(file), b"").unwrap();
        }
        let (entries, end) = parse_unsorted(&stream(&root, false));
        assert_eq!(end, EndRecord::Finished(Unreadable::default()));
        let depths: Vec<usize> = entries.iter().map(|e| e.rel.components().count()).collect();
        assert!(
            depths.windows(2).all(|w| w[0] <= w[1]),
            "not breadth-first: {:?}",
            rels(&entries)
        );
        let at = |rel: &str| {
            entries
                .iter()
                .position(|e| e.rel == Path::new(rel))
                .unwrap()
        };
        for (dir, inside) in [
            ("d1", "d1/f1"),
            ("d1/d2", "d1/d2/f2"),
            ("d1/d2/d3", "d1/d2/d3/f3"),
            ("x/y", "x/y/fy"),
        ] {
            assert!(at(dir) < at(inside), "{dir} after {inside}");
        }
        assert_eq!(
            entries[at("z")].dtype,
            DType::Dir,
            "an empty folder is listed"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlink_to_a_folder_is_a_row_not_a_descent() {
        let root = scratch("dirlink");
        std::fs::create_dir(root.join("real")).unwrap();
        std::fs::write(root.join("real/inside.txt"), b"").unwrap();
        std::os::unix::fs::symlink("real", root.join("link")).unwrap();
        let entries = walk(&root, false);
        assert_eq!(rels(&entries), ["link", "real", "real/inside.txt"]);
        assert_eq!(entries[0].dtype, DType::Symlink);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlinked_root_is_judged_by_its_folder_not_its_link() {
        let base = scratch("rootlink");
        std::fs::create_dir_all(base.join("real/sub")).unwrap();
        std::fs::write(base.join("real/sub/deep.txt"), b"").unwrap();
        std::os::unix::fs::symlink("real", base.join("link")).unwrap();
        let folder = std::fs::metadata(base.join("real")).unwrap();
        let root = root_metadata(&base.join("link")).unwrap();
        assert_eq!(
            (root.dev(), root.ino()),
            (folder.dev(), folder.ino()),
            "the link's own identity was used"
        );
        let entries = walk(&base.join("link"), false);
        assert_eq!(rels(&entries), ["sub", "sub/deep.txt"]);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_folder_on_another_filesystem_is_listed_but_not_entered() {
        let root = tree();
        let mut other_dev = |rel: &Path, dev: u64, _ino: u64, region: u64| {
            (rel != Path::new("a") && dev == region).then_some(region)
        };
        let (mut entries, end) =
            parse_unsorted(&stream_with(&root, false, UNBOUNDED, &mut other_dev));
        entries.sort_by(|a, b| a.rel.cmp(&b.rel));
        assert_eq!(end, EndRecord::Finished(Unreadable::default()));
        assert_eq!(rels(&entries), ["a", "top.txt"]);
        assert_eq!(entries[0].dtype, DType::Dir);
        std::fs::remove_dir_all(root).unwrap();
    }

    const MOUNTINFO: &[u8] = b"\
53 1 0:35 /@ / rw,noatime shared:1 - btrfs /dev/sda2 rw,subvolid=256
91 53 0:35 /@home /home rw,noatime shared:52 - btrfs /dev/sda2 rw,subvolid=257
92 53 0:35 /@var_log /var/log rw,noatime shared:54 - btrfs /dev/sda2 rw
140 91 0:56 / /home/user/Documents rw,relatime shared:76 - btrfs /dev/sdb1 rw
150 53 0:62 / /mnt/remote rw,relatime shared:80 - autofs systemd-1 rw
151 150 0:150 / /mnt/remote rw,nosuid shared:81 - fuse.sshfs user@server:/export rw
160 91 0:35 / /home/user/My\\040Disk rw - btrfs /dev/sda2 rw
161 91 0:70 / /home/user/bad\\377name rw - tmpfs tmpfs rw
170 53 0:22 / /proc rw,nosuid shared:5 - proc proc rw
180 53 259:3 / /data rw,relatime shared:90 - ext4 /dev/sdc1 rw
181 53 259:3 /sub /mnt/sub rw,relatime shared:90 - ext4 /dev/sdc1 rw
";

    fn table() -> MountTable {
        MountTable::parse(MOUNTINFO).expect("within the bounds")
    }

    #[test]
    fn mountinfo_lines_parse_with_their_escapes() {
        let t = table();
        assert_eq!(t.skipped, 0);
        assert_eq!(
            t.at(Path::new("/home")),
            Some(&Mount {
                sb: (0, 35),
                root: "/@home".into(),
                fstype: "btrfs".into()
            })
        );
        assert_eq!(
            t.at(Path::new("/mnt/sub")).map(|m| m.root.as_path()),
            Some(Path::new("/sub")),
            "a bind mount shows its folder"
        );
        assert_eq!(
            t.at(Path::new("/home/user/Documents")).map(|m| m.sb),
            Some((0, 56))
        );
        assert_eq!(
            t.at(Path::new("/mnt/remote")).map(|m| m.fstype.as_str()),
            Some("fuse.sshfs")
        );
        assert!(
            t.at(Path::new("/home/user/My Disk")).is_some(),
            "\\040 is a space"
        );
        let raw = Path::new(std::ffi::OsStr::from_bytes(b"/home/user/bad\xffname"));
        assert!(t.at(raw).is_some(), "a non-UTF-8 point survives as bytes");
        let bad = MountTable::parse(b"1 2 0:1 / /x rw - ext4 /dev/a rw\nnot a mount line\n3 4 x:y / /y rw - ext4 /dev/b rw\n5 6 0:2 / /z\\9 rw - ext4 /dev/c rw\n").unwrap();
        assert_eq!(
            (bad.points.len(), bad.skipped),
            (1, 3),
            "malformed lines are skipped and counted"
        );
        let many = b"1 2 0:1 / /x rw - ext4 /dev/a rw\n".repeat(MOUNTINFO_MAX_LINES);
        assert!(MountTable::parse(&many).is_some(), "exactly the line bound");
        let more = [many.as_slice(), b"1 2 0:1 / /y rw - ext4 /dev/a rw\n"].concat();
        assert!(
            MountTable::parse(&more).is_none(),
            "one line more is not trusted"
        );
    }

    #[test]
    fn the_mount_of_a_path_is_its_longest_whole_component_prefix() {
        let t = table();
        let sb_of = |t: &MountTable, p: &str| t.point_and_mount_of(Path::new(p)).map(|(_, m)| m.sb);
        assert_eq!(sb_of(&t, "/home/user/git"), Some((0, 35)));
        assert_eq!(sb_of(&t, "/home/user/Documents/x"), Some((0, 56)));
        let home2 = MountTable::parse(
            b"1 0 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / /home rw - btrfs /dev/b rw\n",
        )
        .unwrap();
        assert_eq!(
            sb_of(&home2, "/home2/x"),
            Some((0, 1)),
            "/home2 is not below /home"
        );
    }

    #[test]
    fn the_gate_enters_every_mount_but_pseudo_filesystems() {
        let mut gate = MountGate::synthetic(Path::new("/"), table());
        assert_eq!(gate.enter(Path::new("usr"), 38, 1000, 38), Some(38));
        assert_eq!(gate.enter(Path::new("home"), 53, 256, 38), Some(53));
        assert_eq!(gate.enter(Path::new("home/user"), 53, 257, 53), Some(53));
        assert_eq!(
            gate.enter(Path::new("home/user/Documents"), 52, 256, 53),
            Some(52)
        );
        assert_eq!(gate.enter(Path::new("mnt/remote"), 90, 1, 38), Some(90));
        assert_eq!(gate.enter(Path::new("proc"), 22, 1, 38), None);
        assert_eq!(
            gate.enter(Path::new("var/lib/docker/btrfs/sub"), 70, 256, 38),
            None
        );
        let mut again = MountTable::parse(MOUNTINFO).unwrap();
        again.points.insert(
            PathBuf::from("/srv/home-again"),
            Mount {
                sb: (0, 35),
                root: "/@home".into(),
                fstype: "btrfs".into(),
            },
        );
        let mut gate = MountGate::synthetic(Path::new("/"), again);
        assert_eq!(gate.enter(Path::new("home"), 53, 256, 38), Some(53));
        assert_eq!(
            gate.enter(Path::new("srv/home-again"), 53, 256, 38),
            None,
            "a subvolume is walked once"
        );
        let mut strict_gate = MountGate {
            canonical: Some("/".into()),
            table: None,
            root_folder: None,
            entered: Vec::new(),
        };
        assert_eq!(strict_gate.enter(Path::new("home"), 53, 256, 38), None);
        assert_eq!(strict_gate.enter(Path::new("usr"), 38, 9, 38), Some(38));
    }

    #[test]
    fn a_bind_mount_of_an_ancestor_is_never_walked_again() {
        let mut gate = MountGate::synthetic(Path::new("/home"), table());
        assert_eq!(gate.enter(Path::new("user/My Disk"), 53, 256, 53), None);
    }

    #[test]
    fn a_bind_mount_of_one_folder_never_hides_the_rest_of_its_disk() {
        let mut gate = MountGate::synthetic(Path::new("/"), table());
        assert_eq!(gate.enter(Path::new("mnt/sub"), 80, 2, 38), Some(80));
        assert_eq!(gate.enter(Path::new("data"), 80, 2, 38), Some(80));
        let mut gate = MountGate::synthetic(Path::new("/"), table());
        assert_eq!(gate.enter(Path::new("data"), 80, 2, 38), Some(80));
        assert_eq!(gate.enter(Path::new("mnt/sub"), 80, 2, 38), None);
    }

    fn three_folders(names: [&[u8]; 3]) -> PathBuf {
        let root = scratch("queue");
        for name in names {
            std::fs::create_dir(root.join(std::ffi::OsStr::from_bytes(name))).unwrap();
        }
        root
    }

    fn capped_stream(root: &Path, limits: QueueLimits) -> (Vec<WalkEntry>, EndRecord) {
        parse_unsorted(&stream_with(root, false, limits, &mut strict))
    }

    #[test]
    fn the_queue_count_limit_is_inclusive_and_ends_with_a_clean_c_record() {
        let root = three_folders([b"s1", b"s2", b"s3"]);
        let at = |max_dirs| QueueLimits {
            max_dirs,
            max_bytes: usize::MAX,
        };
        let (entries, end) = capped_stream(&root, at(3));
        assert_eq!(
            (entries.len(), end),
            (3, EndRecord::Finished(Unreadable::default())),
            "exactly 3 fits"
        );
        let (entries, end) = capped_stream(&root, at(2));
        let EndRecord::Capped(why) = end else {
            panic!("not capped: {end:?}")
        };
        assert!(why.contains("more than 2 folders"), "{why}");
        assert_eq!(
            entries.len(),
            3,
            "every record before the C record is whole"
        );
        assert!(entries.iter().all(|e| e.dtype == DType::Dir));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_queue_byte_limit_counts_raw_bytes_plus_the_overhead() {
        let root = three_folders([b"s1", b"s2", b"s3"]);
        let exact = 3 * (2 + QUEUE_ENTRY_OVERHEAD);
        let at = |max_bytes| QueueLimits {
            max_dirs: usize::MAX,
            max_bytes,
        };
        let (_, end) = capped_stream(&root, at(exact));
        assert_eq!(
            end,
            EndRecord::Finished(Unreadable::default()),
            "exactly the budget fits"
        );
        let (_, end) = capped_stream(&root, at(exact - 1));
        assert!(
            matches!(&end, EndRecord::Capped(why) if why.contains("bytes")),
            "{end:?}"
        );
        std::fs::remove_dir_all(root).unwrap();

        let root = scratch("raw");
        std::fs::create_dir(root.join(std::ffi::OsStr::from_bytes(b"\xff\xfe"))).unwrap();
        let (_, end) = capped_stream(&root, at(2 + QUEUE_ENTRY_OVERHEAD));
        assert_eq!(end, EndRecord::Finished(Unreadable::default()));
        let (_, end) = capped_stream(&root, at(1 + QUEUE_ENTRY_OVERHEAD));
        assert!(matches!(end, EndRecord::Capped(_)), "{end:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_listed_folder_gives_its_budget_back() {
        let root = scratch("chain");
        std::fs::create_dir_all(root.join("c1/c2/c3/c4/c5")).unwrap();
        let one = QueueLimits {
            max_dirs: 1,
            max_bytes: usize::MAX,
        };
        let (entries, end) = capped_stream(&root, one);
        assert_eq!(
            (entries.len(), end),
            (5, EndRecord::Finished(Unreadable::default()))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    struct FailingFlush(Vec<u8>);

    impl Write for FailingFlush {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("flush failed"))
        }
    }

    #[test]
    fn a_failed_flush_is_never_a_finished_walk() {
        let root = three_folders([b"s1", b"s2", b"s3"]);
        let mut out = FailingFlush(Vec::new());
        assert!(
            matches!(
                walk_with(&root, false, UNBOUNDED, &mut strict, &mut out),
                Err(WalkError::Output)
            ),
            "E"
        );
        let tiny = QueueLimits {
            max_dirs: 1,
            max_bytes: usize::MAX,
        };
        let mut out = FailingFlush(Vec::new());
        assert!(
            matches!(
                walk_with(&root, false, tiny, &mut strict, &mut out),
                Err(WalkError::Output)
            ),
            "C"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlink_loop_is_a_row_not_a_descent() {
        let root = tree();
        let entries = walk(&root, false);
        let link = entries
            .iter()
            .find(|e| e.rel == Path::new("a/loop"))
            .unwrap();
        assert_eq!(link.dtype, DType::Symlink);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hidden_entries_only_with_all() {
        let root = tree();
        assert!(!rels(&walk(&root, false))
            .iter()
            .any(|r| r.contains(".dot") || r.contains(".hidden")));
        let all = walk(&root, true);
        assert!(rels(&all).contains(&".dot".to_string()));
        assert!(rels(&all).contains(&".hidden/inside.txt".to_string()));
        assert!(all
            .iter()
            .any(|e| e.rel == Path::new(".hidden") && e.dtype == DType::Dir));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unreadable_folder_is_counted_and_named() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            eprintln!("skipped: permissions do not bind root");
            return;
        }
        let root = tree();
        std::fs::create_dir(root.join("locked")).unwrap();
        std::fs::write(root.join("locked/hidden-away.txt"), b"").unwrap();
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let (entries, end) = parse(&stream(&root, false)).unwrap();
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert_eq!(
            rels(&entries),
            [
                "a",
                "a/b",
                "a/b/two.txt",
                "a/loop",
                "a/one.txt",
                "locked",
                "top.txt"
            ]
        );
        let EndRecord::Finished(u) = end else {
            panic!("not finished: {end:?}")
        };
        assert_eq!((u.dirs, u.entries), (1, 0));
        let (first, why) = u.first.unwrap();
        assert_eq!(first, Path::new("locked"));
        assert!(why.to_lowercase().contains("permission denied"), "{why}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unreadable_root_is_fatal() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            eprintln!("skipped: permissions do not bind root");
            return;
        }
        let root = tree();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut out = Vec::new();
        let result = walk_into(&root, false, UNBOUNDED, &mut out);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let Err(WalkError::Fatal(why)) = result else {
            panic!("not fatal")
        };
        let mut bytes = out;
        write_fatal(&mut bytes, &why).unwrap();
        assert_eq!(parse(&bytes).unwrap().1, EndRecord::Fatal(why));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_childs_own_end_record_round_trips() {
        let long = "é".repeat(MAX_REASON_BYTES);
        let first = PathBuf::from(std::ffi::OsStr::from_bytes(b"dir/bad-\xff-name"));
        let u = Unreadable {
            dirs: 2,
            entries: 3,
            first: Some((first.clone(), bounded_reason(&long))),
        };
        let mut bytes = b"x.txt\x001\x00-86400\x00f\x00".to_vec();
        write_end(&mut bytes, &u).unwrap();
        let (entries, end) = parse(&bytes).unwrap();
        assert_eq!(entries[0].mtime, -86400, "dates before 1970 stay valid");
        let EndRecord::Finished(got) = end else {
            panic!()
        };
        assert_eq!((got.dirs, got.entries), (2, 3));
        let (got_first, got_why) = got.first.unwrap();
        assert_eq!(got_first, first);
        assert!(got_why.len() <= MAX_REASON_BYTES && long.starts_with(&got_why));
        let mut fatal = Vec::new();
        write_fatal(&mut fatal, &bounded_reason("No such file\0or directory")).unwrap();
        assert!(matches!(parse(&fatal).unwrap().1, EndRecord::Fatal(_)));
    }

    const END: &[u8] = b"\x000\x000\x00E\x00\x00\x00";

    fn rejected(bytes: &[u8]) -> String {
        match parse(bytes) {
            Err(e) => e,
            Ok(ok) => panic!("accepted {bytes:?}: {ok:?}"),
        }
    }

    #[test]
    fn the_parser_rejects_every_deviation() {
        let with_end = |record: &[u8]| [record, END].concat();
        for record in [
            &b"a\x00-1\x000\x00f\x00"[..],
            b"a\x00+1\x000\x00f\x00",
            b"a\x0099999999999999999999\x000\x00f\x00",
            b"a\x001\x00--1\x00f\x00",
            b"a\x001\x009223372036854775808\x00f\x00",
            b"a\x001\x00\x00f\x00",
            b"a\x001\x000\x00x\x00",
            b"a\x001\x000\x00ff\x00",
            b"/etc/passwd\x001\x000\x00f\x00",
            b"../up\x001\x000\x00f\x00",
            b"a/../b\x001\x000\x00f\x00",
            b"./a\x001\x000\x00f\x00",
            b"a//b\x001\x000\x00f\x00",
            b"a\x001\x000\x00d\x00",
        ] {
            rejected(&with_end(record));
        }
        rejected(b"a\x001\x000\x00f\x00");
        rejected(&[END, END].concat());
        rejected(&[END, b"a\x001\x000\x00f\x00"].concat());
        rejected(&[END, b"x"].concat());
        rejected(b"a\x001\x000\x00");
        rejected(b"\x001\x000\x00E\x00\x00\x00");
        rejected(b"\x000\x000\x00E\x00a\x00\x00");
        rejected(b"\x000\x000\x00Q\x00\x00\x00");
        rejected(b"\x000\x000\x00F\x00\x00\x00");
        rejected(b"\x001\x000\x00F\x00\x00why\x00");
        rejected(b"\x000\x000\x00C\x00\x00\x00");
        rejected(b"\x000\x001\x00C\x00\x00why\x00");
        rejected(b"\x000\x000\x00C\x00a\x00why\x00");
        assert!(
            matches!(parse(b"a\x000\x005\x00d\x00\x000\x000\x00C\x00\x00full\x00"),
            Ok((_, EndRecord::Capped(why))) if why == "full")
        );
        rejected(&[b"\x000\x000\x00E\x00\x00".as_slice(), &[0xff, 0x00]].concat());
        let mut long = vec![b'a'; MAX_RECORD_BYTES + 1];
        long.extend_from_slice(b"\x001\x000\x00f\x00");
        rejected(&with_end(&long));
    }

    #[test]
    fn an_endless_record_is_rejected_before_it_is_buffered_whole() {
        let mut parser = RecordParser::default();
        let mut out = Vec::new();
        let chunk = vec![b'a'; 4096];
        let mut fed = 0;
        let err = loop {
            match parser.feed(&chunk, &mut out) {
                Ok(()) => fed += chunk.len(),
                Err(e) => break e,
            }
            assert!(fed <= MAX_RECORD_BYTES, "buffered past the record limit");
        };
        assert!(err.contains("too long"), "{err}");
        assert!(parser.buf.len() <= MAX_RECORD_BYTES + chunk.len());
    }

    #[test]
    fn records_split_at_every_byte_parse_the_same() {
        let mut stream = Vec::new();
        stream.extend_from_slice(b"x/\xff\xfe.bin\x0042\x00100\x00f\x00");
        stream.extend_from_slice(b"y.txt\x001\x00-2\x00l\x00");
        stream.extend_from_slice(b"\x001\x000\x00E\x00locked\x00Permission denied\x00");
        let whole = parse(&stream).unwrap();
        for cut in 0..=stream.len() {
            let mut parser = RecordParser::default();
            let mut out = Vec::new();
            parser.feed(&stream[..cut], &mut out).unwrap();
            parser.feed(&stream[cut..], &mut out).unwrap();
            assert_eq!(out.len(), 2, "cut at {cut}");
            assert_eq!(parser.finish().unwrap(), whole.1, "cut at {cut}");
        }
        let mut parser = RecordParser::default();
        let mut out = Vec::new();
        for byte in &stream {
            parser.feed(std::slice::from_ref(byte), &mut out).unwrap();
        }
        assert_eq!(out[0].rel.as_os_str().as_bytes(), b"x/\xff\xfe.bin");
        assert_eq!(
            (out[0].size, out[0].mtime, out[0].dtype),
            (42, 100, DType::File)
        );
        assert_eq!((out[1].mtime, out[1].dtype), (-2, DType::Symlink));
    }

    fn nul(fields: &[&str]) -> String {
        let args: Vec<String> = fields.iter().map(|f| format!("'{f}'")).collect();
        format!("printf '%s\\000' {}", args.join(" "))
    }

    fn run_child(script: &str, cap: usize) -> (WalkEnd, Vec<WalkEntry>) {
        let mut command = tokio::process::Command::new("sh");
        command.arg("-c").arg(script);
        let (tx, rx) = async_channel::unbounded();
        let end =
            drake_core::TOKIO.block_on(walk_child(command, Path::new("/walked/root"), cap, tx));
        let mut rows = Vec::new();
        while let Ok(batch) = rx.try_recv() {
            rows.extend(batch);
        }
        (end, rows)
    }

    #[test]
    fn exactly_cap_rows_then_end_is_complete() {
        let rec = nul(&["a.txt", "1", "2", "f"]);
        let rec2 = nul(&["b.txt", "1", "2", "f"]);
        let end0 = nul(&["", "0", "0", "E", "", ""]);
        let (end, rows) = run_child(&format!("{rec}; {rec2}; {end0}"), 2);
        assert_eq!((end, rows.len()), (WalkEnd::Complete, 2));
        let (end, rows) = run_child(&end0, 0);
        assert_eq!((end, rows.len()), (WalkEnd::Complete, 0));
    }

    #[test]
    fn the_transport_trusts_only_a_validated_stream_and_a_clean_exit() {
        let rec = nul(&["a.txt", "1", "2", "f"]);
        let end0 = nul(&["", "0", "0", "E", "", ""]);
        let end1 = nul(&["", "1", "0", "E", "locked", "Permission denied"]);
        let fatal = nul(&["", "0", "0", "F", "", "Permission denied"]);
        let failed = |e: &WalkEnd| matches!(e, WalkEnd::Failed(_));

        let (end, rows) = run_child(&format!("{rec}; {end0}"), 100);
        assert_eq!((end, rows.len()), (WalkEnd::Complete, 1));
        let (end, _) = run_child(&format!("{rec}; {end1}"), 100);
        assert!(
            matches!(&end, WalkEnd::Partial(u) if u.dirs == 1),
            "{end:?}"
        );
        let (end, _) = run_child(&rec, 100);
        assert!(failed(&end), "no end record: {end:?}");
        let (end, _) = run_child(&nul(&["a.txt", "1"]), 100);
        assert!(failed(&end), "unfinished record: {end:?}");
        let (end, _) = run_child(&format!("{rec}; {end0}; exit 3"), 100);
        assert!(failed(&end), "non-zero exit after a valid end: {end:?}");
        let (end, _) = run_child(&format!("{fatal}; exit 2"), 100);
        assert!(
            matches!(&end, WalkEnd::Failed(why) if why.contains("cannot read /walked/root")),
            "{end:?}"
        );
        let (end, rows) = run_child(&format!("while :; do {rec}; done"), 5);
        assert_eq!(
            (end, rows.len()),
            (WalkEnd::Capped(CapCause::Rows), 5),
            "a child still writing is capped and killed"
        );
        let dir = nul(&["d", "0", "2", "d"]);
        let (end, rows) = run_child(&format!("while :; do {dir}; done"), 3);
        assert_eq!(
            (end, rows.len()),
            (WalkEnd::Capped(CapCause::Rows), 3),
            "folders count towards the row cap"
        );
        let capped = nul(&["", "0", "0", "C", "", "queue full"]);
        let (end, rows) = run_child(&format!("{rec}; {dir}; {capped}"), 100);
        assert_eq!(
            (end, rows.len()),
            (WalkEnd::Capped(CapCause::Queue("queue full".into())), 2)
        );
        let (end, _) = run_child(&format!("{rec}; {capped}; exit 3"), 100);
        assert!(failed(&end), "non-zero exit after a C record: {end:?}");
    }

    #[test]
    fn a_damaged_chunk_fails_even_when_it_reaches_the_cap() {
        let mut parser = RecordParser::default();
        let mut out = Vec::new();
        let chunk = b"a\x001\x000\x00f\x00b\x001\x000\x00f\x00../c\x001\x000\x00f\x00";
        assert!(parser.feed(chunk, &mut out).is_err());
        let (end, rows) = run_child(
            &nul(&[
                "a", "1", "0", "f", "b", "1", "0", "f", "../c", "1", "0", "f",
            ]),
            2,
        );
        assert!(matches!(end, WalkEnd::Failed(_)), "{end:?}");
        assert!(
            rows.is_empty(),
            "nothing from a damaged chunk is handed over"
        );
    }
}
