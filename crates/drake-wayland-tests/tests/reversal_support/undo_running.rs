//! Undo while operations run: Ctrl+Z undoes the newest finished operation
//! and skips running ones; an undo or redo whose paths a running operation
//! uses is refused; an operation younger than the job-row grace is waited
//! for. A slow copy is a 2 MiB file copied into a private hangfs mount that
//! hangs after 1 MiB until released. One session per test, `draked` and one
//! window; keys go through the compositor (`wtype`). Run them with
//! `cargo xtask test-wayland reversal`.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use harness::{
    array, binaries, daemon_exchange, evidence_root, finish_evidence, focus_window, json, require,
    require_wayland, text, wait_until, Binaries, Error, Hangfs, Result, Run, DEFAULT_WAIT,
};
use serde_json::Value;

const BIG: u64 = 2 * 1024 * 1024;

struct S {
    run: Run,
    binaries: Binaries,
    fs: Option<Hangfs>,
}

fn session(name: &str, config: &str, body: impl FnOnce(&mut S) -> Result<()>) {
    if let Err(e) = run_session(name, config, body) {
        panic!("{name}: {e}");
    }
}

fn run_session(name: &str, config: &str, body: impl FnOnce(&mut S) -> Result<()>) -> Result<()> {
    require_wayland()?;
    let binaries = binaries!()?;
    // Short: the window socket's path must fit a sockaddr_un.
    let root = evidence_root(&format!("drake-ur-{name}-"))?;
    let mut s = S {
        run: Run::new(&root, &binaries)?,
        binaries,
        fs: None,
    };
    let outcome = (|| -> Result<()> {
        let cfg = root.join("config/drake");
        fs::create_dir_all(&cfg)?;
        fs::write(cfg.join("drake.toml"), config)?;
        s.run.start()?;
        body(&mut s)
    })();
    if let Err(e) = &outcome {
        let _ = s.run.record("FAIL", json!({"error": e.to_string()}));
    }
    if let Some(fs) = &s.fs {
        fs.release();
    }
    s.run.stop();
    let unmounted = s.fs.as_mut().map_or(Ok(()), Hangfs::stop);
    finish_evidence(&root, outcome.and(unmounted))
}

fn path_text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Taps `args` (`wtype` arguments) into the focused window under test.
fn keys(s: &mut S, args: &[&str]) -> Result<()> {
    let pid = s.run.app_pid()?;
    focus_window(pid, DEFAULT_WAIT)?;
    let status = Command::new("wtype").args(args).status()?;
    require(status.success(), format!("wtype {args:?}: {status}"))?;
    s.run.record("keys", json!({"args": args}))
}

fn ctrl_z(s: &mut S) -> Result<()> {
    keys(s, &["-M", "ctrl", "-k", "z", "-m", "ctrl"])
}

fn ctrl_shift_z(s: &mut S) -> Result<()> {
    keys(
        s,
        &[
            "-M", "ctrl", "-M", "shift", "-k", "z", "-m", "shift", "-m", "ctrl",
        ],
    )
}

fn history(s: &mut S) -> Result<String> {
    Ok(text(&s.run.inspect()?["history"], "history")?.to_owned())
}

