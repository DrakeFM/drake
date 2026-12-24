//! The split view with real keys, clicks and drags: splitting and
//! unsplitting with the tabs' homes, the focused pane and its accent line,
//! the `F6` ring and spatial moves across both panes, and tab moves by key
//! and by drag. Run them with `cargo xtask test-wayland split`. Evidence is
//! kept at the printed path.

mod bindings_support;

use bindings_support::{
    chord, click_window, drag_window, drag_window_in, hover_window, move_pointer, pause,
    press_window, release_pointer, session, tap, Bindings, HeldPointer,
};
use harness::{json, require, truthy, Error, Result};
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

/// `Ctrl+P` on a single tab shows the secondary with a new tab on the
/// active tab's folder and focuses it; `Ctrl+P` from the secondary hides it, its tabs behind the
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
            primary.len() == 2 && primary.last().copied() == moved,
            format!("the secondary's tab comes behind the primary's: {p}"),
        )?;
        require(
            active_id(&p, "primary") == moved,
            format!("focus was in the secondary: its tab stays in view: {p}"),
        )?;
        require(
            p["primary"]["tabs"][1]["home"] == "Secondary",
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
            ids(&p, "primary").len() == 1 && active_id(&p, "primary") == primary_active,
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
        for _ in 0..3 {
            chord(&["ctrl"], "t")?;
        }
        b.settle("four tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 4))?;
        // Ctrl+P takes the active tab along: three tabs stay.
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

/// Whether every pane's notebook shows exactly the model's tabs, in its
/// order, with the model's active tab as the shown page; while its strip
/// shows, every page has its own strip entry, visible and mapped, naming
/// its folder, and no tab is wider than the cap. The accent line marks the
/// focused pane only.
fn widgets_match_model(p: &Value) -> std::result::Result<(), String> {
    let focused = p["focused"].as_str().unwrap_or_default().to_lowercase();
    for pane in ["primary", "secondary"] {
        if p[pane].is_null() {
            continue;
        }
        let model: Vec<Option<u64>> = ids(p, pane).into_iter().map(Some).collect();
        let pages: Vec<Option<u64>> = p[pane]["page_tabs"]
            .as_array()
            .map_or_else(Vec::new, |a| a.iter().map(Value::as_u64).collect());
        if pages != model {
            return Err(format!("{pane}: pages {pages:?}, model {model:?}"));
        }
        if p[pane]["current_page_tab"].as_u64() != active_id(p, pane) {
            return Err(format!(
                "{pane}: shown page {}, active tab {:?}",
                p[pane]["current_page_tab"],
                active_id(p, pane)
            ));
        }
        if truthy(&p[pane]["strip_shown"]) {
            for label in p[pane]["page_labels"].as_array().into_iter().flatten() {
                let ok = truthy(&label["own"])
                    && truthy(&label["visible"])
                    && truthy(&label["mapped"])
                    && label["text"] == label["title"];
                if !ok {
                    return Err(format!("{pane}: strip entry {label}"));
                }
            }
            if p[pane]["drawn_labels"].as_u64() != Some(model.len() as u64) {
                return Err(format!(
                    "{pane}: the strip draws {} entries for {} tabs",
                    p[pane]["drawn_labels"],
                    model.len()
                ));
            }
            let widths: Vec<i64> = p[pane]["tab_widths"]
                .as_array()
                .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_i64).collect());
            if widths.len() != model.len() || widths.iter().any(|w| *w > 180) {
                return Err(format!(
                    "{pane}: tab widths {widths:?} for {} tabs",
                    model.len()
                ));
            }
        }
        if truthy(&p[pane]["accent"]) != (pane == focused) {
            return Err(format!(
                "{pane}: accent {} with focus on {focused}",
                p[pane]["accent"]
            ));
        }
    }
    Ok(())
}

/// Settles until the widgets match the model, failing with the last
/// difference.
fn settle_widgets(b: &mut Bindings, what: &str) -> Result<Value> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        let p = panes(b)?;
        let last = match widgets_match_model(&p) {
            Ok(()) => return Ok(p),
            Err(e) => e,
        };
        if std::time::Instant::now() > deadline {
            b.run.record("widgets-differ", json!({"panes": p}))?;
            b.run.screenshot("widgets-differ")?;
            return Err(Error::Assertion(format!("{what}: {last}")));
        }
        pause(0.2);
    }
}

/// The tab with `id` in a pane's tab list.
fn tab_json<'a>(p: &'a Value, pane: &str, id: u64) -> Option<&'a Value> {
    p[pane]["tabs"]
        .as_array()?
        .iter()
        .find(|t| t["id"].as_u64() == Some(id))
}

/// A point on a pane's strip over the middle of its tab `index`.
fn tab_point(p: &Value, pane: &str, index: usize) -> (f64, f64) {
    let widths: Vec<f64> = p[pane]["tab_widths"]
        .as_array()
        .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_f64).collect());
    let left: f64 = widths.iter().take(index).sum();
    let own = widths.get(index).copied().unwrap_or(180.0);
    strip_point(p, pane, 32.0 + left + own / 2.0)
}

/// A tab dragged with the pointer onto the middle of the other pane's strip
/// moves there in the model and in the widgets alike: both notebooks show
/// exactly their pane's tabs, the moved tab is the target's active tab at
/// the drop position with its home there, its pane is focused and its width
/// stays capped.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_tab_drag_onto_strip_keeps_widgets_and_model_together() {
    session("split_drag_strip", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        for _ in 0..3 {
            chord(&["ctrl"], "t")?;
        }
        b.settle("four tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 4))?;
        // Ctrl+P takes the active tab along: three tabs stay.
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs in the secondary", |b| {
            Ok(ids(&panes(b)?, "secondary").len() == 2)
        })?;
        pause(0.6);
        let p = settle_widgets(b, "before the drag")?;
        b.run.record("before-drag", json!({"panes": p}))?;
        let moved = ids(&p, "primary")[1];
        let secondary_before = ids(&p, "secondary");
        let _pointer = HeldPointer::hold()?;

        // From the primary's middle tab onto the secondary's strip where
        // its first tab ends and its second begins.
        let from = tab_point(&p, "primary", 1);
        let first = p["secondary"]["tab_widths"][0].as_f64().unwrap_or(180.0);
        let to = strip_point(&p, "secondary", 32.0 + first - 4.0);
        drag_window(&mut b.run, from, to)?;
        b.settle_for(
            "the tab dropped on the other strip moves there",
            std::time::Duration::from_secs(5),
            |b| Ok(ids(&panes(b)?, "secondary").contains(&moved)),
        )?;
        let p = settle_widgets(b, "after the drag")?;
        b.run.screenshot("split-drag-strip")?;
        b.run.record("after-drag", json!({"panes": p}))?;
        require(
            !ids(&p, "primary").contains(&moved)
                && ids(&p, "secondary").len() == secondary_before.len() + 1
                && ids(&p, "secondary")[0] == secondary_before[0],
            format!("the tab went between the secondary's tabs: {p}"),
        )?;
        require(
            active_id(&p, "secondary") == Some(moved) && p["focused"] == "Secondary",
            format!("the moved tab is active and its pane focused: {p}"),
        )?;
        require(
            tab_json(&p, "secondary", moved).map(|t| t["home"].clone()) == Some(json!("Secondary")),
            format!("the moved tab's home is the secondary: {p}"),
        )
    });
}

