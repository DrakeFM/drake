use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    Load,
    Add(PathBuf),
    Remove(PathBuf),
    Move {
        path: PathBuf,
        before: Option<PathBuf>,
    },
    Pin {
        paths: Vec<PathBuf>,
        before: Option<PathBuf>,
    },
}

pub fn bookmarks_file() -> PathBuf {
    let home = std::env::var("HOME").map_or_default(PathBuf::from);
    home.join(".config/drake/bookmarks")
}

pub fn apply(content: &str, edit: &Edit) -> Option<String> {
    match edit {
        Edit::Load => None,
        Edit::Add(path) => add_line(content, path),
        Edit::Remove(path) => {
            let new: String = content
                .lines()
                .filter(|l| !bookmark_line_is(l, path))
                .flat_map(|l| [l, "\n"])
                .collect();
            (new.lines().count() != content.lines().count()).then_some(new)
        }
        Edit::Move { path, before } => reorder_bookmark_lines(content, path, before.as_ref()),
        Edit::Pin { paths, before } => {
            let mut current = content.to_string();
            let mut changed = false;
            for path in paths {
                if let Some(new) = add_line(&current, path) {
                    current = new;
                    changed = true;
                }
                if before.as_ref() != Some(path) {
                    if let Some(new) = reorder_bookmark_lines(&current, path, before.as_ref()) {
                        changed |= new != current;
                        current = new;
                    }
                }
            }
            changed.then_some(current)
        }
    }
}

fn add_line(content: &str, path: &Path) -> Option<String> {
    if content.lines().any(|line| bookmark_line_is(line, path)) {
        return None;
    }
    let mut new = content.to_string();
    if !new.is_empty() && !new.ends_with('\n') {
        new.push('\n');
    }
    new.push_str(&drake_core::file_uri::path_to_file_uri(path));
    new.push('\n');
    Some(new)
}

pub fn reorder_bookmark_lines(
    content: &str,
    path: &Path,
    before: Option<&PathBuf>,
) -> Option<String> {
    let mut lines: Vec<&str> = content.lines().collect();
    let from = lines.iter().position(|l| bookmark_line_is(l, path))?;
    let moved = lines.remove(from);
    let to = before
        .and_then(|b| lines.iter().position(|l| bookmark_line_is(l, b)))
        .unwrap_or(lines.len());
    lines.insert(to, moved);
    Some(lines.iter().flat_map(|l| [*l, "\n"]).collect())
}

pub fn bookmark_line_is(line: &str, path: &Path) -> bool {
    let line = line.trim();
    let uri = line.split_once(' ').map_or(line, |(u, _)| u);
    drake_core::file_uri::file_uri_to_path(uri).as_deref() == Some(path)
}

pub fn parse_bookmark_line(line: &str) -> Option<(String, PathBuf)> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let (uri, label) = match line.split_once(' ') {
        Some((u, l)) => (u, l.to_string()),
        None => (line, String::new()),
    };
    let path = drake_core::file_uri::file_uri_to_path(uri)?;
    // Replies carry NUL-terminated fields: no real path contains NUL, so such a
    // line is invalid, and a NUL in a label becomes U+FFFD.
    if std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).contains(&0) {
        return None;
    }
    let label = label.replace('\0', "\u{fffd}");
    let name = if label.is_empty() {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    } else {
        label
    };
    Some((name, path))
}

pub fn entries(content: &str) -> Vec<(String, PathBuf)> {
    content.lines().filter_map(parse_bookmark_line).collect()
}

fn push(out: &mut Vec<u8>, field: &[u8]) {
    out.extend_from_slice(field);
    out.push(0);
}

