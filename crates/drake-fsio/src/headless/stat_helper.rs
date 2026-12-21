use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

fn stat_deadline() -> Duration {
    crate::ops::deadlines::current().stat
}

pub(crate) async fn stat_paths(paths: &[PathBuf]) -> Vec<(PathBuf, u64, i64)> {
    stat_paths_detailed(paths)
        .await
        .into_iter()
        .map(|s| (s.path, s.size, s.mtime))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
    pub access: Option<String>,
    pub link: Option<LinkTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Dir,
    File { name: std::ffi::OsString, size: u64 },
    Broken,
}

pub async fn stat_paths_detailed(paths: &[PathBuf]) -> Vec<Stat> {
    stat_paths_for_entries(paths, false).await
}

pub async fn stat_links(paths: &[PathBuf]) -> Vec<Stat> {
    stat_batch(paths, false, true).await
}

pub async fn stat_paths_for_entries(paths: &[PathBuf], access: bool) -> Vec<Stat> {
    stat_batch(paths, access, false).await
}

async fn stat_batch(paths: &[PathBuf], access: bool, follow: bool) -> Vec<Stat> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    // Dropping the child must SIGKILL and reap a blocked lstat.
    let mut child = match Command::new(crate::headless::headless_exe())
        .arg("--stat-batch")
        .args(access.then_some("--access"))
        .args(follow.then_some("--follow-links"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("stat-batch: helper spawn failed: {e}");
            return Vec::new();
        }
    };

    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();

    let exchange = async {
        if let Some(mut si) = stdin.take() {
            let mut buf = Vec::new();
            for p in paths {
                buf.extend_from_slice(path_bytes(p));
                buf.push(0);
            }
            let _ = si.write_all(&buf).await;
            let _ = si.shutdown().await;
        }
        let mut out = Vec::new();
        if let Some(mut so) = stdout.take() {
            let _ = so.read_to_end(&mut out).await;
        }
        let _ = child.wait().await;
        out
    };

    match tokio::time::timeout(stat_deadline(), exchange).await {
        Ok(out) => parse_records_with_access(&out, access),
        Err(_) => Vec::new(),
    }
}

/// The raw target of the symbolic link `path`, read by a killable child
/// within the stat deadline; `None` when `path` is no link or the read
/// failed or timed out.
pub async fn read_link_via_helper(path: &Path) -> Option<PathBuf> {
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let mut child = Command::new(crate::headless::headless_exe())
        .arg("--read-link")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| tracing::warn!("read-link: helper spawn failed: {e}"))
        .ok()?;
    let stdout = child.stdout.take()?;
    let exchange = async {
        let mut out = Vec::new();
        stdout
            .take(READ_LINK_LIMIT)
            .read_to_end(&mut out)
            .await
            .ok()?;
        let status = child.wait().await.ok()?;
        status.success().then_some(out)
    };
    let out = tokio::time::timeout(stat_deadline(), exchange)
        .await
        .ok()??;
    (!out.is_empty()).then(|| bytes_to_path(&out))
}

/// Linux's `PATH_MAX`: no link target is longer.
pub(crate) const READ_LINK_LIMIT: u64 = 4096;

/// `--read-link`: writes the raw target of the link at `path`.
pub fn run_read_link(path: &Path) -> i32 {
    use std::io::Write;
    match std::fs::read_link(path) {
        Ok(target) => {
            let mut out = std::io::stdout().lock();
            if out.write_all(path_bytes(&target)).is_err() || out.flush().is_err() {
                return 1;
            }
            0
        }
        Err(_) => 1,
    }
}

pub async fn stat_one(path: &Path) -> Option<(u64, i64)> {
    stat_paths(std::slice::from_ref(&path.to_path_buf()))
        .await
        .into_iter()
        .next()
        .map(|(_, size, mtime)| (size, mtime))
}

#[cfg(test)]
fn parse_records(out: &[u8]) -> Vec<Stat> {
    parse_records_with_access(out, false)
}

