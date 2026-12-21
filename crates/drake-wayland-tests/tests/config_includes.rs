//! Real-window regression of configuration includes and live reload: saves,
//! atomic saves, deletes and re-creations of included files, nested includes,
//! moved parent directories, symlinked includes, malformed files, include
//! cycles and save bursts. Run it with
//! `cargo xtask test-wayland config_includes`. Evidence (records, logs) is
//! kept at the printed path.

use std::fs;
use std::path::Path;
use std::time::Duration;

use harness::{
    binaries, evidence_root, finish_evidence, json, require, require_wayland, truthy, wait_until,
    Result, Run, DEFAULT_WAIT,
};
use serde_json::Value;

/// Writes `text` to `path`, creating its directories; `atomic` writes a
/// sibling with the extension `saving` and renames it over `path`, as editors
/// save.
fn write(path: &Path, text: &str, atomic: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if atomic {
        let pending = path.with_extension("saving");
        fs::write(&pending, text)?;
        fs::rename(&pending, path)?;
    } else {
        fs::write(path, text)?;
    }
    Ok(())
}

/// Waits until the window's effective configuration has every value of
/// `expected` (null: unset), the window staying mapped, and records it.
fn check(run: &mut Run, label: &str, expected: &Value) -> Result<()> {
    wait_until(label, DEFAULT_WAIT, || {
        let state = run.inspect()?;
        require(truthy(&state["mapped"]), "window disappeared during reload")?;
        Ok(expected
            .as_object()
            .into_iter()
            .flatten()
            .all(|(key, value)| state["config"][key.as_str()] == *value))
    })?;
    let config = run.last["config"].clone();
    run.record(label, json!({"config": config}))
}

