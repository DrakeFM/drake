//! The split view with real keys, clicks and drags: splitting and
//! unsplitting with the tabs' homes, the focused pane and its accent line,
//! the `F6` ring and spatial moves across both panes, and tab moves by key
//! and by drag. Run them with `cargo xtask test-wayland split`. Evidence is
//! kept at the printed path.

mod bindings_support;

use bindings_support::{chord, click_window, pause, session, tap, Bindings, HeldPointer};
use harness::{json, require, sway_tree, swaymsg, truthy, window_rect, Error, Result, Run};
use serde_json::Value;

fn panes(b: &mut Bindings) -> Result<Value> {
    Ok(b.run.inspect()?["tabs"]["panes"].clone())
}

fn split(b: &mut Bindings) -> Result<bool> {
    Ok(truthy(&panes(b)?["split"]))
}

fn focused(b: &mut Bindings) -> Result<String> {
    Ok(panes(b)?["focused"].as_str().unwrap_or_default().to_owned())
}

/// The ids of a pane's tabs, in strip order.
fn ids(p: &Value, pane: &str) -> Vec<u64> {
    p[pane]["tabs"].as_array().map_or_else(Vec::new, |t| {
        t.iter().filter_map(|t| t["id"].as_u64()).collect()
    })
}

/// The id of a pane's active tab.
fn active_id(p: &Value, pane: &str) -> Option<u64> {
    let index = usize::try_from(p[pane]["active"].as_u64()?).ok()?;
    p[pane]["tabs"][index]["id"].as_u64()
}

fn text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Centre of a pane's file list, in window coordinates.
fn list_point(p: &Value, pane: &str) -> (f64, f64) {
    let r = &p[pane]["rect"];
    let at = |i: usize| r[i].as_f64().unwrap_or(0.0);
    (at(0) + at(2) / 2.0, at(1) + at(3) / 2.0)
}

/// A point on a pane's strip: `x` px from its left edge.
fn strip_point(p: &Value, pane: &str, x: f64) -> (f64, f64) {
    let r = &p[pane]["rect"];
    let at = |i: usize| r[i].as_f64().unwrap_or(0.0);
    (at(0) + x, at(1) + 16.0)
}

/// A real drag from one window point to another: the seat's pointer is set
/// on the start and pressed, then moved in small steps by a virtual pointer
/// (`wlrctl`), whose motion reaches the pressed surface (a warp of the seat
/// cursor does not while a button is held), and released on the target.
fn drag_window(run: &mut Run, from: (f64, f64), to: (f64, f64)) -> Result<()> {
    let pid = run.app_pid()?;
    let tree = sway_tree()?;
    let rect = window_rect(&tree, pid)
        .ok_or_else(|| Error::Assertion("own window absent from compositor".into()))?;
    let ox = rect["x"].as_f64().unwrap_or(0.0);
    let oy = rect["y"].as_f64().unwrap_or(0.0);
    let seat = |args: &str| -> Result<()> {
        let mut all = vec!["seat", "-"];
        all.extend(args.split(' '));
        swaymsg(&all)
    };
    #[allow(clippy::cast_possible_truncation)]
    let px = |v: f64| v.round() as i64;
    seat(&format!(
        "cursor set {} {}",
        px(ox + from.0),
        px(oy + from.1)
    ))?;
    pause(0.2);
    seat("cursor press button1")?;
    pause(0.2);
    let steps = 16;
    let (mut x, mut y) = (px(from.0), px(from.1));
    for i in 1..=steps {
        let t = f64::from(i) / f64::from(steps);
        let nx = px(from.0 + (to.0 - from.0) * t);
        let ny = px(from.1 + (to.1 - from.1) * t);
        let status = std::process::Command::new("wlrctl")
            .args([
                "pointer",
                "move",
                &(nx - x).to_string(),
                &(ny - y).to_string(),
            ])
            .status()?;
        require(status.success(), "wlrctl pointer move")?;
        (x, y) = (nx, ny);
        pause(0.06);
    }
    pause(0.5);
    seat("cursor release button1")?;
    pause(0.3);
    Ok(())
}