/// Drags take each pane down to one tab and back to two: every strip shows
/// all its tabs with their own entries, visible, named and capped, and
/// matches the model.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_strip_hidden_by_a_drag_shows_every_tab_again() {
    session("split_drag_strip_hides", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        chord(&["ctrl"], "t")?;
        b.settle("three tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 3))?;
        // Ctrl+P takes the active tab along: two tabs stay.
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs in the secondary", |b| {
            Ok(ids(&panes(b)?, "secondary").len() == 2)
        })?;
        pause(0.6);
        let p = settle_widgets(b, "before the drags")?;
        b.run.record("before-drags", json!({"panes": p}))?;
        let _pointer = HeldPointer::hold()?;

        // Each round drags one tab across onto the other pane's strip (or
        // its list while that strip is hidden), so the panes go 2|2, 3|1,
        // 2|2, 1|3, 2|2: each strip hides once and shows again.
        let rounds = [
            ("secondary", "primary"),
            ("primary", "secondary"),
            ("primary", "secondary"),
            ("secondary", "primary"),
        ];
        for (round, (from_pane, to_pane)) in rounds.iter().enumerate() {
            let p = panes(b)?;
            // The first tab, which is not the active one: the press shows it
            // before the drag begins, as a hand drag of a background tab does.
            let from_ids = ids(&p, from_pane);
            let index = 0;
            let moved = from_ids[index];
            let from = tab_point(&p, from_pane, index);
            let to = if truthy(&p[*to_pane]["strip_shown"]) {
                let widths: f64 = p[*to_pane]["tab_widths"]
                    .as_array()
                    .map_or(0.0, |a| a.iter().filter_map(Value::as_f64).sum());
                strip_point(&p, to_pane, 32.0 + widths + 40.0)
            } else {
                list_point(&p, to_pane)
            };
            let mut landed = false;
            for _ in 0..2 {
                pause(1.0);
                drag_window(&mut b.run, from, to)?;
                landed = b
                    .settle_for(
                        "the dragged tab moves",
                        std::time::Duration::from_secs(4),
                        |b| Ok(ids(&panes(b)?, to_pane).contains(&moved)),
                    )
                    .is_ok();
                if landed {
                    break;
                }
            }
            require(
                landed,
                format!("round {round}: tab {moved} reached the {to_pane}"),
            )?;
            let p = settle_widgets(b, &format!("round {round}, {from_pane} to {to_pane}"))?;
            b.run
                .record(&format!("round-{round}"), json!({"panes": p}))?;
            require(
                active_id(&p, to_pane) == Some(moved),
                format!("round {round}: the moved tab is active: {p}"),
            )?;
        }
        b.run.screenshot("split-drag-strip-hides")?;
        Ok(())
    });
}

/// The hand-test sequence: the primary's active tab dragged onto the
/// single-tab secondary leaves the primary one tab, its strip kept beside
/// the secondary's; the secondary's other tab, clicked and then dragged
/// back, shows in the primary's strip next to the first.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_drag_back_into_a_single_tab_pane_shows_both_entries() {
    session("split_drag_back", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        chord(&["ctrl"], "t")?;
        b.settle("three tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 3))?;
        // Ctrl+P takes the active tab along: two tabs stay.
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        pause(0.6);
        let p = settle_widgets(b, "before the drags")?;
        let _pointer = HeldPointer::hold()?;
        let first = ids(&p, "primary")[0];
        let moved = ids(&p, "primary")[1];
        let from = tab_point(&p, "primary", 1);
        drag_window(&mut b.run, from, list_point(&p, "secondary"))?;
        b.settle_for(
            "the primary's active tab reaches the secondary",
            std::time::Duration::from_secs(5),
            |b| Ok(ids(&panes(b)?, "secondary").contains(&moved)),
        )?;
        let p = settle_widgets(b, "after the first drag")?;
        b.run.record("first-drag", json!({"panes": p}))?;
        require(
            ids(&p, "primary") == [first] && truthy(&p["primary"]["strip_shown"]),
            format!(
                "the primary is down to one tab and keeps its strip beside the secondary's: {p}"
            ),
        )?;

        // Click the secondary's other tab, then drag it to the primary.
        let back = ids(&p, "secondary")[0];
        let at = tab_point(&p, "secondary", 0);
        click_window(&mut b.run, at.0, at.1)?;
        b.settle("the clicked tab shows", |b| {
            Ok(active_id(&panes(b)?, "secondary") == Some(back))
        })?;
        pause(0.8);
        let p = panes(b)?;
        drag_window(
            &mut b.run,
            tab_point(&p, "secondary", 0),
            list_point(&p, "primary"),
        )?;
        b.settle_for(
            "the clicked tab reaches the primary",
            std::time::Duration::from_secs(5),
            |b| Ok(ids(&panes(b)?, "primary").contains(&back)),
        )?;
        let p = settle_widgets(b, "after the drag back")?;
        b.run.screenshot("split-drag-back")?;
        b.run.record("drag-back", json!({"panes": p}))?;
        require(
            ids(&p, "primary") == [first, back],
            format!("the primary holds its first tab and the dragged one: {p}"),
        )
    });
}

/// A tab drag released where nothing takes a tab (the header bar), or on
/// its own pane's list, changes nothing, and the strip it came from goes on
/// drawing every tab, the dragged one included.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_tab_drag_released_nowhere_keeps_every_tab_drawn() {
    session("split_drag_nowhere", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        for _ in 0..3 {
            chord(&["ctrl"], "t")?;
        }
        b.settle("four tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 4))?;
        // Ctrl+P takes the active tab along: three tabs stay.
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        pause(0.6);
        let p = settle_widgets(b, "before the drag")?;
        let before = ids(&p, "primary");
        let _pointer = HeldPointer::hold()?;
        let from = tab_point(&p, "primary", 1);
        let nowhere = (from.0, 8.0);
        drag_window(&mut b.run, from, nowhere)?;
        pause(1.0);
        let p = settle_widgets(b, "after the drag released on the header bar")?;
        b.run.record("released", json!({"panes": p}))?;
        require(
            ids(&p, "primary") == before,
            format!("a drag released on the header bar moves nothing: {p}"),
        )?;
        let at = tab_point(&p, "primary", 0);
        click_window(&mut b.run, at.0, at.1)?;
        b.settle("the clicked tab shows", |b| {
            Ok(active_id(&panes(b)?, "primary") == Some(before[0]))
        })?;
        let p = settle_widgets(b, "after a click on another tab")?;
        let from = tab_point(&p, "primary", 1);
        drag_window(&mut b.run, from, list_point(&p, "primary"))?;
        pause(1.0);
        let p = settle_widgets(b, "after a drag onto its own list")?;
        require(
            ids(&p, "primary") == before,
            format!("a drag onto its own list moves nothing: {p}"),
        )?;
        b.run.screenshot("split-drag-nowhere")?;
        b.run.record("clicked", json!({"panes": p}))
    });
}

/// A tab drag released outside the window, where no surface takes it,
/// ends at once: the strip it came from draws every tab again without the
/// pointer coming back over it, no tab moves and no window opens. That
/// holds for a drag that leaves the window on its way and for a pressed tab
/// whose pointer jumps outside in one move.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_tab_drag_released_outside_the_window_ends_at_once() {
    session("split_drag_outside", "shallow", |b| {
        let a = b.run.a.clone();
        // Narrower than the output, so there is desktop left of the window.
        b.run.set_window_size(1000, 700)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        for _ in 0..2 {
            chord(&["ctrl"], "t")?;
        }
        b.settle("three tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 3))?;
        pause(0.6);
        let windows = b.run.inspect()?["windows"].clone();
        let _pointer = HeldPointer::hold()?;
        for (steps, how) in [(16, "leaving the window"), (1, "jumping outside")] {
            let p = settle_widgets(b, &format!("before the drag {how}"))?;
            let before = ids(&p, "primary");
            let from = tab_point(&p, "primary", 1);
            let outside = (-150.0, from.1 + 200.0);
            drag_window_in(&mut b.run, from, outside, steps)?;
            // The pointer stays outside: nothing hovers the strip back to life.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            let p = loop {
                let p = panes(b)?;
                if widgets_match_model(&p).is_ok() || std::time::Instant::now() > deadline {
                    break p;
                }
                pause(0.1);
            };
            b.run.record(
                &format!("released-outside-{steps}"),
                json!({"how": how, "panes": p}),
            )?;
            if let Err(e) = widgets_match_model(&p) {
                b.run.screenshot(&format!("split-drag-outside-{steps}"))?;
                return Err(Error::Assertion(format!(
                    "a drag {how}: the strip draws every tab after the drop outside: {e}"
                )));
            }
            require(
                ids(&p, "primary") == before && active_id(&p, "primary") == Some(before[1]),
                format!("a drag {how}: a drop outside moves nothing, the pressed tab shows: {p}"),
            )?;
            require(
                b.run.inspect()?["windows"] == windows,
                format!("a drag {how}: a drop outside opens no window"),
            )?;
        }
        Ok(())
    });
}

