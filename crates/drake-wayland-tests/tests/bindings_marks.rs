//! Real-input key bindings for the cursor and the marks: the cursor's life
//! across moves, views and operations, the focus ring, what operations
//! target, bulk ranges by key and by click, flat-view outcomes, the search
//! line and popups over it, mode switches, shallow selection, the joint
//! region ring, and marks a refresh or an operation must leave alone. Each
//! test is one session; scenarios that run from either start mode have a
//! `_normal` and a `_shallow` test. Run them with `cargo xtask test-wayland
//! bindings_marks`, or name tests to filter, e.g. `cargo xtask test-wayland
//! bulk_marks`. Evidence (records, logs, screenshots) is kept at the printed
//! path.

mod bindings_support;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

use bindings_support::{
    chord, chord_args, cursor_name, dir_names, focus_pid, keys, keys_spawn, listed, name_of, names,
    park_pointer, path_text, pause, preview_rich, search_jump, second_window, selected, session,
    tap, Bindings,
};
use harness::{array, json, require, swaymsg, truthy, wait_child, Error, Result};
use serde_json::{Map, Value};

/// The start mode of the scenarios that test Deep Drake's file-view keys and
/// move between regions with Ctrl+Arrow.
const NORMAL: &str = "normal";
/// The other start mode of the scenarios that run from either.
const SHALLOW: &str = "shallow";

/// Switches to the detail view with F4 unless it is shown.
fn detail_view(b: &mut Bindings) -> Result<()> {
    if b.key("view")? != "Detail" {
        tap("F4")?;
        b.settle("detail view", |b| Ok(b.key("view")? == "Detail"))?;
    }
    Ok(())
}

/// The window's mode (`snapshot` → `mode`).
fn mode(b: &mut Bindings) -> Result<Value> {
    Ok(b.run.inspect()?["snapshot"]["mode"].clone())
}

/// Whether the window lists `path`.
fn at_model(b: &mut Bindings, path: &Path) -> Result<bool> {
    Ok(b.run.inspect()?["model_path"] == path_text(path).as_str())
}

/// Runs `action` by name in window `wid`; fails unless the reply is `ok`.
fn act_ok(b: &mut Bindings, wid: &Value, action: &str, what: &str) -> Result<()> {
    let reply = b.act(wid, action, Value::Null)?;
    require(reply["result"] == "ok", format!("{what}: {reply}"))
}

/// The sorted file names of the selection.
fn marks(b: &mut Bindings) -> Result<Vec<String>> {
    let mut names = selected(&mut b.run)?;
    names.sort();
    Ok(names)
}

/// The selection as one string of sorted single-letter stems (`a.txt` → `a`).
fn stems(b: &mut Bindings) -> Result<String> {
    let mut stems: Vec<String> = selected(&mut b.run)?
        .iter()
        .map(|n| n.strip_suffix(".txt").unwrap_or(n).to_owned())
        .collect();
    stems.sort();
    Ok(stems.concat())
}

/// The cursor file's name without `.txt`; `None` without a cursor.
fn cursor_stem(b: &mut Bindings) -> Result<Option<String>> {
    Ok(b.cursor()?
        .map(|n| n.strip_suffix(".txt").unwrap_or(&n).to_owned())
        .filter(|n| !n.is_empty()))
}

/// The status bar's text; empty when it shows none.
fn status(b: &mut Bindings) -> Result<String> {
    Ok(b.key("status_text")?.as_str().unwrap_or("").to_owned())
}

/// The search line's state (`keys` → `search`).
fn search(b: &mut Bindings) -> Result<Value> {
    b.key("search")
}

/// The name of the search line's current match; empty without one.
fn current(b: &mut Bindings) -> Result<String> {
    Ok(name_of(&search(b)?["current"]))
}

/// `name` without its extension, as typed into a rename field.
fn stem(name: &str) -> &str {
    Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name)
}

/// Waits up to 5 s for a `wtype` holding a key to exit.
fn reap(mut holder: Child) -> Result<()> {
    if wait_child(&mut holder, Duration::from_secs(5))?.is_none() {
        let _ = holder.kill();
        let _ = holder.wait();
        return Err(Error::Timeout("wtype holding a key after 5 s".into()));
    }
    Ok(())
}

/// `fields` with every entry of the object `extra` added.
fn merged(mut fields: Value, extra: &Value) -> Value {
    if let (Some(fields), Some(extra)) = (fields.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            fields.insert(key.clone(), value.clone());
        }
    }
    fields
}

/// Switches the window into the session's start mode by name, whatever
/// another step left: a mode switch persists in the window.
fn into_start_mode(b: &mut Bindings) -> Result<()> {
    let wid = b.window_id()?;
    if mode(b)? != b.mode.as_str() {
        let edge = if b.mode == SHALLOW {
            "mode.normal-shallow"
        } else {
            "mode.shallow-normal"
        };
        let what = format!("into {} by name", b.mode);
        act_ok(b, &wid, edge, &what)?;
    }
    Ok(())
}

/// Releases every held listing, including the repeats a watcher delta
/// causes, until none is held and the model has been loaded for five polls.
fn settle_listings(b: &mut Bindings) -> Result<()> {
    let mut quiet = 0;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let state = b.run.inspect()?;
        let held = array(&state["listings_held"], "listings_held")?.clone();
        let loaded = truthy(&state["model_loaded"]);
        if !held.is_empty() {
            for seq in held {
                b.run.control("listing-release", json!({"seq": seq}))?;
            }
            quiet = 0;
        } else if loaded {
            quiet += 1;
            if quiet >= 5 {
                return Ok(());
            }
        }
        pause(0.1);
    }
    Err(Error::Timeout(format!(
        "listings did not settle: {}",
        b.run.last["listings_held"]
    )))
}

/// The numbers of the listings held before they apply.
fn held(b: &mut Bindings) -> Result<Vec<Value>> {
    Ok(array(&b.run.inspect()?["listings_held"], "listings_held")?.clone())
}

/// The window's marks generation, which every user mark change advances.
fn marks_gen(b: &mut Bindings) -> Result<i64> {
    Ok(b.run.inspect()?["marks_gen"].as_i64().unwrap_or(-1))
}

/// Taps the keys in `args` and waits until the cursor is on `want` and the
/// selection is `marks`.
fn step(b: &mut Bindings, args: &[&str], want: &str, how: &str, marks: &[&str]) -> Result<()> {
    keys(args)?;
    b.settle(how, |b| {
        Ok(b.cursor_on(want)? && selected(&mut b.run)? == marks)
    })
}

/// Taps the keys in `args` and waits until [`stems`] is `marks` and the
/// cursor's stem is `at`.
fn stem_step(b: &mut Bindings, args: &[&str], marks: &str, at: &str, how: &str) -> Result<()> {
    keys(args)?;
    b.settle(how, |b| {
        Ok(stems(b)? == marks && cursor_stem(b)?.as_deref() == Some(at))
    })
}

/// (Re-)enters the `cursor` fixture folder: a fresh entry leaves the cursor
/// unplaced, on row 0 by the post-load restore.
fn enter_cursor_folder(b: &mut Bindings, folder: &Path) -> Result<()> {
    if at_model(b, folder)? {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
    }
    b.run.goto(folder)?;
    b.focus_file_view()?;
    b.settle("fresh folder, cursor not placed", |b| {
        let s = b.state()?;
        Ok(s["cursor_placed"] == false && cursor_name(&s).as_deref() == Some("f1.txt"))
    })
}

