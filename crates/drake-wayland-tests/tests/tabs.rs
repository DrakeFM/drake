//! Tabs in one pane with real keys and clicks: opening, switching, closing,
//! reopening, the strip as a focus stop, both modes' default keys, and late
//! results that belong to a tab other than the shown one, and the cursor and
//! marks set over the window socket. Run them with
//! `cargo xtask test-wayland tabs`. Evidence is kept at the printed path.

mod bindings_support;

use bindings_support::{chord, name_of, pause, search_jump, selected, session, tap, Bindings};
use harness::{json, require, truthy, Result};
use serde_json::Value;

fn tabs(b: &mut Bindings) -> Result<Value> {
    Ok(b.run.inspect()?["tabs"].clone())
}

fn count(b: &mut Bindings) -> Result<usize> {
    Ok(tabs(b)?["tabs"].as_array().map_or(0, Vec::len))
}

fn active(b: &mut Bindings) -> Result<i64> {
    Ok(tabs(b)?["active"].as_i64().unwrap_or(-1))
}

fn tab_path(b: &mut Bindings, index: usize) -> Result<Value> {
    Ok(tabs(b)?["tabs"][index]["path"].clone())
}

fn text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Opening, switching (wrapping), going to a tab by number, closing by the
/// neighbour rule and reopening at the old position, with Shallow's keys.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_open_switch_close_reopen_shallow() {
    session("tabs_shallow", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        require(count(b)? == 1, "one tab at start")?;
        require(!truthy(&tabs(b)?["strip_shown"]), "no strip with one tab")?;

        chord(&["ctrl"], "t")?;
        b.settle("Ctrl+T opens a second tab", |b| Ok(count(b)? == 2))?;
        b.settle("the new tab is active", |b| Ok(active(b)? == 1))?;
        require(
            truthy(&tabs(b)?["strip_shown"]),
            "the strip shows from the second tab",
        )?;
        b.settle("the new tab lists the active tab's folder", |b| {
            Ok(tab_path(b, 1)? == text(&a).as_str())
        })?;
        let other = b.run.b.clone();
        b.run.goto(&other)?;
        require(
            tab_path(b, 0)? == text(&a).as_str(),
            "navigating the second tab leaves the first",
        )?;

        chord(&["ctrl"], "Tab")?;
        b.settle("Ctrl+Tab goes to the next tab, wrapping", |b| {
            Ok(active(b)? == 0)
        })?;
        b.settle("the header shows the shown tab's folder", |b| {
            Ok(b.run.inspect()?["snapshot"]["cwd"] == text(&a).as_str())
        })?;
        chord(&["ctrl", "shift"], "Tab")?;
        b.settle(
            "Ctrl+Shift+Tab goes back, wrapping",
            |b| Ok(active(b)? == 1),
        )?;
        chord(&["alt"], "1")?;
        b.settle("Alt+1 goes to the first tab", |b| Ok(active(b)? == 0))?;
        chord(&["alt"], "9")?;
        b.settle("Alt+9 goes to the last tab", |b| Ok(active(b)? == 1))?;
        chord(&["alt"], "5")?;
        pause(0.3);
        require(active(b)? == 1, "Alt+5 with two tabs does nothing")?;
        require(
            b.acted("region.next")? == 0,
            "Ctrl+Tab no longer cycles regions",
        )?;

        chord(&["ctrl"], "t")?;
        b.settle("a third tab", |b| Ok(count(b)? == 3 && active(b)? == 2))?;
        chord(&["alt"], "2")?;
        b.settle("the middle tab", |b| Ok(active(b)? == 1))?;
        let closed_id = tabs(b)?["tabs"][1]["id"].clone();
        chord(&["ctrl"], "w")?;
        b.settle("Ctrl+W closes the active tab", |b| Ok(count(b)? == 2))?;
        require(
            active(b)? == 1,
            "the tab to the right of a closed active tab is shown",
        )?;
        require(tabs(b)?["closed"] == 1, "the closed tab is on the stack")?;

        chord(&["ctrl", "shift"], "t")?;
        b.settle("Ctrl+Shift+T reopens it", |b| Ok(count(b)? == 3))?;
        let t = tabs(b)?;
        require(
            t["tabs"][1]["id"] == closed_id && t["active"] == 1,
            format!("reopened at its old place, active: {t}"),
        )?;
        b.settle("the reopened tab lists its folder again", |b| {
            Ok(tab_path(b, 1)? == text(&other).as_str())
        })?;

        chord(&["ctrl"], "w")?;
        chord(&["ctrl"], "w")?;
        b.settle("back to one tab", |b| Ok(count(b)? == 1))?;
        require(
            !truthy(&tabs(b)?["strip_shown"]),
            "the strip goes away with the second tab",
        )?;
        let t = tabs(b)?;
        b.run.record("tabs-shallow", json!({"tabs": t}))
    });
}

