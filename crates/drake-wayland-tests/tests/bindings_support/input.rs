//! Real input through the compositor: `wtype` keys, the seat's pointer,
//! window focus and the clipboard.

use std::fs::OpenOptions;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use harness::{output_with_timeout, require, sway_tree, swaymsg, window_rect, Error, Result, Run};
use rustix::process::{kill_process, Pid, Signal};
use serde_json::Value;

use super::{on_path, pause};

/// One `wtype` invocation, waited for: `-P`/`-p` press/release, `-M`/`-m`
/// modifiers, `-k` tap, `-s` sleep (ms); any other argument is typed as text.
pub(crate) fn keys(args: &[&str]) -> Result<()> {
    let status = Command::new("wtype").args(args).status()?;
    require(status.success(), format!("wtype {args:?}: {status}"))
}

/// Taps one key (`wtype -k key`).
pub(crate) fn tap(key: &str) -> Result<()> {
    keys(&["-k", key])
}

/// Taps `key` with `modifiers` held, released in reverse order.
pub(crate) fn chord(modifiers: &[&str], key: &str) -> Result<()> {
    keys(&chord_args(modifiers, key))
}

/// The `wtype` arguments of [`chord`], for steps that keep chords as data.
pub(crate) fn chord_args<'a>(modifiers: &[&'a str], key: &'a str) -> Vec<&'a str> {
    let mut args = Vec::new();
    for modifier in modifiers {
        args.extend(["-M", modifier]);
    }
    args.extend(["-k", key]);
    for modifier in modifiers.iter().rev() {
        args.extend(["-m", modifier]);
    }
    args
}

/// Starts `wtype` with `args` without waiting: a key pressed by one process
/// stays down until that process releases it or its virtual keyboard goes.
pub(crate) fn keys_spawn(args: &[&str]) -> Result<Child> {
    Ok(Command::new("wtype")
        .args(args)
        .stdin(Stdio::null())
        .spawn()?)
}

/// Moves the pointer to the screen corner: a popover that maps under it gets
/// hover motion, which moves a menu's cursor row.
pub(crate) fn park_pointer() -> Result<()> {
    swaymsg(&["seat", "-", "cursor", "set", "0", "0"])
}

/// Focuses the window of process `pid` (`swaymsg [pid=…] focus`).
pub(crate) fn focus_pid(pid: u32) -> Result<()> {
    swaymsg(&[&format!("[pid={pid}]"), "focus"])
}

/// Why real input cannot run here: `wtype` is missing or the compositor has
/// no virtual-keyboard protocol; `None` when it can.
pub(crate) fn skip_reason() -> Result<Option<String>> {
    if !on_path("wtype") {
        return Ok(Some(
            "wtype is not installed (a validation tool; see the wiki's Validation page)".into(),
        ));
    }
    let probe = Command::new("wtype")
        .args(["-s", "1"])
        .stdin(Stdio::null())
        .output()?;
    if probe.status.success() {
        return Ok(None);
    }
    let stderr = String::from_utf8_lossy(&probe.stderr).trim().to_owned();
    let detail = if stderr.is_empty() {
        probe
            .status
            .code()
            .map_or_else(|| probe.status.to_string(), |c| c.to_string())
    } else {
        stderr
    };
    Ok(Some(format!(
        "virtual-keyboard protocol unavailable: {detail}"
    )))
}

/// Starts a second `drake --debug <B>` window without the validation socket,
/// appending its output to `second-window.log`; returns its index in
/// `run.processes`, so the run stops it with the others.
pub(crate) fn second_window(run: &mut Run) -> Result<usize> {
    let mut env = run.env.clone();
    env.remove(std::ffi::OsStr::new("DRAKE_WAYLAND_TEST_SOCKET"));
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(run.root.join("second-window.log"))?;
    let child = Command::new(&run.binary)
        .arg("--debug")
        .arg(&run.b)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    Ok(run.adopt(child, "second-window"))
}

fn pointer_capability() -> Result<bool> {
    let output = Command::new("swaymsg").args(["-t", "get_seats"]).output()?;
    require(
        output.status.success(),
        format!("swaymsg -t get_seats: {}", output.status),
    )?;
    let seats: Value = serde_json::from_slice(&output.stdout)?;
    Ok(seats[0]["capabilities"].as_u64().unwrap_or(0) & 1 != 0)
}

/// A pointer on the seat while this guard lives. A headless seat has none,
/// and then `swaymsg seat - cursor press` reaches no window. `wlrctl pointer`
/// creates a virtual one for the moment it runs: it is stopped as soon as the
/// seat shows the pointer capability, and killed (then the pointer parked)
/// when the guard drops. With a real pointer present the guard holds nothing.
pub(crate) struct HeldPointer {
    process: Option<Child>,
}

