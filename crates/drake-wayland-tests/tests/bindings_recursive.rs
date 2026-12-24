//! Real-input key bindings around the recursive search and the scenarios
//! that share its fixtures: the recursive line, its marks, line steps, the
//! zoxide source, operations on a search hit view, cursor landings, the
//! trash watchdog, symbolic links and the link form, navigation focus, the
//! preview and grid headers, Open in Terminal, a cancelled search's focus
//! and a late rename. Each test is one session; the scenarios that run from
//! either start mode have a `_normal` and a `_shallow` test. Run them with
//! `cargo xtask test-wayland bindings_recursive`. Evidence (records, logs,
//! screenshots) is kept at the printed path.

mod bindings_support;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use bindings_support::{
    chord, click_window, clipboard_text, cursor_name, dir_names, focus_pid, keys, name_of, on_path,
    park_pointer, path_text, pause, search_jump, second_window, session, tap, Bindings,
    HeldPointer,
};
use harness::{
    array, daemon_exchange, exchange, json, require, truthy, wait_until, window_sockets, Error,
    Result, DEFAULT_WAIT,
};
use serde_json::Value;

/// The start mode of the scenarios that test Deep Drake's keys only.
const NORMAL: &str = "normal";

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn mode(b: &mut Bindings) -> Result<Value> {
    Ok(b.run.inspect()?["snapshot"]["mode"].clone())
}

/// Enters normal by name when the window starts elsewhere: recursive search
/// is Deep Drake's.
fn into_normal(b: &mut Bindings, what: &str) -> Result<()> {
    let wid = b.window_id()?;
    if mode(b)? != NORMAL {
        let reply = b.act(&wid, "mode.shallow-normal", Value::Null)?;
        require(reply["result"] == "ok", what)?;
    }
    Ok(())
}

fn recursive(b: &mut Bindings) -> Result<Value> {
    b.key("recursive")
}

fn line(b: &mut Bindings) -> Result<Value> {
    b.key("search")
}

fn status(b: &mut Bindings) -> Result<String> {
    Ok(b.key("status_text")?.as_str().unwrap_or("").to_owned())
}

fn strings(value: &Value, what: &str) -> Result<Vec<String>> {
    Ok(array(value, what)?
        .iter()
        .map(|p| p.as_str().unwrap_or_default().to_owned())
        .collect())
}

/// The listed paths (`inspect` → `paths`).
fn paths(b: &mut Bindings) -> Result<Vec<String>> {
    strings(&b.run.inspect()?["paths"], "paths")
}

/// The shown rows in view order (`inspect` → `sorted_paths`, at most 200).
fn sorted_paths(b: &mut Bindings) -> Result<Vec<String>> {
    strings(&b.run.inspect()?["sorted_paths"], "sorted_paths")
}

fn file_names(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .map(|p| name_of(&Value::String(p.clone())))
        .collect()
}

fn sorted(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items
}

/// The selection's file names, sorted.
fn marked(b: &mut Bindings) -> Result<Vec<String>> {
    Ok(sorted(bindings_support::selected(&mut b.run)?))
}

/// The listed paths relative to `root`.
fn rel(b: &mut Bindings, root: &Path) -> Result<Vec<String>> {
    paths(b)?
        .iter()
        .map(|p| {
            Path::new(p)
                .strip_prefix(root)
                .map(|r| r.to_string_lossy().into_owned())
                .map_err(|_| Error::Assertion(format!("{p} is not under {}", root.display())))
        })
        .collect()
}

fn hits_are(r: &Value, count: usize) -> bool {
    r["hits"].as_u64() == u64::try_from(count).ok()
}

/// The walk and match are done and every hit is in the model.
fn is_settled(b: &mut Bindings) -> Result<bool> {
    let r = recursive(b)?;
    Ok(r["settled"] == true && hits_are(&r, paths(b)?.len()))
}

fn settled(b: &mut Bindings, description: &str) -> Result<()> {
    b.settle_for(description, secs(10), is_settled)
}

fn model_is(b: &mut Bindings, path: &Path) -> Result<bool> {
    Ok(b.run.inspect()?["model_path"] == path_text(path).as_str())
}

fn gate_reached(b: &mut Bindings) -> Result<bool> {
    Ok(truthy(&b.run.inspect()?["gate"]["reached"]))
}

/// Releases a held test-hooks checkpoint, if any.
fn release_gate(b: &mut Bindings) -> Result<()> {
    if truthy(&b.run.inspect()?["gate"]["name"]) {
        b.run.control("release", Value::Null)?;
    }
    Ok(())
}

/// Runs `body`, then `cleanup` whatever its outcome; the body's failure
/// wins over the cleanup's.
fn finally<T>(
    b: &mut Bindings,
    body: impl FnOnce(&mut Bindings) -> Result<T>,
    cleanup: impl FnOnce(&mut Bindings) -> Result<()>,
) -> Result<T> {
    let outcome = body(b);
    let cleaned = cleanup(b);
    let value = outcome?;
    cleaned?;
    Ok(value)
}

fn held(b: &mut Bindings) -> Result<Vec<Value>> {
    Ok(array(&b.run.inspect()?["listings_held"], "listings_held")?.clone())
}

fn release_listings(b: &mut Bindings) -> Result<()> {
    for seq in held(b)? {
        b.run.control("listing-release", json!({"seq": seq}))?;
    }
    Ok(())
}

/// Ends the listing hold and releases what it holds.
fn end_listing_hold(b: &mut Bindings) -> Result<()> {
    b.run.control("listing-hold", json!({"on": false}))?;
    release_listings(b)
}

/// The app log's size: the mark [`log_since`] reads from.
fn log_size(log: &Path) -> Result<u64> {
    Ok(fs::metadata(log)?.len())
}

/// The app log from byte `mark` on, its colour codes removed.
fn log_since(log: &Path, mark: u64) -> Result<String> {
    let mut file = fs::File::open(log)?;
    file.seek(SeekFrom::Start(mark))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(strip_colours(&String::from_utf8_lossy(&bytes)))
}