fn encode(file: &Path, edit: &Edit) -> Vec<u8> {
    let mut out = Vec::new();
    let opt = |p: &Option<PathBuf>| {
        p.as_ref()
            .map_or_default(|p| p.as_os_str().as_bytes().to_vec())
    };
    match edit {
        Edit::Load => {
            push(&mut out, b"load");
            push(&mut out, file.as_os_str().as_bytes());
        }
        Edit::Add(p) | Edit::Remove(p) => {
            push(
                &mut out,
                if matches!(edit, Edit::Add(_)) {
                    b"add"
                } else {
                    b"remove"
                },
            );
            push(&mut out, file.as_os_str().as_bytes());
            push(&mut out, p.as_os_str().as_bytes());
        }
        Edit::Move { path, before } => {
            push(&mut out, b"move");
            push(&mut out, file.as_os_str().as_bytes());
            push(&mut out, path.as_os_str().as_bytes());
            push(&mut out, &opt(before));
        }
        Edit::Pin { paths, before } => {
            push(&mut out, b"pin");
            push(&mut out, file.as_os_str().as_bytes());
            push(&mut out, &opt(before));
            for p in paths {
                push(&mut out, p.as_os_str().as_bytes());
            }
        }
    }
    out
}

fn fields(raw: &[u8]) -> Vec<&[u8]> {
    let mut f: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    if f.last().is_some_and(|l| l.is_empty()) {
        f.pop();
    }
    f
}

fn path_of(raw: &[u8]) -> PathBuf {
    PathBuf::from(std::ffi::OsString::from_vec(raw.to_vec()))
}

fn decode(raw: &[u8]) -> Result<(PathBuf, Edit), String> {
    let f = fields(raw);
    let (Some(verb), Some(file)) = (f.first(), f.get(1)) else {
        return Err("bookmark request without verb and file".into());
    };
    let file = path_of(file);
    let need = |i: usize| {
        f.get(i)
            .map(|b| path_of(b))
            .ok_or_else(|| "bookmark request missing an operand".to_string())
    };
    let maybe = |i: usize| f.get(i).filter(|b| !b.is_empty()).map(|b| path_of(b));
    let edit = match *verb {
        b"load" => Edit::Load,
        b"add" => Edit::Add(need(2)?),
        b"remove" => Edit::Remove(need(2)?),
        b"move" => Edit::Move {
            path: need(2)?,
            before: maybe(3),
        },
        b"pin" => Edit::Pin {
            before: maybe(2),
            paths: f.iter().skip(3).map(|b| path_of(b)).collect(),
        },
        _ => return Err("unknown bookmark verb".into()),
    };
    Ok((file, edit))
}

pub fn run() -> i32 {
    drake_core::stop::ignore_termination();
    let mut input = Vec::new();
    let reply = match std::io::stdin().read_to_end(&mut input) {
        Err(e) => Err(format!("cannot read request: {e}")),
        Ok(_) => crate::ops::frame::unframe(&input)
            .and_then(decode)
            .and_then(|(file, edit)| edit_file(&file, &edit).map_err(|e| e.to_string())),
    };
    let out = encode_reply(reply);
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&out);
    let _ = stdout.flush();
    0
}

fn encode_reply(reply: Result<Vec<(String, PathBuf)>, String>) -> Vec<u8> {
    let mut out = Vec::new();
    match reply {
        Ok(entries) => {
            push(&mut out, b"ok");
            for (label, path) in entries {
                push(&mut out, label.as_bytes());
                push(&mut out, path.as_os_str().as_bytes());
            }
        }
        Err(message) => {
            push(&mut out, b"err");
            push(&mut out, message.as_bytes());
        }
    }
    out
}

fn edit_file(file: &Path, edit: &Edit) -> std::io::Result<Vec<(String, PathBuf)>> {
    let dir = file
        .parent()
        .ok_or_else(|| std::io::Error::other("bookmarks file has no folder"))?;
    let name = file
        .file_name()
        .ok_or_else(|| std::io::Error::other("bookmarks file has no name"))?;
    if matches!(edit, Edit::Load) {
        // A missing folder holds no bookmarks; loading creates nothing.
        match std::fs::symlink_metadata(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            _ => (),
        }
    } else {
        std::fs::create_dir_all(dir)?;
    }
    let _lock = lock(dir, name)?;
    let content = match std::fs::read_to_string(file) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let content = match apply(&content, edit) {
        None => content,
        Some(new) => {
            replace(dir, name, file, new.as_bytes())?;
            new
        }
    };
    Ok(entries(&content))
}

