//! Window identity: opening a second window must not leave a row on the first,
//! windows showing the same folder each get their own rows filled, and a
//! closed window — with every component it built — is freed.
//!
//! Each test starts `drake --file-manager1` on a private session bus and opens
//! windows with `FileManager1.ShowFolders`, so every window lives in one
//! process. The validation socket belongs to the first window (a later bind
//! fails). The daemon scenarios also start `draked`. `--file-manager1` writes
//! no tracing to stderr; the process's tracing log is
//! `<root>/home/.local/state/drake/drake.log`.
//!
//! Run them with `cargo xtask test-wayland window_identity_`. Evidence (records
//! and logs) is kept at the printed path.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use harness::{
    array, binaries, daemon_exchange, evidence_root, exchange, finish_evidence, json,
    output_with_timeout, require, require_wayland, sway_tree, swaymsg, text, truthy, wait,
    wait_until, with, Binaries, Error, Hangfs, Result, Run, DEFAULT_WAIT,
};
use serde_json::Value;

/// Seconds of quiet after each open; must exceed the effect grace.
const SETTLE: Duration = Duration::from_secs(3);
const SECONDS_10: Duration = Duration::from_secs(10);

/// One `--file-manager1` process on its own session bus, with or without
/// `draked`.
struct FileManager {
    run: Run,
    binaries: Binaries,
    /// Windows opened through `ShowFolders` so far.
    windows: u64,
}

impl FileManager {
    fn start(&mut self) -> Result<()> {
        let run = &mut self.run;
        run.spawn(
            [
                "dbus-daemon",
                "--session",
                "--nofork",
                "--nopidfile",
                "--print-address=1",
            ],
            "dbus",
        )?;
        let address = bus_address(&run.root.join("dbus.log"))?;
        run.set_env("DBUS_SESSION_BUS_ADDRESS", Some(OsStr::new(&address)));
        // Done effects log their id and label only at trace; an unowned
        // completion is then traceable to its source.
        run.set_env(
            "DRAKE_LOG",
            Some(OsStr::new("debug,drake::core::scheduler=trace")),
        );
        if run.daemon_binary.is_some() {
            run.start_daemon()?;
        }
        let binary = run.binary.clone();
        let index = run.spawn(
            [
                binary.as_os_str(),
                OsStr::new("--debug"),
                OsStr::new("--file-manager1"),
            ],
            "gui",
        )?;
        run.app = Some(index);
        self.windows = 0;
        Ok(())
    }

    fn daemon(&self, request: Value) -> Result<Value> {
        daemon_exchange(&self.run.daemon_socket(), &self.run.binary, request)
    }

    fn daemon_cmd(&self, command: Value) -> Result<Value> {
        daemon_cmd(&self.run.daemon_socket(), &self.run.binary, command)
    }

    /// The public ids of the windows registered with the daemon, sorted.
    fn listed(&self) -> Result<Vec<i64>> {
        let reply = self.daemon(json!({"cmd": "ListWindows"}))?;
        let mut ids = array(&reply["windows"], "windows")?
            .iter()
            .map(|w| int(&w["id"], "window id"))
            .collect::<Result<Vec<_>>>()?;
        ids.sort_unstable();
        Ok(ids)
    }

    /// Asks the process to show `folder` in a new window; `false` if the call
    /// failed (the service may not own its bus name yet).
    fn try_show(&mut self, folder: &Path) -> Result<bool> {
        let argument = format!("['{}']", file_uri(folder));
        let output = output_with_timeout(
            Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.FileManager1",
                    "--object-path",
                    "/org/freedesktop/FileManager1",
                    "--method",
                    "org.freedesktop.FileManager1.ShowFolders",
                    &argument,
                    "",
                ])
                .env_clear()
                .envs(&self.run.env),
            SECONDS_10,
        )?;
        if !output.status.success() {
            return Ok(false);
        }
        self.windows += 1;
        let windows = self.windows;
        self.run.record(
            "show-folders",
            json!({"folder": path_text(folder), "windows": windows}),
        )?;
        Ok(true)
    }

    fn show(&mut self, folder: &Path) -> Result<()> {
        let shown = self.try_show(folder)?;
        require(shown, format!("ShowFolders {} failed", folder.display()))
    }

    /// Retries until the service owns its bus name.
    fn first_show(&mut self, folder: &Path) -> Result<()> {
        wait_until(
            "FileManager1 service on the private bus",
            DEFAULT_WAIT,
            || self.try_show(folder),
        )
    }

    fn app_pid(&mut self) -> Result<u32> {
        self.run.app_pid()
    }

    /// Window lifetimes and the gate, answered even after window 1 is gone.
    fn lifecycle(&mut self) -> Result<Value> {
        self.run.control("lifecycle", Value::Null)
    }

    /// No window socket is bound without draked, and the windows of one
    /// process share its validation socket: terminating the processes ends
    /// every window and the bus.
    fn stop(&mut self) {
        for process in self.run.processes.iter_mut().rev() {
            process.terminate();
        }
    }
}

fn daemon_cmd(socket: &Path, binary: &Path, command: Value) -> Result<Value> {
    let request = with(json!({"cmd": "Cmd"}), "command", command)?;
    let reply = daemon_exchange(socket, binary, request)?;
    require(reply["kind"] == "cmd", format!("daemon reply: {reply}"))?;
    Ok(reply["result"].clone())
}