fn scenario(run: &mut Run) -> Result<()> {
    let directory = run.root.join("config/drake");
    let root = directory.join("drake.toml");
    let theme = directory.join("parts/theme.toml");
    let extra = directory.join("later/deeper/extra.toml");
    write(
        &root,
        "include = ['parts/theme.toml', 'later/deeper/extra.toml']\n",
        false,
    )?;
    write(
        &theme,
        "[theme]\naccent = '#112233'\n[typing]\ntype_ahead_ms = 401\n[bindings]\ncopy = ['F8']\n",
        false,
    )?;
    run.start()?;
    check(
        run,
        "startup-with-missing-include",
        &json!({"accent": "#112233", "type_ahead_ms": 401, "copy_keys": ["F8"]}),
    )?;

    write(
        &theme,
        "[theme]\naccent = '#223344'\n[typing]\ntype_ahead_ms = 402\n",
        false,
    )?;
    check(
        run,
        "included-file-save",
        &json!({"accent": "#223344", "type_ahead_ms": 402, "copy_keys": null}),
    )?;
    write(&theme, "[theme]\naccent = '#334455'\n", true)?;
    check(
        run,
        "included-file-atomic-save",
        &json!({"accent": "#334455"}),
    )?;

    write(&extra, "[typing]\ntype_ahead_ms = 503\n", false)?;
    check(
        run,
        "missing-directory-and-file-created",
        &json!({"type_ahead_ms": 503}),
    )?;
    fs::remove_file(&extra)?;
    check(run, "included-file-deleted", &json!({"type_ahead_ms": 800}))?;
    write(&extra, "[typing]\ntype_ahead_ms = 504\n", true)?;
    check(
        run,
        "included-file-recreated",
        &json!({"type_ahead_ms": 504}),
    )?;

    // Nested includes resolve from the main config directory, not parts/.
    let nested = directory.join("nested.toml");
    write(&nested, "[view]\nfolders_first = false\n", false)?;
    write(
        &theme,
        "include = ['nested.toml']\n[theme]\naccent = '#445566'\n",
        true,
    )?;
    check(
        run,
        "include-graph-expanded",
        &json!({"accent": "#445566", "folders_first": false}),
    )?;
    write(&nested, "[view]\nfolders_first = true\n", true)?;
    check(
        run,
        "new-dependency-watched",
        &json!({"folders_first": true}),
    )?;
    write(&theme, "[theme]\naccent = '#556677'\n", true)?;
    check(
        run,
        "include-graph-shrunk",
        &json!({"accent": "#556677", "folders_first": true}),
    )?;
    write(&nested, "[view]\nfolders_first = false\n", false)?;
    std::thread::sleep(Duration::from_millis(400));
    require(
        truthy(&run.inspect()?["config"]["folders_first"]),
        "removed include still applied",
    )?;

    // Replacing the containing directory must not leave an inode-bound watch.
    let moved = directory.join("later/deeper-old");
    if let Some(parent) = extra.parent() {
        fs::rename(parent, &moved)?;
    }
    check(
        run,
        "included-parent-moved-away",
        &json!({"type_ahead_ms": 800}),
    )?;
    write(&extra, "[typing]\ntype_ahead_ms = 505\n", false)?;
    check(
        run,
        "included-parent-recreated",
        &json!({"type_ahead_ms": 505}),
    )?;

    let target = directory.join("target.toml");
    write(&target, "[theme]\naccent = '#667788'\n", false)?;
    let link = directory.join("alias.toml");
    std::os::unix::fs::symlink(&target, &link)?;
    write(
        &root,
        "include = ['alias.toml', 'later/deeper/extra.toml']\n",
        true,
    )?;
    check(run, "symlink-include", &json!({"accent": "#667788"}))?;
    write(&target, "[theme]\naccent = '#778899'\n", true)?;
    check(
        run,
        "symlink-target-atomic-save",
        &json!({"accent": "#778899"}),
    )?;

    let missing_target = directory.join("new-target/value.toml");
    fs::remove_file(&link)?;
    std::os::unix::fs::symlink(&missing_target, &link)?;
    wait_until("dangling symlink applied", DEFAULT_WAIT, || {
        Ok(run.inspect()?["config"]["accent"] != "#778899")
    })?;
    write(&missing_target, "[theme]\naccent = '#789abc'\n", false)?;
    check(
        run,
        "dangling-symlink-target-created",
        &json!({"accent": "#789abc"}),
    )?;

    write(
        &root,
        "include = ['alias.toml', 'later/deeper/extra.toml']\n[theme]\naccent = '#8899aa'\n",
        true,
    )?;
    check(
        run,
        "including-file-overrides",
        &json!({"accent": "#8899aa"}),
    )?;
    write(&extra, "[this is malformed\n", false)?;
    check(
        run,
        "malformed-include-keeps-valid-root",
        &json!({"accent": "#8899aa", "type_ahead_ms": 800}),
    )?;
    write(
        &extra,
        "include = ['drake.toml']\n[typing]\ntype_ahead_ms = 506\n",
        false,
    )?;
    check(
        run,
        "cycle-keeps-valid-settings",
        &json!({"accent": "#8899aa", "type_ahead_ms": 506}),
    )?;

    for n in 0..20 {
        write(
            &extra,
            &format!("[typing]\ntype_ahead_ms = {}\n", 600 + n),
            true,
        )?;
    }
    check(run, "burst-final-snapshot", &json!({"type_ahead_ms": 619}))?;
    write(&extra, "[typing]\ntype_ahead_ms = 620\n", false)?;
    check(
        run,
        "watcher-still-live-after-burst",
        &json!({"type_ahead_ms": 620}),
    )?;
    require(
        run.inspect()?["paint_count"].as_u64().unwrap_or(0) > 0,
        "window never painted",
    )
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn config_includes() {
    let outcome = (|| {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root("drake-config-includes-")?;
        let mut run = Run::new(&root, &binaries)?;
        let outcome = scenario(&mut run);
        run.stop();
        finish_evidence(&root, outcome)
    })();
    if let Err(error) = outcome {
        panic!("config-includes: {error}");
    }
    println!("PASS: real-window include reload scenarios");
}