fn status_text(s: &mut S) -> Result<String> {
    Ok(s.run.inspect()?["keys"]["status_text"]
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

fn wait_status(s: &mut S, what: &str, check: impl Fn(&str) -> bool) -> Result<String> {
    let mut last = String::new();
    let seen = wait_until(what, DEFAULT_WAIT, || {
        last = status_text(s)?;
        Ok(check(&last))
    });
    s.run
        .record("status", json!({"what": what, "text": last}))?;
    seen.map(|()| last)
}

/// Waits until exactly `n` jobs run: an undo or redo that changed the disk
/// still finishes its journal before the next one may start.
fn jobs_left(s: &mut S, n: usize) -> Result<()> {
    wait_until(&format!("{n} job(s) running"), DEFAULT_WAIT, || {
        Ok(array(&s.run.inspect()?["jobs"], "jobs")?.len() == n)
    })
}

/// The window's log without its colour escapes.
fn gui_log(s: &S) -> Result<String> {
    let raw = fs::read_to_string(s.run.root.join("gui.log"))?;
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

fn running(s: &mut S, id: &str) -> Result<bool> {
    Ok(array(&s.run.inspect()?["jobs"], "jobs")?
        .iter()
        .any(|j| j["id"] == id))
}

/// A rename through the window socket, waited for.
fn rename(s: &mut S, path: &Path, new_name: &str) -> Result<()> {
    let id = s.run.job(
        "rename",
        json!({"path": path_text(path), "new_name": new_name}),
    )?;
    s.run.terminal(&id, "ok").map(drop)
}

/// A hangfs mount whose writes hang past 1 MiB.
fn mount(s: &mut S) -> Result<PathBuf> {
    let fsroot = s.run.root.join("fuse");
    fs::create_dir(&fsroot)?;
    let mut hangfs = Hangfs::with_threshold(&fsroot, &s.binaries, Some("1"))?;
    hangfs.arm()?;
    let mount = hangfs.mount.clone();
    s.fs = Some(hangfs);
    Ok(mount)
}

fn big(path: &Path) -> Result<()> {
    File::create(path)?.set_len(BIG)?;
    Ok(())
}

/// A copy of `source` into the mount, held in a really blocked write, its
/// job row shown (so it is older than the job-row grace). Returns its id.
fn held_copy(s: &mut S, source: &Path, mount: &Path) -> Result<String> {
    let id = s.run.job(
        "copy",
        json!({"sources": [path_text(source)], "destination": path_text(mount),
               "conflict": "overwrite"}),
    )?;
    s.fs.as_ref()
        .ok_or_else(|| Error::Assertion("no hangfs".into()))?
        .reached()?;
    s.run.held_row(&id, false)?;
    s.run.record("held-copy", json!({"id": id}))?;
    Ok(id)
}

fn release(s: &mut S) {
    if let Some(fs) = &s.fs {
        fs.release();
    }
}

fn public_window(s: &mut S) -> Result<Value> {
    let reply = daemon_exchange(
        &s.run.daemon_socket(),
        &s.run.binary,
        json!({"cmd": "ListWindows"}),
    )?;
    let windows = array(&reply["windows"], "windows")?;
    require(windows.len() == 1, format!("windows: {reply}"))?;
    Ok(windows[0]["id"].clone())
}

fn daemon_cmd(s: &mut S, command: &Value) -> Result<Value> {
    let reply = daemon_exchange(
        &s.run.daemon_socket(),
        &s.run.binary,
        json!({"cmd": "Cmd", "command": command}),
    )?;
    s.run.record("daemon", json!({"reply": reply}))?;
    Ok(reply["result"].clone())
}

const LONG_GRACE: &str = "[timeouts]\nmutate_ms = 120000\n";

/// A rename, then a held copy: Ctrl+Z undoes the rename and the copy runs
/// on; once released and done, Ctrl+Z undoes the copy; Ctrl+Shift+Z twice
/// redoes both, the copy first.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn undo_running_skip() {
    session("skip", LONG_GRACE, |s| {
        let mount = mount(s)?;
        let a = s.run.a.clone();
        let (plain, renamed) = (a.join("plain.txt"), a.join("renamed.txt"));
        rename(s, &plain, "renamed.txt")?;
        let source = a.join("big.bin");
        big(&source)?;
        let copy = held_copy(s, &source, &mount)?;
        ctrl_z(s)?;
        wait_until("the rename is undone", DEFAULT_WAIT, || {
            Ok(plain.exists() && !renamed.exists())
        })?;
        let shown = wait_status(s, "the skip is reported", |t| {
            t.starts_with("Undid rename") && t.ends_with("1 running operation skipped")
        })?;
        require(running(s, &copy)?, "the copy runs on")?;
        s.run.record("skipped", json!({"status": shown}))?;
        release(s);
        s.run.terminal(&copy, "ok")?;
        let copied = mount.join("big.bin");
        require(copied.exists(), "the copy finished")?;
        require(
            s.run.inspect()?["history_depth"] == 1,
            "the copy is undoable",
        )?;
        ctrl_z(s)?;
        wait_until("the copy is undone", DEFAULT_WAIT, || Ok(!copied.exists()))?;
        jobs_left(s, 0)?;
        ctrl_shift_z(s)?;
        wait_until("the copy is redone first", DEFAULT_WAIT, || {
            Ok(copied.exists() && plain.exists())
        })?;
        jobs_left(s, 0)?;
        ctrl_shift_z(s)?;
        wait_until("then the rename", DEFAULT_WAIT, || {
            Ok(renamed.exists() && !plain.exists())
        })?;
        let listed = history(s)?;
        s.run.record("redone", json!({"history": listed}))
    });
}

/// A rename A→B, then a held copy of B: Ctrl+Z is refused, the
/// status names the copy and B, the disk is unchanged; through draked,
/// `undo` is an error and `undo_history` lists the copy as running.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn undo_running_conflict() {
    session("confl", LONG_GRACE, |s| {
        let mount = mount(s)?;
        let a = s.run.a.clone();
        let (from, to) = (a.join("big.bin"), a.join("bigB.bin"));
        big(&from)?;
        rename(s, &from, "bigB.bin")?;
        let copy = held_copy(s, &to, &mount)?;
        ctrl_z(s)?;
        let shown = wait_status(s, "the refusal", |t| t.starts_with("Can't undo rename"))?;
        require(
            shown.contains("Copy bigB.bin") && shown.ends_with(&path_text(&to)),
            format!("the refusal names the copy and B: {shown}"),
        )?;
        require(to.exists() && !from.exists(), "the disk is unchanged")?;
        require(
            s.run.inspect()?["history_depth"] == 1,
            "the history is unchanged",
        )?;
        let window = public_window(s)?;
        let undone = daemon_cmd(s, &json!({"op": "undo", "window_id": window}))?;
        require(
            undone["result"] == "error"
                && undone["message"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("Can't undo rename")),
            format!("daemon undo: {undone}"),
        )?;
        let listed = daemon_cmd(s, &json!({"op": "undo_history", "window_id": window}))?;
        let listing = listed["text"].as_str().unwrap_or_default();
        require(
            listing.contains("Copy bigB.bin") && listing.contains("(running)"),
            format!("daemon undo_history: {listed}"),
        )?;
        require(to.exists() && !from.exists(), "still unchanged")?;
        release(s);
        s.run.terminal(&copy, "ok").map(drop)
    });
}

/// A held copy, then a rename: Ctrl+Z undoes the rename; Ctrl+Z again says
/// the copy is still running; released and done, Ctrl+Z undoes the copy.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn undo_running_position() {
    session("pos", LONG_GRACE, |s| {
        let mount = mount(s)?;
        let a = s.run.a.clone();
        let source = a.join("big.bin");
        big(&source)?;
        let copy = held_copy(s, &source, &mount)?;
        let (x, y) = (a.join("plain.txt"), a.join("y.txt"));
        rename(s, &x, "y.txt")?;
        ctrl_z(s)?;
        wait_until("the rename is undone", DEFAULT_WAIT, || {
            Ok(x.exists() && !y.exists())
        })?;
        jobs_left(s, 1)?;
        ctrl_z(s)?;
        wait_status(s, "nothing to undo yet", |t| {
            t == "Nothing to undo yet: Copy big.bin to ".to_owned()
                + &path_text(&mount)
                + " is still running"
        })?;
        require(running(s, &copy)?, "the copy runs on")?;
        release(s);
        s.run.terminal(&copy, "ok")?;
        let copied = mount.join("big.bin");
        ctrl_z(s)?;
        wait_until("the copy is undone", DEFAULT_WAIT, || Ok(!copied.exists()))?;
        require(x.exists(), "the rename stays undone")
    });
}

