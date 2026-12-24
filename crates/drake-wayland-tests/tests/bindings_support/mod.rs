//! Shared support of the real-input key-binding suites.
//!
//! Keys are injected with `wtype` through the compositor's virtual-keyboard
//! protocol, so they travel the path of physical keys: compositor, GDK, the
//! window's controllers, the binding resolver. State is read back through the
//! test-hook socket. Every test is one [`session`]: fixtures, bookmarks, the
//! fake terminal, a start config in the given mode, `draked` and one window.
//!
//! Skips: without `wtype` or the virtual-keyboard protocol a session prints
//! `SKIP: <reason>` and returns before starting anything; a scenario that
//! needs `preview-rich` calls [`preview_rich`], which prints `SKIP: …`,
//! records `skip` and lists it in the final `PASS` record's `skipped`. The
//! Rust test harness has no skipped outcome, so both show as passed tests
//! with the `SKIP` line in their output.

// Each suite file compiles this module on its own and uses only part of it.
#![allow(dead_code)]

mod fixtures;
mod input;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use harness::{
    array, binaries, evidence_root, finish_evidence, json, require_wayland, truthy, Error, Result,
    Run, POLL,
};
use serde_json::Value;

#[allow(unused_imports)]
pub(crate) use fixtures::{
    bookmarks, file_uri, listed, notes_fixture, prepare_config, write_pdf, PdfPage,
};
#[allow(unused_imports)]
pub(crate) use input::{
    chord, chord_args, click_window, clipboard_text, drag_window, drag_window_in, focus_pid,
    hover_window, keys, keys_spawn, move_pointer, park_pointer, press_window, release_pointer,
    seat_cursor, second_window, skip_reason, tap, HeldPointer,
};

/// How long [`Bindings::settle`] waits when a step names no timeout.
pub(crate) const SETTLE: Duration = Duration::from_secs(5);

/// Sleeps `seconds` (fractional), the scenarios' fixed pauses.
pub(crate) fn pause(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds));
}

/// Whether `program` is an executable file on `PATH`.
pub(crate) fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// A path as the window reports it: text, or `{"bytes": [...]}` for a path
/// that is not UTF-8; `None` for anything else.
pub(crate) fn reported_path(path: &Value) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    if let Some(text) = path.as_str() {
        return Some(PathBuf::from(text));
    }
    let bytes = path["bytes"]
        .as_array()?
        .iter()
        .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
        .collect::<Option<Vec<u8>>>()?;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// `path` as a request names it: text when it is UTF-8, else its bytes.
pub(crate) fn path_request(path: &Path) -> Value {
    use std::os::unix::ffi::OsStrExt;
    path.to_str().map_or_else(
        || json!({"bytes": path.as_os_str().as_bytes()}),
        |text| json!(text),
    )
}