/// `Ctrl+P` shows the secondary with a new tab on the active tab's folder and
/// focuses it; `Ctrl+P` from the secondary hides it, its tabs behind the
/// primary's with their home kept and its shown tab in view; the next
/// `Ctrl+P` restores the same split.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_and_unsplit_keep_the_tabs_homes() {
    session("split_homes", "shallow", |b| {
        let a = b.run.a.clone();
        let other = b.run.b.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs in the primary, both listed", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "primary").len() == 2
                && p["primary"]["tabs"][1]["path"] == text(&a).as_str())
        })?;
        let before = panes(b)?;
        let primary_active = active_id(&before, "primary");
        require(!truthy(&before["split"]), "not split at start")?;

        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P splits", split)?;
        b.settle("the secondary takes focus", |b| {
            Ok(focused(b)? == "Secondary"
                && b.key("focus_region")? == "file-view-secondary"
                && b.key("scope")? == "file-view")
        })?;
        let p = b.settle_value("the secondary's tab listed", |b| {
            let p = panes(b)?;
            Ok((!p["secondary"]["tabs"][0]["path"]
                .as_str()
                .unwrap_or_default()
                .is_empty())
            .then_some(p))
        })?;
        require(
            ids(&p, "secondary").len() == 1
                && p["secondary"]["tabs"][0]["path"] == text(&a).as_str()
                && p["secondary"]["tabs"][0]["home"] == "Secondary",
            format!("the secondary opens one tab on the active tab's folder: {p}"),
        )?;
        require(
            truthy(&p["secondary"]["accent"]) && !truthy(&p["primary"]["accent"]),
            format!("the accent line marks the secondary: {p}"),
        )?;
        let moved = active_id(&p, "secondary");
        b.run.goto(&other)?;
        b.settle("the header shows the secondary's folder", |b| {
            Ok(b.run.inspect()?["snapshot"]["cwd"] == text(&other).as_str())
        })?;

        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P unsplits", |b| Ok(!split(b)?))?;
        let p = panes(b)?;
        let primary = ids(&p, "primary");
        require(
            primary.len() == 3 && primary.last().copied() == moved,
            format!("the secondary's tab comes behind the primary's: {p}"),
        )?;
        require(
            active_id(&p, "primary") == moved,
            format!("focus was in the secondary: its tab stays in view: {p}"),
        )?;
        require(
            p["primary"]["tabs"][2]["home"] == "Secondary",
            format!("the moved tab keeps its home: {p}"),
        )?;
        b.settle("focus lands in the primary's list", |b| {
            Ok(b.key("focus_region")? == "file-view" && focused(b)? == "Primary")
        })?;
        require(
            b.run.inspect()?["snapshot"]["cwd"] == text(&other).as_str(),
            "the view does not jump",
        )?;

        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P splits again", split)?;
        let p = panes(b)?;
        require(
            ids(&p, "secondary") == moved.into_iter().collect::<Vec<_>>(),
            format!("the home tab goes back to the secondary: {p}"),
        )?;
        require(
            ids(&p, "primary").len() == 2 && active_id(&p, "primary") == primary_active,
            format!("the primary shows what it showed before: {p}"),
        )?;
        b.run.record("split-homes", json!({"panes": p}))
    });
}