/// Deep Drake: the Alt arrows switch tabs and enter the strip, the strip's
/// own keys move and leave, `BackSpace` and its Ctrl variants navigate.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_deep_drake_keys_and_strip() {
    session("tabs_deep", "normal", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        b.settle("a second tab", |b| Ok(count(b)? == 2 && active(b)? == 1))?;
        chord(&["alt"], "Left")?;
        b.settle("Alt+Left: previous tab", |b| Ok(active(b)? == 0))?;
        chord(&["alt"], "Right")?;
        b.settle("Alt+Right: next tab", |b| Ok(active(b)? == 1))?;
        require(
            b.key("scope")? == "file-view",
            "switching keeps focus in the file list",
        )?;

        chord(&["alt"], "Up")?;
        b.settle("Alt+Up enters the strip", |b| {
            Ok(truthy(&tabs(b)?["strip_focused"]))
        })?;
        require(b.key("scope")? == "tab-strip", "the strip has its scope")?;
        tap("Left")?;
        b.settle("Left in the strip moves to the previous tab", |b| {
            Ok(active(b)? == 0)
        })?;
        require(
            truthy(&tabs(b)?["strip_focused"]),
            "focus stays on the strip while switching",
        )?;
        chord(&["ctrl"], "c")?;
        pause(0.3);
        require(b.acted("copy")? == 0, "Ctrl+C in the strip does nothing")?;
        tap("Escape")?;
        b.settle("Escape returns to the file list", |b| {
            Ok(b.key("scope")? == "file-view")
        })?;

        let sub = a
            .parent()
            .map_or_else(std::path::PathBuf::new, std::path::Path::to_path_buf);
        tap("BackSpace")?;
        pause(0.5);
        chord(&["ctrl", "shift"], "BackSpace")?;
        b.settle("Ctrl+Shift+BackSpace goes to the parent folder", |b| {
            Ok(b.run.inspect()?["model_path"] == text(&sub).as_str())
        })?;
        tap("BackSpace")?;
        b.settle("BackSpace goes back", |b| {
            Ok(b.run.inspect()?["model_path"] == text(&a).as_str())
        })?;
        chord(&["ctrl"], "BackSpace")?;
        b.settle("Ctrl+BackSpace goes forward", |b| {
            Ok(b.run.inspect()?["model_path"] == text(&sub).as_str())
        })?;
        let t = tabs(b)?;
        b.run.record("tabs-deep", json!({"tabs": t}))
    });
}

/// A navigation that completes after its tab was switched away lands in that
/// tab: the shown tab, the header and the core's snapshot stay where they are.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_late_navigation_lands_in_its_own_tab() {
    session("tabs_late_navigation", "normal", |b| {
        let a = b.run.a.clone();
        let other = b.run.b.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        b.settle("a second tab", |b| Ok(count(b)? == 2 && active(b)? == 1))?;
        b.settle("the second tab listed", |b| {
            Ok(tab_path(b, 1)? == text(&a).as_str())
        })?;
        b.run.arm("navigation")?;
        b.run.control("path", json!({"text": text(&other)}))?;
        b.run.reached()?;
        b.focus_file_view()?;
        chord(&["alt"], "1")?;
        b.settle("the first tab shown while the navigation is held", |b| {
            Ok(active(b)? == 0)
        })?;
        b.run.control("release", Value::Null)?;
        b.settle("the held navigation lands in the second tab", |b| {
            Ok(tab_path(b, 1)? == text(&other).as_str())
        })?;
        pause(0.5);
        let state = b.run.inspect()?.clone();
        b.run.record(
            "late-navigation",
            json!({"tabs": state["tabs"], "snapshot": state["snapshot"]}),
        )?;
        require(
            state["tabs"]["active"] == 0 && state["tabs"]["tabs"][0]["path"] == text(&a).as_str(),
            format!("the shown tab moved: {}", state["tabs"]),
        )?;
        require(
            state["snapshot"]["cwd"] == text(&a).as_str()
                && state["model_path"] == text(&a).as_str(),
            format!("the window follows a background tab: {}", state["snapshot"]),
        )?;
        let title = state["title"].as_str().unwrap_or_default().to_owned();
        require(
            title.contains(&text(&a)) && !title.contains(&text(&other)),
            format!("the title names a background tab's folder: {title}"),
        )
    });
}