/// A rename, then a held copy that is cancelled: the copy leaves no
/// history entry, and Ctrl+Z undoes the rename.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn undo_running_cancel() {
    session("cancel", LONG_GRACE, |s| {
        let mount = mount(s)?;
        let a = s.run.a.clone();
        let (plain, renamed) = (a.join("plain.txt"), a.join("renamed.txt"));
        rename(s, &plain, "renamed.txt")?;
        let source = a.join("big.bin");
        big(&source)?;
        let copy = held_copy(s, &source, &mount)?;
        require(
            history(s)?.contains("(running)"),
            "the copy has a running entry",
        )?;
        let window = s.run.window_id()?;
        let cancelled = s
            .run
            .command("cancel_job", json!({"window_id": window, "id": copy}))?;
        require(
            cancelled["result"] == "text",
            format!("cancel: {cancelled}"),
        )?;
        release(s);
        s.run.terminal(&copy, "cancelled")?;
        let listed = history(s)?;
        require(
            !listed.contains("big.bin"),
            format!("the cancelled copy left an entry: {listed}"),
        )?;
        ctrl_z(s)?;
        wait_until("the rename is undone", DEFAULT_WAIT, || {
            Ok(plain.exists() && !renamed.exists())
        })
    });
}

/// A rename A→B undone, then a permanent delete of A waiting for a worker
/// slot (a delete enters no history, so the redo branch stays): Ctrl+Shift+Z
/// is refused while the delete is queued.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn undo_running_redo_conflict() {
    session("redo", LONG_GRACE, |s| {
        let a = s.run.a.clone();
        let (from, to) = (a.join("plain.txt"), a.join("B.txt"));
        rename(s, &from, "B.txt")?;
        ctrl_z(s)?;
        wait_until("the rename is undone", DEFAULT_WAIT, || {
            Ok(from.exists() && !to.exists())
        })?;
        jobs_left(s, 0)?;
        s.run.control("hold-slots", json!({"hold": true}))?;
        let delete = s.run.job("delete", json!({"paths": [path_text(&from)]}))?;
        ctrl_shift_z(s)?;
        let shown = wait_status(s, "the redo refusal", |t| {
            t.starts_with("Can't redo rename")
        })?;
        require(
            shown.ends_with(&path_text(&from)),
            format!("the refusal names A: {shown}"),
        )?;
        require(from.exists() && !to.exists(), "the disk is unchanged")?;
        let window = s.run.window_id()?;
        s.run
            .command("cancel_job", json!({"window_id": window, "id": delete}))?;
        s.run.control("hold-slots", json!({"hold": false}))?;
        s.run.terminal(&delete, "cancelled")?;
        require(from.exists(), "the cancelled delete deleted nothing")?;
        ctrl_shift_z(s)?;
        wait_until("the redo runs now", DEFAULT_WAIT, || {
            Ok(to.exists() && !from.exists())
        })
    });
}