/// The focused pane follows keyboard focus and a click; it stays while focus
/// visits the sidebar, so `Ctrl+T` there and the header work for it. `F6`
/// rings left pane → right pane → preview → header → sidebar, and spatial
/// moves treat the panes as neighbours.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_focus_accent_and_ring() {
    session("split_focus", "normal", |b| {
        let a = b.run.a.clone();
        let other = b.run.b.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "p")?;
        b.settle("split, secondary focused", |b| {
            Ok(split(b)? && b.key("focus_region")? == "file-view-secondary")
        })?;
        b.run.goto(&other)?;

        let p = panes(b)?;
        let (x, y) = list_point(&p, "primary");
        {
            let _pointer = HeldPointer::hold()?;
            click_window(&mut b.run, x, y)?;
        }
        b.settle("a click focuses the primary", |b| {
            let p = panes(b)?;
            Ok(p["focused"] == "Primary"
                && truthy(&p["primary"]["accent"])
                && !truthy(&p["secondary"]["accent"]))
        })?;
        b.settle("the header follows the focused pane", |b| {
            Ok(b.run.inspect()?["snapshot"]["cwd"] == text(&a).as_str())
        })?;

        let ring = |b: &mut Bindings, key: &[&str], expect: &str| -> Result<()> {
            if key.len() == 1 {
                tap(key[0])?;
            } else {
                chord(&key[..key.len() - 1], key[key.len() - 1])?;
            }
            b.settle(&format!("{key:?} lands in {expect}"), |b| {
                Ok(b.key("focus_region")? == expect)
            })
        };
        b.focus_file_view()?;
        b.settle("focus in the primary", |b| {
            Ok(b.key("focus_region")? == "file-view")
        })?;
        ring(b, &["F6"], "file-view-secondary")?;
        ring(b, &["F6"], "header")?;
        ring(b, &["F6"], "sidebar")?;
        require(
            focused(b)? == "Secondary",
            "the focused pane stays while focus visits the sidebar",
        )?;
        ring(b, &["F6"], "file-view")?;
        ring(b, &["shift", "F6"], "sidebar")?;
        ring(b, &["shift", "F6"], "header")?;
        ring(b, &["shift", "F6"], "file-view-secondary")?;

        ring(b, &["ctrl", "Left"], "file-view")?;
        ring(b, &["ctrl", "Right"], "file-view-secondary")?;
        ring(b, &["ctrl", "Left"], "file-view")?;
        ring(b, &["ctrl", "Left"], "sidebar")?;
        require(
            focused(b)? == "Primary",
            "spatial moves set the focused pane they land in",
        )?;
        let before = ids(&panes(b)?, "primary").len();
        chord(&["ctrl"], "t")?;
        b.settle("Ctrl+T from the sidebar opens in the focused pane", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "primary").len() == before + 1 && ids(&p, "secondary").len() == 1)
        })?;
        let p = panes(b)?;
        b.run.record("split-focus", json!({"panes": p}))
    });
}

/// `Alt+Shift+Right` moves the primary's active tab into a new secondary,
/// `Alt+Shift+Left` moves it back and the emptied secondary hides; the
/// primary's only tab and a move towards a side without a pane do nothing.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_tab_moves_by_key() {
    session("split_move_keys", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["alt", "shift"], "Right")?;
        pause(0.5);
        require(!split(b)?, "the primary's only tab does not move")?;

        chord(&["ctrl"], "t")?;
        b.settle("two tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 2))?;
        let p = panes(b)?;
        let moving = active_id(&p, "primary");
        chord(&["alt", "shift"], "Left")?;
        pause(0.5);
        require(
            ids(&panes(b)?, "primary").len() == 2,
            "Left in the primary does nothing",
        )?;
        chord(&["alt", "shift"], "Right")?;
        b.settle("Alt+Shift+Right moves the tab into a new secondary", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"])
                && ids(&p, "secondary") == moving.into_iter().collect::<Vec<_>>()
                && ids(&p, "primary").len() == 1)
        })?;
        b.settle("focus follows the moved tab", |b| {
            Ok(b.key("focus_region")? == "file-view-secondary" && focused(b)? == "Secondary")
        })?;
        chord(&["alt", "shift"], "Right")?;
        pause(0.5);
        require(
            ids(&panes(b)?, "secondary").len() == 1,
            "Right in the secondary does nothing",
        )?;
        chord(&["alt", "shift"], "Left")?;
        b.settle(
            "Alt+Shift+Left moves it back and hides the secondary",
            |b| {
                let p = panes(b)?;
                Ok(!truthy(&p["split"])
                    && ids(&p, "primary").len() == 2
                    && active_id(&p, "primary") == moving)
            },
        )?;
        let p = panes(b)?;
        require(
            p["primary"]["tabs"][1]["home"] == "Primary",
            format!("an explicit move makes the target its home: {p}"),
        )?;
        b.settle("focus in the primary", |b| {
            Ok(b.key("focus_region")? == "file-view")
        })?;
        b.run.record("split-move-keys", json!({"panes": p}))
    });
}