fn parse_records_with_access(out: &[u8], access: bool) -> Vec<Stat> {
    let mut fields = out.split(|&b| b == 0);
    let mut records = Vec::new();
    while let (Some(size), Some(mtime), Some(kind), Some(path)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    {
        let access_text = if access {
            fields
                .next()
                .and_then(|v| std::str::from_utf8(v).ok())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };
        if size.is_empty() && mtime.is_empty() && kind.is_empty() && path.is_empty() {
            break;
        }
        if path.is_empty() {
            continue;
        }
        let (Ok(size), Ok(mtime)) = (
            std::str::from_utf8(size).unwrap_or("").parse::<u64>(),
            std::str::from_utf8(mtime).unwrap_or("").parse::<i64>(),
        ) else {
            continue; // lstat failed in the child (empty fields) — skip.
        };
        let link = match kind {
            [b'l', b'd', ..] => Some(LinkTarget::Dir),
            [b'l', b'f', b':', rest @ ..] => Some(file_target(rest)),
            [b'l', ..] => Some(LinkTarget::Broken),
            _ => None,
        };
        records.push(Stat {
            path: bytes_to_path(path),
            size,
            mtime,
            is_dir: kind == b"d",
            access: access_text,
            link,
        });
    }
    records
}

fn file_target(rest: &[u8]) -> LinkTarget {
    let Some(colon) = rest.iter().position(|&b| b == b':') else {
        return LinkTarget::Broken;
    };
    let Some(size) = std::str::from_utf8(&rest[..colon])
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return LinkTarget::Broken;
    };
    LinkTarget::File {
        name: bytes_to_path(&rest[colon + 1..]).into_os_string(),
        size,
    }
}

#[cfg(unix)]
fn path_bytes(p: &Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes()
}

pub fn run() -> i32 {
    let mut input = Vec::new();
    if std::io::stdin().read_to_end(&mut input).is_err() {
        return 1;
    }

    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());

    let access = std::env::args_os().any(|arg| arg == "--access");
    let follow = std::env::args_os().any(|arg| arg == "--follow-links");
    for raw in input.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let path = bytes_to_path(raw);
        let (size, mtime, kind) = match std::fs::symlink_metadata(&path) {
            Ok(m) => {
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
                let kind = if follow && m.file_type().is_symlink() {
                    link_kind_field(&path)
                } else if m.is_dir() {
                    b"d".to_vec()
                } else {
                    b"f".to_vec()
                };
                (Some(m.len()), Some(mtime), Some(kind))
            }
            Err(_) => (None, None, None),
        };
        let mut rec = Vec::new();
        if let Some(s) = size {
            rec.extend_from_slice(s.to_string().as_bytes());
        }
        rec.push(0);
        if let Some(t) = mtime {
            rec.extend_from_slice(t.to_string().as_bytes());
        }
        rec.push(0);
        if let Some(k) = &kind {
            rec.extend_from_slice(k);
        }
        rec.push(0);
        rec.extend_from_slice(raw);
        rec.push(0);
        if access {
            rec.extend_from_slice(super::access::describe(&path).as_bytes());
            rec.push(0);
        }
        if out.write_all(&rec).is_err() {
            return 1;
        }
    }
    if out.flush().is_err() {
        return 1;
    }
    0
}

fn link_kind_field(path: &Path) -> Vec<u8> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => b"ld".to_vec(),
        Ok(m) => {
            let name = std::fs::canonicalize(path)
                .ok()
                .and_then(|p| p.file_name().map(std::ffi::OsStr::to_os_string))
                .or_else(|| {
                    std::fs::read_link(path)
                        .ok()
                        .and_then(|p| p.file_name().map(std::ffi::OsStr::to_os_string))
                });
            let mut field = format!("lf:{}:", m.len()).into_bytes();
            if let Some(n) = name {
                field.extend_from_slice(path_bytes(Path::new(&n)));
            }
            field
        }
        Err(_) => b"lx".to_vec(),
    }
}

#[cfg(unix)]
fn bytes_to_path(raw: &[u8]) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::path::PathBuf::from(std::ffi::OsStr::from_bytes(raw))
}

pub fn run_probe(path: &std::path::Path) -> i32 {
    use std::io::Write;
    let probe = drake_core::path::probe_candidate(path);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", probe_token(probe));
    if probe == drake_core::path::Probe::DirOk {
        if let Some(real) = link_loop_target(path) {
            let _ = out.write_all(path_bytes(&real));
        }
    }
    let _ = out.flush();
    0
}

fn link_loop_target(path: &Path) -> Option<PathBuf> {
    let target = std::fs::canonicalize(path).ok()?;
    let parent = std::fs::canonicalize(path.parent()?).ok()?;
    drake_core::path::collapse_link_loop(&target, &parent)
}

pub fn probe_deadline() -> Duration {
    crate::ops::deadlines::current().probe
}

pub async fn probe_via_helper(path: &Path) -> drake_core::path::Probe {
    probe_resolved_via_helper(path).await.0
}