/// A held copy started from tab 2 is skipped by Ctrl+Z in tab 1: one
/// history per window.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn undo_running_tabs() {
    session("tabs", LONG_GRACE, |s| {
        let mount = mount(s)?;
        let a = s.run.a.clone();
        let (plain, renamed) = (a.join("plain.txt"), a.join("renamed.txt"));
        rename(s, &plain, "renamed.txt")?;
        keys(s, &["-M", "ctrl", "-k", "t", "-m", "ctrl"])?;
        wait_until("a second tab, shown", DEFAULT_WAIT, || {
            let tabs = &s.run.inspect()?["tabs"];
            Ok(array(&tabs["tabs"], "tabs")?.len() == 2 && tabs["active"] == 1)
        })?;
        let source = a.join("big.bin");
        big(&source)?;
        // The socket's command acts for the shown tab: tab 2.
        let id = held_copy(s, &source, &mount)?;
        keys(s, &["-M", "alt", "-k", "1", "-m", "alt"])?;
        wait_until("tab 1 is shown", DEFAULT_WAIT, || {
            Ok(s.run.inspect()?["tabs"]["active"] == 0)
        })?;
        ctrl_z(s)?;
        wait_until("the rename is undone from tab 1", DEFAULT_WAIT, || {
            Ok(plain.exists() && !renamed.exists())
        })?;
        require(running(s, &id)?, "tab 2's copy runs on")?;
        release(s);
        s.run.terminal(&id, "ok").map(drop)
    });
}