/// Removes ANSI colour sequences (`ESC [ digits-and-semicolons m`).
fn strip_colours(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('\x1b') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let body = tail.strip_prefix("\x1b[").map(|b| {
            b.find(|c: char| !(c.is_ascii_digit() || c == ';'))
                .map(|end| (end, b[end..].starts_with('m')))
        });
        if let Some(Some((end, true))) = body {
            rest = &tail[2 + end + 1..];
        } else {
            out.push('\x1b');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// `/`, then `/` again: the recursive line over the root's listing.
fn open_recursive(b: &mut Bindings, indicator: bool) -> Result<()> {
    tap("slash")?;
    b.settle("search line", |b| Ok(mode(b)? == "search"))?;
    tap("slash")?;
    b.settle("recursive line", |b| {
        Ok(mode(b)? == "recursive"
            && truthy(&line(b)?["open"])
            && (!indicator || b.key("mode_indicator")? == "RECURSIVE"))
    })
}

/// Switches the detail view on with F4 unless it is shown.
fn ensure_detail(b: &mut Bindings) -> Result<()> {
    if b.key("view")? != "Detail" {
        tap("F4")?;
        b.settle("detail view", |b| Ok(b.key("view")? == "Detail"))?;
    }
    Ok(())
}

fn write(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)?;
    Ok(())
}

fn chmod(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn entry_count(dir: &Path) -> Result<usize> {
    Ok(fs::read_dir(dir)?.count())
}

fn lines_of(path: &Path) -> Result<Vec<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

// ---------------------------------------------------------------------------
// recursive_mode

/// The wiki's Search page, "Recursive search": `//` opens the recursive line
/// over the root's listing (no walk yet); typing starts walk and search, and the
/// list becomes the search hit view in discovery order (breadth-first: never
/// a deeper hit before a shallower one). An invalid term shows its message
/// and no hits. Return on a file confirms into a frozen search hit view in
/// normal — also as incomplete when the walk is held, or when hits were
/// reported but not yet shown (`hits` gate). A term change while hits wait
/// never shows the old term's hits. Escape restores the root's listing with
/// the earlier cursor; focus leaving the line keeps the search hit view;
/// Ctrl+H starts a new session; a small `[recursive] max_entries` caps the
/// walk.
#[allow(clippy::too_many_lines)]
fn check_recursive_mode(b: &mut Bindings) -> Result<()> {
    into_normal(b, "into normal by name")?;
    let root = b.run.root.join("tree");
    for d in ["src/window/views", "src/exploit", "src/core", "docs"] {
        fs::create_dir_all(root.join(d))?;
    }
    for f in [
        "src/window/search.rs",
        "src/window/views/seat.rs",
        "src/exploit/suneagle.exe",
        "src/core/research_notes.md",
        "docs/search.md",
        "top.txt",
    ] {
        fs::write(root.join(f), "tree fixture\n")?;
    }
    let root_rows: Vec<String> = ["docs", "src", "top.txt"]
        .iter()
        .map(|n| path_text(&root.join(n)))
        .collect();
    let listing = |b: &mut Bindings| -> Result<()> {
        if !model_is(b, &root)? {
            b.run.goto(&root)?;
        }
        b.focus_file_view()?;
        ensure_detail(b)?;
        // The rows too: the model path switches before the load applies, and
        // the previous folder's cursor would satisfy the wait.
        b.settle("root listed", |b| {
            Ok(model_is(b, &root)? && b.cursor()?.is_some() && sorted(paths(b)?) == root_rows)
        })
    };
    let open = |b: &mut Bindings| open_recursive(b, true);

    // `//`: the listing stays, no walk yet.
    listing(b)?;
    tap("End")?;
    b.settle("cursor on the last row", |b| b.cursor_on("top.txt"))?;
    let before = sorted(paths(b)?);
    open(b)?;
    pause(0.3);
    require(sorted(paths(b)?) == before, "// changed the list")?;
    let r = recursive(b)?;
    let walking = array(&b.run.inspect()?["effect_rows"], "effect_rows")?
        .iter()
        .any(|row| row == "Walking");
    require(
        r["session"].is_null() && !walking,
        format!("// started a walk: {r}"),
    )?;
    // An earlier message (startup's "Config reloaded") holds the bar for
    // `[status] message_secs` before the recursive-search status shows.
    b.settle_for("recursive status: type a term", secs(10), |b| {
        Ok(status(b)?.contains("type a term"))
    })?;
    // Typing starts the walk; the search hit view shows the hits in discovery order.
    keys(&["src/sea"])?;
    settled(b, "src/sea settled")?;
    let hits = rel(b, &root)?;
    require(
        sorted(hits.clone())
            == [
                "src/core/research_notes.md",
                "src/window/search.rs",
                "src/window/views/seat.rs",
            ],
        format!("src/sea hits {hits:?}"),
    )?;
    let depths: Vec<usize> = hits.iter().map(|h| h.matches('/').count()).collect();
    let mut ordered = depths.clone();
    ordered.sort_unstable();
    require(
        depths == ordered,
        format!("not in discovery order: {hits:?}"),
    )?;
    require(
        truthy(&recursive(b)?["discovery_order"]),
        "the model is not the search hit view",
    )?;
    let text = status(b)?;
    b.run.record(
        "recursive-hits",
        json!({"term": "src/sea", "hits": hits, "status": text}),
    )?;
    // An invalid term: its message, no hits; BackSpace makes it valid again.
    keys(&["|"])?;
    b.settle("src/sea| is invalid", |b| {
        Ok(!recursive(b)?["term_error"].is_null() && paths(b)?.is_empty())
    })?;
    let text = status(b)?;
    require(
        text.contains("Empty alternative") || truthy(&line(b)?["no_match"]),
        format!("no message: {text:?}"),
    )?;
    tap("BackSpace")?;
    settled(b, "src/sea again")?;
    // Confirm: normal, the search hit view frozen and complete, the cursor on the hit.
    let current = name_of(&recursive(b)?["current"]);
    tap("Return")?;
    b.settle("confirmed", |b| {
        Ok(mode(b)? == NORMAL && !recursive(b)?["frozen"].is_null())
    })?;
    let frozen = recursive(b)?["frozen"].clone();
    require(
        truthy(&frozen["complete"]) && frozen["hits"] == 3,
        format!("frozen {frozen}"),
    )?;
    let at = b.cursor()?;
    require(
        at.as_deref() == Some(current.as_str()),
        format!("cursor {at:?} not on {current}"),
    )?;
    let shown = rel(b, &root)?;
    pause(0.5);
    require(rel(b, &root)? == shown, "the confirmed list changed")?;
    // Escape (no marks): the root's listing back with the cursor from before.
    tap("Escape")?;
    b.settle("listing restored", |b| {
        Ok(recursive(b)?["frozen"].is_null()
            && sorted(paths(b)?) == before
            && b.cursor_on("top.txt")?)
    })?;
    // Escape in recursive: the listing back as well.
    open(b)?;
    keys(&["sea"])?;
    b.settle_for("sea hits", secs(10), |b| {
        Ok(truthy(&recursive(b)?["view"]) && !paths(b)?.is_empty())
    })?;
    tap("Escape")?;
    b.settle("recursive cancelled", |b| {
        Ok(mode(b)? == NORMAL && sorted(paths(b)?) == before && b.cursor_on("top.txt")?)
    })?;
    // Focus leaving the line inside the window: the search hit view stays
    // (implicit end never changes the list).
    open(b)?;
    keys(&["docs/"])?;
    settled(b, "docs/ settled")?;
    let kept = rel(b, &root)?;
    tap("F6")?; // focus moves to the next region: the line is left
    b.settle("implicit end keeps the hits", |b| {
        Ok(mode(b)? == NORMAL && !recursive(b)?["frozen"].is_null())
    })?;
    b.focus_file_view()?;
    let now = rel(b, &root)?;
    require(
        now == kept,
        format!("the list changed on the implicit end: {now:?} vs {kept:?}"),
    )?;
    tap("Escape")?;
    b.settle("left the search hit view", |b| {
        Ok(recursive(b)?["frozen"].is_null() && sorted(paths(b)?) == before)
    })?;
    // Ctrl+H in recursive: a new session (the traversal setting changed).
    open(b)?;
    keys(&["sea"])?;
    b.settle_for("sea session", secs(10), |b| {
        Ok(!recursive(b)?["session"].is_null())
    })?;
    let first = recursive(b)?["session"].clone();
    chord(&["ctrl"], "h")?;
    b.settle_for("Ctrl+H: a new session", secs(10), |b| {
        let session = recursive(b)?["session"].clone();
        Ok(!session.is_null() && session != first)
    })?;
    chord(&["ctrl"], "h")?;
    b.settle_for("Ctrl+H back", secs(10), |b| {
        Ok(!recursive(b)?["session"].is_null())
    })?;
    tap("Escape")?;
    b.settle("recursive closed", |b| Ok(mode(b)? == NORMAL))?;
    // A held walk: confirm freezes an incomplete list. The walk is held after
    // its first batch, which leaves the child before its end only for a tree
    // bigger than one batch.
    let held_tree = b.run.root.join("tree-held");
    fs::create_dir(&held_tree)?;
    for i in 0..3000 {
        fs::write(held_tree.join(format!("s{i:04}.txt")), "x")?;
    }
    b.run.goto(&held_tree)?;
    b.focus_file_view()?;
    b.settle("held folder listed", |b| model_is(b, &held_tree))?;
    b.run.arm("walk")?;
    finally(
        b,
        |b| {
            open(b)?;
            keys(&["s0"])?;
            b.settle_for("walk held", secs(10), gate_reached)?;
            b.settle_for("hits while the walk is held", secs(10), |b| {
                Ok(!paths(b)?.is_empty() && recursive(b)?["walk"].is_null())
            })?;
            b.settle_for("recursive status: searching", secs(10), |b| {
                Ok(status(b)?.contains("searching"))
            })?;
            tap("Return")?;
            b.settle("confirmed while held", |b| {
                Ok(!recursive(b)?["frozen"].is_null())
            })?;
            let r = recursive(b)?;
            require(
                !truthy(&r["frozen"]["complete"]),
                format!("held walk confirmed as complete: {r}"),
            )?;
            b.settle_for("recursive status: incomplete", secs(10), |b| {
                Ok(status(b)?.contains("incomplete"))
            })
        },
        release_gate,
    )?;
    tap("Escape")?;
    b.settle("left", |b| Ok(recursive(b)?["frozen"].is_null()))?;
    // Hits reported, not yet shown: confirming freezes an incomplete list.
    listing(b)?;
    b.run.arm("hits")?;
    finally(
        b,
        |b| {
            open(b)?;
            keys(&["sea"])?;
            b.settle_for("hits held before the model", secs(10), gate_reached)?;
            b.settle_for("walk and match done", secs(10), |b| {
                let r = recursive(b)?;
                Ok(r["settled"] == true && r["hits"].as_u64().unwrap_or(0) > 0)
            })?;
            let shown = paths(b)?;
            require(
                shown.is_empty(),
                format!("held hits reached the model: {shown:?}"),
            )?;
            // No hit is shown, so no current one for Return: end implicitly
            // (focus leaves the line), which freezes the search hit view as
            // confirm does.
            tap("F6")?;
            b.settle("frozen with hits unshown", |b| {
                Ok(mode(b)? == NORMAL && !recursive(b)?["frozen"].is_null())
            })?;
            let r = recursive(b)?;
            require(
                !truthy(&r["frozen"]["complete"]),
                format!("unshown hits frozen as complete: {r}"),
            )
        },
        release_gate,
    )?;
    pause(0.5);
    let shown = paths(b)?;
    require(
        shown.is_empty(),
        format!("rows arrived after the freeze: {shown:?}"),
    )?;
    if !recursive(b)?["frozen"].is_null() {
        b.focus_file_view()?; // F6 left focus in the next region
        tap("Escape")?;
    }
    b.settle("back to the listing", |b| {
        Ok(recursive(b)?["frozen"].is_null() && mode(b)? == NORMAL)
    })?;
    // A term change while hits wait: the old term's hits never show.
    listing(b)?;
    b.run.arm("hits")?;
    finally(
        b,
        |b| {
            open(b)?;
            keys(&["top"])?;
            b.settle_for("top hits held", secs(10), gate_reached)?;
            keys(&[
                "-k",
                "BackSpace",
                "-k",
                "BackSpace",
                "-k",
                "BackSpace",
                "seat",
            ])?;
            b.settle("seat typed", |b| Ok(line(b)?["text"] == "seat"))
        },
        release_gate,
    )?;
    settled(b, "seat settled")?;
    // `seat` is fuzzy here (mixed, no `/`), so research_notes.md matches too;
    // what must never show is the old term's hit.
    let now = rel(b, &root)?;
    require(
        !now.iter().any(|h| h == "top.txt") && now.iter().any(|h| h == "src/window/views/seat.rs"),
        format!("old hits after a term change: {now:?}"),
    )?;
    tap("Escape")?;
    b.settle("seat cancelled", |b| Ok(mode(b)? == NORMAL))?;
    // The cap: a small `[recursive] max_entries` stops the walk and says so.
    let many = b.run.root.join("tree-cap");
    fs::create_dir(&many)?;
    for i in 0..150 {
        fs::write(many.join(format!("f{i:03}.txt")), "x")?;
    }
    let default_max = b.run.inspect()?["config"]["recursive_max_entries"].clone();
    b.write_config("[recursive]\nmax_entries = 100\n")?;
    b.settle("max_entries = 100 loaded", |b| {
        Ok(b.run.inspect()?["config"]["recursive_max_entries"] == 100)
    })?;
    finally(
        b,
        |b| {
            b.run.goto(&many)?;
            b.focus_file_view()?;
            b.settle("cap folder listed", |b| model_is(b, &many))?;
            open(b)?;
            keys(&["f"])?;
            b.settle_for("capped", secs(10), |b| {
                Ok(recursive(b)?["walk"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Capped"))
            })?;
            settled(b, "capped hits shown")?;
            let count = paths(b)?.len();
            require(count == 100, format!("{count} hits under a cap of 100"))?;
            b.settle_for("recursive status: cap", secs(10), |b| {
                Ok(status(b)?.contains("cap"))
            })?;
            let (walk, text) = (recursive(b)?["walk"].clone(), status(b)?);
            b.run
                .record("recursive-capped", json!({"walk": walk, "status": text}))?;
            tap("Escape")?;
            b.settle("cap cancelled", |b| Ok(mode(b)? == NORMAL))
        },
        |b| {
            b.write_config("")?;
            b.settle("max_entries default", |b| {
                Ok(b.run.inspect()?["config"]["recursive_max_entries"] == default_max)
            })
        },
    )
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_mode_normal() {
    session("recursive_mode", "normal", check_recursive_mode);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_mode_shallow() {
    session("recursive_mode", "shallow", check_recursive_mode);
}

// ---------------------------------------------------------------------------
// recursive_marks

/// The chain's marks by file name, sorted; `None` without a chain.
fn chain_marks(b: &mut Bindings) -> Result<Option<Vec<String>>> {
    let marks = recursive(b)?["marks"].clone();
    if marks.is_null() {
        return Ok(None);
    }
    Ok(Some(sorted(file_names(&strings(&marks, "marks")?))))
}

fn current_hit(b: &mut Bindings) -> Result<Option<String>> {
    let current = recursive(b)?["current"].clone();
    Ok(truthy(&current).then(|| name_of(&current)))
}

/// Moves normal's cursor onto `name` with the arrows and marks it. Hits of
/// one depth come in the walk's order: it searches both ways.
fn mark_hit(b: &mut Bindings, name: &str) -> Result<()> {
    let mut key = "Down";
    for _ in 0..2 * paths(b)?.len() + 2 {
        if b.cursor_on(name)? {
            break;
        }
        let before = b.cursor()?;
        // An arrow moves normal's cursor alone.
        tap(key)?;
        let deadline = Instant::now() + secs(1);
        while b.cursor()? == before && Instant::now() < deadline {
            pause(0.05);
        }
        if b.cursor()? == before {
            key = "Up"; // the end of the list
        }
    }
    if !b.cursor_on(name)? {
        let shown = paths(b)?;
        return Err(Error::Assertion(format!("no row {name}: {shown:?}")));
    }
    if !marked(b)?.iter().any(|n| n == name) {
        chord(&["ctrl"], "space")?;
    }
    b.settle(&format!("{name} marked"), |b| {
        Ok(marked(b)?.iter().any(|n| n == name))
    })
}

fn confirm_hits(b: &mut Bindings) -> Result<()> {
    tap("Return")?;
    b.settle("confirmed into the search hit view", |b| {
        Ok(mode(b)? == NORMAL && !recursive(b)?["frozen"].is_null())
    })
}

fn status_has(b: &mut Bindings, description: &str, wanted: &str) -> Result<()> {
    b.settle_for(description, secs(10), |b| Ok(status(b)?.contains(wanted)))
}

/// The wiki's Search page, "Marks in a hit list": marks live by path for the
/// recursive-search chain. Listing marks carry into the recursive search;
/// marks survive query changes and count as hidden while the list does not
/// show them ("N marked, M hidden"); copy acts on hidden marks too; an empty
/// line shows the listing with the chain's marks and keeps them; Escape in
/// the search hit view clears every mark first, then leaves; Ctrl+H keeps
/// them; navigation drops them. The current hit stays on a hit that
/// survives a query change, else the first hit takes it; a verdict held past
/// an implicit end changes nothing.
#[allow(clippy::too_many_lines)]
fn check_recursive_marks(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("tmarks");
    let contents = [
        ("a/keep-one.txt", "one\n"),
        ("b/keep-two.txt", "two\n"),
        ("top-keep.txt", "top\n"),
        ("other.txt", "other\n"),
    ];
    for (rel, text) in contents {
        write(&root.join(rel), text)?;
    }
    into_normal(b, "into normal by name")?;
    let clipboard = |b: &mut Bindings| -> Result<Vec<String>> {
        let clip = b.run.inspect()?["snapshot"]["clipboard"]["paths"].clone();
        if clip.is_null() {
            return Ok(Vec::new());
        }
        Ok(sorted(file_names(&strings(&clip, "clipboard paths")?)))
    };
    let open = |b: &mut Bindings| open_recursive(b, false);
    let listing = |b: &mut Bindings| -> Result<()> {
        if !model_is(b, &root)? {
            b.run.goto(&root)?;
        }
        b.focus_file_view()?;
        ensure_detail(b)?;
        // The rows too: a previous folder with four rows would satisfy a count.
        b.settle("root listed", |b| {
            let shown = paths(b)?;
            Ok(model_is(b, &root)?
                && !truthy(&recursive(b)?["discovery_order"])
                && shown.len() == 4
                && shown.iter().all(|p| Path::new(p).parent() == Some(&*root))
                && b.cursor()?.is_some())
        })
    };
    let mark_top_in_listing = |b: &mut Bindings| -> Result<()> {
        tap("End")?;
        b.settle("cursor on top-keep.txt", |b| b.cursor_on("top-keep.txt"))?;
        if marked(b)? != ["top-keep.txt"] {
            chord(&["ctrl"], "space")?;
        }
        b.settle("top-keep.txt marked alone", |b| {
            Ok(marked(b)? == ["top-keep.txt"])
        })
    };
    let three = ["keep-one.txt", "keep-two.txt", "top-keep.txt"];
    let shown_names = |b: &mut Bindings| -> Result<Vec<String>> { Ok(file_names(&paths(b)?)) };

    // Listing marks carry into the recursive search and onto its hits.
    listing(b)?;
    mark_top_in_listing(b)?;
    open(b)?;
    let marks = chain_marks(b)?;
    require(
        marks == Some(vec!["top-keep.txt".to_owned()]),
        format!("listing mark not carried: {marks:?}"),
    )?;
    keys(&["keep"])?;
    settled(b, "keep settled")?;
    let hits = sorted(shown_names(b)?);
    require(hits == three, format!("keep hits {hits:?}"))?;
    let sel = marked(b)?;
    require(
        sel == ["top-keep.txt"],
        format!("carried mark not on its hit: {sel:?}"),
    )?;
    b.settle_for("status: 1 marked", secs(10), |b| {
        let s = status(b)?;
        Ok(s.contains("1 marked") && !s.contains("hidden"))
    })?;
    confirm_hits(b)?;
    mark_hit(b, "keep-one.txt")?;
    mark_hit(b, "keep-two.txt")?;
    b.settle("three marked", |b| {
        Ok(marked(b)? == three && chain_marks(b)?.is_some_and(|m| m == three))
    })?;
    // `//` over the search hit view: the chain goes on, the hit under the
    // cursor is held. `t`, `tw`, `two` keep it (it survives each change);
    // `two` hides the other two marks, which still count.
    open(b)?;
    let r = recursive(b)?;
    require(
        truthy(&r["over"]) && chain_marks(b)?.is_some_and(|m| m == three),
        format!("chain not continued: {r}"),
    )?;
    keys(&["two"])?;
    settled(b, "two settled")?;
    let hits = shown_names(b)?;
    require(hits == ["keep-two.txt"], format!("two hits {hits:?}"))?;
    let current = current_hit(b)?;
    require(
        current.as_deref() == Some("keep-two.txt"),
        format!("the surviving hit lost the cursor: {current:?}"),
    )?;
    let sel = marked(b)?;
    require(
        sel == three,
        format!("hidden marks left the core's selection: {sel:?}"),
    )?;
    status_has(b, "status: 3 marked, 2 hidden", "3 marked, 2 hidden")?;
    let (text, marks) = (status(b)?, chain_marks(b)?);
    b.run.record(
        "recursive-marks-hidden",
        json!({"status": text, "marks": marks}),
    )?;
    // `t` keeps keep-two; `top` drops it: the first hit takes the cursor.
    keys(&["-k", "BackSpace", "-k", "BackSpace"])?;
    b.settle_for("t: keep-two still current", secs(10), |b| {
        Ok(line(b)?["text"] == "t"
            && recursive(b)?["settled"] == true
            && current_hit(b)?.as_deref() == Some("keep-two.txt"))
    })?;
    keys(&["op"])?;
    settled(b, "top settled")?;
    let hits = shown_names(b)?;
    require(hits == ["top-keep.txt"], format!("top hits {hits:?}"))?;
    let current = current_hit(b)?;
    require(
        current.as_deref() == Some("top-keep.txt"),
        format!("the first hit did not take the cursor: {current:?}"),
    )?;
    status_has(b, "status: 3 marked, 2 hidden", "3 marked, 2 hidden")?;
    // Copy acts on all three, hidden ones included; paste elsewhere.
    confirm_hits(b)?;
    chord(&["ctrl"], "c")?;
    b.settle("Ctrl+C took the hidden marks too", |b| {
        Ok(clipboard(b)? == three)
    })?;
    let dest = b.run.root.join("tmarks-dest");
    fs::create_dir(&dest)?;
    b.run.goto_with(&dest, true, true)?;
    b.focus_file_view()?;
    b.settle("navigation dropped the marks", |b| {
        let r = recursive(b)?;
        Ok(model_is(b, &dest)? && r["marks"].is_null() && r["frozen"].is_null())
    })?;
    chord(&["ctrl"], "v")?;
    b.settle_for("three files pasted", secs(15), |_| {
        Ok(three.iter().all(|n| dest.join(n).exists()))
    })?;
    for (rel, text) in &contents[..3] {
        let name = Path::new(rel).file_name().unwrap_or_default();
        let got = fs::read_to_string(dest.join(name))?;
        require(got == *text, format!("{rel}: pasted {got:?}"))?;
    }
    // An empty line shows the listing with the chain's marks and keeps them,
    // also the hidden one from a subfolder; the next term shows both again.
    listing(b)?;
    mark_top_in_listing(b)?;
    open(b)?;
    keys(&["keep"])?;
    settled(b, "keep settled")?;
    confirm_hits(b)?;
    mark_hit(b, "keep-one.txt")?;
    open(b)?;
    keys(&["x"])?;
    settled(b, "x settled")?;
    tap("BackSpace")?;
    b.settle("empty line: the listing", |b| {
        Ok(line(b)?["text"] == ""
            && !truthy(&recursive(b)?["discovery_order"])
            && paths(b)?.len() == 4
            && mode(b)? == "recursive")
    })?;
    let marks = chain_marks(b)?;
    require(
        marks
            .as_deref()
            .is_some_and(|m| m == ["keep-one.txt", "top-keep.txt"]),
        format!("empty line lost marks: {marks:?}"),
    )?;
    b.settle_for("listing shows its mark", secs(10), |b| {
        Ok(marked(b)? == ["keep-one.txt", "top-keep.txt"]
            && status(b)?.contains("2 marked, 1 hidden"))
    })?;
    keys(&["keep"])?;
    settled(b, "keep again settled")?;
    b.settle_for("both marked again", secs(10), |b| {
        let s = status(b)?;
        Ok(s.contains("2 marked") && !s.contains("hidden"))
    })?;
    // Escape in recursive: the listing back, the chain's marks gone.
    tap("Escape")?;
    b.settle("recursive cancelled", |b| {
        let r = recursive(b)?;
        Ok(mode(b)? == NORMAL
            && r["marks"].is_null()
            && !truthy(&r["discovery_order"])
            && marked(b)?.is_empty())
    })?;
    // Escape in the search hit view clears every mark, hidden ones too, then leaves.
    let keep_one_then_top = |b: &mut Bindings| -> Result<()> {
        open(b)?;
        keys(&["keep"])?;
        settled(b, "keep settled")?;
        confirm_hits(b)?;
        mark_hit(b, "keep-one.txt")?;
        open(b)?;
        keys(&["top"])?;
        settled(b, "top settled")?;
        confirm_hits(b)?;
        status_has(b, "status: 1 marked, 1 hidden", "1 marked, 1 hidden")
    };
    keep_one_then_top(b)?;
    tap("Escape")?;
    b.settle("Escape cleared the marks", |b| {
        Ok(chain_marks(b)?.is_some_and(|m| m.is_empty())
            && marked(b)?.is_empty()
            && !recursive(b)?["frozen"].is_null())
    })?;
    tap("Escape")?;
    b.settle("second Escape: the listing", |b| {
        let r = recursive(b)?;
        Ok(r["frozen"].is_null() && !truthy(&r["discovery_order"]) && paths(b)?.len() == 4)
    })?;
    // A plain click replaces every mark, hidden ones too (through the test
    // hook's click: the views' selection function, not the pointer route).
    keep_one_then_top(b)?;
    b.run.control(
        "click",
        json!({"path": path_text(&root.join("top-keep.txt")), "shift": false, "ctrl": false}),
    )?;
    b.settle_for("the click replaced the hidden mark", secs(10), |b| {
        Ok(chain_marks(b)?.is_some_and(|m| m == ["top-keep.txt"])
            && marked(b)? == ["top-keep.txt"]
            && !status(b)?.contains("hidden"))
    })?;
    tap("Escape")?;
    b.settle("Escape cleared the mark", |b| {
        Ok(chain_marks(b)?.is_some_and(|m| m.is_empty()) && !recursive(b)?["frozen"].is_null())
    })?;
    tap("Escape")?;
    b.settle("the listing again", |b| {
        Ok(recursive(b)?["frozen"].is_null() && paths(b)?.len() == 4)
    })?;
    // Ctrl+H starts a new session; the marks stay.
    listing(b)?;
    mark_top_in_listing(b)?;
    open(b)?;
    keys(&["keep"])?;
    b.settle_for("keep session", secs(10), |b| {
        Ok(!recursive(b)?["session"].is_null())
    })?;
    let first = recursive(b)?["session"].clone();
    chord(&["ctrl"], "h")?;
    b.settle_for("Ctrl+H: a new session", secs(10), |b| {
        let session = recursive(b)?["session"].clone();
        Ok(!session.is_null() && session != first)
    })?;
    chord(&["ctrl"], "h")?;
    settled(b, "Ctrl+H back, settled")?;
    let marks = chain_marks(b)?;
    require(
        marks.as_deref().is_some_and(|m| m == ["top-keep.txt"]),
        format!("Ctrl+H changed the marks: {marks:?}"),
    )?;
    tap("Escape")?;
    b.settle("recursive closed", |b| Ok(mode(b)? == NORMAL))?;
    // A verdict held past an implicit end: the late answer changes nothing.
    listing(b)?;
    open(b)?;
    keys(&["keep"])?;
    settled(b, "keep settled")?;
    require(current_hit(b)?.is_some(), "no current hit")?;
    b.run.arm("verdict")?;
    finally(
        b,
        |b| {
            tap("minus")?;
            b.settle_for("verdict held", secs(10), |b| {
                Ok(gate_reached(b)? && !recursive(b)?["held"].is_null())
            })?;
            tap("F6")?;
            b.settle("implicit end while held", |b| {
                Ok(mode(b)? == NORMAL && !recursive(b)?["frozen"].is_null())
            })?;
            let r = recursive(b)?;
            require(
                r["held"].is_null() && r["current"].is_null(),
                format!("held hit outlived the end: {r}"),
            )
        },
        release_gate,
    )?;
    let shown = paths(b)?;
    pause(0.5);
    let r = recursive(b)?;
    require(
        r["current"].is_null() && r["held"].is_null(),
        format!("the late verdict moved the cursor: {r}"),
    )?;
    require(paths(b)? == shown, "rows arrived after the freeze")?;
    b.focus_file_view()?;
    tap("Escape")?;
    b.settle("left the search hit view", |b| {
        Ok(recursive(b)?["frozen"].is_null() && mode(b)? == NORMAL)
    })?;
    // Show in Folder from the search hit view: the hit's own folder with the
    // hit selected and focused; no Current Folder › in its menu.
    let show_in_folder = |b: &mut Bindings| -> Result<()> {
        park_pointer()?;
        tap("Menu")?;
        b.settle("file menu", |b| Ok(b.key("scope")? == "menu"))?;
        pause(0.3); // the popover's surface takes keys a moment after it maps
        keys(&["sh"])?;
        pause(0.2);
        tap("Return")
    };
    for (name, folder) in [
        ("keep-one.txt", root.join("a")),
        ("top-keep.txt", root.clone()),
    ] {
        listing(b)?;
        open(b)?;
        keys(&["keep"])?;
        settled(b, "keep settled")?;
        confirm_hits(b)?;
        mark_hit(b, name)?;
        show_in_folder(b)?;
        b.settle(&format!("{name} shown in its folder"), |b| {
            let r = recursive(b)?;
            Ok(r["frozen"].is_null()
                && !truthy(&r["discovery_order"])
                && model_is(b, &folder)?
                && b.cursor_on(name)?
                && marked(b)? == [name])
        })?;
    }
    Ok(())
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_marks() {
    session("recursive_marks", NORMAL, check_recursive_marks);
}

// ---------------------------------------------------------------------------
// recursive_steps

/// The wiki's Search page, the search line and "Recursive search": one stack
/// of line steps for search and recursive. A folder entered from the line
/// (`search.enter`, `recursive.enter`) and the `//` edge are steps;
/// `BackSpace` on the empty line takes back the last one, and with none left
/// does nothing. A failed way back keeps its step. Closing the line while
/// its navigation runs leaves the line closed and records nothing.
#[allow(clippy::too_many_lines)]
fn check_recursive_steps(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("steps");
    fs::create_dir_all(root.join("alpha/beta"))?;
    fs::write(root.join("alpha/beta/gamma.txt"), "g\n")?;
    fs::write(root.join("alpha/a.txt"), "a\n")?;
    fs::write(root.join("top.txt"), "t\n")?;
    let (alpha, beta) = (root.join("alpha"), root.join("alpha/beta"));
    into_normal(b, "into normal by name")?;
    let (root_s, alpha_s) = (path_text(&root), path_text(&alpha));
    let here = |b: &mut Bindings| -> Result<Value> { Ok(b.run.inspect()?["model_path"].clone()) };
    let steps = |b: &mut Bindings| -> Result<Value> { Ok(recursive(b)?["line_steps"].clone()) };
    let root_rows = vec![alpha_s.clone(), path_text(&root.join("top.txt"))];
    let at_root = |b: &mut Bindings| -> Result<()> {
        if !model_is(b, &root)? {
            b.run.goto(&root)?;
        }
        b.focus_file_view()?;
        b.settle("root listed", |b| {
            Ok(model_is(b, &root)? && b.cursor()?.is_some() && sorted(paths(b)?) == root_rows)
        })
    };
    let open_search = |b: &mut Bindings| -> Result<()> {
        tap("slash")?;
        b.settle("search line", |b| {
            Ok(mode(b)? == "search" && truthy(&line(b)?["open"]))
        })
    };
    let open = |b: &mut Bindings| -> Result<()> {
        open_search(b)?;
        tap("slash")?;
        b.settle("recursive line", |b| {
            Ok(mode(b)? == "recursive" && truthy(&line(b)?["open"]))
        })
    };
    let search_into = |b: &mut Bindings, name: &str, folder: &Path| -> Result<()> {
        keys(&[name])?;
        b.settle(&format!("{name} current"), |b| {
            Ok(name_of(&line(b)?["current"]) == name)
        })?;
        tap("Return")?;
        b.settle(&format!("into {name}, the line open and empty"), |b| {
            Ok(model_is(b, folder)? && mode(b)? == "search" && line(b)?["text"] == "")
        })
    };
    let recursive_into = |b: &mut Bindings, term: &str, folder: &Path| -> Result<()> {
        let target = path_text(folder);
        keys(&[term])?;
        b.settle_for(&format!("{term}: a folder hit current"), secs(10), |b| {
            let r = recursive(b)?;
            Ok(r["settled"] == true && r["current"] == target.as_str())
        })?;
        tap("Return")?;
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        b.settle(
            &format!("recursive.enter {name}: recursive at the new root, line empty"),
            |b| {
                let r = recursive(b)?;
                Ok(model_is(b, folder)?
                    && mode(b)? == "recursive"
                    && r["root"] == target.as_str()
                    && line(b)?["text"] == ""
                    && !truthy(&r["discovery_order"]))
            },
        )
    };
    let back = |b: &mut Bindings,
                description: &str,
                predicate: &dyn Fn(&mut Bindings) -> Result<bool>|
     -> Result<()> {
        tap("BackSpace")?;
        b.settle(description, predicate)
    };
    let nothing = |b: &mut Bindings, description: &str| -> Result<()> {
        let before = (here(b)?, mode(b)?, steps(b)?);
        tap("BackSpace")?;
        pause(0.5);
        let after = (here(b)?, mode(b)?, steps(b)?);
        require(
            after == before && truthy(&line(b)?["open"]),
            format!("{description}: {after:?}"),
        )
    };

    // Mixed: /, into alpha, //, into beta; back to alpha in recursive, to
    // search in alpha, to the start folder, then nothing.
    at_root(b)?;
    open_search(b)?;
    search_into(b, "alpha", &alpha)?;
    let s = steps(b)?;
    require(
        s == json!([root_s]),
        format!("steps after search.enter: {s}"),
    )?;
    tap("slash")?;
    b.settle("recursive line in alpha", |b| Ok(mode(b)? == "recursive"))?;
    recursive_into(b, "beta/", &beta)?;
    let s = steps(b)?;
    require(
        s == json!([root_s, "//", alpha_s]),
        format!("mixed steps: {s}"),
    )?;
    back(b, "back to alpha, still recursive", &|b| {
        Ok(model_is(b, &alpha)?
            && mode(b)? == "recursive"
            && recursive(b)?["root"] == alpha_s.as_str()
            && steps(b)? == json!([root_s, "//"]))
    })?;
    back(b, "back to search in alpha", &|b| {
        Ok(model_is(b, &alpha)? && mode(b)? == "search" && steps(b)? == json!([root_s]))
    })?;
    back(b, "back to the start folder, still search", &|b| {
        Ok(model_is(b, &root)? && mode(b)? == "search" && steps(b)? == json!([]))
    })?;
    nothing(b, "no step left")?;
    let (path, m) = (here(b)?, mode(b)?);
    b.run
        .record("line-steps-mixed", json!({"path": path, "mode": m}))?;
    tap("Escape")?;
    b.settle("search closed", |b| {
        Ok(mode(b)? == NORMAL && steps(b)? == json!([]))
    })?;
    // Recursive only: roots entered from the recursive line, marks dropped on
    // a root change (Q6); back through both, to search, then nothing.
    at_root(b)?;
    tap("End")?;
    b.settle("cursor on top.txt", |b| b.cursor_on("top.txt"))?;
    tap("space")?;
    b.settle("top.txt marked", |b| {
        Ok(bindings_support::selected(&mut b.run)? == ["top.txt"])
    })?;
    open(b)?;
    let marks = recursive(b)?["marks"].clone();
    require(
        truthy(&marks) && marks.as_array().map(Vec::len) == Some(1),
        format!("listing mark not carried: {marks}"),
    )?;
    recursive_into(b, "alpha/", &alpha)?;
    let marks = recursive(b)?["marks"].clone();
    require(
        marks.is_null(),
        format!("marks survived a root change: {marks}"),
    )?;
    recursive_into(b, "beta/", &beta)?;
    let s = steps(b)?;
    require(
        s == json!(["//", root_s, alpha_s]),
        format!("recursive steps: {s}"),
    )?;
    back(b, "recursive.back to alpha", &|b| {
        Ok(model_is(b, &alpha)?
            && mode(b)? == "recursive"
            && recursive(b)?["root"] == alpha_s.as_str())
    })?;
    back(b, "recursive.back to the first root", &|b| {
        Ok(model_is(b, &root)? && mode(b)? == "recursive" && steps(b)? == json!(["//"]))
    })?;
    back(b, "// taken back: search", &|b| {
        Ok(model_is(b, &root)? && mode(b)? == "search" && steps(b)? == json!([]))
    })?;
    nothing(b, "no step left in search")?;
    tap("Escape")?;
    b.settle("closed", |b| Ok(mode(b)? == NORMAL))?;
    // A failed way back keeps its step: the folder it returns to is unreadable.
    at_root(b)?;
    open(b)?;
    recursive_into(b, "alpha/", &alpha)?;
    chmod(&root, 0)?;
    finally(
        b,
        |b| {
            tap("BackSpace")?;
            b.settle_for("the failure reported", secs(10), |b| {
                Ok(truthy(&b.key("status_message")?["active"]))
            })?;
            pause(0.3);
            let now = (here(b)?, mode(b)?, steps(b)?);
            require(
                now.0 == alpha_s.as_str() && now.1 == "recursive" && now.2 == json!(["//", root_s]),
                format!("a failed back changed the line: {now:?}"),
            )?;
            let text = status(b)?;
            b.run.record("line-back-failed", json!({"status": text}))
        },
        |_| chmod(&root, 0o755),
    )?;
    back(b, "the step works once reachable", &|b| {
        Ok(model_is(b, &root)? && mode(b)? == "recursive" && steps(b)? == json!(["//"]))
    })?;
    tap("Escape")?;
    b.settle("recursive closed", |b| Ok(mode(b)? == NORMAL))?;
    // Closing the line while its navigation runs: the folder change happens,
    // the line stays closed, no step is recorded. Search, then recursive.
    for kind in ["search", "recursive"] {
        at_root(b)?;
        if kind == "search" {
            open_search(b)?;
            keys(&["alpha"])?;
            b.settle("alpha current", |b| {
                Ok(name_of(&line(b)?["current"]) == "alpha")
            })?;
        } else {
            open(b)?;
            keys(&["alpha/"])?;
            b.settle_for("alpha hit current", secs(10), |b| {
                Ok(recursive(b)?["current"] == alpha_s.as_str())
            })?;
        }
        b.run.arm("navigation")?;
        finally(
            b,
            |b| {
                tap("Return")?;
                b.settle(&format!("{kind}: navigation held"), |b| {
                    Ok(gate_reached(b)? && truthy(&recursive(b)?["line_nav"]))
                })?;
                tap("Escape")?;
                b.settle(&format!("{kind}: closed while navigating"), |b| {
                    Ok(mode(b)? == NORMAL && !truthy(&recursive(b)?["line_nav"]))
                })
            },
            release_gate,
        )?;
        b.settle(&format!("{kind}: the navigation completed"), |b| {
            model_is(b, &alpha)
        })?;
        pause(0.5);
        let now = (mode(b)?, line(b)?["open"].clone(), steps(b)?);
        require(
            now.0 == NORMAL && !truthy(&now.1) && now.2 == json!([]),
            format!("{kind}: a late navigation reopened the line: {now:?}"),
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_steps() {
    session("recursive_steps", NORMAL, check_recursive_steps);
}

// ---------------------------------------------------------------------------
// recursive_zoxide

/// The wiki's Search page, "zoxide": zoxide's folders below the root come
/// first in a recursive search, once each; a deleted folder or one outside
/// the root never shows.
/// A slow zoxide (also one waiting for its slot, held by the `zoxide` gate)
/// is cut at the phase's deadline and a failing one is reported — the walk's
/// hits show either way; an absent one is silent. `[zoxide] add` (off by
/// default) reports exactly the folders successfully entered: no refresh,
/// search match, preview or failed navigation; a failing or slow `zoxide
/// add` never touches navigation. The zoxide here is the run's fake, by
/// absolute path: the host's real one is never involved.
#[allow(clippy::too_many_lines)]
fn check_recursive_zoxide(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("zox");
    for d in ["proj-top", "deep/a/b/proj-deep", "other", "locked"] {
        fs::create_dir_all(root.join(d))?;
    }
    for f in [
        "proj-top/t.txt",
        "deep/a/b/proj-deep/d.txt",
        "other/o.txt",
        "locked/l.txt",
        "z.txt",
    ] {
        fs::write(root.join(f), "z\n")?;
    }
    fs::create_dir(b.run.root.join("outside-proj"))?;
    let zdir = b.run.zoxide_dir.clone();
    let zoxide = b.run.zoxide.clone();
    let deep = root.join("deep/a/b/proj-deep");
    fs::write(
        zdir.join("list"),
        format!(
            "{}\n{}/gone-proj\n{}/outside-proj\n{}/proj-top\n",
            deep.display(),
            root.display(),
            b.run.root.display(),
            root.display()
        ),
    )?;
    into_normal(b, "into normal by name")?;
    let added = || lines_of(&zdir.join("add.log"));
    let listing = |b: &mut Bindings| -> Result<()> {
        if !model_is(b, &root)? {
            b.run.goto(&root)?;
        }
        b.focus_file_view()?;
        b.settle("root listed", |b| {
            Ok(model_is(b, &root)?
                && !truthy(&recursive(b)?["discovery_order"])
                && paths(b)?.len() == 5
                && !b.key("cursor")?.is_null())
        })
    };
    let search = |b: &mut Bindings, term: &str| -> Result<()> {
        tap("slash")?;
        b.settle("search line", |b| Ok(mode(b)? == "search"))?;
        tap("slash")?;
        b.settle("recursive line", |b| Ok(mode(b)? == "recursive"))?;
        keys(&[term])
    };
    let close = |b: &mut Bindings| -> Result<()> {
        tap("Escape")?;
        b.settle("recursive closed", |b| Ok(mode(b)? == NORMAL))
    };
    let walk_hits = |b: &mut Bindings| -> Result<()> {
        let hits = sorted(rel(b, &root)?);
        require(
            hits == ["deep/a/b/proj-deep", "proj-top"],
            format!("walk hits {hits:?}"),
        )
    };

    // zoxide first: the deep folder ahead of the shallower walk hit, once.
    listing(b)?;
    search(b, "proj")?;
    settled(b, "proj settled")?;
    let hits = rel(b, &root)?;
    require(
        hits.first().map(String::as_str) == Some("deep/a/b/proj-deep"),
        format!("zoxide's folder not first: {hits:?}"),
    )?;
    let count = |name: &str| hits.iter().filter(|h| *h == name).count();
    require(
        count("deep/a/b/proj-deep") == 1 && count("proj-top") == 1,
        format!("a folder twice: {hits:?}"),
    )?;
    require(
        !hits
            .iter()
            .any(|h| h.contains("gone") || h.contains("outside")),
        format!("a deleted or outside folder: {hits:?}"),
    )?;
    let r = recursive(b)?;
    require(
        r["zoxide_note"].is_null(),
        format!("note without a failure: {r}"),
    )?;
    b.run.record("zoxide-first", json!({"hits": hits}))?;
    close(b)?;
    // Slow: the walk's hits at the deadline, with a note.
    fs::write(zdir.join("delay"), "3")?;
    listing(b)?;
    search(b, "proj")?;
    settled(b, "slow zoxide: the walk's hits")?;
    walk_hits(b)?;
    let r = recursive(b)?;
    require(r["zoxide_note"] == "TimedOut", format!("no timeout: {r}"))?;
    // A transient message ("Config reloaded") may hold the bar a few seconds.
    status_has(b, "the timeout note", "zoxide timed out")?;
    close(b)?;
    fs::remove_file(zdir.join("delay"))?;
    // Failing: walk only, reported.
    fs::write(zdir.join("exit"), "3")?;
    listing(b)?;
    search(b, "proj")?;
    settled(b, "failing zoxide: the walk's hits")?;
    let r = recursive(b)?;
    require(
        r["zoxide_note"]
            .as_str()
            .is_some_and(|n| n.starts_with("Failed")),
        format!("no failure: {r}"),
    )?;
    status_has(b, "the failure note", "zoxide failed")?;
    close(b)?;
    fs::remove_file(zdir.join("exit"))?;
    // Waiting for its slot (held before it starts): the deadline still
    // releases the walk.
    listing(b)?;
    b.run.arm("zoxide")?;
    finally(
        b,
        |b| {
            search(b, "proj")?;
            b.settle_for("zoxide held", secs(10), gate_reached)?;
            settled(b, "held zoxide: the walk's hits at the deadline")?;
            let r = recursive(b)?;
            require(
                r["zoxide_note"] == "TimedOut",
                format!("held zoxide not cut: {r}"),
            )
        },
        release_gate,
    )?;
    close(b)?;
    // Absent: no program at the path — walk only, no note.
    let off = zdir.join("zoxide.off");
    fs::rename(&zoxide, &off)?;
    finally(
        b,
        |b| {
            listing(b)?;
            search(b, "proj")?;
            settled(b, "absent zoxide: the walk's hits")?;
            let text = status(b)?;
            require(
                recursive(b)?["zoxide_note"].is_null() && !text.contains("zoxide"),
                format!("absent zoxide reported: {text:?}"),
            )?;
            close(b)
        },
        |_| Ok(fs::rename(&off, &zoxide)?),
    )?;
    // `[zoxide] add` off (the default): nothing is told.
    b.run.goto(&root.join("other"))?;
    b.run.goto(&root)?;
    pause(0.5);
    let told = added()?;
    require(
        told.is_empty(),
        format!("add without [zoxide] add: {told:?}"),
    )?;
    // On: exactly the folders entered.
    b.write_config("[zoxide]\nadd = true\n")?;
    b.settle("add on", |b| {
        Ok(b.run.inspect()?["config"]["zoxide_add"] == true)
    })?;
    b.run.goto(&root.join("proj-top"))?;
    b.settle("path bar entry told", |_| {
        Ok(added()? == [path_text(&root.join("proj-top"))])
    })?;
    b.focus_file_view()?;
    tap("BackSpace")?;
    b.settle("back told", |b| {
        let told = added()?;
        Ok(model_is(b, &root)? && told.last() == Some(&path_text(&root)))
    })?;
    let told = added()?.len();
    // Not told: refresh, a search match, a preview, a failed navigation.
    b.focus_file_view()?;
    tap("F5")?;
    keys(&["-k", "slash", "oth"])?;
    b.settle("a search match", |b| {
        Ok(name_of(&line(b)?["current"]) == "other")
    })?;
    tap("Escape")?;
    b.settle("search closed", |b| Ok(mode(b)? == NORMAL))?;
    keys(&["-k", "F3", "-k", "F3"])?;
    b.run.control(
        "path",
        json!({"text": path_text(&root.join("no-such-folder"))}),
    )?;
    b.settle_for("the failure reported", secs(10), |b| {
        Ok(truthy(&b.key("status_message")?["active"]))
    })?;
    pause(0.8);
    let now = added()?;
    require(
        now.len() == told && model_is(b, &root)?,
        format!("told without an entry: {now:?}"),
    )?;
    // A folder Drake enters but cannot list (mode 000) is not told either:
    // a shell `cd` fails there.
    let locked = root.join("locked");
    chmod(&locked, 0)?;
    finally(
        b,
        |b| {
            // The probe refuses it, or the navigation commits and the listing
            // fails: either way a message, and zoxide is not told.
            b.run.control("path", json!({"text": path_text(&locked)}))?;
            status_has(b, "locked: not readable", "not readable")?;
            pause(0.8);
            let now = added()?;
            require(
                now.len() == told,
                format!("an unlistable folder told: {now:?}"),
            )
        },
        |_| chmod(&locked, 0o755),
    )?;
    // The other route, forced: the probe passes (readable), the navigation is
    // held after it (`navigation` gate), the folder becomes unreadable, then
    // it commits and its listing fails — still not told.
    b.settle("back at the root", |b| model_is(b, &root))?;
    let told = added()?.len();
    b.run.arm("navigation")?;
    finally(
        b,
        |b| {
            b.run.control("path", json!({"text": path_text(&locked)}))?;
            b.settle_for("probe passed, navigation held", secs(10), gate_reached)?;
            chmod(&locked, 0)?;
            b.run.control("release", Value::Null)?;
            b.settle_for("committed into locked", secs(10), |b| model_is(b, &locked))?;
            status_has(b, "its listing failed", "not readable")?;
            pause(0.8);
            let now = added()?;
            require(
                now.len() == told,
                format!("a committed but unlistable folder told: {now:?}"),
            )
        },
        |b| {
            release_gate(b)?;
            chmod(&locked, 0o755)
        },
    )?;
    // A push after Back truncates the forward history, so `goto`'s
    // growing-history wait does not apply: wait for the folder itself.
    let enter =
        |b: &mut Bindings, folder: &Path| -> Result<()> {
            b.run.control("path", json!({"text": path_text(folder)}))?;
            let name = folder.file_name().unwrap_or_default().to_string_lossy();
            b.settle(&format!("in {name}"), |b| {
                Ok(model_is(b, folder)?
                    && truthy(&b.run.last["model_loaded"])
                    && !paths(b)?.is_empty())
            })
        };
    // A failing `zoxide add` leaves navigation alone.
    fs::write(zdir.join("add_exit"), "2")?;
    enter(b, &root.join("other"))?;
    b.focus_file_view()?;
    b.settle("in other, cursor there", |b| {
        Ok(!b.key("cursor")?.is_null())
    })?;
    fs::remove_file(zdir.join("add_exit"))?;
    // A slow `zoxide add`: A, B, C entered quickly are all told, once each.
    fs::write(zdir.join("add_delay"), "1")?;
    let log = zdir.join("add.log");
    if log.exists() {
        fs::remove_file(&log)?;
    }
    let three = ["proj-top", "other", "deep"];
    for d in three {
        enter(b, &root.join(d))?;
    }
    let want = sorted(three.iter().map(|d| path_text(&root.join(d))).collect());
    b.settle_for(
        "A, B and C told",
        secs(10),
        |_| Ok(sorted(added()?) == want),
    )?;
    let now = added()?;
    require(now.len() == 3, format!("a folder told twice: {now:?}"))?;
    fs::remove_file(zdir.join("add_delay"))?;
    b.write_config("")?;
    b.settle("add off again", |b| {
        Ok(b.run.inspect()?["config"]["zoxide_add"] == false)
    })
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_zoxide() {
    session("recursive_zoxide", NORMAL, check_recursive_zoxide);
}

// ---------------------------------------------------------------------------
// recursive_ops

/// Moves the cursor down to `name`, wrapping with Home at the end.
fn cursor_to(b: &mut Bindings, name: &str) -> Result<()> {
    for _ in 0..2 * paths(b)?.len() + 2 {
        if b.cursor_on(name)? {
            return Ok(());
        }
        let before = b.cursor()?;
        tap("Down")?;
        let deadline = Instant::now() + secs(1);
        while b.cursor()? == before && Instant::now() < deadline {
            pause(0.05);
        }
        if b.cursor()? == before {
            tap("Home")?;
            pause(0.2);
        }
    }
    require(b.cursor_on(name)?, format!("no row {name}"))
}

/// The wiki's Search page, "Recursive search", the hit view after operations:
/// only confirmed changes fold into a shown search hit view — a hit trashed,
/// deleted or moved away leaves the list and the marks; undoing that very
/// operation brings it back at its old place, unmarked; a rename keeps the
/// row under its new name (a folder rename carries the hits below it); a new
/// file under a removed name never revives the old row. The cursor stays on
/// a remaining path and never jumps back over a move the user made
/// meanwhile. Commands to the window's own socket are another adapter (as
/// MCP); a second window's operations do not reach this one.
#[allow(clippy::too_many_lines)]
fn check_recursive_ops(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("ops");
    for f in [
        "a/x1.txt",
        "a/x2.txt",
        "a/x3.txt",
        "b/x4.txt",
        "sub/inner/x5.txt",
        "x6.txt",
    ] {
        write(&root.join(f), &format!("{f}\n"))?;
    }
    fs::create_dir(root.join("dst"))?;
    into_normal(b, "normal")?;
    let names = |b: &mut Bindings| -> Result<Vec<String>> { Ok(file_names(&paths(b)?)) };
    let gone_is = |b: &mut Bindings, n: u64| -> Result<bool> { Ok(recursive(b)?["gone"] == n) };
    let idle = |b: &mut Bindings| -> Result<()> {
        b.settle_for("fold idle", secs(10), |b| {
            Ok(!truthy(&recursive(b)?["folding"]))
        })
    };
    let job = |b: &mut Bindings, op: &str, values: Value| -> Result<()> {
        let id = b.run.job(op, values)?;
        b.run.terminal(&id, "ok").map(drop)
    };
    let window_job = |b: &mut Bindings, op: &str| -> Result<()> {
        let id = b.run.window_job(op, Value::Null)?;
        b.run.terminal(&id, "ok").map(drop)
    };
    let mark = |b: &mut Bindings, name: &str| -> Result<()> {
        cursor_to(b, name)?;
        tap("space")?;
        b.settle(&format!("{name} marked"), |b| {
            Ok(marked(b)?.iter().any(|n| n == name))
        })
    };

    // The search hit view of `x`.
    b.run.goto(&root)?;
    b.focus_file_view()?;
    tap("slash")?;
    b.settle("search", |b| Ok(mode(b)? == "search"))?;
    keys(&["-k", "slash", "x"])?;
    b.settle_for("x settled", secs(10), |b| {
        Ok(recursive(b)?["settled"] == true && paths(b)?.len() == 6)
    })?;
    tap("Return")?;
    b.settle("search hit view", |b| {
        Ok(!recursive(b)?["frozen"].is_null() && mode(b)? == NORMAL)
    })?;
    let order = names(b)?;
    // Trash two marked hits with the cursor on one: both leave, marks too,
    // the cursor lands on a remaining row; Ctrl+Z restores them in place.
    mark(b, &order[0])?;
    mark(b, &order[1])?;
    let trashed: BTreeSet<&str> = [order[0].as_str(), order[1].as_str()].into();
    // A trashed cursor lands on the first remaining row after it; a run that
    // starts above the cursor must not push it further down.
    let was = b.cursor()?.unwrap_or_default();
    let expected = if trashed.contains(was.as_str()) {
        let at = order.iter().position(|n| *n == was).unwrap_or(0);
        order[at + 1..]
            .iter()
            .find(|n| !trashed.contains(n.as_str()))
            .unwrap_or(&order[order.len() - 1])
            .clone()
    } else {
        was.clone()
    };
    tap("Delete")?;
    b.settle_for("two hits trashed", secs(10), |b| {
        Ok(!names(b)?.iter().any(|n| trashed.contains(n.as_str())) && gone_is(b, 2)?)
    })?;
    idle(b)?;
    let (sel, shown) = (marked(b)?, names(b)?);
    require(
        sel.is_empty() && shown.len() == 4,
        format!("marks or rows left: {sel:?} {shown:?}"),
    )?;
    let on = b.cursor()?;
    require(
        on.as_deref() == Some(expected.as_str()),
        format!("cursor on {on:?}, not {expected} (was on {was}, order {order:?})"),
    )?;
    let last = recursive(b)?["last_file_op"].clone();
    b.run.record(
        "ops-trashed",
        json!({"names": shown, "cursor": on, "last": last}),
    )?;
    chord(&["ctrl"], "z")?;
    b.settle_for("undo restored them in place", secs(15), |b| {
        Ok(names(b)? == order && gone_is(b, 0)?)
    })?;
    idle(b)?;
    let (sel, at) = (marked(b)?, b.cursor()?);
    require(
        sel.is_empty() && at == on,
        format!("undo moved the cursor or marks: {at:?} {sel:?}"),
    )?;
    // A move away leaves; its undo through the window's socket (another
    // adapter) brings it back.
    job(
        b,
        "move",
        json!({"sources": [path_text(&root.join("a/x3.txt"))], "destination": path_text(&root.join("dst"))}),
    )?;
    b.settle_for("moved hit gone", secs(10), |b| {
        Ok(!names(b)?.iter().any(|n| n == "x3.txt"))
    })?;
    idle(b)?;
    window_job(b, "undo")?;
    b.settle_for("move undone: back in place", secs(10), |b| {
        Ok(names(b)? == order)
    })?;
    // Renames: twice, undo twice, redo — the row follows each step.
    let has =
        |b: &mut Bindings, name: &str| -> Result<bool> { Ok(names(b)?.iter().any(|n| n == name)) };
    job(
        b,
        "rename",
        json!({"path": path_text(&root.join("b/x4.txt")), "new_name": "x4b.txt"}),
    )?;
    b.settle_for("renamed once", secs(10), |b| has(b, "x4b.txt"))?;
    job(
        b,
        "rename",
        json!({"path": path_text(&root.join("b/x4b.txt")), "new_name": "x4c.txt"}),
    )?;
    b.settle_for("renamed twice", secs(10), |b| {
        Ok(has(b, "x4c.txt")? && !has(b, "x4b.txt")?)
    })?;
    window_job(b, "undo")?;
    b.settle_for("undo: x4b", secs(10), |b| has(b, "x4b.txt"))?;
    window_job(b, "undo")?;
    b.settle_for("undo: x4", secs(10), |b| Ok(names(b)? == order))?;
    window_job(b, "redo")?;
    b.settle_for("redo: x4b", secs(10), |b| {
        Ok(has(b, "x4b.txt")? && paths(b)?.len() == 6)
    })?;
    window_job(b, "undo")?;
    b.settle_for("undo again: x4", secs(10), |b| Ok(names(b)? == order))?;
    // A folder rename carries the hit below it.
    job(
        b,
        "rename",
        json!({"path": path_text(&root.join("sub")), "new_name": "sub2"}),
    )?;
    let x5 = path_text(&root.join("sub2/inner/x5.txt"));
    b.settle_for("descendant follows", secs(10), |b| {
        Ok(paths(b)?.contains(&x5))
    })?;
    idle(b)?;
    // Trashed, then a new file under the same name: the row stays gone.
    let x3 = path_text(&root.join("a/x3.txt"));
    job(b, "trash", json!({"paths": [x3]}))?;
    b.settle_for("x3 trashed", secs(10), |b| {
        Ok(!has(b, "x3.txt")? && gone_is(b, 1)?)
    })?;
    job(b, "touch", json!({"path": x3}))?;
    pause(0.5);
    idle(b)?;
    let r = recursive(b)?;
    let shown = names(b)?;
    require(
        !shown.iter().any(|n| n == "x3.txt") && r["gone"] == 1 && !r["frozen"].is_null(),
        format!(
            "a new file revived the old hit: {shown:?} gone={}",
            r["gone"]
        ),
    )?;
    // The user moves the cursor while a fold is held: it is not moved back.
    b.focus_file_view()?;
    cursor_to(b, "x6.txt")?;
    b.run.arm("fold")?;
    let (identifier, moved) = finally(
        b,
        |b| {
            let identifier = b.run.job(
                "trash",
                json!({"paths": [path_text(&root.join("a/x1.txt"))]}),
            )?;
            b.settle_for("fold held", secs(10), gate_reached)?;
            tap("End")?;
            b.settle("user moved the cursor", |b| Ok(!b.cursor_on("x6.txt")?))?;
            Ok((identifier, b.cursor()?))
        },
        release_gate,
    )?;
    b.run.terminal(&identifier, "ok")?;
    b.settle_for("held fold applied", secs(10), |b| Ok(!has(b, "x1.txt")?))?;
    idle(b)?;
    let at = b.cursor()?;
    let shown = names(b)?;
    require(
        at == moved
            || (moved.as_deref() == Some("x1.txt")
                && at.as_ref().is_some_and(|a| shown.contains(a))),
        format!("the fold moved the cursor back: {at:?}"),
    )?;
    // Another window's trash does not reach this search hit view.
    let daemon = b.run.daemon_socket();
    let binary = b.run.binary.clone();
    let run_root = b.run.root.clone();
    let before = window_sockets(&run_root)?;
    let opened = daemon_exchange(
        &daemon,
        &binary,
        json!({"cmd": "Cmd", "command": {"op": "open_window", "path": path_text(&root)}}),
    )?;
    b.settle_for("second window socket", secs(15), |_| {
        Ok(window_sockets(&run_root)?.difference(&before).count() == 1)
    })?;
    let other = window_sockets(&run_root)?
        .difference(&before)
        .next()
        .cloned()
        .ok_or_else(|| Error::Assertion("the second window socket went away".into()))?;
    b.run.record(
        "second-window",
        json!({"opened": opened, "socket": path_text(&other)}),
    )?;
    let shown = names(b)?;
    let x6 = root.join("x6.txt");
    let result = exchange(&other, &json!({"op": "trash", "paths": [path_text(&x6)]}))?;
    require(
        result["result"] == "job_started" || result["result"] == "ok",
        format!("second window trash: {result}"),
    )?;
    wait_until("x6 trashed by the other window", DEFAULT_WAIT, || {
        Ok(!x6.exists())
    })?;
    pause(1.0);
    let now = names(b)?;
    require(
        now == shown,
        format!("another window's operation reached this search hit view: {now:?} vs {shown:?}"),
    )?;
    // Close it through the daemon by the public id OpenWindow returned: the
    // daemon translates it to the window's own id, and exactly that window
    // closes (its socket goes away, this one stays).
    let public = opened["result"]["id"].clone();
    require(
        truthy(&public),
        format!("open_window returned no window id: {opened}"),
    )?;
    let closed = daemon_exchange(
        &daemon,
        &binary,
        json!({"cmd": "Cmd", "command": {"op": "close_window", "window_id": public}}),
    )?;
    require(
        closed["result"]["result"] == "ok",
        format!("daemon close: {closed}"),
    )?;
    // Alone in its process, the window's close ends the process: its socket
    // stops accepting connections. The file itself stays until window
    // teardown runs on close.
    let gone = |_: &mut Bindings| -> Result<bool> {
        match exchange(&other, &json!({"op": "snapshot", "window_id": null})) {
            // Still answering, or an empty reply while the process shuts down.
            Ok(_) | Err(Error::Json(_)) => Ok(false),
            Err(Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                Ok(true)
            }
            Err(e) => Err(e),
        }
    };
    b.settle_for("second window closed", secs(15), gone)?;
    require(
        names(b)? == shown,
        "closing the other window changed this one",
    )?;
    // F5 still says the search hit view is a search result.
    b.focus_file_view()?;
    tap("F5")?;
    status_has(b, "F5 message", "search result")?;
    tap("Escape")
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_ops() {
    session("recursive_ops", NORMAL, check_recursive_ops);
}

// ---------------------------------------------------------------------------
// recursive_fold_hidden, vanish_landing

/// From Home, steps down to `name` in the shown rows, each step awaited.
fn step_to(b: &mut Bindings, name: &str) -> Result<()> {
    tap("Home")?;
    for _ in 0..=sorted_paths(b)?.len() {
        if b.cursor_on(name)? {
            return Ok(());
        }
        let before = b.cursor()?;
        tap("Down")?;
        b.settle(&format!("cursor moved toward {name}"), |b| {
            Ok(b.cursor()? != before)
        })?;
    }
    require(b.cursor_on(name)?, format!("no row {name}"))
}

fn shown_names(b: &mut Bindings) -> Result<Vec<String>> {
    Ok(file_names(&sorted_paths(b)?))
}

/// A search hit view frozen with hidden files shown keeps its dot-file hits
/// in the model when hidden files are switched off; the filter only hides
/// them. A fold counts the rows it takes out before the cursor in shown
/// rows: trashing the first and third shown hits with the cursor on the
/// third lands on the fourth; trashing the last lands on the new last.
///
/// The case needs dot hits before the first plain one. Hits come in walk
/// order, and only depth is ordered (breadth-first); within a folder the
/// order is the filesystem's (tmpfs lists the newest first). So the dot hits
/// are in the root and the plain ones a level below, in `sub`.
fn check_recursive_fold_hidden(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("foldhidden");
    fs::create_dir_all(root.join("sub"))?;
    for i in 1..7 {
        fs::write(root.join(format!(".q{i}.txt")), "dot\n")?;
    }
    for i in 7..12 {
        fs::write(root.join("sub").join(format!("q{i}.txt")), "plain\n")?;
    }
    let wid = b.window_id()?;
    into_normal(b, "normal")?;
    let names = |b: &mut Bindings| -> Result<Vec<String>> { Ok(file_names(&paths(b)?)) };
    let toggle_hidden = |b: &mut Bindings| -> Result<()> {
        let reply = b.act(&wid, "view.hidden", Value::Null)?;
        require(reply["result"] == "ok", "view.hidden")
    };

    b.run.goto(&root)?;
    toggle_hidden(b)?;
    b.settle("dot-files shown", |b| Ok(shown_names(b)?.len() == 7))?;
    b.focus_file_view()?;
    tap("slash")?;
    b.settle("search", |b| Ok(mode(b)? == "search"))?;
    keys(&["-k", "slash", "q"])?;
    b.settle_for("q settled", secs(10), |b| {
        Ok(recursive(b)?["settled"] == true && names(b)?.len() == 11)
    })?;
    tap("Return")?;
    b.settle("search hit view", |b| {
        Ok(!recursive(b)?["frozen"].is_null() && mode(b)? == NORMAL)
    })?;
    let model_order = names(b)?;
    finally(
        b,
        |b| {
            toggle_hidden(b)?;
            b.settle("dot hits filtered", |b| Ok(shown_names(b)?.len() == 5))?;
            let now = names(b)?;
            require(
                now == model_order,
                format!("the model lost rows: {now:?} vs {model_order:?}"),
            )?;
            let shown = shown_names(b)?;
            let plain: Vec<String> = model_order
                .iter()
                .filter(|n| !n.starts_with('.'))
                .cloned()
                .collect();
            require(
                shown == plain,
                format!("filter reordered: {shown:?} vs {model_order:?}"),
            )?;
            let first = model_order.iter().position(|n| *n == shown[0]).unwrap_or(0);
            let dots_before = model_order[..first]
                .iter()
                .filter(|n| n.starts_with('.'))
                .count();
            require(
                dots_before >= 2,
                format!(
                    "the case needs two dot hits before {}: {model_order:?}",
                    shown[0]
                ),
            )?;
            b.focus_file_view()?;
            step_to(b, &shown[0])?;
            tap("space")?;
            step_to(b, &shown[2])?;
            tap("space")?;
            let pair = sorted(vec![shown[0].clone(), shown[2].clone()]);
            b.settle("two marked", |b| Ok(marked(b)? == pair))?;
            tap("Delete")?;
            b.settle_for("two hits trashed", secs(10), |b| {
                let now = shown_names(b)?;
                Ok(!now.contains(&shown[0])
                    && !now.contains(&shown[2])
                    && recursive(b)?["gone"] == 2)
            })?;
            b.settle_for("fold idle", secs(10), |b| {
                Ok(!truthy(&recursive(b)?["folding"]))
            })?;
            b.settle(&format!("cursor on {}", shown[3]), |b| {
                b.cursor_on(&shown[3])
            })?;
            // The last shown hit: the cursor lands on the new last row.
            let rest = shown_names(b)?;
            let (last, before_last) = (&rest[rest.len() - 1], &rest[rest.len() - 2]);
            step_to(b, last)?;
            tap("Delete")?;
            b.settle_for("last hit trashed", secs(10), |b| {
                Ok(!shown_names(b)?.contains(last) && recursive(b)?["gone"] == 3)
            })?;
            b.settle_for("fold idle", secs(10), |b| {
                Ok(!truthy(&recursive(b)?["folding"]))
            })?;
            b.settle(&format!("cursor on {before_last}"), |b| {
                b.cursor_on(before_last)
            })?;
            let (now, at) = (shown_names(b)?, b.cursor()?);
            b.run.record(
                "fold-hidden",
                json!({"model_order": model_order, "shown": now, "cursor": at}),
            )
        },
        |_| tap("Escape"),
    )
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_fold_hidden() {
    session("recursive_fold_hidden", NORMAL, check_recursive_fold_hidden);
}

// ---------------------------------------------------------------------------
// recursive_sort

/// The wiki's Views page, "Sorting", on a search hit view: a column title
/// sorts the hits without restarting the walk, hits of a changed term arrive
/// in that order, Info sorts by its typed key and Folder by the hit's folder;
/// a fold counts the rows it takes before the cursor in the sorted order and
/// undo puts rows back in it; leaving the hit list brings the folder's sort
/// back and the next hit list starts in discovery order.
///
/// Name, size and line count disagree on purpose: by name a…e, by size
/// e d c b a, by lines c e a d b. Hits come breadth-first: c and a, then e
/// and b in `deep`, then d in `deep/deeper`.
#[allow(clippy::too_many_lines)]
fn check_recursive_sort(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("sorting");
    fs::create_dir_all(root.join("deep/deeper"))?;
    // (path, size in bytes, lines)
    for (path, size, lines) in [
        ("c.txt", 300, 1),
        ("a.txt", 500, 3),
        ("deep/e.txt", 100, 2),
        ("deep/b.txt", 400, 5),
        ("deep/deeper/d.txt", 200, 4),
    ] {
        let mut text = "x".repeat(size - lines);
        for _ in 0..lines {
            text.insert(0, '\n');
        }
        let text: String = text.chars().rev().collect();
        require(text.len() == size, format!("{path}: fixture size"))?;
        fs::write(root.join(path), text)?;
    }
    into_normal(b, "normal")?;
    b.run.goto(&root)?;
    b.focus_file_view()?;
    ensure_detail(b)?;
    let names = shown_names;
    let click = |b: &mut Bindings, title: &str| -> Result<()> {
        let reply = b.run.control("click-label", json!({"label": title}))?;
        require(reply["ok"] == true, format!("click {title}: {reply}"))
    };
    let shows = |b: &mut Bindings, what: &str, want: &[&str]| -> Result<()> {
        b.settle(what, |b| Ok(names(b)? == want))
    };
    let log = b.run.root.join("gui.log");

    // One alternative per file, so the term can lose and gain hits without
    // going empty (an empty line shows the folder again).
    let term = "a.t|c.t|e.t|b.t|d.t";
    open_recursive(b, false)?;
    let mark = log_size(&log)?;
    keys(&[term])?;
    settled(b, "five hits")?;
    let session = recursive(b)?["session"].clone();
    let found = names(b)?;
    require(
        recursive(b)?["hit_sort"].is_null() && found.len() == 5,
        format!("a new hit list is not in discovery order: {found:?}"),
    )?;
    require(
        found.iter().position(|n| n == "d.txt") == Some(4),
        format!("not breadth-first: {found:?}"),
    )?;

    // Column titles sort the hits; the walk is not started again.
    click(b, "Size")?;
    shows(b, "by size", &["e.txt", "d.txt", "c.txt", "b.txt", "a.txt"])?;
    click(b, "Size")?;
    shows(
        b,
        "by size, descending",
        &["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"],
    )?;
    click(b, "Name")?;
    shows(b, "by name", &["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"])?;
    // Info sorts by the values read so far, as in a folder: the shown rows
    // read theirs on bind, so give them a moment first.
    pause(1.0);
    click(b, "Info")?;
    b.settle_for("by lines (Info)", secs(10), |b| {
        Ok(names(b)? == ["c.txt", "e.txt", "a.txt", "d.txt", "b.txt"])
    })?;
    click(b, "Folder")?;
    b.settle("by folder", |b| {
        let n = names(b)?;
        Ok(n.len() == 5 && n[4] == "d.txt" && n[2..4].iter().all(|x| x == "e.txt" || x == "b.txt"))
    })?;
    let r = recursive(b)?;
    let starts = log_since(&log, mark)?
        .matches("recursive: walk start")
        .count();
    require(
        r["session"] == session && starts == 1,
        format!(
            "sorting restarted the walk: {starts} starts, session {} vs {session}",
            r["session"]
        ),
    )?;
    b.run.record(
        "recursive-sort-columns",
        json!({"discovery": found, "session": session, "hit_sort": r["hit_sort"]}),
    )?;

    // A changed term: its hits arrive in the chosen order.
    click(b, "Size")?;
    shows(
        b,
        "by size again",
        &["e.txt", "d.txt", "c.txt", "b.txt", "a.txt"],
    )?;
    for _ in 0.."|d.t".len() {
        tap("BackSpace")?;
    }
    b.settle_for("d left, the rest by size", secs(10), |b| {
        Ok(is_settled(b)? && names(b)? == ["e.txt", "c.txt", "b.txt", "a.txt"])
    })?;
    keys(&["|d.t"])?;
    b.settle_for("d back between e and c", secs(10), |b| {
        Ok(is_settled(b)? && names(b)? == ["e.txt", "d.txt", "c.txt", "b.txt", "a.txt"])
    })?;
    require(
        recursive(b)?["session"] == session,
        "a changed term walked again",
    )?;
    b.run
        .screenshot_sized("recursive-sorted-by-size", 1100, 520)?;

    // A fold in the sorted list: the cursor on c with e marked too; both go
    // and the cursor lands on b, the first remaining row after c.
    chord(&["shift"], "Return")?;
    b.settle("hit list confirmed", |b| {
        Ok(!recursive(b)?["frozen"].is_null() && mode(b)? == NORMAL)
    })?;
    b.focus_file_view()?;
    step_to(b, "e.txt")?;
    tap("space")?;
    step_to(b, "c.txt")?;
    tap("space")?;
    b.settle("c and e marked", |b| Ok(marked(b)? == ["c.txt", "e.txt"]))?;
    tap("Delete")?;
    b.settle_for("c and e trashed", secs(10), |b| {
        Ok(names(b)? == ["d.txt", "b.txt", "a.txt"] && recursive(b)?["gone"] == 2)
    })?;
    b.settle_for("fold idle", secs(10), |b| {
        Ok(!truthy(&recursive(b)?["folding"]))
    })?;
    b.settle("cursor on b, after c in the sorted list", |b| {
        b.cursor_on("b.txt")
    })?;
    chord(&["ctrl"], "z")?;
    b.settle_for("undo puts them back in size order", secs(15), |b| {
        Ok(
            names(b)? == ["e.txt", "d.txt", "c.txt", "b.txt", "a.txt"]
                && recursive(b)?["gone"] == 0,
        )
    })?;
    let rows = names(b)?;
    b.run.record("recursive-sort-fold", json!({"rows": rows}))?;

    // Leaving: the folder's own sort is back, unchanged by the hit list.
    tap("Escape")?;
    b.settle("left the hit list", |b| {
        Ok(recursive(b)?["frozen"].is_null() && model_is(b, &root)?)
    })?;
    b.settle("the folder sorted by name again", |b| {
        Ok(names(b)? == ["deep", "a.txt", "c.txt"])
    })?;
    open_recursive(b, false)?;
    keys(&[term])?;
    settled(b, "five hits again")?;
    let again = names(b)?;
    require(
        recursive(b)?["hit_sort"].is_null() && again.iter().position(|n| n == "d.txt") == Some(4),
        format!("the next hit list kept the sort: {again:?}"),
    )?;
    tap("Escape")?;
    b.run.record("recursive-sort-left", json!({"again": again}))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_sort() {
    session("recursive_sort", NORMAL, check_recursive_sort);
}

/// Hits that stream into a sorted hit list land in place: with Size chosen
/// before the first hit shows, every look at the whole list while thousands
/// of hits arrive finds it in size order. The walk's breadth-first order
/// and the sizes disagree (a shuffled permutation), so an unsorted tail
/// would show as order breaks.
fn check_recursive_sort_streaming(b: &mut Bindings) -> Result<()> {
    const FILES: usize = 4000;
    let root = b.run.root.join("streaming");
    let mut sizes: Vec<usize> = (1..=FILES).collect();
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for i in (1..FILES).rev() {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let j = usize::try_from(x >> 33).unwrap_or(0) % (i + 1);
        sizes.swap(i, j);
    }
    for (i, size) in sizes.iter().enumerate() {
        let dir = root.join(format!("d{:02}", i % 40));
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(format!("f{i:04}.txt")), vec![b'x'; *size])?;
    }
    into_normal(b, "normal")?;
    b.run.goto(&root)?;
    b.focus_file_view()?;
    ensure_detail(b)?;
    b.run.arm("hits")?;
    finally(
        b,
        |b| {
            open_recursive(b, false)?;
            keys(&["txt"])?;
            b.settle_for("the first hits held", secs(10), gate_reached)?;
            let reply = b.run.control("click-label", json!({"label": "Size"}))?;
            require(reply["ok"] == true, format!("click Size: {reply}"))?;
            b.settle("sorted by size", |b| {
                Ok(recursive(b)?["hit_sort"] == "size Ascending")
            })
        },
        release_gate,
    )?;
    let (mut looks, mut unsorted, mut seen) = (0u32, Vec::new(), Vec::new());
    let deadline = Instant::now() + secs(60);
    loop {
        let state = b.run.inspect()?;
        let rows = state["shown_rows"].as_u64().unwrap_or(0);
        let breaks = state["size_order_breaks"].as_u64().unwrap_or(0);
        looks += 1;
        if seen.last() != Some(&rows) {
            seen.push(rows);
        }
        if breaks > 0 {
            unsorted.push(json!({"rows": rows, "breaks": breaks}));
        }
        if rows == u64::try_from(FILES).unwrap_or(0)
            && state["keys"]["recursive"]["settled"] == true
        {
            break;
        }
        require(
            Instant::now() < deadline,
            format!("not all hits shown after 60 s: {rows} rows"),
        )?;
    }
    b.run.record(
        "recursive-sort-streaming",
        json!({"looks": looks, "row_counts": seen, "unsorted": unsorted}),
    )?;
    require(
        seen.len() > 2,
        format!("the hits did not stream in steps: {seen:?}"),
    )?;
    require(
        unsorted.is_empty(),
        format!("arriving hits showed out of size order: {unsorted:?}"),
    )?;
    tap("Escape")
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_sort_streaming() {
    session(
        "recursive_sort_streaming",
        NORMAL,
        check_recursive_sort_streaming,
    );
}

/// When the cursor's file vanishes, the cursor lands on the first remaining
/// row after it, else on the last one before it (the wiki's Selection and
/// Marks page, "When files change"):
/// past a marked block the cursor's operation took along, at the end of the
/// list, and for a file removed outside Drake.
fn check_vanish_landing(b: &mut Bindings) -> Result<()> {
    let folder = b.run.root.join("vanish");
    fs::create_dir(&folder)?;
    for i in 1..7 {
        fs::write(folder.join(format!("v{i}.txt")), "vanish fixture\n")?;
    }
    into_normal(b, "normal")?;
    b.run.goto(&folder)?;
    b.focus_file_view()?;
    b.settle("listed", |b| {
        Ok(shown_names(b)? == ["v1.txt", "v2.txt", "v3.txt", "v4.txt", "v5.txt", "v6.txt"])
    })?;
    // A marked block with the cursor on its first row: both go, the cursor
    // lands after the block, not on the row before it.
    step_to(b, "v3.txt")?;
    tap("space")?;
    step_to(b, "v2.txt")?;
    tap("space")?;
    b.settle("v2 and v3 marked", |b| {
        Ok(marked(b)? == ["v2.txt", "v3.txt"] && b.cursor_on("v2.txt")?)
    })?;
    tap("Delete")?;
    b.settle_for("block trashed, cursor after it", secs(10), |b| {
        Ok(shown_names(b)? == ["v1.txt", "v4.txt", "v5.txt", "v6.txt"]
            && b.cursor_on("v4.txt")?
            && marked(b)?.is_empty())
    })?;
    // The last row: nothing follows, the row before takes the cursor.
    step_to(b, "v6.txt")?;
    tap("Delete")?;
    b.settle_for("last trashed, cursor before it", secs(10), |b| {
        Ok(!shown_names(b)?.iter().any(|n| n == "v6.txt")
            && b.cursor_on("v5.txt")?
            && marked(b)?.is_empty())
    })?;
    // Removed outside Drake from between two rows: the folder watch lands on
    // the row after it, not the one before.
    step_to(b, "v4.txt")?;
    fs::remove_file(folder.join("v4.txt"))?;
    b.settle_for("external delete mid-list, cursor after it", secs(10), |b| {
        Ok(shown_names(b)? == ["v1.txt", "v5.txt"] && b.cursor_on("v5.txt")?)
    })?;
    // The first row removed outside Drake: the row after it.
    step_to(b, "v1.txt")?;
    fs::remove_file(folder.join("v1.txt"))?;
    b.settle_for("external delete, cursor after it", secs(10), |b| {
        Ok(shown_names(b)? == ["v5.txt"] && b.cursor_on("v5.txt")?)
    })
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn vanish_landing() {
    session("vanish_landing", NORMAL, check_vanish_landing);
}

// ---------------------------------------------------------------------------
// trash_watchdog

/// The wiki's File Operation Engine page, trash batches: a trash child held
/// after `go` stalls, is killed and checked; the dialog offers Retry and
/// Delete permanently; the trashed part is one undo entry; the not-trashed
/// files are marked again in the same listing unless the user changed the
/// marks; a cancel stops at the next file. Each case on a fresh folder.
#[allow(clippy::too_many_lines)]
fn check_trash_watchdog(b: &mut Bindings) -> Result<()> {
    let wid = b.window_id()?;
    let start_mode = mode(b)?;
    into_normal(b, "normal")?;
    b.write_config("[timeouts]\nmutate_ms = 1500\n")?;
    b.settle_for("stall limit loaded", secs(10), |b| {
        Ok(b.run.inspect()?["config"]["mutate_ms"] == 1500)
    })?;
    let log = b.run.root.join("gui.log");
    let selection_len = |b: &mut Bindings| -> Result<usize> {
        Ok(array(&b.run.inspect()?["snapshot"]["selection"], "selection")?.len())
    };
    let fixture = |b: &mut Bindings, name: &str, n: usize| -> Result<PathBuf> {
        let d = b.run.root.join(name);
        fs::create_dir(&d)?;
        for i in 0..n {
            fs::write(d.join(format!("t{i:05}.txt")), "x\n")?;
        }
        b.run.goto(&d)?;
        b.focus_file_view()?;
        b.settle_for(&format!("{n} listed"), secs(20), |b| {
            Ok(sorted_paths(b)?.len() == n.min(200))
        })?;
        Ok(d)
    };
    let trash_all = |b: &mut Bindings, n: usize| -> Result<()> {
        let reply = b.act(&wid, "select.all", Value::Null)?;
        require(reply["result"] == "ok", "select all")?;
        b.settle_for("all marked", secs(10), |b| Ok(selection_len(b)? == n))?;
        tap("Delete")
    };
    let focus_button = |b: &mut Bindings, label: &str| -> Result<()> {
        for _ in 0..8 {
            if b.key("focus_label")? == label {
                return Ok(());
            }
            tap("Tab")?;
            pause(0.1);
        }
        let focused = b.key("focus_label")?;
        require(focused == label, format!("no button {label:?}: {focused}"))
    };
    let popup_open = |b: &mut Bindings| -> Result<bool> { Ok(truthy(&b.key("popup_open")?)) };
    let no_jobs = |b: &mut Bindings| -> Result<bool> { Ok(!truthy(&b.run.inspect()?["jobs"])) };
    let hold = |b: &mut Bindings, hold: &str| -> Result<()> {
        b.run.control("trash-hold", json!({"hold": hold})).map(drop)
    };
    let first_job =
        |b: &mut Bindings| -> Result<Value> { Ok(b.run.inspect()?["jobs"][0]["id"].clone()) };

    // Stall after go: 40 trashed, the in-flight one present, the rest not started.
    let d = fixture(b, "tw-stall", 200)?;
    let mark = log_size(&log)?;
    hold(b, "after-go:40")?;
    trash_all(b, 200)?;
    b.settle_for("trash row counts", secs(10), |b| {
        Ok(array(&b.run.inspect()?["rows"], "rows")?.iter().any(|r| {
            r["widgets"].as_array().is_some_and(|ws| {
                ws.iter()
                    .any(|w| w["text"].as_str().unwrap_or("").contains(" of 200"))
            })
        }))
    })?;
    // A file arriving meanwhile is never marked by the remark.
    fs::write(d.join("arrival.txt"), "new\n")?;
    b.settle_for("stall dialog", secs(20), popup_open)?;
    require(
        log_since(&log, mark)?.contains("trash: stall dialog retry=160 delete=160"),
        "dialog counts",
    )?;
    let left = dir_names(&d)?;
    require(
        left.len() == 161 && left.iter().any(|n| n == "arrival.txt"),
        format!("left {}", left.len()),
    )?;
    tap("Escape")?;
    b.settle("dialog left", |b| Ok(!popup_open(b)?))?;
    let remarked: Vec<String> = left
        .iter()
        .filter(|n| *n != "arrival.txt")
        .cloned()
        .collect();
    b.settle_for("not-trashed marked again", secs(10), |b| {
        Ok(marked(b)? == remarked)
    })?;
    let (count, history) = (marked(b)?.len(), b.run.inspect()?["history_depth"].clone());
    b.run.record(
        "trash-stall",
        json!({"left": left.len(), "marked": count, "history": history}),
    )?;
    chord(&["ctrl"], "z")?;
    let t0 = Instant::now();
    b.settle_for("undo restores exactly the 40", secs(60), |b| {
        Ok(entry_count(&d)? == 201 && no_jobs(b)?)
    })?;
    let seconds = (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    b.run.record("trash-undo-40", json!({"seconds": seconds}))?;

    // Retry: the rest goes; two undos, Retry's first.
    let d = fixture(b, "tw-retry", 60)?;
    hold(b, "after-go:20")?;
    trash_all(b, 60)?;
    b.settle_for("stall dialog", secs(20), popup_open)?;
    focus_button(b, "Retry 40")?;
    tap("space")?;
    b.settle_for("retry trashed the rest", secs(30), |_| {
        Ok(entry_count(&d)? == 0)
    })?;
    chord(&["ctrl"], "z")?;
    b.settle_for("first undo: the retry's 40", secs(60), |b| {
        Ok(entry_count(&d)? == 40 && no_jobs(b)?)
    })?;
    chord(&["ctrl"], "z")?;
    b.settle_for("second undo: the first 20", secs(60), |b| {
        Ok(entry_count(&d)? == 60 && no_jobs(b)?)
    })?;

    // Delete permanently: a file replaced before the confirmation stays.
    let d = fixture(b, "tw-delete", 40)?;
    hold(b, "after-go:10")?;
    trash_all(b, 40)?;
    b.settle_for("stall dialog", secs(20), popup_open)?;
    let victim = d.join("t00030.txt");
    fs::remove_file(&victim)?;
    fs::write(&victim, "replaced\n")?;
    focus_button(b, "Delete permanently 30")?;
    tap("space")?;
    b.settle("confirmation", popup_open)?;
    focus_button(b, "Delete")?;
    tap("space")?;
    b.settle_for("deleted all but the replaced file", secs(30), |_| {
        Ok(dir_names(&d)? == ["t00030.txt"])
    })?;
    require(
        fs::read_to_string(&victim)? == "replaced\n",
        "the replacement survived",
    )?;

    // Cancel mid-trash: stops at the next file, the rest stays marked.
    let d = fixture(b, "tw-cancel", 200)?;
    let release = b.run.root.join("tw-release");
    hold(b, &format!("lstat2:50@{}", release.display()))?;
    trash_all(b, 200)?;
    b.settle_for("held at 50", secs(20), |_| Ok(entry_count(&d)? == 150))?;
    let job = first_job(b)?;
    b.run
        .command("cancel_job", json!({"window_id": wid, "id": job}))?;
    pause(0.3);
    fs::write(&release, "")?;
    status_has(b, "cancelled message", "cancelled")?;
    require(entry_count(&d)? == 150, "stopped at the next file")?;
    b.settle_for(
        "the rest marked",
        secs(10),
        |b| Ok(selection_len(b)? == 150),
    )?;

    // The user clears the marks while the trash runs: nothing is marked again.
    let d = fixture(b, "tw-marks", 100)?;
    let release2 = b.run.root.join("tw-release2");
    hold(b, &format!("lstat2:20@{}", release2.display()))?;
    trash_all(b, 100)?;
    b.settle_for("held at 20", secs(20), |_| Ok(entry_count(&d)? == 80))?;
    tap("Escape")?;
    b.settle("marks cleared", |b| Ok(marked(b)?.is_empty()))?;
    let job = first_job(b)?;
    b.run
        .command("cancel_job", json!({"window_id": wid, "id": job}))?;
    pause(0.3);
    fs::write(&release2, "")?;
    b.settle_for("cancelled", secs(20), no_jobs)?;
    pause(1.0);
    let count = marked(b)?.len();
    require(
        count == 0,
        format!("the user's cleared marks were overridden: {count}"),
    )?;
    b.write_config("")?;
    // Leave the window in its start mode, in `A`, focus in the file view.
    if start_mode != NORMAL {
        let reply = b.act(&wid, "mode.normal-shallow", Value::Null)?;
        require(reply["result"] == "ok", "back to shallow")?;
    }
    let a = b.run.a.clone();
    b.run.goto(&a)?;
    for _ in 0..4 {
        if b.key("scope")? == "file-view" {
            break;
        }
        tap("F6")?;
        pause(0.15);
    }
    b.focus_file_view()
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn trash_watchdog() {
    session("trash_watchdog", NORMAL, check_trash_watchdog);
}

// ---------------------------------------------------------------------------
// symlink_rows

/// `inspect` → `field` (an object keyed by path) keyed by file name.
fn by_name(b: &mut Bindings, field: &str) -> Result<Value> {
    let value = b.run.inspect()?[field].clone();
    let object = value
        .as_object()
        .ok_or_else(|| Error::Json(format!("{field} is not an object: {value}")))?;
    Ok(Value::Object(
        object
            .iter()
            .map(|(p, v)| (name_of(&Value::String(p.clone())), v.clone()))
            .collect(),
    ))
}

/// Symbolic links look like what they point to: a link to a folder sorts
/// and shows as a folder, a link to a file shows its target's type, a broken
/// one is dimmed; every link carries the arrow emblem. The link itself stays
/// a link (`is_dir` false; operations and the walk never follow it). Targets
/// are resolved off the loop in bounded chunks; a folder of 2,000 links
/// stays responsive. Path completion offers a folder link with a trailing
/// `/`.
fn check_symlink_rows(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("lnk");
    fs::create_dir_all(root.join("real"))?;
    fs::write(root.join("real/inside.txt"), "x\n")?;
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(png.len() + 2992, 0);
    fs::write(root.join("f.png"), png)?;
    symlink(root.join("real"), root.join("link-dir"))?;
    symlink(root.join("f.png"), root.join("link-file"))?;
    symlink(root.join("missing"), root.join("link-broken"))?;
    symlink(root.join("link-file"), root.join("link-link"))?;
    fs::write(root.join("sheet.xlsx"), b"PK\x03\x04")?;
    fs::write(root.join("deck.odp"), b"PK\x03\x04")?;
    symlink(root.join("sheet.xlsx"), root.join("link-sheet"))?;
    symlink(root.join("deck.odp"), root.join("link-deck"))?;
    let many = b.run.root.join("many-links");
    fs::create_dir(&many)?;
    for i in 0..2000 {
        let target = if i % 2 == 1 {
            root.join("real")
        } else {
            root.join("f.png")
        };
        symlink(target, many.join(format!("l{i:04}")))?;
    }
    let head = |b: &mut Bindings, n: usize| -> Result<Vec<String>> {
        let rows = sorted_paths(b)?;
        Ok(file_names(&rows[..n.min(rows.len())]))
    };
    b.run.goto(&root)?;
    b.focus_file_view()?;
    ensure_detail(b)?;
    let want = json!({"link-dir": "Dir", "link-file": "File", "link-broken": "Broken", "link-link": "File",
                      "link-sheet": "File", "link-deck": "File"});
    b.settle_for("links resolved", secs(15), |b| {
        Ok(by_name(b, "links")? == want)
    })?;
    // Type and Size describe the target, not the link.
    let want_cells = json!({
        "link-dir": ["→ Folder", "—"],
        "link-file": ["→ PNG image", "2.9 KiB"],
        "link-broken": ["Broken link", "—"],
        "link-link": ["→ PNG image", "2.9 KiB"],
        "link-sheet": ["→ Excel spreadsheet", "4 B"],
        "link-deck": ["→ ODF presentation", "4 B"],
    });
    b.settle_for("link cells describe the targets", secs(10), |b| {
        Ok(by_name(b, "link_cells")? == want_cells)
    })?;
    // The Type column fits a link's arrow and target type as it fits a plain
    // type: the columns are fitted again once the links resolved.
    b.run.set_window_size(1400, 420)?;
    pause(1.0);
    let cut = by_name(b, "link_type_cut")?;
    b.run.record("link-type-cut", json!({"cut": cut}))?;
    b.settle_for("no link's Type is cut at 1400 px", secs(10), |b| {
        let cut = by_name(b, "link_type_cut")?;
        Ok(cut
            .as_object()
            .is_some_and(|c| c.len() == 6 && c.values().all(|v| v == false)))
    })?;
    let themes = b.run.root.join("config/drake/themes");
    fs::create_dir_all(&themes)?;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../drake/themes");
    for preset in ["nord", "gruvbox-light"] {
        fs::copy(
            source.join(format!("{preset}.toml")),
            themes.join(format!("{preset}.toml")),
        )?;
        b.write_config(&format!("[theme]\npreset = \"{preset}\"\n"))?;
        pause(1.5);
        b.run
            .screenshot_sized(&format!("symlink-types-{preset}"), 1400, 420)?;
    }
    b.write_config("")?;
    pause(1.0);
    // The folders' tier follows by one coalesced re-sort (RESORT_GAP).
    b.settle_for("the folder link sorts with the folders", secs(10), |b| {
        Ok(sorted(head(b, 2)?) == ["link-dir", "real"])
    })?;
    // A folder link made while the folder is shown: it arrives through the
    // watch already as a folder link, no reload.
    symlink(root.join("real"), root.join("new-link"))?;
    b.settle_for("a new folder link joins the folders", secs(10), |b| {
        Ok(
            by_name(b, "links")?["new-link"] == "Dir"
                && head(b, 3)?.iter().any(|n| n == "new-link"),
        )
    })?;
    b.run.screenshot_sized("symlink-rows-detail", 900, 360)?;
    tap("F4")?;
    b.settle("grid view", |b| Ok(b.key("view")? == "Thumb"))?;
    pause(0.5);
    b.run.screenshot_sized("symlink-rows-grid", 900, 360)?;
    tap("F4")?;
    b.settle("detail again", |b| Ok(b.key("view")? == "Detail"))?;
    // The link stays a link for operations: a copy copies the link.
    let dest = b.run.dest.clone();
    let id = b.run.job(
        "copy",
        json!({"sources": [path_text(&root.join("link-dir"))], "destination": path_text(&dest)}),
    )?;
    b.run.terminal(&id, "ok")?;
    require(
        fs::symlink_metadata(dest.join("link-dir")).is_ok_and(|m| m.file_type().is_symlink()),
        "a copy followed the folder link",
    )?;
    // A folder of 2,000 links: resolved in bounded chunks, the window stays live.
    b.run.goto(&many)?;
    b.settle_for("2,000 links resolved", secs(60), |b| {
        let links = b.run.inspect()?["links"].clone();
        Ok(links
            .as_object()
            .is_some_and(|l| l.len() == 200 && l.values().all(|k| k == "Dir" || k == "File")))
    })?;
    b.focus_file_view()?;
    tap("End")?;
    b.settle_for("the window answers keys", secs(10), |b| {
        Ok(cursor_name(&b.state()?).as_deref() == Some("l1999"))
    })?;
    // Path completion offers the folder link with `/`.
    b.run.goto(&root)?;
    chord(&["ctrl"], "l")?;
    chord(&["ctrl"], "u")?;
    b.settle("path entry cleared", |b| {
        Ok(!truthy(&b.run.inspect()?["path_text"]))
    })?;
    keys(&[&format!("{}/link-d", root.display())])?;
    pause(1.0);
    tap("Tab")?;
    b.settle_for("folder link completed", secs(10), |b| {
        Ok(b.run.inspect()?["path_text"]
            .as_str()
            .unwrap_or("")
            .ends_with("link-dir/"))
    })?;
    tap("Escape")
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn symlink_rows() {
    session("symlink_rows", NORMAL, check_symlink_rows);
}

// ---------------------------------------------------------------------------
// link_form

const NUMBERED: [&str; 2] = [
    "Link name numbered: the target's own name exists here.",
    "info",
];
const NAME_TAKEN: [&str; 2] = ["Name already exists here: choose another.", "danger"];
const NAME_INVALID: [&str; 2] = ["A name can't be . or .. or contain a slash.", "danger"];
const BROKEN: [&str; 2] = ["Target missing: the link will be broken.", "info"];
const NO_FILE: [&str; 2] = [
    "Target missing: a hard link needs an existing file.",
    "danger",
];
const FOLDER: [&str; 2] = ["Folders can't be hard-linked.", "danger"];

/// The expected note lines, as [`link_notes`] reports them.
fn notes_of(notes: &[[&str; 2]]) -> Value {
    Value::Array(notes.iter().map(|[t, tone]| json!([t, tone])).collect())
}

fn raw_notes(b: &mut Bindings) -> Result<Vec<Value>> {
    Ok(array(&b.run.control("link-notes", Value::Null)?["notes"], "notes")?.clone())
}

/// Note line `index` of the form; null when the form has fewer.
fn raw_note(b: &mut Bindings, index: usize) -> Result<Value> {
    Ok(raw_notes(b)?.get(index).cloned().unwrap_or(Value::Null))
}

/// The form's note lines as `[text, tone]` pairs.
fn link_notes(b: &mut Bindings) -> Result<Value> {
    Ok(Value::Array(
        raw_notes(b)?
            .iter()
            .map(|n| json!([n["text"], n["tone"]]))
            .collect(),
    ))
}

fn button(b: &mut Bindings, label: &str) -> Result<Value> {
    b.run
        .control("click-label", json!({"label": label, "look": true}))
}

fn label_place(b: &mut Bindings, text: &str) -> Result<Value> {
    b.run.control("label", json!({"text": text}))
}

fn coordinate(value: &Value) -> f64 {
    value.as_f64().unwrap_or(0.0)
}

/// Every path below `root`, relative and sorted; symbolic links are not
/// followed.
fn entries(root: &Path) -> Result<Vec<String>> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().into_owned());
            }
            if entry.file_type()?.is_dir() {
                walk(root, &path, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort();
    Ok(out)
}

fn same_file(a: &Path, b: &Path) -> Result<bool> {
    let (a, b) = (fs::metadata(a)?, fs::metadata(b)?);
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

/// New › Symlink / Hardlink. A relative target is relative to the folder
/// the link is created in — the folder shown, or the folder whose own menu
/// was opened (the form's `In` row): the Target's completion lists there, a
/// symbolic link stores the text as typed, a hard link finds its file there.
/// A name whose plain form is taken is auto-filled with its number, and the
/// link is created under the name the Name field shows. What cannot be
/// created — a taken or impossible name, a hard link to nothing or to a
/// folder — is an error note and switches Create off; a symbolic link to
/// nothing is made after a dim note. Keys only. From normal only (it reaches
/// its rows by normal's search line).
#[allow(clippy::too_many_lines)]
fn check_link_form(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("lf");
    fs::create_dir_all(root.join("sub"))?;
    for name in ["a.txt", "b.txt", "sub/inner.txt", "sub/deep.txt"] {
        fs::write(root.join(name), format!("{name}\n"))?;
    }
    fs::write(b.run.root.join("outside.txt"), "out\n")?;
    let scope = |b: &mut Bindings| -> Result<Value> { b.key("scope") };
    let popup_open = |b: &mut Bindings| -> Result<bool> { Ok(truthy(&b.key("popup_open")?)) };
    // In the shown folder the new link is revealed once the watch has it:
    // the next search must not race that.
    let listed = |b: &mut Bindings, path: &Path| -> Result<bool> {
        Ok(path.parent() != Some(&*root) || paths(b)?.contains(&path_text(path)))
    };
    let open_form = |b: &mut Bindings, on: &str, hard: bool| -> Result<()> {
        // Entering the folder anew drops the last link's selection (the menu
        // is the selection's). Its listing moves the cursor when it lands:
        // wait for all rows before the search puts the cursor on `on`.
        b.run.goto(&root.join("sub"))?;
        b.run.goto(&root)?;
        b.settle_for("the folder is listed", secs(10), |b| {
            Ok(paths(b)?.len() == entry_count(&root)?)
        })?;
        pause(0.2);
        b.focus_file_view()?;
        tap("Escape")?;
        search_jump(b, on)?;
        b.settle(&format!("cursor on {on}"), |b| {
            Ok(name_of(&b.key("cursor")?) == on)
        })?;
        park_pointer()?;
        tap("Menu")?;
        b.settle("context menu", |b| Ok(scope(b)? == "menu"))?;
        pause(0.3); // the popover's surface takes keys a moment after it maps
        if on != "sub" {
            // A file's menu: Current Folder › is its last row (Up wraps to it).
            tap("Up")?;
            pause(0.2);
            tap("Right")?;
            pause(0.3);
        }
        keys(&["n"])?;
        pause(0.2);
        tap("Right")?;
        pause(0.3);
        // The row is a leaf: Return closes the menu and opens the form.
        let mut rows = vec!["-k", "Down", "-k", "Down"];
        if hard {
            rows.extend(["-k", "Down"]);
        }
        rows.extend(["-k", "Return"]);
        keys(&rows)?;
        b.settle("link form", |b| {
            Ok(scope(b)? == "popup.link.target" && popup_open(b)?)
        })
    };
    let fill = |b: &mut Bindings, on: &str, hard: bool, typed: &str, accept: bool| -> Result<()> {
        open_form(b, on, hard)?;
        keys(&[typed])?;
        if accept {
            pause(1.0); // the folder's listing arrives off the loop
            tap("Tab")?;
        }
        pause(0.3);
        Ok(())
    };
    // The note lines and the Create button, once both have settled.
    let shows = |b: &mut Bindings, expected: &[[&str; 2]], can_create: bool| -> Result<()> {
        let want = (notes_of(expected), Value::Bool(can_create));
        let seen = |b: &mut Bindings| -> Result<(Value, Value)> {
            Ok((link_notes(b)?, button(b, "Create")?["sensitive"].clone()))
        };
        let description = format!("notes {}, Create {can_create}", want.0);
        match b.settle_for(&description, secs(10), |b| Ok(seen(b)? == want)) {
            Err(Error::Timeout(_)) => {
                let now = seen(b)?;
                Err(Error::Assertion(format!(
                    "the form shows ({}, {}), expected ({}, {})",
                    now.0, now.1, want.0, want.1
                )))
            }
            other => other,
        }
    };
    let confirm = |b: &mut Bindings| -> Result<()> {
        tap("KP_Enter")?;
        b.settle("the form closed", |b| {
            Ok(scope(b)? == "file-view" && !popup_open(b)?)
        })
    };
    // Enter while Create is off: nothing is created, the form stays.
    let refused = |b: &mut Bindings, why: &str| -> Result<()> {
        let before = entries(&root)?;
        tap("KP_Enter")?;
        pause(0.8);
        let in_popup = scope(b)?.as_str().is_some_and(|s| s.starts_with("popup"));
        require(
            popup_open(b)? && in_popup,
            format!("{why}: Enter closed the form"),
        )?;
        let after = entries(&root)?;
        let created: Vec<&String> = after.iter().filter(|e| !before.contains(e)).collect();
        require(after == before, format!("{why}: Enter created {created:?}"))
    };
    let leave = |b: &mut Bindings| -> Result<()> {
        for _ in 0..4 {
            if scope(b)? == "file-view" && !popup_open(b)? {
                break;
            }
            tap("Escape")?;
            pause(0.3);
        }
        Ok(())
    };
    let retype_name = |text: &str| -> Result<()> {
        chord(&["ctrl"], "a")?;
        if text.is_empty() {
            tap("BackSpace")?;
        } else {
            keys(&[text])?;
        }
        pause(0.2);
        Ok(())
    };
    let symlink_case = |b: &mut Bindings,
                        on: &str,
                        typed: &str,
                        link: &str,
                        target: &str,
                        accept: bool,
                        expect: Option<&[[&str; 2]]>,
                        broken: bool|
     -> Result<()> {
        fill(b, on, false, typed, accept)?;
        if let Some(expect) = expect {
            shows(b, expect, true)?;
        }
        confirm(b)?;
        let link = root.join(link);
        let name = link.file_name().unwrap_or_default().to_string_lossy();
        b.settle_for(&format!("{name} created"), secs(10), |b| {
            Ok(
                fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink())
                    && listed(b, &link)?,
            )
        })?;
        let stored = fs::read_link(&link)?;
        require(
            stored == Path::new(target),
            format!(
                "{}: stored {:?}, typed {target:?}",
                link.display(),
                stored.display()
            ),
        )?;
        let resolves = link.exists();
        require(
            resolves != broken,
            format!(
                "{} -> {target}: resolves {resolves}, expected broken={broken}",
                link.display()
            ),
        )
    };
    let hardlink_case = |b: &mut Bindings,
                         on: &str,
                         typed: &str,
                         link: &str,
                         target: &str,
                         accept: bool,
                         expect: Option<&[[&str; 2]]>|
     -> Result<()> {
        fill(b, on, true, typed, accept)?;
        if let Some(expect) = expect {
            shows(b, expect, true)?;
        }
        confirm(b)?;
        let link = root.join(link);
        let name = link.file_name().unwrap_or_default().to_string_lossy();
        b.settle_for(&format!("{name} created"), secs(10), |b| {
            Ok(link.exists() && listed(b, &link)?)
        })?;
        let is_link = fs::symlink_metadata(&link)?.file_type().is_symlink();
        require(
            !is_link && same_file(&link, &root.join(target))?,
            format!("{} is not {target}'s file", link.display()),
        )
    };

    // The window takes its screenshot size now, with no form open: the
    // harness repeats its resize every 25 ms until the window has it, and
    // with the form up the compositor dropped every repeat (headless Sway
    // kept its own rectangle at the floating default).
    b.run.goto(&root)?;
    b.run.screenshot_sized("link-form-window", 900, 500)?;
    // Nothing typed: no note, and Create is off.
    open_form(b, "a.txt", false)?;
    shows(b, &[], false)?;
    refused(b, "an empty form")?;
    leave(b)?;
    // The folder shown. A target in it: its own name is taken, so the Name
    // field shows `-2` at once and a dim note says why. What the field shows
    // is what is created.
    let numbered: &[[&str; 2]] = &[NUMBERED];
    let none: &[[&str; 2]] = &[];
    let root_b = path_text(&root.join("b.txt"));
    let root_a = path_text(&root.join("a.txt"));
    symlink_case(
        b,
        "a.txt",
        "a.txt",
        "a-2.txt",
        "a.txt",
        false,
        Some(numbered),
        false,
    )?;
    // Completion reads relative text in the link's folder; Tab accepts.
    symlink_case(
        b,
        "a.txt",
        "sub/in",
        "inner.txt",
        "sub/inner.txt",
        true,
        Some(none),
        false,
    )?;
    symlink_case(
        b,
        "a.txt",
        "./sub/deep.txt",
        "deep.txt",
        "./sub/deep.txt",
        false,
        Some(none),
        false,
    )?;
    symlink_case(
        b,
        "a.txt",
        "../outside.txt",
        "outside.txt",
        "../outside.txt",
        false,
        Some(none),
        false,
    )?;
    symlink_case(
        b,
        "a.txt",
        &root_b,
        "b-2.txt",
        &root_b,
        false,
        Some(numbered),
        false,
    )?;
    hardlink_case(
        b,
        "b.txt",
        "b.txt",
        "b-3.txt",
        "b.txt",
        false,
        Some(numbered),
    )?;
    hardlink_case(
        b,
        "b.txt",
        "sub/de",
        "deep-2.txt",
        "sub/deep.txt",
        true,
        Some(numbered),
    )?;
    hardlink_case(
        b,
        "b.txt",
        "../outside.txt",
        "outside-2.txt",
        "../outside.txt",
        false,
        Some(numbered),
    )?;
    hardlink_case(
        b,
        "b.txt",
        &root_a,
        "a-3.txt",
        "a.txt",
        false,
        Some(numbered),
    )?;
    // A folder's own menu: the link is created in that folder, and relative
    // text is relative to it.
    symlink_case(
        b,
        "sub",
        "inner.txt",
        "sub/inner-2.txt",
        "inner.txt",
        false,
        Some(numbered),
        false,
    )?;
    hardlink_case(
        b,
        "sub",
        "deep.txt",
        "sub/deep-2.txt",
        "sub/deep.txt",
        false,
        Some(numbered),
    )?;
    hardlink_case(
        b,
        "sub",
        "../a.txt",
        "sub/a.txt",
        "a.txt",
        false,
        Some(none),
    )?;
    // A symbolic link to nothing is made, with a dim note before Create.
    symlink_case(
        b,
        "a.txt",
        "gone.txt",
        "gone.txt",
        "gone.txt",
        false,
        Some(&[BROKEN]),
        true,
    )?;
    // A hard link to nothing, and one to a folder, cannot be made: an error
    // note, Create off, Enter does nothing.
    fill(b, "a.txt", true, "nope.txt", false)?;
    shows(b, &[NO_FILE], false)?;
    refused(b, "a hard link to nothing")?;
    leave(b)?;
    fill(b, "a.txt", true, "sub", false)?;
    shows(b, &[NUMBERED, FOLDER], false)?;
    refused(b, "a hard link to a folder")?;
    leave(b)?;
    // A symbolic link to a folder is fine.
    symlink_case(
        b,
        "a.txt",
        "sub",
        "sub-2",
        "sub",
        false,
        Some(numbered),
        false,
    )?;
    // The numbered name edited back to the taken one: an error note, Create
    // off — until the name is one that can be created, and then exactly that
    // name is.
    fill(b, "a.txt", false, "zzz", false)?; // no completion: Tab leaves the Target
    tap("Tab")?;
    b.settle("Tab reaches the Name field", |b| {
        Ok(scope(b)? == "popup.field")
    })?;
    retype_name("a.txt")?;
    shows(b, &[NAME_TAKEN, BROKEN], false)?;
    refused(b, "a taken name")?;
    retype_name("x/y")?;
    shows(b, &[NAME_INVALID, BROKEN], false)?;
    refused(b, "a name with a slash")?;
    retype_name("")?;
    shows(b, &[BROKEN], false)?;
    refused(b, "an empty name")?;
    retype_name("fresh.txt")?;
    shows(b, &[BROKEN], true)?;
    confirm(b)?;
    let fresh = root.join("fresh.txt");
    b.settle_for("fresh.txt created", secs(10), |b| {
        Ok(
            fs::symlink_metadata(&fresh).is_ok_and(|m| m.file_type().is_symlink())
                && listed(b, &fresh)?,
        )
    })?;
    require(
        fs::read_link(&fresh)? == Path::new("zzz"),
        "the typed name did not get the typed target",
    )?;
    // Both lines filled, dim and danger, with the buttons inside the popover
    // (a line appearing later must not push them out).
    fill(b, "a.txt", false, "gone.txt", false)?;
    shows(b, &[NUMBERED, BROKEN], true)?;
    b.run.screenshot_sized("link-form-info", 900, 500)?;
    // Drake Dim: a real left click on a note copies its text and the label
    // confirms by dimming out and back. The form stays as it is.
    {
        let _pointer = HeldPointer::hold()?;
        for (index, [text, _tone]) in [NUMBERED, BROKEN].into_iter().enumerate() {
            let note = raw_note(b, index)?;
            require(!note["x"].is_null(), "the note's place is unknown")?;
            click_window(&mut b.run, coordinate(&note["x"]), coordinate(&note["y"]))?;
            b.settle_for(&format!("note {index} confirms the copy"), secs(3), |b| {
                Ok(truthy(&raw_note(b, index)?["confirming"]))
            })?;
            b.settle(&format!("note {index} is on the clipboard"), |_| {
                Ok(clipboard_text()?.as_deref() == Some(text))
            })?;
            b.settle(&format!("note {index} is back"), |b| {
                Ok(!truthy(&raw_note(b, index)?["confirming"]))
            })?;
        }
        shows(b, &[NUMBERED, BROKEN], true)?;
        let now = scope(b)?;
        require(
            now == "popup.link.target",
            format!("the click moved focus: {now}"),
        )?;
        // The title is a Drake Dim label too.
        let title = label_place(b, "New Symlink")?;
        click_window(&mut b.run, coordinate(&title["x"]), coordinate(&title["y"]))?;
        b.settle_for("the title confirms the copy", secs(3), |b| {
            Ok(truthy(&label_place(b, "New Symlink")?["confirming"]))
        })?;
        b.settle("the title is on the clipboard", |_| {
            Ok(clipboard_text()?.as_deref() == Some("New Symlink"))
        })?;
        // And the value of the `In` row: the folder's path.
        let root_text = path_text(&root);
        let folder = label_place(b, &root_text)?;
        click_window(
            &mut b.run,
            coordinate(&folder["x"]),
            coordinate(&folder["y"]),
        )?;
        b.settle("the folder's path is on the clipboard", |_| {
            Ok(clipboard_text()?.as_deref() == Some(root_text.as_str()))
        })?;
        require(
            popup_open(b)? && scope(b)? == "popup.link.target",
            "a click on the path changed the form",
        )?;
        leave(b)?;
        // A dialog's body text too ("This cannot be undone." in the
        // permanent-delete confirmation).
        search_jump(b, "a.txt")?;
        chord(&["ctrl"], "Delete")?;
        b.settle("the delete confirmation", popup_open)?;
        let body_text = "This cannot be undone.";
        // The panel is placed a moment after it opens: the label's place is
        // good once two reads agree.
        let body = b.settle_value("the body text has its place", |b| {
            let first = label_place(b, body_text)?;
            pause(0.2);
            let second = label_place(b, body_text)?;
            Ok((first["x"] == second["x"] && first["y"] == second["y"]).then_some(second))
        })?;
        click_window(&mut b.run, coordinate(&body["x"]), coordinate(&body["y"]))?;
        b.settle_for("the body text confirms the copy", secs(3), |b| {
            Ok(truthy(&label_place(b, body_text)?["confirming"]))
        })?;
        b.settle("the body text is on the clipboard", |_| {
            Ok(clipboard_text()?.as_deref() == Some(body_text))
        })?;
        require(
            popup_open(b)? && root.join("a.txt").exists(),
            "a click on the body text acted on the dialog",
        )?;
        tap("Escape")?;
        b.settle("the confirmation closed", |b| Ok(!popup_open(b)?))?;
        require(root.join("a.txt").exists(), "Escape deleted the file")?;
        fill(b, "a.txt", false, "gone.txt", false)?;
        shows(b, &[NUMBERED, BROKEN], true)?;
    }
    for label in ["Cancel", "Create"] {
        require(
            truthy(&button(b, label)?["in_view"]),
            format!("{label} is cut off below the notes"),
        )?;
    }
    leave(b)?;
    fill(b, "a.txt", true, "nope.txt", false)?;
    shows(b, &[NO_FILE], false)?;
    b.run.screenshot_sized("link-form-danger", 900, 500)?;
    for label in ["Cancel", "Create"] {
        require(
            truthy(&button(b, label)?["in_view"]),
            format!("{label} is cut off below the notes"),
        )?;
    }
    leave(b)?;
    // Another window takes focus. The form stays as it was, and typing goes
    // on in the Target after the return.
    let other = second_window(&mut b.run)?;
    pause(1.5); // the second window maps (and may take focus)
    b.focus_window()?;
    b.settle("test window active", |b| Ok(truthy(&b.key("active")?)))?;
    fill(b, "a.txt", false, "a.txt", false)?;
    shows(b, &[NUMBERED], true)?;
    focus_pid(b.run.processes[other].pid())?;
    b.settle("the other window took focus", |b| {
        Ok(!truthy(&b.key("active")?))
    })?;
    pause(0.5);
    require(popup_open(b)?, "losing the window closed the link form")?;
    let now = link_notes(b)?;
    require(
        now == notes_of(&[NUMBERED]),
        format!("the form changed while the window was away: {now}"),
    )?;
    b.focus_window()?;
    b.settle("test window active again", |b| {
        Ok(truthy(&b.key("active")?))
    })?;
    b.settle("focus is back in the Target", |b| {
        Ok(scope(b)? == "popup.link.target")
    })?;
    keys(&["x"])?; // `a.txtx`: no such file, and its name is free
    shows(b, &[BROKEN], true)?;
    b.run.processes[other].signal(rustix::process::Signal::TERM)?;
    b.run.processes[other].wait(secs(10))?;
    b.focus_window()?;
    b.settle("test window active after the other closed", |b| {
        Ok(truthy(&b.key("active")?))
    })?;
    require(
        popup_open(b)?,
        "the other window's end closed the link form",
    )?;
    leave(b)?;
    b.focus_file_view()?;
    b.run.record("link-form", json!({"cases": 31}))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn link_form() {
    session("link_form", NORMAL, check_link_form);
}

// ---------------------------------------------------------------------------
// nav_focus, preview_reopen_focus, grid_headers, open_terminal

fn scope_is(b: &mut Bindings, scope: &str) -> Result<bool> {
    Ok(b.key("scope")? == scope)
}

fn cwd_is(b: &mut Bindings, folder: &str) -> Result<bool> {
    Ok(b.run.inspect()?["snapshot"]["cwd"] == folder)
}

fn path_editing(b: &mut Bindings) -> Result<bool> {
    Ok(truthy(&b.run.inspect()?["path_editing"]))
}

/// Taps F3 twice, each followed by 0.4 s: the preview's open and close
/// decide the sidebar again.
fn f3_twice() -> Result<()> {
    for _ in 0..2 {
        tap("F3")?;
        pause(0.4);
    }
    Ok(())
}

/// The wiki's Focus protocol page, "Two kinds of rebuild": a navigation the
/// user asked for homes focus to the file view — from the path bar (Enter), a
/// sidebar click and a sidebar Return alike. A hidden sidebar is no focus
/// target: Ctrl+Left and the region ring pass it, as they pass a closed
/// preview.
#[allow(clippy::too_many_lines)]
fn check_nav_focus(b: &mut Bindings) -> Result<()> {
    let in_view = |b: &mut Bindings, description: &str, folder: &str| -> Result<()> {
        b.settle(description, |b| {
            Ok(cwd_is(b, folder)? && scope_is(b, "file-view")? && !b.key("cursor")?.is_null())
        })
    };
    b.focus_file_view()?;
    // The preview open in a narrowed window hides the sidebar; this scenario
    // starts with it closed.
    if truthy(&b.key("preview_visible")?) {
        tap("F3")?;
    }
    b.settle("preview closed, sidebar shown", |b| {
        Ok(!truthy(&b.key("preview_visible")?) && !truthy(&b.key("sidebar_hidden")?))
    })?;
    // B by path bar, then the sidebar's first row (A fixture) by Return:
    // each step changes the folder whichever folder the scenario starts in.
    let other = path_text(&b.run.b);
    let a = path_text(&b.run.a);
    // `/` alone is the root, not an empty line.
    chord(&["ctrl"], "l")?;
    b.settle("path bar editing for /", |b| {
        Ok(scope_is(b, "path-bar")? && path_editing(b)?)
    })?;
    chord(&["ctrl"], "u")?;
    keys(&["/"])?;
    b.settle("/ typed", |b| Ok(b.run.inspect()?["path_text"] == "/"))?;
    tap("Return")?;
    in_view(
        b,
        "Enter on / goes to the root, focus in the file view",
        "/",
    )?;
    // An empty line navigates nowhere; focus still returns to the file view.
    chord(&["ctrl"], "l")?;
    b.settle("path bar editing, empty", |b| {
        Ok(scope_is(b, "path-bar")? && path_editing(b)?)
    })?;
    chord(&["ctrl"], "u")?;
    b.settle("line empty", |b| Ok(b.run.inspect()?["path_text"] == ""))?;
    tap("Return")?;
    b.settle(
        "Enter on an empty line stays, focus in the file view",
        |b| Ok(cwd_is(b, "/")? && !path_editing(b)? && scope_is(b, "file-view")?),
    )?;
    b.run.record("nav-focus-path-bar-root", Value::Null)?;
    // Path bar: Enter on a typed path.
    chord(&["ctrl"], "l")?;
    b.settle("path bar editing", |b| {
        Ok(scope_is(b, "path-bar")? && path_editing(b)?)
    })?;
    chord(&["ctrl"], "u")?;
    keys(&[&other])?;
    b.settle("path typed", |b| {
        Ok(b.run.inspect()?["path_text"] == other.as_str())
    })?;
    tap("Return")?;
    in_view(b, "path-bar Enter lands in the file view", &other)?;
    // Sidebar, by key: Return on a row.
    let (label, target) = ("B fixture", other.clone()); // the click moves A → B
    chord(&["ctrl"], "Left")?;
    b.settle("sidebar row focused", |b| scope_is(b, "sidebar"))?;
    keys(&["-k", "Home", "-k", "Return"])?;
    b.settle("Return on the first row navigates", |b| cwd_is(b, &a))?;
    b.settle("sidebar Return lands in the file view", |b| {
        Ok(scope_is(b, "file-view")? && !b.key("cursor")?.is_null())
    })?;
    // Sidebar, by pointer.
    if on_path("wlrctl") {
        b.focus_file_view()?;
        chord(&["ctrl"], "Left")?;
        b.settle("sidebar focused before the click", |b| {
            scope_is(b, "sidebar")
        })?;
        {
            let _pointer = HeldPointer::hold()?;
            let place = label_place(b, label)?;
            require(
                !place["x"].is_null(),
                format!("the sidebar label {label:?} has no place"),
            )?;
            click_window(&mut b.run, coordinate(&place["x"]), coordinate(&place["y"]))?;
            in_view(b, "sidebar click lands in the file view", &target)?;
        }
        b.run
            .record("nav-focus-sidebar-click", json!({"folder": target}))?;
    } else {
        println!("SKIP: nav_focus sidebar click (wlrctl not installed)");
        b.run.record(
            "nav-focus-sidebar-click",
            json!({"skipped": "wlrctl not installed"}),
        )?;
    }
    // A hidden sidebar: a minimum file-list width no window meets, applied
    // by the preview's open and close (each decides the sidebar again).
    b.focus_file_view()?;
    b.write_config("[sidebar]\nmin_file_view_px = 10000\n")?;
    b.settle("config reload", |b| {
        Ok(b.run.inspect()?["config"]["min_file_view_px"] == 10000)
    })?;
    f3_twice()?;
    b.settle("sidebar hidden", |b| {
        Ok(truthy(&b.key("sidebar_hidden")?) && !truthy(&b.key("preview_visible")?))
    })?;
    b.focus_file_view()?;
    chord(&["ctrl"], "Left")?;
    pause(0.3);
    let now = b.key("scope")?;
    require(
        now == "file-view",
        format!("Ctrl+Left entered the hidden sidebar: {now}"),
    )?;
    chord(&["ctrl"], "Up")?;
    b.settle("header focused", |b| Ok(b.key("focus_region")? == "header"))?;
    chord(&["ctrl"], "Left")?;
    b.settle("header Ctrl+Left falls back to the file view", |b| {
        scope_is(b, "file-view")
    })?;
    // The regions the ring visits; a read without a region adds nothing.
    let mut seen = BTreeSet::new();
    for _ in 0..4 {
        tap("F6")?;
        pause(0.25);
        if let Some(region) = b.key("focus_region")?.as_str().filter(|r| !r.is_empty()) {
            seen.insert(region.to_owned());
        }
    }
    require(
        !seen.contains("sidebar"),
        format!("the ring entered the hidden sidebar: {seen:?}"),
    )?;
    b.write_config("")?;
    b.bindings_loaded(&json!({}))?;
    f3_twice()?;
    b.settle("sidebar back", |b| {
        Ok(!truthy(&b.key("sidebar_hidden")?) && !truthy(&b.key("preview_visible")?))
    })?;
    b.focus_file_view()?;
    chord(&["ctrl"], "Left")?;
    b.settle("Ctrl+Left enters the shown sidebar", |b| {
        scope_is(b, "sidebar")
    })?;
    b.focus_file_view()?;
    b.run.record("nav-focus", json!({"ring": seen}))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn nav_focus() {
    session("nav_focus", NORMAL, check_nav_focus);
}

/// Opening the preview keeps the file list and its focus. `GtkPaned` shifts
/// a set divider by the width change since it last laid out both panes;
/// when the sidebar slides away the preview's width applies a few frames
/// later, so in between the shifted divider can reach 0. Here: the preview
/// laid out in a wide window, a narrow one, an open and close in one frame
/// (the divider moves, nothing is laid out), then an open that slides the
/// sidebar away. The file list must stay mapped and keep the cursor's focus.
fn check_preview_reopen_focus(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("reopen");
    fs::create_dir(&root)?;
    for i in 1..6 {
        fs::write(root.join(format!("g{i}.txt")), format!("file {i}\n"))?;
    }
    b.run.goto(&root)?;
    let preview_visible =
        |b: &mut Bindings| -> Result<bool> { Ok(truthy(&b.key("preview_visible")?)) };
    let sidebar_back = |b: &mut Bindings| -> Result<bool> {
        Ok(!truthy(&b.key("sidebar_hidden")?) && !preview_visible(b)?)
    };
    let min_width_is_wide = |b: &mut Bindings| -> Result<bool> {
        Ok(b.run.inspect()?["config"]["min_file_view_px"] == 10000)
    };
    b.run.screenshot_sized("reopen-wide", 1600, 900)?;
    b.write_config("")?;
    b.settle("config", |b| Ok(!min_width_is_wide(b)?))?;
    if truthy(&b.key("sidebar_hidden")?) {
        f3_twice()?;
    }
    b.settle("sidebar shown", sidebar_back)?;
    b.focus_file_view()?;
    keys(&["-k", "Home", "-k", "Down", "-k", "Down"])?;
    b.settle("cursor g3", |b| b.cursor_on("g3.txt"))?;
    tap("F3")?;
    b.settle("preview open, wide", preview_visible)?;
    pause(0.4);
    tap("F3")?;
    b.settle("preview closed", |b| Ok(!preview_visible(b)?))?;
    pause(0.4);
    b.run.screenshot_sized("reopen-narrow", 900, 500)?;
    b.focus_file_view()?;
    keys(&["-k", "F3", "-k", "F3"])?;
    pause(0.5);
    b.settle("preview closed after one frame", |b| {
        Ok(!preview_visible(b)?)
    })?;
    b.write_config("[sidebar]\nmin_file_view_px = 10000\n")?;
    b.settle("config reload", min_width_is_wide)?;
    b.focus_file_view()?;
    tap("F3")?;
    b.settle("preview open, sidebar sliding away", preview_visible)?;
    pause(0.5);
    let state = b.state()?;
    require(
        truthy(&state["file_list_mapped"]),
        format!("the file list left the screen: {}", state["preview_handle"]),
    )?;
    let at = b.cursor()?;
    require(
        state["scope"] == "file-view" && at.as_deref() == Some("g3.txt"),
        format!(
            "the open took the focus: scope={} region={}",
            state["scope"], state["focus_region"]
        ),
    )?;
    b.run.record(
        "preview-reopen-focus",
        json!({"handle": state["preview_handle"], "scope": state["scope"]}),
    )?;
    tap("F3")?;
    b.settle("preview closed", |b| Ok(!preview_visible(b)?))?;
    b.write_config("")?;
    b.settle("config", |b| Ok(!min_width_is_wide(b)?))?;
    f3_twice()?;
    b.settle("sidebar back", sidebar_back)?;
    b.focus_file_view()
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn preview_reopen_focus() {
    session("preview_reopen_focus", NORMAL, check_preview_reopen_focus);
}

/// The column headers belong to the shown detail view only. In the grid the
/// detail view stays built, hidden: Tab there must not make its titles
/// focusable (it is a no-op). F4 during a header excursion ends it: the
/// titles are focusable again only on the next Tab in the detail view.
fn check_grid_headers(b: &mut Bindings) -> Result<()> {
    let root = b.run.root.join("gridheaders");
    fs::create_dir(&root)?;
    for i in 1..6 {
        fs::write(root.join(format!("g{i}.txt")), format!("file {i}\n"))?;
    }
    b.run.goto(&root)?;
    let focusable = |b: &mut Bindings| -> Result<Value> { b.key("headers_focusable") };
    let view_is = |b: &mut Bindings, view: &str| -> Result<bool> { Ok(b.key("view")? == view) };
    if !view_is(b, "Detail")? {
        tap("F4")?;
        b.settle("detail view", |b| view_is(b, "Detail"))?;
    }
    b.focus_file_view()?;
    require(focusable(b)? == false, "headers focusable at rest")?;
    tap("F4")?;
    b.settle("grid shown", |b| view_is(b, "Thumb"))?;
    b.focus_file_view()?;
    tap("Tab")?;
    pause(0.4);
    let scope = b.key("scope")?;
    require(
        scope == "file-view",
        format!("Tab in the grid left the body: {scope}"),
    )?;
    require(
        focusable(b)? == false,
        "Tab in the grid made the hidden detail view's headers focusable",
    )?;
    tap("F4")?;
    b.settle("detail view again", |b| view_is(b, "Detail"))?;
    b.focus_file_view()?;
    require(focusable(b)? == false, "headers focusable after the grid")?;
    keys(&["-k", "Home", "-k", "Down", "-k", "Down"])?;
    b.settle("cursor g3", |b| b.cursor_on("g3.txt"))?;
    tap("Tab")?;
    b.settle("headers focused", |b| scope_is(b, "file-view.headers"))?;
    require(
        focusable(b)? == true,
        "the excursion did not make the headers focusable",
    )?;
    tap("F4")?;
    b.settle("grid from the headers", |b| view_is(b, "Thumb"))?;
    pause(0.3);
    require(
        focusable(b)? == false,
        "F4 left the hidden detail view's headers focusable",
    )?;
    let scope = b.key("scope")?;
    require(
        scope == "file-view",
        format!("F4 from the headers: scope {scope}"),
    )?;
    let at = b.cursor()?;
    require(
        at.as_deref() == Some("g3.txt"),
        format!("F4 from the headers lost the row: {at:?}"),
    )?;
    tap("F4")?;
    b.settle("detail view back", |b| view_is(b, "Detail"))?;
    pause(0.3);
    require(
        focusable(b)? == false,
        "headers focusable after returning from the grid",
    )?;
    let scope = b.key("scope")?;
    require(
        scope == "file-view",
        format!("back in detail: scope {scope}"),
    )?;
    let view = b.key("view")?;
    b.run
        .record("grid-headers", json!({"view": view, "scope": scope}))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn grid_headers() {
    session("grid_headers", NORMAL, check_grid_headers);
}

/// Open in Terminal: the context menu of one folder and of the open folder
/// start `$TERMINAL` there; a terminal that cannot start says so in the
/// bottom bar. `$TERMINAL` is the fake terminal: each start must get the
/// folder both as working directory and by the flag, which wins over a
/// terminal config's fixed start folder.
fn check_open_terminal(b: &mut Bindings) -> Result<()> {
    let script = PathBuf::from(
        b.run
            .env
            .get(OsStr::new("TERMINAL"))
            .cloned()
            .unwrap_or_default(),
    );
    require(
        script
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == "fake-terminal")
            && script.is_file(),
        format!("TERMINAL is not the fake terminal: {}", script.display()),
    )?;
    let log = script.with_file_name("terminal-cwd.log");
    let started = || -> Result<Vec<String>> {
        Ok(lines_of(&log)?
            .iter()
            .map(|l| l.split('|').next().unwrap_or_default().to_owned())
            .collect())
    };
    let flags = || -> Result<Vec<String>> {
        Ok(lines_of(&log)?
            .iter()
            .map(|l| l.split_once('|').map_or("", |(_, f)| f).to_owned())
            .collect())
    };
    let last_start_is = |folder: &str| -> Result<bool> {
        Ok(started()?.last().map(String::as_str) == Some(folder))
    };
    let folder = b.run.root.join("terminal");
    let sub = folder.join("sub dir");
    fs::create_dir_all(&sub)?;
    let (folder_s, sub_s) = (path_text(&folder), path_text(&sub));
    b.run.goto(&folder)?;
    b.focus_file_view()?;
    b.settle("cursor on the folder", |b| b.cursor_on("sub dir"))?;
    pause(1.0); // a late focus restore would close the menu
                // One folder's menu: Open, Open with, Rename, Open in Terminal — "o" twice.
    tap("Menu")?;
    b.settle("folder's context menu", |b| scope_is(b, "menu"))?;
    keys(&["o"])?;
    pause(0.1);
    keys(&["o"])?;
    pause(0.1);
    tap("Return")?;
    b.settle("terminal started in the right-clicked folder", |_| {
        last_start_is(&sub_s)
    })?;
    // The open folder's menu (empty space): its first row.
    b.focus_file_view()?;
    b.run
        .control("context-click", json!({"x": 80.0, "y": 600.0}))?;
    b.settle("open folder's context menu", |b| scope_is(b, "menu"))?;
    tap("Return")?;
    b.settle("terminal started in the open folder", |_| {
        last_start_is(&folder_s)
    })?;
    let starts = started()?;
    require(
        starts.len() == 2,
        format!("unexpected terminal starts: {starts:?}"),
    )?;
    let got = flags()?;
    require(
        got == [
            format!("--working-directory {sub_s}"),
            format!("--working-directory {folder_s}"),
        ],
        format!("the terminal did not get the folder by its flag: {got:?}"),
    )?;
    // The stand-in exits at once: Drake reaps it, no defunct child stays.
    let pid = b.run.app_pid()?;
    let zombies = || -> Result<bool> {
        let output = Command::new("ps")
            .args(["--ppid", &pid.to_string(), "-o", "stat=,comm="])
            .output()?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .split('\n')
            .any(|l| l.starts_with('Z')))
    };
    b.settle("exited terminals reaped", |_| Ok(!zombies()?))?;
    // A terminal that cannot start: an actionable message, nothing else.
    let gone = script.with_extension("gone");
    fs::rename(&script, &gone)?;
    finally(
        b,
        |b| {
            b.focus_file_view()?;
            b.run
                .control("context-click", json!({"x": 80.0, "y": 600.0}))?;
            b.settle("menu for the failing start", |b| scope_is(b, "menu"))?;
            tap("Return")?;
            b.settle("the failure is in the bottom bar", |b| {
                Ok(status(b)?.contains("Couldn't start"))
            })
        },
        |_| Ok(fs::rename(&gone, &script)?),
    )?;
    let starts = started()?;
    require(
        starts.len() == 2,
        format!("a failed start ran something: {starts:?}"),
    )?;
    b.focus_file_view()?;
    let (got, text) = (flags()?, b.key("status_text")?);
    b.run.record(
        "open-terminal",
        json!({"starts": starts, "flags": got, "status": text}),
    )
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn open_terminal() {
    session("open_terminal", NORMAL, check_open_terminal);
}

// ---------------------------------------------------------------------------
// recursive_cancel_focus, late_rename

/// Focus never rests outside the file view. A fold clearing the rows drops
/// focus and GTK hands it to the header; the fold takes it back in the same
/// main-loop turn (no key, no frame in between): that pair is tolerated only
/// when the re-home line follows within the next five lines.
fn no_header(text: &str, what: &str) -> Result<()> {
    let lines: Vec<&str> = text.lines().collect();
    let lost: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            l.contains("focus enter region=\"header\"") || l.contains("focus → (none)")
        })
        .filter(|(i, _)| {
            !lines[i + 1..(i + 6).min(lines.len())]
                .iter()
                .any(|n| n.contains("fold: focus back to the list"))
        })
        .map(|(_, l)| *l)
        .collect();
    require(
        lost.is_empty(),
        format!(
            "{what}: focus left the file view: {:?}",
            &lost[..lost.len().min(3)]
        ),
    )
}

/// The wiki's Focus protocol page, "A closing field hands focus on" and
/// "Late landings": Escape over the hit view hands focus from the line to the
/// file view before the line closes (never the header), and the root's rows
/// come back from the kept listing without reading the folder. While a
/// listing is held before it applies,
/// the file view keeps focus; focus moved to the sidebar meanwhile stays
/// there when the listing lands (the cursor still goes to its file). A file
/// created while the search hit view covered the folder appears after the
/// rows are back.
#[allow(clippy::too_many_lines)]
fn check_recursive_cancel_focus(b: &mut Bindings) -> Result<()> {
    into_normal(b, "into normal by name")?;
    let root = b.run.root.join(format!("tree-focus-{}", b.mode));
    for d in ["src/core", "docs"] {
        fs::create_dir_all(root.join(d))?;
    }
    for f in ["src/core/search.rs", "docs/search.md", "top.txt"] {
        fs::write(root.join(f), "tree fixture\n")?;
    }
    for i in 0..12 {
        fs::write(root.join(format!("note{i:02}.txt")), "x\n")?;
    }
    let log = b.run.root.join("gui.log");
    let region_is =
        |b: &mut Bindings, region: &str| -> Result<bool> { Ok(b.key("focus_region")? == region) };
    let listing = |b: &mut Bindings| -> Result<Vec<String>> {
        if !model_is(b, &root)? {
            b.run.goto(&root)?;
        }
        b.focus_file_view()?;
        b.settle("root listed", |b| {
            Ok(model_is(b, &root)?
                && truthy(&b.run.inspect()?["model_loaded"])
                && paths(b)?.len() == entry_count(&root)?)
        })?;
        tap("End")?;
        b.settle("cursor on top.txt", |b| b.cursor_on("top.txt"))?;
        Ok(sorted(paths(b)?))
    };
    let hits = |b: &mut Bindings, term: &str| -> Result<()> {
        tap("slash")?;
        b.settle("search line", |b| Ok(mode(b)? == "search"))?;
        tap("slash")?;
        b.settle("recursive line", |b| Ok(mode(b)? == "recursive"))?;
        keys(&[term])?;
        b.settle_for(&format!("{term} hits"), secs(10), |b| {
            let r = recursive(b)?;
            let n = paths(b)?.len();
            Ok(truthy(&r["view"]) && r["settled"] == true && hits_are(&r, n) && n > 0)
        })
    };
    // With the listing hold on: Escape, the hold keeps focus in the file
    // view, Ctrl+Left takes it to the sidebar, the release lands the rows and
    // leaves focus there. Returns the log from before the Escape.
    let held_escape = |b: &mut Bindings, what: &str, before: &[String]| -> Result<String> {
        let mark = log_size(&log)?;
        tap("Escape")?;
        b.settle_for(&format!("{what} held"), secs(10), |b| {
            Ok(mode(b)? == NORMAL && !held(b)?.is_empty())
        })?;
        let region = b.key("focus_region")?;
        require(
            region == "file-view",
            format!("focus left the file view while the {what} was held: {region}"),
        )?;
        chord(&["ctrl"], "Left")?;
        b.settle("sidebar focused during the hold", |b| {
            region_is(b, "sidebar")
        })?;
        release_listings(b)?;
        b.settle(&format!("{what} back"), |b| {
            Ok(sorted(paths(b)?) == before && held(b)?.is_empty())
        })?;
        pause(0.6);
        let region = b.key("focus_region")?;
        require(
            region == "sidebar",
            format!("the landing took focus back from the sidebar: {region}"),
        )?;
        log_since(&log, mark)
    };

    // 1. Escape over the search hit view: the kept rows, focus handed over.
    let before = listing(b)?;
    hits(b, "sea")?;
    let mark = log_size(&log)?;
    tap("Escape")?;
    b.settle("recursive cancelled", |b| {
        Ok(mode(b)? == NORMAL
            && sorted(paths(b)?) == before
            && b.cursor_on("top.txt")?
            && scope_is(b, "file-view")?)
    })?;
    let text = log_since(&log, mark)?;
    no_header(&text, "Escape over the search hit view")?;
    require(
        text.contains("line: focus handed to the file view before closing"),
        "the line did not hand focus over",
    )?;
    require(
        text.contains("dir_model: kept listing back"),
        "the listing was read again instead of the kept rows",
    )?;
    b.run
        .record("recursive-cancel-kept", json!({"rows": before.len()}))?;

    // 2. Kept rows held before they apply: the file view keeps focus; focus
    // taken to the sidebar meanwhile stays there.
    hits(b, "sea")?;
    b.run.control("listing-hold", json!({"on": true}))?;
    finally(
        b,
        |b| {
            let text = held_escape(b, "kept rows", &before)?;
            no_header(&text, "held kept rows")
        },
        end_listing_hold,
    )?;
    b.focus_file_view()?;
    b.settle("cursor landed on top.txt", |b| b.cursor_on("top.txt"))?;

    // 3. A listing read again (confirm drops the kept rows; Escape leaves the
    // confirmed search hit view), held: same rules.
    hits(b, "sea")?;
    tap("Return")?;
    b.settle("confirmed", |b| {
        Ok(mode(b)? == NORMAL && !recursive(b)?["frozen"].is_null())
    })?;
    b.run.control("listing-hold", json!({"on": true}))?;
    finally(
        b,
        |b| {
            let text = held_escape(b, "listing", &before)?;
            no_header(&text, "held listing")?;
            require(
                !text.contains("dir_model: kept listing back"),
                "a confirm kept its rows",
            )
        },
        end_listing_hold,
    )?;
    b.focus_file_view()?;
    b.settle("cursor landed on top.txt", |b| b.cursor_on("top.txt"))?;

    // 4. A file created while the search hit view covers the folder: the
    // kept rows come back, then the folder's refresh brings it in.
    hits(b, "sea")?;
    fs::write(root.join("added.txt"), "new\n")?;
    b.settle("watch event seen", |_| {
        Ok(log_since(&log, 0)?.contains("recursive: kept listing changed on disk"))
    })?;
    tap("Escape")?;
    let mut with_added = before.clone();
    with_added.push(path_text(&root.join("added.txt")));
    let with_added = sorted(with_added);
    b.settle_for("kept rows back, then refreshed", secs(10), |b| {
        Ok(mode(b)? == NORMAL && sorted(paths(b)?) == with_added)
    })?;
    b.settle("cursor still on top.txt", |b| {
        Ok(b.cursor_on("top.txt")? && scope_is(b, "file-view")?)
    })?;
    b.run
        .record("recursive-cancel-refresh", json!({"added": "added.txt"}))?;

    // 5. The same in the grid view: the line hands focus to the grid.
    let before = sorted(paths(b)?);
    tap("F4")?;
    b.settle("grid view", |b| Ok(b.key("view")? != "Detail"))?;
    tap("End")?;
    b.settle("grid cursor on the last tile", |b| {
        Ok(b.cursor()?.is_some())
    })?;
    let last = b.cursor()?;
    hits(b, "sea")?;
    let mark = log_size(&log)?;
    tap("Escape")?;
    b.settle("grid: recursive cancelled", |b| {
        Ok(mode(b)? == NORMAL
            && sorted(paths(b)?) == before
            && b.cursor()? == last
            && scope_is(b, "file-view")?)
    })?;
    let text = log_since(&log, mark)?;
    no_header(&text, "grid: Escape over the search hit view")?;
    require(
        text.contains("dir_model: kept listing back"),
        "grid: the listing was read again",
    )?;
    tap("F4")?;
    b.settle("detail view again", |b| Ok(b.key("view")? == "Detail"))?;
    let a = b.run.a.clone();
    b.run.goto(&a)
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_cancel_focus_normal() {
    session(
        "recursive_cancel_focus",
        "normal",
        check_recursive_cancel_focus,
    );
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn recursive_cancel_focus_shallow() {
    session(
        "recursive_cancel_focus",
        "shallow",
        check_recursive_cancel_focus,
    );
}

/// The wiki's Focus protocol page, "Late landings": a new folder's name
/// editor opens once the create's refresh lands. When the user opened a menu
/// in the meantime, the menu keeps focus and no editor opens; the cursor goes to
/// the new folder. The create's listing is held (`listing-hold`) so the menu
/// is open when it lands.
fn check_late_rename(b: &mut Bindings) -> Result<()> {
    let folder = b.run.root.join(format!("late-rename-{}", b.mode));
    fs::create_dir(&folder)?;
    for c in ["a", "b", "c"] {
        fs::write(folder.join(format!("{c}.txt")), c)?;
    }
    let on_disk = || -> Result<BTreeSet<String>> { Ok(dir_names(&folder)?.into_iter().collect()) };
    let log = b.run.root.join("gui.log");
    b.run.goto(&folder)?;
    b.focus_file_view()?;
    let before = on_disk()?;
    let menu = |b: &mut Bindings| -> Result<()> {
        park_pointer()?;
        tap("Menu")?;
        b.settle("menu open", |b| scope_is(b, "menu"))?;
        pause(0.3); // the popover's surface takes keys a moment after it maps
        Ok(())
    };

    b.run.control("listing-hold", json!({"on": true}))?;
    let created = finally(
        b,
        |b| {
            menu(b)?;
            let ups = b.acted("move.up")?;
            tap("Up")?; // wraps to the last row, Current Folder ›
            b.settle("Up wraps", |b| Ok(b.acted("move.up")? == ups + 1))?;
            tap("Right")?;
            pause(0.3);
            keys(&["n"])?;
            pause(0.1);
            tap("Right")?;
            pause(0.3);
            tap("Return")?; // New Folder, the submenu's first row
            b.settle("a folder created", |_| {
                Ok(on_disk()?.difference(&before).count() == 1)
            })?;
            let created = on_disk()?
                .difference(&before)
                .next()
                .cloned()
                .ok_or_else(|| Error::Assertion("the created folder went away".into()))?;
            b.settle_for("the create's listing held", secs(10), |b| {
                Ok(!held(b)?.is_empty())
            })?;
            require(
                b.key("renaming")?.is_null(),
                "the editor opened before the listing landed",
            )?;
            b.focus_file_view()?;
            menu(b)?;
            let mark = log_size(&log)?;
            b.settle_for(
                "the create's listing landed and the rename was refused",
                secs(10),
                |b| {
                    release_listings(b)?;
                    Ok(log_since(&log, mark)?.contains("rename: focus was taken elsewhere"))
                },
            )?;
            pause(0.5);
            let state = b.state()?;
            require(
                state["scope"] == "menu" && state["renaming"].is_null(),
                format!(
                    "the late rename took focus from the menu: scope={} renaming={}",
                    state["scope"], state["renaming"]
                ),
            )?;
            Ok(created)
        },
        end_listing_hold,
    )?;
    tap("Escape")?;
    b.settle("menu closed, cursor on the new folder", |b| {
        Ok(scope_is(b, "file-view")? && b.cursor_on(&created)?)
    })?;
    require(
        b.key("renaming")?.is_null(),
        "an editor opened after the menu closed",
    )?;
    b.run.record("late-rename", json!({"created": created}))?;
    let a = b.run.a.clone();
    b.run.goto(&a)
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn late_rename_normal() {
    session("late_rename", "normal", check_late_rename);
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn late_rename_shallow() {
    session("late_rename", "shallow", check_late_rename);
}