pub async fn probe_resolved_via_helper(path: &Path) -> (drake_core::path::Probe, Option<PathBuf>) {
    use drake_core::path::Probe;
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let mut child = match Command::new(crate::headless::headless_exe())
        .arg("--probe-dir")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e,
                open_fds = open_fd_count(), "probe: helper spawn failed");
            return (Probe::HelperGone, None);
        }
    };

    let Some(mut stdout) = child.stdout.take() else {
        tracing::warn!(path = %path.display(), "probe: child has no stdout");
        return (Probe::HelperGone, None);
    };
    let read = async {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out).await;
        let _ = child.wait().await;
        out
    };

    let deadline = probe_deadline();
    if let Ok(out) = tokio::time::timeout(deadline, read).await {
        parse_probe_reply(&out)
    } else {
        tracing::warn!(path = %path.display(), deadline_ms = u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
            open_fds = open_fd_count(), "probe: child exceeded deadline, killed");
        (Probe::Timeout, None)
    }
}

fn parse_probe_reply(out: &[u8]) -> (drake_core::path::Probe, Option<PathBuf>) {
    let (token, rest) = match out.iter().position(|&b| b == b'\n') {
        Some(i) => (&out[..i], &out[i + 1..]),
        None => (out, &out[out.len()..]),
    };
    let probe = probe_from_token(&String::from_utf8_lossy(token));
    let real = (!rest.is_empty()).then(|| {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(rest))
    });
    (probe, real)
}

fn open_fd_count() -> i64 {
    std::fs::read_dir("/proc/self/fd").map_or(-1, |d| i64::try_from(d.count()).unwrap_or(i64::MAX))
}

pub fn probe_token(p: drake_core::path::Probe) -> &'static str {
    use drake_core::path::Probe::{
        DirNoPerm, DirOk, File, HelperGone, NoPerm, NotFound, OtherError, Special, Timeout,
    };
    match p {
        DirOk => "dir-ok",
        DirNoPerm => "dir-noperm",
        File => "file",
        Special => "special",
        NotFound => "notfound",
        NoPerm => "noperm",
        OtherError => "error",
        Timeout => "timeout",
        HelperGone => "helper-gone",
    }
}

pub fn probe_from_token(s: &str) -> drake_core::path::Probe {
    use drake_core::path::Probe::{
        DirNoPerm, DirOk, File, HelperGone, NoPerm, NotFound, OtherError, Special, Timeout,
    };
    match s.trim() {
        "dir-ok" => DirOk,
        "dir-noperm" => DirNoPerm,
        "file" => File,
        "special" => Special,
        "notfound" => NotFound,
        "noperm" => NoPerm,
        "timeout" => Timeout,
        "helper-gone" => HelperGone,
        _ => OtherError,
    }
}

pub fn read_dir_deadline() -> Duration {
    stat_deadline()
}

fn dtype_token(t: drake_core::effect::DType) -> u8 {
    use drake_core::effect::DType::{Dir, File, Symlink, Unknown};
    match t {
        Dir => b'd',
        File => b'f',
        Symlink => b'l',
        Unknown => b'?',
    }
}

fn dtype_from_byte(b: u8) -> drake_core::effect::DType {
    use drake_core::effect::DType::{Dir, File, Symlink, Unknown};
    match b {
        b'd' => Dir,
        b'f' => File,
        b'l' => Symlink,
        _ => Unknown,
    }
}

pub fn run_read_dir(dir: &std::path::Path) -> i32 {
    use std::os::unix::ffi::OsStrExt;
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for entry in rd {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        let name = entry.file_name();
        let dtype = entry
            .file_type()
            .map_or(drake_core::effect::DType::Unknown, |ft| {
                use drake_core::effect::DType;
                if ft.is_dir() {
                    DType::Dir
                } else if ft.is_symlink() {
                    DType::Symlink
                } else if ft.is_file() {
                    DType::File
                } else {
                    DType::Unknown
                }
            });
        let mut rec = Vec::new();
        rec.extend_from_slice(name.as_bytes());
        rec.push(0);
        rec.push(dtype_token(dtype));
        rec.push(0);
        if out.write_all(&rec).is_err() {
            return 1;
        }
    }
    if out.flush().is_err() {
        return 1;
    }
    0
}

