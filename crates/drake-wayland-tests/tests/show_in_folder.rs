//! "Show in folder" from other programs (`org.freedesktop.FileManager1` on a
//! private session bus) with and without `draked`: with `draked` and a window
//! open, the call opens the folder as a new tab of that window and selects
//! the file; without `draked`, or with no window open, `drake
//! --file-manager1` opens a window of its own. Run them with
//! `cargo xtask test-wayland show_in_folder`. Evidence is kept at the printed
//! path.

mod bindings_support;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use bindings_support::{file_uri, selected};
use harness::{
    binaries, evidence_root, finish_evidence, json, output_with_timeout, require, require_wayland,
    sway_tree, wait_until, Error, Result, Run, DEFAULT_WAIT,
};
use serde_json::Value;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// The compositor's Drake windows of process `pid`.
fn windows_of(pid: u32) -> Result<usize> {
    fn walk(node: &Value, pid: u32, found: &mut usize) {
        if node["pid"].as_u64() == Some(u64::from(pid)) && node["app_id"] == "org.drake.Drake" {
            *found += 1;
        }
        for key in ["nodes", "floating_nodes"] {
            for child in node[key].as_array().into_iter().flatten() {
                walk(child, pid, found);
            }
        }
    }
    let mut found = 0;
    walk(&sway_tree()?, pid, &mut found);
    Ok(found)
}

/// Starts a private session bus and points the run's environment at it.
/// Returns the bus's stdout, which must stay open while the bus runs.
fn start_bus(run: &mut Run) -> Result<std::process::ChildStdout> {
    let mut bus = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
        .env_clear()
        .envs(&run.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = bus.stdout.take();
    run.adopt(bus, "dbus");
    let stdout = stdout.ok_or_else(|| Error::Assertion("dbus-daemon has no stdout".into()))?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let read = reader.read_line(&mut line);
        let _ = sender.send(read.map(|_| (line, reader.into_inner())));
    });
    let (address, stdout) = receiver
        .recv_timeout(secs(10))
        .map_err(|_| Error::Timeout("private session bus address".into()))??;
    let address = address.trim().to_owned();
    require(!address.is_empty(), "private session bus did not start")?;
    run.set_env("DBUS_SESSION_BUS_ADDRESS", Some(address.as_ref()));
    Ok(stdout)
}

/// Starts `drake --debug --file-manager1` with `env`, logging to `fm1.log`.
fn start_service(run: &mut Run, env: &BTreeMap<OsString, OsString>) -> Result<usize> {
    let binary = run.binary.clone();
    run.spawn_with_env(
        [
            binary.as_os_str(),
            "--debug".as_ref(),
            "--file-manager1".as_ref(),
        ],
        "fm1",
        env,
    )
}

/// `method([uri of path], "")` on the private session bus.
fn call(env: &BTreeMap<OsString, OsString>, method: &str, path: &Path) -> Result<Output> {
    output_with_timeout(
        Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
            ])
            .args(["--object-path", "/org/freedesktop/FileManager1"])
            .args([
                "--method",
                &format!("org.freedesktop.FileManager1.{method}"),
            ])
            .arg(format!("['{}']", file_uri(path)))
            .arg("")
            .env_clear()
            .envs(env),
        secs(10),
    )
}

/// Calls `method` until the service owns its name and answers.
fn call_when_served(env: &BTreeMap<OsString, OsString>, method: &str, path: &Path) -> Result<()> {
    wait_until(
        "FileManager1 service on the private bus",
        DEFAULT_WAIT,
        || Ok(call(env, method, path)?.status.success()),
    )
}