/// A tab dragged along its own strip reorders it: the model takes the new
/// order and the notebook shows it, the dragged tab still active.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_tab_drag_within_its_strip_reorders() {
    session("split_drag_reorder", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        chord(&["ctrl"], "t")?;
        b.settle("three tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 3))?;
        pause(0.6);
        let p = settle_widgets(b, "before the drag")?;
        let before = ids(&p, "primary");
        let _pointer = HeldPointer::hold()?;
        let from = tab_point(&p, "primary", 0);
        let to = tab_point(&p, "primary", 2);
        drag_window(&mut b.run, from, (to.0 + 40.0, to.1))?;
        b.settle_for(
            "the first tab goes to the end",
            std::time::Duration::from_secs(4),
            |b| Ok(ids(&panes(b)?, "primary").last() == Some(&before[0])),
        )?;
        let p = settle_widgets(b, "after the reorder")?;
        b.run.record("reordered", json!({"panes": p}))?;
        require(
            ids(&p, "primary") == [before[1], before[2], before[0]]
                && active_id(&p, "primary") == Some(before[0]),
            format!("the dragged tab is last and active: {p}"),
        )
    });
}

/// `Ctrl+P` on a single pane with two tabs moves the active tab into the
/// new secondary, which becomes its home; the primary shows its neighbour
/// and focus follows. Hidden and shown again, the secondary brings that tab
/// back and the primary's active tab stays. With one tab, `Ctrl+P` opens
/// the secondary with a new tab.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_ctrl_p_takes_the_active_tab_along() {
    session("split_takes_tab", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "p")?;
        b.settle("one tab splits with a new tab", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"])
                && ids(&p, "primary").len() == 1
                && ids(&p, "secondary").len() == 1)
        })?;
        chord(&["ctrl"], "p")?;
        b.settle("unsplit", |b| Ok(!split(b)?))?;
        // The returning tab comes back; nothing else moves.
        let before = ids(&panes(b)?, "primary");
        chord(&["ctrl"], "p")?;
        b.settle("the waiting tab returns", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"]) && ids(&p, "secondary") == [before[1]])
        })?;
        chord(&["ctrl"], "p")?;
        b.settle("unsplit again", |b| Ok(!split(b)?))?;
        // Close the waiting tab so none is left: Ctrl+W on it.
        let p = panes(b)?;
        require(
            active_id(&p, "primary") == Some(before[1]),
            format!("the secondary's tab is shown after the unsplit: {p}"),
        )?;
        chord(&["ctrl"], "w")?;
        b.settle(
            "one tab left",
            |b| Ok(ids(&panes(b)?, "primary").len() == 1),
        )?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs, none waiting", |b| {
            Ok(ids(&panes(b)?, "primary").len() == 2)
        })?;
        let p = panes(b)?;
        let (first, active) = (ids(&p, "primary")[0], active_id(&p, "primary"));
        require(active != Some(first), format!("the new tab is active: {p}"))?;
        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P takes the active tab along", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"])
                && ids(&p, "primary") == [first]
                && ids(&p, "secondary")
                    .iter()
                    .map(|i| Some(*i))
                    .collect::<Vec<_>>()
                    == [active])
        })?;
        let p = settle_widgets(b, "after the split")?;
        b.run.record("takes-tab", json!({"panes": p}))?;
        require(
            p["focused"] == "Secondary"
                && active
                    .and_then(|id| tab_json(&p, "secondary", id))
                    .map(|t| t["home"].clone())
                    == Some(json!("Secondary")),
            format!("focus and home follow the tab: {p}"),
        )
    });
}

/// While split, both panes show a strip or neither does: two one-tab panes
/// show none; a second tab in one pane shows both strips, the one-tab pane's
/// with its single tab and the accent line only on the focused pane; closing
/// that tab hides both again; unsplit, the single pane follows the one-tab
/// rule.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_strips_show_together() {
    session("split_strips_together", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "p")?;
        b.settle("two one-tab panes", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"]) && ids(&p, "secondary").len() == 1)
        })?;
        pause(0.4);
        let p = settle_widgets(b, "two one-tab panes")?;
        require(
            !truthy(&p["primary"]["strip_shown"]) && !truthy(&p["secondary"]["strip_shown"]),
            format!("two one-tab panes show no strip: {p}"),
        )?;
        chord(&["ctrl"], "t")?;
        b.settle("a second tab in the secondary shows both strips", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "secondary").len() == 2
                && truthy(&p["primary"]["strip_shown"])
                && truthy(&p["secondary"]["strip_shown"]))
        })?;
        let p = settle_widgets(b, "both strips")?;
        b.run.screenshot("split-strips-together")?;
        b.run.record("both-strips", json!({"panes": p}))?;
        require(
            p["primary"]["drawn_labels"] == 1
                && truthy(&p["secondary"]["accent"])
                && !truthy(&p["primary"]["accent"]),
            format!("the primary's strip draws its one tab, the accent marks the secondary: {p}"),
        )?;
        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| Ok(focused(b)? == "Primary"))?;
        let p = settle_widgets(b, "focus in the one-tab pane")?;
        require(
            truthy(&p["primary"]["accent"]),
            format!("the one-tab pane's strip carries the accent when focused: {p}"),
        )?;
        tap("F6")?;
        b.settle("focus back in the secondary", |b| {
            Ok(focused(b)? == "Secondary")
        })?;
        chord(&["ctrl"], "w")?;
        b.settle("closing that tab hides both strips", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "secondary").len() == 1
                && !truthy(&p["primary"]["strip_shown"])
                && !truthy(&p["secondary"]["strip_shown"]))
        })?;
        chord(&["ctrl"], "t")?;
        b.settle("both strips again", |b| {
            Ok(truthy(&panes(b)?["primary"]["strip_shown"]))
        })?;
        chord(&["ctrl"], "w")?;
        chord(&["ctrl"], "p")?;
        b.settle("unsplit", |b| Ok(!split(b)?))?;
        let p = settle_widgets(b, "unsplit")?;
        require(
            truthy(&p["primary"]["strip_shown"]) == (ids(&p, "primary").len() > 1),
            format!("unsplit, the one-tab rule holds: {p}"),
        )
    });
}

/// `Alt+Shift+Right` on the primary's only tab while split merges the
/// panes: the secondary hides, its tabs behind that tab in their order with
/// their home kept, the tab stays active and focus is in the primary's
/// list; `Ctrl+P` brings the secondary back with its tabs.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_moving_the_primarys_only_tab_right_merges_the_panes() {
    session("split_merge_right", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs in the secondary", |b| {
            Ok(ids(&panes(b)?, "secondary").len() == 2)
        })?;
        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| Ok(focused(b)? == "Primary"))?;
        let p = panes(b)?;
        let only = ids(&p, "primary");
        let secondary = ids(&p, "secondary");
        chord(&["alt", "shift"], "Right")?;
        b.settle("the panes merge", |b| Ok(!split(b)?))?;
        let p = settle_widgets(b, "merged")?;
        b.run.record("merged", json!({"panes": p}))?;
        let mut expected = only.clone();
        expected.extend(&secondary);
        require(
            ids(&p, "primary") == expected && active_id(&p, "primary") == only.first().copied(),
            format!("the primary's tab first and active, the secondary's behind it: {p}"),
        )?;
        require(
            p["primary"]["tabs"][1]["home"] == "Secondary"
                && p["primary"]["tabs"][2]["home"] == "Secondary",
            format!("the secondary's tabs keep their home: {p}"),
        )?;
        b.settle("focus in the primary's list", |b| {
            Ok(b.key("focus_region")? == "file-view" && focused(b)? == "Primary")
        })?;
        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P brings the secondary back with its tabs", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"])
                && ids(&p, "secondary") == secondary
                && ids(&p, "primary") == only)
        })
    });
}