pub async fn read_dir_via_helper(
    dir: &Path,
) -> Result<Vec<(std::ffi::OsString, drake_core::effect::DType)>, String> {
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let mut child = match Command::new(crate::headless::headless_exe())
        .arg("--read-dir")
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), "read-dir: helper spawn failed: {e}");
            return Err(format!(
                "{}: cannot start directory helper: {e}",
                dir.display()
            ));
        }
    };

    let Some(mut stdout) = child.stdout.take() else {
        return Err(format!(
            "{}: directory helper has no output pipe",
            dir.display()
        ));
    };
    let mut stderr = child.stderr.take();
    let read = async {
        let mut out = Vec::new();
        stdout
            .read_to_end(&mut out)
            .await
            .map_err(|e| e.to_string())?;
        let status = child.wait().await.map_err(|e| e.to_string())?;
        if !status.success() {
            let mut detail = String::new();
            if let Some(stderr) = stderr.as_mut() {
                let _ = stderr.read_to_string(&mut detail).await;
            }
            return Err(if detail.trim().is_empty() {
                format!("directory helper exited with {status}")
            } else {
                detail.trim().to_string()
            });
        }
        Ok::<_, String>(out)
    };
    match tokio::time::timeout(read_dir_deadline(), read).await {
        Ok(Ok(out)) => Ok(parse_dir_records(&out)),
        Ok(Err(e)) => Err(format!("{}: {e}", dir.display())),
        Err(_) => Err(format!("{}: directory listing timed out", dir.display())),
    }
}