/// Ctrl+T acts on the focused pane from every region but a popup or a text
/// field: from the header it opens the pane's folder, from a sidebar folder
/// place that folder.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_new_from_other_regions() {
    session("tabs_new_regions", "normal", |b| {
        let a = b.run.a.clone();
        let other = b.run.b.clone();
        b.run.goto(&other)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "Up")?;
        b.settle("focus in the header", |b| {
            Ok(b.key("focus_region")? == "header" && b.key("scope")? == "header")
        })?;
        chord(&["ctrl"], "t")?;
        b.settle("Ctrl+T on a header button opens the pane's folder", |b| {
            Ok(count(b)? == 2 && tab_path(b, 1)? == text(&other).as_str())
        })?;
        b.focus_file_view()?;
        chord(&["ctrl"], "Left")?;
        b.settle("focus on a sidebar place", |b| {
            Ok(b.key("focus_region")? == "sidebar" && !b.key("sidebar_row")?.is_null())
        })?;
        chord(&["ctrl"], "t")?;
        b.settle("Ctrl+T on the first place opens that folder", |b| {
            Ok(count(b)? == 3 && tab_path(b, 2)? == text(&a).as_str())
        })?;
        let t = tabs(b)?;
        b.run.record("tabs-new-regions", json!({"tabs": t}))
    });
}

/// Tabs share the strip equally up to 180 px; with many tabs in a narrow
/// window they shrink equally and only the active tab keeps its close button.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_share_the_strip_and_narrow_tabs_drop_their_close_button() {
    session("tabs_widths", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        for n in 2..=3 {
            chord(&["ctrl"], "t")?;
            b.settle("one more tab", |b| Ok(count(b)? == n))?;
        }
        pause(0.5);
        let widths = |b: &mut Bindings| -> Result<Vec<f64>> {
            Ok(tabs(b)?["tabs"].as_array().map_or_else(Vec::new, |t| {
                t.iter().filter_map(|t| t["width"].as_f64()).collect()
            }))
        };
        let first = tabs(b)?;
        b.run.record("tabs-wide", json!({"tabs": first}))?;
        let t = tabs(b)?;
        let (page, window) = (
            t["page_height"].as_i64().unwrap_or(0),
            t["window_height"].as_i64().unwrap_or(0),
        );
        require(
            page > window / 2,
            format!("the file list fills the pane: page {page} px of a {window} px window"),
        )?;
        b.settle("three tabs at the cap", |b| {
            let w = widths(b)?;
            Ok(w.len() == 3 && w.iter().all(|w| (170.0..=180.5).contains(w)))
        })?;
        b.run.set_window_size(680, 600)?;
        for n in 4..=9 {
            chord(&["ctrl"], "t")?;
            b.settle("one more tab", |b| Ok(count(b)? == n))?;
        }
        // The background tabs share the strip equally; the active tab keeps
        // its close button and is that much wider.
        b.settle("nine narrow tabs, the background ones equal", |b| {
            let w = widths(b)?;
            let active = usize::try_from(tabs(b)?["active"].as_u64().unwrap_or(0)).unwrap_or(0);
            let others: Vec<f64> = w
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != active)
                .map(|(_, w)| *w)
                .collect();
            let min = others.iter().copied().fold(f64::INFINITY, f64::min);
            let max = others.iter().copied().fold(0.0, f64::max);
            Ok(w.len() == 9
                && max - min <= 2.0
                && max < 96.0
                && w.get(active).is_some_and(|a| *a > max))
        })?;
        let t = tabs(b)?;
        let active = t["active"].as_u64().unwrap_or(0);
        let ok = t["tabs"].as_array().is_some_and(|all| {
            all.iter()
                .enumerate()
                .all(|(i, tab)| tab["close_targetable"] == (u64::try_from(i).ok() == Some(active)))
        });
        b.run.screenshot("tabs-narrow")?;
        b.run.record("tabs-widths", json!({"tabs": t}))?;
        require(
            ok,
            format!("only the active narrow tab keeps its close button: {t}"),
        )
    });
}