/// A tab dragged onto the other pane's strip moves there; one dropped on the
/// other pane's list goes to its end; one dropped on its own list stays.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_tab_moves_by_drag() {
    session("split_move_drag", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1400, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        chord(&["ctrl"], "t")?;
        b.settle("three tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 3))?;
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs in the secondary", |b| {
            Ok(ids(&panes(b)?, "secondary").len() == 2)
        })?;
        pause(0.6);
        let p = panes(b)?;
        let first = ids(&p, "primary")[0];
        b.run.record("before-drag", json!({"panes": p}))?;
        let _pointer = HeldPointer::hold()?;

        // The first primary tab sits right of the + button.
        let from = strip_point(&p, "primary", 32.0 + 60.0);
        let to = strip_point(&p, "secondary", 32.0 + 60.0);
        drag_window(&mut b.run, from, to)?;
        b.settle_for(
            "the tab dropped on the other strip moves there",
            std::time::Duration::from_secs(5),
            |b| {
                let p = panes(b)?;
                Ok(ids(&p, "secondary").contains(&first) && !ids(&p, "primary").contains(&first))
            },
        )?;
        let p = panes(b)?;
        require(
            active_id(&p, "secondary") == Some(first) && p["focused"] == "Secondary",
            format!("the dropped tab is active and its pane focused: {p}"),
        )?;

        let second = ids(&p, "primary")[0];
        let from = strip_point(&p, "primary", 32.0 + 60.0);
        let own = list_point(&p, "primary");
        drag_window(&mut b.run, from, own)?;
        pause(0.8);
        require(
            ids(&panes(b)?, "primary").contains(&second),
            "a tab dropped on its own list stays",
        )?;
        // A synthetic drag right after another one is sometimes not taken
        // up by the compositor: one more try before failing.
        let mut landed = false;
        for _ in 0..2 {
            pause(1.0);
            let p = panes(b)?;
            let from = strip_point(&p, "primary", 32.0 + 60.0);
            let to = list_point(&p, "secondary");
            drag_window(&mut b.run, from, to)?;
            landed = b
                .settle_for(
                    "the tab dropped on the other list goes to its end",
                    std::time::Duration::from_secs(4),
                    |b| {
                        let p = panes(b)?;
                        Ok(ids(&p, "secondary").last() == Some(&second))
                    },
                )
                .is_ok();
            if landed {
                break;
            }
        }
        require(landed, "the tab dropped on the other list goes to its end")?;
        let p = panes(b)?;
        b.run.screenshot("split-drag")?;
        b.run.record("split-move-drag", json!({"panes": p}))
    });
}

/// The panes' fold state: whether split, the secondary folded, the fold
/// steps so far, and the widths the decision reads.
fn fold_state(b: &mut Bindings) -> Result<(bool, bool, Vec<String>, i64, i64)> {
    let p = panes(b)?;
    let steps = p["folds"].as_array().map_or_else(Vec::new, |f| {
        f.iter()
            .filter_map(|s| s.as_str().map(str::to_owned))
            .collect()
    });
    Ok((
        truthy(&p["split"]),
        truthy(&p["folded"]),
        steps,
        p["need"].as_i64().unwrap_or(0),
        p["avail"].as_i64().unwrap_or(0),
    ))
}

