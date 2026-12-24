//! Tab restore at startup: the last window closed comes back with its panes,
//! tabs, split and view settings when `drake` starts without a path; a
//! folder that is gone opens at its nearest existing parent, and a folder on
//! a hung mount neither blocks the window nor its other tabs. A path, a
//! second window while one is open and `tabs.restore = false` open fresh.
//! Run them with `cargo xtask test-wayland restore`. Evidence is kept at the
//! printed path.

mod bindings_support;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use bindings_support::{chord, session_prepared, Bindings};
use harness::{
    json, kill, require, sway_tree, truthy, wait_until, Hangfs, Result, Run, DEFAULT_WAIT,
};
use rustix::process::Signal;
use serde_json::Value;

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn panes(run: &mut Run) -> Result<Value> {
    Ok(run.inspect()?["tabs"]["panes"].clone())
}

fn paths(p: &Value, pane: &str) -> Vec<String> {
    p[pane]["tabs"].as_array().map_or_else(Vec::new, |tabs| {
        tabs.iter()
            .map(|t| t["path"].as_str().unwrap_or_default().to_owned())
            .collect()
    })
}

/// The log of `name`, without the terminal colours `--debug` writes.
fn log(run: &Run, name: &str) -> String {
    let raw = fs::read(run.root.join(format!("{name}.log"))).map_or_else(
        |_| String::new(),
        |bytes| String::from_utf8_lossy(&bytes).into_owned(),
    );
    let mut plain = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

fn logged(run: &Run, name: &str, needle: &str) -> Result<()> {
    wait_until(&format!("{name}.log has {needle:?}"), DEFAULT_WAIT, || {
        Ok(log(run, name).contains(needle))
    })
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

/// Closes the window under test through its socket and waits for its
/// process to end, so its layout is saved.
fn close_window(run: &mut Run) -> Result<()> {
    let id = run.window_id()?;
    let reply = run.command("close_window", json!({"window_id": id}))?;
    require(reply["result"] == "ok", format!("close_window: {reply}"))?;
    let status = run.app()?.wait(Duration::from_secs(15))?;
    run.record("closed", json!({"status": format!("{status:?}")}))
}

/// Starts `drake --debug <args>` as the next app under test and waits until
/// its window is mapped.
fn restart(run: &mut Run, name: &str, args: &[&OsStr]) -> Result<()> {
    // The ended process leaves its validation socket behind.
    match fs::remove_file(&run.validation) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    run.start_gui_with(name, args)?;
    wait_until("restarted window mapped", DEFAULT_WAIT, || {
        Ok(truthy(&run.inspect()?["mapped"]))
    })
}

/// Writes the config the session starts with: a probe deadline of
/// `probe_ms`, so a hung folder resolves within a few seconds.
fn prepare(run: &mut Run, probe_ms: u64) -> Result<()> {
    let config = run.root.join("config/drake/drake.toml");
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(config, format!("[timeouts]\nprobe_ms = {probe_ms}\n"))?;
    Ok(())
}

/// The probe deadline of the hung-mount scenario: a window that waited for
/// even one probe of the hung folder would take longer than this.
const HUNG_PROBE_MS: u64 = 2500;

/// Two tabs in the primary, one in the secondary with focus, view settings
/// per tab: closing and starting `drake` without a path brings back the
/// same panes, order, active tabs, homes, focus and settings, with the
/// window size of the closed window. A second `drake` while that window is
/// open opens one fresh tab.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn restore_brings_back_panes_tabs_and_settings() {
    session_prepared(
        "restore_layout",
        "shallow",
        |run| prepare(run, 1000),
        |b| {
            let (a, other, dest) = (b.run.a.clone(), b.run.b.clone(), b.run.dest.clone());
            b.run.goto(&a)?;
            chord(&["ctrl"], "t")?;
            b.settle("a second tab", |b| {
                Ok(paths(&panes(&mut b.run)?, "primary").len() == 2)
            })?;
            b.run.goto(&other)?;
            let wid = b.run.window_id()?;
            b.run
                .command("set_view", json!({"window_id": wid, "kind": "thumb"}))?;
            chord(&["ctrl"], "t")?;
            b.settle("a third tab", |b| {
                Ok(paths(&panes(&mut b.run)?, "primary").len() == 3)
            })?;
            b.run.goto(&dest)?;
            let reply = b
                .run
                .command("action", json!({"window_id": wid, "action": "view.hidden"}))?;
            require(reply["result"] == "ok", format!("view.hidden: {reply}"))?;
            chord(&["ctrl"], "p")?;
            b.settle("Ctrl+P takes the third tab into the secondary", |b| {
                let p = panes(&mut b.run)?;
                Ok(truthy(&p["split"]) && paths(&p, "secondary") == [text(&dest)])
            })?;
            let before = panes(&mut b.run)?;
            require(
                paths(&before, "primary") == [text(&a), text(&other)]
                    && before["primary"]["active"] == 1
                    && before["focused"] == "Secondary",
                format!("layout before the close: {before}"),
            )?;
            b.run.record("before", json!({"panes": before}))?;
            close_window(&mut b.run)?;
            logged(
                &b.run,
                "gui",
                "session: the closing window saves its layout",
            )?;

            let started = Instant::now();
            restart(&mut b.run, "gui2", &[])?;
            logged(&b.run, "gui2", "startup: the last window's tabs come back")?;
            logged(&b.run, "gui2", "window: the remembered size applies")?;
            b.settle_for("the split comes back", Duration::from_secs(10), |b| {
                let p = panes(&mut b.run)?;
                Ok(truthy(&p["split"])
                    && paths(&p, "primary") == [text(&a), text(&other)]
                    && paths(&p, "secondary") == [text(&dest)])
            })?;
            let after = panes(&mut b.run)?;
            require(
                after["primary"]["active"] == 1 && after["secondary"]["active"] == 0,
                format!("active tabs: {after}"),
            )?;
            require(
                after["focused"] == "Secondary",
                format!("the secondary has focus again: {after}"),
            )?;
            let homes: Vec<Value> = ["primary", "secondary"]
                .iter()
                .flat_map(|pane| {
                    after[*pane]["tabs"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|t| t["home"].clone())
                })
                .collect();
            require(
                homes == [json!("Primary"), json!("Primary"), json!("Secondary")],
                format!("homes: {homes:?}"),
            )?;
            b.settle("the secondary's tab shows hidden files", |b| {
                let tabs = b.run.inspect()?["tabs"]["tabs"].clone();
                Ok(tabs[0]["hidden"] == true && tabs[0]["view"] == "Detail")
            })?;
            let wid = b.run.window_id()?;
            let second = after["primary"]["tabs"][1]["id"].clone();
            let snap = b
                .run
                .command("snapshot", json!({"window_id": wid, "tab": second}))?;
            require(
                snap["snapshot"]["view"] == "thumb",
                format!("the second tab's thumbnail view: {snap}"),
            )?;
            let first = after["primary"]["tabs"][0]["id"].clone();
            let snap = b
                .run
                .command("snapshot", json!({"window_id": wid, "tab": first}))?;
            require(
                snap["snapshot"]["view"] == "detail",
                format!("the first tab's detail view: {snap}"),
            )?;
            b.run.record(
                "restored",
                json!({"panes": after, "secs": started.elapsed().as_secs_f64()}),
            )?;

            second_window_opens_fresh(b, &dest)
        },
    );
}

/// With the restored window open, another `drake` without a path opens one
/// fresh tab on the last folder.
fn second_window_opens_fresh(b: &mut Bindings, last: &Path) -> Result<()> {
    let mut env = b.run.env.clone();
    env.remove(&OsString::from("DRAKE_WAYLAND_TEST_SOCKET"));
    let binary = b.run.binary.clone();
    let index = b
        .run
        .spawn_with_env([binary.as_os_str(), OsStr::new("--debug")], "gui3", &env)?;
    let pid = b.run.processes[index].pid();
    logged(&b.run, "gui3", "OtherWindowOpen")?;
    logged(&b.run, "gui3", "startup: a fresh window opens")?;
    require(
        log(&b.run, "gui3").contains(&format!("folder={}", last.display())),
        "the fresh window opens the last folder",
    )?;
    wait_until("the second window is mapped", DEFAULT_WAIT, || {
        Ok(windows_of(pid)? == 1)
    })?;
    require(
        !log(&b.run, "gui3").contains("the last window's tabs come back"),
        "the second window does not restore",
    )?;
    b.run.processes[index].terminate();
    Ok(())
}

/// A tab whose folder was removed opens at its parent with a message; a tab
/// on a hung mount opens at the mount's parent after its probes time out,
/// while the window and its other tabs are up at once.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn restore_falls_back_to_the_nearest_parent_and_never_waits_for_a_hung_mount() {
    let mut mount: Option<Hangfs> = None;
    let fs_slot = &mut mount;
    session_prepared(
        "restore_fallbacks",
        "shallow",
        |run| prepare(run, HUNG_PROBE_MS),
        |b| {
            let fsroot = b.run.root.join("fuse");
            fs::create_dir(&fsroot)?;
            let binaries = harness::binaries!()?;
            let fs = fs_slot.insert(Hangfs::new(&fsroot, &binaries)?);
            let outcome = fallbacks(b, fs);
            let _ = kill(fs.process.id(), Signal::CONT);
            if let Ok(app) = b.run.app() {
                app.terminate();
            }
            let stopped = fs.stop();
            outcome.and(stopped)
        },
    );
}