/// In Deep Drake `Ctrl+Alt+Arrow` moves between regions as `Ctrl+Arrow`
/// does: right from the left pane is the right pane, and back.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_ctrl_alt_arrows_move_between_panes() {
    session("split_ctrl_alt", "normal", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "p")?;
        b.settle("split, the secondary focused", |b| {
            Ok(focused(b)? == "Secondary")
        })?;
        chord(&["ctrl", "alt"], "Left")?;
        b.settle("Ctrl+Alt+Left lands in the primary", |b| {
            Ok(focused(b)? == "Primary" && b.key("focus_region")? == "file-view")
        })?;
        chord(&["ctrl", "alt"], "Right")?;
        b.settle("Ctrl+Alt+Right lands in the secondary", |b| {
            Ok(focused(b)? == "Secondary" && b.key("focus_region")? == "file-view-secondary")
        })
    });
}

/// `Ctrl+P` on a wide window, also when a tab comes back to the secondary
/// with the columns it had at the full width, never changes the sidebar's
/// visibility in any painted frame, and the secondary's first painted width
/// is already its share of the split.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_ctrl_p_keeps_the_sidebar_and_starts_at_its_share() {
    session("split_ctrl_p_layout", "normal", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        pause(0.6);
        // A tab whose home is the secondary, last laid out at the full width.
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        chord(&["ctrl"], "p")?;
        b.settle("unsplit, the secondary's tab shown", |b| Ok(!split(b)?))?;
        pause(1.0);
        for round in 0..2 {
            let before = panes(b)?["layout_frame_count"].as_u64().unwrap_or(0);
            require(
                !truthy(&b.key("sidebar_hidden")?),
                "the sidebar shows before Ctrl+P",
            )?;
            chord(&["ctrl"], "p")?;
            b.settle("split", split)?;
            pause(1.5);
            let p = panes(b)?;
            let frames: Vec<&Value> = p["layout_frames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| f["n"].as_u64() > Some(before))
                .collect();
            b.run
                .record(&format!("frames-{round}"), json!({"frames": frames}))?;
            require(!frames.is_empty(), "frames were recorded")?;
            require(
                frames.iter().all(|f| truthy(&f["sidebar_shown"])),
                format!("round {round}: the sidebar shows in every frame: {frames:?}"),
            )?;
            let first = frames
                .iter()
                .find(|f| f["secondary"].as_i64() > Some(0))
                .ok_or_else(|| Error::Assertion("no frame shows the secondary".into()))?;
            let (left, right) = (
                first["primary"].as_i64().unwrap_or(0),
                first["secondary"].as_i64().unwrap_or(0),
            );
            require(
                (left - right).abs() <= (left + right) / 20,
                format!("round {round}: the secondary's first frame is its share: {first}"),
            )?;
            chord(&["ctrl"], "p")?;
            b.settle("unsplit", |b| Ok(!split(b)?))?;
            pause(1.0);
        }
        Ok(())
    });
}

/// After a merge by `Alt+Shift+Right`, `Ctrl+P` gives the returning
/// secondary its share: the primary's strip, laid out at the full width,
/// does not hold the primary at that width, in the first painted frame or
/// later.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_after_a_merge_ctrl_p_gives_the_secondary_its_share() {
    session("split_merge_share", "normal", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        for _ in 0..2 {
            chord(&["ctrl"], "t")?;
        }
        b.settle("three tabs in the secondary", |b| {
            Ok(ids(&panes(b)?, "secondary").len() == 3)
        })?;
        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| Ok(focused(b)? == "Primary"))?;
        chord(&["alt", "shift"], "Right")?;
        b.settle("the panes merge", |b| Ok(!split(b)?))?;
        pause(1.0);
        let before = panes(b)?["layout_frame_count"].as_u64().unwrap_or(0);
        chord(&["ctrl"], "p")?;
        b.settle("the secondary comes back with its tabs", |b| {
            Ok(ids(&panes(b)?, "secondary").len() == 3)
        })?;
        pause(1.5);
        let p = settle_widgets(b, "after Ctrl+P")?;
        let frames: Vec<&Value> = p["layout_frames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["n"].as_u64() > Some(before) && f["secondary"].as_i64() > Some(0))
            .collect();
        b.run
            .record("share-frames", json!({"frames": frames, "panes": p}))?;
        let share = |f: &Value| {
            let (left, right) = (
                f["primary"].as_i64().unwrap_or(0),
                f["secondary"].as_i64().unwrap_or(0),
            );
            (left - right).abs() <= (left + right) / 20
        };
        require(!frames.is_empty(), "frames show the secondary")?;
        require(
            frames.iter().all(|f| share(f)),
            format!("every frame splits at the share: {frames:?}"),
        )
    });
}

/// A strip with more tabs than fit scrolls; the tabs scrolled out of view
/// are not taken for undrawn ones: opening, switching and closing tabs in
/// an overflowing strip logs no "strip does not show every tab".
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_overflowing_strip_raises_no_warning() {
    session("split_strip_overflow", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| Ok(focused(b)? == "Primary"))?;
        for _ in 0..29 {
            chord(&["ctrl"], "t")?;
        }
        b.settle("thirty tabs in the primary", |b| {
            Ok(ids(&panes(b)?, "primary").len() == 30)
        })?;
        for _ in 0..4 {
            chord(&["ctrl"], "Tab")?;
        }
        chord(&["ctrl"], "w")?;
        pause(1.5);
        let p = panes(b)?;
        b.run.record("overflow", json!({"panes": p}))?;
        let shown = p["primary"]["tab_widths"].as_array().map_or(0, Vec::len);
        require(
            shown > 0 && shown < ids(&p, "primary").len(),
            format!("the strip overflows: {shown} tabs in view: {p}"),
        )?;
        require(
            p["strip_warnings"] == 0,
            format!("no strip warning: {}", p["strip_warnings"]),
        )
    });
}

fn preview_open(b: &mut Bindings) -> Result<bool> {
    Ok(truthy(&b.key("preview_visible")?))
}

/// The painted frames after frame `after`.
fn frames_after(p: &Value, after: u64) -> Vec<Value> {
    p["layout_frames"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["n"].as_u64() > Some(after))
        .cloned()
        .collect()
}

/// Whether the secondary, once painted, stays painted in `frames`.
fn secondary_never_withdrawn(frames: &[Value]) -> bool {
    let shown: Vec<bool> = frames
        .iter()
        .map(|f| f["secondary"].as_i64() > Some(0))
        .collect();
    shown.windows(2).all(|w| !w[0] || w[1])
}

/// Whether the secondary is painted in none of `frames`.
fn secondary_never_painted(frames: &[Value]) -> bool {
    frames.iter().all(|f| f["secondary"].as_i64() <= Some(0))
}