/// Toggles the cursor's mark with Space and waits for `marks`.
fn toggle(b: &mut Bindings, marks: &[&str]) -> Result<()> {
    tap("space")?;
    b.settle(&format!("Space: marks {marks:?}"), |b| {
        Ok(selected(&mut b.run)? == marks)
    })
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn cursor_survives() {
    // The cursor is kept and moves on its own; the marks stay where they are.
    session("cursor_survives", NORMAL, |b| {
        let folder = b.run.root.join("cursor");
        fs::create_dir(&folder)?;
        for i in 1..=8 {
            fs::write(folder.join(format!("f{i}.txt")), "cursor fixture\n")?;
        }
        for view in ["Detail", "Thumb"] {
            enter_cursor_folder(b, &folder)?;
            if b.key("view")? != view {
                tap("F4")?;
                b.settle(&format!("{view} view"), |b| {
                    Ok(b.key("view")? == view && b.cursor_on("f1.txt")?)
                })?;
            }
            // Detail steps with Down / Ctrl+J; the grid with Right / normal's l
            // (Ctrl+Shift+K shrinks the bulk there).
            let native = if view == "Detail" {
                chord_args(&[], "Down")
            } else {
                chord_args(&[], "Right")
            };
            let alias = if view == "Detail" {
                chord_args(&["ctrl"], "j")
            } else {
                chord_args(&[], "l")
            };
            // The first arrow in a folder still lands on item 2, unmarked.
            step(
                b,
                &native,
                "f2.txt",
                &format!("{view}: first arrow lands on item 2"),
                &[],
            )?;
            step(b, &native, "f3.txt", &format!("{view}: native step"), &[])?;
            toggle(b, &["f3.txt"])?;
            step(
                b,
                &alias,
                "f4.txt",
                &format!("{view}: alias moves on, f3 stays marked"),
                &["f3.txt"],
            )?;
            toggle(b, &["f3.txt", "f4.txt"])?;
            step(
                b,
                &native,
                "f5.txt",
                &format!("{view}: native moves on, both stay marked"),
                &["f3.txt", "f4.txt"],
            )?;
            // End, Home and type-ahead move the cursor and leave the marks too.
            step(
                b,
                &["-k", "End"],
                "f8.txt",
                &format!("{view}: End keeps the marks"),
                &["f3.txt", "f4.txt"],
            )?;
            step(
                b,
                &["-k", "Home"],
                "f1.txt",
                &format!("{view}: Home keeps the marks"),
                &["f3.txt", "f4.txt"],
            )?;
            search_jump(b, "f5")?;
            b.settle(&format!("{view}: a search keeps the marks"), |b| {
                Ok(b.cursor_on("f5.txt")? && selected(&mut b.run)? == ["f3.txt", "f4.txt"])
            })?;
            tap("Escape")?;
            b.settle("Escape clears the marks, cursor stays", |b| {
                Ok(selected(&mut b.run)?.is_empty() && b.cursor_on("f5.txt")?)
            })?;
            step(
                b,
                &native,
                "f6.txt",
                &format!("{view}: arrow after Escape continues from the cursor"),
                &[],
            )?;
            // A trip to the sidebar and back keeps the cursor and the marks.
            toggle(b, &["f6.txt"])?;
            chord(&["ctrl"], "Left")?;
            b.settle("sidebar", |b| Ok(b.key("scope")? == "sidebar"))?;
            chord(&["ctrl"], "Right")?;
            b.settle("back in the file view on the cursor", |b| {
                Ok(b.key("scope")? == "file-view"
                    && b.cursor_on("f6.txt")?
                    && selected(&mut b.run)? == ["f6.txt"])
            })?;
            step(
                b,
                &alias,
                "f7.txt",
                &format!("{view}: alias after a region trip continues from the cursor"),
                &["f6.txt"],
            )?;
            tap("Escape")?;
            b.settle("marks cleared", |b| Ok(selected(&mut b.run)?.is_empty()))?;
            b.run.record("cursor-survives", json!({"view": view}))?;
        }

        // A view switch keeps the cursor; the next arrow continues from it.
        tap("F4")?;
        b.settle("detail view again", |b| Ok(b.key("view")? == "Detail"))?;
        b.settle("view switch keeps the cursor", |b| b.cursor_on("f7.txt"))?;
        step(
            b,
            &["-k", "Down"],
            "f8.txt",
            "arrow after a view switch",
            &[],
        )?;
        // Delete with nothing marked trashes the cursor's file; nothing follows
        // the last row, so the one before takes the cursor, unmarked.
        tap("Delete")?;
        b.settle("f8 trashed, f7 lands unmarked", |b| {
            Ok(!names(&mut b.run)?.iter().any(|n| n == "f8.txt")
                && b.cursor_on("f7.txt")?
                && selected(&mut b.run)?.is_empty())
        })?;
        step(
            b,
            &["-k", "Up"],
            "f6.txt",
            "arrow after a delete continues from the landing row",
            &[],
        )?;
        // Rename: the renamed file keeps the cursor (its reload still marks it).
        tap("F2")?;
        b.settle("inline rename open", |b| Ok(b.key("renaming")? == "inline"))?;
        pause(0.3); // the stem selection lands on idle
        keys(&["g6"])?;
        tap("Return")?;
        b.settle("renamed g6 has the cursor", |b| {
            Ok(b.key("renaming")?.is_null() && b.cursor_on("g6.txt")?)
        })?;
        tap("Escape")?;
        b.settle("marks cleared", |b| Ok(selected(&mut b.run)?.is_empty()))?;
        // g6 now sorts last (f1–f5, f7, g6): Up from it reaches f7.
        step(
            b,
            &["-k", "Up"],
            "f7.txt",
            "arrow after a rename continues from the renamed file",
            &[],
        )?;
        // Re-sort (Name descending, through the header): the cursor keeps its file.
        tap("Tab")?;
        b.settle("headers focused", |b| {
            Ok(b.key("scope")? == "file-view.headers")
        })?;
        let confirms = b.acted("confirm")?;
        tap("space")?;
        b.settle("Name header sorts", |b| {
            Ok(b.acted("confirm")? == confirms + 1)
        })?;
        pause(0.3);
        tap("Escape")?;
        b.settle("body again, cursor on f7", |b| {
            Ok(b.key("scope")? == "file-view" && b.cursor_on("f7.txt")?)
        })?;
        // Descending: g6, f7, f5, … — Down from f7 reaches f5 (ascending would give g6).
        step(
            b,
            &["-k", "Down"],
            "f5.txt",
            "arrow after a re-sort continues in the new order",
            &[],
        )?;
        tap("Tab")?;
        b.settle("headers focused", |b| {
            Ok(b.key("scope")? == "file-view.headers")
        })?;
        tap("space")?;
        pause(0.3);
        tap("Escape")?;
        b.settle("ascending again, body", |b| {
            Ok(b.key("scope")? == "file-view" && b.cursor_on("f5.txt")?)
        })?;
        // A trip to the preview and back keeps the cursor (the preview shows the
        // cursor's file, unmarked).
        let preview_trip = preview_rich(b, "cursor_survives: preview trip")?;
        if preview_trip {
            let shown_before = truthy(&b.key("preview_visible")?);
            if !shown_before {
                tap("F3")?;
                b.settle("preview shown", |b| Ok(truthy(&b.key("preview_visible")?)))?;
            }
            chord(&["ctrl"], "Right")?;
            b.settle("preview focused", |b| Ok(b.key("scope")? == "preview"))?;
            chord(&["ctrl"], "Left")?;
            b.settle("back on the cursor", |b| {
                Ok(b.key("scope")? == "file-view" && b.cursor_on("f5.txt")?)
            })?;
            step(
                b,
                &["-k", "Up"],
                "f4.txt",
                "arrow after a preview trip continues from the cursor",
                &[],
            )?;
            if !shown_before {
                tap("F3")?;
                b.settle("preview hidden again", |b| {
                    Ok(!truthy(&b.key("preview_visible")?))
                })?;
            }
        } else {
            step(
                b,
                &["-k", "Up"],
                "f4.txt",
                "arrow continues from the cursor",
                &[],
            )?;
        }
        // A new folder entry is unplaced again: the first-arrow rule applies.
        enter_cursor_folder(b, &folder)?;
        step(
            b,
            &["-k", "Down"],
            "f2.txt",
            "re-entered folder: first arrow lands on item 2",
            &[],
        )?;
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.record(
            "cursor-survives-lifetime",
            json!({"view_switch": true, "delete": true, "rename": true, "sort": true,
                   "preview_trip": preview_trip, "reentry": true}),
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn cursor_visible() {
    // A key Drake runs itself shows the focus ring like GTK's own keys.
    session("cursor_visible", NORMAL, |b| {
        let folder = b.run.root.join("visible");
        fs::create_dir(&folder)?;
        for i in 1..=40 {
            fs::write(folder.join(format!("v{i:02}.txt")), "visible fixture\n")?;
        }
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        let movers: [(&str, Vec<&str>); 8] = [
            ("first arrow (Drake)", chord_args(&[], "Down")),
            ("Ctrl+J alias", chord_args(&["ctrl"], "j")),
            ("Shift+Down edge", chord_args(&["shift"], "Down")),
            ("Page_Down", chord_args(&[], "Page_Down")),
            ("Ctrl+K alias", chord_args(&["ctrl"], "k")),
            ("Home", chord_args(&[], "Home")),
            ("search", vec!["-k", "slash", "v2", "-k", "Return"]),
            ("arrow after a search", chord_args(&[], "Down")),
        ];
        let mut seen = Map::new();
        for (name, args) in &movers {
            b.run.control("hide-focus-ring", Value::Null)?;
            b.settle("ring hidden", |b| Ok(b.key("focus_visible")? == false))?;
            let before = b.cursor()?;
            keys(args)?;
            b.settle(&format!("{name} moves the cursor"), |b| {
                Ok(b.cursor()? != before)
            })?;
            // After the whole press/release cycle, modifiers included.
            pause(0.3);
            let visible = b.key("focus_visible")?;
            seen.insert((*name).to_owned(), visible.clone());
            require(
                truthy(&visible),
                format!("{name}: the focus ring stayed hidden"),
            )?;
        }
        // A key that does not move focus leaves a hidden ring hidden (GTK's rule).
        b.run.control("hide-focus-ring", Value::Null)?;
        b.settle("ring hidden", |b| Ok(b.key("focus_visible")? == false))?;
        tap("F5")?;
        pause(0.5);
        require(
            b.key("focus_visible")? == false,
            "F5 showed the ring without moving focus",
        )?;
        b.run
            .screenshot_sized("cursor-visible-after-alias", 900, 500)?;
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.record("cursor-visible", Value::Object(seen))
    });
}

/// The file names on the window's clipboard; empty when it holds none.
fn clipboard(b: &mut Bindings) -> Result<Vec<String>> {
    Ok(b.run.inspect()?["snapshot"]["clipboard"]["paths"]
        .as_array()
        .map_or_else(Vec::new, |paths| paths.iter().map(name_of).collect()))
}

/// Opens the context menu with the pointer parked, waits until its surface
/// takes keys, and steps Up to its last row, Current Folder ›.
fn menu_to_current_folder(b: &mut Bindings, open: &str) -> Result<()> {
    park_pointer()?;
    tap("Menu")?;
    b.settle(open, |b| Ok(b.key("scope")? == "menu"))?;
    pause(0.3); // the popover's surface takes keys a moment after it maps
    let ups = b.acted("move.up")?;
    tap("Up")?; // wraps to the last row, Current Folder ›
    b.settle("Up wraps", |b| Ok(b.acted("move.up")? == ups + 1))
}

/// From Current Folder ›: New › and its first row, New Folder.
fn new_folder_from_menu() -> Result<()> {
    tap("Right")?;
    pause(0.3);
    keys(&["n"])?;
    pause(0.1);
    tap("Right")?;
    pause(0.3);
    tap("Return") // New Folder, the submenu's first row
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn marks_model() {
    // File operations act on the marks, or with nothing marked on the cursor's
    // file; a context menu acts on what it was built for; the preview and the
    // status bar follow the cursor.
    session("marks_model", NORMAL, |b| {
        let folder = b.run.root.join("marks");
        fs::create_dir(&folder)?;
        for i in 1..=5 {
            fs::write(folder.join(format!("g{i}.txt")), "marks fixture\n")?;
        }
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        let has = |b: &mut Bindings, name: &str| -> Result<bool> {
            Ok(names(&mut b.run)?.iter().any(|n| n == name))
        };
        b.settle("folder listed, cursor on g1", |b| b.cursor_on("g1.txt"))?;
        tap("Down")?;
        b.settle("cursor g2, nothing marked", |b| {
            Ok(selected(&mut b.run)?.is_empty() && b.cursor_on("g2.txt")?)
        })?;
        // The status names the cursor's file while nothing is marked.
        // (A transient message such as "Config reloaded" holds the bar a few seconds.)
        b.settle_for(
            "status names the cursor file",
            Duration::from_secs(15),
            |b| Ok(status(b)?.starts_with("g2.txt")),
        )?;
        // Copy acts on the cursor's file.
        chord(&["ctrl"], "c")?;
        b.settle("Ctrl+C copies the cursor file", |b| {
            Ok(clipboard(b)? == ["g2.txt"])
        })?;
        // The context menu is built for the cursor's file and acts on it.
        tap("Down")?;
        b.settle("cursor g3, nothing marked", |b| {
            Ok(selected(&mut b.run)?.is_empty() && b.cursor_on("g3.txt")?)
        })?;
        tap("Menu")?;
        b.settle("context menu open", |b| {
            let s = b.state()?;
            Ok(truthy(&s["popup_open"]) || s["scope"] == "menu")
        })?;
        chord(&["ctrl"], "c")?;
        b.settle("menu Copy acts on the cursor file", |b| {
            Ok(clipboard(b)? == ["g3.txt"] && b.key("scope")? == "file-view")
        })?;
        // The preview follows the cursor; clearing the marks does not blank it.
        let shown_before = truthy(&b.key("preview_visible")?);
        if !shown_before {
            tap("F3")?;
            b.settle("preview shown", |b| Ok(truthy(&b.key("preview_visible")?)))?;
        }
        b.settle("preview shows the cursor file", |b| {
            Ok(name_of(&b.key("preview_path")?) == "g3.txt")
        })?;
        // Outside the file view, with nothing marked, there is no target.
        if preview_rich(b, "marks_model: Delete in the preview")? {
            chord(&["ctrl"], "Right")?;
            b.settle("preview focused", |b| Ok(b.key("scope")? == "preview"))?;
            tap("Delete")?;
            pause(0.8);
            require(
                has(b, "g3.txt")?,
                "Delete in the preview trashed the list's cursor file",
            )?;
            chord(&["ctrl"], "Left")?;
            b.settle("back on the cursor", |b| {
                Ok(b.key("scope")? == "file-view" && b.cursor_on("g3.txt")?)
            })?;
        }
        if !shown_before {
            tap("F3")?;
            b.settle("preview hidden again", |b| {
                Ok(!truthy(&b.key("preview_visible")?))
            })?;
        }
        // Delete with nothing marked trashes the cursor's file; the row after it
        // takes the cursor, unmarked, and is the next Delete's target.
        tap("Delete")?;
        b.settle("g3 trashed, cursor on g4, nothing marked", |b| {
            Ok(!has(b, "g3.txt")? && b.cursor_on("g4.txt")? && selected(&mut b.run)?.is_empty())
        })?;
        tap("Delete")?;
        b.settle("next Delete trashes the cursor file g4", |b| {
            Ok(!has(b, "g4.txt")?)
        })?;
        let left = names(&mut b.run)?;
        require(
            left == ["g1.txt", "g2.txt", "g5.txt"],
            format!("only the cursor files went: {left:?}"),
        )?;
        // Current Folder › acts on the open folder even with a subfolder under the
        // cursor (whose own New › would create inside it).
        fs::create_dir(folder.join("sd"))?;
        tap("F5")?;
        b.settle("sd listed", |b| has(b, "sd"))?;
        tap("Escape")?;
        search_jump(b, "sd")?;
        b.settle("search: cursor on sd, nothing marked", |b| {
            Ok(selected(&mut b.run)?.is_empty() && b.cursor_on("sd")?)
        })?;
        let before: BTreeSet<String> = names(&mut b.run)?.into_iter().collect();
        menu_to_current_folder(b, "sd's menu")?;
        new_folder_from_menu()?;
        let created = b.settle_value("a folder created in the open folder", |b| {
            let now: BTreeSet<String> = names(&mut b.run)?.into_iter().collect();
            let new: Vec<&String> = now.difference(&before).collect();
            Ok((new.len() == 1).then(|| new[0].clone()))
        })?;
        require(
            fs::read_dir(folder.join("sd"))?.next().is_none(),
            "Current Folder › created inside the subfolder",
        )?;
        if truthy(&b.key("renaming")?) {
            tap("Escape")?;
            b.settle("rename closed", |b| Ok(b.key("renaming")?.is_null()))?;
        }
        // With several marks the menu still offers Current Folder ›.
        tap("Escape")?;
        search_jump(b, "g1")?;
        b.settle("cursor on g1", |b| b.cursor_on("g1.txt"))?;
        keys(&["-k", "space", "-k", "Down", "-k", "space"])?;
        b.settle("two marked", |b| Ok(selected(&mut b.run)?.len() == 2))?;
        park_pointer()?;
        tap("Menu")?;
        b.settle("menu for two", |b| Ok(b.key("scope")? == "menu"))?;
        pause(0.3);
        let (drills, ups) = (b.acted("menu.drill")?, b.acted("move.up")?);
        tap("Up")?;
        b.settle("Up wraps", |b| Ok(b.acted("move.up")? == ups + 1))?;
        tap("Right")?;
        b.settle("Current Folder › opens with two marked", |b| {
            Ok(b.acted("menu.drill")? == drills + 1)
        })?;
        tap("Escape")?;
        b.settle("back on the first page", |b| Ok(b.key("scope")? == "menu"))?;
        tap("Escape")?;
        b.settle("menu closed", |b| Ok(b.key("scope")? == "file-view"))?;
        // After the region ring's flash has faded, so only the cursor outline shows.
        pause(1.5);
        b.run.control("hide-focus-ring", Value::Null)?;
        b.settle("ring hidden", |b| Ok(b.key("focus_visible")? == false))?;
        b.run
            .screenshot_sized("marks-cursor-outline-ring-hidden", 900, 420)?;
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.record(
            "marks-model",
            json!({"copy": "cursor", "menu": "captured cursor target",
                   "delete": "cursor, then landing row", "preview": "cursor",
                   "outside_target": "none", "current_folder": created}),
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn bulk_marks() {
    // A Shift range adds to the marks and keeps its edges; shrinking gives back
    // only rows the range added.
    session("bulk_marks", NORMAL, |b| {
        let folder = b.run.root.join("bulk");
        fs::create_dir(&folder)?;
        for c in "abcdefgh".chars() {
            fs::write(folder.join(format!("{c}.txt")), "bulk fixture\n")?;
        }
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        let shift = |key| chord_args(&["shift"], key);
        let shrink = |key| chord_args(&["ctrl", "shift"], key);

        tap("Escape")?;
        stem_step(b, &["-k", "Home"], "", "a", "start on a, nothing marked")?;
        stem_step(b, &["-k", "Down", "-k", "space"], "b", "b", "b marked")?;
        stem_step(
            b,
            &[
                "-k", "Down", "-k", "Down", "-k", "Down", "-k", "Down", "-k", "space",
            ],
            "bf",
            "f",
            "f marked",
        )?;
        stem_step(b, &["-k", "Up", "-k", "Up"], "bf", "d", "cursor on d")?;
        // Each wtype call releases Shift: the range stays open across releases.
        stem_step(
            b,
            &shift("Down"),
            "bdef",
            "e",
            "first Shift+Down marks d and e, b and f stay",
        )?;
        stem_step(b, &shift("Down"), "bdef", "f", "the step into f merges it")?;
        stem_step(b, &shift("Down"), "bdefg", "g", "B,D,E,F,G")?;
        stem_step(
            b,
            &shrink("Up"),
            "bdef",
            "f",
            "Ctrl+Shift+Up pulls the bottom edge: g goes",
        )?;
        stem_step(
            b,
            &shrink("Up"),
            "bde",
            "e",
            "f was merged: shrinking gives it back",
        )?;
        stem_step(b, &shrink("Up"), "bd", "d", "down to one row")?;
        stem_step(b, &shrink("Up"), "bd", "d", "a range keeps one row")?;
        stem_step(
            b,
            &shift("Up"),
            "bcd",
            "c",
            "Shift+Up grows the top edge; b is only touched",
        )?;
        // A plain move ends the range; the next Shift opens one at the cursor.
        stem_step(
            b,
            &["-k", "Down"],
            "bcd",
            "d",
            "plain Down moves the cursor only",
        )?;
        stem_step(b, &shift("Down"), "bcde", "e", "a new range at d")?;
        stem_step(
            b,
            &shrink("Down"),
            "bcde",
            "e",
            "Ctrl+Shift+Down pulls the top edge: d, its start row, was marked before",
        )?;
        stem_step(b, &["-k", "Down"], "bcde", "f", "range closed")?;
        stem_step(
            b,
            &shrink("Up"),
            "bcde",
            "f",
            "shrink without an open range does nothing",
        )?;
        // Space ends the range too.
        stem_step(b, &shift("Down"), "bcdefg", "g", "a range at f")?;
        stem_step(b, &["-k", "space"], "bcdef", "g", "Space unmarks g")?;
        stem_step(
            b,
            &shift("Down"),
            "bcdefgh",
            "h",
            "Shift after Space opens a new range at g",
        )?;
        // Select all / none close the range: Shift builds on the new marks.
        stem_step(b, &chord_args(&["ctrl"], "a"), "abcdefgh", "h", "Ctrl+A")?;
        // Everything is one block now: the step into it runs on to its far end, a.
        stem_step(
            b,
            &shift("Up"),
            "abcdefgh",
            "a",
            "Shift after Ctrl+A keeps every mark",
        )?;
        // select.none on Ctrl+backslash: GTK's Ctrl+Shift+A does not match wtype's
        // shifted letter (the resolver runs select.none either way).
        stem_step(
            b,
            &chord_args(&["ctrl"], "backslash"),
            "",
            "a",
            "select.none",
        )?;
        stem_step(
            b,
            &shift("Down"),
            "ab",
            "b",
            "Shift after select.none marks only the new range",
        )?;
        // Shift+End grows to the end, Ctrl+Shift+Home shrinks back to one row.
        tap("Escape")?;
        stem_step(
            b,
            &["-k", "Home", "-k", "Down", "-k", "Down"],
            "",
            "c",
            "cursor on c",
        )?;
        stem_step(b, &shift("End"), "cdefgh", "h", "Shift+End")?;
        stem_step(
            b,
            &shrink("Home"),
            "c",
            "c",
            "Ctrl+Shift+Home shrinks to the first row",
        )?;
        // Into a block: the edge and the cursor go on to its far end.
        tap("Escape")?;
        stem_step(
            b,
            &[
                "-k", "Home", "-k", "j", "-k", "space", "-k", "j", "-k", "space",
            ],
            "bc",
            "c",
            "block b–c",
        )?;
        stem_step(b, &["-k", "Home"], "bc", "a", "cursor on a")?;
        stem_step(
            b,
            &shift("Down"),
            "abc",
            "c",
            "the step into b runs on to c",
        )?;
        stem_step(b, &shrink("Up"), "ab", "b", "the merged c is given back")?;
        // Unmarking a row inside a range splits the range around it: the range
        // grows on either side and the unmarked row stays unmarked.
        tap("Escape")?;
        stem_step(b, &["-k", "Home", "-k", "Down"], "", "b", "cursor on b")?;
        stem_step(b, &shift("Down"), "bc", "c", "a range at b")?;
        stem_step(b, &shift("Down"), "bcd", "d", "b–d")?;
        stem_step(b, &shift("Down"), "bcde", "e", "b–e")?;
        stem_step(
            b,
            &["-k", "Up", "-k", "Up", "-k", "space"],
            "bde",
            "c",
            "Space unmarks c inside the range",
        )?;
        stem_step(
            b,
            &shift("Down"),
            "bdef",
            "f",
            "Shift+Down grows the split range, c stays unmarked",
        )?;
        stem_step(
            b,
            &shift("Up"),
            "abdef",
            "a",
            "Shift+Up grows its top edge past c",
        )?;
        stem_step(
            b,
            &shrink("Up"),
            "abde",
            "e",
            "Ctrl+Shift+Up pulls the bottom edge, c still unmarked",
        )?;
        // additive_bulk = false: a range replaces the marks.
        b.write_config("[selection]\nadditive_bulk = false\n")?;
        b.settle("additive off", |b| {
            Ok(b.run.inspect()?["config"]["additive_bulk"] == false)
        })?;
        tap("Escape")?;
        stem_step(b, &["-k", "Home", "-k", "space"], "a", "a", "a marked")?;
        stem_step(
            b,
            &["-k", "Down", "-k", "Down", "-k", "Down"],
            "a",
            "d",
            "cursor on d",
        )?;
        stem_step(
            b,
            &shift("Down"),
            "de",
            "e",
            "not additive: the range replaces a",
        )?;
        b.write_config("")?;
        b.settle("additive on again", |b| {
            Ok(b.run.inspect()?["config"]["additive_bulk"] == true)
        })?;
        // Grid: one Shift+Down covers a visual row.
        tap("Escape")?;
        tap("F4")?;
        b.settle("grid", |b| Ok(b.key("view")? == "Thumb"))?;
        stem_step(b, &["-k", "Home"], "", "a", "grid: cursor on a")?;
        keys(&shift("Down"))?;
        b.settle("grid: a row marked", |b| {
            let row = stems(b)?;
            Ok(row.len() >= 2 && cursor_stem(b)? == row.chars().last().map(String::from))
        })?;
        let row = stems(b)?;
        require(
            "abcdefgh".starts_with(&row),
            format!("grid row is not contiguous from a: {row}"),
        )?;
        tap("Escape")?;
        tap("F4")?;
        b.settle("detail again", |b| Ok(b.key("view")? == "Detail"))?;
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.record(
            "bulk-marks",
            json!({"grid_row": row.len(), "additive": "B,D,E,F,G",
                   "merge": "stepped-into blocks join, far end", "min_one": true,
                   "closes": ["move", "space", "select.all", "select.none"],
                   "shrink_without_range": "no-op"}),
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn bulk_click() {
    // Normal's Shift+click: the bulk range the keyboard edits too. The click
    // goes through the test hook to the views' own selection function (no
    // pointer route).
    session("bulk_click", NORMAL, |b| {
        let folder = b.run.root.join("bulkclick");
        fs::create_dir(&folder)?;
        for c in "abcdefgh".chars() {
            fs::write(folder.join(format!("{c}.txt")), "bulk click fixture\n")?;
        }
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        let click = |b: &mut Bindings,
                     name: &str,
                     marks: &str,
                     at: &str,
                     how: &str,
                     shift: bool,
                     ctrl: bool|
         -> Result<()> {
            let path = path_text(&folder.join(format!("{name}.txt")));
            b.run
                .control("click", json!({"path": path, "shift": shift, "ctrl": ctrl}))?;
            b.settle(how, |b| {
                Ok(stems(b)? == marks && cursor_stem(b)?.as_deref() == Some(at))
            })
        };

        tap("Escape")?;
        stem_step(b, &["-k", "Home"], "", "a", "cursor on a")?;
        stem_step(
            b,
            &["-k", "j", "-k", "j", "-k", "space"],
            "c",
            "c",
            "c marked",
        )?;
        stem_step(b, &["-k", "j", "-k", "j"], "c", "e", "cursor on e")?;
        click(
            b,
            "g",
            "cefg",
            "g",
            "Shift+click opens a range from the cursor over c",
            true,
            false,
        )?;
        click(
            b,
            "f",
            "cef",
            "f",
            "a shorter Shift+click gives back g, c stays",
            true,
            false,
        )?;
        stem_step(
            b,
            &chord_args(&["shift"], "j"),
            "cefg",
            "g",
            "Shift+J continues the clicked range",
        )?;
        click(
            b,
            "b",
            "bcde",
            "b",
            "Shift+click past the fixed end flips the range: b..e",
            true,
            false,
        )?;
        click(
            b,
            "d",
            "d",
            "d",
            "a plain click replaces and closes the range",
            false,
            false,
        )?;
        click(
            b,
            "f",
            "def",
            "f",
            "Shift+click opens a new range from d",
            true,
            false,
        )?;
        // A click into a block merges it, on to its far end; shorter gives it back.
        click(b, "a", "a", "a", "plain click a", false, false)?;
        click(b, "c", "ac", "c", "Ctrl+click c", false, true)?;
        click(b, "d", "acd", "d", "Ctrl+click d: block c–d", false, true)?;
        stem_step(
            b,
            &["-k", "k", "-k", "k", "-k", "k"],
            "acd",
            "a",
            "cursor back on a",
        )?;
        click(
            b,
            "b",
            "abcd",
            "b",
            "Shift+click b: range a..b, c–d only touched",
            true,
            false,
        )?;
        click(
            b,
            "c",
            "abcd",
            "d",
            "Shift+click into c: the range runs on to d",
            true,
            false,
        )?;
        click(
            b,
            "b",
            "ab",
            "b",
            "shorter: the merged c–d are given back",
            true,
            false,
        )?;
        // Ctrl+Shift+click unmarks from the cursor to the click.
        click(b, "h", "abcdefgh", "h", "Shift+click to h", true, false)?;
        click(
            b,
            "e",
            "abcd",
            "e",
            "Ctrl+Shift+click unmarks from the cursor h to e",
            true,
            true,
        )?;
        // Not additive: Shift+click replaces.
        b.write_config("[selection]\nadditive_bulk = false\n")?;
        b.settle("additive off", |b| {
            Ok(b.run.inspect()?["config"]["additive_bulk"] == false)
        })?;
        click(b, "a", "a", "a", "plain click a", false, false)?;
        click(b, "h", "ah", "h", "Ctrl+click adds h", false, true)?;
        click(
            b,
            "f",
            "fgh",
            "f",
            "not additive: Shift+click replaces with f..h",
            true,
            false,
        )?;
        b.write_config("")?;
        b.settle("additive on again", |b| {
            Ok(b.run.inspect()?["config"]["additive_bulk"] == true)
        })?;
        tap("Escape")?;
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.record(
            "bulk-click",
            json!({"opens": "from the cursor, additive", "continues": "fixed end stays",
                   "keys": "same range", "plain": "closes", "merge": "into a block, far end",
                   "ctrl_shift": "unmarks cursor..click", "not_additive": "replaces"}),
        )
    });
}

/// A real left click on `path`'s row, with `modifiers` held by a `wtype` of
/// its own for the moment of the click: the pointer route through GTK's
/// gestures that the `click` hook leaves out.
fn pointer_click(b: &mut Bindings, path: &Path, modifiers: &[&str]) -> Result<()> {
    let place = b
        .run
        .control("row-in-view", json!({"path": path_text(path)}))?;
    require(
        truthy(&place["in_view"]),
        format!("the row of {} is not in view: {place}", path.display()),
    )?;
    // The row's place is in the file list's coordinates, which start at the
    // pane's top left corner.
    let pane = b.run.inspect()?["tabs"]["panes"]["primary"]["rect"].clone();
    let coordinate = |v: &Value| v.as_f64().unwrap_or(0.0);
    let x = coordinate(&pane[0]) + coordinate(&place["x"]);
    let y = coordinate(&pane[1]) + coordinate(&place["y"]);
    let mut args = Vec::new();
    for modifier in modifiers {
        args.extend(["-M", modifier]);
    }
    args.extend(["-s", "1500"]);
    for modifier in modifiers.iter().rev() {
        args.extend(["-m", modifier]);
    }
    let mut holder = (!modifiers.is_empty())
        .then(|| keys_spawn(&args))
        .transpose()?;
    if holder.is_some() {
        pause(0.4); // the compositor sends the held modifiers to the window
    }
    let clicked = bindings_support::click_window(&mut b.run, x, y);
    if let Some(holder) = holder.as_mut() {
        wait_child(holder, Duration::from_secs(5))?;
    }
    clicked
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn bulk_click_pointer() {
    // Normal's Shift+click, Ctrl+click and Ctrl+Shift+click with the real
    // pointer and real modifiers, the route `bulk_click`'s hook skips.
    session("bulk_click_pointer", NORMAL, |b| {
        let folder = b.run.root.join("bulkpointer");
        fs::create_dir(&folder)?;
        for c in "abcdefgh".chars() {
            fs::write(folder.join(format!("{c}.txt")), "bulk pointer fixture\n")?;
        }
        b.run.set_window_size(900, 420)?;
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        let _pointer = bindings_support::HeldPointer::hold()?;
        let click = |b: &mut Bindings,
                     name: &str,
                     modifiers: &[&str],
                     marks: &str,
                     at: &str,
                     how: &str|
         -> Result<()> {
            pointer_click(b, &folder.join(format!("{name}.txt")), modifiers)?;
            b.settle(how, |b| {
                Ok(stems(b)? == marks && cursor_stem(b)?.as_deref() == Some(at))
            })
        };

        tap("Escape")?;
        stem_step(b, &["-k", "Home"], "", "a", "cursor on a")?;
        stem_step(
            b,
            &["-k", "j", "-k", "j", "-k", "space"],
            "c",
            "c",
            "c marked",
        )?;
        stem_step(b, &["-k", "j", "-k", "j"], "c", "e", "cursor on e")?;
        click(
            b,
            "g",
            &["shift"],
            "cefg",
            "g",
            "Shift+click opens a range from the cursor over c",
        )?;
        b.run
            .screenshot_sized("bulk-click-pointer-shift", 900, 420)?;
        click(
            b,
            "f",
            &["shift"],
            "cef",
            "f",
            "a shorter Shift+click gives back g, c stays",
        )?;
        stem_step(
            b,
            &chord_args(&["shift"], "j"),
            "cefg",
            "g",
            "Shift+J continues the clicked range",
        )?;
        click(
            b,
            "d",
            &[],
            "d",
            "d",
            "a plain click replaces and closes the range",
        )?;
        click(b, "f", &["ctrl"], "df", "f", "Ctrl+click adds f")?;
        click(
            b,
            "h",
            &["shift"],
            "dfgh",
            "h",
            "Shift+click opens a new range from f",
        )?;
        click(
            b,
            "e",
            &["ctrl", "shift"],
            "d",
            "e",
            "Ctrl+Shift+click unmarks from the cursor h to e",
        )?;
        b.run
            .screenshot_sized("bulk-click-pointer-unmark", 900, 420)?;
        tap("Escape")?;
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.record(
            "bulk-click-pointer",
            json!({"shift": "opens from the cursor, shorter gives back", "keys": "continue",
                   "plain": "closes", "ctrl": "adds", "ctrl_shift": "unmarks cursor..click"}),
        )
    });
}

/// The marked rows' and the cursor's numbers in `bulk_page`'s `pNN.txt`
/// fixture.
fn page_rows(b: &mut Bindings) -> Result<(Vec<u32>, Option<u32>)> {
    let number = |name: &str| {
        name.strip_prefix('p')
            .and_then(|n| n.strip_suffix(".txt"))
            .and_then(|n| n.parse::<u32>().ok())
    };
    let mut marks: Vec<u32> = selected(&mut b.run)?
        .iter()
        .filter_map(|n| number(n))
        .collect();
    marks.sort_unstable();
    let cursor = b.cursor()?.as_deref().and_then(number);
    Ok((marks, cursor))
}

/// Presses `args`, waits for the cursor to leave `from` and returns where
/// it went with the marks then.
fn page_step(b: &mut Bindings, args: &[&str], from: u32, how: &str) -> Result<(Vec<u32>, u32)> {
    keys(args)?;
    b.settle(how, |b| Ok(page_rows(b)?.1.is_some_and(|c| c != from)))?;
    // The step's whole turn has run: read the marks and the cursor together.
    pause(0.3);
    let (marks, cursor) = page_rows(b)?;
    let cursor = cursor.ok_or_else(|| Error::Assertion(format!("{how}: no cursor")))?;
    Ok((marks, cursor))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn bulk_page() {
    // Normal's Shift+Page_Down/Up grow the bulk range by a page on top of the
    // marks it opened on; Ctrl+Shift+Page pulls the moved edge back, down to
    // one row; a plain Page key closes the range.
    session("bulk_page", NORMAL, |b| {
        let folder = b.run.root.join("bulkpage");
        fs::create_dir(&folder)?;
        for i in 0..60 {
            fs::write(folder.join(format!("p{i:02}.txt")), "bulk page fixture\n")?;
        }
        b.run.set_window_size(900, 420)?;
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        let with = |range: std::ops::RangeInclusive<u32>| {
            std::iter::once(0).chain(range).collect::<Vec<u32>>()
        };

        tap("Escape")?;
        keys(&["-k", "Home", "-k", "space", "-k", "Down", "-k", "Down"])?;
        b.settle("p00 marked, cursor on p02", |b| {
            Ok(page_rows(b)? == (vec![0], Some(2)))
        })?;
        let shift = |key| chord_args(&["shift"], key);
        let shrink = |key| chord_args(&["ctrl", "shift"], key);

        let (marks, first) = page_step(
            b,
            &shift("Page_Down"),
            2,
            "Shift+Page_Down moves the cursor",
        )?;
        require(
            (5..59).contains(&first) && marks == with(2..=first),
            format!("Shift+Page_Down: a page from p02 on top of p00: {marks:?}, cursor {first}"),
        )?;
        b.run.screenshot_sized("bulk-page-down", 900, 420)?;
        let (marks, second) = page_step(
            b,
            &shift("Page_Down"),
            first,
            "the second Shift+Page_Down moves the cursor",
        )?;
        require(
            second > first && marks == with(2..=second),
            format!("second Shift+Page_Down grows the range: {marks:?}, cursor {second}"),
        )?;
        let (marks, back) = page_step(
            b,
            &shrink("Page_Up"),
            second,
            "Ctrl+Shift+Page_Up moves the cursor",
        )?;
        require(
            (2..second).contains(&back) && marks == with(2..=back),
            format!("Ctrl+Shift+Page_Up pulls the bottom edge back: {marks:?}, cursor {back}"),
        )?;
        let mut at = back;
        while at != 2 {
            let (marks, next) = page_step(
                b,
                &shrink("Page_Up"),
                at,
                "Ctrl+Shift+Page_Up moves the cursor",
            )?;
            require(
                next < at && marks == with(2..=next),
                format!("Ctrl+Shift+Page_Up shrinks toward p02: {marks:?}, cursor {next}"),
            )?;
            at = next;
        }
        keys(&shrink("Page_Up"))?;
        pause(0.5);
        require(
            page_rows(b)? == (vec![0, 2], Some(2)),
            format!("a range keeps one row: {:?}", page_rows(b)?),
        )?;
        let (marks, top) = page_step(b, &shift("Page_Up"), 2, "Shift+Page_Up moves the cursor")?;
        require(
            top == 0 && marks == vec![0, 1, 2],
            format!("Shift+Page_Up grows the top edge to p00: {marks:?}, cursor {top}"),
        )?;
        let (marks, moved) = page_step(
            b,
            &["-k", "Page_Down"],
            0,
            "plain Page_Down moves the cursor",
        )?;
        require(
            moved > 2 && marks == vec![0, 1, 2],
            format!("plain Page_Down moves the cursor only: {marks:?}, cursor {moved}"),
        )?;
        let (marks, _) = page_step(
            b,
            &shift("Page_Down"),
            moved,
            "Shift+Page_Down after the plain key moves the cursor",
        )?;
        require(
            marks.starts_with(&[0, 1, 2]) && marks.contains(&moved),
            format!("a new range opens at the cursor, the marks stay: {marks:?}"),
        )?;
        tap("Escape")?;
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.record(
            "bulk-page",
            json!({"page": first - 2, "grow": [first, second], "shrink_to": back,
                   "top": top, "plain_closes": true}),
        )
    });
}

/// A synthetic tree `<base>/<name>`: `files` empty files alternating between
/// the root and its `sub`, and with `sub_name` one more folder holding
/// `inside.txt`.
fn flat_tree(base: &Path, name: &str, files: usize, sub_name: Option<&str>) -> Result<PathBuf> {
    let root = base.join(name);
    fs::create_dir_all(root.join("sub"))?;
    for i in 0..files {
        let dir = if i % 2 == 1 {
            root.join("sub")
        } else {
            root.clone()
        };
        fs::write(dir.join(format!("f{i:05}.txt")), "")?;
    }
    if let Some(sub_name) = sub_name {
        fs::create_dir(root.join(sub_name))?;
        fs::write(root.join(sub_name).join("inside.txt"), "")?;
    }
    Ok(root)
}

/// The window's flat-view state (`inspect` → `flat`).
fn flat(b: &mut Bindings) -> Result<Value> {
    Ok(b.run.inspect()?["flat"].clone())
}

/// The kind of the flat view's outcome; null before it ended.
fn flat_end(b: &mut Bindings) -> Result<Value> {
    Ok(flat(b)?["end"]["kind"].clone())
}

/// Waits until the window lists `root`, loaded and with rows.
fn root_listed(b: &mut Bindings, description: &str, root: &Path) -> Result<()> {
    let root = path_text(root);
    b.settle(description, |b| {
        let state = b.run.inspect()?;
        Ok(state["model_path"] == root.as_str()
            && truthy(&state["model_loaded"])
            && truthy(&state["paths"]))
    })
}

fn flat_on(b: &mut Bindings, wid: &Value, root: &Path) -> Result<()> {
    let name = root
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    b.run.goto(root)?;
    b.focus_file_view()?;
    root_listed(b, &format!("{name} listed"), root)?;
    act_ok(b, wid, "view.flat", "view.flat by name")?;
    b.settle(&format!("{name}: flat view on"), |b| {
        Ok(truthy(&flat(b)?["on"]))
    })
}

fn flat_off(b: &mut Bindings, wid: &Value) -> Result<()> {
    if truthy(&flat(b)?["on"]) {
        act_ok(b, wid, "view.flat", "view.flat off by name")?;
        b.settle("flat view off", |b| Ok(!truthy(&flat(b)?["on"])))?;
    }
    Ok(())
}

fn chmod(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// Whether the window's last listing holds `path`.
fn in_paths(state: &Value, path: &Path) -> bool {
    let path = path_text(path);
    state["paths"]
        .as_array()
        .is_some_and(|paths| paths.iter().any(|p| p.as_str() == Some(&*path)))
}

fn flat_outcome_cases(b: &mut Bindings, locked: &mut Vec<PathBuf>) -> Result<()> {
    let wid = b.window_id()?;
    let base = b.run.root.join("flat-outcomes");

    // Complete: no warning, the totals line without "incomplete". Six
    // files, three of them in `sub`, which is a row of its own.
    let root = flat_tree(&base, "complete", 6, None)?;
    flat_on(b, &wid, &root)?;
    b.settle("complete: outcome", |b| Ok(!flat_end(b)?.is_null()))?;
    let f = flat(b)?;
    require(
        f["end"]["kind"] == "complete" && f["dirs"] == 1,
        format!("complete: {f}"),
    )?;
    let state = b.run.inspect()?.clone();
    require(
        in_paths(&state, &root.join("sub")) && array(&state["paths"], "paths")?.len() == 7,
        format!("complete: the folder is a row: {}", state["paths"]),
    )?;
    // An earlier message (startup's "Config reloaded") holds the bar for
    // `[status] message_secs` (6 s) before the totals line returns.
    b.settle_for("complete: the totals line", Duration::from_secs(10), |b| {
        Ok(status(b)?.contains("6 files and 1 folder"))
    })?;
    let s = status(b)?;
    require(!s.contains("incomplete"), format!("complete: status {s:?}"))?;
    let (f, s) = (flat(b)?, status(b)?);
    b.run.record(
        "flat-outcome",
        json!({"case": "complete", "flat": f, "status": s}),
    )?;
    flat_off(b, &wid)?;

    // Partial: an unreadable subfolder is counted and named; the rest listed.
    let root = flat_tree(&base, "partial", 6, Some("locked"))?;
    chmod(&root.join("locked"), 0)?;
    locked.push(root.join("locked"));
    flat_on(b, &wid, &root)?;
    b.settle("partial: outcome", |b| Ok(!flat_end(b)?.is_null()))?;
    let f = flat(b)?;
    require(
        f["end"]["kind"] == "partial" && f["end"]["dirs"] == 1 && f["end"]["first"] == "locked",
        format!("partial: {f}"),
    )?;
    let s = status(b)?;
    require(
        s.contains("Flat view is incomplete: 1 item could not be read (first: locked"),
        format!("partial: status {s:?}"),
    )?;
    let state = b.run.inspect()?.clone();
    require(
        in_paths(&state, &root.join("sub").join("f00001.txt")),
        "partial: the readable rows are listed",
    )?;
    let s = status(b)?;
    b.run.record(
        "flat-outcome",
        json!({"case": "partial", "flat": f, "status": s}),
    )?;
    // The warning expires (`[status] message_secs`); the totals line keeps
    // the list marked.
    b.settle_for(
        "partial: the totals line stays marked",
        Duration::from_secs(10),
        |b| Ok(status(b)?.ends_with("— incomplete")),
    )?;
    flat_off(b, &wid)?;

    // Capped (`max_entries` is at least 100): wait until the setting is loaded.
    let default_max = b.run.inspect()?["config"]["flat_max_entries"].clone();
    b.write_config("[flat]\nmax_entries = 100\n")?;
    b.settle("max_entries = 100 loaded", |b| {
        Ok(b.run.inspect()?["config"]["flat_max_entries"] == 100)
    })?;
    // 150 files, half in `sub`: the root's 75 files and `sub` come first
    // (breadth-first), then 24 of `sub`'s files fill the 100 rows.
    let root = flat_tree(&base, "capped", 150, None)?;
    flat_on(b, &wid, &root)?;
    b.settle("capped: outcome", |b| Ok(!flat_end(b)?.is_null()))?;
    let f = flat(b)?;
    let state = b.run.inspect()?.clone();
    require(
        f["end"]["kind"] == "capped"
            && f["end"]["cause"] == "rows"
            && array(&state["paths"], "paths")?.len() == 100,
        format!("capped: {f}"),
    )?;
    let top_kept = (0..150)
        .step_by(2)
        .map(|i| root.join(format!("f{i:05}.txt")))
        .chain([root.join("sub")])
        .all(|p| in_paths(&state, &p));
    require(
        top_kept,
        "capped: the cap keeps the entries nearest the root",
    )?;
    let s = status(b)?;
    require(
        s.contains("Flat view shows the first 100 entries"),
        format!("capped: status {s:?}"),
    )?;
    let (f, s) = (flat(b)?, status(b)?);
    b.run.record(
        "flat-outcome",
        json!({"case": "capped", "flat": f, "status": s}),
    )?;
    flat_off(b, &wid)?;
    b.write_config("")?;
    b.settle("max_entries default restored", |b| {
        Ok(b.run.inspect()?["config"]["flat_max_entries"] == default_max)
    })?;

    // Failed: the root is listed first, then made unreadable, then walked —
    // ordinary navigation would refuse an unreadable folder.
    let root = flat_tree(&base, "failed", 4, None)?;
    b.run.goto(&root)?;
    b.focus_file_view()?;
    root_listed(b, "failed: root listed", &root)?;
    chmod(&root, 0)?;
    locked.push(root.clone());
    act_ok(b, &wid, "view.flat", "view.flat by name")?;
    b.settle("failed: flat view on", |b| Ok(truthy(&flat(b)?["on"])))?;
    b.settle("failed: outcome", |b| Ok(!flat_end(b)?.is_null()))?;
    let f = flat(b)?;
    let reason = format!("cannot read {}", root.display());
    require(
        f["end"]["kind"] == "failed"
            && f["end"]["reason"]
                .as_str()
                .is_some_and(|r| r.contains(&reason)),
        format!("failed: {f}"),
    )?;
    let s = status(b)?;
    require(
        s.contains("Flat view scan failed: cannot read"),
        format!("failed: status {s:?}"),
    )?;
    b.run.record(
        "flat-outcome",
        json!({"case": "failed", "flat": f, "status": s}),
    )?;
    flat_off(b, &wid)?;
    chmod(&root, 0o755)?;
    locked.retain(|p| *p != root);

    // Cancelled: held active after its first batch, then the ✕.
    let root = flat_tree(&base, "cancelled", 5000, None)?;
    b.run.goto(&root)?;
    b.focus_file_view()?;
    root_listed(b, "cancelled: root listed", &root)?;
    b.run.arm("walk")?;
    act_ok(b, &wid, "view.flat", "view.flat by name")?;
    b.settle("cancelled: the walk is held active", |b| {
        Ok(truthy(&b.run.inspect()?["gate"]["reached"]))
    })?;
    let end = flat_end(b)?;
    require(
        end.is_null(),
        format!("cancelled: an outcome before the cancel: {}", flat(b)?),
    )?;
    b.settle("cancelled: the walk's jobs-bar row", |b| {
        Ok(b.run.inspect()?["effect_rows"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r == "Walking")))
    })?;
    let cancel = b.run.control("cancel-effect", json!({"kind": "Walking"}))?;
    require(
        truthy(&cancel["activated"]),
        "cancelled: the ✕ was clickable",
    )?;
    b.run.control("release", Value::Null)?;
    b.settle("cancelled: outcome", |b| Ok(!flat_end(b)?.is_null()))?;
    let f = flat(b)?;
    require(f["end"]["kind"] == "cancelled", format!("cancelled: {f}"))?;
    let s = status(b)?;
    require(
        s.contains("Flat view scan stopped"),
        format!("cancelled: status {s:?}"),
    )?;
    let f = flat(b)?;
    b.run.record(
        "flat-outcome",
        json!({"case": "cancelled", "flat": f, "status": s}),
    )?;
    flat_off(b, &wid)
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn flat_outcomes() {
    // A flat view never shows a partial tree as the whole one: complete,
    // partial, capped, failed and cancelled walks each end with their own
    // outcome and message; folders are rows and the cap keeps the entries
    // nearest the root. Permissions are restored even when a step fails.
    session("flat_outcomes", NORMAL, |b| {
        let mut locked = Vec::new();
        let outcome = flat_outcome_cases(b, &mut locked);
        let gate = b.run.inspect().map(|state| truthy(&state["gate"]["name"]));
        let released = match gate {
            Ok(true) => b.run.control("release", Value::Null).map(drop),
            Ok(false) => Ok(()),
            Err(error) => Err(error),
        };
        for path in &locked {
            let _ = chmod(path, 0o755);
        }
        outcome?;
        released
    });
}

/// The bindings of the mode edges [`mode_switch`] uses: F7 and F8.
const MODE_EDGES: &str =
    "[bindings]\n\"mode.shallow-normal\" = \"F7\"\n\"mode.normal-shallow\" = \"F8\"\n";

/// Fails unless `reply` refused the action.
fn refused(reply: &Value, what: &str) -> Result<()> {
    require(
        reply["result"] == "error",
        format!("{what} was accepted: {reply}"),
    )
}

fn mode_switch(start: &str) {
    // Each transition only from its source mode, by key and by name; refused
    // behind a dialog; a config reload never changes an open window's mode;
    // the indicator shows once shallow can be left.
    session("mode_switch", start, |b| {
        let wid = b.window_id()?;
        let indicator = |b: &mut Bindings| b.key("mode_indicator");
        let a = b.run.a.clone();
        if !at_model(b, &a)? {
            b.run.goto(&a)?;
        }
        b.focus_file_view()?;
        let m = mode(b)?;
        require(
            m == b.mode.as_str(),
            format!("the window starts in the configured mode: {m}"),
        )?;
        if m == "shallow" {
            let shown = indicator(b)?;
            require(
                shown.is_null(),
                format!("shallow shows no indicator while it cannot be left: {shown}"),
            )?;
            act_ok(
                b,
                &wid,
                "mode.shallow-normal",
                "into normal by name, unbound",
            )?;
        }
        b.settle("normal shows its indicator, unbound", |b| {
            Ok(mode(b)? == "normal" && indicator(b)? == "NORMAL")
        })?;
        b.write_config(MODE_EDGES)?;
        b.bindings_loaded(&json!({"mode.shallow-normal": "F7", "mode.normal-shallow": "F8"}))?;
        // The wrong edge does nothing, by key or by name.
        tap("F7")?;
        pause(0.3);
        require(mode(b)? == "normal", "shallow→normal ran in normal (key)")?;
        refused(
            &b.act(&wid, "mode.shallow-normal", Value::Null)?,
            "shallow→normal by name in normal",
        )?;
        tap("F8")?;
        b.settle(
            "F8 enters shallow; a bound edge out shows the indicator",
            |b| Ok(mode(b)? == "shallow" && indicator(b)? == "SHALLOW"),
        )?;
        tap("F8")?;
        pause(0.3);
        require(mode(b)? == "shallow", "normal→shallow ran in shallow (key)")?;
        refused(
            &b.act(&wid, "mode.normal-shallow", Value::Null)?,
            "normal→shallow by name in shallow",
        )?;
        // Behind a dialog every transition is refused, by key and by name.
        b.focus_file_view()?;
        tap("Home")?;
        chord(&["ctrl"], "Delete")?;
        b.settle("delete dialog open", |b| Ok(truthy(&b.key("popup_open")?)))?;
        tap("F7")?;
        pause(0.3);
        require(
            mode(b)? == "shallow" && truthy(&b.key("popup_open")?),
            "a transition ran behind the dialog (key)",
        )?;
        refused(
            &b.act(&wid, "mode.shallow-normal", Value::Null)?,
            "shallow→normal by name behind the dialog",
        )?;
        require(
            mode(b)? == "shallow" && truthy(&b.key("popup_open")?),
            "a transition ran behind the dialog (name)",
        )?;
        tap("Escape")?;
        b.settle("dialog closed", |b| Ok(!truthy(&b.key("popup_open")?)))?;
        // The change is complete before the next key: F7 and Shift+Down in one
        // burst range like normal (bulk adds), not like shallow (anchor replaces).
        let folder = b.run.root.join("modes");
        fs::create_dir(&folder)?;
        for c in "abcde".chars() {
            fs::write(folder.join(format!("{c}.txt")), "mode fixture\n")?;
        }
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        let names = dir_names(&folder)?;
        let n = |i: usize| names[i].as_str();
        keys(&["-k", "Escape", "-k", "Home"])?;
        b.settle("shallow: Home selects a", |b| {
            Ok(marks(b)? == [n(0)] && b.cursor_on(n(0))?)
        })?;
        keys(&["-M", "ctrl", "-k", "Down", "-k", "Down", "-m", "ctrl"])?;
        b.settle("shallow: Ctrl+Down moves the cursor alone to c", |b| {
            Ok(marks(b)? == [n(0)] && b.cursor_on(n(2))?)
        })?;
        keys(&["-k", "F7", "-M", "shift", "-k", "Down", "-m", "shift"])?;
        b.settle("normal at once: the bulk adds c and d to a", |b| {
            Ok(mode(b)? == "normal" && marks(b)? == [n(0), n(2), n(3)])
        })?;
        // Switching keeps the marks and the cursor, and closes the open bulk: the
        // next Shift step in normal opens a new range at the cursor.
        tap("F8")?;
        b.settle("shallow: marks and cursor kept", |b| {
            Ok(mode(b)? == "shallow" && marks(b)? == [n(0), n(2), n(3)] && b.cursor_on(n(3))?)
        })?;
        tap("F7")?;
        b.settle("normal again, marks kept", |b| {
            Ok(mode(b)? == "normal" && marks(b)?.len() == 3)
        })?;
        tap("Escape")?;
        b.settle("marks cleared", |b| Ok(marks(b)?.is_empty()))?;
        tap("F8")?;
        b.settle("shallow", |b| Ok(mode(b)? == "shallow"))?;
        // A normal-only key does nothing in shallow (no arrow alias here).
        let before = b.cursor()?;
        chord(&["ctrl"], "j")?;
        pause(0.3);
        require(b.cursor()? == before, "Ctrl+J moved the cursor in shallow")?;
        // A key held across a change: its release does nothing in the new mode,
        // and it is spent until released. The holds last well past the
        // key-repeat delay, so GDK's repeats arrive after the change. (One wtype
        // holds the key: wtype releases what it holds when it exits.)
        let shown = b.key("preview_visible")?;
        let toggles = b.acted("preview.toggle")?;
        let holder = keys_spawn(&["-P", "F3", "-s", "1500", "-p", "F3"])?;
        pause(0.15);
        act_ok(b, &wid, "mode.shallow-normal", "a change while F3 is held")?;
        reap(holder)?;
        pause(0.4);
        require(
            b.key("preview_visible")? == shown && b.acted("preview.toggle")? == toggles,
            "F3's release toggled the preview after the change",
        )?;
        act_ok(b, &wid, "mode.normal-shallow", "back to shallow")?;
        // A once-per-press key held across a change runs once.
        let views = b.acted("view.mode")?;
        let holder = keys_spawn(&["-P", "F4", "-s", "1500", "-p", "F4"])?;
        b.settle("F4 ran", |b| Ok(b.acted("view.mode")? == views + 1))?;
        act_ok(b, &wid, "mode.shallow-normal", "a change while F4 is held")?;
        reap(holder)?;
        pause(0.4);
        let ran = b.acted("view.mode")? - views;
        require(ran == 1, format!("F4 held across a change ran {ran} times"))?;
        tap("F4")?;
        b.settle("view back", |b| Ok(b.acted("view.mode")? == views + 2))?;
        act_ok(b, &wid, "mode.normal-shallow", "back to shallow again")?;
        // A config reload while F3 is held.
        let mut holder = keys_spawn(&["-P", "F3", "-s", "1500", "-p", "F3"])?;
        pause(0.15);
        b.write_config("[status]\nmessage_secs = 7\n")?;
        b.settle_for(
            "reloaded while F3 is held",
            Duration::from_secs_f64(1.2),
            |b| Ok(status(b)?.contains("Config reloaded") && holder.try_wait()?.is_none()),
        )?;
        reap(holder)?;
        pause(0.4);
        require(
            b.key("preview_visible")? == shown && b.acted("preview.toggle")? == toggles,
            "F3's release toggled the preview after a config reload",
        )?;
        b.write_config("")?;
        // Unbound again: shallow cannot be left by a key, so no indicator.
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.settle("nothing bound: no indicator in shallow", |b| {
            Ok(indicator(b)?.is_null())
        })?;
        // The right edge by name, unbound.
        let reply = b.act(&wid, "mode.shallow-normal", Value::Null)?;
        require(
            reply["result"] == "ok",
            format!("shallow→normal by name: {reply}"),
        )?;
        b.settle("normal again", |b| {
            Ok(mode(b)? == "normal" && indicator(b)? == "NORMAL")
        })?;
        // A config reload with another start mode leaves the open window alone.
        b.write_config_with("[drake]\nmode = \"shallow\"\n", false)?;
        b.settle("start mode reloaded", |b| {
            Ok(b.run.inspect()?["config"]["start_mode"] == "shallow")
        })?;
        pause(0.3);
        require(
            mode(b)? == "normal",
            "a config reload changed an open window's mode",
        )?;
        b.write_config("")?;
        let start_mode = b.mode.clone();
        b.settle("start mode restored", |b| {
            Ok(b.run.inspect()?["config"]["start_mode"] == start_mode.as_str())
        })?;
        if b.mode == SHALLOW {
            act_ok(b, &wid, "mode.normal-shallow", "back to shallow by name")?;
        }
        b.settle("the configured mode again", |b| {
            Ok(mode(b)? == start_mode.as_str())
        })?;
        b.run.goto(&a)?;
        b.run.record(
            "mode-switch",
            json!({"edges": "by key and by name from the source mode only", "dialog": "refused",
                   "reload": "start mode only", "atomic": "next key follows the new mode",
                   "bulk": "closed, marks and cursor kept", "held_key": "release ignored"}),
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn mode_switch_normal() {
    mode_switch(NORMAL);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn mode_switch_shallow() {
    mode_switch(SHALLOW);
}

/// The selection's stems (`s2.txt` → `s2`), in the window's order.
fn selected_stems(b: &mut Bindings) -> Result<Vec<String>> {
    Ok(selected(&mut b.run)?
        .iter()
        .map(|n| stem(n).to_owned())
        .collect())
}

/// Taps the keys in `args` and waits until the selection's stems are `marks`
/// and the cursor's stem is `at`.
fn shallow_step(
    b: &mut Bindings,
    args: &[&str],
    marks: &[&str],
    at: &str,
    how: &str,
) -> Result<()> {
    keys(args)?;
    b.settle(how, |b| {
        Ok(selected_stems(b)? == marks && cursor_stem(b)?.as_deref() == Some(at))
    })
}

fn shallow_selection(start: &str) {
    // Shallow selects like other file managers: arrows move and select (the
    // first Down selects item 1), Shift ranges from the anchor, Ctrl moves the
    // cursor alone and Ctrl+Space toggles, type-ahead selects, Ctrl+Arrow stays
    // in the list, no cursor frame and no indicator.
    session("shallow_selection", start, |b| {
        let wid = b.window_id()?;
        if mode(b)? != "shallow" {
            act_ok(b, &wid, "mode.normal-shallow", "into shallow by name")?;
        }
        b.settle("shallow", |b| Ok(mode(b)? == "shallow"))?;
        let folder = b.run.root.join("shallow");
        fs::create_dir(&folder)?;
        for i in 1..=8 {
            fs::write(folder.join(format!("s{i}.txt")), "shallow fixture\n")?;
        }
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        b.settle("fresh folder, nothing selected", |b| {
            Ok(at_model(b, &folder)?
                && selected_stems(b)?.is_empty()
                && !truthy(&b.key("cursor_placed")?)
                && cursor_stem(b)?.as_deref() == Some("s1"))
        })?;
        require(
            b.key("mode_indicator")?.is_null(),
            "shallow shows an indicator although it cannot be left",
        )?;
        require(
            b.key("cursor_frame")? == false,
            "shallow outlines the cursor",
        )?;
        shallow_step(
            b,
            &["-k", "Down"],
            &["s1"],
            "s1",
            "the first Down selects item 1",
        )?;
        shallow_step(b, &["-k", "Down"], &["s2"], "s2", "Down moves and selects")?;
        shallow_step(
            b,
            &["-M", "shift", "-k", "Down", "-k", "Down", "-m", "shift"],
            &["s2", "s3", "s4"],
            "s4",
            "Shift ranges from s2",
        )?;
        shallow_step(
            b,
            &chord_args(&["shift"], "Up"),
            &["s2", "s3"],
            "s3",
            "Shift+Up pulls the range back",
        )?;
        shallow_step(
            b,
            &chord_args(&["ctrl"], "Down"),
            &["s2", "s3"],
            "s4",
            "Ctrl+Down moves the cursor alone",
        )?;
        shallow_step(
            b,
            &chord_args(&["ctrl"], "space"),
            &["s2", "s3", "s4"],
            "s4",
            "Ctrl+Space adds s4",
        )?;
        shallow_step(
            b,
            &["-M", "ctrl", "-k", "Down", "-k", "Down", "-m", "ctrl"],
            &["s2", "s3", "s4"],
            "s6",
            "Ctrl+Down twice",
        )?;
        shallow_step(
            b,
            &chord_args(&["ctrl"], "space"),
            &["s2", "s3", "s4", "s6"],
            "s6",
            "Ctrl+Space adds s6",
        )?;
        // Ctrl+Left is no region move here: focus stays in the list.
        chord(&["ctrl"], "Left")?;
        pause(0.3);
        let scope = b.key("scope")?;
        require(
            scope == "file-view",
            format!("Ctrl+Left left the list in shallow: {scope}"),
        )?;
        // Delete acts on all four; the landing row is not marked.
        tap("Delete")?;
        b.settle("the four marked files are trashed", |b| {
            let on_disk: Vec<String> = dir_names(&folder)?
                .iter()
                .map(|n| stem(n).to_owned())
                .collect();
            Ok(on_disk == ["s1", "s5", "s7", "s8"] && selected_stems(b)?.is_empty())
        })?;
        // Shift+End from a moved-to row: the anchor follows plain moves.
        shallow_step(b, &["-k", "Home"], &["s1"], "s1", "Home selects s1")?;
        shallow_step(
            b,
            &chord_args(&["shift"], "End"),
            &["s1", "s5", "s7", "s8"],
            "s8",
            "Shift+End ranges to the end",
        )?;
        shallow_step(b, &["s7"], &["s7"], "s7", "type-ahead selects the match")?;
        tap("Escape")?;
        b.settle("Escape clears", |b| Ok(selected_stems(b)?.is_empty()))?;
        // Grid: Right moves and selects, Shift+Right ranges.
        tap("F4")?;
        b.settle("grid", |b| Ok(b.key("view")? == "Thumb"))?;
        shallow_step(b, &["-k", "Home"], &["s1"], "s1", "grid: Home selects s1")?;
        shallow_step(
            b,
            &["-k", "Right"],
            &["s5"],
            "s5",
            "grid: Right moves and selects",
        )?;
        shallow_step(
            b,
            &chord_args(&["shift"], "Right"),
            &["s5", "s7"],
            "s7",
            "grid: Shift+Right ranges",
        )?;
        keys(&["-k", "Escape", "-k", "F4"])?;
        b.settle("detail again", |b| Ok(b.key("view")? == "Detail"))?;
        if b.mode != SHALLOW {
            act_ok(b, &wid, "mode.shallow-normal", "back to normal by name")?;
        }
        let start_mode = b.mode.clone();
        b.settle("the configured mode again", |b| {
            Ok(mode(b)? == start_mode.as_str())
        })?;
        b.run.goto(&a)?;
        b.run.record(
            "shallow-selection",
            json!({"first_down": "selects item 1", "shift": "anchor range",
                   "ctrl": "cursor alone", "ctrl_space": "toggles",
                   "delete": "marks, landing unmarked", "type_ahead": "selects", "grid": true}),
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn shallow_selection_normal() {
    shallow_selection(NORMAL);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn shallow_selection_shallow() {
    shallow_selection(SHALLOW);
}

fn search_mode(start: &str) {
    // `/` opens the search line below the status text; typing moves the current
    // match, Up/Down step, Enter puts the cursor there and keeps the term
    // (highlighted; n / N step), Escape returns to the start row; leaving the
    // line or the folder ends it; letters in normal are hjkl, not type-ahead.
    // `|` separates alternatives (n / N reach both), `\|` is literal, an invalid
    // term shows a message and drops its match.
    session("search_mode", start, |b| {
        let wid = b.window_id()?;
        // A search reveal must scroll only the shown view: the hidden one holds
        // no model, and GTK logs this critical for a scroll into it.
        let gui_log = b.run.root.join("gui.log");
        let log_start = fs::metadata(&gui_log)?.len();
        if mode(b)? != "normal" {
            act_ok(b, &wid, "mode.shallow-normal", "into normal by name")?;
        }
        let folder = b.run.root.join("search");
        fs::create_dir(&folder)?;
        for name in [
            "alpha.txt",
            "beta.txt",
            "gamma.txt",
            "delta.txt",
            "my notes.md",
            "zeta.txt",
        ] {
            fs::write(folder.join(name), "search fixture\n")?;
        }
        fs::create_dir(folder.join("sub"))?;
        fs::write(folder.join("sub/inner.txt"), "search fixture\n")?;
        // List order: folders first.
        let mut names = vec!["sub".to_owned()];
        names.extend(dir_names(&folder)?.into_iter().filter(|n| n != "sub"));
        let n0 = names[0].clone();
        let sub = folder.join("sub");

        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        b.settle("folder listed", |b| {
            Ok(at_model(b, &folder)? && b.cursor_on(&names[0])?)
        })?;
        // Letters in normal: hjkl move, others do nothing (no type-ahead).
        tap("j")?;
        b.settle("j moves down", |b| b.cursor_on(&names[1]))?;
        tap("k")?;
        b.settle("k moves up", |b| b.cursor_on(&names[0]))?;
        keys(&["z"])?;
        pause(0.3);
        require(b.cursor_on(&names[0])?, "a letter jumped in normal")?;
        chord(&["shift"], "j")?;
        b.settle("Shift+J grows a bulk", |b| {
            Ok(selected(&mut b.run)? == names[..2])
        })?;
        tap("Escape")?;
        b.settle("marks cleared", |b| Ok(selected(&mut b.run)?.is_empty()))?;
        // / opens the line; typing moves the current match, the cursor stays.
        tap("slash")?;
        b.settle("the search line opens", |b| {
            let s = b.state()?;
            Ok(truthy(&s["search"]["open"])
                && mode(b)? == "search"
                && s["mode_indicator"] == "SEARCH"
                && s["scope"] == "search-line")
        })?;
        keys(&["gam"])?;
        b.settle("gam: current match gamma", |b| {
            Ok(current(b)? == "gamma.txt")
        })?;
        require(
            b.cursor()?.is_none(),
            "focus left the search line while typing",
        )?;
        b.run.screenshot_sized("search-line-open", 900, 420)?;
        // Smartcase (`[search] case = "smart"`, the default): one uppercase letter
        // makes the term case-sensitive, so Gam misses gamma.txt.
        keys(&[
            "-k",
            "BackSpace",
            "-k",
            "BackSpace",
            "-k",
            "BackSpace",
            "Gam",
        ])?;
        b.settle("Gam: no match (smartcase)", |b| {
            let s = search(b)?;
            Ok(s["text"] == "Gam" && s["current"].is_null() && truthy(&s["no_match"]))
        })?;
        keys(&["-k", "BackSpace", "-k", "BackSpace", "-k", "BackSpace"])?;
        keys(&["my no"])?;
        b.settle("Space is text: 'my no' finds my notes.md", |b| {
            let s = search(b)?;
            Ok(s["text"] == "my no" && name_of(&s["current"]) == "my notes.md")
        })?;
        keys(&[
            "-k",
            "BackSpace",
            "-k",
            "BackSpace",
            "-k",
            "BackSpace",
            "-k",
            "BackSpace",
            "-k",
            "BackSpace",
        ])?;
        keys(&["ta"])?;
        b.settle("ta: a match", |b| Ok(!search(b)?["current"].is_null()))?;
        let first = current(b)?;
        tap("Down")?;
        b.settle("Down steps to another match", |b| Ok(current(b)? != first))?;
        tap("Up")?;
        b.settle("Up steps back", |b| Ok(current(b)? == first))?;
        // Tab / Shift+Tab step as well and never leave the line.
        tap("Tab")?;
        b.settle("Tab steps to another match", |b| {
            Ok(current(b)? != first && mode(b)? == "search" && b.key("scope")? == "search-line")
        })?;
        chord(&["shift"], "Tab")?;
        b.settle("Shift+Tab steps back", |b| {
            Ok(current(b)? == first && mode(b)? == "search" && b.key("scope")? == "search-line")
        })?;
        tap("Return")?;
        b.settle("Enter: normal, cursor on the match, term kept", |b| {
            let s = search(b)?;
            Ok(mode(b)? == "normal"
                && !truthy(&s["open"])
                && b.cursor_on(&first)?
                && s["term"] == "ta")
        })?;
        pause(1.0); // past the region ring's flash
        b.run
            .screenshot_sized("search-term-highlighted", 900, 420)?;
        // n / N step through the term's matches in list order, wrapping.
        let matching: Vec<String> = names
            .iter()
            .filter(|n| n.find('t').is_some_and(|i| n[i..].contains('a')))
            .cloned()
            .collect();
        tap("n")?;
        b.settle("n moves to the next match", |b| {
            let c = b.cursor()?;
            Ok(c.as_deref() != Some(&*first) && c.is_some_and(|c| matching.contains(&c)))
        })?;
        chord(&["shift"], "n")?;
        b.settle("N moves back", |b| b.cursor_on(&first))?;
        // Escape in normal drops the term; n is then unavailable.
        tap("Escape")?;
        b.settle(
            "Escape drops the term",
            |b| Ok(search(b)?["term"].is_null()),
        )?;
        tap("n")?;
        pause(0.3);
        require(b.cursor_on(&first)?, "n acted without a term")?;
        // Escape in the line returns to the start row and drops the term.
        tap("Home")?;
        b.settle("cursor on the first row", |b| b.cursor_on(&n0))?;
        keys(&["-k", "slash", "zeta"])?;
        b.settle("zeta current", |b| Ok(current(b)? == "zeta.txt"))?;
        tap("Escape")?;
        b.settle("Escape: back to the start row", |b| {
            let s = search(b)?;
            Ok(mode(b)? == "normal"
                && !truthy(&s["open"])
                && b.cursor_on(&n0)?
                && s["term"].is_null())
        })?;
        // `|` separates whole alternatives: al|ze reaches alpha and zeta.
        keys(&["-k", "slash", "al|ze"])?;
        b.settle("al|ze: a current match", |b| {
            let s = search(b)?;
            let c = name_of(&s["current"]);
            Ok(s["text"] == "al|ze" && (c == "alpha.txt" || c == "zeta.txt"))
        })?;
        tap("Return")?;
        b.settle("al|ze confirmed", |b| {
            Ok(mode(b)? == "normal" && search(b)?["term"] == "al|ze")
        })?;
        let mut reached = BTreeSet::new();
        reached.insert(b.cursor()?);
        for _ in 0..2 {
            let before = b.cursor()?;
            tap("n")?;
            b.settle("n steps between the alternatives", |b| {
                Ok(b.cursor()? != before)
            })?;
            reached.insert(b.cursor()?);
        }
        let expected: BTreeSet<Option<String>> =
            [Some("alpha.txt".to_owned()), Some("zeta.txt".to_owned())].into();
        require(reached == expected, format!("al|ze reached {reached:?}"))?;
        tap("Escape")?;
        b.settle("al|ze dropped", |b| Ok(search(b)?["term"].is_null()))?;
        // `\|` is a literal bar.
        let bar = folder.join("a|b.txt");
        fs::write(&bar, "search fixture\n")?;
        b.settle("a|b.txt listed", |b| listed(&mut b.run, &bar))?;
        keys(&["-k", "slash", r"a\|b"])?;
        b.settle(r"a\|b finds a|b.txt", |b| {
            let s = search(b)?;
            Ok(s["text"] == r"a\|b"
                && name_of(&s["current"]) == "a|b.txt"
                && s["term_error"].is_null())
        })?;
        tap("Escape")?;
        b.settle(r"a\|b cancelled", |b| {
            Ok(mode(b)? == "normal" && !truthy(&search(b)?["open"]))
        })?;
        fs::remove_file(&bar)?;
        b.settle("a|b.txt gone", |b| Ok(!listed(&mut b.run, &bar)?))?;
        // An invalid term: a message, no current match, nothing highlighted; and
        // fixing it brings the match back.
        keys(&["-k", "slash", "al"])?;
        b.settle("al: alpha current", |b| Ok(current(b)? == "alpha.txt"))?;
        keys(&["|"])?;
        b.settle("al| is invalid", |b| {
            let s = search(b)?;
            Ok(!s["term_error"].is_null()
                && s["term"].is_null()
                && s["current"].is_null()
                && truthy(&s["no_match"]))
        })?;
        let s = status(b)?;
        require(
            s.contains("Empty alternative"),
            format!("no message: {s:?}"),
        )?;
        let invalid = search(b)?;
        b.run.record("search-invalid-term", invalid)?;
        tap("BackSpace")?;
        b.settle("al again: alpha current", |b| {
            let s = search(b)?;
            Ok(name_of(&s["current"]) == "alpha.txt" && s["term_error"].is_null())
        })?;
        tap("Escape")?;
        b.settle("invalid case closed", |b| {
            Ok(mode(b)? == "normal" && !truthy(&search(b)?["open"]))
        })?;
        // Enter on a folder match goes in; the line stays open and empty, so the
        // next name follows at once. Enter on a file then confirms.
        let line_open_empty = |b: &mut Bindings, at: &Path| -> Result<bool> {
            let s = search(b)?;
            Ok(at_model(b, at)? && mode(b)? == "search" && truthy(&s["open"]) && s["text"] == "")
        };
        let line_open_in = |b: &mut Bindings, at: &Path| -> Result<bool> {
            Ok(at_model(b, at)? && mode(b)? == "search" && truthy(&search(b)?["open"]))
        };
        keys(&["-k", "slash", "sub"])?;
        b.settle("sub current", |b| Ok(current(b)? == "sub"))?;
        tap("Return")?;
        b.settle("into sub, the line open and empty", |b| {
            line_open_empty(b, &sub)
        })?;
        // BackSpace on text deletes; on the empty line it takes back the line's
        // last step: back to the folder the entry left, the line staying open
        // and empty; with no step left nothing — never the file view's Back.
        keys(&["x", "-k", "BackSpace"])?;
        b.settle(
            "BackSpace on text deletes",
            |b| Ok(search(b)?["text"] == ""),
        )?;
        pause(0.3);
        require(at_model(b, &sub)?, "BackSpace on text left the folder")?;
        tap("BackSpace")?;
        b.settle(
            "BackSpace on the empty line: the entry taken back, the line open and empty",
            |b| line_open_empty(b, &folder),
        )?;
        tap("BackSpace")?;
        pause(0.5);
        require(
            line_open_in(b, &folder)?,
            "BackSpace with no step left did something",
        )?;
        keys(&["sub"])?;
        b.settle("sub current after back", |b| Ok(current(b)? == "sub"))?;
        tap("Return")?;
        b.settle("into sub again", |b| line_open_in(b, &sub))?;
        // A BackSpace held while erasing stops at the empty line: its repeats
        // take no step; a fresh press does.
        keys(&["ab"])?;
        b.settle("ab typed", |b| Ok(search(b)?["text"] == "ab"))?;
        keys(&["-P", "BackSpace", "-s", "1500", "-p", "BackSpace"])?;
        b.settle("held BackSpace erased the term", |b| {
            Ok(search(b)?["text"] == "")
        })?;
        pause(0.3);
        require(at_model(b, &sub)?, "a held BackSpace stepped back")?;
        tap("BackSpace")?;
        b.settle("a fresh BackSpace steps back", |b| line_open_in(b, &folder))?;
        keys(&["sub"])?;
        b.settle("sub current again", |b| Ok(current(b)? == "sub"))?;
        tap("Return")?;
        b.settle("into sub a third time", |b| line_open_in(b, &sub))?;
        keys(&["inner"])?;
        b.settle("inner current", |b| Ok(current(b)? == "inner.txt"))?;
        tap("Return")?;
        b.settle("Enter on a file: normal, cursor on it", |b| {
            Ok(mode(b)? == "normal" && !truthy(&search(b)?["open"]) && b.cursor_on("inner.txt")?)
        })?;
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        b.settle("back in the fixture", |b| {
            Ok(at_model(b, &folder)? && b.cursor()?.is_some())
        })?;
        tap("Home")?;
        b.settle("cursor on the first row", |b| b.cursor_on(&n0))?;
        // Shift+slash (Shift+7 on a German keyboard) opens it too.
        chord(&["shift"], "slash")?;
        b.settle("Shift+slash opens the line", |b| {
            Ok(truthy(&search(b)?["open"]) && mode(b)? == "search")
        })?;
        tap("Escape")?;
        b.settle("closed", |b| Ok(mode(b)? == "normal"))?;
        // Leaving the line ends the search, the cursor staying.
        keys(&["-k", "slash", "zeta"])?;
        b.settle("zeta current again", |b| Ok(current(b)? == "zeta.txt"))?;
        tap("F6")?;
        b.settle("focus left the line: search ended", |b| {
            Ok(mode(b)? == "normal" && !truthy(&search(b)?["open"]))
        })?;
        b.focus_file_view()?;
        // With end_on_focus_leave = false the line stays open.
        b.write_config("[search]\nend_on_focus_leave = false\n")?;
        b.settle("end_on_focus_leave = false loaded", |b| {
            Ok(b.run.inspect()?["config"]["search_end_on_focus_leave"] == false)
        })?;
        pause(0.5);
        keys(&["-k", "slash", "beta"])?;
        b.settle("beta current", |b| Ok(current(b)? == "beta.txt"))?;
        tap("F6")?;
        pause(0.4);
        require(
            mode(b)? == "search" && truthy(&search(b)?["open"]),
            "the line closed although end_on_focus_leave = false",
        )?;
        // A folder change ends it.
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.settle("folder change ended the search", |b| {
            Ok(mode(b)? == "normal" && !truthy(&search(b)?["open"]))
        })?;
        b.write_config("")?;
        b.settle("end_on_focus_leave default restored", |b| {
            Ok(b.run.inspect()?["config"]["search_end_on_focus_leave"] == true)
        })?;
        pause(0.5);
        // Behind a dialog / does not open the line.
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "Delete")?;
        b.settle("delete dialog open", |b| Ok(truthy(&b.key("popup_open")?)))?;
        tap("slash")?;
        pause(0.3);
        require(
            mode(b)? == "normal" && !truthy(&search(b)?["open"]),
            "/ opened the search behind a dialog",
        )?;
        tap("Escape")?;
        b.settle("dialog closed", |b| Ok(!truthy(&b.key("popup_open")?)))?;
        // The grid: a search highlights there too, Enter lands the cursor.
        tap("F4")?;
        b.settle("grid", |b| Ok(b.key("view")? == "Thumb"))?;
        // Line steps in the grid, so the reveal runs with the detail list hidden.
        tap("slash")?;
        b.settle("grid: search line open", |b| {
            Ok(truthy(&search(b)?["open"]))
        })?;
        keys(&["ta"])?;
        b.settle("grid: ta has a match", |b| {
            Ok(!search(b)?["current"].is_null())
        })?;
        let grid_first = current(b)?;
        tap("Down")?;
        b.settle("grid: Down steps", |b| Ok(current(b)? != grid_first))?;
        tap("Up")?;
        b.settle("grid: Up steps back", |b| Ok(current(b)? == grid_first))?;
        tap("Escape")?;
        b.settle("grid: search line closed", |b| {
            Ok(!truthy(&search(b)?["open"]))
        })?;
        search_jump(b, "delta")?;
        b.settle("grid: cursor on delta", |b| b.cursor_on("delta.txt"))?;
        keys(&["-k", "Escape", "-k", "F4"])?;
        b.settle("detail again", |b| Ok(b.key("view")? == "Detail"))?;
        let log = fs::read(&gui_log)?;
        let start = usize::try_from(log_start)
            .unwrap_or(usize::MAX)
            .min(log.len());
        let text = String::from_utf8_lossy(&log[start..]);
        let hidden_scrolls: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("scroll_to: assertion"))
            .collect();
        require(
            hidden_scrolls.is_empty(),
            format!(
                "a search scrolled a view without rows: {:?}",
                &hidden_scrolls[..hidden_scrolls.len().min(2)]
            ),
        )?;
        b.run.goto(&a)?;
        if b.mode != NORMAL {
            act_ok(b, &wid, "mode.normal-shallow", "back to shallow by name")?;
        }
        b.run.record(
            "search-mode",
            json!({"open": "/ and Shift+7", "typing": "current match, cursor stays",
                   "space": "text", "enter": "cursor on match, term kept", "n_N": "step",
                   "escape": "start row", "focus_leave": "ends (toggle)", "folder": "ends",
                   "dialog": "refused", "letters": "hjkl, no type-ahead"}),
        )
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn search_mode_normal() {
    search_mode(NORMAL);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn search_mode_shallow() {
    search_mode(SHALLOW);
}

/// What [`search_behind_popup`] records of the window around a popup.
fn popup_snap(b: &mut Bindings) -> Result<Value> {
    let s = b.state()?;
    let m = mode(b)?;
    Ok(json!({
        "mode": m, "line_open": s["search"]["open"], "text": s["search"]["text"],
        "selected": s["search"]["selected"], "term": s["search"]["term"],
        "scope": s["scope"], "widget": s["widget"], "popup_open": s["popup_open"],
        "in_popover": s["boundary"], "focus": s["focus"], "cursor": cursor_name(&s),
    }))
}

/// Whether a [`popup_snap`] shows the search going on with `text` typed.
fn searching(snap: &Value, text: &str) -> bool {
    snap["mode"] == "search" && truthy(&snap["line_open"]) && snap["text"] == text
}

/// Opens the search line with `/` and types `term`.
fn open_line(b: &mut Bindings, term: &str) -> Result<()> {
    tap("slash")?;
    b.settle("search line open", |b| {
        Ok(truthy(&search(b)?["open"]) && mode(b)? == "search" && b.key("scope")? == "search-line")
    })?;
    keys(&[term])?;
    b.settle(&format!("term {term:?} typed"), |b| {
        Ok(search(b)?["text"] == term)
    })
}

/// Ends the search and drops a confirmed term, back in the file view.
fn back_to_normal(b: &mut Bindings) -> Result<()> {
    if mode(b)? == "search" {
        tap("Escape")?;
    }
    b.settle("back in normal, line closed", |b| {
        Ok(mode(b)? == "normal" && !truthy(&search(b)?["open"]))
    })?;
    b.focus_file_view()?;
    tap("Escape")?; // drops a confirmed term, if any
    pause(0.2);
    Ok(())
}

/// Whether a centred surface is open with its button focused.
fn surface_up(b: &mut Bindings) -> Result<bool> {
    let s = b.state()?;
    Ok(truthy(&s["popup_open"]) && s["widget"] == "Button")
}

/// Centred surfaces over the search line, `stacked` deep, each closed by
/// Cancel (Escape): the search goes on after the last.
fn surface_case(b: &mut Bindings, label: &str, stacked: usize) -> Result<()> {
    open_line(b, "vi")?;
    for i in 1..=stacked {
        b.run
            .control("present-surface", json!({"title": format!("{label} {i}")}))?;
        b.settle(&format!("{label}: surface {i} open"), surface_up)?;
    }
    let snap = popup_snap(b)?;
    b.run.record(
        "search-behind-popup",
        merged(
            json!({"case": label, "phase": "open", "stacked": stacked}),
            &snap,
        ),
    )?;
    for _ in 1..stacked {
        tap("Escape")?;
        pause(0.3);
        require(
            surface_up(b)?,
            format!(
                "{label}: closing the top surface closed more than it: {}",
                popup_snap(b)?
            ),
        )?;
        let reached = truthy(&search(b)?["open"]) && b.key("scope")? == "search-line";
        require(
            !reached,
            format!(
                "{label}: focus reached the line before the last surface closed: {}",
                popup_snap(b)?
            ),
        )?;
    }
    tap("Escape")?;
    b.settle(&format!("{label}: last surface closed"), |b| {
        Ok(!truthy(&b.key("popup_open")?))
    })?;
    pause(0.3);
    let after = popup_snap(b)?;
    b.run.record(
        "search-behind-popup",
        merged(json!({"case": label, "phase": "after"}), &after),
    )?;
    require(
        searching(&after, "vi") && after["scope"] == "search-line",
        format!("{label}: the search did not survive the dialog: {after}"),
    )?;
    keys(&["c"])?;
    b.settle(&format!("{label}: typing goes on"), |b| {
        let s = search(b)?;
        Ok(s["text"] == "vic" && name_of(&s["current"]) == "victim.txt")
    })?;
    tap("Escape")?;
    b.settle(&format!("{label}: Escape ends the search"), |b| {
        Ok(mode(b)? == "normal" && !truthy(&search(b)?["open"]))
    })?;
    back_to_normal(b)
}

fn search_behind_popup(start: &str) {
    // Popups opened while the search line has focus. Centred surfaces (A, test
    // hook `present-surface`): the implicit cancel is refused behind them; after
    // the last one closes the line has focus again and the search goes on. B1:
    // GtkText's menu in the line keeps the search. B2: Drake's context menu
    // (test hook `context-click`, the right-click handler without pointer input)
    // ends it, the list unchanged. C: another window taking focus keeps it. D: a
    // real Drake dialog over the line — the close prompt a window close request
    // raises while a job runs (a bulk copy, closed by `swaymsg kill`): after
    // Cancel the term is back, unselected, and typing extends it. Every case
    // first asserts that its popup (or the window switch) really happened.
    session("search_behind_popup", start, |b| {
        let wid = b.window_id()?;
        if mode(b)? != "normal" {
            act_ok(b, &wid, "mode.shallow-normal", "into normal by name")?;
        }
        let folder = b.run.root.join("popup-search");
        fs::create_dir(&folder)?;
        for name in ["alpha.txt", "victim.txt", "zeta.txt"] {
            fs::write(folder.join(name), "popup fixture\n")?;
        }
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        detail_view(b)?;
        b.settle("folder listed", |b| {
            Ok(at_model(b, &folder)? && b.cursor()?.is_some())
        })?;

        // A: centred surfaces, single and stacked. Always closed by Cancel (Escape).
        surface_case(b, "A-dialog", 1)?;
        surface_case(b, "A-nested", 2)?;
        b.write_config("[search]\nend_on_focus_leave = false\n")?;
        b.settle("end_on_focus_leave = false loaded", |b| {
            Ok(b.run.inspect()?["config"]["search_end_on_focus_leave"] == false)
        })?;
        pause(0.5);
        surface_case(b, "A-config", 1)?;
        b.write_config("")?;
        b.settle("end_on_focus_leave default restored", |b| {
            Ok(b.run.inspect()?["config"]["search_end_on_focus_leave"] == true)
        })?;
        pause(0.5);

        // D: a real dialog raised by something other than a key in the line. A
        // copy of many small files keeps a job running; the compositor's close
        // request (`swaymsg kill`) makes Drake ask before abandoning it, once
        // draked is stopped (with it the last window hands the copy over). The
        // prompt stays up even if the job ends meanwhile, so the job only has to
        // be running at the request. Cancel keeps the window; the line gets
        // focus back without its term selected, so the next key extends it.
        let bulk = b.run.root.join("close-prompt-bulk");
        fs::create_dir(&bulk)?;
        // Hundreds of files take seconds to copy, while the close request
        // follows the start within milliseconds.
        for i in 0..400 {
            fs::write(bulk.join(format!("b{i:05}")), "x")?;
        }
        let dest = b.run.root.join("close-prompt-dest");
        fs::create_dir(&dest)?;
        b.focus_window()?;
        b.settle("D: test window active", |b| Ok(truthy(&b.key("active")?)))?;
        open_line(b, "vi")?;
        let copy = b.run.job(
            "copy",
            json!({"sources": [path_text(&bulk)], "destination": path_text(&dest),
                   "conflict": "overwrite"}),
        )?;
        require(
            array(&b.run.inspect()?["jobs"], "jobs")?
                .iter()
                .any(|j| j["id"] == copy.as_str()),
            "D: the copy ended before the close request",
        )?;
        // With draked running the last window would hand the copy over.
        b.run.stop_daemon()?;
        let pid = b.run.app_pid()?;
        swaymsg(&[&format!("[pid={pid}]"), "kill"])?;
        b.settle("D: the close prompt opened", surface_up)?;
        let opened = popup_snap(b)?;
        b.run.record(
            "search-behind-popup",
            merged(json!({"case": "D-close-prompt", "phase": "open"}), &opened),
        )?;
        require(
            searching(&opened, "vi"),
            format!("D: the close prompt ended the search: {opened}"),
        )?;
        tap("Escape")?;
        b.settle("D: close prompt cancelled", |b| {
            Ok(!truthy(&b.key("popup_open")?))
        })?;
        pause(0.3);
        let after = popup_snap(b)?;
        b.run.record(
            "search-behind-popup",
            merged(json!({"case": "D-close-prompt", "phase": "after"}), &after),
        )?;
        require(
            searching(&after, "vi")
                && after["scope"] == "search-line"
                && after["selected"].is_null(),
            format!("D: the term did not come back unselected: {after}"),
        )?;
        keys(&["c"])?;
        b.settle("D: typing extends the term", |b| {
            let s = search(b)?;
            Ok(s["text"] == "vic" && name_of(&s["current"]) == "victim.txt")
        })?;
        tap("Escape")?;
        b.settle("D: Escape ends the search", |b| {
            Ok(mode(b)? == "normal" && !truthy(&search(b)?["open"]))
        })?;
        b.run.terminal(&copy, "ok")?;
        back_to_normal(b)?;

        // B1: GtkText's own menu in the line, opened by key (Shift+F10, not a
        // pointer right-click): it borrows the line's focus; the search stays.
        open_line(b, "al")?;
        chord(&["shift"], "F10")?;
        b.settle("B1: the line's text menu opened", |b| {
            Ok(truthy(&b.key("boundary")?))
        })?;
        let opened = popup_snap(b)?;
        b.run.record(
            "search-behind-popup",
            merged(json!({"case": "B1-text-menu", "phase": "open"}), &opened),
        )?;
        require(
            searching(&opened, "al"),
            format!("B1: the text menu ended the search: {opened}"),
        )?;
        tap("Escape")?;
        b.settle("B1: menu closed", |b| Ok(!truthy(&b.key("boundary")?)))?;
        pause(0.3);
        let after = popup_snap(b)?;
        b.run.record(
            "search-behind-popup",
            merged(json!({"case": "B1-text-menu", "phase": "after"}), &after),
        )?;
        require(
            searching(&after, "al") && after["scope"] == "search-line",
            format!("B1: the search did not survive the text menu: {after}"),
        )?;
        back_to_normal(b)?;

        // C: another window takes focus while searching: the search survives,
        // the line has focus again on return. First assert the switch happened.
        let other = second_window(&mut b.run)?;
        pause(1.5); // the second window maps (and may take focus)
        b.focus_window()?;
        b.settle("C: test window active", |b| Ok(truthy(&b.key("active")?)))?;
        open_line(b, "al")?;
        focus_pid(b.run.processes[other].pid())?;
        b.settle("C: the other window took focus", |b| {
            Ok(!truthy(&b.key("active")?))
        })?;
        pause(0.3);
        let away = popup_snap(b)?;
        b.run.record(
            "search-behind-popup",
            merged(json!({"case": "C-window-switch", "phase": "away"}), &away),
        )?;
        require(
            searching(&away, "al"),
            format!("C: losing the window ended the search: {away}"),
        )?;
        b.focus_window()?;
        b.settle("C: test window active again", |b| {
            Ok(truthy(&b.key("active")?))
        })?;
        pause(0.3);
        let back = popup_snap(b)?;
        b.run.record(
            "search-behind-popup",
            merged(json!({"case": "C-window-switch", "phase": "back"}), &back),
        )?;
        require(
            searching(&back, "al") && back["scope"] == "search-line",
            format!("C: the search did not come back with the window: {back}"),
        )?;
        keys(&["x"])?;
        b.settle("C: typing extends the term", |b| {
            Ok(search(b)?["text"] == "alx")
        })?;
        b.run.processes[other].signal(rustix::process::Signal::TERM)?;
        b.run.processes[other].wait(Duration::from_secs(10))?;
        b.focus_window()?;
        b.settle("C: test window active after the other closed", |b| {
            Ok(truthy(&b.key("active")?))
        })?;
        back_to_normal(b)?;

        // B2: Drake's context menu through its right-click handler (test hook),
        // not physical pointer input. Clicking a file leaves the line: the
        // search ends, but the list the menu acts on stays as it was.
        open_line(b, "al")?;
        let listing = |b: &mut Bindings| -> Result<(Value, Vec<String>)> {
            let state = b.run.inspect()?;
            let mut paths: Vec<String> = array(&state["paths"], "paths")?
                .iter()
                .map(|p| p.as_str().unwrap_or("").to_owned())
                .collect();
            paths.sort();
            Ok((state["model_path"].clone(), paths))
        };
        let before = listing(b)?;
        b.run
            .control("context-click", json!({"x": 80.0, "y": 60.0}))?;
        b.settle("B2: Drake's context menu opened", |b| {
            let s = b.state()?;
            Ok(s["scope"] == "menu" && s["widget"] == "Popover")
        })?;
        let opened = popup_snap(b)?;
        b.run.record(
            "search-behind-popup",
            merged(json!({"case": "B2-context-menu", "phase": "open"}), &opened),
        )?;
        require(
            opened["mode"] == "normal" && !truthy(&opened["line_open"]) && opened["term"].is_null(),
            format!("B2: a right-click on a file did not end the search: {opened}"),
        )?;
        require(
            listing(b)? == before,
            "B2: ending the search changed the list under the menu",
        )?;
        tap("Escape")?;
        b.settle("B2: menu closed", |b| Ok(b.key("scope")? != "menu"))?;
        pause(0.3);
        let after = popup_snap(b)?;
        b.run.record(
            "search-behind-popup",
            merged(json!({"case": "B2-context-menu", "phase": "after"}), &after),
        )?;
        back_to_normal(b)
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn search_behind_popup_normal() {
    search_behind_popup(NORMAL);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn search_behind_popup_shallow() {
    search_behind_popup(SHALLOW);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn joint_regions() {
    // Re-enter every region repeatedly, with both region-cycle shortcuts.
    session("joint_regions", NORMAL, |b| {
        b.focus_file_view()?;
        if !truthy(&b.key("preview_visible")?) {
            tap("F3")?;
            b.settle("preview shown for joint run", |b| {
                Ok(truthy(&b.key("preview_visible")?))
            })?;
        }
        // At the default size the sidebar is shown beside the open preview, so
        // the ring has four members.
        b.run.screenshot("bindings-regions-start")?;
        pause(1.0); // the sidebar decides once the new width has held
        let s = b.state()?;
        require(
            !truthy(&s["sidebar_hidden"]),
            format!("sidebar hidden at the default size: {s}"),
        )?;
        let rich = preview_rich(b, "joint_regions: the preview as a region")?;
        let mut regions: BTreeSet<String> =
            ["file-view", "sidebar", "header"].map(String::from).into();
        if rich {
            regions.insert("preview".to_owned());
        }
        let region = |b: &mut Bindings| -> Result<String> {
            let r = b.key("focus_region")?;
            Ok(r.as_str().map_or_else(|| r.to_string(), str::to_owned))
        };
        let mut visited = BTreeSet::new();
        for _ in 0..3 {
            for _ in 0..4 {
                tap("F6")?;
                pause(0.1);
                visited.insert(region(b)?);
            }
            for _ in 0..4 {
                chord(&["shift"], "F6")?;
                pause(0.1);
                visited.insert(region(b)?);
            }
        }
        require(
            visited == regions,
            format!(
                "region cycle missed {:?}, visited {visited:?}",
                regions.difference(&visited).collect::<Vec<_>>()
            ),
        )?;
        b.focus_file_view()?;
        let mut spatial = vec![
            ("Left", "sidebar"),
            ("Right", "file-view"),
            ("Up", "header"),
            ("Down", "file-view"),
        ];
        if rich {
            spatial.extend([("Right", "preview"), ("Left", "file-view")]);
        }
        for (direction, scope) in &spatial {
            chord(&["ctrl"], direction)?;
            b.settle(&format!("spatial move to {scope}"), |b| {
                Ok(b.key("scope")? == *scope)
            })?;
        }
        // One competing local binding per region; each must suppress window F4.
        let mut local = vec![
            ("file-view", "select.all"),
            ("sidebar", "move.down"),
            ("header", "focus.next"),
            ("preview", "focus.next"),
        ];
        if !rich {
            local.retain(|(scope, _)| *scope != "preview");
        }
        let mut text = String::new();
        for (scope, action) in &local {
            let _ = write!(text, "[bindings.{scope}]\n\"{action}\" = \"F4\"\n");
        }
        b.write_config(&text)?;
        let mut expected = Map::new();
        for (scope, action) in &local {
            expected.insert((*scope).to_owned(), json!({*action: "F4"}));
        }
        b.bindings_loaded(&Value::Object(expected))?;
        for (scope, direction) in [
            ("file-view", None),
            ("sidebar", Some("Left")),
            ("header", Some("Up")),
            ("preview", Some("Right")),
        ] {
            let Some(&(_, action)) = local.iter().find(|(s, _)| *s == scope) else {
                continue;
            };
            b.focus_file_view()?;
            if let Some(direction) = direction {
                chord(&["ctrl"], direction)?;
            }
            b.settle(&format!("competing binding focus {scope}"), |b| {
                Ok(b.key("scope")? == scope)
            })?;
            let (before, modes) = (b.acted(action)?, b.acted("view.mode")?);
            tap("F4")?;
            b.settle(&format!("local {scope} action"), |b| {
                Ok(b.acted(action)? == before + 1)
            })?;
            require(
                b.acted("view.mode")? == modes,
                format!("window F4 also ran in {scope}"),
            )?;
        }
        b.write_config("")?;
        b.bindings_loaded(&json!({}))?;
        b.focus_file_view()?;
        // Resizing must not leave stale region targets or break re-entry. At
        // 800 px the open preview leaves the file list too narrow for the
        // sidebar: hidden, it is no Ctrl+Left target.
        let mut hidden = Map::new();
        for width in [1100_u64, 800] {
            b.run
                .screenshot_sized(&format!("bindings-regions-{width}"), width, 600)?;
            pause(1.0); // the sidebar decides once the new width has held
            let is_hidden = b.key("sidebar_hidden")?;
            hidden.insert(width.to_string(), is_hidden.clone());
            let steps = if truthy(&is_hidden) {
                // Ctrl+Left has no target and stays; Ctrl+Right still reaches
                // the preview, so the next steps start back from the file view.
                chord(&["ctrl"], "Left")?;
                pause(0.3);
                require(
                    b.key("scope")? == "file-view",
                    format!("resized {width}: Ctrl+Left entered the hidden sidebar"),
                )?;
                let mut steps = if rich {
                    vec![("Right", "preview"), ("Left", "file-view")]
                } else {
                    Vec::new()
                };
                steps.extend([("Up", "header"), ("Down", "file-view")]);
                steps
            } else {
                vec![
                    ("Left", "sidebar"),
                    ("Right", "file-view"),
                    ("Up", "header"),
                    ("Down", "file-view"),
                ]
            };
            for (direction, scope) in steps {
                chord(&["ctrl"], direction)?;
                b.settle(&format!("resized {width} focus {scope}"), |b| {
                    Ok(b.key("scope")? == scope)
                })?;
            }
        }
        b.run.record(
            "joint-region-cycles-and-competing-bindings",
            json!({"visited": visited, "sidebar_hidden": hidden}),
        )
    });
}

/// The fixture folder of [`refresh_marks`] and whether it runs in shallow.
struct Refresh {
    folder: PathBuf,
    shallow: bool,
}

impl Refresh {
    fn on_disk(&self) -> Result<Vec<String>> {
        dir_names(&self.folder)
    }

    fn has(&self, name: &str) -> Result<bool> {
        Ok(self.on_disk()?.iter().any(|n| n == name))
    }

    /// The marks a cursor move to `name` makes: normal moves the cursor alone
    /// (the search line); shallow's type-ahead moves it and marks the match, a
    /// user mark change of its own.
    fn moved(&self, name: &str) -> Vec<String> {
        if self.shallow {
            vec![name.to_owned()]
        } else {
            Vec::new()
        }
    }

    /// Focus into the file view: Ctrl+Arrow region moves are normal's; F6
    /// steps the region ring in both modes.
    fn home(&self, b: &mut Bindings) -> Result<()> {
        if !self.shallow {
            return b.focus_file_view();
        }
        for _ in 0..6 {
            let s = b.state()?;
            if s["scope"] == "file-view" && !truthy(&s["popup_open"]) {
                return Ok(());
            }
            tap(if s["scope"] == "path-bar" {
                "Escape"
            } else {
                "F6"
            })?;
            pause(0.25);
        }
        Err(Error::Timeout(format!(
            "file view not focused: {}",
            b.state()?
        )))
    }

    fn to(&self, b: &mut Bindings, name: &str) -> Result<()> {
        self.home(b)?;
        if self.shallow {
            keys(&[name])?;
        } else {
            search_jump(b, name)?;
        }
        b.settle(&format!("cursor on {name}"), |b| b.cursor_on(name))?;
        if self.shallow {
            pause(1.0); // the type-ahead buffer resets before the next keys
        }
        Ok(())
    }

    /// F2 on `old` (the cursor's file, nothing marked), type `new`: the
    /// rename's refresh listing is held. Returns its number.
    fn rename(&self, b: &mut Bindings, old: &str, new: &str) -> Result<Value> {
        let before = held(b)?.len();
        self.to(b, old)?;
        tap("Escape")?; // an earlier rename's own mark; before this target is armed
        b.settle(&format!("nothing marked before renaming {old}"), |b| {
            Ok(marks(b)?.is_empty())
        })?;
        tap("F2")?;
        b.settle(&format!("rename open on {old}"), |b| {
            Ok(!b.key("renaming")?.is_null())
        })?;
        pause(0.3); // the stem selection lands on idle
        keys(&[stem(new)])?;
        tap("Return")?;
        b.settle(&format!("{old} renamed on disk"), |_| {
            Ok(self.has(new)? && !self.has(old)?)
        })?;
        b.settle("the rename's refresh held", |b| Ok(held(b)?.len() > before))?;
        Ok(held(b)?.last().cloned().unwrap_or(Value::Null))
    }

    /// F2 with nothing marked renames the cursor's file; `kept` (the earlier
    /// rename's target) must stay as it is on disk.
    fn rename_cursor_file(
        &self,
        b: &mut Bindings,
        name: &str,
        new: &str,
        kept: &str,
    ) -> Result<()> {
        let (c, m) = (b.cursor()?, marks(b)?);
        require(
            c.as_deref() == Some(name) && m == self.moved(name),
            format!("before F2: cursor {c:?}, marks {m:?}"),
        )?;
        tap("F2")?;
        b.settle(&format!("rename open on {name}"), |b| {
            Ok(!b.key("renaming")?.is_null())
        })?;
        pause(0.3);
        keys(&[stem(new)])?;
        tap("Return")?;
        b.settle(&format!("{name} renamed"), |_| self.has(new))?;
        require(
            self.has(kept)? && !self.has(name)?,
            format!("wrong rename target: {:?}", self.on_disk()?),
        )?;
        settle_listings(b)
    }

    fn escape_twice(&self, b: &mut Bindings) -> Result<()> {
        // The failing order: the listing applies before the cursor moves (a
        // cursor move alone already makes the rename's snapshot stale). The
        // second Escape clears nothing and must still count.
        self.rename(b, "a.txt", "r.txt")?;
        let (m, c, h) = (marks(b)?, b.cursor()?, held(b)?);
        let mode = b.mode.clone();
        b.run.record(
            "refresh-marks-held",
            json!({"mode": mode, "marks": m, "cursor": c, "held": h}),
        )?;
        let g0 = marks_gen(b)?;
        tap("Escape")?;
        b.settle("first Escape: no marks", |b| Ok(marks(b)?.is_empty()))?;
        let g1 = marks_gen(b)?;
        require(
            g1 > g0,
            format!("Escape did not advance the marks generation: {g0} → {g1}"),
        )?;
        tap("Escape")?;
        pause(0.2);
        let g2 = marks_gen(b)?;
        require(
            g2 > g1,
            format!("Escape on no marks did not advance the marks generation: {g1} → {g2}"),
        )?;
        settle_listings(b)?;
        let m = marks(b)?;
        require(
            m.is_empty(),
            format!("the refresh restored marks the user cleared: {m:?}"),
        )?;
        self.to(b, "c.txt")?;
        self.rename_cursor_file(b, "c.txt", "c2.txt", "r.txt")?;
        b.run.record(
            "refresh-marks-escape",
            json!({"ok": true, "marks_gen": [g0, g1, g2]}),
        )
    }

    fn move_then_release(&self, b: &mut Bindings) -> Result<()> {
        self.rename(b, "k.txt", "w.txt")?;
        tap("Escape")?;
        b.settle("marks cleared", |b| Ok(marks(b)?.is_empty()))?;
        self.to(b, "l.txt")?;
        settle_listings(b)?;
        let m = marks(b)?;
        require(
            m == self.moved("l.txt"),
            format!("after the release: marks {m:?}"),
        )?;
        self.rename_cursor_file(b, "l.txt", "l2.txt", "w.txt")?;
        b.run
            .record("refresh-marks-move-then-release", json!({"ok": true}))
    }

    fn empty_escape(&self, b: &mut Bindings) -> Result<()> {
        // Only the empty → empty clear: nothing is marked while the rename's
        // refresh is held; one Escape, which must count on its own.
        self.rename(b, "b.txt", "s.txt")?;
        let before = marks(b)?;
        require(
            before.is_empty(),
            format!("the rename marked its target before its refresh applied: {before:?}"),
        )?;
        let g0 = marks_gen(b)?;
        tap("Escape")?;
        pause(0.2);
        require(
            marks_gen(b)? > g0,
            format!("Escape on no marks did not advance the marks generation: {g0}"),
        )?;
        settle_listings(b)?;
        let m = marks(b)?;
        require(
            m.is_empty(),
            format!("the refresh marked {m:?} after an empty Escape"),
        )?;
        self.to(b, "d.txt")?;
        self.rename_cursor_file(b, "d.txt", "d2.txt", "s.txt")?;
        b.run
            .record("refresh-marks-empty-escape", json!({"ok": true}))
    }

    fn overlap(&self, b: &mut Bindings) -> Result<()> {
        // The rename's refresh and an F5 refresh started after the marks were
        // cleared are both held. The F5 snapshot is built from the still-armed
        // rename target; it must not mark it. Newest released first, then
        // oldest first.
        for (order, (old, new, next, next_new)) in [
            ("newest first", ("e.txt", "t.txt", "f.txt", "f2.txt")),
            ("oldest first", ("g.txt", "u.txt", "h.txt", "h2.txt")),
        ] {
            let first = self.rename(b, old, new)?;
            tap("Escape")?;
            b.settle("marks cleared", |b| Ok(marks(b)?.is_empty()))?;
            tap("F5")?;
            let first_seq = first.as_i64().unwrap_or(i64::MAX);
            b.settle("the F5 refresh held too", |b| {
                Ok(held(b)?
                    .last()
                    .is_some_and(|s| s.as_i64().is_some_and(|s| s > first_seq)))
            })?;
            let second = held(b)?.last().cloned().unwrap_or(Value::Null);
            let released = if order == "newest first" {
                [second, first]
            } else {
                [first, second]
            };
            for seq in &released {
                b.run.control("listing-release", json!({"seq": seq}))?;
                pause(0.5);
                let m = marks(b)?;
                require(
                    m.is_empty(),
                    format!("{order}: release of listing {seq} marked {m:?}"),
                )?;
            }
            settle_listings(b)?;
            let m = marks(b)?;
            require(
                m.is_empty(),
                format!("{order}: marks {m:?} after both releases"),
            )?;
            self.to(b, next)?;
            self.rename_cursor_file(b, next, next_new, new)?;
            b.run.record(
                "refresh-marks-overlap",
                json!({"order": order, "released": released}),
            )?;
        }
        Ok(())
    }

    fn delete(&self, b: &mut Bindings) -> Result<()> {
        self.rename(b, "i.txt", "v.txt")?;
        tap("Escape")?;
        b.settle("marks cleared", |b| Ok(marks(b)?.is_empty()))?;
        settle_listings(b)?;
        let m = marks(b)?;
        require(
            m.is_empty(),
            format!("the refresh marked {m:?} before Delete"),
        )?;
        self.to(b, "j.txt")?;
        tap("Delete")?;
        b.settle("j.txt trashed", |_| Ok(!self.has("j.txt")?))?;
        require(
            self.has("v.txt")?,
            format!("Delete took the renamed file: {:?}", self.on_disk()?),
        )?;
        settle_listings(b)?;
        b.run.record("refresh-marks-delete", json!({"ok": true}))
    }

    fn load(&self, b: &mut Bindings) -> Result<()> {
        // A load replaces every row: a mark the user set on an old row while
        // the new folder's listing is held carries over by path, so it lands
        // on no row of the new folder, whatever index it had.
        let other = b.run.root.join(format!("refresh-marks-{}-load", b.mode));
        fs::create_dir(&other)?;
        for name in ["x.txt", "y.txt", "z.txt"] {
            fs::write(other.join(name), name)?;
        }
        let second = self.on_disk()?[1].clone();
        self.to(b, &second)?;
        tap("Escape")?;
        b.run.control("path", json!({"text": path_text(&other)}))?;
        b.settle("the load's listing held", |b| {
            Ok(!held(b)?.is_empty() && at_model(b, &other)?)
        })?;
        let g0 = marks_gen(b)?;
        let old_name = self.on_disk()?[2].clone();
        let old_row = path_text(&self.folder.join(&old_name));
        // The views' click selection function.
        b.run.control("click", json!({"path": old_row}))?;
        b.settle("an old row marked", |b| {
            Ok(marks(b)? == [old_name.as_str()] && marks_gen(b)? > g0)
        })?;
        let old_mark = marks(b)?;
        settle_listings(b)?;
        let listed = names(&mut b.run)?;
        require(
            listed == ["x.txt", "y.txt", "z.txt"],
            format!("not the new folder: {listed:?}"),
        )?;
        let m = marks(b)?;
        require(
            m.is_empty(),
            format!("a mark on {old_mark:?} landed in the new folder: {m:?}"),
        )?;
        b.run.record(
            "refresh-marks-load",
            json!({"old_mark": old_mark, "ok": true}),
        )
    }

    fn reveal(&self, b: &mut Bindings) -> Result<()> {
        // A reveal (a typed file path) cleared before its listing applies:
        // the cursor goes to the file, the mark does not.
        let target = if self.folder.join("a.txt").exists() {
            self.folder.join("a.txt")
        } else {
            self.folder.join("r.txt")
        };
        b.run.control("path", json!({"text": path_text(&target)}))?;
        b.settle("the reveal's listing held", |b| {
            Ok(!held(b)?.is_empty() && at_model(b, &self.folder)?)
        })?;
        let g0 = marks_gen(b)?;
        self.home(b)?;
        tap("Escape")?;
        b.settle("Escape counted", |b| Ok(marks_gen(b)? > g0))?;
        settle_listings(b)?;
        let m = marks(b)?;
        require(
            m.is_empty(),
            format!("the reveal marked {m:?} after Escape"),
        )?;
        let c = b.cursor()?;
        b.run
            .record("refresh-marks-reveal", json!({"cursor": c, "ok": true}))
    }
}

type RefreshPart = fn(&Refresh, &mut Bindings) -> Result<()>;

fn refresh_marks(start: &str) {
    // A refresh restore leaves marks the user changed after its snapshot.
    // Listings are held before they apply (`listing-hold`), so the user's keys
    // land between a reload's start and its fold every time; the next
    // operation's real target is checked on disk. `DRAKE_REFRESH_MARKS_PARTS`
    // (comma-separated part names) runs a subset, e.g. one part against a
    // build without the fix.
    session("refresh_marks", start, |b| {
        let folder = b.run.root.join(format!("refresh-marks-{}", b.mode));
        fs::create_dir(&folder)?;
        for c in "abcdefghijkl".chars() {
            fs::write(folder.join(format!("{c}.txt")), c.to_string())?;
        }
        // The suite's start mode, whatever an earlier step left: a mode switch
        // persists in the window.
        into_start_mode(b)?;
        let r = Refresh {
            folder,
            shallow: b.mode == SHALLOW,
        };
        let parts: [(&str, RefreshPart); 7] = [
            ("escape", Refresh::escape_twice),
            ("move", Refresh::move_then_release),
            ("empty", Refresh::empty_escape),
            ("overlap", Refresh::overlap),
            ("delete", Refresh::delete),
            ("load", Refresh::load),
            ("reveal", Refresh::reveal),
        ];
        let wanted: Option<Vec<String>> = std::env::var("DRAKE_REFRESH_MARKS_PARTS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| v.split(',').map(str::to_owned).collect());
        b.run.goto(&r.folder)?;
        detail_view(b)?;
        let a = b.run.a.clone();
        for (name, part) in parts {
            if wanted
                .as_ref()
                .is_some_and(|w| !w.iter().any(|n| n == name))
            {
                continue;
            }
            // The reveal starts outside the folder: a typed path into the open
            // folder focuses the file without a load.
            let origin = if name == "reveal" { &a } else { &r.folder };
            if !at_model(b, origin)? {
                b.run.goto(origin)?;
            }
            b.run.control("listing-hold", json!({"on": true}))?;
            let outcome = part(&r, b);
            let unheld = b.run.control("listing-hold", json!({"on": false}));
            outcome?;
            unheld?;
        }
        b.run.goto(&a)
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn refresh_marks_normal() {
    refresh_marks(NORMAL);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn refresh_marks_shallow() {
    refresh_marks(SHALLOW);
}

/// The fixture folder of [`explicit_marks`].
struct Explicit {
    folder: PathBuf,
}

impl Explicit {
    fn on_disk(&self) -> Result<Vec<String>> {
        dir_names(&self.folder)
    }

    fn has(&self, name: &str) -> Result<bool> {
        Ok(self.on_disk()?.iter().any(|n| n == name))
    }

    /// The test hook's view of `name`'s row: `in_view`, `x` and `y`.
    fn in_view(&self, b: &mut Bindings, name: &str) -> Result<Value> {
        b.run.control(
            "row-in-view",
            json!({"path": path_text(&self.folder.join(name))}),
        )
    }

    fn to(b: &mut Bindings, name: &str) -> Result<()> {
        b.focus_file_view()?;
        search_jump(b, name)?;
        b.settle(&format!("cursor on {name}"), |b| b.cursor_on(name))
    }

    fn mark(b: &mut Bindings, names: &[&str]) -> Result<()> {
        for name in names {
            Self::to(b, name)?;
            let before = marks(b)?.len();
            tap("space")?;
            b.settle(&format!("{name} marked"), |b| {
                let m = marks(b)?;
                Ok(m.iter().any(|n| n == name) && m.len() == before + 1)
            })?;
        }
        Ok(())
    }

    fn clear(b: &mut Bindings) -> Result<()> {
        b.focus_file_view()?;
        tap("Escape")?;
        b.settle("marks cleared", |b| Ok(marks(b)?.is_empty()))
    }

    fn rename_to(&self, b: &mut Bindings, new: &str) -> Result<()> {
        b.settle("rename open", |b| Ok(!b.key("renaming")?.is_null()))?;
        pause(0.3); // the stem selection lands on idle
        keys(&[stem(new)])?;
        tap("Return")?;
        b.settle(&format!("{new} on disk"), |_| self.has(new))?;
        settle_listings(b)
    }

    /// Case 1: An off-screen mark with the cursor elsewhere: the status says the
    /// marks are the target and names the cursor; Delete trashes the mark and
    /// says so.
    fn offscreen_delete(&self, b: &mut Bindings) -> Result<()> {
        Self::mark(b, &["f_010.txt"])?;
        Self::to(b, "f_290.txt")?;
        require(
            !truthy(&self.in_view(b, "f_010.txt")?["in_view"]),
            "f_010 should be off-screen for this case",
        )?;
        // After any transient message (e.g. "Config reloaded").
        b.settle_for(
            "status: marks are the target, cursor outside",
            Duration::from_secs(15),
            |b| {
                Ok(status(b)?
                    == "1 marked · file operations target marks · cursor outside marks: f_290.txt")
            },
        )?;
        tap("Delete")?;
        b.settle("Delete says it acts on the mark", |b| {
            Ok(status(b)? == "Moving 1 marked item to the trash")
        })?;
        b.settle("f_010 trashed", |_| Ok(!self.has("f_010.txt")?))?;
        require(
            self.has("f_290.txt")?,
            format!("Delete took the cursor's file: {:?}", self.on_disk()?),
        )?;
        settle_listings(b)?;
        b.run
            .record("explicit-marks-offscreen-delete", json!({"ok": true}))
    }

    /// Case 2: F2 renames the file under the cursor, whatever is marked; the marks
    /// stay. On a marked file the mark follows its new name.
    fn several(&self, b: &mut Bindings) -> Result<()> {
        Self::mark(b, &["f_020.txt", "f_030.txt"])?;
        Self::to(b, "f_280.txt")?;
        tap("F2")?;
        self.rename_to(b, "x280.txt")?;
        require(
            !self.has("f_280.txt")? && self.has("f_020.txt")? && self.has("f_030.txt")?,
            format!("wrong rename target: {:?}", self.on_disk()?),
        )?;
        b.settle("both marks kept", |b| {
            Ok(marks(b)? == ["f_020.txt", "f_030.txt"] && b.cursor_on("x280.txt")?)
        })?;
        Self::to(b, "f_030.txt")?;
        tap("F2")?;
        self.rename_to(b, "x30.txt")?;
        b.settle("the renamed mark follows its new name", |b| {
            Ok(marks(b)? == ["f_020.txt", "x30.txt"])
        })?;
        Self::clear(b)?;
        b.run.record("explicit-marks-several", json!({"ok": true}))
    }

    /// Case 3: One mark off-screen, cursor elsewhere: F2 still renames the cursor's
    /// file, its row in view when the editor opens; the mark stays.
    fn offscreen_mark_rename(&self, b: &mut Bindings) -> Result<()> {
        Self::mark(b, &["f_040.txt"])?;
        Self::to(b, "f_270.txt")?;
        require(
            !truthy(&self.in_view(b, "f_040.txt")?["in_view"]),
            "f_040 should be off-screen for this case",
        )?;
        tap("F2")?;
        b.settle("rename open", |b| Ok(!b.key("renaming")?.is_null()))?;
        require(
            truthy(&self.in_view(b, "f_270.txt")?["in_view"]),
            "F2 opened the rename on an off-screen row",
        )?;
        pause(0.3);
        keys(&["y270"])?;
        tap("Return")?;
        b.settle("y270 on disk", |_| {
            Ok(self.has("y270.txt")? && !self.has("f_270.txt")?)
        })?;
        settle_listings(b)?;
        require(
            self.has("f_040.txt")?,
            format!("wrong rename target: {:?}", self.on_disk()?),
        )?;
        b.settle("the off-screen mark stays", |b| {
            Ok(marks(b)? == ["f_040.txt"])
        })?;
        Self::clear(b)?;
        b.run
            .record("explicit-marks-offscreen-mark-rename", json!({"ok": true}))
    }

    /// Case 4: A rename with nothing marked marks nothing; the next Delete, after a
    /// search, trashes the cursor's file.
    fn unmarked_rename(&self, b: &mut Bindings) -> Result<()> {
        Self::to(b, "f_050.txt")?;
        tap("F2")?;
        self.rename_to(b, "z50.txt")?;
        let m = marks(b)?;
        require(m.is_empty(), format!("the rename marked {m:?}"))?;
        Self::to(b, "f_260.txt")?;
        tap("Delete")?;
        b.settle("f_260 trashed", |_| Ok(!self.has("f_260.txt")?))?;
        require(
            self.has("z50.txt")?,
            format!("Delete took the renamed file: {:?}", self.on_disk()?),
        )?;
        settle_listings(b)?;
        b.run
            .record("explicit-marks-unmarked-rename", json!({"ok": true}))
    }

    /// Case 5: A held rename of a marked file: the other mark stays and the renamed
    /// one carries over; unmarked while held, it stays unmarked.
    fn held_rename(&self, b: &mut Bindings) -> Result<()> {
        for unmark in [false, true] {
            let (a, other, new) = if unmark {
                ("f_080.txt", "f_090.txt", "w80.txt")
            } else {
                ("f_100.txt", "f_110.txt", "v100.txt")
            };
            Self::mark(b, &[a, other])?;
            Self::to(b, a)?;
            b.run.control("listing-hold", json!({"on": true}))?;
            let outcome = (|| -> Result<()> {
                tap("F2")?;
                b.settle("rename open", |b| Ok(!b.key("renaming")?.is_null()))?;
                pause(0.3);
                keys(&[stem(new)])?;
                tap("Return")?;
                b.settle(&format!("{new} on disk"), |_| self.has(new))?;
                b.settle("the rename's refresh held", |b| Ok(!held(b)?.is_empty()))?;
                if unmark {
                    b.focus_file_view()?;
                    tap("space")?; // the cursor is on the renamed file
                    b.settle("renamed file unmarked", |b| Ok(marks(b)? == [other]))?;
                }
                settle_listings(b)
            })();
            let unheld = b.run.control("listing-hold", json!({"on": false}));
            outcome?;
            unheld?;
            let mut expected = vec![other.to_owned()];
            if !unmark {
                expected.push(new.to_owned());
                expected.sort();
            }
            let m = marks(b)?;
            require(
                m == expected,
                format!("after the held rename (unmark={unmark}): {m:?}, expected {expected:?}"),
            )?;
            Self::clear(b)?;
        }
        b.run
            .record("explicit-marks-held-rename", json!({"ok": true}))
    }

    /// Case 6: Reveal with an existing mark: in this folder the cursor goes to the
    /// file and the mark stays; from another folder there is no mark.
    fn reveal(&self, b: &mut Bindings) -> Result<()> {
        Self::mark(b, &["f_120.txt"])?;
        b.run.control(
            "path",
            json!({"text": path_text(&self.folder.join("f_200.txt"))}),
        )?;
        b.settle("revealed in place", |b| b.cursor_on("f_200.txt"))?;
        let m = marks(b)?;
        require(
            m == ["f_120.txt"],
            format!("the reveal changed the marks: {m:?}"),
        )?;
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.control(
            "path",
            json!({"text": path_text(&self.folder.join("f_210.txt"))}),
        )?;
        b.settle("revealed from another folder", |b| {
            Ok(at_model(b, &self.folder)?
                && truthy(&b.run.last["model_loaded"])
                && b.cursor_on("f_210.txt")?)
        })?;
        let m = marks(b)?;
        require(m.is_empty(), format!("the reveal marked {m:?}"))?;
        b.run.record("explicit-marks-reveal", json!({"ok": true}))
    }

    /// Case 7: New folder and paste with an existing mark: the mark stays, nothing
    /// new is marked; the cursor goes to the new folder.
    fn new_paste(&self, b: &mut Bindings) -> Result<()> {
        let added = |before: &BTreeSet<String>| -> Result<Option<String>> {
            let now: BTreeSet<String> = self.on_disk()?.into_iter().collect();
            let new: Vec<&String> = now.difference(before).collect();
            Ok((new.len() == 1).then(|| new[0].clone()))
        };
        Self::mark(b, &["f_130.txt"])?;
        let before: BTreeSet<String> = self.on_disk()?.into_iter().collect();
        menu_to_current_folder(b, "menu open")?;
        new_folder_from_menu()?;
        let created = b.settle_value("a folder created", |_| added(&before))?;
        b.settle("its name editor open", |b| {
            Ok(!b.key("renaming")?.is_null())
        })?;
        tap("Escape")?;
        settle_listings(b)?;
        b.settle("cursor on the new folder, the mark kept", |b| {
            Ok(b.cursor_on(&created)? && marks(b)? == ["f_130.txt"])
        })?;
        Self::clear(b)?;
        Self::to(b, "f_140.txt")?;
        chord(&["ctrl"], "c")?;
        pause(0.3);
        Self::mark(b, &["f_150.txt"])?;
        let before: BTreeSet<String> = self.on_disk()?.into_iter().collect();
        chord(&["ctrl"], "v")?;
        let pasted = b.settle_value_for("pasted", Duration::from_secs(10), |_| added(&before))?;
        settle_listings(b)?;
        // A file paste does not move the cursor (a byte paste does, through the
        // same intent as a rename); either way it adds no mark.
        b.settle("the mark kept, the pasted file unmarked", |b| {
            Ok(marks(b)? == ["f_150.txt"])
        })?;
        Self::clear(b)?;
        b.run.record(
            "explicit-marks-new-paste",
            json!({"created": created, "pasted": pasted, "ok": true}),
        )
    }

    /// Case 8: Open: a keyboard menu opens the cursor's row, like Enter; a pointer
    /// menu on a marked row opens that row, not the first mark.
    fn open(&self, b: &mut Bindings) -> Result<()> {
        Self::mark(b, &["f_160.txt"])?;
        Self::to(b, "d_b")?;
        park_pointer()?;
        tap("Menu")?;
        b.settle("menu open", |b| Ok(b.key("scope")? == "menu"))?;
        pause(0.3);
        tap("Return")?; // Open, the first row
        let d_b = self.folder.join("d_b");
        b.settle("keyboard Open entered the cursor's folder", |b| {
            at_model(b, &d_b)
        })?;
        b.run.goto(&self.folder)?;
        Self::mark(b, &["d_a", "d_c"])?;
        let row = self.in_view(b, "d_c")?;
        require(truthy(&row["in_view"]), "d_c should be in view")?;
        b.run
            .control("context-click", json!({"x": row["x"], "y": row["y"]}))?;
        b.settle("pointer menu open", |b| Ok(b.key("scope")? == "menu"))?;
        pause(0.3);
        tap("Return")?;
        let d_c = self.folder.join("d_c");
        b.settle("pointer Open entered the clicked folder", |b| {
            at_model(b, &d_c)
        })?;
        b.run.record("explicit-marks-open", json!({"ok": true}))
    }
}

fn explicit_marks(start: &str) {
    // In normal, a rename, new item, paste or reveal moves the cursor and keeps
    // the explicit marks; file operations act on the marks and say so; F2
    // renames the cursor's file with its row in view; Open acts on the menu's
    // row. In shallow, a rename marks its target. Each operation's real target
    // is checked on disk.
    session("explicit_marks", start, |b| {
        let folder = b.run.root.join(format!("explicit-marks-{}", b.mode));
        fs::create_dir(&folder)?;
        for i in 0..300 {
            fs::write(folder.join(format!("f_{i:03}.txt")), i.to_string())?;
        }
        for name in ["d_a", "d_b", "d_c"] {
            fs::create_dir(folder.join(name))?;
        }
        into_start_mode(b)?;
        let e = Explicit { folder };
        b.run.goto(&e.folder)?;
        detail_view(b)?;
        let a = b.run.a.clone();

        if b.mode == SHALLOW {
            // A rename marks its target as the cursor's file.
            b.focus_file_view()?;
            keys(&["f_005.txt"])?;
            b.settle("cursor on f_005.txt", |b| b.cursor_on("f_005.txt"))?;
            tap("F2")?;
            e.rename_to(b, "s5.txt")?;
            b.settle("shallow: the renamed file is marked", |b| {
                Ok(marks(b)? == ["s5.txt"] && b.cursor_on("s5.txt")?)
            })?;
            b.run
                .record("explicit-marks-shallow", json!({"ok": true}))?;
            return b.run.goto(&a);
        }

        e.offscreen_delete(b)?;
        e.several(b)?;
        e.offscreen_mark_rename(b)?;
        e.unmarked_rename(b)?;
        e.held_rename(b)?;
        e.reveal(b)?;
        e.new_paste(b)?;
        e.open(b)?;
        b.run.goto(&a)
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn explicit_marks_normal() {
    explicit_marks(NORMAL);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn explicit_marks_shallow() {
    explicit_marks(SHALLOW);
}

/// F2 on `photo.jpg` in a case-insensitive folder (a hangfs `--casefold`
/// mount), type `Photo`, Return: the field passes the other case of the name
/// on, although that name already finds the entry, and the entry is renamed
/// `Photo.jpg`. Ctrl+Z gives it back its old name.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn case_only_rename_in_a_case_insensitive_folder() {
    // The rename can take longer than the default job-row grace in a
    // test-hooks build on hangfs; Ctrl+Z waits for an operation within it.
    let grace = |run: &mut harness::Run| -> harness::Result<()> {
        let dir = run.root.join("config/drake");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("drake.toml"), "[jobs_bar]\njob_grace_ms = 5000\n")?;
        Ok(())
    };
    bindings_support::session_prepared("case_only_rename", NORMAL, grace, |b| {
        let binaries = harness::binaries!()?;
        let fsroot = b.run.root.join("casefold");
        fs::create_dir(&fsroot)?;
        let mut mount = harness::Hangfs::with_options(&fsroot, &binaries, None, true)?;
        let folder = mount.mount.clone();
        let outcome = (|| {
            fs::write(folder.join("photo.jpg"), b"photo")?;
            require(
                fs::symlink_metadata(folder.join("PHOTO.JPG")).is_ok(),
                "the mount folds case",
            )?;
            b.run.goto(&folder)?;
            detail_view(b)?;
            b.focus_file_view()?;
            b.settle("cursor on photo.jpg", |b| b.cursor_on("photo.jpg"))?;
            tap("F2")?;
            b.settle("rename open on photo.jpg", |b| {
                Ok(!b.key("renaming")?.is_null())
            })?;
            pause(0.3); // the stem selection lands on idle
            keys(&["Photo"])?;
            tap("Return")?;
            b.settle("the entry is Photo.jpg on disk", |_| {
                Ok(dir_names(&folder)? == ["Photo.jpg"])
            })?;
            b.settle("the view lists Photo.jpg", |b| {
                Ok(names(&mut b.run)? == ["Photo.jpg"])
            })?;
            chord(&["ctrl"], "z")?;
            b.settle("undo gives back photo.jpg", |_| {
                Ok(dir_names(&folder)? == ["photo.jpg"])
            })?;
            let a = b.run.a.clone();
            b.run.goto(&a)
        })();
        let stopped = mount.stop();
        outcome.and(stopped)
    });
}

/// A block link that fills the rendered page, so a click into the preview's
/// upper middle lands on it whatever the theme's margins.
fn block_link(href: &str) -> String {
    format!("<a href=\"{href}\" style=\"display:block;min-height:3000px\">{href}</a>\n")
}

/// The rendered preview of `name` (cursor on it, preview shown): a real
/// click into the upper middle of the web view, in a window of the size the
/// screenshot steps use.
fn click_rendered_link(b: &mut Bindings, name: &str) -> Result<()> {
    b.run.set_window_size(1600, 680)?;
    search_jump(b, name)?;
    b.settle(&format!("cursor on {name}"), |b| b.cursor_on(name))?;
    if !truthy(&b.key("preview_visible")?) {
        tap("F3")?;
        b.settle("preview shown", |b| Ok(truthy(&b.key("preview_visible")?)))?;
    }
    let web_first = b.settle_value(&format!("{name} rendered"), |b| {
        let keys = b.state()?;
        Ok(
            (name_of(&keys["preview_path"]) == name && !keys["preview_web"].is_null())
                .then(|| keys["preview_web"].clone()),
        )
    })?;
    pause(1.0); // WebKit lays the page out after the load starts
                // The page's place as it is now: the window and the preview may have
                // been laid out again since it was first rendered.
    let web = b.state()?["preview_web"].clone();
    let web = if web.is_null() { web_first } else { web };
    let coordinate = |v: &Value| v.as_f64().unwrap_or(0.0);
    let x = coordinate(&web["x"]) + coordinate(&web["width"]) / 2.0;
    let y = coordinate(&web["y"]) + 60.0_f64.min(coordinate(&web["height"]) / 2.0);
    let _pointer = bindings_support::HeldPointer::hold()?;
    bindings_support::click_window(&mut b.run, x, y)
}

/// A click on a link to a local file in the rendered Markdown preview goes
/// through Drake's navigation: a file is revealed in its folder (cursor on
/// it, the preview showing it), a folder is entered. A link to an anchor of
/// the same document stays in the preview and moves nothing.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn preview_links_route_through_navigation() {
    session("preview_links", NORMAL, |b| {
        if !preview_rich(b, "preview_links")? {
            return Ok(());
        }
        let folder = b.run.root.join("preview-links");
        let sub = folder.join("sub");
        fs::create_dir_all(&sub)?;
        fs::write(sub.join("inner.txt"), "inner")?;
        fs::write(folder.join("other.md"), "# Other\n")?;
        fs::write(folder.join("to-file.md"), block_link("other.md"))?;
        fs::write(folder.join("to-folder.md"), block_link("sub/"))?;
        fs::write(
            folder.join("to-anchor.md"),
            format!("{}<p id=\"below\">below</p>\n", block_link("#below")),
        )?;
        b.run.goto(&folder)?;
        detail_view(b)?;
        b.focus_file_view()?;

        click_rendered_link(b, "to-file.md")?;
        b.settle("the linked file is revealed and previewed", |b| {
            Ok(at_model(b, &folder)?
                && b.cursor_on("other.md")?
                && name_of(&b.key("preview_path")?) == "other.md")
        })?;

        b.focus_file_view()?;
        click_rendered_link(b, "to-anchor.md")?;
        pause(1.5); // a navigation would have started by now
        b.focus_file_view()?;
        require(
            at_model(b, &folder)? && b.cursor_on("to-anchor.md")?,
            "an anchor link in the same document moved the file view",
        )?;
        require(
            name_of(&b.key("preview_path")?) == "to-anchor.md",
            "an anchor link in the same document changed the previewed file",
        )?;

        b.focus_file_view()?;
        click_rendered_link(b, "to-folder.md")?;
        b.settle("the linked folder is entered", |b| at_model(b, &sub))?;
        let a = b.run.a.clone();
        b.run.goto(&a)
    });
}

/// From the rendered Markdown preview, one click on the line-number button
/// shows the text view with line numbers; a second click in the text view
/// turns them off and keeps the text view.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn preview_line_numbers_from_the_rendered_view() {
    session("preview_line_numbers", NORMAL, |b| {
        if !preview_rich(b, "preview_line_numbers")? {
            return Ok(());
        }
        let folder = b.run.root.join("preview-lines");
        fs::create_dir(&folder)?;
        fs::write(folder.join("notes.md"), "# Notes\n\nSome text.\n")?;
        b.run.goto(&folder)?;
        detail_view(b)?;
        b.focus_file_view()?;
        search_jump(b, "notes.md")?;
        if !truthy(&b.key("preview_visible")?) {
            tap("F3")?;
        }
        let toggles = |b: &mut Bindings| -> Result<(String, bool)> {
            let t = b.key("preview_toggles")?;
            Ok((
                t["mode"].as_str().unwrap_or_default().to_owned(),
                truthy(&t["line_numbers"]),
            ))
        };
        b.settle("notes.md rendered without line numbers", |b| {
            Ok(name_of(&b.key("preview_path")?) == "notes.md"
                && toggles(b)? == ("reader".to_owned(), false))
        })?;
        let click = |b: &mut Bindings| -> Result<()> {
            let reply = b.run.control("click-label", json!({"label": "#"}))?;
            require(reply["ok"] == true, format!("line-number button: {reply}"))
        };
        click(b)?;
        b.settle("one click: text view with line numbers", |b| {
            Ok(toggles(b)? == ("text".to_owned(), true))
        })?;
        click(b)?;
        b.settle("a second click: text view without line numbers", |b| {
            Ok(toggles(b)? == ("text".to_owned(), false))
        })?;
        let a = b.run.a.clone();
        b.run.goto(&a)
    });
}

/// Puts a stand-in `xdg-open` first on the processes' `PATH`: it appends
/// `<cwd>|<arguments>` to `fake-opener/terminal-cwd.log` and exits.
fn fake_opener(run: &mut harness::Run) -> Result<()> {
    let dir = run.root.join("fake-opener");
    fs::create_dir_all(&dir)?;
    let opener = dir.join("xdg-open");
    fs::copy(env!("CARGO_BIN_EXE_bindings_terminal"), &opener)?;
    fs::set_permissions(&opener, fs::Permissions::from_mode(0o755))?;
    let inherited = run
        .env
        .get(std::ffi::OsStr::new("PATH"))
        .cloned()
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let mut path = dir.into_os_string();
    path.push(":");
    path.push(inherited);
    run.set_env("PATH", Some(&path));
    Ok(())
}

/// What the stand-in `xdg-open` was started with, one line per start.
fn opened(b: &Bindings) -> Result<Vec<String>> {
    match fs::read_to_string(b.run.root.join("fake-opener/terminal-cwd.log")) {
        Ok(log) => Ok(log
            .lines()
            .map(|l| l.split_once('|').map_or(l, |(_, args)| args).to_owned())
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

const EXTERNAL: &str = "https://example.invalid/page";

/// A folder with `external.md`, one block link to [`EXTERNAL`], shown.
fn external_link_fixture(b: &mut Bindings) -> Result<()> {
    let folder = b.run.root.join("preview-external");
    fs::create_dir(&folder)?;
    fs::write(folder.join("external.md"), block_link(EXTERNAL))?;
    b.run.goto(&folder)?;
    detail_view(b)?;
    b.focus_file_view()
}

/// By default a click on a link to anything but a local file is refused:
/// nothing is opened, the preview keeps its document, and the status bar
/// names the setting that allows it.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn preview_external_links_are_refused_by_default() {
    bindings_support::session_prepared("preview_external_off", NORMAL, fake_opener, |b| {
        if !preview_rich(b, "preview_external_off")? {
            return Ok(());
        }
        external_link_fixture(b)?;
        click_rendered_link(b, "external.md")?;
        b.settle("the status bar names the setting", |b| {
            Ok(b.key("status_text")?
                .as_str()
                .is_some_and(|t| t.contains("external_links")))
        })?;
        pause(1.0); // a launch would have happened by now
        require(opened(b)?.is_empty(), format!("opened: {:?}", opened(b)?))?;
        require(
            name_of(&b.key("preview_path")?) == "external.md",
            "the refused link changed the previewed file",
        )?;
        let a = b.run.a.clone();
        b.run.goto(&a)
    });
}

/// With `[preview] external_links = true` the same click hands the link to
/// the system handler (`xdg-open <uri>`), once.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn preview_external_links_open_when_opted_in() {
    bindings_support::session_prepared("preview_external_on", NORMAL, fake_opener, |b| {
        if !preview_rich(b, "preview_external_on")? {
            return Ok(());
        }
        b.write_config("[preview]\nexternal_links = true\n")?;
        b.settle("the opt-in is loaded", |b| {
            Ok(truthy(&b.run.inspect()?["config"]["external_links"]))
        })?;
        external_link_fixture(b)?;
        click_rendered_link(b, "external.md")?;
        b.settle("xdg-open got the link", |b| Ok(opened(b)? == [EXTERNAL]))?;
        require(
            name_of(&b.key("preview_path")?) == "external.md",
            "the opened link changed the previewed file",
        )?;
        let a = b.run.a.clone();
        b.run.goto(&a)
    });
}

/// From the rendered Markdown preview of a changed file in a git repository,
/// one click on the diff button shows the text view with the diff; a second
/// click in the text view turns the diff off and keeps the text view.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn preview_diff_from_the_rendered_view() {
    session("preview_diff", NORMAL, |b| {
        if !preview_rich(b, "preview_diff")? {
            return Ok(());
        }
        let reason = if !truthy(&b.run.inspect()?["git"]) {
            Some("built without git")
        } else if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            Some("no git on PATH")
        } else {
            None
        };
        if let Some(reason) = reason {
            println!("SKIP: preview_diff ({reason})");
            b.run
                .record("skip", json!({"what": "preview_diff", "reason": reason}))?;
            b.skipped.push("preview_diff".to_owned());
            return Ok(());
        }
        let folder = b.run.root.join("preview-diff");
        fs::create_dir(&folder)?;
        let git = |args: &[&str]| -> Result<()> {
            let status = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "init.defaultBranch=main",
                ])
                .args(args)
                .current_dir(&folder)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()?;
            require(status.success(), format!("git {args:?}: {status}"))
        };
        fs::write(folder.join("notes.md"), "# Notes\n\nSome text.\n")?;
        git(&["init", "-q"])?;
        git(&["add", "notes.md"])?;
        git(&["commit", "-q", "-m", "notes"])?;
        fs::write(folder.join("notes.md"), "# Notes\n\nSome changed text.\n")?;
        b.run.goto(&folder)?;
        detail_view(b)?;
        b.focus_file_view()?;
        search_jump(b, "notes.md")?;
        if !truthy(&b.key("preview_visible")?) {
            tap("F3")?;
        }
        let toggles = |b: &mut Bindings| -> Result<(String, bool, bool)> {
            let t = b.key("preview_toggles")?;
            Ok((
                t["mode"].as_str().unwrap_or_default().to_owned(),
                truthy(&t["diff_offered"]),
                truthy(&t["diff"]),
            ))
        };
        b.settle("notes.md rendered with the diff offered and off", |b| {
            Ok(name_of(&b.key("preview_path")?) == "notes.md"
                && toggles(b)? == ("reader".to_owned(), true, false))
        })?;
        let click = |b: &mut Bindings| -> Result<()> {
            let reply = b.run.control("click-label", json!({"label": "±"}))?;
            require(reply["ok"] == true, format!("diff button: {reply}"))
        };
        click(b)?;
        b.settle("one click: text view with the diff", |b| {
            Ok(toggles(b)? == ("text".to_owned(), true, true))
        })?;
        click(b)?;
        b.settle("a second click: text view without the diff", |b| {
            Ok(toggles(b)? == ("text".to_owned(), true, false))
        })?;
        let a = b.run.a.clone();
        b.run.goto(&a)
    });
}
