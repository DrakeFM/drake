use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use tokio::io::AsyncReadExt;

pub fn program() -> OsString {
    #[cfg(feature = "test-hooks")]
    if let Some(p) = std::env::var_os("DRAKE_TEST_ZOXIDE").filter(|p| !p.is_empty()) {
        return p;
    }
    OsString::from("zoxide")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryEnd {
    Done(Vec<PathBuf>),
    Capped(Vec<PathBuf>),
    Absent,
    Failed(String),
}

#[derive(Debug, Clone, Copy)]
pub struct QueryLimits {
    pub max_bytes: usize,
    pub max_entries: usize,
}

impl QueryLimits {
    pub fn tuned() -> Self {
        Self {
            max_bytes: crate::tuning::zoxide::QUERY_BYTES,
            max_entries: crate::tuning::zoxide::QUERY_ENTRIES,
        }
    }
}

pub fn parse_list(
    out: &[u8],
    root: &Path,
    hidden: bool,
    max_entries: usize,
) -> (Vec<PathBuf>, bool) {
    let mut seen = std::collections::HashSet::new();
    let mut kept = Vec::new();
    for line in out.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let path = Path::new(std::ffi::OsStr::from_bytes(line));
        if !path.is_absolute() {
            continue;
        }
        // Prefix must end at a component boundary (`/a/bc` is not below `/a/b`).
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty()
            || !rel.components().all(|c| matches!(c, Component::Normal(_)))
        {
            continue;
        }
        if !hidden
            && rel
                .components()
                .any(|c| c.as_os_str().as_bytes().starts_with(b"."))
        {
            continue;
        }
        if !seen.insert(rel.to_path_buf()) {
            continue;
        }
        if kept.len() >= max_entries {
            return (kept, true);
        }
        kept.push(rel.to_path_buf());
    }
    (kept, false)
}

pub async fn query(
    program: &std::ffi::OsStr,
    root: &Path,
    hidden: bool,
    limits: QueryLimits,
) -> QueryEnd {
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg("query").arg("--list").arg("--base-dir").arg(root);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    cmd.kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return QueryEnd::Absent,
        Err(e) => return QueryEnd::Failed(e.to_string()),
    };
    let Some(stdout) = child.stdout.take() else {
        return QueryEnd::Failed("no output pipe".into());
    };
    let mut buf = Vec::new();
    let limit = u64::try_from(limits.max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    if let Err(e) = stdout.take(limit).read_to_end(&mut buf).await {
        return QueryEnd::Failed(e.to_string());
    }
    let over_bytes = buf.len() > limits.max_bytes;
    if over_bytes {
        let cut = buf[..limits.max_bytes]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        buf.truncate(cut);
        let _ = child.start_kill();
    } else {
        match child.wait().await {
            Ok(status) if status.success() => {}
            Ok(status) if status.code() == Some(1) && buf.is_empty() => {}
            Ok(status) => return QueryEnd::Failed(format!("zoxide query exited with {status}")),
            Err(e) => return QueryEnd::Failed(e.to_string()),
        }
    }
    let (folders, over_entries) = parse_list(&buf, root, hidden, limits.max_entries);
    if over_bytes || over_entries {
        QueryEnd::Capped(folders)
    } else {
        QueryEnd::Done(folders)
    }
}

#[derive(Debug, Default)]
struct AddQueue {
    running: bool,
    pending: Vec<PathBuf>,
}

static ADD: Mutex<AddQueue> = Mutex::new(AddQueue {
    running: false,
    pending: Vec::new(),
});
static ADD_ABSENT_WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn enqueue(pending: &mut Vec<PathBuf>, dir: PathBuf, max: usize) -> usize {
    if pending.contains(&dir) {
        return 0;
    }
    pending.push(dir);
    let over = pending.len().saturating_sub(max.max(1));
    pending.drain(..over);
    over
}

// The window code hands over an owned path; the queue copies it when the folder is new.
#[allow(clippy::needless_pass_by_value)]
pub fn submit_add(dir: PathBuf) {
    submit_add_with(
        program(),
        &dir,
        crate::tuning::zoxide::ADD_PENDING,
        crate::tuning::zoxide::ADD_DEADLINE,
    );
}