fn clipboard(b: &mut Bindings) -> Result<Value> {
    Ok(b.run.inspect()?["snapshot"]["clipboard"].clone())
}

/// Keys go only to the focused region: a sidebar folder place copies itself
/// and takes a paste, never a cut; the column headers copy nothing, and
/// Ctrl+T there opens the pane's folder.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_region_clipboard_keys() {
    session("tabs_region_clipboard", "normal", |b| {
        let a = b.run.a.clone();
        let other = b.run.b.clone();
        b.run.goto(&other)?;
        b.focus_file_view()?;
        search_jump(b, "B-only")?;
        b.settle("cursor on B-only.txt", |b| b.cursor_on("B-only.txt"))?;
        chord(&["ctrl"], "c")?;
        b.settle("the file is copied", |b| {
            Ok(clipboard(b)?["paths"][0] == text(&other.join("B-only.txt")).as_str())
        })?;

        chord(&["ctrl"], "Left")?;
        b.settle("focus on the first sidebar place (A)", |b| {
            Ok(b.key("focus_region")? == "sidebar" && b.key("sidebar_row")? == 0)
        })?;
        chord(&["ctrl"], "v")?;
        b.settle("Ctrl+V on a folder place pastes into it", |_| {
            Ok(a.join("B-only.txt").exists())
        })?;
        let cuts = b.acted("cut")?;
        chord(&["ctrl"], "x")?;
        pause(0.4);
        require(b.acted("cut")? == cuts, "Ctrl+X on a place cuts nothing")?;
        chord(&["ctrl"], "c")?;
        b.settle("Ctrl+C on a folder place copies that folder", |b| {
            let c = clipboard(b)?;
            Ok(c["paths"].as_array().is_some_and(|p| p.len() == 1)
                && c["paths"][0] == text(&a).as_str())
        })?;

        b.focus_file_view()?;
        tap("Tab")?;
        b.settle("column headers focused", |b| {
            Ok(b.key("scope")? == "file-view.headers")
        })?;
        let copies = b.acted("copy")?;
        chord(&["ctrl"], "c")?;
        pause(0.4);
        require(
            b.acted("copy")? == copies && clipboard(b)?["paths"][0] == text(&a).as_str(),
            "Ctrl+C on a column header copied",
        )?;
        chord(&["ctrl"], "t")?;
        b.settle("Ctrl+T on a column header opens the pane's folder", |b| {
            Ok(count(b)? == 2 && tab_path(b, 1)? == text(&other).as_str())
        })?;
        let clip = clipboard(b)?;
        b.run
            .record("tabs-region-clipboard", json!({"clipboard": clip}))
    });
}

/// Duplicate copies the whole tab: history and position in it, view
/// settings, cursor, marks and scroll position; the copy opens right of the
/// original and becomes active.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_duplicate_copies_the_whole_tab() {
    session("tabs_duplicate", "shallow", |b| {
        let long = b.run.root.join("long");
        std::fs::create_dir_all(&long)?;
        for i in 0..300 {
            std::fs::write(long.join(format!("f{i:03}.txt")), "x\n")?;
        }
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.run.goto(&long)?;
        chord(&["ctrl"], "h")?;
        tap("End")?;
        b.settle("cursor on the last file", |b| b.cursor_on("f299.txt"))?;
        chord(&["shift"], "Up")?;
        pause(0.5);
        let source = tabs(b)?["tabs"][0].clone();
        let marks = bindings_support::selected(&mut b.run)?;
        let cursor = b.cursor()?.unwrap_or_default();
        require(
            source["scroll"].as_f64().is_some_and(|s| s > 100.0),
            format!("the list scrolled: {source}"),
        )?;
        let wid = b.window_id()?;
        b.act(&wid, "tab.duplicate", Value::Null)?;
        b.settle("the copy opens right of the original, active", |b| {
            Ok(count(b)? == 2 && active(b)? == 1)
        })?;
        b.settle("the copy lists the folder", |b| {
            Ok(tab_path(b, 1)? == text(&long).as_str())
        })?;
        b.settle("the copy has the cursor and the marks", |b| {
            Ok(b.cursor_on(&cursor)? && bindings_support::selected(&mut b.run)? == marks)
        })?;
        b.settle("the copy is scrolled like the original", |b| {
            let copy = tabs(b)?["tabs"][1]["scroll"].as_f64().unwrap_or(0.0);
            let from = source["scroll"].as_f64().unwrap_or(0.0);
            Ok((copy - from).abs() < 40.0)
        })?;
        let copy = tabs(b)?["tabs"][1].clone();
        b.run
            .record("tabs-duplicate", json!({"source": source, "copy": copy}))?;
        require(
            copy["nav_history"] == source["nav_history"]
                && copy["nav_pos"] == source["nav_pos"]
                && copy["hidden"] == source["hidden"]
                && copy["view"] == source["view"],
            "the copy kept history, position and view settings",
        )
    });
}