/// Waits for the first line `dbus-daemon --print-address=1` writes.
fn bus_address(log: &Path) -> Result<String> {
    let address = wait("private session bus address", DEFAULT_WAIT, || {
        let output = fs::read_to_string(log).unwrap_or_default();
        Ok(output
            .split_once('\n')
            .map(|(line, _)| line.trim().to_owned()))
    })?;
    require(!address.is_empty(), "private session bus did not start")?;
    Ok(address)
}

/// One scenario: a private root, the processes (with `draked` when `daemon`),
/// then `scenario`; the processes are stopped whatever it returned.
fn session(
    name: &str,
    daemon: bool,
    config: Option<&str>,
    scenario: impl FnOnce(&mut FileManager) -> Result<()>,
) {
    if let Err(error) = run_session(name, daemon, config, scenario) {
        panic!("{name}: {error}");
    }
}

fn run_session(
    name: &str,
    daemon: bool,
    config: Option<&str>,
    scenario: impl FnOnce(&mut FileManager) -> Result<()>,
) -> Result<()> {
    require_wayland()?;
    let binaries = binaries!()?;
    let root = evidence_root("drake-window-identity-")?;
    let mut run = Run::new(&root, &binaries)?;
    if !daemon {
        run.daemon_binary = None;
    }
    if let Some(config) = config {
        let file = root.join("config/drake/drake.toml");
        fs::create_dir_all(file.parent().unwrap_or(&root))?;
        fs::write(file, config)?;
    }
    println!("evidence {name} {}", root.display());
    let mut manager = FileManager {
        run,
        binaries,
        windows: 0,
    };
    let outcome = manager.start().and_then(|()| scenario(&mut manager));
    manager.stop();
    finish_evidence(&root, outcome)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `file://` URI of an absolute path: every byte but unreserved characters
/// and `/` percent-encoded.
fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

fn int(value: &Value, what: &str) -> Result<i64> {
    value
        .as_i64()
        .ok_or_else(|| Error::Json(format!("{what} is not an integer: {value}")))
}

/// The `ever` count of component `name`, 0 for one never built.
fn ever(components: &Value, name: &str) -> Result<i64> {
    components
        .get(name)
        .map_or(Ok(0), |c| int(&c["ever"], "component ever"))
}

fn folder_name(cwd: &Value) -> Result<String> {
    Ok(Path::new(text(cwd, "cwd")?)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned()))
}

/// The first window's mapped effect rows after [`SETTLE`] of quiet.
fn first_window_rows(fm: &mut FileManager) -> Result<Value> {
    std::thread::sleep(SETTLE);
    Ok(fm.run.inspect()?["effect_rows"].clone())
}

