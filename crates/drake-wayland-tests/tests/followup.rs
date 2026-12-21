//! Real-Wayland checks of navigation races, held reversals and blocked
//! transfers; each test is one session with its own fixtures. Run them with
//! `cargo xtask test-wayland` (this suite alone: `cargo xtask test-wayland followup`).
//! Evidence (records, logs, screenshots) is kept at the printed path.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use harness::{
    array, binaries, evidence_root, exchange, finish_evidence, json, median, output_with_timeout,
    require, require_wayland, text, wait_until, Hangfs, Result, Run, DEFAULT_WAIT,
};

/// One session: fixtures, then (for `transfer`) a private hangfs, `draked` and
/// one window; `scenario` runs, and the session is torn down whatever it
/// returned.
fn session(case: &str, scenario: impl FnOnce(&mut Run, Option<&mut Hangfs>) -> Result<()>) {
    if let Err(error) = run_session(case, scenario) {
        panic!("{case}: {error}");
    }
}

fn run_session(
    case: &str,
    scenario: impl FnOnce(&mut Run, Option<&mut Hangfs>) -> Result<()>,
) -> Result<()> {
    require_wayland()?;
    let binaries = binaries!()?;
    let root = evidence_root("drake-wayland-")?;
    let mut run = Run::new(&root, &binaries)?;
    let mut fs = None;
    let outcome = (|| {
        if case == "transfer" {
            let fsroot = root.join("fuse");
            fs::create_dir(&fsroot)?;
            let mounted = fs.insert(Hangfs::new(&fsroot, &binaries)?);
            let mount = mounted.mount.display().to_string();
            run.record(
                "hangfs",
                json!({"binary": binaries.hangfs.display().to_string(), "mount": mount}),
            )?;
        }
        run.start()?;
        scenario(&mut run, fs.as_mut())?;
        run.record("PASS", json!({"case": case}))
    })();
    if let Some(fs) = &fs {
        fs.release();
    }
    run.stop();
    let unmounted = fs.as_mut().map_or(Ok(()), Hangfs::stop);
    finish_evidence(&root, outcome.and(unmounted))
}

