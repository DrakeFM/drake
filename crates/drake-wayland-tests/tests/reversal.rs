//! Real-Wayland checks of long reversals: visible progress of a 2000 MiB undo
//! and redo, Cancel with a rendered compensation row, a window close that
//! holds the app until compensation ends, a reversal blocked in a hung
//! filesystem and its recovery after a restart, and instant reversals. Each
//! test is one session with its own fixtures; the transfer target is a private
//! hangfs mount (`fuse`) or a directory in the build directory's temporary
//! area (`local`). Run them with `cargo xtask test-wayland reversal_`.
//! Evidence (records, logs, screenshots, the synthetic data) is kept at the
//! printed path.

mod reversal_support;
#[path = "reversal_support/undo_running.rs"]
mod undo_running;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use harness::{
    array, binaries, evidence_root, finish_evidence, json, require, require_wayland, text, truthy,
    wait, wait_until, Error, Hangfs, Process, Result, Run, DEFAULT_WAIT,
};
use reversal_support::{digest, private_dir, write_random};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Packages,
    Blocked,
    Instant,
    Hold,
}

impl Case {
    fn name(self) -> &'static str {
        match self {
            Case::Packages => "packages",
            Case::Blocked => "blocked",
            Case::Instant => "instant",
            Case::Hold => "hold",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filesystem {
    Fuse,
    Local,
}

/// Where the transfers go.
enum Target {
    /// A private hangfs mount.
    Fuse(Hangfs),
    /// A directory under the build directory's temporary area, which the
    /// scenario requires to be another filesystem than the fixtures'. It never
    /// hangs, and its synthetic data is kept like the FUSE backing data.
    Local(PathBuf),
}

impl Target {
    fn mount(&self) -> &Path {
        match self {
            Target::Fuse(fs) => &fs.mount,
            Target::Local(dir) => dir,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Target::Fuse(_) => "Hangfs",
            Target::Local(_) => "LocalFilesystem",
        }
    }

    fn arm(&mut self) -> Result<()> {
        match self {
            Target::Fuse(fs) => fs.arm(),
            Target::Local(_) => Ok(()),
        }
    }

    fn release(&self) {
        if let Target::Fuse(fs) = self {
            fs.release();
        }
    }

    fn stop(&mut self) -> Result<()> {
        match self {
            Target::Fuse(fs) => fs.stop(),
            Target::Local(_) => Ok(()),
        }
    }
}

/// One session: fixtures, `draked` and one window, then (except for
/// `instant`) the transfer target; the case runs, and the session is torn
/// down whatever it returned.
fn session(case: Case, filesystem: Filesystem) {
    if let Err(error) = run_session(case, filesystem) {
        panic!("{}: {error}", case.name());
    }
}

fn run_session(case: Case, filesystem: Filesystem) -> Result<()> {
    require_wayland()?;
    let binaries = binaries!()?;
    let root = evidence_root("drake-p23-")?;
    let mut run = Run::new(&root, &binaries)?;
    let mut target = None;
    let outcome = (|| {
        run.start()?;
        if case != Case::Instant {
            match filesystem {
                Filesystem::Fuse => {
                    let fsroot = root.join("fuse");
                    fs::create_dir(&fsroot)?;
                    target = Some(Target::Fuse(Hangfs::new(&fsroot, &binaries)?));
                }
                Filesystem::Local => {
                    require(
                        matches!(case, Case::Packages | Case::Hold),
                        "blocked case requires FUSE",
                    )?;
                    let dir = private_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), "p23-target-")?;
                    run.record("local-filesystem", json!({"target": path_text(&dir)}))?;
                    target = Some(Target::Local(dir));
                }
            }
        }
        match (case, target.as_mut()) {
            (Case::Packages | Case::Hold, Some(target)) => {
                packages(&mut run, target, case == Case::Hold)?;
            }
            (Case::Blocked, Some(Target::Fuse(fs))) => blocked(&mut run, fs)?,
            (Case::Instant, None) => instant(&mut run)?,
            _ => return Err(Error::Assertion("no transfer target for the case".into())),
        }
        run.record("PASS", json!({"case": case.name()}))
    })();
    if let Err(error) = &outcome {
        let _ = run.record(
            "FAIL",
            json!({"case": case.name(), "error": error.to_string()}),
        );
    }
    if let Some(target) = &target {
        target.release();
    }
    run.stop();
    let stopped = target.as_mut().map_or(Ok(()), Target::stop);
    let outcome = outcome.and(stopped);
    if let (Ok(()), Some(Target::Local(dir))) = (&outcome, &target) {
        let _ = fs::remove_dir_all(dir);
    }
    finish_evidence(&root, outcome)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Fails unless `path` is a directory holding exactly the files of `expected`
/// (name to SHA-256).
fn check_tree(path: &Path, expected: &BTreeMap<String, String>) -> Result<()> {
    require(
        path.is_dir(),
        format!("missing directory: {}", path.display()),
    )?;
    let mut actual = BTreeMap::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        actual.insert(
            entry.file_name().to_string_lossy().into_owned(),
            digest(&entry.path())?,
        );
    }
    require(
        actual == *expected,
        format!("file names or hashes differ: {}", path.display()),
    )
}