/// The log of `name`: `draked` writes its own (`daemon.log`); the service
/// writes Drake's log file, which it shares with the window under test.
fn log_text(run: &Run, name: &str) -> String {
    let path = match name {
        "fm1" => run.root.join("home/.local/state/drake/drake.log"),
        other => run.root.join(format!("{other}.log")),
    };
    fs::read(path).map_or_else(
        |_| String::new(),
        |bytes| String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// Waits until the log of `name` holds `needle`.
fn logged(run: &Run, name: &str, needle: &str) -> Result<()> {
    wait_until(&format!("{name} logs {needle:?}"), DEFAULT_WAIT, || {
        Ok(log_text(run, name).contains(needle))
    })
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// One run under a fresh evidence root: `scenario` gets the run and the
/// private bus; everything is stopped afterwards, also on failure.
fn session(name: &str, scenario: impl FnOnce(&mut Run) -> Result<()>) {
    let outcome = (|| -> Result<()> {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root(&format!("drake-{name}-"))?;
        let mut run = Run::new(&root, &binaries)?;
        let mut bus = None;
        let outcome = (|| {
            bus = Some(start_bus(&mut run)?);
            scenario(&mut run)?;
            run.record("PASS", json!({"scenario": name}))
        })();
        if let Err(error) = &outcome {
            let _ = run.record("FAIL", json!({"error": error.to_string()}));
        }
        run.stop();
        for process in run.processes.iter_mut().rev() {
            process.terminate();
        }
        drop(bus);
        finish_evidence(&root, outcome)
    })();
    if let Err(error) = outcome {
        panic!("{name}: {error}");
    }
}

/// With `draked` and a window open, `ShowItems` opens the file's folder as
/// a new tab of that window, active, with the file selected; the service
/// opens no window. `ShowFolders` then adds the folder itself as a tab.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn show_in_folder_routes_into_the_open_window() {
    session("fm1-routed", |run| {
        run.start()?;
        require(
            run.inspect()?["tabs"]["tabs"]
                .as_array()
                .map_or(0, Vec::len)
                == 1,
            "one tab at start",
        )?;
        let mut env = run.env.clone();
        env.remove(&OsString::from("DRAKE_WAYLAND_TEST_SOCKET"));
        let service = start_service(run, &env)?;
        let service_pid = run.processes[service].pid();
        let b = run.b.clone();
        call_when_served(&env, "ShowItems", &b.join("B-only.txt"))?;
        wait_until(
            "the window opened B as a second, active tab",
            DEFAULT_WAIT,
            || {
                let tabs = run.inspect()?["tabs"].clone();
                Ok(tabs["tabs"].as_array().map_or(0, Vec::len) == 2
                    && tabs["active"] == 1
                    && tabs["tabs"][1]["path"] == text(&b).as_str())
            },
        )?;
        wait_until("B-only.txt is selected", DEFAULT_WAIT, || {
            Ok(selected(run)? == ["B-only.txt"])
        })?;
        logged(run, "fm1", "file-manager1: routed by draked as a new tab")?;
        logged(run, "daemon", "show in folder: the window opened the tab")?;
        require(
            !log_text(run, "fm1").contains("file-manager1: open"),
            "the service opened no window of its own",
        )?;
        require(windows_of(service_pid)? == 0, "the service shows no window")?;

        let dest = run.dest.clone();
        call(&env, "ShowFolders", &dest)?;
        wait_until(
            "ShowFolders adds the folder itself as a tab",
            DEFAULT_WAIT,
            || {
                let tabs = run.inspect()?["tabs"].clone();
                let active = tabs["active"]
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok());
                Ok(tabs["tabs"].as_array().map_or(0, Vec::len) == 3
                    && active.is_some_and(|i| tabs["tabs"][i]["path"] == text(&dest).as_str()))
            },
        )?;
        require(
            windows_of(service_pid)? == 0,
            "still no window of the service",
        )?;
        let tabs = run.inspect()?["tabs"].clone();
        run.record("fm1-routed", json!({"tabs": tabs}))
    });
}

/// Without `draked`, the service opens a window of its own on the file's
/// folder with the file selected, as before.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn show_in_folder_without_draked_opens_a_window() {
    session("fm1-standalone", |run| {
        let env = run.env.clone();
        let service = start_service(run, &env)?;
        run.app = Some(service);
        let pid = run.app_pid()?;
        let b = run.b.clone();
        call_when_served(&env, "ShowItems", &b.join("B-only.txt"))?;
        wait_until("the service's own window lists B", DEFAULT_WAIT, || {
            Ok(run.validation.exists() && run.inspect()?["model_path"] == text(&b).as_str())
        })?;
        wait_until("B-only.txt is selected", DEFAULT_WAIT, || {
            Ok(selected(run)? == ["B-only.txt"])
        })?;
        require(windows_of(pid)? == 1, "one window of the service")?;
        logged(run, "fm1", "draked is not running")?;
        logged(run, "fm1", "not routed; a new window opens")?;
        let tabs = run.inspect()?["tabs"].clone();
        run.record("fm1-standalone", json!({"tabs": tabs}))
    });
}

/// With `draked` but no window open, the first call opens a window of the
/// service; the next call goes into that window as a tab.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn show_in_folder_with_draked_and_no_window_opens_one() {
    session("fm1-no-window", |run| {
        run.start_daemon()?;
        let env = run.env.clone();
        let service = start_service(run, &env)?;
        run.app = Some(service);
        let pid = run.app_pid()?;
        let b = run.b.clone();
        call_when_served(&env, "ShowFolders", &b)?;
        wait_until("the service's own window lists B", DEFAULT_WAIT, || {
            Ok(run.validation.exists() && run.inspect()?["model_path"] == text(&b).as_str())
        })?;
        logged(run, "fm1", "draked: no drake window is open")?;
        logged(run, "daemon", "window registered")?;
        let dest = run.dest.clone();
        call(&env, "ShowFolders", &dest)?;
        wait_until(
            "the second call opens a tab in that window",
            DEFAULT_WAIT,
            || {
                let tabs = run.inspect()?["tabs"].clone();
                Ok(tabs["tabs"].as_array().map_or(0, Vec::len) == 2
                    && tabs["tabs"][1]["path"] == text(&dest).as_str())
            },
        )?;
        require(windows_of(pid)? == 1, "still one window")?;
        let tabs = run.inspect()?["tabs"].clone();
        run.record("fm1-no-window", json!({"tabs": tabs}))
    });
}
