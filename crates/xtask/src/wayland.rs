//! `cargo xtask test-wayland`: the real-Wayland suites of `drake-wayland-tests`
//! inside a private headless Sway, so test windows never take focus in the
//! user's session and synthetic input never reaches it.

use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::{cargo_all, run};

/// Where the suites live, one file per suite.
const SUITES: &str = "crates/drake-wayland-tests/tests";

/// Programs the suites run besides the binaries they build.
const TOOLS: &[(&str, &str)] = &[
    ("sway", "sway"),
    ("swaymsg", "sway"),
    ("wtype", "wtype"),
    ("wlrctl", "wlrctl"),
    ("grim", "grim"),
    ("gdbus", "glib2"),
    ("fusermount3", "fuse3"),
    ("wl-paste", "wl-clipboard"),
];

/// A private Sway with a held virtual keyboard; dropping it stops both and
/// removes the runtime directory, also when a suite failed.
struct Compositor {
    runtime: PathBuf,
    sway: Option<Child>,
    keyboard: Option<Child>,
}

impl Drop for Compositor {
    fn drop(&mut self) {
        if let Some(mut keyboard) = self.keyboard.take() {
            let _ = keyboard.kill();
            let _ = keyboard.wait();
        }
        if let Some(mut sway) = self.sway.take() {
            stop(&mut sway);
        }
        let _ = fs::remove_dir_all(&self.runtime);
    }
}