/// Whether `path` is absent or an empty directory.
fn empty(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(true);
    }
    Ok(path.is_dir() && fs::read_dir(path)?.next().is_none())
}

fn log_text(run: &Run, name: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(run.root.join(name))?).into_owned())
}

/// The recovery journals of the session's jobs.
fn journals(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    match fs::read_dir(root.join("data/drake/jobs")) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path();
                if path.extension().is_some_and(|e| e == "journal") {
                    found.push(path);
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(found)
}

fn find<'a>(list: &'a Value, what: &str, id: &str) -> Result<Option<&'a Value>> {
    Ok(array(list, what)?.iter().find(|item| item["id"] == id))
}

/// Waits up to 120 s for job `id`'s row and, with a `threshold`, until the job
/// has scanned its sources and moved at least that fraction of its bytes with
/// a percentage counter shown; records every distinct counter seen and returns
/// the row. The job must not end first.
fn progress_until(run: &mut Run, id: &str, threshold: Option<f64>) -> Result<Value> {
    let mut seen: Vec<Value> = Vec::new();
    let row = wait(
        "visible transfer progress",
        Duration::from_secs(120),
        || {
            run.inspect()?;
            let job = find(&run.last["jobs"], "jobs", id)?.cloned();
            let row = find(&run.last["rows"], "rows", id)?.cloned();
            if let Some(row) = &row {
                if seen.last().is_none_or(|s| s["counter"] != row["counter"]) {
                    seen.push(json!({
                        "counter": row["counter"],
                        "fraction": row["fraction"],
                        "job": job.clone().unwrap_or(Value::Null),
                    }));
                }
            }
            require(
                !run.events.iter().any(|e| e["id"] == id),
                "job ended before observed progress",
            )?;
            let Some(threshold) = threshold else {
                return Ok(row);
            };
            let (Some(job), Some(row)) = (job, row) else {
                return Ok(None);
            };
            let total = job["total_bytes"].as_f64().unwrap_or(0.0);
            let ready = !truthy(&job["preparing"])
                && truthy(&job["scan_done"])
                && truthy(&job["total_bytes"])
                && job["bytes"].as_f64().unwrap_or(0.0) >= threshold * total
                && row["counter"].as_str().is_some_and(|c| c.contains('%'));
            Ok(ready.then_some(row))
        },
    )?;
    run.record("transfer-progress", json!({"id": id, "observations": seen}))?;
    Ok(row)
}

/// Releases the armed test gate; a gate already released or never armed, or an
/// app that already exited, is fine.
fn release_gate(run: &mut Run) {
    if !matches!(run.app().and_then(Process::poll), Ok(None)) {
        return;
    }
    let _ = run.control("release", Value::Null);
}