/// The compositor's ids of the Drake windows of process `pid`.
fn sway_windows(pid: u32) -> Result<Vec<u64>> {
    fn walk(node: &Value, pid: u32, found: &mut Vec<u64>) {
        if node["pid"].as_u64() == Some(u64::from(pid)) && node["app_id"] == "org.drake.Drake" {
            if let Some(id) = node["id"].as_u64() {
                found.push(id);
            }
        }
        for key in ["nodes", "floating_nodes"] {
            for child in node[key].as_array().into_iter().flatten() {
                walk(child, pid, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(&sway_tree()?, pid, &mut found);
    Ok(found)
}

/// Closes the `index`-th window of the drake process (creation order)
/// through the compositor.
fn close_window(fm: &mut FileManager, index: usize) -> Result<()> {
    let pid = fm.app_pid()?;
    let mut found = sway_windows(pid)?;
    found.sort_unstable();
    require(
        found.len() > index,
        format!("expected more than {index} windows, sway shows {found:?}"),
    )?;
    swaymsg(&[&format!("[con_id={}]", found[index]), "kill"])?;
    wait_until("window closed", DEFAULT_WAIT, || {
        Ok(sway_windows(pid)?.len() == found.len() - 1)
    })?;
    fm.run.record(
        "closed-window",
        json!({"con_id": found[index], "remaining": found.len() - 1}),
    )
}

fn unowned_completions(fm: &FileManager) -> Result<usize> {
    let log = fm.run.root.join("home/.local/state/drake/drake.log");
    match fs::read(&log) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes)
            .matches("no window owns it")
            .count()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

/// Every copy of the first window's id is the same, final id 1.
fn check_identity(fm: &mut FileManager) -> Result<()> {
    let identity = fm.run.inspect()?["identity"].clone();
    fm.run.record("identity", json!({"identity": identity}))?;
    require(truthy(&identity), "build lacks the identity inspection")?;
    let copies: BTreeSet<String> = identity
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_null())
        .map(|(_, v)| v.to_string())
        .collect();
    require(
        copies.len() == 1 && copies.contains("1"),
        format!("first window id copies disagree or are not 1: {identity}"),
    )
}

/// Sends a command straight to the own socket of window `local_id`.
fn window_cmd(fm: &mut FileManager, local_id: u64, command: &Value) -> Result<Value> {
    let pid = fm.app_pid()?;
    let (prefix, suffix) = (format!("window-{pid}-"), format!("-{local_id}.sock"));
    let dir = fm.run.root.join("runtime/drake");
    let mut socks = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.len() >= prefix.len() + suffix.len()
            && name.starts_with(&prefix)
            && name.ends_with(&suffix)
        {
            socks.push(dir.join(name));
        }
    }
    require(
        socks.len() == 1,
        format!("window {local_id} socket: {socks:?}"),
    )?;
    exchange(&socks[0], command)
}

/// Clicks the button labelled `label`; `false` while there is none.
fn click(fm: &mut FileManager, label: &str) -> Result<bool> {
    match fm.run.control("click-label", json!({"label": label})) {
        Ok(_) => Ok(true),
        Err(Error::Assertion(_)) => Ok(false),
        Err(other) => Err(other),
    }
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_rows() {
    session("rows", false, None, |fm| {
        let mut folders = Vec::new();
        for name in ["w1", "w2", "w3"] {
            let folder = fm.run.root.join(name);
            fs::create_dir(&folder)?;
            fs::write(
                folder.join(format!("{name}.txt")),
                format!("{name} fixture\n"),
            )?;
            folders.push(folder);
        }

        fm.first_show(&folders[0])?;
        let validation = fm.run.validation.clone();
        wait_until(
            "validation socket of the first window",
            DEFAULT_WAIT,
            || Ok(validation.exists()),
        )?;
        wait_until("first window mapped and listed", DEFAULT_WAIT, || {
            Ok(truthy(&fm.run.inspect()?["mapped"]) && truthy(&fm.run.last["paths"]))
        })?;
        let rows = first_window_rows(fm)?;
        fm.run.record("one-window", json!({"effect_rows": rows}))?;
        require(
            !truthy(&rows),
            format!("first window shows rows with one window open: {rows}"),
        )?;
        check_identity(fm)?;

        for (count, folder) in (2..).zip(&folders[1..]) {
            fm.show(folder)?;
            let rows = first_window_rows(fm)?;
            fm.run
                .record("after-open", json!({"windows": count, "effect_rows": rows}))?;
            require(
                !truthy(&rows),
                format!("first window shows rows after window {count} opened: {rows}"),
            )?;
            check_identity(fm)?;
        }

        // Close the second window, open a fourth, then let the first one
        // work: every completion of its effects must still find it, and its
        // status messages must still reach it.
        close_window(fm, 1)?;
        let fourth = fm.run.root.join("w4");
        fs::create_dir(&fourth)?;
        fm.show(&fourth)?;
        std::thread::sleep(SETTLE);
        let before = unowned_completions(fm)?;
        let second = path_text(&folders[1]);
        fm.run
            .control("path", json!({"text": format!("{second}/")}))?;
        wait_until("first window navigated", SECONDS_10, || {
            Ok(fm.run.inspect()?["model_path"] == second.as_str() && truthy(&fm.run.last["paths"]))
        })?;
        let rows = first_window_rows(fm)?;
        let after = unowned_completions(fm)?;
        fm.run.record(
            "after-close-and-reopen",
            json!({"effect_rows": rows, "unowned_before": before, "unowned_after": after}),
        )?;
        require(
            !truthy(&rows),
            format!("first window shows rows after close and reopen: {rows}"),
        )?;
        require(
            after == before,
            format!(
                "first window's completions found no owner: {} new",
                after.abs_diff(before)
            ),
        )?;
        check_identity(fm)?;

        // A failed navigation warns through the status router; the message
        // must land in the first window, which typed the path.
        let idle = fm.run.inspect()?["keys"]["status_text"].clone();
        let missing = fm.run.root.join("does-not-exist");
        fm.run
            .control("path", json!({"text": path_text(&missing)}))?;
        wait_until("status message in the first window", SECONDS_10, || {
            let state = fm.run.inspect()?;
            Ok(truthy(&state["keys"]["status_message"]["active"])
                && state["keys"]["status_text"] != idle)
        })?;
        let shown = fm.run.last["keys"]["status_text"].clone();
        fm.run
            .record("status-message", json!({"idle": idle, "text": shown}))
    });
}

/// Windows opened back to back on one folder each fill their own rows.
fn same_folder(fm: &mut FileManager, windows: u64) -> Result<()> {
    let folder = fm.run.root.join("many");
    fs::create_dir(&folder)?;
    for i in 0..120 {
        fs::write(folder.join(format!("f{i:03}.txt")), "x".repeat(i))?;
    }
    fm.first_show(&folder)?;
    for _ in 0..windows - 1 {
        fm.show(&folder)?;
    }
    let validation = fm.run.validation.clone();
    wait_until(
        "validation socket of the first window",
        DEFAULT_WAIT,
        || Ok(validation.exists()),
    )?;
    wait_until("first window listed", DEFAULT_WAIT, || {
        Ok(truthy(&fm.run.inspect()?["mapped"])
            && fm.run.last["paths"].as_array().map(Vec::len) == Some(120))
    })?;
    std::thread::sleep(SETTLE);
    let loaded = fm.run.inspect()?["meta_loaded"].clone();
    let listed = array(&fm.run.last["paths"], "paths")?.len();
    fm.run.record(
        "same-folder",
        json!({"windows": windows, "meta_loaded": loaded, "listed": listed}),
    )?;
    require(
        loaded == 120,
        format!("{windows} windows on one folder: window 1 filled {loaded}/120 sizes"),
    )
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_same_folder_two_windows() {
    session("same-folder", false, None, |fm| same_folder(fm, 2));
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_same_folder_three_windows() {
    session("same-folder", false, None, |fm| same_folder(fm, 3));
}

/// Two windows of one process, registered with draked: closing one by its
/// public id closes exactly that window, and the other keeps working.
fn daemon_close(fm: &mut FileManager, close_first: bool) -> Result<()> {
    let mut folders = Vec::new();
    for name in ["d1", "d2"] {
        let folder = fm.run.root.join(name);
        fs::create_dir(&folder)?;
        fs::write(folder.join(format!("{name}.txt")), format!("{name}\n"))?;
        folders.push(folder);
    }
    fm.first_show(&folders[0])?;
    wait_until("first window registered", DEFAULT_WAIT, || {
        Ok(fm.listed()?.len() == 1)
    })?;
    fm.show(&folders[1])?;
    wait_until("second window registered", DEFAULT_WAIT, || {
        Ok(fm.listed()?.len() == 2)
    })?;
    let ids = fm.listed()?;
    let mut place = BTreeMap::new();
    for &public in &ids {
        let snap = fm.daemon_cmd(json!({"op": "snapshot", "window_id": public}))?;
        require(snap["result"] == "state", format!("snapshot: {snap}"))?;
        require(
            snap["snapshot"]["window_id"] == public,
            format!(
                "snapshot reports {}, the daemon id is {public}",
                snap["snapshot"]["window_id"]
            ),
        )?;
        place.insert(folder_name(&snap["snapshot"]["cwd"])?, public);
    }
    require(
        place.keys().map(String::as_str).eq(["d1", "d2"]),
        format!("windows show {place:?}"),
    )?;
    let (gone, kept) = if close_first {
        ("d1", "d2")
    } else {
        ("d2", "d1")
    };
    let (gone_id, kept_id) = (place[gone], place[kept]);
    fm.run.record(
        "daemon-windows",
        json!({"ids": ids, "where": place, "closing": gone}),
    )?;
    let result = fm.daemon_cmd(json!({"op": "close_window", "window_id": gone_id}))?;
    require(result["result"] == "ok", format!("close: {result}"))?;
    let pid = fm.app_pid()?;
    wait_until("exactly one window left", SECONDS_10, || {
        Ok(sway_windows(pid)?.len() == 1)
    })?;
    let snap = fm.daemon_cmd(json!({"op": "snapshot", "window_id": kept_id}))?;
    require(
        folder_name(&snap["snapshot"]["cwd"])? == kept,
        format!("the wrong window closed: {snap}"),
    )?;
    // Teardown at the accepted close ends the closed window's registration
    // and socket; its public id names nothing and does not fall back to
    // another.
    wait_until(&format!("only {kept} stays registered"), SECONDS_10, || {
        Ok(fm.listed()? == [kept_id])
    })?;
    let dir = fm.run.root.join("runtime/drake");
    let socks = || -> Result<Vec<String>> {
        let prefix = format!("window-{pid}-");
        let mut names = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix)
                && Path::new(&name).extension().is_some_and(|e| e == "sock")
            {
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    };
    wait_until(
        "the closed window's socket file is gone",
        SECONDS_10,
        || Ok(socks()?.len() == 1),
    )?;
    let stale = fm.daemon_cmd(json!({"op": "snapshot", "window_id": gone_id}))?;
    require(
        stale["result"] == "error",
        format!("a closed window's id still answered: {stale}"),
    )?;
    let mut record = json!({"closed": gone, "kept": kept, "listed": fm.listed()?,
                            "sockets": socks()?, "stale": stale});
    if !close_first {
        // The validation socket belongs to the first window (d1), so the
        // object count is readable when d2 is the one closed.
        wait_until("the closed window is freed", SECONDS_10, || {
            Ok(fm.run.inspect()?["windows"]["reachable"] == 1)
        })?;
        record["windows"] = fm.run.last["windows"].clone();
    }
    fm.run.record("daemon-close", record)
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_daemon_close_first() {
    session("daemon-close", true, None, |fm| daemon_close(fm, true));
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_daemon_close_second() {
    session("daemon-close", true, None, |fm| daemon_close(fm, false));
}

/// Two `OpenWindow` requests at once each return their own window.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_concurrent_open() {
    session("concurrent-open", true, None, |fm| {
        let mut folders = Vec::new();
        for name in ["o1", "o2"] {
            let folder = fm.run.root.join(name);
            fs::create_dir(&folder)?;
            folders.push(folder);
        }
        let (sender, receiver) = mpsc::channel();
        let mut threads = Vec::new();
        for folder in &folders {
            let (socket, binary) = (fm.run.daemon_socket(), fm.run.binary.clone());
            let name = folder
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let command = json!({"op": "open_window", "path": path_text(folder)});
            let sender = sender.clone();
            threads.push(std::thread::spawn(move || {
                let _ = sender.send((name, daemon_cmd(&socket, &binary, command)));
            }));
        }
        drop(sender);
        let mut replies = BTreeMap::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while replies.len() < folders.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok((name, reply)) = receiver.recv_timeout(left) else {
                break;
            };
            replies.insert(name, reply?);
        }
        for thread in threads {
            let _ = thread.join();
        }
        fm.run
            .record("concurrent-open", json!({"replies": replies}))?;
        for (name, reply) in &replies {
            require(
                reply["result"] == "window_id",
                format!("open {name}: {reply}"),
            )?;
            fm.daemon_cmd(json!({"op": "snapshot", "window_id": reply["id"]}))?;
            wait_until(
                &format!("open_window({name}) returned the window showing {name}"),
                SECONDS_10,
                || {
                    let snap =
                        fm.daemon_cmd(json!({"op": "snapshot", "window_id": reply["id"]}))?;
                    Ok(folder_name(&snap["snapshot"]["cwd"])? == *name)
                },
            )?;
        }
        let (Some(o1), Some(o2)) = (replies.get("o1"), replies.get("o2")) else {
            return Err(Error::Assertion(format!(
                "an open returned no reply: {replies:?}"
            )));
        };
        require(
            o1["id"] != o2["id"],
            format!("both opens returned one id: {replies:?}"),
        )?;
        for reply in replies.values() {
            fm.daemon_cmd(json!({"op": "close_window", "window_id": reply["id"]}))?;
        }
        Ok(())
    });
}

/// How the job of [`close_with_job`] is held.
enum Held<'a> {
    /// Two files in one trash batch, the child held after the first and
    /// before its check of the second.
    Trash,
    /// A transfer into hangfs whose write blocks.
    Copy(&'a mut Hangfs),
}

/// The window with a pending job closes ("Close & cancel"): the window is
/// freed while the job is still pending, its parked core folds the job's end
/// and releases the write lock, and the other window keeps working.
///
/// `Held::Trash`: the job is pending with one file trashed (`trash-hold
/// lstat2:1`). The close cancels it; released, the child reads the stop
/// before the second file: the first stays trashed, the second stays where it
/// is. The scenario's config raises the child's stall watchdog so the hold is
/// not mistaken for a stall.
/// `Held::Copy`: cancellation is requested, so the expected end is the
/// rollback: no partial destination.
fn close_with_job(fm: &mut FileManager, mut held: Held<'_>) -> Result<()> {
    let variant = match held {
        Held::Trash => "trash",
        Held::Copy(_) => "copy",
    };
    let (d1, d2) = (fm.run.root.join("j1"), fm.run.root.join("j2"));
    fs::create_dir(&d1)?;
    fs::create_dir(&d2)?;
    fm.first_show(&d1)?;
    wait_until("first window registered", DEFAULT_WAIT, || {
        Ok(fm.listed()?.len() == 1)
    })?;
    fm.show(&d2)?;
    wait_until("second window registered", DEFAULT_WAIT, || {
        Ok(fm.listed()?.len() == 2)
    })?;
    let trashed = d1.join("doomed.txt");
    let release = fm.run.root.join("trash-release");
    let (started, target) = match &mut held {
        Held::Trash => {
            let target = d1.join("spared.txt");
            fs::write(&trashed, "trash me\n")?;
            fs::write(&target, "keep me\n")?;
            fm.run.control(
                "trash-hold",
                json!({"hold": format!("lstat2:1@{}", release.display())}),
            )?;
            let started = window_cmd(
                fm,
                1,
                &json!({"op": "trash", "paths": [path_text(&trashed), path_text(&target)]}),
            )?;
            (started, target)
        }
        Held::Copy(hangfs) => {
            let source = d1.join("big.bin");
            fs::write(&source, vec![0_u8; 4 * 1024 * 1024])?;
            hangfs.arm()?;
            let target = hangfs.mount.join("big.bin");
            let started = window_cmd(
                fm,
                1,
                &json!({"op": "copy", "sources": [path_text(&source)],
                        "destination": path_text(&hangfs.mount)}),
            )?;
            (started, target)
        }
    };
    require(
        started["result"] == "job_started",
        format!("job did not start: {started}"),
    )?;
    match &held {
        Held::Trash => wait_until("trash held before its second file", DEFAULT_WAIT, || {
            Ok(!trashed.exists() && target.exists())
        })?,
        Held::Copy(hangfs) => hangfs.reached()?,
    }
    // Close window 1 through its own socket; it has a job, so it asks.
    window_cmd(fm, 1, &json!({"op": "close_window", "window_id": 1}))?;
    wait_until("close dialog confirmed", SECONDS_10, || {
        click(fm, "Close & cancel jobs")
    })?;
    // While the job is still pending: window 1 is gone and freed, its core
    // parked.
    wait_until(
        "closed window freed while its job is pending",
        SECONDS_10,
        || Ok(fm.lifecycle()?["reachable"] == 1),
    )?;
    let lifecycle = fm.lifecycle()?;
    require(
        lifecycle["parked_cores"] == 1,
        format!("core not parked: {lifecycle}"),
    )?;
    wait_until("closed window unregistered", SECONDS_10, || {
        Ok(fm.listed()?.len() == 1)
    })?;
    let listed = fm.listed()?;
    fm.run.record(
        "close-with-job-pending",
        json!({"variant": variant, "lifecycle": lifecycle, "listed": listed}),
    )?;
    // The other window keeps working.
    let kept = fm.listed()?[0];
    let snap = fm.daemon_cmd(json!({"op": "snapshot", "window_id": kept}))?;
    require(
        folder_name(&snap["snapshot"]["cwd"])? == "j2",
        format!("other window: {snap}"),
    )?;
    // Let the job end; the parked core folds it and is released.
    match &held {
        Held::Trash => fs::write(&release, "")?,
        Held::Copy(hangfs) => hangfs.release(),
    }
    wait_until(
        "parked core released after the job",
        Duration::from_secs(45),
        || Ok(fm.lifecycle()?["parked_cores"] == 0),
    )?;
    match &held {
        Held::Trash => {
            require(!trashed.exists(), "the first file came back")?;
            require(
                fs::read(&target)? == b"keep me\n",
                "the cancel did not stop before the second file",
            )?;
        }
        Held::Copy(_) => wait_until(
            "cancelled copy rolled back its destination",
            Duration::from_secs(30),
            || Ok(!target.exists()),
        )?,
    }
    // The write lock is free: the other window may act on the same path.
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&target, "again\n")?;
    let again = window_cmd(
        fm,
        2,
        &json!({"op": "trash", "paths": [path_text(&target)]}),
    )?;
    require(
        again["result"] == "job_started",
        format!("write lock still held: {again}"),
    )?;
    let lifecycle = fm.lifecycle()?;
    fm.run.record(
        "close-with-job-done",
        json!({"variant": variant, "lifecycle": lifecycle, "again": again}),
    )
}

/// A held trash child sends no progress; the default stall watchdog (4 s)
/// would end the job before the scenario does.
const CLOSE_WITH_JOB_CONFIG: &str = "[timeouts]\nmutate_ms = 120000\n";

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_close_with_job_trash() {
    session("close-with-job", true, Some(CLOSE_WITH_JOB_CONFIG), |fm| {
        close_with_job(fm, Held::Trash)
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_close_with_job_copy() {
    session("close-with-job", true, Some(CLOSE_WITH_JOB_CONFIG), |fm| {
        let hang_root = fm.run.root.join("hangfs");
        fs::create_dir(&hang_root)?;
        let mut hangfs = Hangfs::with_threshold(&hang_root, &fm.binaries, Some("1"))?;
        let outcome = close_with_job(fm, Held::Copy(&mut hangfs));
        outcome.and(hangfs.stop())
    });
}

/// The `file://` form the bookmarks file stores: every character but
/// alphanumerics and `/-_.~` as `%XX` of its code point.
fn bookmark_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for c in path.to_string_lossy().chars() {
        if c.is_alphanumeric() || "/-_.~".contains(c) {
            uri.push(c);
        } else {
            let _ = write!(uri, "%{:02X}", u32::from(c));
        }
    }
    uri
}

fn favorites_contain(state: &Value, path: &Path) -> bool {
    let wanted = path_text(path);
    state["favorites"]
        .as_array()
        .is_some_and(|f| f.iter().any(|p| p.as_str() == Some(wanted.as_str())))
}

fn status_text(state: &Value) -> String {
    state["keys"]["status_text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Bookmark edits are bounded and never hang the queue; only confirmed
/// absence hides a bookmark.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_bookmarks() {
    session("bookmarks", false, None, |fm| {
        let root = fm.run.root.clone();
        let (present, missing) = (root.join("present"), root.join("missing"));
        fs::create_dir(&present)?;
        let closed_parent = root.join("closed");
        let denied = closed_parent.join("denied");
        fs::create_dir_all(&denied)?;
        let store = root.join("config/drake");
        fs::create_dir_all(&store)?;
        let file = store.join("bookmarks");
        let listed: String = [&present, &missing, &denied]
            .iter()
            .map(|p| bookmark_uri(p) + "\n")
            .collect();
        fs::write(&file, listed)?;
        fs::set_permissions(&closed_parent, fs::Permissions::from_mode(0o000))?;
        let outcome = (|| {
            fm.first_show(&root)?;
            let validation = fm.run.validation.clone();
            wait_until(
                "validation socket",
                DEFAULT_WAIT,
                || Ok(validation.exists()),
            )?;
            wait_until("favourites loaded", Duration::from_secs(15), || {
                Ok(truthy(&fm.run.inspect()?["mapped"]) && truthy(&fm.run.last["favorites"]))
            })?;
            let shown = fm.run.last["favorites"].clone();
            fm.run
                .record("bookmarks-load", json!({"favorites": shown}))?;
            require(
                favorites_contain(&fm.run.last, &present),
                format!("present bookmark hidden: {shown}"),
            )?;
            require(
                !favorites_contain(&fm.run.last, &missing),
                format!("missing bookmark shown: {shown}"),
            )?;
            require(
                favorites_contain(&fm.run.last, &denied),
                format!("a bookmark that cannot be checked was hidden: {shown}"),
            )?;

            // Another process holds the lock: the edit gives up and reports.
            let lock = File::options()
                .append(true)
                .create(true)
                .open(store.join("bookmarks.lock"))?;
            lock.lock()?;
            let blocked = root.join("blocked");
            fs::create_dir(&blocked)?;
            let before = fs::read(&file)?;
            fm.run.control(
                "bookmark",
                json!({"op": "add", "path": path_text(&blocked)}),
            )?;
            wait_until("a held lock is reported", Duration::from_secs(15), || {
                Ok(status_text(fm.run.inspect()?).contains("Couldn't save bookmark"))
            })?;
            require(
                fs::read(&file)? == before,
                "file changed while another process held the lock",
            )?;
            lock.unlock()?;
            drop(lock);
            // The queue moved on: the next edit runs.
            let after = root.join("after");
            fs::create_dir(&after)?;
            fm.run
                .control("bookmark", json!({"op": "add", "path": path_text(&after)}))?;
            wait_until("the next edit ran", Duration::from_secs(15), || {
                Ok(favorites_contain(fm.run.inspect()?, &after))
            })?;
            let (status, favorites) = (
                fm.run.last["keys"]["status_text"].clone(),
                fm.run.last["favorites"].clone(),
            );
            fm.run.record(
                "bookmarks-lock",
                json!({"status": status, "favorites": favorites}),
            )?;

            // A file that never answers (a FIFO nobody writes): the helper is
            // killed at its deadline, reaped, and the queue goes on.
            let saved = fs::read(&file)?;
            fs::remove_file(&file)?;
            rustix::fs::mknodat(
                rustix::fs::CWD,
                &file,
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::from_raw_mode(0o666),
                0,
            )
            .map_err(|e| Error::Io(e.into()))?;
            fm.run.control(
                "bookmark",
                json!({"op": "add", "path": path_text(&present.join("x"))}),
            )?;
            wait_until("a stuck helper times out", DEFAULT_WAIT, || {
                Ok(status_text(fm.run.inspect()?).contains("timed out"))
            })?;
            require(
                fs::metadata(&file)?.file_type().is_fifo(),
                "the stuck edit replaced the file",
            )?;
            // Once the killed helper is reaped, the sidebar reloads: its helper
            // opens the FIFO for reading, which lets a non-blocking writer in.
            let reloaded = root.join("reloaded");
            fs::create_dir(&reloaded)?;
            let mut fresh = saved.clone();
            fresh.extend_from_slice(format!("{}\n", bookmark_uri(&reloaded)).as_bytes());
            let mut writer = None;
            wait_until("the reload opened the bookmarks", DEFAULT_WAIT, || {
                writer = rustix::fs::open(
                    &file,
                    rustix::fs::OFlags::WRONLY
                        | rustix::fs::OFlags::NONBLOCK
                        | rustix::fs::OFlags::CLOEXEC,
                    rustix::fs::Mode::empty(),
                )
                .ok()
                .map(File::from);
                Ok(writer.is_some())
            })?;
            if let Some(mut writer) = writer {
                writer.write_all(&fresh)?;
            }
            wait_until("the reload shows the file", DEFAULT_WAIT, || {
                Ok(favorites_contain(fm.run.inspect()?, &reloaded))
            })?;
            fs::remove_file(&file)?;
            File::create(&file)?.write_all(&fresh)?;
            let last = root.join("last");
            fs::create_dir(&last)?;
            fm.run
                .control("bookmark", json!({"op": "add", "path": path_text(&last)}))?;
            wait_until(
                "edits work again after the timeout",
                Duration::from_secs(30),
                || Ok(favorites_contain(fm.run.inspect()?, &last)),
            )?;
            require(
                String::from_utf8_lossy(&fs::read(&file)?).contains(&bookmark_uri(&last)),
                "the last edit is not in the file",
            )?;
            let favorites = fm.run.last["favorites"].clone();
            fm.run
                .record("bookmarks-timeout", json!({"favorites": favorites}))
        })();
        let restored = fs::set_permissions(&closed_parent, fs::Permissions::from_mode(0o700));
        outcome.and(restored.map_err(Error::from))
    });
}

/// Every component a window built — including the lazily built ones — is
/// released with it. Window A (the validation window) opens a preview, the
/// preview find bar, path completion, the context menu, a dialog and a
/// rename, then closes; window B stays open so the process lives. Released
/// means: per component name, no more weak references upgrade than B built.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn window_identity_components() {
    session("components", true, None, |fm| {
        let (a_dir, b_dir) = (fm.run.root.join("a"), fm.run.root.join("b"));
        fs::create_dir(&a_dir)?;
        fs::create_dir(&b_dir)?;
        let notes = a_dir.join("notes.txt");
        fs::write(&notes, "findable text\n".repeat(20))?;
        fs::write(a_dir.join("other.txt"), "x\n")?;
        fm.first_show(&a_dir)?;
        let validation = fm.run.validation.clone();
        wait_until("validation socket of window A", DEFAULT_WAIT, || {
            Ok(validation.exists())
        })?;
        wait_until("window A listed", DEFAULT_WAIT, || {
            Ok(truthy(&fm.run.inspect()?["mapped"]) && truthy(&fm.run.last["paths"]))
        })?;
        wait_until("window A registered", DEFAULT_WAIT, || {
            Ok(fm.listed()?.len() == 1)
        })?;
        let only_a = fm.lifecycle()?["components"].clone();
        fm.show(&b_dir)?;
        wait_until("window B registered", DEFAULT_WAIT, || {
            Ok(fm.listed()?.len() == 2)
        })?;
        std::thread::sleep(SETTLE);
        let with_b = fm.lifecycle()?["components"].clone();
        let mut built_by_b = BTreeMap::new();
        for (name, counts) in with_b.as_object().into_iter().flatten() {
            built_by_b.insert(
                name.clone(),
                int(&counts["ever"], "component ever")? - ever(&only_a, name)?,
            );
        }

        let act = |fm: &mut FileManager, name: &str| -> Result<Value> {
            let reply = window_cmd(
                fm,
                1,
                &json!({"op": "action", "window_id": 1, "action": name}),
            )?;
            let scope = fm.run.inspect()?["keys"]["scope"].clone();
            fm.run.record(
                "action",
                json!({"action": name, "reply": reply, "scope": scope}),
            )?;
            Ok(reply)
        };
        let scope_is_menu = |fm: &mut FileManager| -> Result<bool> {
            Ok(fm.run.inspect()?["keys"]["scope"] == "menu")
        };
        // In the file view first: context menu, a dialog, a rename.
        fm.run
            .control("click", json!({"path": path_text(&notes)}))?;
        act(fm, "menu.context")?;
        wait_until("context menu open", SECONDS_10, || scope_is_menu(fm))?;
        act(fm, "menu.close")?;
        wait_until("context menu closed", SECONDS_10, || {
            Ok(!scope_is_menu(fm)?)
        })?;
        fm.run
            .control("present-surface", json!({"title": "lifecycle test"}))?;
        wait_until("dialog dismissed", SECONDS_10, || click(fm, "Cancel"))?;
        fm.run
            .control("click", json!({"path": path_text(&notes)}))?;
        act(fm, "file.rename")?;
        std::thread::sleep(Duration::from_millis(500));
        act(fm, "cancel")?;
        // Then the preview (its find bar is built with the panel) and path
        // completion, which moves focus to the header.
        act(fm, "preview.toggle")?;
        wait_until("preview shown", SECONDS_10, || {
            Ok(truthy(&fm.run.inspect()?["keys"]["preview_visible"]))
        })?;
        let root = path_text(&fm.run.root);
        fm.run
            .control("type", json!({"text": format!("{root}/")}))?;
        std::thread::sleep(Duration::from_millis(500));
        let a_text = path_text(&a_dir);
        fm.run.control("path", json!({"text": a_text}))?;
        wait_until("back in A", SECONDS_10, || {
            Ok(fm.run.inspect()?["model_path"] == a_text.as_str())
        })?;
        // Tabs: two opened, one closed onto the window's stack of closed
        // tabs. The closed tab keeps its state there for a reopen; closing
        // the window must free it with everything else.
        for _ in 0..4 {
            if fm.run.inspect()?["keys"]["scope"] == "file-view" {
                break;
            }
            act(fm, "region.next")?;
        }
        act(fm, "tab.new")?;
        act(fm, "tab.new")?;
        wait_until("two more tabs", SECONDS_10, || {
            Ok(fm.run.inspect()?["tabs"]["tabs"]
                .as_array()
                .is_some_and(|t| t.len() == 3))
        })?;
        act(fm, "tab.close")?;
        wait_until("one tab closed", SECONDS_10, || {
            Ok(fm.run.inspect()?["tabs"]["closed"] == 1)
        })?;
        // The closed tab keeps only its state on the stack: the tab, its
        // page and its views are freed while the window stays open.
        let b_tabs = built_by_b.get("tab").copied().unwrap_or(0);
        let b_pages = built_by_b.get("tab-page").copied().unwrap_or(0);
        wait_until(
            "the closed tab freed with the window open",
            SECONDS_10,
            || {
                let c = fm.lifecycle()?["components"].clone();
                Ok(int(&c["tab"]["reachable"], "tab reachable")? == 2 + b_tabs
                    && int(&c["tab-page"]["reachable"], "page reachable")? == 2 + b_pages)
            },
        )?;
        let exercised = fm.lifecycle()?["components"].clone();
        require(
            ever(&exercised, "tab")? >= ever(&only_a, "tab")? + 2,
            format!("the scenario did not build two tabs: {exercised}"),
        )?;
        fm.run.record(
            "components-exercised",
            json!({"components": exercised, "built_by_b": built_by_b}),
        )?;
        for lazy in ["menu", "dialog"] {
            require(
                ever(&exercised, lazy)? > ever(&only_a, lazy)?,
                format!("the scenario did not build a {lazy}: {exercised}"),
            )?;
        }

        window_cmd(fm, 1, &json!({"op": "close_window", "window_id": 1}))?;
        let released = |fm: &mut FileManager| -> Result<(bool, Value, BTreeMap<String, i64>)> {
            let now = fm.lifecycle()?;
            let mut over = BTreeMap::new();
            for (name, counts) in now["components"].as_object().into_iter().flatten() {
                let reachable = int(&counts["reachable"], "component reachable")?;
                if reachable > built_by_b.get(name).copied().unwrap_or(0) {
                    over.insert(name.clone(), reachable);
                }
            }
            Ok((now["reachable"] == 1 && over.is_empty(), now, over))
        };
        let deadline = Instant::now() + SECONDS_10;
        let (mut ok, mut now, mut over) = released(fm)?;
        while !ok && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(200));
            (ok, now, over) = released(fm)?;
        }
        fm.run.record(
            "components-after-close",
            json!({"components": now["components"], "windows": now["reachable"], "over": over}),
        )?;
        require(
            ok,
            format!(
                "components of the closed window still reachable: {over:?} (windows reachable: {})",
                now["reachable"]
            ),
        )
    });
}