/// SIGTERM, so Sway takes down what it started; SIGKILL after 10 s.
fn stop(child: &mut Child) {
    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_child(child),
        rustix::process::Signal::TERM,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// A new 0700 directory `/tmp/hs-XXXX`: short, because Sway's IPC socket path
/// in it must fit `sun_path`.
fn runtime_dir() -> io::Result<PathBuf> {
    for _ in 0..100 {
        let mut seed = std::hash::RandomState::new().build_hasher().finish();
        let name: String = (0..4)
            .map(|_| {
                let digit = u32::try_from(seed % 36).unwrap_or(0);
                seed /= 36;
                char::from_digit(digit, 36).unwrap_or('x')
            })
            .collect();
        let dir = Path::new("/tmp").join(format!("hs-{name}"));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free /tmp/hs-XXXX directory"))
}

/// Starts Sway headless in `runtime` and waits for its display and IPC socket;
/// then holds a virtual keyboard open: a seat without a keyboard never
/// activates a window, and the suites' own `wtype` calls type through it.
fn compositor() -> io::Result<(Compositor, PathBuf)> {
    let runtime = runtime_dir()?;
    let mut compositor = Compositor {
        runtime: runtime.clone(),
        sway: None,
        keyboard: None,
    };
    let config = runtime.join("sway.conf");
    fs::write(
        &config,
        "output HEADLESS-1 resolution 1600x900\ndefault_border none\ndefault_floating_border none\n",
    )?;
    let log = fs::File::create(runtime.join("sway.log"))?;
    compositor.sway = Some(
        Command::new("sway")
            .arg("-c")
            .arg(&config)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WAYLAND_DISPLAY", "")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?,
    );
    let display = runtime.join("wayland-1");
    let deadline = Instant::now() + Duration::from_secs(5);
    let swaysock = loop {
        let ipc = fs::read_dir(&runtime)?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.extension().is_some_and(|e| e == "sock")
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("sway-ipc."))
            });
        if let (true, Some(ipc)) = (display.exists(), ipc) {
            break ipc;
        }
        if Instant::now() >= deadline {
            let log = fs::read_to_string(runtime.join("sway.log")).unwrap_or_default();
            return Err(io::Error::other(format!(
                "headless sway did not start:\n{log}"
            )));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    compositor.keyboard = Some(
        Command::new("wtype")
            .args(["-s", "86400000"])
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WAYLAND_DISPLAY", "wayland-1")
            .stdin(Stdio::null())
            .spawn()?,
    );
    std::thread::sleep(Duration::from_millis(300));
    Ok((compositor, swaysock))
}

/// Builds the binaries the suites start, then runs every ignored test of
/// `drake-wayland-tests` (or those matching `filter`) one at a time inside a
/// private headless Sway.
pub(crate) fn test_wayland(filter: &[String]) -> bool {
    let missing: Vec<String> = TOOLS
        .iter()
        .filter(|(program, _)| !on_path(program))
        .map(|(program, package)| format!("{program} (package {package})"))
        .collect();
    if !missing.is_empty() {
        eprintln!("xtask: test-wayland needs {}", missing.join(", "));
        return false;
    }
    if !Path::new("/dev/fuse").exists() {
        eprintln!("xtask: test-wayland needs /dev/fuse for its hung-mount scenarios");
        return false;
    }
    if !cargo_all(&[
        run(&[
            "build",
            "--locked",
            "--release",
            "-p",
            "drake",
            "--no-default-features",
            "--features",
            "gui,preview-rich,git,test-hooks",
            "--bin",
            "drake",
        ]),
        run(&[
            "build",
            "--locked",
            "--release",
            "-p",
            "drake-daemon",
            "--features",
            "test-hooks",
        ]),
        run(&[
            "build",
            "--locked",
            "--release",
            "-p",
            "drake-fsio",
            "--bin",
            "drake-fsio",
        ]),
        run(&["test", "--locked", "-p", "drake-wayland-tests", "--no-run"]),
    ]) {
        return false;
    }
    let release = match crate::target::release_dir() {
        Ok(release) => release,
        Err(e) => {
            eprintln!("xtask: {e}");
            return false;
        }
    };
    // An argument naming a suite file selects that suite; any other filters test names.
    let (mut suites, names): (Vec<String>, Vec<&String>) = {
        let (suites, names): (Vec<&String>, Vec<&String>) = filter
            .iter()
            .partition(|a| Path::new(SUITES).join(format!("{a}.rs")).is_file());
        (suites.into_iter().cloned().collect(), names)
    };
    if suites.is_empty() {
        suites = match all_suites() {
            Ok(all) => all,
            Err(e) => {
                eprintln!("xtask: cannot list {SUITES}: {e}");
                return false;
            }
        };
    }
    // Each suite gets a compositor of its own: windows and focus state a suite
    // leaves behind must not decide whether the next one can activate its window.
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut failed = Vec::new();
    for suite in &suites {
        let (compositor, swaysock) = match compositor() {
            Ok(started) => started,
            Err(e) => {
                eprintln!("xtask: {e}");
                return false;
            }
        };
        let status = Command::new(&cargo)
            .args([
                "test",
                "--locked",
                "-p",
                "drake-wayland-tests",
                "--test",
                suite.as_str(),
            ])
            .arg("--")
            .args(["--ignored", "--test-threads=1", "--nocapture"])
            .args(&names)
            .env("XDG_RUNTIME_DIR", &compositor.runtime)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WAYLAND_DISPLAY", "wayland-1")
            .env("SWAYSOCK", &swaysock)
            .env("DRAKE_WAYLAND_DRAKE", release.join("drake"))
            .env("DRAKE_WAYLAND_DRAKED", release.join("draked"))
            .env("DRAKE_WAYLAND_FSIO", release.join("drake-fsio"))
            .status();
        drop(compositor);
        match status {
            Ok(status) if status.success() => {}
            Ok(_) => failed.push(suite.clone()),
            Err(e) => {
                eprintln!("xtask: cannot run cargo test: {e}");
                return false;
            }
        }
    }
    if failed.is_empty() {
        true
    } else {
        eprintln!("xtask: failing suites: {}", failed.join(", "));
        false
    }
}

/// Every suite file's stem, sorted.
fn all_suites() -> io::Result<Vec<String>> {
    let mut suites: Vec<String> = fs::read_dir(SUITES)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    suites.sort();
    Ok(suites)
}
