//! Opens and closes a `FileManager1` window N times and records, at settled
//! checkpoints, how many window objects survive and the process RSS.
//!
//! One `--file-manager1` process on a private session bus. `GSK_RENDERER` is
//! set to the chosen renderer; `GSK_DEBUG=renderer` logs GTK's actual choice
//! into `<root>/live/app-<renderer>.log`. Each cycle shows the run's private
//! `$HOME`, waits 1 s, closes the window through Sway, then waits until no
//! core is parked and RSS changed by < 64 KiB over 1 s, and prints one JSON
//! line `{cycle, live, reachable, ever, rss}` (also recorded as `cycle`).
//! It measures; it asserts nothing about the numbers.
//!
//! Run it with `cargo xtask test-wayland live_window_cycles`. Optional:
//! `DRAKE_WAYLAND_CYCLES` (default 20), `DRAKE_WAYLAND_RENDERER` (default
//! `cairo`, the renderer a headless compositor without GPU always has) and
//! `DRAKE_WAYLAND_WRAPPER`, whitespace-separated words that run the binary
//! under a tool (e.g. `heaptrack -o FILE`).

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use harness::{
    binaries, evidence_root, finish_evidence, json, output_with_timeout, require, require_wayland,
    sway_tree, swaymsg, wait, Error, Result, Run, DEFAULT_WAIT,
};
use serde_json::Value;

const ATTEMPT: Duration = Duration::from_secs(10);