/// Clicks the button labelled `label`; false if the window has none.
fn try_click(run: &mut Run, label: &str) -> Result<bool> {
    match run.control("click-label", json!({"label": label})) {
        Ok(_) => Ok(true),
        Err(Error::Assertion(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Starts a `direction` reversal, lets it move 35 % of its bytes, presses its
/// Cancel once (later presses must find it disabled) and checks the rendered
/// compensation row while the `compensation` checkpoint holds it after its
/// first restored unit. Then either releases it and expects `cancelled` with
/// the history cursor unchanged, or (`close`) closes the window, confirms, and
/// expects the app to stay alive until compensation is released.
fn cancel_reversal(
    run: &mut Run,
    direction: &str,
    name: &str,
    width: u64,
    close: bool,
) -> Result<String> {
    let before = run.inspect()?["history_depth"].clone();
    run.arm("compensation")?;
    let held: Result<String> = (|| {
        let id = run.window_job(direction, Value::Null)?;
        progress_until(run, &id, Some(0.35))?;
        run.screenshot_sized(&format!("{name}-transfer"), width, 680)?;
        require(
            truthy(&run.control("cancel", json!({"id": id}))?["activated"]),
            "first click must activate",
        )?;
        for _ in 0..3 {
            require(
                !truthy(&run.control("cancel", json!({"id": id}))?["activated"]),
                "disabled cancel activated twice",
            )?;
        }
        let row = wait(
            "rendered compensation counter",
            Duration::from_secs(20),
            || {
                run.inspect()?;
                if let Some(terminal) = run.events.iter().find(|e| e["id"] == id.as_str()) {
                    return Err(Error::Assertion(format!(
                        "job ended before visible compensation: {terminal}"
                    )));
                }
                if !truthy(&run.last["gate"]["reached"]) {
                    return Ok(None);
                }
                Ok(array(&run.last["rows"], "rows")?
                    .iter()
                    .find(|r| {
                        r["id"] == id.as_str()
                            && r["view"] == "Cancelling"
                            && r["counter"]
                                .as_str()
                                .is_some_and(|c| c.chars().any(|ch| ch.is_ascii_digit()))
                    })
                    .cloned())
            },
        )?;
        let counter = text(&row["counter"], "counter")?;
        require(
            !counter.contains("left") && !counter.contains('%'),
            "transfer ETA leaked into compensation",
        )?;
        let widgets = array(&row["widgets"], "widgets")?;
        let buttons: Vec<&Value> = widgets
            .iter()
            .filter(|w| w["type"] == "GtkButton")
            .collect();
        require(
            !buttons.is_empty()
                && buttons
                    .iter()
                    .all(|w| truthy(&w["mapped"]) && !truthy(&w["sensitive"])),
            "cancel button state",
        )?;
        run.record(
            "compensation-row",
            json!({"id": id, "row": row, "history_before": before}),
        )?;
        run.screenshot_sized(&format!("{name}-compensation"), width, 680)?;
        run.inspect()?;
        let painted = find(&run.last["rows"], "rows", &id)?
            .ok_or_else(|| Error::Assertion(format!("compensation row {id} gone")))?
            .clone();
        // The counter's words may give way at this width, its numbers never.
        let shown = text(&painted["counter"], "counter")?.to_owned();
        let numbers = shown
            .split(|c: char| !c.is_ascii_digit())
            .filter(|n| !n.is_empty())
            .count();
        require(
            !truthy(&painted["counter_ellipsized"]) && numbers == 2,
            format!("compensation counter cut at {width} px: {painted}"),
        )?;
        run.record(
            &format!("{name}-counter"),
            json!({"width": width, "counter": shown}),
        )?;
        let painted_width = painted["width"].as_f64().unwrap_or(0.0);
        for widget in array(&painted["widgets"], "widgets")? {
            if widget["type"] == "GtkButton" {
                let x = widget["bounds"][0].as_f64().unwrap_or(-1.0);
                let button_width = widget["bounds"][2].as_f64().unwrap_or(0.0);
                require(
                    x >= 0.0 && x + button_width <= painted_width,
                    format!("cancel button clipped: {painted}"),
                )?;
            }
        }
        if close {
            // With draked running the last window would hand the undo over.
            run.stop_daemon()?;
            let window = run.window_id()?;
            run.command("close_window", json!({"window_id": window}))?;
            wait_until("close confirmation", DEFAULT_WAIT, || {
                try_click(run, "Close & cancel jobs")
            })?;
            wait_until("app hold deadline", DEFAULT_WAIT, || {
                Ok(log_text(run, "gui.log")?.contains("shutdown deadline started"))
            })?;
            require(
                run.app()?.poll()?.is_none(),
                "app exited while compensation was pending",
            )?;
            let pid = run.app_pid()?;
            run.record("app-hold-alive", json!({"pid": pid}))?;
            run.control("release", Value::Null)?;
            let status = run.app()?.wait(Duration::from_secs(50))?;
            let log = log_text(run, "gui.log")?;
            require(
                log.contains("releasing hold"),
                "hold did not release normally",
            )?;
            let returncode = status.code().or(status.signal().map(|s| -s));
            let lifecycle: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("hold") || line.contains("shutdown"))
                .collect();
            run.record(
                "app-hold-exit",
                json!({"returncode": returncode, "lifecycle": lifecycle}),
            )?;
        } else {
            run.control("release", Value::Null)?;
            run.terminal(&id, "cancelled")?;
            require(
                run.last["history_depth"] == before,
                "cancel moved history cursor",
            )?;
        }
        Ok(id)
    })();
    release_gate(run);
    let id = held?;
    let log = log_text(run, "gui.log")?;
    let clicks: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(id.as_str()) && line.contains("jobs-bar: cancel requested"))
        .collect();
    require(
        clicks.len() == 1,
        format!("expected exactly one GUI cancel: {clicks:?}"),
    )?;
    require(log.contains("reversal compensating"), "no compensation log")?;
    Ok(id)
}

/// Moves a folder of 40 random 50 MiB files to the target in one job, then
/// (`hold_only`) checks only the window close during compensation, or runs
/// undo and redo to completion, Cancel of an undo at two widths, Cancel of a
/// redo, and the close.
fn packages(run: &mut Run, fs: &mut Target, hold_only: bool) -> Result<()> {
    let source = run.a.join("p3-many");
    fs::create_dir(&source)?;
    let mut expected = BTreeMap::new();
    for i in 0..40 {
        let name = format!("f{i:02}-synthetic-random.bin");
        let path = source.join(&name);
        write_random(&path, 50)?;
        expected.insert(name, digest(&path)?);
    }
    let target = fs.mount().join("p3-many");
    let source_device = fs::metadata(&source)?.dev();
    let target_device = fs::metadata(fs.mount())?.dev();
    require(
        source_device != target_device,
        "fixture must cross filesystem boundary",
    )?;
    run.record(
        "fixture",
        json!({
            "files": 40,
            "bytes": 40 * 50 * 1024 * 1024,
            "hashes": expected,
            "source_device": source_device,
            "target_device": target_device,
        }),
    )?;
    fs.arm()?;
    let operands = [path_text(&source)];
    run.record(
        "transfer-shape",
        json!({"leaves": false, "operands": operands.len(), "filesystem": fs.kind()}),
    )?;
    let id = run.job(
        "move",
        json!({
            "sources": operands,
            "destination": path_text(fs.mount()),
            "conflict": "overwrite",
        }),
    )?;
    run.terminal(&id, "ok")?;
    check_tree(&target, &expected)?;
    require(empty(&source)?, "forward move left source")?;
    if hold_only {
        cancel_reversal(run, "undo", "B5-hold", 1600, true)?;
        check_tree(&target, &expected)?;
        require(empty(&source)?, "closed-window cancel left source remnants")?;
        return run.record("B5-pass", json!({"checksums": true}));
    }
    for direction in ["undo", "redo"] {
        let id = run.window_job(direction, Value::Null)?;
        progress_until(run, &id, Some(0.2))?;
        run.screenshot(&format!("A-{direction}"))?;
        run.terminal(&id, "ok")?;
        check_tree(
            if direction == "undo" {
                &source
            } else {
                &target
            },
            &expected,
        )?;
    }
    run.record("A1-A2-pass", Value::Null)?;
    for (name, width) in [("B1-wide", 1600), ("B2-narrow", 500), ("B2-narrower", 380)] {
        cancel_reversal(run, "undo", name, width, false)?;
        check_tree(&target, &expected)?;
        require(empty(&source)?, "cancelled undo left source remnants")?;
        run.record(&format!("{name}-pass"), json!({"checksums": true}))?;
    }
    let id = run.window_job("undo", Value::Null)?;
    run.terminal(&id, "ok")?;
    check_tree(&source, &expected)?;
    require(empty(&target)?, "successful undo left target")?;
    cancel_reversal(run, "redo", "B3-redo", 1600, false)?;
    check_tree(&source, &expected)?;
    require(empty(&target)?, "cancelled redo left target remnants")?;
    let id = run.window_job("redo", Value::Null)?;
    run.terminal(&id, "ok")?;
    check_tree(&target, &expected)?;
    run.record("B3-pass", json!({"checksums": true}))?;
    cancel_reversal(run, "undo", "B5-hold", 1600, true)?;
    check_tree(&target, &expected)?;
    require(empty(&source)?, "closed-window cancel left source remnants")?;
    run.record("B5-pass", json!({"checksums": true}))
}

/// Rename and trash of a small file, each undone at once.
fn instant(run: &mut Run) -> Result<()> {
    let file = run.a.join("small-synthetic.txt");
    fs::write(&file, "small fixture")?;
    let id = run.job(
        "rename",
        json!({"path": path_text(&file), "new_name": "renamed.txt"}),
    )?;
    run.terminal(&id, "ok")?;
    let id = run.window_job("undo", Value::Null)?;
    run.terminal(&id, "ok")?;
    require(fs::read_to_string(&file)? == "small fixture", "rename undo")?;
    let id = run.job("trash", json!({"paths": [path_text(&file)]}))?;
    run.terminal(&id, "ok")?;
    let id = run.window_job("undo", Value::Null)?;
    run.terminal(&id, "ok")?;
    require(fs::read_to_string(&file)? == "small fixture", "trash undo")?;
    run.record(
        "A3-pass",
        json!({"note": "Fast operations may finish before jobs-row grace; no visual pulse claim."}),
    )
}

/// Moves a 128 MiB random file off the mount, then undoes the move into a
/// hung write, presses Cancel and expects the reversal to stay pending (and
/// fenced) past the cancel grace, to fail once the filesystem lets go, and its
/// retained journal to be reverted through the recovery dialog of a restarted
/// window.
fn blocked(run: &mut Run, fs: &mut Hangfs) -> Result<()> {
    // 128 MiB crosses the 64 MiB per-file hang threshold of hangfs.
    let name = "blocked-synthetic.bin";
    let payload = fs.backing.join(name);
    write_random(&payload, 128)?;
    let expected = digest(&payload)?;
    fs.release();
    let a = run.a.clone();
    let id = run.job(
        "move",
        json!({
            "sources": [path_text(&fs.mount.join(name))],
            "destination": path_text(&a),
            "conflict": "overwrite",
        }),
    )?;
    run.terminal(&id, "ok")?;
    let source = a.join(name);
    require(digest(&source)? == expected, "initial cross-device move")?;
    fs.arm()?;
    let id = run.window_job("undo", Value::Null)?;
    fs.reached()?;
    progress_until(run, &id, None)?;
    run.control("cancel", json!({"id": id}))?;
    std::thread::sleep(Duration::from_millis(4500));
    let state = run.inspect()?.clone();
    let app_pid = run.app_pid()?.to_string();
    let children = Command::new("ps")
        .args(["--ppid", &app_pid, "-o", "pid=,stat=,args="])
        .output()?;
    require(children.status.success(), "ps listed no children")?;
    run.record(
        "B4-after-grace",
        json!({"jobs": state["jobs"], "children": String::from_utf8_lossy(&children.stdout)}),
    )?;
    run.screenshot("B4-cancel-after-grace")?;
    if find(&state["jobs"], "jobs", &id)?.is_some() {
        let refused = run.command(
            "rename",
            json!({"path": path_text(&source), "new_name": "must-not-change.bin"}),
        )?;
        require(
            refused["result"] == "error",
            "pending reversal released its fence",
        )?;
    }
    fs.release();
    let event = run.terminal(&id, "failed")?;
    require(
        text(&event["result"]["message"], "message")?.contains("worker did not stop after Cancel"),
        &event,
    )?;
    require(
        !journals(&run.root)?.is_empty(),
        "recovery journal disappeared",
    )?;
    run.record("B4-retained", json!({"event": event}))?;
    let window = run.window_id()?;
    require(
        run.command("close_window", json!({"window_id": window}))?["result"] == "ok",
        "close request",
    )?;
    run.app()?.wait(Duration::from_secs(15))?;
    // The restarted window shares the private data directory, so it finds the
    // retained journal and offers recovery.
    match fs::remove_file(&run.validation) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    run.start_gui("gui-recovery")?;
    wait_until(
        "real recovery dialog Revert",
        Duration::from_secs(30),
        || try_click(run, "Revert"),
    )?;
    wait_until(
        "recovery journal retirement",
        Duration::from_secs(60),
        || {
            let log = log_text(run, "gui-recovery.log")?;
            let failures: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("rollback failed, journal retained"))
                .collect();
            require(failures.is_empty(), failures.join("\n"))?;
            Ok(journals(&run.root)?.is_empty())
        },
    )?;
    require(
        digest(&source)? == expected,
        "recovery restored wrong bytes",
    )?;
    let mut remnants = false;
    for entry in fs::read_dir(&fs.backing)? {
        remnants |= entry?
            .file_name()
            .to_string_lossy()
            .contains("blocked-synthetic");
    }
    require(!remnants, "recovery left target/part remnants")?;
    run.screenshot("B4-recovered")?;
    run.record("B4-pass", json!({"checksum": expected}))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn reversal_packages_fuse() {
    session(Case::Packages, Filesystem::Fuse);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn reversal_packages_local() {
    session(Case::Packages, Filesystem::Local);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn reversal_hold_fuse() {
    session(Case::Hold, Filesystem::Fuse);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn reversal_hold_local() {
    session(Case::Hold, Filesystem::Local);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn reversal_blocked_fuse() {
    session(Case::Blocked, Filesystem::Fuse);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn reversal_instant() {
    session(Case::Instant, Filesystem::Fuse);
}