fn lock(dir: &Path, name: &std::ffi::OsStr) -> std::io::Result<std::fs::File> {
    let mut lock_name = name.to_os_string();
    lock_name.push(".lock");
    let path = dir.join(lock_name);
    let lock_file = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(e),
        Err(e) => return Err(e),
    };
    let deadline = std::time::Instant::now() + crate::tuning::sidebar::BOOKMARK_LOCK_WAIT;
    loop {
        match rustix::fs::flock(
            &lock_file,
            rustix::fs::FlockOperation::NonBlockingLockExclusive,
        ) {
            Ok(()) => return Ok(lock_file),
            Err(e) if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::INTR => {
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::other(
                        "the bookmarks are being changed by another Drake window",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => return Err(std::io::Error::from(e)),
        }
    }
}

fn replace(dir: &Path, name: &std::ffi::OsStr, file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".tmp");
    let tmp = dir.join(tmp_name);
    {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, file)?;
    std::fs::File::open(dir)?.sync_all()
}

#[derive(Debug)]
pub enum EditError {
    Failed(String),
    TimedOut,
}

/// Set while a timed-out helper has not been reaped. No second helper starts
/// while it is set, and a waiter learns when it clears.
#[derive(Debug, Default)]
pub struct Stuck(tokio::sync::watch::Sender<bool>);

impl Stuck {
    pub fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    fn set(&self, stuck: bool) {
        self.0.send_replace(stuck);
    }

    /// Resolves once no timed-out helper is left unreaped.
    pub async fn cleared(&self) {
        let mut seen = self.0.subscribe();
        // The sender lives in `self`, so the wait ends only by a clear.
        let _ = seen.wait_for(|stuck| !*stuck).await;
    }
}

pub async fn edit(
    file: &Path,
    edit: &Edit,
    stuck: &std::sync::Arc<Stuck>,
) -> Result<Vec<(String, PathBuf)>, EditError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut child = tokio::process::Command::new(crate::headless::headless_exe())
        .arg("--bookmark-edit")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| EditError::Failed(format!("bookmark helper did not start: {e}")))?;
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let payload = crate::ops::frame::frame(&encode(file, edit));
    let exchange = async {
        if let Some(mut si) = stdin.take() {
            let _ = si.write_all(&payload).await;
            let _ = si.shutdown().await;
        }
        let mut out = Vec::new();
        if let Some(mut so) = stdout.take() {
            let _ = so.read_to_end(&mut out).await;
        }
        out
    };
    if let Ok(out) = tokio::time::timeout(crate::tuning::sidebar::BOOKMARK_EDIT, exchange).await {
        reap(&mut child).await;
        parse_reply(&out)
    } else {
        Err(time_out(child, stuck))
    }
}

/// The requester gets `TimedOut` at the deadline; the helper is reaped by a
/// detached task. `stuck` stays set until its exit is seen, so no second helper
/// starts while this one may still write the file.
fn time_out(mut child: tokio::process::Child, stuck: &std::sync::Arc<Stuck>) -> EditError {
    stuck.set(true);
    // A refused kill changes nothing below: only the exit clears `stuck`.
    if let Err(e) = child.start_kill() {
        tracing::warn!(pid = ?child.id(), "cannot kill the bookmark helper: {e}; waiting for its exit");
    }
    let stuck = stuck.clone();
    drake_core::TOKIO.spawn(async move {
        reap(&mut child).await;
        stuck.set(false);
    });
    EditError::TimedOut
}