fn fallbacks(b: &mut Bindings, fs: &mut Hangfs) -> Result<()> {
    let (a, other) = (b.run.a.clone(), b.run.b.clone());
    let gone = other.join("sub");
    fs::create_dir(&gone)?;
    fs::create_dir(fs.backing.join("inner"))?;
    let hung = fs.mount.join("inner");
    b.run.goto(&a)?;
    chord(&["ctrl"], "t")?;
    b.settle("a second tab", |b| {
        Ok(paths(&panes(&mut b.run)?, "primary").len() == 2)
    })?;
    b.run.goto_with(&gone, true, true)?;
    chord(&["ctrl"], "t")?;
    b.settle("a third tab", |b| {
        Ok(paths(&panes(&mut b.run)?, "primary").len() == 3)
    })?;
    b.run.goto_with(&hung, true, true)?;
    chord(&["alt"], "1")?;
    b.settle("the first tab is active", |b| {
        Ok(panes(&mut b.run)?["primary"]["active"] == 0)
    })?;
    close_window(&mut b.run)?;
    fs::remove_dir(&gone)?;
    kill(fs.process.id(), Signal::STOP)?;
    b.run.record("hung", json!({"hangfs": fs.process.id()}))?;

    let started = Instant::now();
    restart(&mut b.run, "gui2", &[])?;
    wait_until(
        "the first tab lists A while the hung tab waits",
        DEFAULT_WAIT,
        || {
            let p = panes(&mut b.run)?;
            Ok(paths(&p, "primary").len() == 3 && paths(&p, "primary")[0] == text(&a))
        },
    )?;
    let up = started.elapsed().as_secs_f64();
    let p = panes(&mut b.run)?;
    b.run.record("up", json!({"secs": up, "panes": p}))?;
    require(
        paths(&p, "primary")[2] != text(&hung),
        format!("the hung folder is not listed: {p}"),
    )?;
    #[allow(clippy::cast_precision_loss)] // milliseconds far below 2^52
    let probe = HUNG_PROBE_MS as f64 / 1000.0;
    require(
        up < probe,
        format!("the window and its first tab took {up:.1} s, one probe of the hung folder takes {probe:.1} s"),
    )?;
    wait_until(
        "the removed folder's tab opens its parent",
        DEFAULT_WAIT,
        || Ok(paths(&panes(&mut b.run)?, "primary")[1] == text(&other)),
    )?;
    wait_until(
        "the hung tab opens the mount's parent",
        DEFAULT_WAIT,
        || Ok(paths(&panes(&mut b.run)?, "primary")[2] == text(&fs.root)),
    )?;
    // The hung tab's message comes last, after anything the startup shows.
    wait_until(
        "the status bar says where the hung tab opened",
        DEFAULT_WAIT,
        || {
            Ok(b.run.inspect()?["keys"]["status_text"]
                .as_str()
                .is_some_and(|t| t.starts_with("Restored tab:") && t.contains("did not answer")))
        },
    )?;
    logged(
        &b.run,
        "gui2",
        &format!(
            "Restored tab: {} is gone; opened {} instead",
            gone.display(),
            other.display()
        ),
    )?;
    logged(
        &b.run,
        "gui2",
        &format!(
            "Restored tab: {} did not answer (unreachable mount?); opened {} instead",
            hung.display(),
            fs.root.display()
        ),
    )?;
    let p = panes(&mut b.run)?;
    require(
        p["primary"]["active"] == 0,
        format!("the first tab stays active: {p}"),
    )?;
    b.run.record(
        "fallbacks",
        json!({"panes": p, "secs": started.elapsed().as_secs_f64()}),
    )
}