/// The file column keeps its layout with and without a strip: the bottom bar
/// sits at the window's bottom edge and overlaps neither the column header
/// nor the list, the header has its height, and rows are mapped.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_file_column_layout() {
    fn check(b: &mut Bindings, when: &str) -> Result<()> {
        let rect = |v: &Value| -> [f64; 4] {
            let n = |i: usize| v[i].as_f64().unwrap_or(f64::NAN);
            [n(0), n(1), n(2), n(3)]
        };
        b.settle(&format!("{when}: the file column laid out"), |b| {
            let l = tabs(b)?["layout"].clone();
            let (content, header, list, bar) = (
                rect(&l["content"]),
                rect(&l["header"]),
                rect(&l["list"]),
                rect(&l["bottom_bar"]),
            );
            let bottom = |r: [f64; 4]| r[1] + r[3];
            Ok((bottom(bar) - bottom(content)).abs() <= 1.0
                && header[3] >= 20.0
                && list[3] > 200.0
                && bar[1] >= bottom(list) - 1.0
                && bar[1] >= bottom(header) - 1.0
                && l["rows_mapped"].as_u64().unwrap_or(0) > 0)
        })?;
        let l = tabs(b)?["layout"].clone();
        b.run.record(
            "file-column-layout",
            json!({"when": when, "layout": l.clone()}),
        )?;
        // Flush, as B2 draws it: the strip spans the file column from the
        // header bar down, 32 px high, and the column header follows it on
        // the same left edge.
        let (content, header, bar) = (
            rect(&l["content"]),
            rect(&l["header"]),
            rect(&l["bottom_bar"]),
        );
        let near = |a: f64, b: f64| (a - b).abs() <= 1.0;
        let top = if l["strip"].is_null() {
            content[1]
        } else {
            let strip = rect(&l["strip"]);
            require(
                near(strip[0], bar[0])
                    && near(strip[2], bar[2])
                    && near(strip[1], content[1])
                    && near(strip[3], 32.0),
                format!("{when}: the strip is not flush with the file column: {l}"),
            )?;
            strip[1] + strip[3]
        };
        require(
            near(header[0], bar[0]) && near(header[1], top),
            format!("{when}: the column header is inset: {l}"),
        )
    }
    session("tabs_layout", "normal", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        check(b, "one tab")?;
        chord(&["ctrl"], "t")?;
        b.settle("a second tab", |b| Ok(count(b)? == 2))?;
        check(b, "two tabs")
    });
}

/// The strip that appears with the second tab sizes both tabs to the cap at
/// once: the first Ctrl+T never leaves them stretched across the strip.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_first_strip_is_capped() {
    session("tabs_first_strip", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs", |b| Ok(count(b)? == 2))?;
        let widths = |b: &mut Bindings| -> Result<Vec<f64>> {
            Ok(tabs(b)?["tabs"].as_array().map_or_else(Vec::new, |t| {
                t.iter().filter_map(|t| t["width"].as_f64()).collect()
            }))
        };
        b.settle("both tabs at the cap", |b| {
            let w = widths(b)?;
            Ok(w.len() == 2 && w.iter().all(|w| (170.0..=180.5).contains(w)))
        })?;
        pause(1.0);
        let t = tabs(b)?;
        b.run.screenshot("tabs-first-strip")?;
        b.run.record("tabs-first-strip", json!({"tabs": t}))?;
        let w = widths(b)?;
        require(
            w.len() == 2 && w.iter().all(|w| (170.0..=180.5).contains(w)),
            format!("the first strip's tabs left the cap: {w:?}"),
        )
    });
}

