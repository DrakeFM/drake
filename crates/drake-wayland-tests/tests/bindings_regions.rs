//! Real-input key bindings, region by region: holds and taps, the core's
//! by-name route, live reload, the file view, preview, sidebar and header
//! regions, the path bar, rename and find fields, menus, centred dialogs and
//! named actions. Each test is one session in start mode `normal`. Run them
//! with `cargo xtask test-wayland`; its arguments filter by test name, e.g.
//! `cargo xtask test-wayland sidebar_region header_region`. Evidence (records,
//! logs, screenshots) is kept at the printed path.

mod bindings_support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use bindings_support::{
    chord, chord_args, dir_names, keys, keys_spawn, listed, names, notes_fixture, park_pointer,
    path_text, pause, preview_rich, search_jump, second_window, selected, session, tap, write_pdf,
    Bindings, PdfPage,
};
use harness::{exchange, json, require, text, truthy, wait_child, wait_until, Error, Result};
use serde_json::Value;

/// The `normal` start mode these scenarios were written for: they move
/// between regions with Ctrl+Arrow and test Deep Drake's file-view keys.
const MODE: &str = "normal";

fn active(b: &mut Bindings, field: &str) -> Result<bool> {
    Ok(truthy(&b.key(field)?))
}

/// Navigates to the fixture folder `A` unless it is listed already.
fn ensure_in_a(b: &mut Bindings) -> Result<()> {
    let a = b.run.a.clone();
    if b.run.inspect()?["model_path"] != path_text(&a).as_str() {
        b.run.goto(&a)?;
    }
    Ok(())
}

/// Opens the preview with F3 unless it is visible.
fn ensure_preview(b: &mut Bindings) -> Result<()> {
    if !active(b, "preview_visible")? {
        tap("F3")?;
        b.settle("preview open", |b| active(b, "preview_visible"))?;
    }
    Ok(())
}

/// Puts the cursor on `name` through the search line, from a clean file view.
fn select(b: &mut Bindings, name: &str) -> Result<()> {
    b.focus_file_view()?;
    tap("Escape")?;
    search_jump(b, name)?;
    b.settle(&format!("cursor on {name}"), |b| b.cursor_on(name))
}

/// Whether the core's reply carries no error anywhere.
fn no_error(reply: &Value) -> bool {
    !reply.to_string().to_lowercase().contains("error")
}