fn submit_add_with(program: OsString, dir: &Path, max_pending: usize, deadline: Duration) {
    let start = {
        let Ok(mut q) = ADD.lock() else {
            tracing::error!(target: "drake::zoxide", "zoxide: add queue unusable after a failure");
            return;
        };
        let dropped = enqueue(&mut q.pending, dir.to_path_buf(), max_pending);
        if dropped > 0 {
            tracing::warn!(target: "drake::zoxide", dropped, "zoxide: add queue full, oldest folders not reported");
        }
        tracing::debug!(target: "drake::zoxide", ?dir, waiting = q.pending.len(), running = q.running, "zoxide: add queued");
        !std::mem::replace(&mut q.running, true)
    };
    if !start {
        return;
    }
    // Made before the future, so an effect dropped before its first poll
    // still releases the flag.
    let mut running = Running::new(&ADD);
    let id = crate::SCHEDULER.next_id();
    crate::SCHEDULER.submit(
        crate::core::effect::EffectMeta {
            id,
            class: crate::core::effect::EffectClass::Read,
            priority: crate::core::effect::Priority::Background,
            deadline: None,
            label: crate::strings::MSG_ZOXIDE_ADD.into(),
            window: None,
        },
        async move {
            probe("effect started");
            while let Some(batch) = running.next_batch() {
                run_add(&program, &batch, deadline).await;
            }
            crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
        },
    );
}

/// Owns the add queue's `running` flag for one effect. Dropping the effect
/// releases the flag so later submissions can start.
struct Running {
    queue: &'static Mutex<AddQueue>,
    /// Cleared once `next_batch` released the flag: by then another effect may
    /// own it, and this guard's drop must leave it alone.
    holds: bool,
}

impl Running {
    fn new(queue: &'static Mutex<AddQueue>) -> Self {
        Self { queue, holds: true }
    }