/// In a window too narrow for two panes beside the preview the last
/// explicit action wins, every time: `Ctrl+P` folds the preview and shows
/// the secondary, `F3` folds the secondary and shows the preview, and back
/// again; no frame paints the secondary only to take it away, and none
/// paints it while the preview wins. Closing the preview brings a folded
/// secondary back; hiding the secondary brings a folded preview back.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_last_explicit_action_wins_over_the_preview() {
    session("split_vs_preview", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1300, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        tap("F3")?;
        b.settle("the preview opens", preview_open)?;
        pause(1.0);
        for round in 0..2 {
            let before = panes(b)?["layout_frame_count"].as_u64().unwrap_or(0);
            chord(&["ctrl"], "p")?;
            b.settle("Ctrl+P: the secondary shows, the preview folds", |b| {
                let p = panes(b)?;
                Ok(truthy(&p["split"]) && !preview_open(b)? && truthy(&p["preview_folded"]))
            })?;
            pause(1.2);
            let p = panes(b)?;
            require(
                truthy(&p["split"]) && !preview_open(b)?,
                format!("round {round}: the split stays: {p}"),
            )?;
            let frames = frames_after(&p, before);
            b.run
                .record(&format!("ctrl-p-{round}"), json!({"frames": frames}))?;
            require(
                secondary_never_withdrawn(&frames),
                format!("round {round}: Ctrl+P never withdraws the secondary: {frames:?}"),
            )?;

            let before = p["layout_frame_count"].as_u64().unwrap_or(0);
            tap("F3")?;
            b.settle("F3: the preview shows, the secondary folds", |b| {
                let p = panes(b)?;
                Ok(!truthy(&p["split"]) && truthy(&p["folded"]) && preview_open(b)?)
            })?;
            pause(1.2);
            let p = panes(b)?;
            require(
                !truthy(&p["split"]) && preview_open(b)?,
                format!("round {round}: the preview stays: {p}"),
            )?;
            let frames = frames_after(&p, before);
            b.run
                .record(&format!("f3-{round}"), json!({"frames": frames}))?;
            let last_two_panes = frames
                .iter()
                .rposition(|f| f["secondary"].as_i64() > Some(0));
            require(
                last_two_panes.is_none_or(|i| secondary_never_painted(&frames[i + 1..])),
                format!("round {round}: F3 never shows the secondary again: {frames:?}"),
            )?;
        }
        // Closing the preview brings the folded secondary back.
        tap("F3")?;
        b.settle("closing the preview brings the secondary back", |b| {
            Ok(truthy(&panes(b)?["split"]) && !preview_open(b)?)
        })?;
        // A Ctrl+P fold of the preview, then hiding the secondary, brings the
        // preview back.
        tap("F3")?;
        b.settle("the preview wins again", |b| {
            Ok(preview_open(b)? && !split(b)?)
        })?;
        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P wins again", |b| Ok(split(b)? && !preview_open(b)?))?;
        pause(1.0);
        chord(&["ctrl"], "p")?;
        b.settle("hiding the secondary brings the preview back", |b| {
            Ok(!split(b)? && preview_open(b)?)
        })
    });
}

/// `Ctrl+P` in a window too narrow for two panes even without the preview
/// shows nothing and says so; no frame paints the secondary.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_too_narrow_for_two_panes_is_refused_with_a_message() {
    session("split_too_narrow", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(900, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        pause(1.0);
        let before = panes(b)?["layout_frame_count"].as_u64().unwrap_or(0);
        chord(&["ctrl"], "p")?;
        b.settle("the refusal is shown", |b| {
            Ok(b.key("status_text")?
                .as_str()
                .unwrap_or_default()
                .contains("too narrow for two panes"))
        })?;
        pause(1.0);
        let p = panes(b)?;
        let frames = frames_after(&p, before);
        b.run
            .record("refused", json!({"panes": p, "frames": frames}))?;
        require(!truthy(&p["split"]), format!("no split: {p}"))?;
        require(
            secondary_never_painted(&frames),
            format!("the secondary is never painted: {frames:?}"),
        )
    });
}

/// A narrow tab other than the active one drops its close button from the
/// layout: at the narrowest it still shows two letters and the ellipsis
/// instead of the ellipsis alone; the active tab keeps its close button
/// and as many letters.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_narrow_tabs_keep_letters_beside_the_ellipsis() {
    session("split_narrow_tabs", "shallow", |b| {
        let a = b.run.a.clone();
        let long = a.join("Documents archive");
        std::fs::create_dir_all(&long)?;
        std::fs::write(long.join("notes.txt"), "notes\n")?;
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&long)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "p")?;
        b.settle("split", split)?;
        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| Ok(focused(b)? == "Primary"))?;
        for _ in 0..24 {
            chord(&["ctrl"], "t")?;
        }
        b.settle("25 tabs in the primary", |b| {
            Ok(ids(&panes(b)?, "primary").len() == 25)
        })?;
        pause(1.5);
        let p = panes(b)?;
        b.run.screenshot("split-narrow-tabs")?;
        b.run.record("narrow-tabs", json!({"panes": p}))?;
        let active = active_id(&p, "primary");
        let labels: Vec<&Value> = p["primary"]["page_labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|l| truthy(&l["mapped"]))
            .collect();
        let others: Vec<&&Value> = labels
            .iter()
            .filter(|l| l["tab"].as_u64() != active)
            .collect();
        require(!others.is_empty(), format!("background tabs in view: {p}"))?;
        for l in &others {
            let fits = l["label_width"].as_i64().unwrap_or(0)
                >= l["two_chars_px"].as_i64().unwrap_or(i64::MAX);
            require(
                l["close_visible"] == false && fits,
                format!("a narrow background tab keeps two letters and drops its close: {l}"),
            )?;
        }
        let own = labels
            .iter()
            .find(|l| l["tab"].as_u64() == active)
            .ok_or_else(|| Error::Assertion(format!("the active tab is in view: {p}")))?;
        let fits = own["label_width"].as_i64().unwrap_or(0)
            >= own["two_chars_px"].as_i64().unwrap_or(i64::MAX);
        require(
            own["close_visible"] == true && fits,
            format!("the active tab keeps its close and two letters: {own}"),
        )
    });
}

/// A folded secondary whose tabs were all closed meanwhile does not come
/// back when there is room again: no pane opens with a fresh tab.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_folded_secondary_without_tabs_stays_hidden() {
    session("split_fold_forgotten", "shallow", |b| {
        let limit = wide_split(b)?;
        let width = |px: i64| u64::try_from(px).unwrap_or(0);
        b.run.set_window_size(width(limit - 40), 700)?;
        b.settle_for(
            "the secondary folds",
            std::time::Duration::from_secs(8),
            |b| {
                let (split, folded, ..) = fold_state(b)?;
                Ok(!split && folded)
            },
        )?;
        // Close every tab whose home is the secondary.
        for _ in 0..4 {
            let p = panes(b)?;
            let waiting: Vec<u64> = p["primary"]["tabs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| t["home"] == "Secondary")
                .filter_map(|t| t["id"].as_u64())
                .collect();
            let Some(&first) = waiting.first() else {
                break;
            };
            for _ in 0..4 {
                if active_id(&panes(b)?, "primary") == Some(first) {
                    break;
                }
                chord(&["ctrl"], "Tab")?;
                pause(0.3);
            }
            require(
                active_id(&panes(b)?, "primary") == Some(first),
                "the waiting tab shows",
            )?;
            chord(&["ctrl"], "w")?;
            b.settle("the waiting tab closes", |b| {
                Ok(!ids(&panes(b)?, "primary").contains(&first))
            })?;
        }
        b.run.set_window_size(1600, 700)?;
        pause(2.0);
        let p = panes(b)?;
        b.run.record("forgotten", json!({"panes": p}))?;
        require(
            !truthy(&p["split"]) && !truthy(&p["folded"]),
            format!("no secondary comes back without tabs: {p}"),
        )
    });
}