impl HeldPointer {
    /// Holds a virtual pointer, or none if the seat already has a pointer.
    pub(crate) fn hold() -> Result<Self> {
        require(
            on_path("wlrctl"),
            "pointer checks need wlrctl (see the wiki's Validation page)",
        )?;
        if pointer_capability()? {
            return Ok(HeldPointer { process: None });
        }
        let mut held = None;
        for _ in 0..40 {
            let mut process = Command::new("wlrctl")
                .args(["pointer", "move", "0", "0"])
                .stdin(Stdio::null())
                .spawn()?;
            let pid = Pid::from_child(&process);
            let mut stopped = false;
            for _ in 0..400 {
                let _ = kill_process(pid, Signal::STOP);
                if process.try_wait()?.is_some() {
                    break;
                }
                if pointer_capability()? {
                    stopped = true;
                    break;
                }
                let _ = kill_process(pid, Signal::CONT);
                std::thread::sleep(Duration::from_micros(500));
            }
            if stopped {
                held = Some(process);
                break;
            }
            let _ = process.kill();
            let _ = process.wait();
        }
        let Some(process) = held else {
            return Err(Error::Assertion("no virtual pointer could be held".into()));
        };
        let guard = HeldPointer {
            process: Some(process),
        };
        pause(0.3); // the client binds the new pointer
        Ok(guard)
    }
}

impl Drop for HeldPointer {
    fn drop(&mut self) {
        if let Some(mut process) = self.process.take() {
            let _ = process.kill();
            let _ = process.wait();
            let _ = park_pointer();
        }
    }
}

/// A real left click at window coordinates (`x`, `y`) of the app under test.
pub(crate) fn click_window(run: &mut Run, x: f64, y: f64) -> Result<()> {
    let pid = run.app_pid()?;
    let tree = sway_tree()?;
    let rect = window_rect(&tree, pid)
        .ok_or_else(|| Error::Assertion("own window absent from compositor".into()))?;
    #[allow(clippy::cast_possible_truncation)]
    let at = |origin: &Value, offset: f64| {
        origin.as_i64().unwrap_or(0) + offset.round_ties_even() as i64
    };
    let set = format!("{} {}", at(&rect["x"], x), at(&rect["y"], y));
    for command in [
        format!("cursor set {set}"),
        "cursor press button1".to_owned(),
        "cursor release button1".to_owned(),
    ] {
        let mut args = vec!["seat", "-"];
        args.extend(command.split(' '));
        swaymsg(&args)?;
        pause(0.1);
    }
    Ok(())
}

/// The compositor's text clipboard as another client reads it
/// (`wl-paste --no-newline`, 5 s); `None` when it holds no text.
pub(crate) fn clipboard_text() -> Result<Option<String>> {
    let output = output_with_timeout(
        Command::new("wl-paste").arg("--no-newline"),
        Duration::from_secs(5),
    )?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// A real drag from one window point to another: the seat's pointer is set
/// on the start and pressed, then moved in small steps by a virtual pointer
/// (`wlrctl`), whose motion reaches the pressed surface (a warp of the seat
/// cursor does not while a button is held), and released on the target.
pub(crate) fn drag_window(run: &mut Run, from: (f64, f64), to: (f64, f64)) -> Result<()> {
    drag_window_in(run, from, to, 16)
}

/// [`drag_window`] in `steps` moves: one step jumps to the target.
pub(crate) fn drag_window_in(
    run: &mut Run,
    from: (f64, f64),
    to: (f64, f64),
    steps: u32,
) -> Result<()> {
    press_window(run, from)?;
    move_pointer((to.0 - from.0, to.1 - from.1), steps, 0.06)?;
    pause(0.5);
    release_pointer()?;
    pause(0.3);
    Ok(())
}

pub(crate) fn seat_cursor(args: &str) -> Result<()> {
    let mut all = vec!["seat", "-", "cursor"];
    all.extend(args.split(' '));
    swaymsg(&all)
}

/// Sets the seat's pointer on a window point and presses the left button.
pub(crate) fn press_window(run: &mut Run, at: (f64, f64)) -> Result<()> {
    hover_window(run, at)?;
    pause(0.2);
    seat_cursor("press button1")?;
    pause(0.2);
    Ok(())
}

/// Moves the pointer by `by` in `steps` virtual-pointer moves `gap` s
/// apart; a held button stays held.
pub(crate) fn move_pointer(by: (f64, f64), steps: u32, gap: f64) -> Result<()> {
    #[allow(clippy::cast_possible_truncation)]
    let px = |v: f64| v.round() as i64;
    let (mut x, mut y) = (0, 0);
    for i in 1..=steps {
        let t = f64::from(i) / f64::from(steps);
        let (nx, ny) = (px(by.0 * t), px(by.1 * t));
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
        pause(gap);
    }
    Ok(())
}

pub(crate) fn release_pointer() -> Result<()> {
    seat_cursor("release button1")
}

/// Puts the pointer on a window point without pressing a button.
pub(crate) fn hover_window(run: &mut Run, at: (f64, f64)) -> Result<()> {
    let pid = run.app_pid()?;
    let tree = sway_tree()?;
    let rect = window_rect(&tree, pid)
        .ok_or_else(|| Error::Assertion("own window absent from compositor".into()))?;
    #[allow(clippy::cast_possible_truncation)]
    let px = |v: f64| (v.round() as i64).to_string();
    let x = px(rect["x"].as_f64().unwrap_or(0.0) + at.0);
    let y = px(rect["y"].as_f64().unwrap_or(0.0) + at.1);
    swaymsg(&["seat", "-", "cursor", "set", &x, &y])
}