/// Toggling the preview narrows and widens the file column: every painted
/// frame shows the tabs at the width the strip has in that frame, never a
/// frame with the old widths in the new strip.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_keep_their_share_in_every_frame_when_the_preview_toggles() {
    session("tabs_frames", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        for n in 2..=4 {
            chord(&["ctrl"], "t")?;
            b.settle("one more tab", |b| Ok(count(b)? == n))?;
        }
        pause(0.8);
        let frames = |b: &mut Bindings| -> Result<Vec<Value>> {
            Ok(tabs(b)?["frames"].as_array().cloned().unwrap_or_default())
        };
        let start = frames(b)?.len();
        let bad = |frame: &Value| -> bool {
            let header = frame["header"].as_f64().unwrap_or(0.0);
            let plus = frame["plus"].as_f64().unwrap_or(0.0);
            let tabs: Vec<f64> = frame["tabs"]
                .as_array()
                .map_or_else(Vec::new, |t| t.iter().filter_map(Value::as_f64).collect());
            if tabs.is_empty() {
                return false;
            }
            #[allow(clippy::cast_precision_loss)] // four tabs
            let share = ((header - plus) / tabs.len() as f64).floor().min(180.0);
            tabs.iter().any(|w| (w - share).abs() > 3.0)
        };
        for (round, open) in [(1, true), (2, false)] {
            tap("F3")?;
            b.settle(&format!("round {round}: preview toggled"), |b| {
                Ok(truthy(&b.key("preview_visible")?) == open)
            })?;
            pause(1.0);
        }
        let all = frames(b)?;
        let seen: Vec<Value> = all.into_iter().skip(start.saturating_sub(5)).collect();
        let wrong: Vec<&Value> = seen.iter().filter(|f| bad(f)).collect();
        b.run
            .record("tabs-frames", json!({"frames": seen.len(), "wrong": wrong}))?;
        require(
            seen.len() > 5 && wrong.is_empty(),
            format!("frames showed tabs off their share: {wrong:?}"),
        )
    });
}

/// The window's marks in the shown tab, by name.
fn marked(b: &mut Bindings) -> Result<Vec<String>> {
    let mut names: Vec<String> = harness::array(&b.run.inspect()?["marked"], "marked")?
        .iter()
        .map(name_of)
        .collect();
    names.sort();
    Ok(names)
}

/// The core's mirror of the shown tab's marks, by name.
fn mirrored(b: &mut Bindings) -> Result<Vec<String>> {
    let mut names = selected(&mut b.run)?;
    names.sort();
    Ok(names)
}

fn refused(reply: &Value, message: &str) -> Result<()> {
    require(
        reply["result"] == "error" && reply["message"] == message,
        format!("refused with {message:?}: {reply}"),
    )
}