/// The window closes while a copy is held: draked takes the copy, the
/// parked core folds its hand-over into a barrier, and no history invariant
/// is broken.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn undo_running_close() {
    session("close", LONG_GRACE, |s| {
        let mount = mount(s)?;
        let a = s.run.a.clone();
        rename(s, &a.join("plain.txt"), "renamed.txt")?;
        let source = a.join("big.bin");
        big(&source)?;
        held_copy(s, &source, &mount)?;
        let window = s.run.window_id()?;
        let closed = s
            .run
            .command("close_window", json!({"window_id": window}))?;
        s.run.record("closed", json!({"reply": closed}))?;
        let status = s.run.app()?.wait(Duration::from_secs(20))?;
        require(status.success(), format!("drake exited with {status:?}"))?;
        let log = gui_log(s)?;
        require(
            log.contains("transition=\"barrier\""),
            "the hand-over folded into a barrier",
        )?;
        require(
            !log.contains("history: invariant violated"),
            "a history invariant broke",
        )?;
        release(s);
        Ok(())
    });
}

/// A rename whose result is held after the helper committed it (gate
/// `mutation_reply`): the view can show the new name before the history
/// has it. With a 5 s grace, Ctrl+Z waits and undoes the rename once it is
/// released after 1 s; with a 50 ms grace the rename is still running when
/// Ctrl+Z comes, so nothing is undone.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn undo_running_waits_for_a_young_operation() {
    for (grace, waits) in [(5000, true), (50, false)] {
        let config = format!("{LONG_GRACE}[jobs_bar]\njob_grace_ms = {grace}\n");
        session(&format!("w{grace}"), &config, |s| {
            let a = s.run.a.clone();
            let (old, new) = (a.join("plain.txt"), a.join("renamed.txt"));
            s.run.arm("mutation_reply")?;
            let id = s.run.job(
                "rename",
                json!({"path": path_text(&old), "new_name": "renamed.txt"}),
            )?;
            s.run.reached()?;
            require(new.exists() && !old.exists(), "the rename is on disk")?;
            require(
                history(s)?.contains("(running)"),
                "the history has it running",
            )?;
            ctrl_z(s)?;
            std::thread::sleep(Duration::from_secs(1));
            require(new.exists(), "nothing is undone while the reply is held")?;
            s.run.control("release", json!({}))?;
            s.run.terminal(&id, "ok")?;
            if waits {
                wait_until("the waiting undo undoes the rename", DEFAULT_WAIT, || {
                    Ok(old.exists() && !new.exists())
                })?;
            } else {
                wait_status(s, "nothing to undo yet", |t| {
                    t.starts_with("Nothing to undo yet:")
                })?;
                std::thread::sleep(Duration::from_millis(500));
                require(new.exists() && !old.exists(), "the rename stays")?;
            }
            let log = gui_log(s)?;
            let ended = log.contains("decision=\"wait-ended\" ended=\"finished\"");
            require(ended == waits, format!("wait-ended logged: {ended}"))
        });
    }
}