/// Splits a wide window with two tabs in the secondary and returns the
/// window width at which the two panes exactly fit (the sidebar folded).
fn wide_split(b: &mut Bindings) -> Result<i64> {
    let a = b.run.a.clone();
    b.run.set_window_size(1600, 700)?;
    b.run.goto(&a)?;
    b.focus_file_view()?;
    chord(&["ctrl"], "p")?;
    b.settle("split", split)?;
    chord(&["ctrl"], "t")?;
    b.settle("two tabs in the secondary", |b| {
        Ok(ids(&panes(b)?, "secondary").len() == 2)
    })?;
    pause(1.0);
    let (_, _, steps, need, avail) = fold_state(b)?;
    require(
        steps.is_empty(),
        format!("nothing folds in a wide window: {steps:?}"),
    )?;
    require(
        need > 0 && avail > need,
        format!("two panes fit: need {need}, avail {avail}"),
    )?;
    let width = b.run.inspect()?["width"].as_i64().unwrap_or(1600);
    Ok(need + (width - avail))
}

/// A window narrowed below what two panes need folds the sidebar, then the
/// secondary, whose tabs move into the primary keeping their home; resized
/// around the limit it stays folded (no flicker), and only a clearly wider
/// window brings it back, as by `Ctrl+P`.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_narrow_window_folds_the_secondary() {
    session("split_narrow", "shallow", |b| {
        let limit = wide_split(b)?;
        let secondary = ids(&panes(b)?, "secondary");
        b.run.record("limit", json!({"window_px": limit}))?;
        let width = |px: i64| u64::try_from(px).unwrap_or(0);
        tap("Down")?;
        b.settle("a cursor row in the secondary", |b| {
            Ok(!b.key("cursor")?.is_null())
        })?;
        chord(&["shift"], "F10")?;
        b.settle("a context menu of the secondary is open", |b| {
            Ok(b.key("scope")? == "menu")
        })?;

        b.run.set_window_size(width(limit - 40), 700)?;
        b.settle_for(
            "the secondary folds below the limit",
            std::time::Duration::from_secs(8),
            |b| {
                let (split, folded, ..) = fold_state(b)?;
                Ok(!split && folded)
            },
        )?;
        b.settle("the secondary's menu closed with it", |b| {
            Ok(b.key("scope")? != "menu" && panes(b)?["popovers"] == 0)
        })?;
        let p = panes(b)?;
        let primary = ids(&p, "primary");
        require(
            secondary.iter().all(|id| primary.contains(id)),
            format!("the secondary's tabs moved into the primary: {p}"),
        )?;
        require(
            p["primary"]["tabs"]
                .as_array()
                .is_some_and(|t| t.iter().filter(|t| t["home"] == "Secondary").count() == 2),
            format!("they keep their home: {p}"),
        )?;

        for px in [limit + 10, limit - 10, limit + 30, limit - 5, limit + 40] {
            b.run.set_window_size(width(px), 700)?;
            pause(0.8);
        }
        let (split, _, steps, ..) = fold_state(b)?;
        require(
            !split && steps == ["fold-secondary"],
            format!("around the limit the secondary stays folded: {steps:?}"),
        )?;

        b.run.set_window_size(width(limit + 160), 700)?;
        b.settle_for(
            "a clearly wider window brings the secondary back",
            std::time::Duration::from_secs(8),
            |b| fold_state(b).map(|(split, ..)| split),
        )?;
        let p = panes(b)?;
        require(
            ids(&p, "secondary") == secondary,
            format!("its tabs went back: {p}"),
        )?;
        let (_, _, steps, ..) = fold_state(b)?;
        require(
            steps == ["fold-secondary", "unfold-secondary"],
            format!("one fold, one return: {steps:?}"),
        )?;
        b.run.record("split-narrow", json!({"panes": p}))
    });
}