/// The file name of a reported path ([`reported_path`]), lossy for one that
/// is not UTF-8; empty for anything else.
pub(crate) fn name_of(path: &Value) -> String {
    reported_path(path)
        .as_deref()
        .and_then(Path::file_name)
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// `path` as the text the window reports paths in.
pub(crate) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The cursor file's name from one key-state read (two reads can race a
/// move); `None` without a cursor.
pub(crate) fn cursor_name(keys: &Value) -> Option<String> {
    truthy(&keys["cursor"]).then(|| name_of(&keys["cursor"]))
}

/// The sorted file names of the listed folder.
pub(crate) fn names(run: &mut Run) -> Result<Vec<String>> {
    let mut names: Vec<String> = array(&run.inspect()?["paths"], "paths")?
        .iter()
        .map(name_of)
        .collect();
    names.sort();
    Ok(names)
}

/// The file names of the selection, in the window's order.
pub(crate) fn selected(run: &mut Run) -> Result<Vec<String>> {
    Ok(
        array(&run.inspect()?["snapshot"]["selection"], "selection")?
            .iter()
            .map(name_of)
            .collect(),
    )
}

/// The sorted file names in `dir` on disk.
pub(crate) fn dir_names(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

/// One window under test with real keys, its config file and start mode.
pub(crate) struct Bindings {
    pub(crate) run: Run,
    /// `config/drake/drake.toml`, which the window reloads on change.
    pub(crate) config: PathBuf,
    /// The `[drake]` table every written config starts with: the start mode.
    pub(crate) base: String,
    /// The mode the window starts in (`normal`, `shallow`, …).
    pub(crate) mode: String,
    /// What [`preview_rich`] skipped, for the final `PASS` record.
    pub(crate) skipped: Vec<String>,
}

impl Bindings {
    /// Wraps `run`; every config written starts the window in `mode`.
    pub(crate) fn new(run: Run, mode: &str) -> Self {
        let config = run.root.join("config/drake/drake.toml");
        Bindings {
            run,
            config,
            base: format!("[drake]\nmode = \"{mode}\"\n"),
            mode: mode.to_owned(),
            skipped: Vec::new(),
        }
    }

    /// The window's key state (`inspect` → `keys`).
    pub(crate) fn state(&mut self) -> Result<Value> {
        Ok(self.run.inspect()?["keys"].clone())
    }

    /// One field of [`state`](Bindings::state).
    pub(crate) fn key(&mut self, field: &str) -> Result<Value> {
        Ok(self.run.inspect()?["keys"][field].clone())
    }

    /// How often `action` ran so far.
    pub(crate) fn acted(&mut self, action: &str) -> Result<i64> {
        Ok(self.run.inspect()?["keys"]["actions"][action]
            .as_i64()
            .unwrap_or(0))
    }

    /// How many press events `key` delivered so far (repeats included).
    pub(crate) fn presses(&mut self, key: &str) -> Result<i64> {
        Ok(self.run.inspect()?["keys"]["presses"][key]
            .as_i64()
            .unwrap_or(0))
    }

    /// The cursor file's name ([`cursor_name`] of one state read).
    pub(crate) fn cursor(&mut self) -> Result<Option<String>> {
        Ok(cursor_name(&self.state()?))
    }

    /// Whether the cursor is on the file named `name`.
    pub(crate) fn cursor_on(&mut self, name: &str) -> Result<bool> {
        Ok(self.cursor()?.as_deref() == Some(name))
    }

    /// The window's own id, as the core's `action` command needs it.
    pub(crate) fn window_id(&mut self) -> Result<Value> {
        self.key("window_id")
    }

    /// Sends the core's `action` command for `action` with `extra` values
    /// (an object or null) to window `window_id`; returns the reply.
    pub(crate) fn act(&mut self, window_id: &Value, action: &str, extra: Value) -> Result<Value> {
        let mut values = json!({"window_id": window_id, "action": action});
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                values[key] = value;
            }
        }
        self.run.command("action", values)
    }

    /// Focuses the test window in the compositor and waits until it is active.
    pub(crate) fn focus_window(&mut self) -> Result<()> {
        focus_pid(self.run.app_pid()?)?;
        self.settle("test window active", |b| Ok(truthy(&b.key("active")?)))
    }

    /// [`settle_for`](Bindings::settle_for) for [`SETTLE`].
    pub(crate) fn settle(
        &mut self,
        description: &str,
        predicate: impl FnMut(&mut Self) -> Result<bool>,
    ) -> Result<()> {
        self.settle_for(description, SETTLE, predicate)
    }

    /// Polls `predicate` until it holds, for at most `timeout`. On timeout,
    /// a test window without focus fails as lost focus (rerun), anything else
    /// as a timeout with the key state: real input goes to whichever window
    /// has focus.
    pub(crate) fn settle_for(
        &mut self,
        description: &str,
        timeout: Duration,
        mut predicate: impl FnMut(&mut Self) -> Result<bool>,
    ) -> Result<()> {
        self.settle_value_for(description, timeout, |b| Ok(predicate(b)?.then_some(())))
    }

    /// [`settle_value_for`](Bindings::settle_value_for) for [`SETTLE`].
    pub(crate) fn settle_value<T>(
        &mut self,
        description: &str,
        predicate: impl FnMut(&mut Self) -> Result<Option<T>>,
    ) -> Result<T> {
        self.settle_value_for(description, SETTLE, predicate)
    }

    /// [`settle_for`](Bindings::settle_for) for a value: the first `Some`.
    pub(crate) fn settle_value_for<T>(
        &mut self,
        description: &str,
        timeout: Duration,
        mut predicate: impl FnMut(&mut Self) -> Result<Option<T>>,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(value) = predicate(self)? {
                return Ok(value);
            }
            std::thread::sleep(POLL);
        }
        let state = self.state()?;
        if !truthy(&state["active"]) {
            return Err(Error::Assertion(format!(
                "{description}: the test window lost focus to another window; rerun"
            )));
        }
        Err(Error::Timeout(format!("{description}; key state: {state}")))
    }

    /// Replaces the config atomically with the start mode's `[drake]` table
    /// followed by `text`.
    pub(crate) fn write_config(&self, text: &str) -> Result<()> {
        self.write_config_with(text, true)
    }

    /// Replaces the config atomically with `text`, after the `[drake]` table
    /// only when `base`.
    pub(crate) fn write_config_with(&self, text: &str, base: bool) -> Result<()> {
        if let Some(parent) = self.config.parent() {
            fs::create_dir_all(parent)?;
        }
        let pending = self.config.with_extension("saving");
        let prefix = if base { self.base.as_str() } else { "" };
        fs::write(&pending, format!("{prefix}{text}"))?;
        fs::rename(&pending, &self.config)?;
        Ok(())
    }

    /// Waits until the window reports `expected` as its loaded bindings.
    pub(crate) fn bindings_loaded(&mut self, expected: &Value) -> Result<()> {
        self.settle("config reload", |b| {
            Ok(b.run.inspect()?["config"]["bindings"] == *expected)
        })
    }

    /// Brings focus home with real keys: leaves the path bar or a popup, then
    /// steps towards the file view with region navigation.
    pub(crate) fn focus_file_view(&mut self) -> Result<()> {
        for _ in 0..6 {
            let state = self.state()?;
            if state["scope"] == "file-view" && !truthy(&state["popup_open"]) {
                return Ok(());
            }
            if state["scope"] == "path-bar" || truthy(&state["popup_open"]) {
                tap("Escape")?;
            } else if state["focus_region"] == "header" {
                chord(&["ctrl"], "Down")?;
            } else if state["focus_region"] == "preview" {
                chord(&["ctrl"], "Left")?;
            } else {
                chord(&["ctrl"], "Right")?;
            }
            pause(0.25);
        }
        Err(Error::Timeout(format!(
            "file view not focused: {}",
            self.state()?
        )))
    }
}