async fn reap(child: &mut tokio::process::Child) {
    loop {
        #[cfg(test)]
        let r = if tests::WAIT_FAILS.load(std::sync::atomic::Ordering::SeqCst) {
            Err(std::io::Error::other("test: wait failed"))
        } else {
            child.wait().await
        };
        #[cfg(not(test))]
        let r = child.wait().await;
        match r {
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(pid = ?child.id(), "waiting for the bookmark helper failed: {e}; retrying");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }
}

fn parse_reply(out: &[u8]) -> Result<Vec<(String, PathBuf)>, EditError> {
    let f = fields(out);
    match f.first() {
        Some(&b"ok") => Ok(f[1..]
            .chunks(2)
            .filter(|pair| pair.len() == 2)
            .map(|pair| {
                (
                    String::from_utf8_lossy(pair[0]).into_owned(),
                    path_of(pair[1]),
                )
            })
            .collect()),
        Some(&b"err") => Err(EditError::Failed(f.get(1).map_or_else(
            || "bookmark helper failed".into(),
            |m| String::from_utf8_lossy(m).into_owned(),
        ))),
        _ => Err(EditError::Failed("bookmark helper gave no answer".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) static WAIT_FAILS: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Serializes the tests that switch `WAIT_FAILS`.
    static WAIT_SWITCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn stuck_helper_times_out_without_waiting_for_exit() {
        use std::sync::atomic::Ordering::SeqCst;
        let _switch = WAIT_SWITCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stuck = std::sync::Arc::new(Stuck::default());
        WAIT_FAILS.store(true, SeqCst);
        let outcome = drake_core::TOKIO.block_on(async {
            let child = tokio::process::Command::new("sleep")
                .arg("30")
                .kill_on_drop(true)
                .spawn()
                .expect("spawn sleep");
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                time_out(child, &stuck)
            })
            .await
        });
        let still_stuck = stuck.is_set();
        let waiter = drake_core::TOKIO.spawn({
            let stuck = stuck.clone();
            async move { stuck.cleared().await }
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        let waited = !waiter.is_finished();
        WAIT_FAILS.store(false, SeqCst);
        assert!(matches!(outcome, Ok(EditError::TimedOut)), "{outcome:?}");
        assert!(still_stuck, "stuck holds until the helper's exit is seen");
        assert!(waited, "the waiter woke before the helper's exit was seen");
        let woke = drake_core::TOKIO.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), waiter).await
        });
        assert!(
            matches!(woke, Ok(Ok(()))),
            "the reap wakes the waiter: {woke:?}"
        );
        assert!(!stuck.is_set(), "the exit clears stuck");
    }

    #[test]
    fn a_failed_wait_never_counts_as_reaped() {
        use std::sync::atomic::Ordering::SeqCst;
        let _switch = WAIT_SWITCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let task = drake_core::TOKIO.spawn(async {
            let mut child = tokio::process::Command::new("sleep")
                .arg("30")
                .kill_on_drop(true)
                .spawn()
                .expect("spawn sleep");
            child.start_kill().expect("kill accepted");
            WAIT_FAILS.store(true, SeqCst);
            reap(&mut child).await;
            child.try_wait().ok().flatten().is_some()
        });
        std::thread::sleep(std::time::Duration::from_millis(600));
        let still_waiting = !task.is_finished();
        WAIT_FAILS.store(false, SeqCst);
        let exited = drake_core::TOKIO
            .block_on(async { tokio::time::timeout(std::time::Duration::from_secs(5), task).await })
            .expect("reaped once the wait works")
            .expect("reap task");
        assert!(still_waiting, "took a failed wait as the helper's exit");
        assert!(exited, "reap returned before the exit was observed");
    }

    #[test]
    fn load_without_config_dir_returns_nothing() {
        let root = std::env::temp_dir().join(format!("drake-bookmarks-{}", uuid::Uuid::new_v4()));
        let dir = root.join("gtk-3.0");
        let loaded = edit_file(&dir.join("bookmarks"), &Edit::Load);
        let created = dir.exists();
        let _ = std::fs::remove_dir_all(&root);
        assert!(matches!(loaded.as_deref(), Ok([])), "{loaded:?}");
        assert!(!created, "a load creates nothing");
    }

    #[test]
    fn nul_in_label_or_uri_keeps_reply_aligned() {
        let content = "file:///a/one first\nfile:///a/b%00c bad\nfile:///a/two la\0bel\nfile:///a/three third\n";
        let reply = encode_reply(Ok(entries(content)));
        let parsed = match parse_reply(&reply) {
            Ok(parsed) => parsed,
            Err(e) => panic!("{e:?}"),
        };
        assert_eq!(
            parsed,
            vec![
                ("first".to_string(), PathBuf::from("/a/one")),
                ("la\u{fffd}bel".to_string(), PathBuf::from("/a/two")),
                ("third".to_string(), PathBuf::from("/a/three")),
            ]
        );
    }

    #[test]
    fn bookmark_line_roundtrips_spaces_and_unicode() {
        for raw in ["/home/me/my docs", "/home/me/Motörhead", "/tmp/a b c/über"] {
            let path = PathBuf::from(raw);
            let line = drake_core::file_uri::path_to_file_uri(&path);
            assert!(
                !line.contains(' '),
                "encoded URI must be space-free: {line}"
            );
            let (name, parsed) = parse_bookmark_line(&line).expect("must parse back");
            assert_eq!(parsed, path);
            assert_eq!(
                Some(name.as_str()),
                path.file_name().and_then(|n| n.to_str())
            );
        }
    }

    #[test]
    fn remove_matches_exact_path_not_prefix() {
        let work = PathBuf::from("/home/me/work");
        let workshop = PathBuf::from("/home/me/workshop");
        let work_line = drake_core::file_uri::path_to_file_uri(&work);
        let workshop_line = drake_core::file_uri::path_to_file_uri(&workshop);
        assert!(bookmark_line_is(&work_line, &work));
        assert!(
            !bookmark_line_is(&workshop_line, &work),
            "workshop must NOT match work"
        );
        assert!(bookmark_line_is(&workshop_line, &workshop));
    }

    #[test]
    fn remove_matches_path_with_space() {
        let p = PathBuf::from("/home/me/my docs");
        let line = drake_core::file_uri::path_to_file_uri(&p);
        assert!(bookmark_line_is(&line, &p));
    }

    fn bookmarks(paths: &[&str]) -> String {
        paths
            .iter()
            .map(|p| drake_core::file_uri::path_to_file_uri(&PathBuf::from(p)) + "\n")
            .collect()
    }

    #[test]
    fn reorder_moves_line_before_target_or_to_end() {
        let content = bookmarks(&["/a", "/b", "/c"]);
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            reorder_bookmark_lines(&content, &p("/c"), Some(&p("/a"))),
            Some(bookmarks(&["/c", "/a", "/b"]))
        );
        assert_eq!(
            reorder_bookmark_lines(&content, &p("/a"), Some(&p("/c"))),
            Some(bookmarks(&["/b", "/a", "/c"]))
        );
        assert_eq!(
            reorder_bookmark_lines(&content, &p("/a"), None),
            Some(bookmarks(&["/b", "/c", "/a"]))
        );
        assert_eq!(
            reorder_bookmark_lines(&content, &p("/a"), Some(&p("/gone"))),
            Some(bookmarks(&["/b", "/c", "/a"]))
        );
    }

    #[test]
    fn reorder_keeps_labels_and_foreign_lines() {
        let content = "file:///a Alpha\nnot-a-uri\nfile:///b\n";
        let moved =
            reorder_bookmark_lines(content, &PathBuf::from("/b"), Some(&PathBuf::from("/a")));
        assert_eq!(
            moved.as_deref(),
            Some("file:///b\nfile:///a Alpha\nnot-a-uri\n")
        );
        assert_eq!(
            reorder_bookmark_lines(content, &PathBuf::from("/x"), None),
            None
        );
    }

    #[test]
    fn parse_handles_label_host_form_and_undecodable() {
        let (name, path) = parse_bookmark_line("file:///srv/data Projects").expect("label line");
        assert_eq!(path, PathBuf::from("/srv/data"));
        assert_eq!(name, "Projects");
        let (_, hostp) = parse_bookmark_line("file://localhost/srv/data").expect("local host form");
        assert_eq!(hostp, PathBuf::from("/srv/data"));
        assert!(
            parse_bookmark_line("file://otherhost.invalid/srv/data").is_none(),
            "a remote host names no local folder"
        );
        assert!(parse_bookmark_line("not-a-uri").is_none());
        assert!(!bookmark_line_is("not-a-uri", &PathBuf::from("/x")));
    }

    #[test]
    fn edits_add_remove_and_pin_in_place() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(apply("", &Edit::Add(p("/a"))), Some(bookmarks(&["/a"])));
        assert_eq!(
            apply(&bookmarks(&["/a"]), &Edit::Add(p("/a"))),
            None,
            "already there"
        );
        assert_eq!(
            apply("file:///a", &Edit::Add(p("/b"))),
            Some(bookmarks(&["/a", "/b"])),
            "missing final newline"
        );
        assert_eq!(
            apply(&bookmarks(&["/a", "/b"]), &Edit::Remove(p("/a"))),
            Some(bookmarks(&["/b"]))
        );
        assert_eq!(apply(&bookmarks(&["/a"]), &Edit::Remove(p("/x"))), None);
        let pinned = apply(
            &bookmarks(&["/a", "/b"]),
            &Edit::Pin {
                paths: vec![p("/c"), p("/d")],
                before: Some(p("/b")),
            },
        );
        assert_eq!(pinned, Some(bookmarks(&["/a", "/c", "/d", "/b"])));
    }

    #[test]
    fn the_wire_round_trips_every_edit_including_non_utf8_paths() {
        use std::os::unix::ffi::OsStrExt;
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/x/bad\xffname"));
        let file = PathBuf::from("/home/me/.config/drake/bookmarks");
        for edit in [
            Edit::Load,
            Edit::Add(odd.clone()),
            Edit::Remove(PathBuf::from("/a b")),
            Edit::Move {
                path: odd.clone(),
                before: None,
            },
            Edit::Move {
                path: PathBuf::from("/a"),
                before: Some(odd.clone()),
            },
            Edit::Pin {
                paths: vec![odd.clone(), PathBuf::from("/c")],
                before: None,
            },
        ] {
            assert_eq!(decode(&encode(&file, &edit)), Ok((file.clone(), edit)));
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "drake-bookmarks-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    #[test]
    fn an_edit_replaces_the_file_and_leaves_no_temp_file() {
        let dir = scratch("replace");
        let file = dir.join("bookmarks");
        std::fs::write(&file, bookmarks(&["/a"])).expect("seed");
        let got = edit_file(&file, &Edit::Add(PathBuf::from("/b"))).expect("edit");
        assert_eq!(
            got.into_iter().map(|(_, p)| p).collect::<Vec<_>>(),
            vec![PathBuf::from("/a"), PathBuf::from("/b")]
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            bookmarks(&["/a", "/b"])
        );
        assert!(!dir.join(".bookmarks.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_utf8_bookmarks_reload_byte_exact_and_stay_distinct() {
        let dir = scratch("non-utf8");
        let file = dir.join("bookmarks");
        let latin1 = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/caf\xe9".to_vec()));
        let other = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/caf\xff".to_vec()));
        edit_file(&file, &Edit::Add(latin1.clone())).expect("add latin1");
        let got = edit_file(&file, &Edit::Add(other.clone())).expect("add other");
        assert_eq!(
            got.into_iter().map(|(_, p)| p).collect::<Vec<_>>(),
            vec![latin1.clone(), other.clone()]
        );
        let got = edit_file(&file, &Edit::Remove(latin1)).expect("remove latin1");
        assert_eq!(
            got.into_iter()
                .map(|(_, p)| p.into_os_string().into_vec())
                .collect::<Vec<_>>(),
            vec![b"/tmp/caf\xff".to_vec()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stray_temp_file_is_ignored_and_the_old_file_stays_valid() {
        let dir = scratch("stray");
        let file = dir.join("bookmarks");
        std::fs::write(&file, bookmarks(&["/a"])).expect("seed");
        std::fs::write(dir.join(".bookmarks.tmp"), "half a li").expect("stray");
        let got = edit_file(&file, &Edit::Load).expect("load");
        assert_eq!(got.len(), 1);
        edit_file(&file, &Edit::Add(PathBuf::from("/b"))).expect("edit");
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            bookmarks(&["/a", "/b"])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lock_held_by_another_process_makes_the_edit_fail_not_wait_forever() {
        let dir = scratch("lock");
        let file = dir.join("bookmarks");
        let held = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("bookmarks.lock"))
            .expect("lock file");
        rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).expect("hold");
        let started = std::time::Instant::now();
        let got = edit_file(&file, &Edit::Add(PathBuf::from("/a")));
        assert!(got.is_err(), "edit ran despite the held lock");
        assert!(started.elapsed() < crate::tuning::sidebar::BOOKMARK_LOCK_WAIT * 2);
        assert!(!file.exists(), "nothing written while locked out");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