fn cwd(b: &mut Bindings) -> Result<Value> {
    Ok(b.run.inspect()?["snapshot"]["cwd"].clone())
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn scenarios() {
    session("scenarios", MODE, |b| {
        b.focus_window()?;
        b.focus_file_view()?;

        // 1. F4 held past the repeat delay: repeats arrive, the view toggles once.
        let (view0, f4_0, mode0) = (b.key("view")?, b.presses("F4")?, b.acted("view.mode")?);
        keys(&["-P", "F4", "-s", "1500", "-p", "F4"])?;
        pause(0.3);
        let s = b.state()?;
        require(
            truthy(&s["active"]),
            "focus left the test window during the F4 hold (another window took it); rerun",
        )?;
        let repeats = s["presses"]["F4"].as_i64().unwrap_or(0) - f4_0;
        require(
            repeats >= 2,
            format!("no key repeat arrived while F4 was held ({repeats} press events)"),
        )?;
        require(
            b.acted("view.mode")? - mode0 == 1,
            "F4 held must run view.mode exactly once",
        )?;
        require(s["view"] != view0, "view did not toggle")?;
        b.run.record(
            "f4-once-per-press",
            json!({"press_events": repeats, "view": s["view"]}),
        )?;
        tap("F4")?;
        b.settle("F4 tap toggles back", |b| Ok(b.key("view")? == view0))?;

        // 2. F3 tap toggles the preview on release.
        let (toggles0, visible0) = (b.acted("preview.toggle")?, b.key("preview_visible")?);
        tap("F3")?;
        b.settle("F3 tap toggles the preview", |b| {
            Ok(b.key("preview_visible")? != visible0)
        })?;
        require(
            b.acted("preview.toggle")? - toggles0 == 1,
            "one tap, one toggle",
        )?;
        ensure_preview(b)?;
        b.run.record("f3-tap", json!({"preview_visible": true}))?;

        // 3. F3 held + Left x3: width steps three times, the release toggles nothing.
        let (toggles0, wider0, pos0) = (
            b.acted("preview.toggle")?,
            b.acted("preview.width.wider")?,
            b.key("preview_position")?,
        );
        keys(&[
            "-P", "F3", "-k", "Left", "-k", "Left", "-k", "Left", "-p", "F3",
        ])?;
        pause(0.3);
        require(
            b.acted("preview.width.wider")? - wider0 == 3,
            "three width steps",
        )?;
        require(
            b.acted("preview.toggle")? == toggles0,
            "a chorded F3 must not toggle on release",
        )?;
        let pos1 = b.key("preview_position")?;
        b.run.record(
            "f3-chord-width",
            json!({"position_before": pos0, "position_after": pos1}),
        )?;
        keys(&[
            "-P", "F3", "-k", "Right", "-k", "Right", "-k", "Right", "-p", "F3",
        ])?;
        pause(0.3);

        // 4. Release with changed modifiers still completes the press.
        let (toggles0, visible0) = (b.acted("preview.toggle")?, b.key("preview_visible")?);
        keys(&["-P", "F3", "-M", "ctrl", "-p", "F3", "-m", "ctrl"])?;
        b.settle("release with Ctrl held completes the tap", |b| {
            Ok(b.acted("preview.toggle")? - toggles0 == 1)
        })?;
        if b.key("preview_visible")? != visible0 {
            tap("F3")?;
            b.settle("preview restored", |b| {
                Ok(b.key("preview_visible")? == visible0)
            })?;
        }
        // …and losing the window while F3 is held cancels the tap.
        let other = second_window(&mut b.run)?;
        pause(1.5); // the second window maps (and may take focus)
        b.focus_window()?;
        let toggles0 = b.acted("preview.toggle")?;
        // One wtype process holds F3: a key pressed by one process is released
        // when that process's virtual keyboard goes away.
        let mut held = keys_spawn(&["-P", "F3", "-s", "1500", "-p", "F3"])?;
        pause(0.5);
        bindings_support::focus_pid(b.run.processes[other].pid())?;
        if wait_child(&mut held, Duration::from_secs(10))?.is_none() {
            let _ = held.kill();
            let _ = held.wait();
            return Err(Error::Timeout("wtype holding F3 after 10 s".into()));
        }
        b.focus_window()?;
        pause(0.3);
        require(
            b.acted("preview.toggle")? == toggles0,
            "a hold cancelled by losing the window must not toggle",
        )?;
        b.run.processes[other].signal(rustix::process::Signal::TERM)?;
        b.run.processes[other].wait(Duration::from_secs(10))?;
        b.focus_window()?;
        b.settle("test window active again", |b| active(b, "active"))?;
        b.run
            .record("f3-release-after-deactivation", json!({"toggled": false}))?;

        // 5. F3 + Left from the path bar still steps the width.
        chord(&["ctrl"], "l")?;
        b.settle("path bar editing", |b| Ok(b.key("scope")? == "path-bar"))?;
        let (wider0, toggles0) = (b.acted("preview.width.wider")?, b.acted("preview.toggle")?);
        keys(&["-P", "F3", "-k", "Left", "-p", "F3"])?;
        pause(0.3);
        require(
            b.acted("preview.width.wider")? - wider0 == 1,
            "F3+Left from the path bar",
        )?;
        require(
            b.acted("preview.toggle")? == toggles0,
            "no toggle after the chord",
        )?;
        keys(&["-P", "F3", "-k", "Right", "-p", "F3"])?;
        b.run
            .record("f3-chord-from-path-bar", json!({"scope": "path-bar"}))?;

        // 8b. Ctrl+Left in the path bar is word motion, never region navigation.
        let left0 = b.acted("region.left")?;
        chord(&["ctrl"], "Left")?;
        pause(0.2);
        require(
            b.acted("region.left")? == left0 && b.key("scope")? == "path-bar",
            "Ctrl+Left left the path bar",
        )?;

        // 7. Ctrl+Z in the path bar is text undo, never file undo.
        tap("Escape")?;
        b.focus_file_view()?;
        let source = b.run.a.join("plain.txt");
        let renamed = b.run.a.join("renamed-by-test.txt");
        let id = b.run.job(
            "rename",
            json!({"path": path_text(&source), "new_name": "renamed-by-test.txt"}),
        )?;
        b.run.terminal(&id, "ok")?;
        require(renamed.exists() && !source.exists(), "fixture rename")?;
        let undo0 = b.acted("history.undo")?;
        chord(&["ctrl"], "l")?;
        b.settle("path bar editing", |b| Ok(b.key("scope")? == "path-bar"))?;
        keys(&["x", "y", "z"])?;
        let typed = b.run.inspect()?["path_text"].clone();
        chord(&["ctrl"], "z")?;
        pause(0.5);
        let after = b.run.inspect()?["path_text"].clone();
        require(after != typed, "Ctrl+Z in the path bar did not undo text")?;
        require(
            b.acted("history.undo")? == undo0,
            "Ctrl+Z in the path bar ran file undo",
        )?;
        require(
            renamed.exists() && !source.exists(),
            "Ctrl+Z in the path bar undid the rename",
        )?;
        b.run.record(
            "ctrl-z-in-path-bar",
            json!({"typed": typed, "after_ctrl_z": after, "file_undone": false}),
        )?;
        tap("Escape")?;
        b.focus_file_view()?;
        chord(&["ctrl"], "z")?;
        b.settle_for(
            "Ctrl+Z in the file view undoes the rename",
            Duration::from_secs(15),
            |_| Ok(source.exists() && !renamed.exists()),
        )?;
        require(b.acted("history.undo")? - undo0 == 1, "one file undo")?;
        b.run
            .record("ctrl-z-in-file-view", json!({"file_undone": true}))?;

        // 8. Region cycling and spatial moves still work.
        let next0 = b.acted("region.next")?;
        let region0 = b.key("focus_region")?;
        tap("F6")?;
        b.settle("F6 cycles", |b| Ok(b.key("focus_region")? != region0))?;
        require(b.acted("region.next")? - next0 == 1, "one cycle")?;
        b.focus_file_view()?;
        chord(&["ctrl"], "Left")?;
        b.settle("Ctrl+Left moves to the sidebar", |b| {
            Ok(b.key("focus_region")? == "sidebar")
        })?;
        b.focus_file_view()?;
        b.run.record("region-navigation", json!({"ok": true}))?;

        // 6 + 10. A dialog blocks keys and the core alike.
        let window_id = b.window_id()?;
        // Select with a real key: the list's own selection is what Ctrl+Delete reads.
        b.focus_file_view()?;
        tap("Home")?;
        pause(0.3);
        chord(&["ctrl"], "Delete")?;
        b.settle("delete confirmation open", |b| active(b, "popup_open"))?;
        let counted = ["view.mode", "view.refresh", "history.undo", "region.next"];
        let count = |b: &mut Bindings| -> Result<BTreeMap<&str, i64>> {
            counted.iter().map(|a| Ok((*a, b.acted(a)?))).collect()
        };
        let before = count(b)?;
        let view0 = b.key("view")?;
        keys(&[
            "-k", "F4", "-k", "F5", "-M", "ctrl", "-k", "z", "-k", "Tab", "-m", "ctrl",
        ])?;
        pause(0.4);
        require(count(b)? == before, "a window key acted behind the dialog")?;
        keys(&[
            "-M", "ctrl", "-k", "Tab", "-m", "ctrl", "-k", "F6", "-M", "ctrl", "-k", "Left", "-m",
            "ctrl",
        ])?;
        pause(0.3);
        let s = b.state()?;
        require(
            truthy(&s["popup_open"]) && s["focus_region"].is_null(),
            format!(
                "focus left the dialog for the window behind it: {} ({})",
                s["focus_region"], s["focus"]
            ),
        )?;
        let blocked = b.act(&window_id, "view.mode", Value::Null)?;
        require(
            blocked["result"] == "error" && b.key("view")? == view0,
            format!("core reached past the dialog: {blocked}"),
        )?;
        tap("Escape")?;
        b.settle("dialog closed", |b| Ok(!active(b, "popup_open")?))?;
        require(
            [
                source.clone(),
                b.run.a.join("café.txt"),
                b.run.a.join("file with spaces.txt"),
            ]
            .iter()
            .all(|p| p.exists()),
            "Escape must cancel the delete",
        )?;
        b.run
            .record("dialog-blocks-keys-and-core", json!({"core": blocked}))?;

        // 10. The core triggers exactly what F4 triggers.
        let log = b.run.root.join("gui.log");
        let run_lines = || -> Result<usize> {
            Ok(String::from_utf8_lossy(&fs::read(&log)?)
                .matches("bindings: run action")
                .count())
        };
        let lines0 = run_lines()?;
        let (mode0, view0) = (b.acted("view.mode")?, b.key("view")?);
        let result = b.act(&window_id, "view.mode", Value::Null)?;
        require(result["result"] == "ok", &result)?;
        b.settle("core view.mode toggles", |b| Ok(b.key("view")? != view0))?;
        require(
            b.acted("view.mode")? - mode0 == 1,
            "same executor as the key",
        )?;
        require(run_lines()? > lines0, "run_action log line")?;
        let wrong = json!(window_id.as_i64().unwrap_or(0) + 1000);
        let errors = json!({
            "wrong-window": b.act(&wrong, "view.mode", Value::Null)?,
            "unknown": b.act(&window_id, "no.such.action", Value::Null)?,
            "not-offered-here": b.act(&window_id, "cancel.selection", Value::Null)?,
        });
        for label in ["wrong-window", "unknown", "not-offered-here"] {
            let reply = &errors[label];
            require(reply["result"] == "error", format!("{label}: {reply}"))?;
        }
        tap("F4")?;
        b.settle("F4 toggles back", |b| Ok(b.key("view")? == view0))?;
        b.run
            .record("core-equals-key", json!({"ok": result, "errors": errors}))?;

        // 9. Live reload: rebinding view.mode to F9 applies without restart.
        b.write_config("[bindings]\n\"view.mode\" = \"F9\"\n")?;
        b.bindings_loaded(&json!({"view.mode": "F9"}))?;
        let view0 = b.key("view")?;
        tap("F4")?;
        pause(0.3);
        require(b.key("view")? == view0, "F4 still toggles after rebinding")?;
        tap("F9")?;
        b.settle("F9 toggles", |b| Ok(b.key("view")? != view0))?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        tap("F4")?;
        b.settle("F4 again after removing the line", |b| {
            Ok(b.key("view")? == view0)
        })?;
        b.run.record("live-reload", json!({"ok": true}))?;

        // 11. A local binding beats the window action on the same chord: the
        // resolver's order. An unavailable local action (media with nothing to
        // play) falls back to the window's, as protocol §6 says.
        b.write_config("[bindings.file-view]\n\"select.all\" = \"F4\"\n")?;
        b.bindings_loaded(&json!({"file-view": {"select.all": "F4"}}))?;
        b.focus_file_view()?;
        let (mode0, view0) = (b.acted("view.mode")?, b.key("view")?);
        let entries = dir_names(&b.run.a)?.len();
        tap("F4")?;
        b.settle("F4 selects all in the file view", |b| {
            Ok(selected(&mut b.run)?.len() == entries)
        })?;
        require(
            b.acted("view.mode")? == mode0 && b.key("view")? == view0,
            "window F4 ran past the local binding",
        )?;
        tap("Escape")?;
        chord(&["ctrl"], "Up")?;
        b.settle("header focused", |b| Ok(b.key("focus_region")? == "header"))?;
        tap("F4")?;
        b.settle("F4 in the header still toggles", |b| {
            Ok(b.key("view")? != view0)
        })?;
        tap("F4")?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.run
            .record("competing-local-binding", json!({"ok": true}))?;

        // 12. A hold survives moves inside its owning scope; a popup cancels it.
        b.focus_file_view()?;
        let (wider0, toggles0) = (b.acted("preview.width.wider")?, b.acted("preview.toggle")?);
        keys(&["-P", "F3", "-k", "F6", "-k", "Left", "-p", "F3"])?;
        pause(0.3);
        require(
            b.acted("preview.width.wider")? - wider0 == 1,
            "the hold survived a region change",
        )?;
        require(
            b.acted("preview.toggle")? == toggles0,
            "chorded release must not toggle",
        )?;
        keys(&["-P", "F3", "-k", "Right", "-p", "F3"])?;
        b.focus_file_view()?;
        tap("Home")?;
        pause(0.3);
        let toggles0 = b.acted("preview.toggle")?;
        keys(&["-P", "F3", "-M", "ctrl", "-k", "Delete", "-m", "ctrl"])?;
        b.settle("dialog opened while F3 held", |b| active(b, "popup_open"))?;
        keys(&["-p", "F3", "-k", "Escape"])?;
        b.settle("dialog closed", |b| Ok(!active(b, "popup_open")?))?;
        require(
            b.acted("preview.toggle")? == toggles0,
            "a popup must cancel the held F3",
        )?;
        b.run.record("hold-scope", json!({"ok": true}))?;

        // 13. An anchored menu is a boundary for the by-name route as well.
        for attempt in 0..2 {
            b.focus_file_view()?;
            tap("Home")?;
            pause(0.3);
            tap("Menu")?;
            b.settle("context menu focused", |b| Ok(b.key("scope")? == "menu"))?;
            let (view0, mode0) = (b.key("view")?, b.acted("view.mode")?);
            let reply = b.act(&window_id, "view.mode", Value::Null)?;
            require(
                reply["result"] == "error",
                format!("core bypassed menu boundary: {reply}"),
            )?;
            tap("F4")?;
            pause(0.2);
            require(
                b.key("scope")? == "menu"
                    && b.key("view")? == view0
                    && b.acted("view.mode")? == mode0,
                "view action reached behind menu",
            )?;
            // The first two rows are Open and Open with. Drill into the picker,
            // without launching an application, and return to the menu afterwards.
            if attempt == 0 {
                keys(&["-k", "Down", "-k", "Right"])?;
                b.settle("menu picker focused", |b| {
                    Ok(b.key("scope")? == "menu.picker.filter")
                })?;
                let reply = b.act(&window_id, "view.mode", Value::Null)?;
                require(
                    reply["result"] == "error" && b.key("view")? == view0,
                    format!("core bypassed picker boundary: {reply}"),
                )?;
                tap("Escape")?;
                b.settle("back to menu", |b| Ok(b.key("scope")? == "menu"))?;
            }
            tap("Escape")?;
            b.settle("menu dismissed", |b| Ok(b.key("scope")? == "file-view"))?;
        }
        b.run
            .record("menu-blocks-core-and-keys", json!({"repeated": 2}))?;

        // 14. Modal native focus containment must survive removal/rebinding of
        // the window's region shortcuts, including backward traversal.
        for binding in [json!([]), json!("F9")] {
            let line = if binding.is_array() { "[]" } else { "\"F9\"" };
            b.write_config(&format!(
                "[bindings]\n\"region.next\" = {line}\n\"region.previous\" = []\n"
            ))?;
            b.bindings_loaded(&json!({"region.next": binding, "region.previous": []}))?;
            b.focus_file_view()?;
            tap("Home")?;
            pause(0.2);
            chord(&["ctrl"], "Delete")?;
            b.settle("delete dialog open", |b| active(b, "popup_open"))?;
            for sequence in [
                chord_args(&["ctrl"], "Tab"),
                chord_args(&["ctrl", "shift"], "Tab"),
                chord_args(&[], "Tab"),
                chord_args(&["shift"], "Tab"),
            ] {
                keys(&sequence)?;
                pause(0.1);
                let s = b.state()?;
                require(
                    truthy(&s["popup_open"]) && s["focus_region"].is_null(),
                    format!("native traversal escaped modal boundary: {s}"),
                )?;
            }
            tap("Escape")?;
            b.settle("delete dialog dismissed", |b| Ok(!active(b, "popup_open")?))?;
        }
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.run
            .record("modal-focus-with-rebound-region-keys", json!({"ok": true}))?;

        // 15. A configured arrow alias cannot take a GTK-owned original chord.
        b.write_config("[bindings]\n\"arrow.down\" = \"Ctrl+Z\"\n")?;
        b.bindings_loaded(&json!({"arrow.down": "Ctrl+Z"}))?;
        b.focus_file_view()?;
        chord(&["ctrl"], "l")?;
        b.settle("path bar editing", |b| Ok(b.key("scope")? == "path-bar"))?;
        keys(&["review-text"])?;
        let typed = b.run.inspect()?["path_text"].clone();
        let undo0 = b.acted("history.undo")?;
        chord(&["ctrl"], "z")?;
        b.settle("native text undo with alias", |b| {
            Ok(b.run.inspect()?["path_text"] != typed)
        })?;
        require(b.acted("history.undo")? == undo0, "alias caused file undo")?;
        tap("Escape")?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.run
            .record("alias-preserves-text-undo", json!({"ok": true}))
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn file_view_region() {
    // The file view's keys through the resolver.
    session("file_view_region", MODE, |b| {
        let names = dir_names(&b.run.a)?;
        let none = |b: &mut Bindings| -> Result<bool> { Ok(selected(&mut b.run)?.is_empty()) };
        let marked = |b: &mut Bindings, count: usize| -> Result<bool> {
            Ok(selected(&mut b.run)? == names[..count])
        };
        let a = path_text(&b.run.a);
        let root = path_text(&b.run.root);
        b.focus_window()?;
        b.focus_file_view()?;
        let s = b.state()?;
        require(
            s["widget"] == "ListItem",
            format!("file view focus is not a list item: {s}"),
        )?;

        // Plain motion moves the cursor only; an alias steps like the arrow.
        tap("Escape")?;
        b.settle("nothing marked", none)?;
        tap("Home")?;
        b.settle("Home puts the cursor on the first entry", |b| {
            Ok(b.cursor_on(&names[0])? && none(b)?)
        })?;
        tap("Down")?;
        b.settle("Down moves the cursor", |b| {
            Ok(b.cursor_on(&names[1])? && none(b)?)
        })?;
        chord(&["ctrl"], "k")?;
        b.settle("Ctrl+K (alias Up) moves back", |b| {
            Ok(b.cursor_on(&names[0])? && none(b)?)
        })?;
        // The first Shift+Down marks the cursor's row and the next.
        chord(&["shift"], "Down")?;
        b.settle("Shift+Down marks", |b| marked(b, 2))?;
        b.run.record("fv-motion", json!({"ok": true}))?;

        // Escape is exact: with a modifier it does not clear.
        chord(&["shift"], "Escape")?;
        pause(0.3);
        require(
            marked(b, 2)?,
            "Shift+Escape cleared the selection (exact chords)",
        )?;
        tap("Escape")?;
        b.settle("Escape clears the selection", none)?;
        b.run.record(
            "fv-escape-exact",
            json!({"shift_escape": "no action", "escape": "cleared"}),
        )?;

        // Alt+Down: nothing (no Drake, window or GTK binding). Deep Drake's
        // parent and back keys are Ctrl+Shift+BackSpace and BackSpace.
        tap("Home")?;
        b.settle("cursor on the first entry", |b| b.cursor_on(&names[0]))?;
        chord(&["alt"], "Down")?;
        pause(0.3);
        require(
            b.cursor_on(&names[0])? && b.run.inspect()?["model_path"] == a.as_str(),
            "Alt+Down acted",
        )?;
        chord(&["ctrl", "shift"], "BackSpace")?;
        b.settle("Ctrl+Shift+BackSpace goes up", |b| {
            Ok(b.run.inspect()?["model_path"] == root.as_str())
        })?;
        tap("BackSpace")?;
        b.settle("back, A listed and focused", |b| {
            Ok(b.run.inspect()?["model_path"] == a.as_str()
                && bindings_support::names(&mut b.run)? == names
                && b.key("scope")? == "file-view")
        })?;
        pause(0.3); // the post-load focus restore lands on a row
        b.run.record(
            "fv-alt-arrows",
            json!({"alt_down": "no action", "ctrl_shift_backspace": "nav.up"}),
        )?;

        // Normal has no type-ahead: the search line finds a name.
        search_jump(b, "p")?;
        b.settle("the search moves the cursor to plain.txt", |b| {
            Ok(b.cursor_on("plain.txt")? && none(b)?)
        })?;
        tap("Escape")?;
        b.run.record("fv-search", json!({"ok": true}))?;

        // GTK's native routes follow the bindings: default, [], rebound, reused.
        tap("Home")?;
        chord(&["ctrl"], "a")?;
        b.settle("Ctrl+A selects all (default)", |b| marked(b, names.len()))?;
        tap("Escape")?;
        b.write_config("[bindings.file-view]\n\"select.all\" = []\n")?;
        b.bindings_loaded(&json!({"file-view": {"select.all": []}}))?;
        b.focus_file_view()?;
        keys(&[
            "-k", "Home", "-M", "ctrl", "-k", "a", "-k", "slash", "-m", "ctrl",
        ])?;
        pause(0.4);
        require(none(b)?, "GTK selected all although select.all = []")?;
        b.write_config("[bindings.file-view]\n\"select.all\" = \"F9\"\n")?;
        b.bindings_loaded(&json!({"file-view": {"select.all": "F9"}}))?;
        chord(&["ctrl"], "a")?;
        pause(0.3);
        require(none(b)?, "Ctrl+A still selects all after rebinding")?;
        tap("F9")?;
        b.settle("F9 selects all", |b| marked(b, names.len()))?;
        b.write_config(
            "[bindings.file-view]\n\"select.all\" = \"F9\"\n\"select.none\" = \"Ctrl+A\"\n",
        )?;
        b.bindings_loaded(&json!({"file-view": {"select.all": "F9", "select.none": "Ctrl+A"}}))?;
        chord(&["ctrl"], "a")?;
        b.settle("the freed Ctrl+A unselects all", none)?;
        // Unbinding what Down runs in this mode (shallow: move, normal: cursor)
        // stops GTK's own Down too.
        let down = if b.mode == "shallow" {
            "move.down"
        } else {
            "cursor.down"
        };
        b.write_config(&format!("[bindings.file-view]\n\"{down}\" = []\n"))?;
        b.bindings_loaded(&json!({"file-view": {down: []}}))?;
        tap("Home")?;
        b.settle("cursor on the first entry", |b| b.cursor_on(&names[0]))?;
        tap("Down")?;
        pause(0.3);
        require(
            b.cursor_on(&names[0])?,
            format!("GTK moved although {down} = []"),
        )?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.run.record(
            "fv-native-routes",
            json!({"default": "ok", "unbound": "blocked", "rebound": "ok", "reused": "ok"}),
        )?;

        // Header excursion: Tab in, arrows between headers, Escape back out. A
        // config reload re-lays out the columns, which deliberately returns focus
        // from the headers to the body; let the last one settle first.
        pause(1.5);
        b.focus_file_view()?;
        tap("Tab")?;
        b.settle("headers focused", |b| {
            Ok(b.key("scope")? == "file-view.headers")
        })?;
        let s = b.state()?;
        require(s["widget"] == "Button", format!("header focus: {s}"))?;
        tap("Right")?;
        pause(0.2);
        require(
            b.key("scope")? == "file-view.headers",
            "Right left the headers",
        )?;
        tap("Escape")?;
        b.settle("Escape returns to the body", |b| {
            Ok(b.key("scope")? == "file-view")
        })?;
        // The header actions are exact, so the file view's nav.forward takes
        // Ctrl+BackSpace on a header.
        let back_in_a = |b: &mut Bindings| -> Result<bool> {
            let state = b.run.inspect()?;
            Ok(state["model_path"] == a.as_str()
                && truthy(&state["model_loaded"])
                && truthy(&state["paths"]))
        };
        chord(&["ctrl", "shift"], "BackSpace")?;
        b.settle("up to the parent", |b| {
            Ok(b.run.inspect()?["model_path"] == root.as_str())
        })?;
        tap("BackSpace")?;
        b.settle("back in A", back_in_a)?;
        pause(1.5);
        b.focus_file_view()?;
        tap("Tab")?;
        b.settle("headers focused again", |b| {
            Ok(b.key("scope")? == "file-view.headers")
        })?;
        let forward0 = b.acted("nav.forward")?;
        chord(&["ctrl"], "BackSpace")?;
        b.settle("Ctrl+BackSpace on a header is nav.forward", |b| {
            Ok(b.acted("nav.forward")? == forward0 + 1
                && b.run.inspect()?["model_path"] == root.as_str())
        })?;
        tap("BackSpace")?;
        b.settle("back in A", back_in_a)?;
        pause(0.5);
        b.run.record(
            "fv-headers",
            json!({"ctrl_backspace_on_header": "nav.forward"}),
        )?;

        // Space must reach GTK when select.toggle still owns its native chord.
        b.focus_file_view()?;
        tap("Home")?;
        b.settle("cursor on the first entry, nothing marked", |b| {
            Ok(b.cursor_on(&names[0])? && none(b)?)
        })?;
        tap("space")?;
        b.settle("native Space marks it", |b| marked(b, 1))?;
        b.write_config("[bindings.file-view]\n\"select.toggle\" = []\n")?;
        b.bindings_loaded(&json!({"file-view": {"select.toggle": []}}))?;
        tap("space")?;
        pause(0.15);
        require(marked(b, 1)?, "unbound Space toggled selection")?;
        b.write_config("[bindings.file-view]\n\"select.toggle\" = \"F9\"\n")?;
        b.bindings_loaded(&json!({"file-view": {"select.toggle": "F9"}}))?;
        tap("F9")?;
        b.settle("rebound toggle unmarks the cursor's entry", none)?;
        tap("F9")?;
        b.settle("and marks it again", |b| marked(b, 1))?;
        b.write_config(
            "[bindings.file-view]\n\"select.toggle\" = \"F9\"\n\"select.none\" = \"space\"\n",
        )?;
        b.bindings_loaded(&json!({"file-view": {"select.toggle": "F9", "select.none": "space"}}))?;
        tap("space")?;
        b.settle("freed Space runs select.none", none)?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.run.record(
            "fv-native-space-toggle",
            json!({"default": "ok", "unbound": "blocked", "rebound": "ok", "reused": "ok"}),
        )?;

        // By name: the core runs the same file-view action under the same rules.
        let window_id = b.window_id()?;
        tap("Home")?;
        let reply = b.act(&window_id, "select.all", Value::Null)?;
        require(reply["result"] == "ok", &reply)?;
        b.settle("select.all by name", |b| marked(b, names.len()))?;
        tap("Escape")?;
        b.run.record("fv-by-name", json!({"reply": reply}))
    });
}

/// Focuses the preview with Ctrl+Right and Tabs to its document.
fn into_document(b: &mut Bindings) -> Result<()> {
    chord(&["ctrl"], "Right")?;
    b.settle("preview focused", |b| Ok(b.key("scope")? == "preview"))?;
    for _ in 0..8 {
        if b.key("widget")? == "Document" {
            return Ok(());
        }
        tap("Tab")?;
        pause(0.15);
    }
    Err(Error::Assertion(format!(
        "no Tab stop reached the document: {}",
        b.state()?
    )))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn preview_region() {
    // The preview's keys through the resolver.
    session("preview_region", MODE, |b| {
        if !preview_rich(b, "preview_region")? {
            return Ok(());
        }
        b.focus_window()?;
        b.focus_file_view()?;
        let a = path_text(&b.run.a);
        require(
            b.run.inspect()?["model_path"] == a.as_str(),
            format!("not in the fixture folder: {}", b.run.last["model_path"]),
        )?;
        notes_fixture(b)?;
        search_jump(b, "notes")?;
        b.settle("cursor on notes.md", |b| b.cursor_on("notes.md"))?;
        ensure_preview(b)?;
        pause(1.5); // the Markdown renders into its WebView

        // Toolbar: Tab steps through it (focus.next); the document is a stop too.
        into_document(b)?;
        b.run
            .record("pv-tab-into-document", json!({"widget": "Document"}))?;

        // An arrow alias in the document scrolls it (scroll.down, by Drake).
        let down0 = b.acted("scroll.down")?;
        chord(&["ctrl"], "j")?;
        b.settle("Ctrl+J scrolls the document", |b| {
            Ok(b.acted("scroll.down")? == down0 + 1)
        })?;
        // A plain arrow is the document's own scrolling (native).
        tap("Down")?;
        b.settle("Down is scroll.down too", |b| {
            Ok(b.acted("scroll.down")? == down0 + 2)
        })?;
        b.run.record("pv-document-arrows", json!({"ok": true}))?;

        // Esc chain, with a selection: first Esc clears it, focus stays; the
        // second hands focus back to the file view.
        chord(&["ctrl"], "a")?; // WebKit's own select-all
        pause(0.2);
        let (sel0, file_copy0) = (b.acted("copy.selection")?, b.acted("copy")?);
        chord(&["ctrl"], "c")?;
        b.settle("Ctrl+C copies the document selection", |b| {
            Ok(b.acted("copy.selection")? == sel0 + 1)
        })?;
        require(
            b.acted("copy")? == file_copy0,
            "Ctrl+C in the document copied files",
        )?;
        let cancel0 = b.acted("cancel")?;
        tap("Escape")?;
        pause(0.4);
        let s = b.state()?;
        require(
            s["scope"] == "preview" && b.acted("cancel")? == cancel0,
            format!("the first Esc must only clear the selection: {s}"),
        )?;
        tap("Escape")?;
        b.settle("the second Esc returns focus to the file view", |b| {
            Ok(b.key("scope")? == "file-view")
        })?;
        b.run.record("pv-escape-chain", json!({"ok": true}))?;

        // In theater, Esc without a selection leaves theater.
        chord(&["shift"], "F3")?;
        b.settle("theater on", |b| active(b, "theater"))?;
        if b.key("widget")? != "Document" {
            if b.key("scope")? != "preview" {
                into_document(b)?;
            }
            for _ in 0..8 {
                if b.key("widget")? == "Document" {
                    break;
                }
                tap("Tab")?;
                pause(0.15);
            }
        }
        tap("Escape")?;
        b.settle("Esc leaves theater", |b| Ok(!active(b, "theater")?))?;
        b.run.record("pv-escape-theater", json!({"ok": true}))?;

        // Rebinding: the document's scroll moved to F9; plain Down does nothing.
        b.write_config("[bindings.preview]\n\"scroll.down\" = \"F9\"\n")?;
        b.bindings_loaded(&json!({"preview": {"scroll.down": "F9"}}))?;
        pause(1.5); // a config reload re-renders the preview's document
        b.focus_file_view()?;
        into_document(b)?;
        let (down0, next0) = (b.acted("scroll.down")?, b.acted("focus.next")?);
        tap("Down")?;
        // The freed Down falls back to the next bound action, the toolbar step
        // (focus.next has Down by default), never to WebKit's own scrolling.
        b.settle("Down falls back to focus.next", |b| {
            Ok(b.acted("focus.next")? == next0 + 1)
        })?;
        require(
            b.acted("scroll.down")? == down0,
            "Down still scrolled after rebinding",
        )?;
        into_document(b)?;
        tap("F9")?;
        b.settle("F9 scrolls", |b| Ok(b.acted("scroll.down")? == down0 + 1))?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        tap("Escape")?;
        b.focus_file_view()?;
        b.run.record("pv-rebound-scroll", json!({"ok": true}))
    });
}

/// The pane's state the clipboard keys could reach from another region:
/// the clipboard, the three actions' counts, the marks and folder `A`.
struct PaneClipboard {
    clipboard: Value,
    marks: Vec<String>,
    copy: i64,
    cut: i64,
    paste: i64,
}

impl PaneClipboard {
    fn read(b: &mut Bindings) -> Result<Self> {
        Ok(PaneClipboard {
            clipboard: b.run.inspect()?["snapshot"]["clipboard"].clone(),
            marks: selected(&mut b.run)?,
            copy: b.acted("copy")?,
            cut: b.acted("cut")?,
            paste: b.acted("paste")?,
        })
    }

    /// Fails when anything of the pane moved since `self` was read.
    fn unchanged(&self, b: &mut Bindings, place: &str) -> Result<()> {
        let now = PaneClipboard::read(b)?;
        require(now.copy == self.copy, format!("Ctrl+C in {place} copied"))?;
        require(now.cut == self.cut, format!("Ctrl+X in {place} cut"))?;
        require(now.paste == self.paste, format!("Ctrl+V in {place} pasted"))?;
        require(
            now.clipboard == self.clipboard,
            format!("the clipboard changed in {place}: {}", now.clipboard),
        )?;
        require(
            !b.run.a.join("B-only.txt").exists(),
            format!("Ctrl+V in {place} pasted into the pane's folder"),
        )?;
        require(
            now.marks == self.marks,
            format!("the marks changed in {place}"),
        )
    }
}

/// A pane with marks and a file on the clipboard: `B-only.txt` copied from
/// `B`, then all of `A` marked with the cursor on `notes.md`.
fn pane_with_marks(b: &mut Bindings) -> Result<PaneClipboard> {
    b.focus_window()?;
    let other = b.run.b.clone();
    b.run.goto(&other)?;
    b.focus_file_view()?;
    search_jump(b, "B-only")?;
    b.settle("cursor on B-only.txt", |b| b.cursor_on("B-only.txt"))?;
    chord(&["ctrl"], "c")?;
    let copied = path_text(&other.join("B-only.txt"));
    b.settle("B-only.txt is copied", |b| {
        Ok(b.run.inspect()?["snapshot"]["clipboard"]["paths"][0] == copied.as_str())
    })?;
    let a = b.run.a.clone();
    b.run.goto(&a)?;
    b.focus_file_view()?;
    notes_fixture(b)?;
    search_jump(b, "notes")?;
    b.settle("cursor on notes.md", |b| b.cursor_on("notes.md"))?;
    chord(&["ctrl"], "a")?;
    b.settle(
        "the pane has marks",
        |b| Ok(selected(&mut b.run)?.len() > 1),
    )?;
    PaneClipboard::read(b)
}

/// Ctrl+C, Ctrl+X and Ctrl+V where focus is, then a moment for any of them
/// to land.
fn clipboard_keys(keys: &[&str]) -> Result<()> {
    for key in keys {
        chord(&["ctrl"], key)?;
    }
    pause(0.6);
    Ok(())
}

/// Keys go only to the region that has focus: the header's buttons own
/// nothing for the clipboard keys, so the pane's marks and folder behind
/// them stay untouched.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn region_clipboard_header() {
    session("region_clipboard_header", MODE, |b| {
        let before = pane_with_marks(b)?;
        chord(&["ctrl"], "Up")?;
        b.settle("a header button focused", |b| {
            let s = b.state()?;
            Ok(s["focus_region"] == "header" && s["widget"] == "Button")
        })?;
        clipboard_keys(&["c", "x", "v"])?;
        before.unchanged(b, "the header")?;
        // The file list keeps the keys, an empty one included.
        let empty = b.run.root.join("empty");
        fs::create_dir(&empty)?;
        b.run.goto_with(&empty, true, true)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "v")?;
        b.settle("Ctrl+V in an empty file list pastes", |_| {
            Ok(empty.join("B-only.txt").exists())
        })?;
        b.run.record("region-clipboard-header", json!({"ok": true}))
    });
}

/// A preview toolbar control owns nothing for the clipboard keys.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn region_clipboard_preview_toolbar() {
    session("region_clipboard_preview_toolbar", MODE, |b| {
        if !preview_rich(b, "region_clipboard_preview_toolbar")? {
            return Ok(());
        }
        let before = pane_with_marks(b)?;
        ensure_preview(b)?;
        pause(1.5); // the Markdown renders into its WebView
        chord(&["ctrl"], "Right")?;
        b.settle("a preview toolbar control focused", |b| {
            let s = b.state()?;
            Ok(s["scope"] == "preview" && s["widget"] == "Button")
        })?;
        clipboard_keys(&["c", "x", "v"])?;
        before.unchanged(b, "the preview toolbar")?;
        b.run
            .record("region-clipboard-preview-toolbar", json!({"ok": true}))
    });
}

/// In a preview document Ctrl+C copies the selected text; Ctrl+X and
/// Ctrl+V do nothing, and none of the three reaches the pane.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn region_clipboard_preview_document() {
    session("region_clipboard_preview_document", MODE, |b| {
        if !preview_rich(b, "region_clipboard_preview_document")? {
            return Ok(());
        }
        let before = pane_with_marks(b)?;
        ensure_preview(b)?;
        pause(1.5); // the Markdown renders into its WebView
        into_document(b)?;
        clipboard_keys(&["x", "v"])?;
        before.unchanged(b, "the preview document")?;
        let text0 = b.acted("copy.selection")?;
        chord(&["ctrl"], "c")?;
        b.settle("Ctrl+C copies the document's text", |b| {
            Ok(b.acted("copy.selection")? == text0 + 1)
        })?;
        before.unchanged(b, "the preview document")?;
        b.run
            .record("region-clipboard-preview-document", json!({"ok": true}))
    });
}

/// The actions that act on a pane's marks or cursor row and have a default
/// key outside the clipboard: what each region's keys could reach.
const PANE_FILE_ACTIONS: [&str; 5] = [
    "file.trash",
    "file.delete",
    "file.rename",
    "link.edit",
    "menu.context",
];

/// What a file operation on the pane's marks or cursor would change: folder
/// `A` on disk, the trash, the undo history, the marks, the action counts,
/// an open rename or confirmation.
struct PaneFiles {
    names: Vec<String>,
    trash: Vec<String>,
    depth: Value,
    marks: Vec<String>,
    acted: Vec<i64>,
}

impl PaneFiles {
    fn read(b: &mut Bindings) -> Result<Self> {
        let trash_dir = b.run.root.join("data/Trash/files");
        let trash = if trash_dir.exists() {
            dir_names(&trash_dir)?
        } else {
            Vec::new()
        };
        let mut acted = Vec::new();
        for action in PANE_FILE_ACTIONS {
            acted.push(b.acted(action)?);
        }
        Ok(PaneFiles {
            names: dir_names(&b.run.a)?,
            trash,
            depth: b.run.inspect()?["history_depth"].clone(),
            marks: selected(&mut b.run)?,
            acted,
        })
    }

    /// Fails when a file operation started from `place` since `self` was read.
    fn unchanged(&self, b: &mut Bindings, place: &str) -> Result<()> {
        let now = PaneFiles::read(b)?;
        for ((action, then), was) in PANE_FILE_ACTIONS.iter().zip(&now.acted).zip(&self.acted) {
            require(then == was, format!("{action} ran from {place}"))?;
        }
        require(
            now.trash == self.trash,
            format!("{place}: files went to the trash: {:?}", now.trash),
        )?;
        require(
            now.names == self.names,
            format!("{place}: folder A changed on disk: {:?}", now.names),
        )?;
        require(
            now.depth == self.depth,
            format!("{place}: a file operation entered the undo history"),
        )?;
        require(
            now.marks == self.marks,
            format!("{place}: the marks changed"),
        )?;
        let s = b.state()?;
        require(
            !truthy(&s["popup_open"]),
            format!("{place}: a confirmation or menu opened"),
        )?;
        require(
            s["renaming"].is_null(),
            format!("{place}: a rename started"),
        )
    }
}

/// Back into the pane's file list from any region with real keys.
fn back_to_list(b: &mut Bindings) -> Result<()> {
    let scope = b.key("scope")?;
    if scope == "tab-strip" || scope == "file-view.headers" {
        tap("Tab")?;
        b.settle("back in the file list", |b| {
            Ok(b.key("scope")? == "file-view")
        })?;
    }
    b.focus_file_view()
}

/// Keys go only to the region that has focus: with marks and a cursor in
/// the pane, Delete, Ctrl+Delete and F2 (and Shift+F10 on a header button)
/// pressed on a sidebar place, in the header, the tab strip, the column
/// headers and the preview neither trash, delete, rename nor open anything
/// for the pane's files; the by-name route refuses `file.trash` there too.
/// The file list keeps the keys.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn region_pane_file_keys() {
    session("region_pane_file_keys", MODE, |b| {
        b.focus_window()?;
        b.focus_file_view()?;
        ensure_in_a(b)?;
        // A second tab, so the strip shows and takes focus.
        let tabs0 = b.acted("tab.new")?;
        chord(&["ctrl"], "t")?;
        b.settle("a second tab", |b| Ok(b.acted("tab.new")? == tabs0 + 1))?;
        b.settle("the strip shows", |b| {
            Ok(truthy(&b.run.inspect()?["tabs"]["strip_shown"]))
        })?;
        pane_with_marks(b)?;
        let before = PaneFiles::read(b)?;
        require(before.marks.len() > 1, "the pane has no marks to protect")?;
        let keys_tried = |b: &mut Bindings, place: &str, menu_key: bool| -> Result<()> {
            tap("Delete")?;
            chord(&["ctrl"], "Delete")?;
            tap("F2")?;
            if menu_key {
                chord(&["shift"], "F10")?;
            }
            pause(0.6);
            before.unchanged(b, place)
        };
        let mut visited = Vec::new();

        // A sidebar place (not a shelf item).
        chord(&["ctrl"], "Left")?;
        b.settle("a sidebar place focused", |b| {
            let s = b.state()?;
            Ok(s["scope"] == "sidebar" && s["widget"] == "ListBoxRow")
        })?;
        require(
            shelf_item(b)?.is_empty(),
            "focus landed on a shelf item, not a place",
        )?;
        keys_tried(b, "a sidebar place", false)?;
        let window = b.window_id()?;
        let reply = b.act(&window, "file.trash", Value::Null)?;
        require(
            !no_error(&reply),
            format!("file.trash by name from a sidebar place ran: {reply}"),
        )?;
        before.unchanged(b, "a sidebar place, by name")?;
        visited.push("sidebar place");
        back_to_list(b)?;

        // A header button.
        chord(&["ctrl"], "Up")?;
        b.settle("a header button focused", |b| {
            let s = b.state()?;
            Ok(s["focus_region"] == "header" && s["widget"] == "Button")
        })?;
        keys_tried(b, "the header", true)?;
        visited.push("header");
        back_to_list(b)?;

        // The tab strip.
        chord(&["alt"], "k")?;
        b.settle("the tab strip focused", |b| {
            Ok(b.key("scope")? == "tab-strip")
        })?;
        keys_tried(b, "the tab strip", false)?;
        visited.push("tab strip");
        back_to_list(b)?;

        // The column headers.
        require(
            b.key("view")? == "Detail",
            "the column headers need the detail view",
        )?;
        tap("Tab")?;
        b.settle("a column header focused", |b| {
            Ok(b.key("scope")? == "file-view.headers")
        })?;
        keys_tried(b, "the column headers", false)?;
        visited.push("column headers");
        back_to_list(b)?;

        // The preview: a toolbar control, then the document.
        if preview_rich(b, "region_pane_file_keys: the preview")? {
            ensure_preview(b)?;
            pause(1.5); // the Markdown renders into its WebView
            chord(&["ctrl"], "Right")?;
            b.settle("a preview toolbar control focused", |b| {
                let s = b.state()?;
                Ok(s["scope"] == "preview" && s["widget"] == "Button")
            })?;
            keys_tried(b, "a preview toolbar control", true)?;
            visited.push("preview toolbar");
            back_to_list(b)?;
            into_document(b)?;
            keys_tried(b, "the preview document", false)?;
            visited.push("preview document");
            back_to_list(b)?;
        }

        // The file list keeps the keys: F2 renames the cursor's file.
        b.settle("the cursor is back on notes.md", |b| {
            b.cursor_on("notes.md")
        })?;
        let renames0 = b.acted("file.rename")?;
        tap("F2")?;
        b.settle("F2 in the file list renames", |b| {
            Ok(b.acted("file.rename")? == renames0 + 1 && !b.key("renaming")?.is_null())
        })?;
        tap("Escape")?;
        b.settle("the rename is cancelled", |b| {
            Ok(b.key("renaming")?.is_null())
        })?;
        // And Delete trashes the marks.
        let trash_dir = b.run.root.join("data/Trash/files");
        tap("Delete")?;
        b.settle_for(
            "Delete in the file list trashes the marks",
            Duration::from_secs(10),
            |_| Ok(trash_dir.exists() && dir_names(&trash_dir)?.len() == before.marks.len()),
        )?;
        b.run
            .record("region-pane-file-keys", json!({"regions": visited}))
    });
}