/// Whether the build has `preview-rich`. Without it the preview has no
/// focusable widget and its region yields, so `what` cannot run: printed as
/// `SKIP`, recorded and listed in the final `PASS` record, never silently
/// passed.
pub(crate) fn preview_rich(b: &mut Bindings, what: &str) -> Result<bool> {
    if truthy(&b.run.inspect()?["preview_rich"]) {
        return Ok(true);
    }
    println!("SKIP: {what} (built without preview-rich)");
    b.run.record(
        "skip",
        json!({"what": what, "reason": "built without preview-rich"}),
    )?;
    b.skipped.push(what.to_owned());
    Ok(false)
}

/// Normal mode's way to a name: `/`, `text`, Shift+Return (the search line;
/// Shift+Return puts the cursor on a folder too, without entering it).
pub(crate) fn search_jump(b: &mut Bindings, text: &str) -> Result<()> {
    tap("slash")?;
    b.settle("search line open", |b| {
        Ok(truthy(&b.key("search")?["open"]))
    })?;
    keys(&[text])?;
    b.settle(&format!("search finds {text}"), |b| {
        Ok(b.key("search")?["text"] == text)
    })?;
    chord(&["shift"], "Return")?;
    b.settle("search line closed", |b| {
        Ok(!truthy(&b.key("search")?["open"]))
    })
}

/// One bindings session in start mode `mode`: checks the session (or skips,
/// see the module documentation), creates the fixtures with bookmarks for `A`
/// and `B`, `$TERMINAL` set to [`harness::fake_terminal`] and `DRAKE_LOG` from
/// `DRAKE_TEST_LOG` when set, writes the start config, starts `draked` and
/// the window, runs `scenario`, records `PASS` and stops everything, also on
/// failure. Panics with the failure.
pub(crate) fn session(name: &str, mode: &str, scenario: impl FnOnce(&mut Bindings) -> Result<()>) {
    session_prepared(name, mode, |_| Ok(()), scenario);
}

/// [`session`] with `prepare` run on the fixtures before anything starts, for
/// example to change the environment the processes get.
pub(crate) fn session_prepared(
    name: &str,
    mode: &str,
    prepare: impl FnOnce(&mut Run) -> Result<()>,
    scenario: impl FnOnce(&mut Bindings) -> Result<()>,
) {
    if let Err(error) = run_session(name, mode, prepare, scenario) {
        panic!("{name} ({mode}): {error}");
    }
}

fn run_session(
    name: &str,
    mode: &str,
    prepare: impl FnOnce(&mut Run) -> Result<()>,
    scenario: impl FnOnce(&mut Bindings) -> Result<()>,
) -> Result<()> {
    require_wayland()?;
    if let Some(reason) = skip_reason()? {
        println!("SKIP: {reason}");
        return Ok(());
    }
    let binaries = binaries!()?;
    let root = evidence_root("drake-bindings-")?;
    let mut run = Run::new(&root, &binaries)?;
    // DRAKE_TEST_LOG overrides the app's log filter for a diagnostic run.
    if let Some(filter) = std::env::var_os("DRAKE_TEST_LOG").filter(|v| !v.is_empty()) {
        run.set_env("DRAKE_LOG", Some(&filter));
    }
    let terminal = harness::fake_terminal(&root, &binaries)?;
    run.set_env("TERMINAL", Some(terminal.as_os_str()));
    bookmarks(&run)?;
    prepare(&mut run)?;
    let mut b = Bindings::new(run, mode);
    let outcome = (|| {
        prepare_config(&b.run, mode)?;
        b.run.start()?;
        scenario(&mut b)?;
        let skipped = b.skipped.clone();
        b.run.record(
            "PASS",
            json!({"case": "bindings", "mode": mode, "scenarios": [name], "skipped": skipped}),
        )?;
        if skipped.is_empty() {
            println!("PASS: {name}");
        } else {
            println!("PASS: {name} (skipped: {})", skipped.join("; "));
        }
        Ok(())
    })();
    b.run.stop();
    finish_evidence(&root, outcome)
}