/// A preview widened past what the panes leave wins: the secondary folds
/// and the preview stays.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_wider_preview_folds_the_secondary() {
    session("split_preview_wins", "shallow", |b| {
        // Narrow lists, so the preview first opens beside both panes.
        b.write_config(
            "[columns]\norder = [\"name\", \"size\"]\n[sidebar]\nmin_file_view_px = 300\n",
        )?;
        pause(1.0);
        wide_split(b)?;
        tap("F3")?;
        b.settle("the preview shows", |b| {
            Ok(truthy(&b.key("preview_visible")?))
        })?;
        pause(1.5);
        let (split, _, steps, ..) = fold_state(b)?;
        require(
            split && steps.is_empty(),
            format!("the preview opens beside both panes: {steps:?}"),
        )?;
        let mut folded = false;
        for _ in 0..8 {
            bindings_support::keys(&["-P", "F3", "-k", "Left", "-p", "F3"])?;
            pause(1.0);
            let (split, f, ..) = fold_state(b)?;
            if !split && f {
                folded = true;
                break;
            }
        }
        let (_, _, steps, need, avail) = fold_state(b)?;
        require(
            folded && steps == ["fold-secondary"],
            format!(
                "the widened preview folds the secondary: {steps:?}, need {need}, avail {avail}"
            ),
        )?;
        require(truthy(&b.key("preview_visible")?), "the preview stays")?;
        let p = panes(b)?;
        b.run.record("split-preview-wins", json!({"panes": p}))
    });
}

/// A window narrowed with the preview open folds the preview before a pane.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_narrow_window_folds_the_preview_first() {
    session("split_preview_first", "shallow", |b| {
        // Narrow lists, so the panes fit beside the preview in a wide window.
        b.write_config(
            "[columns]\norder = [\"name\", \"size\"]\n[sidebar]\nmin_file_view_px = 300\n",
        )?;
        pause(1.0);
        let limit = wide_split(b)?;
        tap("F3")?;
        b.settle("the preview shows", |b| {
            Ok(truthy(&b.key("preview_visible")?))
        })?;
        pause(1.5);
        let (split, _, steps, ..) = fold_state(b)?;
        require(
            split && steps.is_empty(),
            format!("the preview opens beside both panes: {steps:?}"),
        )?;
        // Wide enough for the panes alone, too narrow with the preview.
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let target = f64::midpoint(limit as f64, limit as f64 / 0.7) as i64;
        require(target >= 660, format!("a window of {target} px can be set"))?;
        let px = u64::try_from(target).unwrap_or(0);
        b.run.set_window_size(px, 700)?;
        b.settle_for(
            "the preview folds",
            std::time::Duration::from_secs(8),
            |b| Ok(!truthy(&b.key("preview_visible")?)),
        )?;
        pause(1.5);
        let (split, _, steps, ..) = fold_state(b)?;
        require(
            split && steps == ["fold-preview"],
            format!("the preview folds and both panes stay: {steps:?}"),
        )?;
        let p = panes(b)?;
        b.run.record("split-preview-first", json!({"panes": p}))
    });
}

/// Closing the secondary's last tab hides it and focus lands in the
/// primary; a reopen while its home is hidden lands at the end of the
/// primary keeping its home, and `Ctrl+P` takes it back. Closing the
/// primary's last tab while split moves the secondary's tabs in.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_close_and_reopen_across_panes() {
    session("split_close", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 2))?;
        chord(&["ctrl"], "p")?;
        b.settle("split, secondary focused", |b| {
            Ok(split(b)? && b.key("focus_region")? == "file-view-secondary")
        })?;
        let closed = active_id(&panes(b)?, "secondary");
        chord(&["ctrl"], "w")?;
        b.settle("closing the secondary's last tab hides it", |b| {
            Ok(!split(b)?)
        })?;
        b.settle("focus lands in the primary's list", |b| {
            Ok(b.key("focus_region")? == "file-view" && focused(b)? == "Primary")
        })?;
        require(
            ids(&panes(b)?, "primary").len() == 2,
            "the window stays with the primary's tabs",
        )?;

        chord(&["ctrl", "shift"], "t")?;
        b.settle("the reopen lands at the end of the primary", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "primary").last().copied() == closed
                && p["primary"]["tabs"][2]["home"] == "Secondary"
                && active_id(&p, "primary") == closed)
        })?;
        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P takes it back to its home", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"])
                && ids(&p, "secondary") == closed.into_iter().collect::<Vec<_>>()
                && ids(&p, "primary").len() == 2)
        })?;

        chord(&["alt", "shift"], "Left")?;
        b.settle(
            "the secondary's only tab moves back, the secondary hides",
            |b| Ok(!split(b)?),
        )?;
        chord(&["alt", "shift"], "Right")?;
        b.settle("and moves out again", split)?;
        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| Ok(focused(b)? == "Primary"))?;
        chord(&["ctrl"], "w")?;
        chord(&["ctrl"], "w")?;
        b.settle(
            "closing the primary's last tab moves the secondary's in",
            |b| {
                let p = panes(b)?;
                Ok(!truthy(&p["split"])
                    && ids(&p, "primary") == closed.into_iter().collect::<Vec<_>>())
            },
        )?;
        require(b.run.app()?.poll()?.is_none(), "the window stays open")?;
        let p = panes(b)?;
        b.run.record("split-close", json!({"panes": p}))
    });
}