/// The strip's scroll arrows paint no background of the base theme in any
/// preset: at rest they paint the strip's own background, and hovered the
/// theme's raised hover colour, never the base theme's translucent white.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_strip_arrows_follow_the_theme() {
    session("split_strip_arrows", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.set_window_size(1600, 800)?;
        b.run.goto(&a)?;
        b.focus_file_view()?;
        for _ in 0..29 {
            chord(&["ctrl"], "t")?;
        }
        b.settle(
            "thirty tabs",
            |b| Ok(ids(&panes(b)?, "primary").len() == 30),
        )?;
        let themes = b
            .config
            .parent()
            .map(|p| p.join("themes"))
            .ok_or_else(|| Error::Assertion("no config folder".into()))?;
        std::fs::create_dir_all(&themes)?;
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../drake/themes");
        let _pointer = HeldPointer::hold()?;
        for preset in ["dark", "light", "nord"] {
            std::fs::copy(
                source.join(format!("{preset}.toml")),
                themes.join(format!("{preset}.toml")),
            )?;
            b.write_config(&format!("[theme]\npreset = \"{preset}\"\n"))?;
            pause(1.5);
            hover_window(&mut b.run, (5.0, 400.0))?;
            pause(0.5);
            let p = panes(b)?;
            let arrows = p["primary"]["arrows"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            require(
                arrows.len() == 2,
                format!("{preset}: two scroll arrows: {arrows:?}"),
            )?;
            let strip = p["primary"]["strip_bg"].clone();
            for arrow in &arrows {
                // The first colour is the arrow's background; the strip's
                // bottom line follows it.
                let same = arrow["colors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(1)
                    .all(|c| {
                        (0..4).all(|i| {
                            (c[i].as_f64().unwrap_or(-1.0) - strip[i].as_f64().unwrap_or(-2.0))
                                .abs()
                                < 0.01
                        })
                    });
                require(
                    same,
                    format!(
                        "{preset}: an arrow at rest paints the strip's background {strip}: {arrow}"
                    ),
                )?;
            }
            for arrow in &arrows {
                let r = &arrow["bounds"];
                let rect = &p["primary"]["rect"];
                let at = |v: &Value, i: usize| v[i].as_f64().unwrap_or(0.0);
                let x = at(rect, 0) + at(r, 0) + at(r, 2) / 2.0;
                let y = at(rect, 1) + at(r, 1) + at(r, 3) / 2.0;
                hover_window(&mut b.run, (x, y))?;
                pause(0.5);
                let p = panes(b)?;
                let hovered: Vec<Value> = p["primary"]["arrows"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                b.run
                    .record(&format!("arrows-{preset}"), json!({"arrows": hovered}))?;
                let white = hovered.iter().any(|a| {
                    a["colors"].as_array().into_iter().flatten().any(|c| {
                        let v = |i: usize| c[i].as_f64().unwrap_or(0.0);
                        v(0) > 0.95 && v(1) > 0.95 && v(2) > 0.95 && v(3) < 0.99
                    })
                });
                require(
                    !white,
                    format!("{preset}: a hovered arrow paints no translucent white: {hovered:?}"),
                )?;
            }
            b.run.screenshot(&format!("strip-arrows-{preset}"))?;
            hover_window(&mut b.run, (5.0, 400.0))?;
        }
        Ok(())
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

/// A secondary that comes back by itself leaves the focused pane and
/// keyboard focus where they are: with focus in the primary it stays
/// there, and with focus in the secondary when it folded, focus landed in
/// the primary and stays there when the secondary returns. `Ctrl+P` still
/// gives the secondary focus.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_unfolding_leaves_keyboard_focus_where_it_is() {
    session("split_unfold_focus", "shallow", |b| {
        let limit = wide_split(b)?;
        let width = |px: i64| u64::try_from(px).unwrap_or(0);
        let fold = |b: &mut Bindings| -> Result<()> {
            b.run.set_window_size(width(limit - 40), 700)?;
            b.settle_for(
                "the secondary folds below the limit",
                std::time::Duration::from_secs(8),
                |b| {
                    let (split, folded, ..) = fold_state(b)?;
                    Ok(!split && folded)
                },
            )
        };
        let unfold = |b: &mut Bindings| -> Result<()> {
            b.run.set_window_size(width(limit + 160), 700)?;
            b.settle_for(
                "a clearly wider window brings the secondary back",
                std::time::Duration::from_secs(8),
                |b| fold_state(b).map(|(split, ..)| split),
            )?;
            pause(1.0);
            Ok(())
        };
        let in_primary = |b: &mut Bindings, what: &str| -> Result<()> {
            let region = b.key("focus_region")?;
            let pane = focused(b)?;
            b.run
                .record(what, json!({"focus_region": region, "focused": pane}))?;
            require(
                region == "file-view" && pane == "Primary",
                format!("{what}: focus stays in the primary, not {region} / {pane}"),
            )
        };

        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| {
            Ok(focused(b)? == "Primary" && b.key("focus_region")? == "file-view")
        })?;
        fold(b)?;
        in_primary(b, "folded from the primary")?;
        unfold(b)?;
        in_primary(b, "back with focus in the primary")?;

        tap("F6")?;
        b.settle("focus in the secondary", |b| {
            Ok(focused(b)? == "Secondary" && b.key("focus_region")? == "file-view-secondary")
        })?;
        fold(b)?;
        b.settle("focus lands in the primary as the secondary folds", |b| {
            Ok(focused(b)? == "Primary" && b.key("focus_region")? == "file-view")
        })?;
        unfold(b)?;
        in_primary(b, "back after folding from the secondary")?;

        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P hides the secondary", |b| Ok(!split(b)?))?;
        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P shows it and gives it focus", |b| {
            Ok(split(b)?
                && focused(b)? == "Secondary"
                && b.key("focus_region")? == "file-view-secondary")
        })?;
        let (_, _, steps, ..) = fold_state(b)?;
        b.run.record("split-unfold-focus", json!({"folds": steps}))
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

/// A preview divider dragged by the user folds and unfolds the secondary
/// while the button is still down, once the divider rests for the time the
/// sidebar waits too: the panes give way when the preview leaves them too
/// little room, and come back with the slack once it is dragged back. The
/// layout frames of the whole drag are kept as evidence.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_preview_divider_drag_folds_and_unfolds_the_secondary_live() {
    session("split_divider_live", "shallow", |b| {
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
        let (split, _, steps, need, avail) = fold_state(b)?;
        require(
            split && steps.is_empty(),
            format!("the preview opens beside both panes: {steps:?}"),
        )?;
        let handle = b.key("preview_handle")?;
        let at = (
            handle["x"].as_f64().unwrap_or(0.0),
            handle["y"].as_f64().unwrap_or(0.0),
        );
        let frames_before = panes(b)?["layout_frame_count"].as_u64().unwrap_or(0);
        let _pointer = HeldPointer::hold()?;
        press_window(&mut b.run, at)?;
        // Moves closer together than the divider's settle time: one drag.
        #[allow(clippy::cast_precision_loss)]
        let squeeze = (avail - need + 80) as f64;
        move_pointer((-squeeze, 0.0), 12, 0.03)?;
        // A hand on a mouse is never quite still: the divider rests with
        // one-pixel jitter.
        let jitter = std::cell::Cell::new(1.0_f64);
        let wobble = || -> Result<()> {
            let step = jitter.get();
            jitter.set(-step);
            move_pointer((step, 0.0), 1, 0.0)
        };
        b.settle_for(
            "the secondary folds while the divider is held",
            std::time::Duration::from_secs(4),
            |b| {
                wobble()?;
                let p = panes(b)?;
                Ok(!truthy(&p["split"]) && truthy(&p["folded"]))
            },
        )?;
        let p = panes(b)?;
        b.run.record("folded-held", json!({"panes": p}))?;
        require(
            truthy(&p["preview_divider_held"]),
            format!("the fold came while the divider was held: {p}"),
        )?;
        move_pointer((squeeze + 140.0, 0.0), 12, 0.03)?;
        b.settle_for(
            "the secondary comes back while the divider is held",
            std::time::Duration::from_secs(4),
            |b| {
                wobble()?;
                let p = panes(b)?;
                Ok(truthy(&p["split"]) && !truthy(&p["folded"]))
            },
        )?;
        let p = panes(b)?;
        b.run.record("unfolded-held", json!({"panes": p}))?;
        require(
            truthy(&p["preview_divider_held"]),
            format!("the return came while the divider was held: {p}"),
        )?;
        release_pointer()?;
        pause(1.0);
        let p = panes(b)?;
        let (split, _, steps, ..) = fold_state(b)?;
        require(
            split && steps == ["fold-secondary", "unfold-secondary"],
            format!("one fold and one return during the drag: {steps:?}"),
        )?;
        b.run.record(
            "drag-frames",
            json!({"from_frame": frames_before, "frames": p["layout_frames"]}),
        )
    });
}

/// The preview keeps showing the focused pane's cursor file while the
/// secondary folds and comes back under a held preview divider: after each
/// step it renders that file and its content is drawn.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_preview_keeps_its_content_across_fold_and_unfold() {
    session("split_preview_content", "shallow", |b| {
        b.write_config(
            "[columns]\norder = [\"name\", \"size\"]\n[sidebar]\nmin_file_view_px = 300\n",
        )?;
        pause(1.0);
        wide_split(b)?;
        tap("Down")?;
        b.settle("a cursor row in the secondary", |b| {
            Ok(!b.key("cursor")?.is_null())
        })?;
        tap("F3")?;
        b.settle("the preview shows", |b| {
            Ok(truthy(&b.key("preview_visible")?))
        })?;
        let shows_cursor = |b: &mut Bindings, what: &str| -> Result<Value> {
            b.settle_value_for(
                &format!("{what}: the preview draws the focused pane's cursor file"),
                std::time::Duration::from_secs(6),
                |b| {
                    let keys = b.state()?;
                    let content = keys["preview_content"].clone();
                    let cursor = keys["cursor"].clone();
                    Ok((!cursor.is_null()
                        && content["current"] == cursor
                        && truthy(&content["has_content"])
                        && truthy(&content["child_mapped"])
                        && content["child_width"].as_i64().unwrap_or(0) > 0)
                        .then_some(json!({"cursor": cursor, "content": content})))
                },
            )
        };
        let before = shows_cursor(b, "before the drag")?;
        b.run.record("before", before)?;
        let (_, _, _, need, avail) = fold_state(b)?;
        let handle = b.key("preview_handle")?;
        let at = (
            handle["x"].as_f64().unwrap_or(0.0),
            handle["y"].as_f64().unwrap_or(0.0),
        );
        let _pointer = HeldPointer::hold()?;
        press_window(&mut b.run, at)?;
        #[allow(clippy::cast_precision_loss)]
        let squeeze = (avail - need + 80) as f64;
        move_pointer((-squeeze, 0.0), 12, 0.03)?;
        b.settle_for(
            "the secondary folds",
            std::time::Duration::from_secs(6),
            |b| {
                let p = panes(b)?;
                Ok(!truthy(&p["split"]) && truthy(&p["folded"]))
            },
        )?;
        let state = b.state()?;
        b.run.record(
            "folded",
            json!({"cursor": state["cursor"], "content": state["preview_content"], "focus_region": state["focus_region"], "path": state["preview_path"]}),
        )?;
        move_pointer((squeeze + 140.0, 0.0), 12, 0.03)?;
        b.settle_for(
            "the secondary comes back",
            std::time::Duration::from_secs(6),
            |b| {
                let p = panes(b)?;
                Ok(truthy(&p["split"]) && !truthy(&p["folded"]))
            },
        )?;
        let state = b.state()?;
        b.run.record(
            "returned-held",
            json!({"cursor": state["cursor"], "content": state["preview_content"], "focus_region": state["focus_region"], "path": state["preview_path"]}),
        )?;
        release_pointer()?;
        pause(1.0);
        let state = b.state()?;
        b.run.record(
            "released",
            json!({"cursor": state["cursor"], "content": state["preview_content"], "focus_region": state["focus_region"], "path": state["preview_path"]}),
        )?;
        let after = shows_cursor(b, "after the return")?;
        b.run.screenshot("preview-after-unfold")?;
        b.run.record("after", after)
    });
}

/// Room comes back in the reverse order it ran out: a window widened step
/// by step after the sidebar and then the secondary folded brings the
/// secondary back first and the sidebar only after it; no width shows the
/// sidebar beside a single pane while the secondary waits.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_wider_window_brings_the_secondary_back_before_the_sidebar() {
    session("split_unfold_order", "shallow", |b| {
        let limit = wide_split(b)?;
        let width = |px: i64| u64::try_from(px).unwrap_or(0);
        b.run.set_window_size(width(limit - 40), 700)?;
        b.settle_for(
            "the secondary folds below the limit",
            std::time::Duration::from_secs(8),
            |b| {
                let (split, folded, ..) = fold_state(b)?;
                Ok(!split && folded)
            },
        )?;
        pause(1.0);
        let mut seen = Vec::new();
        let mut px = limit - 40;
        while px <= (limit + 400).min(1600) {
            b.run.set_window_size(width(px), 700)?;
            pause(0.6);
            let p = panes(b)?;
            let (split, folded) = (truthy(&p["split"]), truthy(&p["folded"]));
            let sidebar = !truthy(&p["sidebar_hidden"]);
            seen.push(json!({"window": px, "split": split, "folded": folded,
                "sidebar": sidebar, "need": p["need"], "avail": p["avail"]}));
            if sidebar && !split && folded {
                b.run.record("order", json!({"steps": seen}))?;
                b.run.screenshot("unfold-order-failure")?;
                return Err(Error::Assertion(format!(
                    "the sidebar came back before the secondary at {px} px: {p}"
                )));
            }
            px += 24;
        }
        b.run.record("order", json!({"steps": seen}))?;
        let p = panes(b)?;
        let (split, _, steps, ..) = fold_state(b)?;
        require(
            split && !truthy(&p["sidebar_hidden"]),
            format!("both are back in a wide window: {p}"),
        )?;
        require(
            steps == ["fold-secondary", "unfold-secondary"],
            format!("one fold, one return: {steps:?}"),
        )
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
        chord(&["ctrl"], "t")?;
        b.settle("three tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 3))?;
        // Ctrl+P takes the active tab along into the secondary.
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

/// Closing the primary's last tab while split moves the secondary's tabs
/// in; with no tab of its own left, the primary becomes their home, so the
/// next `Ctrl+P` splits as on any single pane: the active tab moves into
/// the secondary.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_closing_the_primarys_last_tab_rehomes_the_moved_tabs() {
    session("split_rehome", "shallow", |b| {
        let a = b.run.a.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 2))?;
        chord(&["ctrl"], "p")?;
        b.settle("split, the secondary focused", |b| {
            Ok(split(b)? && b.key("focus_region")? == "file-view-secondary")
        })?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs in the secondary", |b| {
            Ok(ids(&panes(b)?, "secondary").len() == 2)
        })?;
        let p = panes(b)?;
        let moved = ids(&p, "secondary");
        let shown = active_id(&p, "secondary");
        chord(&["shift"], "F6")?;
        b.settle("focus in the primary", |b| Ok(focused(b)? == "Primary"))?;
        chord(&["ctrl"], "w")?;
        b.settle("the secondary's tabs moved in", |b| {
            let p = panes(b)?;
            Ok(!truthy(&p["split"]) && ids(&p, "primary") == moved)
        })?;
        let p = panes(b)?;
        b.run.record("merged", json!({"panes": p}))?;
        require(
            active_id(&p, "primary") == shown,
            format!("the tab the secondary showed is shown: {p}"),
        )?;
        require(
            p["primary"]["tabs"]
                .as_array()
                .is_some_and(|t| t.iter().all(|t| t["home"] == "Primary")),
            format!("the moved tabs take the primary as home: {p}"),
        )?;
        chord(&["ctrl"], "p")?;
        b.settle_for(
            "Ctrl+P splits and takes the active tab along",
            std::time::Duration::from_secs(4),
            |b| {
                let p = panes(b)?;
                Ok(truthy(&p["split"])
                    && ids(&p, "secondary") == shown.into_iter().collect::<Vec<_>>()
                    && ids(&p, "primary").len() == 1)
            },
        )?;
        let p = panes(b)?;
        b.run.record("split-rehome", json!({"panes": p}))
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
        chord(&["ctrl"], "t")?;
        b.settle("three tabs in the primary, all listed", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "primary").len() == 3
                && p["primary"]["tabs"][2]["path"] == text(&a).as_str())
        })?;
        let p = panes(b)?;
        let background = ids(&p, "primary")[0];
        // Ctrl+P takes the active tab along into the secondary.
        chord(&["ctrl"], "p")?;
        b.settle("split, the secondary focused and listed", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"])
                && p["focused"] == "Secondary"
                && p["secondary"]["tabs"][0]["path"] == text(&a).as_str())
        })?;
        let p = panes(b)?;
        let secondary = active_id(&p, "secondary").unwrap_or_default();
        let primary_active = active_id(&p, "primary").unwrap_or_default();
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