fn parse_dir_records(out: &[u8]) -> Vec<(std::ffi::OsString, drake_core::effect::DType)> {
    use std::os::unix::ffi::OsStrExt;
    let mut fields = out.split(|&b| b == 0);
    let mut records = Vec::new();
    while let Some(name) = fields.next() {
        if name.is_empty() {
            break;
        }
        let Some(dtype) = fields.next() else { break };
        let Some(&b) = dtype.first() else { break };
        records.push((
            std::ffi::OsStr::from_bytes(name).to_os_string(),
            dtype_from_byte(b),
        ));
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_directory_listing_is_not_an_empty_success() {
        let executable = std::env::current_exe().expect("test executable path");
        assert_ne!(run_read_dir(&executable), 0);
    }

    fn stat(path: &str, size: u64, mtime: i64, is_dir: bool) -> Stat {
        Stat {
            path: PathBuf::from(path),
            size,
            mtime,
            is_dir,
            access: None,
            link: None,
        }
    }

    #[test]
    fn a_link_record_names_its_target_kind_and_keeps_its_own() {
        let mut wire = Vec::new();
        for (kind, path) in [
            (&b"ld"[..], &b"/r/to-dir"[..]),
            (b"lf:12:target.png", b"/r/to-file"),
            (b"lx", b"/r/broken"),
            (b"lf:0:caf\xe9:.txt", b"/r/raw"),
            (b"lf:target.png", b"/r/no-size"),
            (b"d", b"/r/real"),
        ] {
            wire.extend_from_slice(b"3\x001\x00");
            wire.extend_from_slice(kind);
            wire.push(0);
            wire.extend_from_slice(path);
            wire.push(0);
        }
        let recs = parse_records(&wire);
        let links: Vec<_> = recs.iter().map(|s| (s.is_dir, s.link.clone())).collect();
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(
            links[0],
            (false, Some(LinkTarget::Dir)),
            "a folder link is no folder itself"
        );
        assert_eq!(
            links[1],
            (
                false,
                Some(LinkTarget::File {
                    name: "target.png".into(),
                    size: 12
                })
            )
        );
        assert_eq!(links[2], (false, Some(LinkTarget::Broken)));
        assert!(
            matches!(&links[3].1, Some(LinkTarget::File { name, size: 0 }) if name.as_bytes() == b"caf\xe9:.txt"),
            "non-UTF-8 target name by its bytes, a colon in it kept"
        );
        assert_eq!(
            links[4],
            (false, Some(LinkTarget::Broken)),
            "no size: broken, not a made-up size"
        );
        assert_eq!(links[5], (true, None));
    }

    #[test]
    fn the_child_follows_links_only_when_asked() {
        let dir = std::env::temp_dir().join(format!("drake-links-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        std::fs::write(dir.join("file.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("folder"), dir.join("to-dir")).unwrap();
        std::os::unix::fs::symlink(dir.join("file.txt"), dir.join("to-file")).unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), dir.join("broken")).unwrap();
        std::os::unix::fs::symlink(dir.join("to-file"), dir.join("to-link")).unwrap();
        std::os::unix::fs::symlink(dir.join("loop"), dir.join("loop")).unwrap();
        assert_eq!(link_kind_field(&dir.join("to-dir")), b"ld");
        assert_eq!(link_kind_field(&dir.join("to-file")), b"lf:1:file.txt");
        assert_eq!(
            link_kind_field(&dir.join("to-link")),
            b"lf:1:file.txt",
            "a chain ends at its file"
        );
        assert_eq!(link_kind_field(&dir.join("broken")), b"lx");
        assert_eq!(
            link_kind_field(&dir.join("loop")),
            b"lx",
            "a loop is broken"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn access_record_preserves_non_utf8_path_and_skips_failed_stat() {
        use std::os::unix::ffi::OsStrExt;
        let records = parse_records_with_access(b"12\x0017\x00f\x00/tmp/a\xff\x00user:user rw-r-----+ 640\x00\x00\x00\x00/tmp/missing\x00\x00", true);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].path.as_os_str().as_bytes(), b"/tmp/a\xff");
        assert_eq!(
            records[0].access.as_deref(),
            Some("user:user rw-r-----+ 640")
        );
    }

    #[test]
    fn probe_reply_carries_a_link_loops_real_folder() {
        use drake_core::path::Probe;
        assert_eq!(parse_probe_reply(b"dir-ok\n"), (Probe::DirOk, None));
        assert_eq!(parse_probe_reply(b"file\n"), (Probe::File, None));
        assert_eq!(
            parse_probe_reply(b"dir-ok\n/h/local/drake\nwith newline"),
            (
                Probe::DirOk,
                Some(PathBuf::from("/h/local/drake\nwith newline"))
            )
        );
        assert_eq!(parse_probe_reply(b""), (Probe::OtherError, None));
    }

    #[test]
    fn parse_two_good_records() {
        let mut buf = Vec::new();
        for f in [
            b"302".as_ref(),
            b"1784",
            b"f",
            b"/a",
            b"9",
            b"1785",
            b"d",
            b"/b",
        ] {
            buf.extend_from_slice(f);
            buf.push(0);
        }
        let recs = parse_records(&buf);
        assert_eq!(
            recs,
            vec![stat("/a", 302, 1784, false), stat("/b", 9, 1785, true)]
        );
    }

    #[test]
    fn parse_one_good_record() {
        let mut buf = Vec::new();
        for f in [b"512".as_ref(), b"1700000000", b"f", b"/only"] {
            buf.extend_from_slice(f);
            buf.push(0);
        }
        let recs = parse_records(&buf);
        assert_eq!(recs, vec![stat("/only", 512, 1_700_000_000, false)]);
    }

    #[test]
    fn parse_skips_failed_lstat() {
        let mut buf = vec![0, 0, 0];
        buf.extend_from_slice(b"/missing");
        buf.push(0);
        for f in [b"5".as_ref(), b"99", b"f", b"/ok"] {
            buf.extend_from_slice(f);
            buf.push(0);
        }
        let recs = parse_records(&buf);
        assert_eq!(recs, vec![stat("/ok", 5, 99, false)]);
    }

    #[test]
    fn parse_empty_is_empty() {
        assert_eq!(parse_records(&[]), Vec::new());
        assert_eq!(parse_records(&[0]), Vec::new());
    }

    #[test]
    fn read_dir_records_roundtrip() {
        use drake_core::effect::DType;
        use std::os::unix::ffi::OsStrExt;
        let entries: &[(&[u8], DType)] = &[
            (b"dir", DType::Dir),
            (b"file.txt", DType::File),
            (b"link", DType::Symlink),
            (b"weird\xff\xfename", DType::Unknown),
        ];
        let mut buf = Vec::new();
        for (name, dt) in entries {
            buf.extend_from_slice(name);
            buf.push(0);
            buf.push(dtype_token(*dt));
            buf.push(0);
        }
        let recs = parse_dir_records(&buf);
        assert_eq!(recs.len(), 4);
        for (i, (name, dt)) in entries.iter().enumerate() {
            assert_eq!(recs[i].0.as_bytes(), *name);
            assert_eq!(recs[i].1, *dt);
        }
    }

    #[test]
    fn parse_dir_records_empty_and_partial() {
        assert_eq!(parse_dir_records(&[]), Vec::new());
        let mut buf = Vec::new();
        buf.extend_from_slice(b"lonely");
        buf.push(0);
        assert_eq!(parse_dir_records(&buf), Vec::new());
    }
}