fn sidebar_row(b: &mut Bindings) -> Result<i64> {
    Ok(b.key("sidebar_row")?.as_i64().unwrap_or(-1))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn sidebar_region() {
    session("sidebar_region", MODE, |b| {
        let enter = |b: &mut Bindings| -> Result<()> {
            b.focus_file_view()?;
            chord(&["ctrl"], "Left")?;
            b.settle("sidebar row focused", |b| {
                let s = b.state()?;
                Ok(s["scope"] == "sidebar" && s["widget"] == "ListBoxRow")
            })
        };
        let (a, b_dir) = (path_text(&b.run.a), path_text(&b.run.b));
        let row_is = |n: i64| move |b: &mut Bindings| -> Result<bool> { Ok(sidebar_row(b)? == n) };

        enter(b)?;
        tap("Home")?;
        b.settle("first sidebar row", row_is(0))?;
        tap("Up")?;
        b.settle("sidebar wraps upwards", |b| Ok(sidebar_row(b)? > 0))?;
        let last = b.key("sidebar_row")?;
        tap("Down")?;
        b.settle("sidebar wraps downwards", row_is(0))?;
        chord(&["ctrl"], "j")?;
        b.settle("sidebar alias moves one row", row_is(1))?;
        tap("Tab")?;
        b.settle("sidebar next partition", row_is(2))?;
        chord(&["shift"], "Tab")?;
        b.settle("sidebar previous partition", row_is(0))?;
        chord(&["shift"], "Down")?;
        pause(0.15);
        require(
            sidebar_row(b)? == 0,
            "Shift+Down escaped exact sidebar binding",
        )?;
        for modifier in ["alt", "logo"] {
            chord(&[modifier], "Tab")?;
            pause(0.1);
            require(
                sidebar_row(b)? == 0,
                format!("{modifier}+Tab still changes sidebar partition"),
            )?;
        }
        b.run
            .record("sidebar-wrap-partitions-alias", json!({"last_row": last}))?;

        // Default, unbound, rebound, reused: assert actual focus and navigation.
        b.write_config(
            "[bindings.sidebar]\n\"move.down\" = []\n\"confirm\" = []\n\"focus.next-group\" = []\n",
        )?;
        b.bindings_loaded(
            &json!({"sidebar": {"move.down": [], "confirm": [], "focus.next-group": []}}),
        )?;
        let cwd0 = cwd(b)?;
        for key in ["Down", "Return", "Tab", "space"] {
            tap(key)?;
        }
        pause(0.2);
        require(
            sidebar_row(b)? == 0 && cwd(b)? == cwd0,
            "unbound sidebar native route acted",
        )?;
        b.write_config(
            "[bindings.sidebar]\n\"move.down\" = \"F9\"\n\"confirm\" = \"F10\"\n\"focus.next-group\" = \"Down\"\n",
        )?;
        b.bindings_loaded(
            &json!({"sidebar": {"move.down": "F9", "confirm": "F10", "focus.next-group": "Down"}}),
        )?;
        tap("F9")?;
        b.settle("rebound sidebar move", row_is(1))?;
        tap("Down")?;
        b.settle("freed Down advances partition", row_is(2))?;
        keys(&["-k", "Home", "-k", "F9", "-k", "F10"])?;
        b.settle("rebound row activation navigates", |b| {
            Ok(cwd(b)? == b_dir.as_str())
        })?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        enter(b)?;
        keys(&["-k", "Home", "-k", "Menu"])?;
        b.settle("favourite menu opens", |b| Ok(b.key("scope")? == "menu"))?;
        tap("Escape")?;
        b.settle("menu restores sidebar focus", |b| {
            Ok(b.key("scope")? == "sidebar")
        })?;
        let window_id = b.window_id()?;
        let reply = b.act(&window_id, "move.down", Value::Null)?;
        require(no_error(&reply), reply.to_string())?;
        b.settle("core sidebar motion", row_is(1))?;
        keys(&["-k", "Home", "-k", "Return"])?;
        b.settle("native sidebar activation", |b| Ok(cwd(b)? == a.as_str()))?;
        b.focus_file_view()?;
        // A locally rebound global chord wins without arming its window gesture.
        enter(b)?;
        b.write_config(
            "[bindings.sidebar]\n\"move.down\" = { keys = \"F9\", trigger = \"release\", repeat = false }\n",
        )?;
        b.bindings_loaded(&json!({"sidebar": {"move.down":
            {"keys": "F9", "trigger": "release", "repeat": false}}}))?;
        tap("Home")?;
        b.settle("first row before release test", row_is(0))?;
        let presses = b.presses("F9")?;
        let mut held = keys_spawn(&["-P", "F9", "-s", "1000", "-p", "F9"])?;
        let checked = (|| -> Result<()> {
            b.settle("release key pressed", |b| Ok(b.presses("F9")? > presses))?;
            require(sidebar_row(b)? == 0, "release action ran on press")
        })();
        if checked.is_err() {
            let _ = held.wait();
        }
        checked?;
        let status = wait_child(&mut held, Duration::from_secs(5))?
            .ok_or_else(|| Error::Timeout("wtype holding F9 after 5 s".into()))?;
        require(status.success(), "wtype release failed")?;
        b.settle("region action runs on captured release", row_is(1))?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.focus_file_view()?;
        // GTK's single-selection Ctrl+Space route is separately configurable.
        enter(b)?;
        keys(&["-k", "Home", "-k", "Down"])?;
        b.settle("sidebar row selected", |b| {
            Ok(b.key("sidebar_selected")? == 1)
        })?;
        chord(&["ctrl"], "space")?;
        b.settle("native sidebar selection toggle", |b| {
            Ok(b.key("sidebar_selected")?.is_null())
        })?;
        b.write_config("[bindings.sidebar]\n\"select.toggle\" = []\n")?;
        b.bindings_loaded(&json!({"sidebar": {"select.toggle": []}}))?;
        chord(&["ctrl"], "space")?;
        pause(0.1);
        require(
            b.key("sidebar_selected")?.is_null(),
            "unbound native sidebar toggle acted",
        )?;
        b.write_config("[bindings.sidebar]\n\"select.toggle\" = \"F9\"\n")?;
        b.bindings_loaded(&json!({"sidebar": {"select.toggle": "F9"}}))?;
        tap("F9")?;
        b.settle("rebound sidebar toggle activates unselected row", |b| {
            Ok(cwd(b)? == b_dir.as_str())
        })?;
        enter(b)?;
        tap("Home")?;
        b.write_config(
            "[bindings.sidebar]\n\"select.toggle\" = \"F9\"\n\"move.down\" = \"Ctrl+space\"\n",
        )?;
        b.bindings_loaded(&json!({"sidebar": {"select.toggle": "F9", "move.down": "Ctrl+space"}}))?;
        chord(&["ctrl"], "space")?;
        b.settle("freed sidebar toggle key moves row", row_is(1))?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        keys(&["-k", "Home", "-k", "space"])?;
        b.settle("native sidebar Space activates", |b| {
            Ok(cwd(b)? == a.as_str())
        })?;
        b.focus_file_view()?;
        b.run.record(
            "sidebar-native-unbind-rebind-menu-core",
            json!({"ok": true}),
        )
    });
}

/// The focused shelf item's path; empty off the shelf.
fn shelf_item(b: &mut Bindings) -> Result<String> {
    Ok(b.key("shelf_item")?.as_str().unwrap_or_default().to_owned())
}

fn shelf_len(b: &mut Bindings) -> Result<usize> {
    Ok(b.run.inspect()?["shelf"].as_array().map_or(0, Vec::len))
}

/// The shelf in the sidebar's focus cycle: Down from the last place enters
/// its items and Up leaves them, Tab takes it as one more group, the ends
/// wrap; Ctrl+C copies an item, Delete takes it off the shelf (never to the
/// trash), the menu runs the same actions, and an emptied shelf hands focus
/// back to the places.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn shelf_keyboard() {
    let stock = |run: &mut harness::Run| -> Result<()> {
        let dir = run.root.join("home/.local/state/drake");
        fs::create_dir_all(&dir)?;
        let mut bytes = Vec::new();
        for path in [
            run.a.join("plain.txt"),
            run.a.join("café.txt"),
            run.b.join("B-only.txt"),
        ] {
            bytes.extend_from_slice(path.as_os_str().as_encoded_bytes());
            bytes.push(0);
        }
        fs::write(dir.join("shelf"), bytes)?;
        Ok(())
    };
    bindings_support::session_prepared("shelf_keyboard", MODE, stock, |b| {
        let (plain, cafe, b_only) = (
            path_text(&b.run.a.join("plain.txt")),
            path_text(&b.run.a.join("café.txt")),
            path_text(&b.run.b.join("B-only.txt")),
        );
        b.settle("the shelf is loaded", |b| Ok(shelf_len(b)? == 3))?;
        b.focus_window()?;
        let enter = |b: &mut Bindings| -> Result<()> {
            b.focus_file_view()?;
            chord(&["ctrl"], "Left")?;
            b.settle("sidebar row focused", |b| {
                let s = b.state()?;
                Ok(s["scope"] == "sidebar" && s["widget"] == "ListBoxRow")
            })
        };
        let on = |path: &str| {
            let path = path.to_owned();
            move |b: &mut Bindings| -> Result<bool> { Ok(shelf_item(b)? == path) }
        };

        // Down from the last place enters the shelf, Up leaves it again.
        enter(b)?;
        tap("End")?;
        b.settle("last sidebar place", |b| {
            Ok(sidebar_row(b)? > 0 && shelf_item(b)?.is_empty())
        })?;
        let last_place = sidebar_row(b)?;
        tap("Down")?;
        b.settle("Down enters the shelf", on(&plain))?;
        tap("Down")?;
        b.settle("Down moves inside the shelf", on(&cafe))?;
        tap("Up")?;
        b.settle("Up moves inside the shelf", on(&plain))?;
        tap("Up")?;
        b.settle("Up leaves the shelf", |b| {
            Ok(shelf_item(b)?.is_empty() && sidebar_row(b)? == last_place)
        })?;
        // The ends wrap through the shelf.
        tap("Home")?;
        b.settle("first sidebar row", |b| Ok(sidebar_row(b)? == 0))?;
        tap("Up")?;
        b.settle("Up from the top wraps to the last shelf item", on(&b_only))?;
        tap("Down")?;
        b.settle("Down from the last shelf item wraps to the top", |b| {
            Ok(sidebar_row(b)? == 0 && shelf_item(b)?.is_empty())
        })?;
        // Tab: the shelf is the sidebar's last group.
        let mut groups = 0;
        while shelf_item(b)?.is_empty() {
            require(groups < 6, "Tab never reached the shelf")?;
            let before = (sidebar_row(b)?, shelf_item(b)?);
            tap("Tab")?;
            b.settle("Tab moves to the next group", |b| {
                Ok((sidebar_row(b)?, shelf_item(b)?) != before)
            })?;
            groups += 1;
        }
        require(
            shelf_item(b)? == plain,
            "Tab lands on the shelf's first item",
        )?;
        tap("Tab")?;
        b.settle("Tab from the shelf wraps to the first group", |b| {
            Ok(sidebar_row(b)? == 0 && shelf_item(b)?.is_empty())
        })?;
        chord(&["shift"], "Tab")?;
        b.settle(
            "Shift+Tab from the first group lands on the shelf",
            on(&plain),
        )?;
        b.run.record(
            "shelf-focus-cycle",
            json!({"last_place": last_place, "groups_before_shelf": groups}),
        )?;

        // Ctrl+C copies the item; Ctrl+X and Ctrl+V own nothing there.
        chord(&["ctrl"], "c")?;
        b.settle("Ctrl+C copies the shelf item", |b| {
            Ok(b.run.inspect()?["snapshot"]["clipboard"]["paths"] == json!([plain]))
        })?;
        let (cut0, paste0) = (b.acted("cut")?, b.acted("paste")?);
        chord(&["ctrl"], "x")?;
        chord(&["ctrl"], "v")?;
        pause(0.3);
        require(
            b.acted("cut")? == cut0 && b.acted("paste")? == paste0 && shelf_len(b)? == 3,
            "Ctrl+X or Ctrl+V acted on a shelf item",
        )?;

        // Delete takes the item off the shelf, the file stays, nothing goes
        // to the trash; focus moves on to the item now at that index.
        tap("Down")?;
        b.settle("on the second item", on(&cafe))?;
        let trash0 = b.acted("file.trash")?;
        tap("Delete")?;
        b.settle("Delete takes the item off the shelf", |b| {
            Ok(shelf_len(b)? == 2 && shelf_item(b)? == b_only)
        })?;
        require(
            b.run.a.join("café.txt").exists() && b.acted("file.trash")? == trash0,
            "Delete on a shelf item reached the file",
        )?;
        // Unbound, Delete still never trashes from the shelf.
        b.write_config("[bindings.sidebar]\n\"shelf.remove\" = []\n")?;
        b.bindings_loaded(&json!({"sidebar": {"shelf.remove": []}}))?;
        tap("Delete")?;
        pause(0.3);
        require(
            shelf_len(b)? == 2
                && b.acted("file.trash")? == trash0
                && b.run.b.join("B-only.txt").exists(),
            "unbound Delete on a shelf item acted",
        )?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        let remaining = shelf_len(b)?;
        b.run
            .record("shelf-keys", json!({"remaining": remaining}))?;

        // The menu: Escape keeps the item; Copy here copies into the
        // focused pane's folder and, by default, takes the item off.
        let dest = b.run.dest.clone();
        b.run.goto(&dest)?;
        enter(b)?;
        if shelf_item(b)?.is_empty() {
            tap("End")?;
            b.settle("last place", |b| Ok(sidebar_row(b)? == last_place))?;
            tap("Down")?;
        }
        b.settle("back on the shelf", on(&plain))?;
        park_pointer()?;
        tap("Menu")?;
        b.settle("the shelf item's menu opens", |b| {
            Ok(b.key("scope")? == "menu")
        })?;
        pause(0.3); // the popover's surface takes keys a moment after it maps
        b.run.screenshot_sized("shelf-item-menu", 900, 520)?;
        tap("Escape")?;
        b.settle("Escape returns to the shelf item", on(&plain))?;
        tap("Menu")?;
        b.settle("the menu opens again", |b| Ok(b.key("scope")? == "menu"))?;
        pause(0.3);
        tap("Return")?;
        b.settle_for(
            "Copy here copies the item into the pane's folder",
            Duration::from_secs(15),
            |b| Ok(dest.join("plain.txt").exists() && shelf_len(b)? == 1),
        )?;
        require(
            b.run.a.join("plain.txt").exists(),
            "Copy here moved the file",
        )?;
        // The last item goes: focus returns to the last place. The sidebar
        // lands on the shelf item it last had focus on, if any.
        enter(b)?;
        if shelf_item(b)?.is_empty() {
            tap("End")?;
            b.settle("last place", |b| Ok(sidebar_row(b)? == last_place))?;
            tap("Down")?;
        }
        b.settle("on the last item", on(&b_only))?;
        tap("Delete")?;
        b.settle("an emptied shelf hands focus to the last place", |b| {
            Ok(shelf_len(b)? == 0
                && b.key("scope")? == "sidebar"
                && shelf_item(b)?.is_empty()
                && sidebar_row(b)? == last_place)
        })?;
        b.focus_file_view()?;
        b.run.record("shelf-menu-and-empty", json!({"ok": true}))
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn header_region() {
    session("header_region", MODE, |b| {
        let enter = |b: &mut Bindings| -> Result<()> {
            b.focus_file_view()?;
            chord(&["ctrl"], "Up")?;
            b.settle("header button focused", |b| {
                let s = b.state()?;
                Ok(s["scope"] == "header" && s["widget"] == "Button")
            })
        };
        let focus = |b: &mut Bindings| b.key("header_focus");

        enter(b)?;
        let first = focus(b)?;
        chord(&["shift"], "Tab")?;
        b.settle("header wraps backwards", |b| Ok(focus(b)? != first))?;
        let last = focus(b)?;
        tap("Tab")?;
        b.settle("header wraps forward", |b| Ok(focus(b)? == first))?;
        // Ctrl+K is Up, the header's previous (normal has no Left alias; h/l there).
        chord(&["ctrl"], "k")?;
        b.settle("header alias wraps backwards", |b| Ok(focus(b)? == last))?;
        let visible = b.key("preview_visible")?;
        tap("Return")?;
        b.settle("native header activation", |b| {
            Ok(b.key("preview_visible")? != visible)
        })?;
        b.write_config("[bindings.header]\n\"confirm.control\" = []\n\"focus.next\" = []\n")?;
        b.bindings_loaded(&json!({"header": {"confirm.control": [], "focus.next": []}}))?;
        let visible = b.key("preview_visible")?;
        for key in ["Return", "space", "Tab", "Right", "Down"] {
            tap(key)?;
        }
        pause(0.2);
        require(
            focus(b)? == last && b.key("preview_visible")? == visible,
            "unbound header key acted natively",
        )?;
        b.write_config(
            "[bindings.header]\n\"confirm.control\" = \"F9\"\n\"focus.next\" = \"F10\"\n\"focus.previous\" = \"Return\"\n",
        )?;
        b.bindings_loaded(&json!({"header":
            {"confirm.control": "F9", "focus.next": "F10", "focus.previous": "Return"}}))?;
        tap("F9")?;
        b.settle("rebound header activation", |b| {
            Ok(b.key("preview_visible")? != visible)
        })?;
        tap("F10")?;
        b.settle("rebound header focus", |b| Ok(focus(b)? == first))?;
        tap("Return")?;
        b.settle("freed Return runs focus action", |b| Ok(focus(b)? == last))?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        let before = focus(b)?;
        let count = b.acted("focus.next")?;
        for modifier in ["alt", "shift", "logo"] {
            chord(&[modifier], "Down")?;
            pause(0.1);
            require(
                b.acted("focus.next")? == count && focus(b)? == before,
                format!("{modifier}+Down still wraps header"),
            )?;
        }
        let window_id = b.window_id()?;
        let reply = b.act(&window_id, "focus.next", Value::Null)?;
        require(no_error(&reply), reply.to_string())?;
        b.settle("core header focus", |b| Ok(focus(b)? == first))?;
        b.focus_file_view()?;
        b.run.record(
            "header-wrap-native-unbind-rebind-alias-core",
            json!({"first": first, "last": last}),
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn path_bar_field() {
    // The path bar's keys through the resolver.
    session("path_bar_field", MODE, |b| {
        let edit = |b: &mut Bindings| -> Result<()> {
            b.focus_file_view()?;
            chord(&["ctrl"], "l")?;
            b.settle("path bar editing", |b| {
                Ok(b.key("scope")? == "path-bar" && truthy(&b.run.inspect()?["path_editing"]))
            })
        };
        let retype = |b: &mut Bindings, path: &str| -> Result<()> {
            chord(&["ctrl"], "u")?;
            b.settle("path entry cleared", |b| {
                Ok(!truthy(&b.run.inspect()?["path_text"]))
            })?;
            keys(&[path])?;
            b.settle("path typed", |b| Ok(b.run.inspect()?["path_text"] == path))
        };
        let editing =
            |b: &mut Bindings| -> Result<bool> { Ok(truthy(&b.run.inspect()?["path_editing"])) };

        let start = text(&cwd(b)?, "cwd")?.to_owned();
        edit(b)?;
        // Exact chords: modified Escape does not cancel; plain Escape does.
        for modifier in ["shift", "ctrl", "alt"] {
            chord(&[modifier], "Escape")?;
            pause(0.1);
            require(
                editing(b)?,
                format!("{modifier}+Escape still cancels the path bar"),
            )?;
        }
        // Modified Up/Down stay the field's: GtkWindow must not move focus out.
        for modifier in ["ctrl", "shift"] {
            for arrow in ["Down", "Up"] {
                chord(&[modifier], arrow)?;
                pause(0.1);
                require(
                    b.key("scope")? == "path-bar" && editing(b)?,
                    format!("{modifier}+{arrow} left the path bar"),
                )?;
            }
        }
        tap("Escape")?;
        b.settle("Escape leaves the path bar", |b| {
            Ok(!editing(b)? && b.key("scope")? == "file-view")
        })?;
        // KP_Enter confirms like Return.
        let other = if start == path_text(&b.run.a) {
            path_text(&b.run.b)
        } else {
            path_text(&b.run.a)
        };
        edit(b)?;
        retype(b, &other)?;
        tap("KP_Enter")?;
        b.settle("KP_Enter navigates", |b| Ok(cwd(b)? == other.as_str()))?;
        edit(b)?;
        retype(b, &start)?;
        tap("Return")?;
        b.settle("Return navigates", |b| Ok(cwd(b)? == start.as_str()))?;
        // Completion: Tab accepts the ghost. Deep Drake's field has no parent
        // key: Alt+Up is the strip's entry key, a window key a text field
        // refuses, so the typed text stays.
        let root = path_text(&b.run.root);
        let completed = format!("{root}/B/");
        edit(b)?;
        retype(b, &format!("{root}/B"))?;
        b.settle("completion for B", |b| {
            Ok(b.run.inspect()?["path_selected"]
                .as_str()
                .unwrap_or("")
                .ends_with("/B"))
        })?;
        tap("Tab")?;
        b.settle("Tab accepts the completion", |b| {
            Ok(b.run.inspect()?["path_text"] == completed.as_str())
        })?;
        let ups = b.acted("nav.up")?;
        chord(&["alt"], "Up")?;
        pause(0.3);
        require(
            b.acted("nav.up")? == ups
                && b.run.inspect()?["path_text"] == completed.as_str()
                && cwd(b)? == start.as_str(),
            "Alt+Up acted in the path field",
        )?;
        let segments = b.acted("delete.segment")?;
        chord(&["ctrl"], "BackSpace")?;
        b.settle("Ctrl+BackSpace drops a segment", |b| {
            Ok(b.acted("delete.segment")? == segments + 1)
        })?;
        tap("Escape")?;
        b.settle("left the path bar", |b| Ok(!editing(b)?))?;
        // Unbound: Return and KP_Enter do nothing, not even through GTK's text.
        b.write_config("[bindings.path-bar]\n\"confirm\" = []\n")?;
        b.bindings_loaded(&json!({"path-bar": {"confirm": []}}))?;
        edit(b)?;
        retype(b, &other)?;
        for key in ["Return", "KP_Enter"] {
            tap(key)?;
        }
        pause(0.3);
        require(
            cwd(b)? == start.as_str() && editing(b)?,
            "unbound confirm still navigated",
        )?;
        // Rebound: F9 confirms.
        b.write_config("[bindings.path-bar]\n\"confirm\" = \"F9\"\n")?;
        b.bindings_loaded(&json!({"path-bar": {"confirm": "F9"}}))?;
        tap("F9")?;
        b.settle("rebound confirm navigates", |b| {
            Ok(cwd(b)? == other.as_str())
        })?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        edit(b)?;
        retype(b, &start)?;
        tap("Return")?;
        b.settle(
            "back to the start folder",
            |b| Ok(cwd(b)? == start.as_str()),
        )?;
        b.focus_file_view()?;
        b.run
            .record("path-bar-field", json!({"start": start, "other": other}))
    });
}

fn renaming(b: &mut Bindings) -> Result<Value> {
    b.key("renaming")
}

/// Opens the `how` rename (`inline` or `popover`) of `name` with F2.
fn begin_rename(b: &mut Bindings, name: &str, how: &str) -> Result<()> {
    select(b, name)?;
    tap("F2")?;
    b.settle(&format!("{how} rename open"), |b| {
        Ok(renaming(b)? == how && b.key("scope")? == "file-view.rename")
    })
}

/// Sends `chord` (wtype arguments) and waits until no rename is open.
fn end_rename(b: &mut Bindings, chord: &[&str], description: &str) -> Result<()> {
    keys(chord)?;
    b.settle(description, |b| Ok(renaming(b)?.is_null()))
}

fn has_name(b: &mut Bindings, name: &str) -> Result<bool> {
    Ok(names(&mut b.run)?.iter().any(|n| n == name))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn rename_field() {
    // Rename, inline (detail) and in the popover (thumbnails), through the
    // resolver.
    session("rename_field", MODE, |b| {
        ensure_in_a(b)?;
        if b.key("view")? != "Detail" {
            tap("F4")?;
            b.settle("detail view", |b| Ok(b.key("view")? == "Detail"))?;
        }
        for how in ["inline", "popover"] {
            let inline = how == "inline";
            if !inline {
                b.focus_file_view()?;
                tap("F4")?;
                b.settle("thumbnail view", |b| Ok(b.key("view")? == "Thumb"))?;
            }
            // Return commits a typed name; KP_Enter too. Two different files: a
            // thumbnail tile renamed in place can keep its old path for a moment.
            let (first, second) = if inline {
                ("plain.txt", "café.txt")
            } else {
                ("renamed.txt", "kp.txt")
            };
            begin_rename(b, first, how)?;
            require(
                b.key("boundary")? == !inline,
                format!("boundary wrong in the {how} rename"),
            )?;
            pause(0.3); // the stem selection lands on idle
            keys(&[if inline { "renamed" } else { "plain" }])?;
            end_rename(b, &["-k", "Return"], &format!("Return commits ({how})"))?;
            let renamed = if inline { "renamed.txt" } else { "plain.txt" };
            b.settle("Return renamed", |b| has_name(b, renamed))?;
            begin_rename(b, second, how)?;
            pause(0.3);
            keys(&[if inline { "kp" } else { "café" }])?;
            end_rename(b, &["-k", "KP_Enter"], &format!("KP_Enter commits ({how})"))?;
            let renamed = if inline { "kp.txt" } else { "café.txt" };
            b.settle("KP_Enter renamed", |b| has_name(b, renamed))?;
            // Exact chords: modified Escape / Down / Up keep the edit open.
            begin_rename(b, "file with spaces.txt", how)?;
            for chord in [
                chord_args(&["shift"], "Escape"),
                chord_args(&["ctrl"], "Escape"),
                chord_args(&["shift"], "Down"),
                chord_args(&[], "Page_Down"),
            ] {
                keys(&chord)?;
                pause(0.15);
                require(
                    renaming(b)? == how,
                    format!("{chord:?} ended the {how} rename"),
                )?;
            }
            // Reach: inline lets window chords through, the popover does not.
            let refreshes = b.acted("view.refresh")?;
            tap("F5")?;
            pause(0.2);
            if inline {
                require(
                    b.acted("view.refresh")? == refreshes + 1,
                    "F5 did not reach the window from inline rename",
                )?;
            } else {
                require(
                    b.acted("view.refresh")? == refreshes && renaming(b)? == how,
                    "F5 crossed the rename popover",
                )?;
            }
            end_rename(b, &["-k", "Escape"], &format!("Escape cancels ({how})"))?;
            require(
                has_name(b, "file with spaces.txt")?,
                "cancel renamed the file",
            )?;
            // Down commits and steps to the next item.
            begin_rename(b, "file with spaces.txt", how)?;
            let steps = b.acted("confirm.step-down")?;
            end_rename(
                b,
                &["-k", "Down"],
                &format!("Down commits and steps ({how})"),
            )?;
            require(
                b.acted("confirm.step-down")? == steps + 1,
                "Down did not run confirm.step-down",
            )?;
        }
        // Unbound: Escape and Return keep the edit; rebound: F9 cancels.
        let unbound = "[bindings.file-view.rename]\n\"cancel\" = []\n\"confirm\" = []\n";
        let unbound_loaded = json!({"file-view": {"rename": {"cancel": [], "confirm": []}}});
        b.write_config(unbound)?;
        b.bindings_loaded(&unbound_loaded)?;
        for how in ["popover", "inline"] {
            if how == "inline" {
                tap("F4")?;
                b.settle("detail view", |b| Ok(b.key("view")? == "Detail"))?;
            }
            begin_rename(b, "file with spaces.txt", how)?;
            for key in ["Escape", "Return", "KP_Enter"] {
                tap(key)?;
            }
            pause(0.3);
            require(
                renaming(b)? == how,
                format!("unbound keys ended the {how} rename"),
            )?;
            b.write_config("[bindings.file-view.rename]\n\"cancel\" = \"F9\"\n")?;
            b.bindings_loaded(&json!({"file-view": {"rename": {"cancel": "F9"}}}))?;
            end_rename(b, &["-k", "F9"], &format!("rebound cancel ({how})"))?;
            b.write_config(unbound)?;
            b.bindings_loaded(&unbound_loaded)?;
        }
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        let listed_names: BTreeSet<String> = names(&mut b.run)?.into_iter().collect();
        require(
            ["plain.txt", "café.txt", "file with spaces.txt"]
                .iter()
                .all(|n| listed_names.contains(*n)),
            format!("fixture names not restored: {listed_names:?}"),
        )?;
        b.focus_file_view()?;
        b.run
            .record("rename-field", json!({"views": ["inline", "popover"]}))
    });
}

fn find(b: &mut Bindings) -> Result<Value> {
    b.key("find")
}

fn find_current(b: &mut Bindings) -> Result<Value> {
    Ok(find(b)?["current"].clone())
}

fn find_matches_at_least(b: &mut Bindings, count: u64) -> Result<bool> {
    Ok(find(b)?["matches"].as_u64().is_some_and(|m| m >= count))
}

/// Puts the cursor on `notes.md`, opens its preview, lets the Markdown render
/// and opens the find bar with Ctrl+F.
fn open_notes_find(b: &mut Bindings) -> Result<()> {
    select(b, "notes.md")?;
    ensure_preview(b)?;
    pause(1.5); // the Markdown renders into its WebView
    chord(&["ctrl"], "f")?;
    b.settle("find open", |b| {
        Ok(truthy(&find(b)?["open"]) && b.key("scope")? == "preview.find")
    })
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn find_field() {
    // The preview's find bar through the resolver.
    session("find_field", MODE, |b| {
        let step = |b: &mut Bindings, chord: &[&str], expected: i64, description: &str| {
            keys(chord)?;
            b.settle(description, |b| Ok(find_current(b)? == expected))
        };
        if !preview_rich(b, "find_field")? {
            return Ok(());
        }
        ensure_in_a(b)?;
        b.focus_file_view()?;
        notes_fixture(b)?;
        open_notes_find(b)?;
        keys(&["Paragraph"])?;
        b.settle("matches counted", |b| {
            Ok(find_matches_at_least(b, 80)? && find_current(b)? == 1)
        })?;
        step(b, &["-k", "Return"], 2, "Return steps forward")?;
        step(b, &["-k", "KP_Enter"], 3, "KP_Enter steps forward")?;
        step(
            b,
            &chord_args(&["shift"], "Return"),
            2,
            "Shift+Return steps back",
        )?;
        // Exact: Ctrl/Alt+Return do not step, modified Escape does not close.
        for chord in [
            chord_args(&["ctrl"], "Return"),
            chord_args(&["alt"], "Return"),
            chord_args(&["shift"], "Escape"),
        ] {
            keys(&chord)?;
            pause(0.2);
            let f = find(b)?;
            require(
                truthy(&f["open"]) && f["current"] == 2,
                format!("{chord:?} acted in the find bar: {f}"),
            )?;
        }
        tap("Escape")?;
        b.settle("Escape closes find", |b| {
            Ok(!truthy(&find(b)?["open"]) && b.key("scope")? == "file-view")
        })?;
        // Unbound: Return and Escape do nothing; rebound: F9 steps, F10 closes.
        b.write_config("[bindings.preview.find]\n\"find.next\" = []\n\"cancel\" = []\n")?;
        b.bindings_loaded(&json!({"preview": {"find": {"find.next": [], "cancel": []}}}))?;
        open_notes_find(b)?;
        b.settle("query kept", |b| find_matches_at_least(b, 80))?;
        let before = find_current(b)?;
        for key in ["Return", "KP_Enter", "Escape"] {
            tap(key)?;
        }
        pause(0.3);
        let f = find(b)?;
        require(
            truthy(&f["open"]) && f["current"] == before,
            format!("unbound find keys acted: {f}"),
        )?;
        b.write_config("[bindings.preview.find]\n\"find.next\" = \"F9\"\n\"cancel\" = \"F10\"\n")?;
        b.bindings_loaded(&json!({"preview": {"find": {"find.next": "F9", "cancel": "F10"}}}))?;
        pause(1.5); // a config reload re-renders the preview's document
        if !truthy(&find(b)?["open"]) {
            open_notes_find(b)?;
        }
        let before = find_current(b)?;
        tap("F9")?;
        b.settle("F9 steps", |b| Ok(find_current(b)? != before))?;
        tap("F10")?;
        b.settle("F10 closes", |b| Ok(!truthy(&find(b)?["open"])))?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.focus_file_view()?;
        b.run.record("preview-find-field", json!({"ok": true}))
    });
}

/// Leaves the find bar with F6 (in its entry Ctrl+Left moves a word), then
/// brings focus to the file view.
fn leave_find_bar(b: &mut Bindings) -> Result<()> {
    for _ in 0..6 {
        if b.key("scope")? != "preview.find" {
            break;
        }
        tap("F6")?;
        pause(0.25);
    }
    b.focus_file_view()
}

/// Shows `name` in the preview and lets the child open the document.
fn show_in_preview(b: &mut Bindings, name: &str) -> Result<()> {
    leave_find_bar(b)?;
    tap("Escape")?;
    search_jump(b, name)?;
    b.settle(&format!("cursor on {name}"), |b| b.cursor_on(name))?;
    ensure_preview(b)?;
    pause(1.5); // the child opens the document
    Ok(())
}

/// Replaces the find query with `text`.
fn find_query(text: &str) -> Result<()> {
    chord(&["ctrl"], "a")?;
    keys(&[text])
}

/// Waits until the search is done with `matches`, `current` and `label`.
fn find_settled(
    b: &mut Bindings,
    description: &str,
    matches: i64,
    current: i64,
    label: &str,
) -> Result<()> {
    b.settle(description, |b| {
        let f = find(b)?;
        Ok(!truthy(&f["searching"])
            && f["matches"] == matches
            && f["current"] == current
            && f["label"] == label)
    })
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn pdf_find() {
    // Ctrl+F in a PDF preview: matches over pages in document order, stepping
    // wraps, a match across a line break, no match, a PDF without text, and
    // the bar following the preview from a PDF to a WebView document and back.
    session("pdf_find", MODE, |b| {
        if !preview_rich(b, "pdf_find")? {
            return Ok(());
        }
        ensure_in_a(b)?;
        b.focus_file_view()?;
        notes_fixture(b)?;
        let (doc, scan) = (b.run.a.join("find.pdf"), b.run.a.join("scan.pdf"));
        write_pdf(
            &doc,
            &[
                PdfPage::Lines(&[(100, "alpha one"), (130, "two alpha")]),
                PdfPage::Lines(&[(100, "nothing here")]),
                PdfPage::Lines(&[
                    (100, "alpha three"),
                    (300, "zeta beta"),
                    (320, "gamma omega"),
                ]),
            ],
        )?;
        write_pdf(&scan, &[PdfPage::Rect])?;
        tap("F5")?;
        wait_until("PDFs listed", Duration::from_secs(5), || {
            Ok(listed(&mut b.run, &doc)? && listed(&mut b.run, &scan)?)
        })?;

        show_in_preview(b, "find.pdf")?;
        chord(&["ctrl"], "f")?;
        b.settle("find open over the PDF", |b| {
            Ok(truthy(&find(b)?["open"]) && b.key("scope")? == "preview.find")
        })?;
        find_query("alpha")?;
        find_settled(b, "three matches on two pages", 3, 1, "1 / 3")?;
        pause(0.5);
        b.run.screenshot("pdf-find-first-of-three")?;
        tap("Return")?;
        b.settle("Return: the second", |b| Ok(find_current(b)? == 2))?;
        tap("Return")?;
        b.settle(
            "Return: the third, on page 3",
            |b| Ok(find_current(b)? == 3),
        )?;
        pause(0.5);
        b.run.screenshot("pdf-find-third-scrolled-to-page-3")?;
        tap("Return")?;
        b.settle("Return wraps to the first", |b| Ok(find_current(b)? == 1))?;
        chord(&["shift"], "Return")?;
        b.settle("Shift+Return wraps to the last", |b| {
            Ok(find_current(b)? == 3)
        })?;
        find_query("beta gamma")?;
        find_settled(b, "a match across a line break", 1, 1, "1 / 1")?;
        pause(0.5);
        b.run.screenshot("pdf-find-across-a-line-break")?;
        find_query("xyzzy")?;
        find_settled(b, "no match", 0, 0, "no match")?;
        tap("Escape")?;
        b.settle("Escape closes find", |b| Ok(!truthy(&find(b)?["open"])))?;

        // The bar follows the preview: a scan, a WebView document, the PDF again.
        chord(&["ctrl"], "f")?;
        b.settle("find open again", |b| Ok(truthy(&find(b)?["open"])))?;
        find_query("Paragraph")?;
        find_settled(b, "not in the PDF", 0, 0, "no match")?;
        show_in_preview(b, "scan.pdf")?;
        let f = find(b)?;
        require(truthy(&f["open"]), format!("the bar closed on a PDF: {f}"))?;
        b.settle("a PDF without text says so in place of the entry", |b| {
            let f = find(b)?;
            Ok(truthy(&f["no_text"])
                && f["notice"] == "no text in this PDF"
                && !truthy(&f["entry_visible"])
                && f["entry"] == "Paragraph"
                && f["label"] == "")
        })?;
        show_in_preview(b, "notes.md")?;
        b.settle("the WebView document is searched, the query back", |b| {
            let f = find(b)?;
            Ok(truthy(&f["open"])
                && !truthy(&f["no_text"])
                && f["entry"] == "Paragraph"
                && f["matches"].as_u64().is_some_and(|m| m >= 80))
        })?;
        show_in_preview(b, "find.pdf")?;
        find_settled(b, "and the PDF again", 0, 0, "no match")?;
        leave_find_bar(b)?;
        chord(&["ctrl"], "f")?;
        b.settle("find focused", |b| Ok(b.key("scope")? == "preview.find"))?;
        tap("Escape")?;
        b.settle("closed", |b| Ok(!truthy(&find(b)?["open"])))?;

        // Opened over the scan, before anything is typed: the notice at once.
        show_in_preview(b, "scan.pdf")?;
        chord(&["ctrl"], "f")?;
        b.settle(
            "the notice before typing, focus on the bar's close button",
            |b| {
                let f = find(b)?;
                let s = b.state()?;
                Ok(truthy(&f["open"])
                    && truthy(&f["no_text"])
                    && f["notice"] == "no text in this PDF"
                    && s["focus_region"] == "preview"
                    && s["focus_name"] == "GtkButton")
            },
        )?;
        b.run.screenshot("pdf-find-no-text-notice")?;
        keys(&["x"])?;
        pause(0.3);
        let f = find(b)?;
        require(
            f["entry"] == "Paragraph" && truthy(&f["no_text"]),
            format!("a key reached the hidden entry: {f}"),
        )?;
        tap("Escape")?;
        b.settle("Escape closes it", |b| {
            let f = find(b)?;
            Ok(!truthy(&f["open"]) && !truthy(&f["no_text"]) && truthy(&f["entry_visible"]))
        })?;

        // Esc on a button of the bar closes it like Esc in its entry: focus
        // goes back to where Ctrl+F was pressed.
        show_in_preview(b, "find.pdf")?;
        chord(&["ctrl"], "f")?;
        b.settle("find open", |b| Ok(b.key("scope")? == "preview.find"))?;
        tap("Tab")?;
        b.settle("Tab: a button of the bar", |b| {
            let s = b.state()?;
            Ok(s["scope"] == "preview" && truthy(&find(b)?["focus_in_bar"]))
        })?;
        let on = b.state()?;
        tap("Escape")?;
        b.settle(
            "Esc on a bar button: closed, focus back in the file view",
            |b| Ok(!truthy(&find(b)?["open"]) && b.key("scope")? == "file-view"),
        )?;
        b.run.record(
            "pdf-find-esc-from-bar",
            json!({"focus": on["focus_name"], "label": on["focus_label"]}),
        )?;

        // Esc on another control of the preview closes the bar first, focus
        // staying there; the next Esc goes to the file view.
        chord(&["ctrl"], "f")?;
        b.settle("find open", |b| Ok(b.key("scope")? == "preview.find"))?;
        for _ in 0..10 {
            let s = b.state()?;
            if s["focus_region"] == "preview"
                && s["scope"] != "preview.find"
                && !truthy(&find(b)?["focus_in_bar"])
            {
                break;
            }
            tap("Tab")?;
            pause(0.2);
        }
        let on = b.state()?;
        require(
            on["focus_region"] == "preview"
                && on["scope"] != "preview.find"
                && !truthy(&find(b)?["focus_in_bar"]),
            format!("no preview control outside the bar: {on}"),
        )?;
        tap("Escape")?;
        b.settle("Esc closes the bar, focus stays", |b| {
            let f = find(b)?;
            let s = b.state()?;
            Ok(!truthy(&f["open"])
                && s["focus_name"] == on["focus_name"]
                && s["focus_region"] == "preview")
        })?;
        tap("Escape")?;
        b.settle("the next Esc: the file view", |b| {
            Ok(b.key("scope")? == "file-view")
        })?;
        b.run.record(
            "pdf-find-esc-from",
            json!({"focus": on["focus_name"], "label": on["focus_label"]}),
        )?;
        b.run.record("pdf-find", json!({"ok": true}))
    });
}

fn scope_is(b: &mut Bindings, scope: &str) -> Result<bool> {
    Ok(b.key("scope")? == scope)
}

/// Sends `chord` and checks that focus stays in scope `place`.
fn still(b: &mut Bindings, place: &str, chord: &[&str]) -> Result<()> {
    keys(chord)?;
    pause(0.2);
    let s = b.state()?;
    require(s["scope"] == place, format!("{chord:?} left {place}: {s}"))
}

/// From a file menu without marks, opens the link form: Up wraps to the last
/// row, Current Folder ›, Right drills in, then New › Symlink… (third row).
fn link_form_from_file_menu(b: &mut Bindings) -> Result<()> {
    tap("Menu")?;
    b.settle("file menu", |b| scope_is(b, "menu"))?;
    pause(0.3); // the popover's surface takes keys a moment after it maps
    let ups = b.acted("move.up")?;
    tap("Up")?;
    b.settle("Up wraps to Current Folder ›", |b| {
        Ok(b.acted("move.up")? == ups + 1)
    })?;
    tap("Right")?;
    pause(0.3);
    keys(&["n"])?;
    pause(0.1);
    tap("Right")?;
    pause(0.3);
    // The row is a leaf: Return closes the menu and opens the form, a centred
    // surface of its own.
    keys(&["-k", "Down", "-k", "Down", "-k", "Return"])?;
    b.settle("link form", |b| scope_is(b, "popup.link.target"))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn menu_popups() {
    // Menus, pickers and the link form through the resolver, on the
    // popover's own route.
    session("menu_popups", MODE, |b| {
        let open_menu = |b: &mut Bindings| -> Result<()> {
            select(b, "plain.txt")?;
            tap("Menu")?;
            b.settle("context menu", |b| {
                let s = b.state()?;
                Ok(s["scope"] == "menu" && s["widget"] == "Popover")
            })
        };
        let renaming_open = |b: &mut Bindings| -> Result<bool> { Ok(!renaming(b)?.is_null()) };
        let rename_closed = |b: &mut Bindings| -> Result<bool> { Ok(renaming(b)?.is_null()) };

        ensure_in_a(b)?;
        // A config reload refreshes the folder, and its focus restore lands late:
        // opened before it, a menu would lose focus to the list and close.
        pause(1.5);
        // A row's hotkey chooses its row (permitted through the boundary).
        open_menu(b)?;
        let renames = b.acted("file.rename")?;
        tap("F2")?;
        b.settle("F2 chose Rename", renaming_open)?;
        require(
            b.acted("file.rename")? == renames + 1,
            "the row hotkey did not run file.rename",
        )?;
        tap("Escape")?;
        b.settle("rename cancelled", rename_closed)?;
        // Exact: modified Escape (GtkPopover's own close) and window chords do nothing.
        open_menu(b)?;
        for chord in [
            chord_args(&["shift"], "Escape"),
            chord_args(&["ctrl"], "Escape"),
            chord_args(&["ctrl"], "Down"),
            chord_args(&[], "F5"),
            chord_args(&["ctrl"], "h"),
        ] {
            still(b, "menu", &chord)?;
        }
        // First-letter jump, then Enter: "r" lands on Rename.
        keys(&["r"])?;
        pause(0.1);
        tap("Return")?;
        b.settle("type-ahead + Enter chose Rename", renaming_open)?;
        tap("Escape")?;
        b.settle("rename cancelled", rename_closed)?;
        // `[bindings.menu]` moves the hotkey; unbinding cancel leaves Escape inert.
        b.write_config("[bindings.menu]\n\"file.rename\" = \"F9\"\n\"cancel\" = []\n")?;
        b.bindings_loaded(&json!({"menu": {"file.rename": "F9", "cancel": []}}))?;
        pause(1.5); // the reload's focus restore, as above
        open_menu(b)?;
        still(b, "menu", &["-k", "F2"])?;
        still(b, "menu", &["-k", "Escape"])?;
        tap("F9")?;
        b.settle("F9 chose Rename", renaming_open)?;
        tap("Escape")?;
        b.settle("rename cancelled", rename_closed)?;
        open_menu(b)?;
        tap("Menu")?;
        b.settle("the Menu key closes", |b| scope_is(b, "file-view"))?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        pause(1.5); // the reload's focus restore, as above
                    // The picker page: exact Escape, then Escape back to the menu.
        open_menu(b)?;
        keys(&["-k", "Down", "-k", "Right"])?;
        b.settle("Open with picker", |b| scope_is(b, "menu.picker.filter"))?;
        still(b, "menu.picker.filter", &chord_args(&["shift"], "Escape"))?;
        tap("Escape")?;
        b.settle("back to the menu", |b| scope_is(b, "menu"))?;
        tap("Escape")?;
        b.settle("menu closed", |b| scope_is(b, "file-view"))?;
        // The link form, from the open folder's rows. With nothing marked the
        // menu is the cursor file's; its last row, Current Folder ›, holds them.
        tap("Escape")?;
        b.settle("selection cleared", |b| {
            Ok(!truthy(&b.run.inspect()?["snapshot"]["selection"]))
        })?;
        park_pointer()?;
        link_form_from_file_menu(b)?;
        still(b, "popup.link.target", &chord_args(&["shift"], "Escape"))?;
        let before: BTreeSet<String> = names(&mut b.run)?.into_iter().collect();
        keys(&[&path_text(&b.run.a.join("café.txt"))])?;
        pause(0.3);
        tap("Tab")?;
        pause(0.2);
        tap("KP_Enter")?;
        let new_names = |b: &mut Bindings| -> Result<Vec<String>> {
            Ok(names(&mut b.run)?
                .into_iter()
                .filter(|n| !before.contains(n))
                .collect())
        };
        b.settle("KP_Enter created the link", |b| {
            Ok(new_names(b)?.len() == 1 && scope_is(b, "file-view")?)
        })?;
        let created = new_names(b)?
            .pop()
            .ok_or_else(|| Error::Assertion("the created link vanished".into()))?;
        fs::remove_file(b.run.a.join(&created))?;
        tap("F5")?;
        b.settle("link removed", |b| Ok(!has_name(b, &created)?))?;
        b.focus_file_view()?;
        b.run.record("menu-popups", json!({"link": created}))
    });
}

/// Whether a mapped label reads `text` (a menu row, a form's title).
fn shows_label(b: &mut Bindings, text: &str) -> bool {
    b.run.control("label", json!({"text": text})).is_ok()
}

/// Opens the context menu on `name` and reports whether it offers
/// "Edit link…"; the menu is left open.
fn menu_offers_edit_link(b: &mut Bindings, name: &str) -> Result<bool> {
    select(b, name)?;
    tap("Menu")?;
    b.settle(&format!("context menu on {name}"), |b| scope_is(b, "menu"))?;
    pause(0.3); // the popover's surface takes keys a moment after it maps
    Ok(shows_label(b, "Edit link…"))
}

/// From an open context menu, jumps to "Edit link…" by its first letter
/// (the only row starting with E) and runs it.
fn edit_link_from_menu(b: &mut Bindings) -> Result<()> {
    keys(&["e"])?;
    pause(0.1);
    tap("Return")?;
    b.settle("edit link form", |b| {
        Ok(scope_is(b, "popup.link.target")? && shows_label(b, "Edit Link"))
    })
}

fn link_of(path: &Path) -> Result<String> {
    Ok(fs::read_link(path)?.to_string_lossy().into_owned())
}

/// Replaces the focused field's text.
fn field_text(text: &str) -> Result<()> {
    chord(&["ctrl"], "a")?;
    keys(&[text])
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn edit_link() {
    // "Edit link…": offered for symbolic links only, the link form prefilled
    // with the name and the raw target, rename and retarget as one undoable
    // step, a broken link retargeted, an untouched form changing nothing.
    session("edit_link", MODE, |b| {
        ensure_in_a(b)?;
        let a = b.run.a.clone();
        fs::write(a.join("target.txt"), "target\n")?;
        fs::write(a.join("other.txt"), "other\n")?;
        std::os::unix::fs::symlink("target.txt", a.join("link"))?;
        std::os::unix::fs::symlink("missing-target", a.join("broken"))?;
        fs::hard_link(a.join("target.txt"), a.join("hard"))?;
        tap("F5")?;
        b.settle("links listed", |b| {
            Ok(has_name(b, "link")? && has_name(b, "broken")? && has_name(b, "hard")?)
        })?;
        pause(1.0); // any earlier config reload's refresh has landed

        for (name, offered) in [("other.txt", false), ("hard", false), ("broken", true)] {
            let got = menu_offers_edit_link(b, name)?;
            require(
                got == offered,
                format!("Edit link… offered on {name}: {got}"),
            )?;
            tap("Escape")?;
            b.settle("menu closed", |b| scope_is(b, "file-view"))?;
        }

        // The menu entry: the form opens prefilled, the target first. An open
        // form keeps the window's size, so the capture size is set before.
        b.run.screenshot_sized("edit-link-before", 1600, 800)?;
        require(menu_offers_edit_link(b, "link")?, "no Edit link… on link")?;
        edit_link_from_menu(b)?;
        b.settle("target prefilled, raw and relative", |b| {
            Ok(b.key("focus_text")? == "target.txt")
        })?;
        pause(0.5);
        b.run.screenshot_sized("edit-link-form", 1600, 800)?;
        field_text("other.txt")?;
        tap("Tab")?;
        b.settle("name prefilled", |b| Ok(b.key("focus_text")? == "link"))?;
        field_text("renamed")?;
        let depth = b.run.inspect()?["history_depth"].clone();
        tap("Return")?;
        b.settle("renamed and retargeted", |b| {
            Ok(has_name(b, "renamed")? && !has_name(b, "link")? && scope_is(b, "file-view")?)
        })?;
        require(
            link_of(&a.join("renamed"))? == "other.txt"
                && fs::symlink_metadata(a.join("link")).is_err(),
            "the edit did not leave one link renamed → other.txt",
        )?;
        b.settle("one history entry", |b| {
            Ok(b.run.inspect()?["history_depth"].as_i64() == depth.as_i64().map(|d| d + 1))
        })?;

        // One undo puts back name and target; one redo replays both.
        chord(&["ctrl"], "z")?;
        b.settle("undo: link → target.txt again", |b| {
            Ok(has_name(b, "link")? && !has_name(b, "renamed")?)
        })?;
        require(
            link_of(&a.join("link"))? == "target.txt",
            "undo left the old target",
        )?;
        chord(&["ctrl", "shift"], "z")?;
        b.settle("redo: renamed → other.txt", |b| {
            Ok(has_name(b, "renamed")? && !has_name(b, "link")?)
        })?;
        require(
            link_of(&a.join("renamed"))? == "other.txt",
            "redo left the target",
        )?;

        // A broken link, through the bindable action, in a narrow window:
        // retarget only.
        select(b, "broken")?;
        b.run
            .screenshot_sized("edit-link-broken-before", 560, 800)?;
        let wid = b.window_id()?;
        b.act(&wid, "link.edit", Value::Null)?;
        b.settle("broken link's form", |b| {
            Ok(scope_is(b, "popup.link.target")? && b.key("focus_text")? == "missing-target")
        })?;
        pause(0.5);
        b.run.screenshot_sized("edit-link-form-narrow", 560, 800)?;
        let before = b.run.inspect()?["history_depth"].as_i64();
        field_text("target.txt")?;
        tap("Return")?;
        b.settle("broken link retargeted, one history entry", |b| {
            Ok(scope_is(b, "file-view")?
                && link_of(&b.run.a.join("broken"))? == "target.txt"
                && b.run.inspect()?["history_depth"].as_i64() == before.map(|d| d + 1))
        })?;

        // Confirming an untouched form changes nothing.
        let depth = b.run.inspect()?["history_depth"].clone();
        select(b, "broken")?;
        b.act(&wid, "link.edit", Value::Null)?;
        b.settle("form again", |b| scope_is(b, "popup.link.target"))?;
        tap("Return")?;
        b.settle("closed", |b| scope_is(b, "file-view"))?;
        pause(0.5);
        require(
            b.run.inspect()?["history_depth"] == depth
                && link_of(&a.join("broken"))? == "target.txt",
            "an untouched form ran an edit",
        )?;

        for name in ["target.txt", "other.txt", "renamed", "broken", "hard"] {
            let _ = fs::remove_file(a.join(name));
        }
        tap("F5")?;
        b.settle("fixture removed", |b| Ok(!has_name(b, "renamed")?))?;
        b.run.record("edit-link", json!({"ok": true}))
    });
}

fn popup_open(b: &mut Bindings) -> Result<bool> {
    active(b, "popup_open")
}

/// Writes `A/victim.txt` and waits until F5 lists it.
fn write_victim(b: &mut Bindings) -> Result<()> {
    fs::write(b.run.a.join("victim.txt"), "delete me\n")?;
    tap("F5")?;
    b.settle("victim listed", |b| has_name(b, "victim.txt"))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn centred_dialogs() {
    // Centred dialogs through the resolver: the permanent-delete confirmation
    // on disposable files.
    session("centred_dialogs", MODE, |b| {
        let victim = b.run.a.join("victim.txt");
        let open_dialog = |b: &mut Bindings| -> Result<()> {
            if !victim.exists() {
                write_victim(b)?;
            }
            b.focus_file_view()?;
            tap("Escape")?;
            search_jump(b, "victim")?;
            b.settle("cursor on victim.txt", |b| b.cursor_on("victim.txt"))?;
            chord(&["ctrl"], "Delete")?;
            b.settle("delete dialog", |b| {
                let s = b.state()?;
                Ok(truthy(&s["popup_open"]) && s["widget"] == "Button")
            })
        };
        let still_open = |b: &mut Bindings, chord: &[&str]| -> Result<()> {
            keys(chord)?;
            pause(0.25);
            let s = b.state()?;
            require(
                truthy(&s["popup_open"]) && victim.exists(),
                format!("{chord:?} acted in the dialog: {s}"),
            )
        };
        let label = |b: &mut Bindings| b.key("focus_label");

        ensure_in_a(b)?;
        pause(1.5); // any earlier config reload's refresh has landed
        open_dialog(b)?;
        let default = label(b)?;
        // Exact: Shift+Return does not run the default (Delete); modified
        // Escape does not close.
        for chord in [
            chord_args(&["shift"], "Return"),
            chord_args(&["ctrl"], "Return"),
            chord_args(&["shift"], "Escape"),
            chord_args(&["ctrl"], "Tab"),
        ] {
            still_open(b, &chord)?;
            let s = b.state()?;
            require(
                s["focus_region"].is_null(),
                format!("{chord:?} moved focus out of the dialog: {s}"),
            )?;
        }
        // Tab steps to the other button (focus.next); Space activates the focused
        // button (Cancel), not the default. The panel's body scroller is a Tab
        // stop as well.
        let elsewhere = |b: &mut Bindings, default: &Value| -> Result<bool> {
            let l = label(b)?;
            Ok(l != *default && !l.is_null())
        };
        for _ in 0..6 {
            if elsewhere(b, &default)? {
                break;
            }
            let nexts = b.acted("focus.next")?;
            tap("Tab")?;
            b.settle("Tab steps", |b| Ok(b.acted("focus.next")? == nexts + 1))?;
            require(
                popup_open(b)? && b.key("focus_region")?.is_null(),
                "Tab left the dialog",
            )?;
        }
        let s = b.state()?;
        require(
            elsewhere(b, &default)?,
            format!("Tab never reached the other button: {s}"),
        )?;
        tap("space")?;
        b.settle("Space ran the focused Cancel", |b| Ok(!popup_open(b)?))?;
        require(victim.exists(), "Space on Cancel deleted the file")?;
        // Unbound: Return, KP_Enter and Space neither confirm nor activate.
        b.write_config(
            "[bindings.popup]\n\"confirm\" = []\n\"confirm.control\" = []\n\"cancel\" = \"F9\"\n",
        )?;
        b.bindings_loaded(
            &json!({"popup": {"confirm": [], "confirm.control": [], "cancel": "F9"}}),
        )?;
        pause(1.5);
        open_dialog(b)?;
        for key in ["Return", "KP_Enter", "space", "Escape"] {
            still_open(b, &["-k", key])?;
        }
        tap("F9")?;
        b.settle("rebound cancel closes", |b| Ok(!popup_open(b)?))?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        pause(1.5);
        // Arrows are GTK's focus moves, inside the panel only; then Escape cancels.
        open_dialog(b)?;
        // Left/Right step between the buttons (F3's held Left/Right are not plain
        // window keys). Read the default only once the dialog has put focus on it.
        b.settle("dialog button focused", |b| Ok(!label(b)?.is_null()))?;
        pause(0.3);
        let default = label(b)?;
        tap("Left")?;
        b.settle("Left reaches the other button", |b| elsewhere(b, &default))?;
        tap("Right")?;
        b.settle("Right returns to the default", |b| Ok(label(b)? == default))?;
        // Repeated presses run past the panel's edge stops (its body scroller).
        for arrow in [
            "Right", "Down", "Left", "Up", "Down", "Down", "Up", "Up", "Up", "Up", "Down", "Down",
            "Down", "Down",
        ] {
            still_open(b, &["-k", arrow])?;
            let s = b.state()?;
            require(
                s["focus_region"].is_null(),
                format!("{arrow} moved focus out of the dialog: {s}"),
            )?;
        }
        tap("Escape")?;
        b.settle("Escape cancels", |b| Ok(!popup_open(b)? && victim.exists()))?;
        // Return on the focused default deletes.
        open_dialog(b)?;
        tap("Return")?;
        b.settle("Return on the default deletes", |b| {
            Ok(!popup_open(b)? && !victim.exists())
        })?;
        b.focus_file_view()?;
        b.run.record("centred-dialogs", json!({"default": default}))
    });
}

/// The popups and fields `joint_fields_popups` opens in turn.
#[derive(Clone, Copy)]
enum Surface {
    Menu,
    Picker,
    LinkForm,
    RenamePopover,
    Dialog,
}

/// Opens `surface`; returns the scope it takes and the window chords that are
/// its own keys there.
fn open_surface(
    b: &mut Bindings,
    surface: Surface,
) -> Result<(&'static str, Vec<Vec<&'static str>>)> {
    match surface {
        Surface::Menu => {
            select(b, "plain.txt")?;
            tap("Menu")?;
            b.settle("menu", |b| scope_is(b, "menu"))?;
            // F2 and Delete are row hotkeys here (Rename, Move to Trash).
            Ok(("menu", vec![vec!["-k", "F2"], vec!["-k", "Delete"]]))
        }
        Surface::Picker => {
            select(b, "plain.txt")?;
            tap("Menu")?;
            b.settle("menu", |b| scope_is(b, "menu"))?;
            keys(&["-k", "Down", "-k", "Right"])?;
            b.settle("picker", |b| scope_is(b, "menu.picker.filter"))?;
            Ok(("menu.picker.filter", Vec::new()))
        }
        Surface::LinkForm => {
            b.focus_file_view()?;
            tap("Escape")?;
            b.settle("nothing selected", |b| {
                Ok(!truthy(&b.run.inspect()?["snapshot"]["selection"]))
            })?;
            // The cursor file's menu, its last row Current Folder ›.
            link_form_from_file_menu(b)?;
            // Delete is the field's own editing.
            Ok(("popup.link.target", vec![vec!["-k", "Delete"]]))
        }
        Surface::RenamePopover => {
            b.focus_file_view()?;
            tap("F4")?;
            b.settle("thumbnails", |b| Ok(b.key("view")? == "Thumb"))?;
            select(b, "plain.txt")?;
            tap("F2")?;
            b.settle("rename popover", |b| Ok(renaming(b)? == "popover"))?;
            Ok(("file-view.rename", vec![vec!["-k", "Delete"]]))
        }
        Surface::Dialog => {
            write_victim(b)?;
            select(b, "victim.txt")?;
            chord(&["ctrl"], "Delete")?;
            b.settle("dialog", popup_open)?;
            Ok(("popup", Vec::new()))
        }
    }
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn joint_fields_popups() {
    // No key in a popup operates the window behind it, and a local binding on
    // a window chord wins in every field and popup.
    session("joint_fields_popups", MODE, |b| {
        let window_actions = [
            "view.refresh",
            "view.hidden",
            "nav.back",
            "nav.up",
            "view.mode",
            "path-bar.edit",
            "history.undo",
            "file.rename",
            "file.trash",
            "region.next",
        ];
        let window_chords = [
            chord_args(&[], "F5"),
            chord_args(&["ctrl"], "h"),
            chord_args(&["alt"], "Left"),
            chord_args(&["alt"], "Up"),
            chord_args(&[], "F4"),
            chord_args(&["ctrl"], "l"),
            chord_args(&["ctrl"], "z"),
            chord_args(&[], "F2"),
            chord_args(&[], "Delete"),
            chord_args(&["ctrl"], "Tab"),
        ];
        let snapshot = |b: &mut Bindings| -> Result<(Value, Value, Vec<i64>)> {
            let model_path = b.run.inspect()?["model_path"].clone();
            let view = b.key("view")?;
            let counts = window_actions
                .iter()
                .map(|a| b.acted(a))
                .collect::<Result<Vec<_>>>()?;
            Ok((model_path, view, counts))
        };
        let plain = b.run.a.join("plain.txt");
        let victim = b.run.a.join("victim.txt");

        ensure_in_a(b)?;
        pause(1.5);
        let mut checked = Vec::new();
        for surface in [
            Surface::Menu,
            Surface::Picker,
            Surface::LinkForm,
            Surface::RenamePopover,
            Surface::Dialog,
        ] {
            if !plain.exists() {
                fs::write(&plain, "A fixture\n")?;
                tap("F5")?;
                b.settle("plain.txt listed", |b| has_name(b, "plain.txt"))?;
            }
            let (place, skip) = open_surface(b, surface)?;
            let before = snapshot(b)?;
            for chord in &window_chords {
                if skip.contains(chord) {
                    continue;
                }
                keys(chord)?;
                pause(0.12);
                let s = b.state()?;
                require(s["scope"] == place, format!("{chord:?} left {place}: {s}"))?;
            }
            let after = snapshot(b)?;
            require(
                after == before,
                format!("a window key acted behind {place}: {before:?} -> {after:?}"),
            )?;
            if place == "file-view.rename" {
                tap("Escape")?;
                b.settle("rename cancelled", |b| Ok(renaming(b)?.is_null()))?;
                tap("F4")?;
                b.settle("detail view", |b| Ok(b.key("view")? == "Detail"))?;
            } else {
                // Escape pops one menu page at a time (the picker is two deep).
                for _ in 0..5 {
                    if scope_is(b, "file-view")? && !popup_open(b)? {
                        break;
                    }
                    tap("Escape")?;
                    pause(0.3);
                }
            }
            b.settle(&format!("{place} closed"), |b| {
                Ok(scope_is(b, "file-view")? && !popup_open(b)?)
            })?;
            checked.push(place);
        }
        remove_if_present(&victim)?;
        tap("F5")?;
        // A local binding on a window chord wins in fields and popups (F4 is the
        // window's view.mode).
        b.write_config(
            "[bindings.path-bar]\n\"completion.accept\" = \"F4\"\n\
             [bindings.menu]\n\"menu.close\" = \"F4\"\n\
             [bindings.popup]\n\"cancel\" = \"F4\"\n",
        )?;
        b.bindings_loaded(&json!({
            "path-bar": {"completion.accept": "F4"},
            "menu": {"menu.close": "F4"},
            "popup": {"cancel": "F4"},
        }))?;
        pause(1.5);
        let modes = b.acted("view.mode")?;
        b.focus_file_view()?;
        chord(&["ctrl"], "l")?;
        b.settle("path bar", |b| scope_is(b, "path-bar"))?;
        let accepts = b.acted("completion.accept")?;
        tap("F4")?;
        b.settle("F4 accepts in the path bar", |b| {
            Ok(b.acted("completion.accept")? == accepts + 1)
        })?;
        tap("Escape")?;
        select(b, "plain.txt")?;
        tap("Menu")?;
        b.settle("menu", |b| scope_is(b, "menu"))?;
        tap("F4")?;
        b.settle("F4 closes the menu", |b| scope_is(b, "file-view"))?;
        write_victim(b)?;
        select(b, "victim.txt")?;
        chord(&["ctrl"], "Delete")?;
        b.settle("dialog", popup_open)?;
        tap("F4")?;
        b.settle("F4 cancels the dialog", |b| Ok(!popup_open(b)?))?;
        require(b.acted("view.mode")? == modes, "the window's F4 also ran")?;
        remove_if_present(&victim)?;
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        tap("F5")?;
        b.focus_file_view()?;
        b.run
            .record("joint-fields-popups", json!({"surfaces": checked}))
    });
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Fails unless `reply` is `ok`.
fn ok(reply: &Value, what: &str) -> Result<()> {
    require(reply["result"] == "ok", format!("{what}: {reply}"))
}

/// Fails unless `reply` is an error whose message contains `fragment`.
fn refused(reply: &Value, what: &str, fragment: &str) -> Result<()> {
    require(
        reply["result"] == "error" && reply["message"].as_str().unwrap_or("").contains(fragment),
        format!("{what}: {reply}"),
    )
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn named_actions() {
    // Every action reachable by name, with the keys' boundaries, including the
    // character operation and the asynchronous selection cancel.
    session("named_actions", MODE, |b| {
        let wid = b.window_id()?;
        let act = |b: &mut Bindings, action: &str, extra: Value| b.act(&wid, action, extra);
        let none = Value::Null;

        ensure_in_a(b)?;
        pause(1.5);
        b.focus_file_view()?;
        tap("Escape")?;
        // Validation before any effect.
        refused(
            &act(b, "find.type-ahead", none.clone())?,
            "type-ahead without a character",
            "requires one printable",
        )?;
        refused(
            &act(b, "view.mode", json!({"character": "x"}))?,
            "a character for an ordinary action",
            "does not accept",
        )?;
        refused(
            &act(b, "arrow.down", none.clone())?,
            "an alias by name",
            "key translation",
        )?;
        refused(
            &act(b, "find.type-ahead", json!({"character": "ab"}))?,
            "two characters",
            "parse error",
        )?;
        refused(
            &act(b, "find.type-ahead", json!({"character": " "}))?,
            "whitespace",
            "requires one printable",
        )?;
        // The character operation: the file view's type-ahead is shallow's;
        // normal has none (the wiki's Mode protocol page, "Mode policy").
        refused(
            &act(b, "find.type-ahead", json!({"character": "p"}))?,
            "type-ahead by name in normal",
            "",
        )?;
        ok(
            &act(b, "mode.normal-shallow", none.clone())?,
            "into shallow by name",
        )?;
        ok(
            &act(b, "find.type-ahead", json!({"character": "p"}))?,
            "type-ahead by name",
        )?;
        b.settle("type-ahead moved the cursor to plain.txt", |b| {
            b.cursor_on("plain.txt")
        })?;
        ok(
            &act(b, "mode.shallow-normal", none.clone())?,
            "back to normal by name",
        )?;
        tap("Escape")?;
        // A menu: its own actions by name; the window's stay behind the boundary.
        tap("Menu")?;
        b.settle("context menu", |b| scope_is(b, "menu"))?;
        refused(
            &act(b, "view.mode", none.clone())?,
            "window action behind a menu",
            "",
        )?;
        ok(&act(b, "move.down", none.clone())?, "menu move by name")?;
        ok(
            &act(b, "find.type-ahead", json!({"character": "r"}))?,
            "menu first letter by name",
        )?;
        ok(&act(b, "confirm", none.clone())?, "menu confirm by name")?;
        b.settle("Rename chosen by name", |b| Ok(!renaming(b)?.is_null()))?;
        ok(&act(b, "cancel", none.clone())?, "rename cancel by name")?;
        b.settle("rename cancelled", |b| Ok(renaming(b)?.is_null()))?;
        // A field: the path bar's cancel by name.
        chord(&["ctrl"], "l")?;
        b.settle("path bar", |b| scope_is(b, "path-bar"))?;
        ok(&act(b, "cancel", none.clone())?, "path-bar cancel by name")?;
        b.settle("left the path bar", |b| {
            Ok(!truthy(&b.run.inspect()?["path_editing"]))
        })?;
        // The asynchronous selection cancel in a preview document.
        if !preview_rich(b, "named_actions: selection cancel in the preview")? {
            b.focus_file_view()?;
            return b.run.record(
                "named-actions",
                json!({"ok": true, "preview_skipped": true}),
            );
        }
        b.focus_file_view()?;
        ensure_in_a(b)?;
        notes_fixture(b)?;
        tap("Escape")?;
        search_jump(b, "notes.md")?;
        b.settle("cursor on notes.md", |b| b.cursor_on("notes.md"))?;
        ensure_preview(b)?;
        pause(1.5);
        chord(&["ctrl"], "Right")?;
        b.settle("preview focused", |b| scope_is(b, "preview"))?;
        for _ in 0..8 {
            if b.key("widget")? == "Document" {
                break;
            }
            tap("Tab")?;
            pause(0.15);
        }
        let s = b.state()?;
        require(s["widget"] == "Document", format!("no document focus: {s}"))?;
        chord(&["ctrl"], "a")?;
        pause(0.3);
        ok(
            &act(b, "cancel.selection", none.clone())?,
            "selection cancel by name",
        )?;
        refused(
            &act(b, "cancel.selection", none.clone())?,
            "nothing left to cancel",
            "not run",
        )?;
        require(
            scope_is(b, "preview")?,
            "a named cancel.selection ran a fallback",
        )?;
        // Superseded: the reply is held back, newer input wins, nothing else runs.
        chord(&["ctrl"], "a")?;
        pause(0.3);
        b.run
            .control("selection-reply-delay", json!({"ms": 1500}))?;
        let superseded = (|| -> Result<()> {
            let wire = b
                .run
                .wire
                .clone()
                .ok_or_else(|| Error::Assertion("no window socket".into()))?;
            let request = json!({"op": "action", "window_id": wid, "action": "cancel.selection"});
            let (sender, receiver) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let _ = sender.send(exchange(&wire, &request));
            });
            pause(0.4);
            let typed = tap("F9");
            let reply = receiver.recv_timeout(Duration::from_secs(10));
            let _ = worker.join();
            typed?;
            let reply =
                reply.map_err(|_| Error::Timeout("superseded selection cancel reply".into()))??;
            refused(&reply, "superseded selection cancel", "interrupted")
        })();
        let reset = b.run.control("selection-reply-delay", json!({"ms": 0}));
        superseded?;
        reset?;
        require(
            scope_is(b, "preview")?,
            "a superseded named cancel.selection ran a fallback",
        )?;
        tap("Escape")?;
        b.focus_file_view()?;
        b.run.record("named-actions", json!({"ok": true}))
    });
}