/// The window socket's snapshot of a tab, or of the focused pane's active
/// tab when `tab` is `None`; the raw reply.
fn snapshot(b: &mut Bindings, window: &Value, tab: Option<u64>) -> Result<Value> {
    let mut values = json!({"window_id": window});
    if let Some(tab) = tab {
        values["tab"] = tab.into();
    }
    b.run.command("snapshot", values)
}

fn state_of(b: &mut Bindings, window: &Value, tab: Option<u64>) -> Result<Value> {
    let reply = snapshot(b, window, tab)?;
    require(reply["result"] == "state", format!("a state: {reply}"))?;
    Ok(reply["snapshot"].clone())
}

fn refused(reply: &Value, message: &str) -> Result<()> {
    require(
        reply["result"] == "error" && reply["message"] == message,
        format!("refused with {message:?}: {reply}"),
    )
}

/// Commands over the window socket address tabs by id: the snapshot lists
/// both panes with their tabs, homes and shown tabs and names the tab it
/// describes; a background tab of the unfocused pane navigates, changes its
/// view and closes by id without the focused pane moving; a closed id and an
/// unknown id fail and never reach another tab; an action that acts where
/// focus is takes no tab; a focus change shows in the snapshot's tab and
/// focused pane; a move by id routes through the tab's own pane.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_tabs_addressed_over_the_window_socket() {
    session("split_address", "shallow", |b| {
        let a = b.run.a.clone();
        let dest = b.run.dest.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs in the primary, both listed", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "primary").len() == 2
                && p["primary"]["tabs"][1]["path"] == text(&a).as_str())
        })?;
        let p = panes(b)?;
        let background = ids(&p, "primary")[0];
        let primary_active = active_id(&p, "primary").unwrap_or_default();
        chord(&["ctrl"], "p")?;
        b.settle("split, the secondary focused and listed", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"])
                && p["focused"] == "Secondary"
                && p["secondary"]["tabs"][0]["path"] == text(&a).as_str())
        })?;
        let p = panes(b)?;
        let secondary = active_id(&p, "secondary").unwrap_or_default();
        let window = b.run.window_id()?;

        let s = state_of(b, &window, None)?;
        let tab_ids = |pane: &Value| -> Vec<u64> {
            pane["tabs"].as_array().map_or_else(Vec::new, |t| {
                t.iter().filter_map(|t| t["id"].as_u64()).collect()
            })
        };
        require(
            s["focused_pane"] == "secondary" && s["tab"] == secondary,
            format!("the snapshot names the focused pane and its tab: {s}"),
        )?;
        require(
            s["panes"].as_array().map_or(0, Vec::len) == 2
                && s["panes"][0]["role"] == "primary"
                && s["panes"][0]["active_tab"] == primary_active
                && tab_ids(&s["panes"][0]) == ids(&p, "primary")
                && s["panes"][0]["tabs"][0]["home"] == "primary"
                && s["panes"][0]["tabs"][0]["cwd"] == text(&a).as_str()
                && s["panes"][1]["role"] == "secondary"
                && tab_ids(&s["panes"][1]) == vec![secondary]
                && s["panes"][1]["tabs"][0]["home"] == "secondary",
            format!("the snapshot lists both panes and their tabs: {s}"),
        )?;

        let reply = b.run.command(
            "navigate",
            json!({"window_id": window, "path": text(&dest), "tab": background}),
        )?;
        require(reply["result"] == "ok", format!("navigate by id: {reply}"))?;
        b.settle("the background tab lists its new folder", |b| {
            Ok(panes(b)?["primary"]["tabs"][0]["path"] == text(&dest).as_str())
        })?;
        let p = panes(b)?;
        require(
            p["focused"] == "Secondary" && active_id(&p, "primary") == Some(primary_active),
            format!("the focused pane and the shown tabs stay: {p}"),
        )?;
        let shown = state_of(b, &window, None)?;
        require(
            shown["tab"] == secondary && shown["cwd"] == text(&a).as_str(),
            format!("the snapshot without a tab stays on the focused pane's: {shown}"),
        )?;
        require(
            state_of(b, &window, Some(background))?["cwd"] == text(&dest).as_str(),
            "the snapshot of the named tab shows its folder",
        )?;

        let reply = b.run.command(
            "set_view",
            json!({"window_id": window, "kind": "thumb", "tab": primary_active}),
        )?;
        require(reply["result"] == "ok", format!("set_view by id: {reply}"))?;
        require(
            state_of(b, &window, Some(primary_active))?["view"] == "thumb"
                && state_of(b, &window, None)?["view"] == "detail",
            "only the named tab changes its view",
        )?;

        let reply = b.run.command(
            "action",
            json!({"window_id": window, "action": "view.hidden", "tab": background}),
        )?;
        refused(
            &reply,
            "'view.hidden' acts where focus is and takes no tab; nothing was run",
        )?;

        let reply = b.run.command(
            "action",
            json!({"window_id": window, "action": "tab.close", "tab": background}),
        )?;
        require(reply["result"] == "ok", format!("tab.close by id: {reply}"))?;
        b.settle("the named tab closes in its own pane", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "primary") == vec![primary_active]
                && ids(&p, "secondary") == vec![secondary])
        })?;
        require(
            focused(b)? == "Secondary",
            "closing a tab of the other pane leaves the focused pane",
        )?;
        let closed = format!("tab {background} is closed");
        let reply = b.run.command(
            "navigate",
            json!({"window_id": window, "path": text(&a), "tab": background}),
        )?;
        refused(&reply, &closed)?;
        refused(&snapshot(b, &window, Some(background))?, &closed)?;
        let reply = b.run.command(
            "set_view",
            json!({"window_id": window, "kind": "thumb", "tab": background}),
        )?;
        refused(&reply, &closed)?;
        require(
            state_of(b, &window, None)?["view"] == "detail",
            "a closed id reaches no other tab",
        )?;
        refused(
            &snapshot(b, &window, Some(999_999))?,
            "this window has no tab 999999",
        )?;

        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| Ok(focused(b)? == "Primary"))?;
        let s = state_of(b, &window, None)?;
        require(
            s["focused_pane"] == "primary"
                && s["tab"] == primary_active
                && s["cwd"] == text(&a).as_str()
                && s["view"] == "thumb",
            format!("a focus change shows in the snapshot's tab and pane: {s}"),
        )?;
        require(
            b.run.inspect()?["tabs"]["tabs"][0]["view"] == "Thumb",
            "the window applied the view to the named tab",
        )?;

        let reply = b.run.command(
            "action",
            json!({"window_id": window, "action": "tab.move-left", "tab": secondary}),
        )?;
        require(
            reply["result"] == "ok",
            format!("tab.move-left by id: {reply}"),
        )?;
        b.settle("the secondary's tab moves in, the secondary hides", |b| {
            let p = panes(b)?;
            Ok(!truthy(&p["split"]) && ids(&p, "primary") == vec![primary_active, secondary])
        })?;
        let reply = b.run.command(
            "action",
            json!({"window_id": window, "action": "tab.move-left", "tab": secondary}),
        )?;
        refused(
            &reply,
            "'tab.move-left' not run: it does not apply right now",
        )?;
        let s = state_of(b, &window, None)?;
        b.run.record("split-address", json!({"snapshot": s}))
    });
}