fn files(paths: &[PathBuf]) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut contents = BTreeMap::new();
    for path in paths {
        if path.exists() {
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            contents.insert(name, fs::read(path)?);
        }
    }
    Ok(contents)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn path_latency() {
    session("path-latency", |run, _| {
        let mut handler = Vec::new();
        let mut presentation = Vec::new();
        // Trailing slashes remove completion selection from the latency fixture.
        for iteration in 0..24 {
            let path = path_text(if iteration % 2 == 1 { &run.a } else { &run.b });
            let before = array(&run.inspect()?["nav_history"], "nav_history")?.len();
            let started = Instant::now();
            run.control("path", json!({"text": format!("{path}/")}))?;
            let handler_ms = started.elapsed().as_secs_f64() * 1000.0;
            wait_until("latency navigation", DEFAULT_WAIT, || {
                let state = run.inspect()?;
                Ok(state["snapshot"]["cwd"] == path.as_str()
                    && state["model_path"] == path.as_str()
                    && array(&state["nav_history"], "nav_history")?.len() > before)
            })?;
            if iteration >= 4 {
                handler.push(handler_ms);
                presentation.push(started.elapsed().as_secs_f64() * 1000.0);
            }
        }
        let max = |samples: &[f64]| samples.iter().copied().fold(f64::MIN, f64::max);
        run.record(
            "path-latency",
            json!({
                "samples": 20,
                "socket_roundtrip_median_ms": median(&handler),
                "observed_model_median_ms": median(&presentation),
                "socket_roundtrip_max_ms": max(&handler),
                "observed_model_max_ms": max(&presentation),
            }),
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn path_race() {
    session("path-race", |run, _| {
        run.control("type", json!({"text": "/"}))?;
        wait_until("root completion populated", DEFAULT_WAIT, || {
            Ok(harness::truthy(&run.inspect()?["path_selected"]))
        })?;
        let b = run.b.clone();
        run.goto(&b)?;
        let unrelated = array(&run.last["paths"], "paths")?
            .iter()
            .any(|p| !p.as_str().is_some_and(|p| Path::new(p).starts_with(&b)));
        require(!unrelated, "pasted path showed unrelated directory")?;
        run.record("path-race", json!({"passed": true}))
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn navigation() {
    // Delay the real probe's result immediately before its GUI generation check.
    // IPC request A remains outstanding while GUI B is activated, and vice versa.
    session("navigation", |run, _| {
        let (a, b, dest) = (run.a.clone(), run.b.clone(), run.dest.clone());
        for gui_first in [true, false] {
            for repetition in 0..3 {
                run.goto(&dest)?;
                run.arm("navigation")?;
                let pending = if gui_first {
                    run.control("path", json!({"text": path_text(&a)}))?;
                    None
                } else {
                    let wire = run.wire.clone().unwrap_or_default();
                    let window = run.window_id()?;
                    let request =
                        json!({"op": "navigate", "window_id": window, "path": path_text(&a)});
                    let (sender, receiver) = mpsc::channel();
                    let worker = std::thread::spawn(move || {
                        let _ = sender.send(exchange(&wire, &request));
                    });
                    Some((receiver, worker))
                };
                run.reached()?;
                run.goto_with(&b, !gui_first, false)?;
                let depth = run.last["history_depth"].clone();
                let nav_history = run.last["nav_history"].clone();
                run.control("release", json!({}))?;
                if let Some((receiver, worker)) = pending {
                    let reply =
                        receiver
                            .recv_timeout(Duration::from_secs(10))
                            .map_err(|_| {
                                harness::Error::Timeout("pending IPC navigation reply".into())
                            })??;
                    let _ = worker.join();
                    require(reply["result"] == "error", "stale IPC navigation accepted")?;
                }
                // Poll through several main-loop turns after the stale fold.
                for _ in 0..10 {
                    let state = run.inspect()?;
                    require(
                        state["snapshot"]["cwd"] == path_text(&b).as_str(),
                        "stale cwd replaced B",
                    )?;
                    require(
                        state["model_path"] == path_text(&b).as_str(),
                        "stale model replaced B",
                    )?;
                    require(
                        state["history_depth"] == depth,
                        "file history changed during navigation",
                    )?;
                    require(
                        state["nav_history"] == nav_history,
                        "stale navigation changed navigation history",
                    )?;
                    std::thread::sleep(Duration::from_millis(25));
                }
                run.record(
                    "navigation-overlap",
                    json!({"gui_first": gui_first, "repetition": repetition}),
                )?;
            }
        }
        run.screenshot("navigation-B")
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn reversal() {
    session("reversal", |run, _| {
        let source = run.a.join("plain.txt");
        let renamed = run.a.join("renamed.txt");
        let pair = [source.clone(), renamed.clone()];
        let id = run.job(
            "rename",
            json!({"path": path_text(&source), "new_name": "renamed.txt"}),
        )?;
        run.terminal(&id, "ok")?;
        let original_depth = run.last["history_depth"].clone();
        for (direction, fail) in [
            ("undo", false),
            ("redo", false),
            ("undo", true),
            ("undo", false),
            ("redo", true),
            ("redo", false),
        ] {
            let before = run.inspect()?["history_depth"].as_i64().unwrap_or(-1);
            let before_bytes = files(&pair)?;
            run.arm("reversal")?;
            let id = run.window_job(direction, json!({}))?;
            run.reached()?;
            require(
                files(&pair)? == before_bytes,
                "held reversal already mutated files",
            )?;
            require(
                run.last["history_depth"] == before,
                "held reversal moved history",
            )?;
            run.held_row(&id, true)?;
            let conflicting = if direction == "undo" {
                &renamed
            } else {
                &source
            };
            let result = run.command(
                "rename",
                json!({"path": path_text(conflicting), "new_name": "conflict.txt"}),
            )?;
            require(
                result["result"] == "error",
                "conflicting reversal write accepted",
            )?;
            let b = run.b.clone();
            run.goto(&b)?;
            run.control(
                "type",
                json!({"text": format!("{}/typed-while-reversing", path_text(&b))}),
            )?;
            require(
                text(&run.inspect()?["path_text"], "path_text")?.ends_with("typed-while-reversing"),
                "entry failed while reversal pending",
            )?;
            run.held_row(&id, true)?;
            // Keep the failure layout narrower, but above the window's minimum
            // allocation.
            let outcome = if fail { "failure" } else { "success" };
            run.screenshot_sized(
                &format!("{direction}-{outcome}-pending"),
                if fail { 1000 } else { 1600 },
                680,
            )?;
            run.control("release", json!({"fail": fail}))?;
            let event = run.terminal(&id, if fail { "failed" } else { "ok" })?;
            let expected = if fail {
                before
            } else if direction == "undo" {
                before - 1
            } else {
                before + 1
            };
            require(
                run.last["history_depth"] == expected,
                "wrong reversal cursor",
            )?;
            if fail {
                require(
                    files(&pair)? == before_bytes,
                    "pre-mutation failure changed files",
                )?;
                require(
                    text(&event["result"]["message"], "message")?.contains("injected"),
                    &event,
                )?;
            } else {
                let kept = if direction == "undo" {
                    &source
                } else {
                    &renamed
                };
                require(
                    fs::read(kept)? == b"A fixture\n",
                    "rename reversal bytes lost",
                )?;
            }
            run.record(
                "long-reversal",
                json!({"direction": direction, "failure": fail}),
            )?;
        }
        require(
            run.last["history_depth"] == original_depth,
            "final history differs",
        )?;
        // A held helper must still obey the real jobs-row Cancel. No manual gate
        // release before terminal: that would hide a checkpoint deadlock.
        for attempt in 0..2 {
            run.arm("reversal")?;
            let id = run.window_job("undo", json!({}))?;
            run.reached()?;
            run.held_row(&id, true)?;
            require(
                harness::truthy(&run.control("cancel", json!({"id": id}))?["activated"]),
                "held reversal cancel disabled",
            )?;
            run.terminal(&id, "cancelled")?;
            require(
                run.last["history_depth"] == original_depth,
                "cancel moved history",
            )?;
            require(
                !source.exists() && fs::read(&renamed)? == b"A fixture\n",
                "cancel at the gate changed files",
            )?;
            run.control("release", json!({"fail": false}))?;
            run.record("held-reversal-cancel", json!({"attempt": attempt}))?;
        }
        // The cancelled reservation and channel must not capture the next job.
        let id = run.window_job("undo", json!({}))?;
        run.terminal(&id, "ok")?;
        require(
            fs::read(&source)? == b"A fixture\n",
            "undo after held cancellation failed",
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn transfer() {
    session("transfer", |run, fs| {
        let fs = fs.ok_or_else(|| harness::Error::Assertion("hangfs not mounted".into()))?;
        let source = run.a.join("large synthetic.bin");
        File::create(&source)?.set_len(128 * 1024 * 1024)?;
        let name = "large synthetic.bin";
        fs::write(fs.backing.join(name), b"ORIGINAL\n")?;
        fs::write(fs.backing.join("unrelated.txt"), b"UNRELATED\n")?;
        let copy = json!({
            "sources": [path_text(&source)],
            "destination": path_text(&fs.mount),
            "conflict": "overwrite",
        });

        fs.arm()?;
        let id = run.job("copy", copy.clone())?;
        fs.reached()?;
        run.record("blocked-copy", json!({"id": id}))?;
        run.held_row(&id, false)?;
        let b = run.b.clone();
        run.goto(&b)?;
        run.screenshot("captured-operands-pending")?;
        fs.release();
        run.terminal(&id, "ok")?;
        require(
            fs::metadata(fs.backing.join(name))?.len() == fs::metadata(&source)?.len(),
            "copy size differs",
        )?;
        let mut content = File::open(fs.backing.join(name))?;
        let mut chunk = vec![0; 1024 * 1024];
        loop {
            let n = content.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            require(
                chunk[..n].iter().all(|byte| *byte == 0),
                "copied bytes differ",
            )?;
        }
        require(
            fs::read(b.join("B-only.txt"))? == b"B fixture\n",
            "navigation changed operands",
        )?;
        let b_text = path_text(&b);
        require(
            array(&run.last["snapshot"]["selection"], "selection")?
                .iter()
                .all(|p| p.as_str().is_some_and(|p| p.contains(&b_text))),
            "foreign folder selection",
        )?;
        let undo = run.window_job("undo", json!({}))?;
        run.terminal(&undo, "ok")?;
        require(
            fs::read(fs.backing.join(name))? == b"ORIGINAL\n",
            "overwrite undo failed",
        )?;
        run.record("captured-operands", json!({"passed": true}))?;

        fs.arm()?;
        let id = run.job("copy", copy)?;
        fs.reached()?;
        run.held_row(&id, false)?;
        run.control("cancel", json!({"id": id}))?;
        let cancel_at = Instant::now();
        let a = run.a.clone();
        run.goto(&a)?;
        run.control(
            "type",
            json!({"text": format!("{}/typed-while-cancelling", path_text(&a))}),
        )?;
        require(
            text(&run.inspect()?["path_text"], "path_text")?.ends_with("typed-while-cancelling"),
            "path entry unusable",
        )?;
        wait_until("cancel grace elapsed", Duration::from_secs(6), || {
            Ok(cancel_at.elapsed() >= Duration::from_millis(4500))
        })?;
        let state = run.inspect()?;
        require(
            array(&state["jobs"], "jobs")?
                .iter()
                .any(|j| j["id"] == id.as_str() && harness::truthy(&j["cancelling"])),
            "job finished before blocked request released",
        )?;
        let row = run.held_row(&id, false)?;
        require(
            text(&row["counter"], "counter")?.contains("Cancelling"),
            &row,
        )?;
        let result = run.command(
            "rename",
            json!({"path": path_text(&fs.mount.join(name)), "new_name": "conflict.bin"}),
        )?;
        require(
            result["result"] == "error",
            "conflicting write accepted while stopping",
        )?;
        let app_pid = run.app_pid()?.to_string();
        let children = Command::new("ps")
            .args(["--ppid", &app_pid, "-o", "pid=,stat=,args="])
            .output()?;
        require(children.status.success(), "ps listed no children")?;
        run.record(
            "cancel-held",
            json!({
                "elapsed_ms": cancel_at.elapsed().as_secs_f64() * 1000.0,
                "children": String::from_utf8_lossy(&children.stdout),
                "row": row,
            }),
        )?;
        run.screenshot("cancel-pending-after-grace")?;
        fs.release();
        run.terminal(&id, "failed")?;
        let completed_at = Instant::now();
        let jobs = run.root.join("data/drake/jobs");
        let journal_found = fs::read_dir(&jobs)?.flatten().any(|entry| {
            let path = entry.path();
            path.extension().is_some_and(|e| e == "journal")
                && path.file_stem().is_some_and(|stem| *stem == *id)
        });
        require(
            journal_found,
            "interrupted transfer recovery journal missing",
        )?;
        // Real parser/replay in a fresh process; no fabricated GUI terminal result.
        let recovery = output_with_timeout(
            Command::new(&run.binary)
                .args(["--test-recovery", "revert"])
                .arg(&run.root)
                .arg(&id)
                .env_clear()
                .envs(&run.env),
            Duration::from_secs(30),
        )?;
        require(
            recovery.status.success(),
            String::from_utf8_lossy(&recovery.stderr),
        )?;
        require(
            fs::read(fs.backing.join(name))? == b"ORIGINAL\n",
            "recovery lost original victim",
        )?;
        require(
            fs::read(fs.backing.join("unrelated.txt"))? == b"UNRELATED\n",
            "recovery changed unrelated file",
        )?;
        require(
            !jobs.join(format!("{id}.journal")).exists(),
            "settled journal remained",
        )?;
        let result = run.command(
            "rename",
            json!({"path": path_text(&fs.mount.join(name)), "new_name": "released.bin"}),
        )?;
        require(
            result["result"] == "job_started",
            "scope not released after exit",
        )?;
        let renamed = text(&result["id"], "job id")?.to_owned();
        run.terminal(&renamed, "ok")?;
        require(
            fs::read(fs.backing.join("released.bin"))? == b"ORIGINAL\n",
            "post-exit rename bytes lost",
        )?;
        run.record(
            "slow-filesystem-cancel",
            json!({
                "cancel_to_completion_ms": completed_at.duration_since(cancel_at).as_secs_f64() * 1000.0,
                "recovery": true,
            }),
        )
    });
}