    /// The folders waiting now; `None` ends the effect and releases the flag
    /// in the same critical section that finds the queue empty.
    fn next_batch(&mut self) -> Option<Vec<PathBuf>> {
        match self.queue.lock() {
            Ok(mut q) if !q.pending.is_empty() => Some(std::mem::take(&mut q.pending)),
            Ok(mut q) => {
                q.running = false;
                self.holds = false;
                None
            }
            Err(_) => None,
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        probe("effect ended");
        if !self.holds {
            return;
        }
        if let Ok(mut q) = self.queue.lock() {
            q.running = false;
        }
    }
}

#[cfg(test)]
pub(crate) static PROBE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
fn probe(m: &str) {
    if let Ok(mut v) = PROBE.lock() {
        v.push(m.to_string());
    }
}
#[cfg(not(test))]
fn probe(_: &str) {}

async fn run_add(program: &std::ffi::OsStr, dirs: &[PathBuf], deadline: Duration) {
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg("add").arg("--").args(dirs);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.kill_on_drop(true);
    let result = match cmd.spawn() {
        Ok(mut child) => match tokio::time::timeout(deadline, child.wait()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => Err(format!("exited with {status}")),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("timed out".into()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !ADD_ABSENT_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(target: "drake::zoxide", "zoxide: [zoxide] add is on, but zoxide is not installed");
            }
            return;
        }
        Err(e) => Err(e.to_string()),
    };
    match result {
        Ok(()) => {
            probe(&format!("add ok {dirs:?}"));
            tracing::debug!(target: "drake::zoxide", ?dirs, "zoxide: add");
        }
        Err(why) => {
            probe(&format!("add failed: {why} {dirs:?}"));
            tracing::warn!(target: "drake::zoxide", ?dirs, why, "zoxide: add failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rels(v: &[PathBuf]) -> Vec<String> {
        v.iter().map(|p| p.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn the_list_keeps_folders_strictly_below_the_root_in_order() {
        let out = b"/r/b/deep\n/r\n/rx/a\n/r/a\nrelative/x\n/r/b/deep\n/r/.git/x\n/other\n/r/c\r\n";
        let (v, capped) = parse_list(out, Path::new("/r"), false, 100);
        assert_eq!(
            rels(&v),
            ["b/deep", "a", "c"],
            "root itself, a sibling prefix, relative lines, duplicates, dot folders out"
        );
        assert!(!capped);
        let (v, _) = parse_list(out, Path::new("/r"), true, 100);
        assert_eq!(
            rels(&v),
            ["b/deep", "a", ".git/x", "c"],
            "hidden on: dot folders kept"
        );
    }

    #[test]
    fn the_entry_bound_is_exact() {
        let out = b"/r/a\n/r/b\n/r/c\n";
        assert_eq!(
            parse_list(out, Path::new("/r"), false, 3),
            (vec!["a".into(), "b".into(), "c".into()], false)
        );
        assert_eq!(
            parse_list(out, Path::new("/r"), false, 2),
            (vec!["a".into(), "b".into()], true)
        );
    }

    #[test]
    fn a_non_utf8_folder_is_kept_by_its_bytes() {
        let mut out = b"/r/caf".to_vec();
        out.push(0xe9);
        out.push(b'\n');
        let (v, _) = parse_list(&out, Path::new("/r"), false, 10);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].as_os_str().as_bytes(), b"caf\xe9");
    }

    fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        crate::TOKIO.block_on(f)
    }

    /// The zoxide stand-in: a script that sources `behavior` from the folder it is
    /// called through. It is written once per process; a just-written executable fails
    /// with ETXTBSY while a test child forked meanwhile still holds the write
    /// descriptor, so the first successful run proves no such holder is left, and no
    /// later run can hit it.
    fn stand_in() -> &'static std::path::Path {
        static STAND_IN: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        STAND_IN.get_or_init(|| {
            // The stand-in lives as long as its test process; earlier
            // processes' stand-ins are removed here.
            let prefix = "drake-zoxide-stand-in-";
            for entry in std::fs::read_dir(std::env::temp_dir())
                .into_iter()
                .flatten()
                .flatten()
            {
                let name = entry.file_name();
                let ended = name
                    .to_str()
                    .and_then(|n| n.strip_prefix(prefix))
                    .and_then(|pid| pid.parse::<u32>().ok())
                    .is_some_and(|pid| !std::path::Path::new(&format!("/proc/{pid}")).exists());
                if ended {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
            let dir = std::env::temp_dir().join(format!("{prefix}{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("zoxide");
            std::fs::write(&path, "#!/bin/sh\n. \"$(dirname \"$0\")/behavior\"\n").unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            std::fs::write(dir.join("behavior"), "exit 0\n").unwrap();
            for _ in 0..100 {
                match std::process::Command::new(&path).status() {
                    Err(e)
                        if e.raw_os_error() == Some(rustix::io::Errno::TXTBSY.raw_os_error()) =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => break,
                }
            }
            path
        })
    }

    fn sh(script: &str) -> (tempdir::Dir, OsString) {
        let dir = tempdir::Dir::new();
        std::fs::write(dir.0.join("behavior"), format!("{script}\n")).unwrap();
        let path = dir.0.join("zoxide");
        std::os::unix::fs::symlink(stand_in(), &path).unwrap();
        (dir, path.into_os_string())
    }

    mod tempdir {
        pub(super) struct Dir(pub(super) std::path::PathBuf);
        impl Dir {
            pub(super) fn new() -> Self {
                let p = std::env::temp_dir().join(format!("drake-zoxide-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    const BIG: QueryLimits = QueryLimits {
        max_bytes: 1 << 20,
        max_entries: 1000,
    };

    // Retry only ETXTBSY: a concurrent test child may still hold the script open.
    fn query_fresh(prog: &std::ffi::OsStr, limits: QueryLimits) -> QueryEnd {
        for _ in 0..20 {
            match block(query(prog, Path::new("/r"), false, limits)) {
                QueryEnd::Failed(why) if why.contains("Text file busy") => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                end => return end,
            }
        }
        QueryEnd::Failed("still busy".into())
    }

    #[test]
    fn a_query_reads_the_list_and_its_end() {
        let (_d, prog) = sh("printf '/r/a\\n/r/b/c\\n'");
        assert_eq!(
            query_fresh(&prog, BIG),
            QueryEnd::Done(vec!["a".into(), "b/c".into()])
        );
        let (_d, prog) = sh("exit 1");
        assert_eq!(
            query_fresh(&prog, BIG),
            QueryEnd::Done(vec![]),
            "nothing found is no failure"
        );
        let (_d, prog) = sh("printf '/r/a\\n'; exit 3");
        assert!(matches!(query_fresh(&prog, BIG), QueryEnd::Failed(_)));
        let missing = std::env::temp_dir().join("drake-no-such-zoxide");
        assert_eq!(
            block(query(missing.as_os_str(), Path::new("/r"), false, BIG)),
            QueryEnd::Absent
        );
    }

    #[test]
    fn a_long_answer_is_capped_at_a_whole_line() {
        let (_d, prog) = sh("printf '/r/aa\\n/r/bb\\n/r/cc\\n'");
        let end = query_fresh(
            &prog,
            QueryLimits {
                max_bytes: 12,
                max_entries: 1000,
            },
        );
        assert_eq!(end, QueryEnd::Capped(vec!["aa".into(), "bb".into()]));
        let end = query_fresh(
            &prog,
            QueryLimits {
                max_bytes: 1 << 20,
                max_entries: 1,
            },
        );
        assert_eq!(end, QueryEnd::Capped(vec!["aa".into()]));
    }

    #[test]
    fn waiting_folders_are_distinct_ordered_and_bounded() {
        let mut p = Vec::new();
        for d in ["/a", "/b", "/a", "/c"] {
            assert_eq!(enqueue(&mut p, d.into(), 3), 0);
        }
        assert_eq!(
            rels(&p),
            ["/a", "/b", "/c"],
            "a folder already waiting counts once"
        );
        assert_eq!(
            enqueue(&mut p, "/d".into(), 3),
            1,
            "one more drops the oldest"
        );
        assert_eq!(rels(&p), ["/b", "/c", "/d"]);
    }

    #[test]
    fn an_ended_effect_never_releases_the_flag_of_the_next_one() {
        static QUEUE: Mutex<AddQueue> = Mutex::new(AddQueue {
            running: true,
            pending: Vec::new(),
        });
        let mut first = Running::new(&QUEUE);
        assert!(first.next_batch().is_none(), "the queue is empty");
        // A submission between the empty check and the first effect's end
        // starts a second effect.
        let starts = |q: &Mutex<AddQueue>| {
            let mut q = q.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            !std::mem::replace(&mut q.running, true)
        };
        assert!(starts(&QUEUE), "the second submission starts an effect");
        let second = Running::new(&QUEUE);
        drop(first);
        assert!(
            !starts(&QUEUE),
            "a third submission started beside the running second effect"
        );
        drop(second);
        assert!(starts(&QUEUE), "the second effect's end releases the flag");
    }

    #[test]
    fn adds_wait_for_the_running_one_and_go_together() {
        let (d, prog) =
            sh("sleep 0.3; for a in \"$@\"; do echo \"$a\"; done >> \"$(dirname \"$0\")/log\"");
        let log = d.0.join("log");
        probe("TEST start");
        for dir in ["/x/a", "/x/b", "/x/c", "/x/b"] {
            submit_add_with(prog.clone(), Path::new(dir), 64, Duration::from_secs(5));
        }
        block(async {
            for _ in 0..200 {
                let idle = ADD
                    .lock()
                    .map_or(true, |q| !q.running && q.pending.is_empty());
                if idle {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let trace = PROBE.lock().map_or_default(|v| v.join(" | "));
        let lines: Vec<&str> = text.lines().collect();
        let calls = lines.iter().filter(|l| **l == "add").count();
        let paths: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| *l != "add" && *l != "--")
            .collect();
        assert_eq!(
            paths,
            ["/x/a", "/x/b", "/x/c"],
            "log: {text:?} trace: {trace}"
        );
        assert!(
            (1..=2).contains(&calls),
            "at most the running call and one more: {text:?}"
        );
        assert!(
            lines.windows(2).all(|w| w[0] != "add" || w[1] == "--"),
            "paths after `--`: {text:?}"
        );
    }

    #[test]
    fn a_failing_or_missing_zoxide_add_only_logs() {
        let (_d, prog) = sh("exit 2");
        block(run_add(&prog, &["/x".into()], Duration::from_secs(5)));
        let missing = std::env::temp_dir().join("drake-no-such-zoxide");
        block(run_add(
            missing.as_os_str(),
            &["/x".into()],
            Duration::from_secs(5),
        ));
        let (_d, prog) = sh("sleep 5");
        let t = std::time::Instant::now();
        block(run_add(&prog, &["/x".into()], Duration::from_millis(100)));
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "the deadline kills it"
        );
    }
}