fn setting(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn gdbus(run: &Run, args: &[&str]) -> Result<std::process::Output> {
    output_with_timeout(
        Command::new("gdbus")
            .args(["call", "--session"])
            .args(args)
            .env_clear()
            .envs(&run.env),
        ATTEMPT,
    )
}

/// Whether the `FileManager1` name has an owner on the private bus.
fn owned(run: &Run) -> Result<bool> {
    let output = gdbus(
        run,
        &[
            "--dest",
            "org.freedesktop.DBus",
            "--object-path",
            "/org/freedesktop/DBus",
            "--method",
            "org.freedesktop.DBus.NameHasOwner",
            "org.freedesktop.FileManager1",
        ],
    )?;
    Ok(String::from_utf8_lossy(&output.stdout).contains("true"))
}

/// The process that owns `FileManager1`: Drake itself, also under a wrapper.
fn owner_pid(run: &Run) -> Result<u32> {
    let output = gdbus(
        run,
        &[
            "--dest",
            "org.freedesktop.DBus",
            "--object-path",
            "/org/freedesktop/DBus",
            "--method",
            "org.freedesktop.DBus.GetConnectionUnixProcessID",
            "org.freedesktop.FileManager1",
        ],
    )?;
    require(
        output.status.success(),
        format!(
            "GetConnectionUnixProcessID: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    let reply = String::from_utf8_lossy(&output.stdout);
    reply
        .trim()
        .trim_matches(|c| matches!(c, '(' | ')' | ','))
        .split_whitespace()
        .last()
        .and_then(|pid| pid.parse().ok())
        .ok_or_else(|| Error::Json(format!("no process id in {reply:?}")))
}

/// Shows `home` in a new window, retrying while the service does not answer.
fn show(run: &Run, home: &str) -> Result<()> {
    let argument = format!("['file://{home}']");
    for _ in 0..100 {
        let output = gdbus(
            run,
            &[
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowFolders",
                &argument,
                "",
            ],
        )?;
        if output.status.success() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(Error::Assertion("FileManager1 never answered".into()))
}

/// The compositor's ids of every window of process `pid`.
fn windows(pid: u32) -> Result<Vec<u64>> {
    fn walk(node: &Value, pid: u32, found: &mut Vec<u64>) {
        if node["pid"].as_u64() == Some(u64::from(pid)) {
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

/// The resident set of `pid` in KiB.
fn rss(pid: u32) -> Result<i64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|kib| kib.parse().ok())
        .ok_or_else(|| Error::Json(format!("no VmRSS for {pid}")))
}

fn cycles(run: &mut Run, pid: &mut Option<u32>) -> Result<()> {
    let count: u32 = setting("DRAKE_WAYLAND_CYCLES", "20")
        .parse()
        .map_err(|e| Error::Assertion(format!("DRAKE_WAYLAND_CYCLES: {e}")))?;
    let renderer = setting("DRAKE_WAYLAND_RENDERER", "cairo");
    let wrapper: Vec<String> = std::env::var("DRAKE_WAYLAND_WRAPPER")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let live = run.root.join("live");
    fs::create_dir_all(&live)?;
    for (key, value) in [
        ("XDG_STATE_HOME", live.join("state").into_os_string()),
        ("DRAKE_LOG", "info".into()),
        ("GSK_RENDERER", OsString::from(&renderer)),
        ("GSK_DEBUG", "renderer".into()),
    ] {
        run.set_env(key, Some(&value));
    }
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
    let log = run.root.join("dbus.log");
    let address = wait("private session bus address", DEFAULT_WAIT, || {
        let output = fs::read_to_string(&log).unwrap_or_default();
        Ok(output
            .split_once('\n')
            .map(|(line, _)| line.trim().to_owned()))
    })?;
    require(!address.is_empty(), "private session bus did not start")?;
    run.set_env("DBUS_SESSION_BUS_ADDRESS", Some(OsStr::new(&address)));
    run.record(
        "settings",
        json!({"cycles": count, "renderer": renderer, "wrapper": wrapper}),
    )?;

    let binary = run.binary.clone().into_os_string();
    let argv: Vec<OsString> = wrapper
        .iter()
        .map(OsString::from)
        .chain([binary, "--file-manager1".into()])
        .collect();
    let index = run.spawn(argv, &format!("live/app-{renderer}"))?;
    run.app = Some(index);
    let mut is_owned = false;
    for _ in 0..200 {
        if owned(run)? {
            is_owned = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    require(is_owned, "the test build never owned FileManager1")?;
    let drake = owner_pid(run)?;
    *pid = Some(drake);
    let home = run
        .env
        .get(OsStr::new("HOME"))
        .map_or_else(String::new, |h| Path::new(h).to_string_lossy().into_owned());

    for cycle in 1..=count {
        show(run, &home)?;
        for _ in 0..100 {
            if !windows(drake)?.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // Let the listing, previews and git settle.
        std::thread::sleep(Duration::from_secs(1));
        let _ = swaymsg(&[&format!("[pid={drake}]"), "kill"]);
        for _ in 0..100 {
            if windows(drake)?.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // Checkpoint: no parked core, and RSS unchanged over 1 s.
        let mut last: Option<i64> = None;
        let mut lifecycle = Value::Null;
        let mut now = 0;
        for _ in 0..20 {
            lifecycle = run.control("lifecycle", Value::Null)?;
            now = rss(drake)?;
            if lifecycle["parked_cores"] == 0 && last.is_some_and(|last| (now - last).abs() < 64) {
                break;
            }
            last = Some(now);
            std::thread::sleep(Duration::from_secs(1));
        }
        let line = json!({"cycle": cycle, "live": lifecycle["live"],
                          "reachable": lifecycle["reachable"], "ever": lifecycle["ever"],
                          "rss": now});
        println!("{line}");
        run.record("cycle", line)?;
    }
    Ok(())
}

/// Ends Drake itself (under a wrapper the spawned process is the wrapper),
/// lets the wrapper finish its output, then stops the bus.
fn stop(run: &mut Run, pid: Option<u32>) {
    let signalled = pid
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|pid| {
            rustix::process::kill_process(pid, rustix::process::Signal::TERM).is_ok()
        });
    if let Some(index) = run.app {
        let app = &mut run.processes[index];
        if !signalled {
            let _ = app.signal(rustix::process::Signal::TERM);
        }
        if app.wait(Duration::from_secs(120)).is_err() {
            let _ = app.child.kill();
            let _ = app.wait(Duration::from_secs(10));
        }
    }
    for process in run.processes.iter_mut().rev() {
        process.terminate();
    }
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn live_window_cycles() {
    let outcome = (|| {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root("drake-live-window-cycles-")?;
        let mut run = Run::new(&root, &binaries)?;
        let mut pid = None;
        let outcome = cycles(&mut run, &mut pid);
        stop(&mut run, pid);
        finish_evidence(&root, outcome)
    })();
    if let Err(error) = outcome {
        panic!("live-window-cycles: {error}");
    }
}