/// `focus_file` and `set_selection` over the window socket change what the
/// window shows, not only the core's mirror: the cursor moves to the file
/// (with marks as targets the marks follow), the marks become exactly the
/// paths and the cursor stays; a path the tab does not list changes nothing;
/// with focus in the path bar the cursor moves and focus stays; a command
/// naming a background tab changes that tab and leaves the shown one; a
/// closed tab's id fails.
fn cursor_and_marks_over_the_window_socket(b: &mut Bindings, shallow: bool) -> Result<()> {
    let a = b.run.a.clone();
    let plain = a.join("plain.txt");
    let cafe = a.join("café.txt");
    let spaces = a.join("file with spaces.txt");
    let unlisted = b.run.b.join("B-only.txt");
    b.run.goto(&a)?;
    b.focus_file_view()?;
    let window = b.run.window_id()?;
    let focus_file = |b: &mut Bindings, path: &std::path::Path, tab: Option<u64>| {
        let mut values = json!({"window_id": window, "path": text(path)});
        if let Some(tab) = tab {
            values["tab"] = tab.into();
        }
        b.run.command("focus_file", values)
    };
    let set_selection = |b: &mut Bindings, paths: &[&std::path::Path], tab: Option<u64>| {
        let paths: Vec<String> = paths.iter().map(|p| text(p)).collect();
        let mut values = json!({"window_id": window, "paths": paths});
        if let Some(tab) = tab {
            values["tab"] = tab.into();
        }
        b.run.command("set_selection", values)
    };

    let reply = focus_file(b, &plain, None)?;
    require(reply["result"] == "ok", format!("focus_file: {reply}"))?;
    b.settle("focus_file puts the window's cursor on the file", |b| {
        b.cursor_on("plain.txt")
    })?;
    if shallow {
        require(
            marked(b)? == ["plain.txt"],
            "with marks as targets the marks follow the cursor",
        )?;
    }
    let reply = focus_file(b, &cafe, None)?;
    require(reply["result"] == "ok", format!("focus_file: {reply}"))?;
    b.settle("a second focus_file moves the cursor on", |b| {
        b.cursor_on("café.txt")
    })?;

    let reply = set_selection(b, &[&spaces, &plain], None)?;
    require(reply["result"] == "ok", format!("set_selection: {reply}"))?;
    let both = ["file with spaces.txt", "plain.txt"];
    b.settle("set_selection marks exactly the files in the window", |b| {
        Ok(marked(b)? == both && mirrored(b)? == both)
    })?;
    require(b.cursor_on("café.txt")?, "set_selection leaves the cursor")?;

    let not_listed = format!(
        "{} is not listed in this tab; nothing changed",
        text(&unlisted)
    );
    refused(&focus_file(b, &unlisted, None)?, &not_listed)?;
    refused(&set_selection(b, &[&plain, &unlisted], None)?, &not_listed)?;
    pause(0.3);
    require(
        b.cursor_on("café.txt")? && marked(b)? == both && mirrored(b)? == both,
        "a refused request changes neither the cursor nor the marks",
    )?;

    chord(&["ctrl"], "l")?;
    b.settle("the path bar has focus", |b| {
        Ok(b.key("scope")? == "path-bar")
    })?;
    let reply = focus_file(b, &spaces, None)?;
    require(reply["result"] == "ok", format!("focus_file: {reply}"))?;
    pause(0.5);
    let keys = b.state()?;
    b.run
        .record("socket-cursor-path-bar", json!({"keys": keys}))?;
    require(
        keys["scope"] == "path-bar",
        format!("focus_file leaves focus in the path bar: {keys}"),
    )?;
    b.focus_file_view()?;
    b.settle(
        "back in the list, the cursor is on the requested file",
        |b| b.cursor_on("file with spaces.txt"),
    )?;

    chord(&["ctrl"], "t")?;
    b.settle("a second tab, listed", |b| {
        Ok(count(b)? == 2 && active(b)? == 1 && tab_path(b, 1)? == text(&a).as_str())
    })?;
    b.focus_file_view()?;
    b.settle("the new tab loaded, its cursor on a row", |b| {
        Ok(truthy(&b.run.inspect()?["model_loaded"]) && b.cursor()?.is_some())
    })?;
    let background = tabs(b)?["tabs"][0]["id"].as_u64().unwrap_or_default();
    let shown_cursor = b.cursor()?;
    let shown_marks = marked(b)?;
    let reply = focus_file(b, &plain, Some(background))?;
    require(
        reply["result"] == "ok",
        format!("focus_file by tab: {reply}"),
    )?;
    let reply = set_selection(b, &[&cafe], Some(background))?;
    require(
        reply["result"] == "ok",
        format!("set_selection by tab: {reply}"),
    )?;
    pause(0.3);
    require(
        active(b)? == 1 && b.cursor()? == shown_cursor && marked(b)? == shown_marks,
        "a request naming the background tab leaves the shown tab",
    )?;
    chord(&["alt"], "1")?;
    b.settle("the first tab shown", |b| Ok(active(b)? == 0))?;
    b.focus_file_view()?;
    b.settle("the named tab took the cursor and the marks", |b| {
        Ok(b.cursor_on("plain.txt")? && marked(b)? == ["café.txt"])
    })?;

    chord(&["ctrl"], "w")?;
    b.settle("the first tab closed", |b| Ok(count(b)? == 1))?;
    let closed = format!("tab {background} is closed");
    refused(&focus_file(b, &plain, Some(background))?, &closed)?;
    refused(&set_selection(b, &[&plain], Some(background))?, &closed)?;
    let state = b.run.inspect()?.clone();
    b.run.record(
        "socket-cursor",
        json!({"keys": state["keys"], "marked": state["marked"], "snapshot": state["snapshot"]}),
    )
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_cursor_and_marks_over_the_window_socket() {
    session("tabs_socket_cursor", "normal", |b| {
        cursor_and_marks_over_the_window_socket(b, false)
    });
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn tabs_cursor_and_marks_over_the_window_socket_shallow() {
    session("tabs_socket_cursor_shallow", "shallow", |b| {
        cursor_and_marks_over_the_window_socket(b, true)
    });
}