/// `tabs.restore = false` opens one tab on the last folder; a path opens a
/// fresh window on it even with a layout stored.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn restore_off_and_a_path_open_fresh() {
    session_prepared(
        "restore_fresh",
        "shallow",
        |run| prepare(run, 1000),
        |b| {
            let (a, other, dest) = (b.run.a.clone(), b.run.b.clone(), b.run.dest.clone());
            b.run.goto(&a)?;
            chord(&["ctrl"], "t")?;
            b.settle("a second tab", |b| {
                Ok(paths(&panes(&mut b.run)?, "primary").len() == 2)
            })?;
            b.run.goto(&other)?;
            close_window(&mut b.run)?;

            b.write_config("[timeouts]\nprobe_ms = 1000\n[tabs]\nrestore = false\n")?;
            restart(&mut b.run, "gui2", &[])?;
            logged(&b.run, "gui2", "RestoreOff")?;
            b.settle("one tab on the last folder", |b| {
                Ok(paths(&panes(&mut b.run)?, "primary") == [text(&other)])
            })?;
            close_window(&mut b.run)?;

            b.write_config("[timeouts]\nprobe_ms = 1000\n")?;
            restart(&mut b.run, "gui3", &[dest.as_os_str()])?;
            logged(&b.run, "gui3", "startup: a path opens a fresh window")?;
            b.settle("one tab on the path", |b| {
                Ok(paths(&panes(&mut b.run)?, "primary") == [text(&dest)])
            })?;
            require(
                !log(&b.run, "gui3").contains("the last window's tabs come back"),
                "a path does not restore",
            )?;
            let p = panes(&mut b.run)?;
            b.run.record("fresh", json!({"panes": p}))
        },
    );
}