/// `show_tab` and `open_tab` over the window socket: a tab shown by id
/// becomes its pane's active tab and the pane takes focus; an unknown or
/// closed id fails. A folder opens in a background tab right of the active
/// tab, or in a hidden secondary, which is shown and focused as by
/// `Ctrl+P`, with the tabs whose home it is; a background tab for the
/// secondary leaves focus in the primary. A relative path, a file, an open
/// menu and a window too narrow for two panes are refused.
#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn split_show_tab_and_open_tab_over_the_window_socket() {
    session("split_show_open", "shallow", |b| {
        let a = b.run.a.clone();
        let dest = b.run.dest.clone();
        b.run.goto(&a)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "t")?;
        b.settle("two tabs", |b| Ok(ids(&panes(b)?, "primary").len() == 2))?;
        let p = panes(b)?;
        let (first, second) = (ids(&p, "primary")[0], ids(&p, "primary")[1]);
        require(
            active_id(&p, "primary") == Some(second),
            "the new tab shows",
        )?;
        let window = b.run.window_id()?;

        let reply = b
            .run
            .command("show_tab", json!({"window_id": window, "tab": first}))?;
        require(reply["result"] == "ok", format!("show_tab: {reply}"))?;
        b.settle("the named tab shows and its pane has focus", |b| {
            let p = panes(b)?;
            Ok(active_id(&p, "primary") == Some(first)
                && p["focused"] == "Primary"
                && b.key("focus_region")? == "file-view")
        })?;
        refused(
            &b.run
                .command("show_tab", json!({"window_id": window, "tab": 999_999}))?,
            "this window has no tab 999999",
        )?;

        let reply = b.run.command(
            "open_tab",
            json!({"window_id": window, "path": text(&dest), "activate": false}),
        )?;
        require(reply["result"] == "tab_id", format!("open_tab: {reply}"))?;
        let background = reply["id"].as_u64().unwrap_or_default();
        b.settle(
            "a background tab right of the active tab lists the folder",
            |b| {
                let p = panes(b)?;
                Ok(ids(&p, "primary") == vec![first, background, second]
                    && p["primary"]["tabs"][1]["path"] == text(&dest).as_str()
                    && active_id(&p, "primary") == Some(first))
            },
        )?;
        refused(
            &b.run.command(
                "open_tab",
                json!({"window_id": window, "path": "relative/folder"}),
            )?,
            "relative/folder is a relative path; open_tab needs an absolute one",
        )?;
        let file = a.join("file with spaces.txt");
        let reply = b.run.command(
            "open_tab",
            json!({"window_id": window, "path": text(&file)}),
        )?;
        require(
            reply["result"] == "error"
                && reply["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("is a file")),
            format!("a file opens no tab: {reply}"),
        )?;
        require(
            ids(&panes(b)?, "primary").len() == 3,
            "the refusals opened nothing",
        )?;

        let reply = b.run.command(
            "open_tab",
            json!({"window_id": window, "path": text(&dest), "pane": "secondary"}),
        )?;
        require(reply["result"] == "tab_id", format!("open_tab: {reply}"))?;
        let opened = reply["id"].as_u64().unwrap_or_default();
        b.settle("the secondary shows with the new tab and has focus", |b| {
            let p = panes(b)?;
            Ok(truthy(&p["split"])
                && ids(&p, "secondary") == vec![opened]
                && p["secondary"]["tabs"][0]["home"] == "Secondary"
                && p["focused"] == "Secondary"
                && b.key("focus_region")? == "file-view-secondary")
        })?;

        let reply = b
            .run
            .command("show_tab", json!({"window_id": window, "tab": first}))?;
        require(reply["result"] == "ok", format!("show_tab: {reply}"))?;
        b.settle("focus back in the primary", |b| {
            Ok(focused(b)? == "Primary" && b.key("focus_region")? == "file-view")
        })?;
        let reply = b.run.command(
            "open_tab",
            json!({"window_id": window, "path": text(&a), "pane": "secondary", "activate": false}),
        )?;
        require(reply["result"] == "tab_id", format!("open_tab: {reply}"))?;
        let quiet = reply["id"].as_u64().unwrap_or_default();
        b.settle("a background tab in the secondary", |b| {
            let p = panes(b)?;
            Ok(ids(&p, "secondary") == vec![opened, quiet]
                && active_id(&p, "secondary") == Some(opened))
        })?;
        pause(0.5);
        require(
            focused(b)? == "Primary" && b.key("focus_region")? == "file-view",
            "a background tab leaves focus in the primary",
        )?;

        let reply = b.run.command(
            "action",
            json!({"window_id": window, "action": "tab.close", "tab": second}),
        )?;
        require(reply["result"] == "ok", format!("tab.close by id: {reply}"))?;
        b.settle("the tab closes", |b| {
            Ok(!ids(&panes(b)?, "primary").contains(&second))
        })?;
        refused(
            &b.run
                .command("show_tab", json!({"window_id": window, "tab": second}))?,
            &format!("tab {second} is closed"),
        )?;

        chord(&["shift"], "F10")?;
        b.settle("a context menu is open", |b| Ok(b.key("scope")? == "menu"))?;
        refused(
            &b.run
                .command("show_tab", json!({"window_id": window, "tab": opened}))?,
            "'show_tab' not run: a dialog or menu is open in that window",
        )?;
        tap("Escape")?;
        b.settle("the menu closed", |b| Ok(b.key("scope")? != "menu"))?;

        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P from the primary hides the secondary", |b| {
            Ok(!split(b)?)
        })?;
        let reply = b.run.command(
            "open_tab",
            json!({"window_id": window, "path": text(&dest), "pane": "secondary"}),
        )?;
        require(reply["result"] == "tab_id", format!("open_tab: {reply}"))?;
        let returned = reply["id"].as_u64().unwrap_or_default();
        b.settle(
            "the secondary's tabs come back and the new tab joins them",
            |b| {
                let p = panes(b)?;
                Ok(truthy(&p["split"])
                    && ids(&p, "secondary") == vec![opened, returned, quiet]
                    && active_id(&p, "secondary") == Some(returned)
                    && p["focused"] == "Secondary")
            },
        )?;
        chord(&["ctrl"], "p")?;
        b.settle("Ctrl+P hides the secondary again", |b| Ok(!split(b)?))?;
        b.run.set_window_size(900, 800)?;
        pause(1.5);
        refused(
            &b.run.command(
                "open_tab",
                json!({"window_id": window, "path": text(&dest), "pane": "secondary"}),
            )?,
            "The window is too narrow for two panes",
        )?;
        let p = panes(b)?;
        require(
            !truthy(&p["split"]) && ids(&p, "primary").len() == 5,
            format!("nothing opened or showed: {p}"),
        )?;
        b.run.record("split-show-open", json!({"panes": p}))
    });
}
