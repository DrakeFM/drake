//! Shared machinery of Drake's real-Wayland suites.
//!
//! The suites drive test-hooks builds of `drake` and the `draked` daemon inside
//! the private headless Sway that `cargo xtask test-wayland` starts. Every run
//! gets its own fixture and evidence directory under the temporary directory,
//! printed at the start and kept afterwards; the processes see only that
//! directory as their home, runtime, configuration, data and cache.
//!
//! Failures are [`Error`] values, so a suite can still stop its processes and
//! unmount its filesystems before it reports one.

mod hangfs;
mod run;

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal};
use serde_json::Value;

pub use hangfs::{is_mountpoint, Hangfs};
pub use run::{Process, Run};
pub use serde_json::json;

/// How long [`wait`] polls when a step names no timeout of its own.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(20);
/// The polling interval of [`wait`].
pub const POLL: Duration = Duration::from_millis(25);

/// Why a step failed.
pub enum Error {
    /// A checked condition did not hold.
    Assertion(String),
    /// A condition did not hold before its timeout; the description says which.
    Timeout(String),
    /// A socket, file or process call failed.
    Io(io::Error),
    /// A reply was not the JSON the step expected.
    Json(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Assertion(message) => write!(f, "assertion failed: {message}"),
            Error::Timeout(description) => write!(f, "timed out: {description}"),
            Error::Io(error) => write!(f, "I/O error: {error}"),
            Error::Json(message) => write!(f, "bad JSON: {message}"),
        }
    }
}

/// A test returning `Err` prints this, so it reads as the message itself.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Error::Io(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Error::Json(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Fails with `message` unless `condition` holds.
pub fn require(condition: bool, message: impl fmt::Display) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::Assertion(message.to_string()))
    }
}

/// Polls `predicate` every [`POLL`] until it yields a value, for at most
/// `timeout`; then fails with a [`Error::Timeout`] naming `description`.
/// An error from the predicate ends the wait at once.
pub fn wait<T>(
    description: &str,
    timeout: Duration,
    mut predicate: impl FnMut() -> Result<Option<T>>,
) -> Result<T> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(value) = predicate()? {
            return Ok(value);
        }
        std::thread::sleep(POLL);
    }
    Err(Error::Timeout(description.to_owned()))
}

/// [`wait`] for a condition rather than a value.
pub fn wait_until(
    description: &str,
    timeout: Duration,
    mut predicate: impl FnMut() -> Result<bool>,
) -> Result<()> {
    wait(description, timeout, || Ok(predicate()?.then_some(())))
}

/// Whether a JSON value counts as true the way the suites test replies: not
/// null, false, zero, or an empty string, array or object.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A JSON string as text, or an error naming what was expected.
pub fn text<'a>(value: &'a Value, what: &str) -> Result<&'a str> {
    value
        .as_str()
        .ok_or_else(|| Error::Json(format!("{what} is not a string: {value}")))
}

/// A JSON array, or an error naming what was expected.
pub fn array<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| Error::Json(format!("{what} is not an array: {value}")))
}

/// Adds `key: value` to a JSON object (`values` may be null, meaning none yet).
pub fn with(mut values: Value, key: &str, value: Value) -> Result<Value> {
    if values.is_null() {
        values = Value::Object(serde_json::Map::new());
    }
    let Some(object) = values.as_object_mut() else {
        return Err(Error::Json(format!(
            "request values are not an object: {values}"
        )));
    };
    object.insert(key.to_owned(), value);
    Ok(values)
}

/// The log line of a `drake --debug` run that says its window socket was not
/// bound; such a window runs on without one, so waiting for it cannot succeed.
pub fn window_socket_failure(log: &str) -> Option<&str> {
    log.lines()
        .find(|line| {
            line.contains("window socket bind error") || line.contains("window socket not bound")
        })
        .map(str::trim)
}

/// The window sockets under `root` whose file names `keep` accepts, sorted:
/// `<root>/runtime/drake/window-<pid>-<process token>-<local id>.sock`. No
/// runtime directory yet means no socket.
fn window_sockets_named(root: &Path, keep: impl Fn(&str) -> bool) -> Result<Vec<PathBuf>> {
    let dir = root.join("runtime/drake");
    let mut found = Vec::new();
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let name = entry?.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("window-") && name.ends_with(".sock") && keep(&name) {
                    found.push(dir.join(&*name));
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    found.sort();
    Ok(found)
}

/// Every window socket of every process under `root`.
pub fn window_sockets(root: &Path) -> Result<BTreeSet<PathBuf>> {
    Ok(window_sockets_named(root, |_| true)?.into_iter().collect())
}

/// The window sockets of process `pid`, one per open window, sorted.
pub fn process_window_sockets(root: &Path, pid: u32) -> Result<Vec<PathBuf>> {
    let prefix = format!("window-{pid}-");
    window_sockets_named(root, |name| name.starts_with(&prefix))
}

/// The sockets of window `local_id` of process `pid`: one while that window
/// is open.
pub fn local_window_sockets(root: &Path, pid: u32, local_id: u64) -> Result<Vec<PathBuf>> {
    let (prefix, suffix) = (format!("window-{pid}-"), format!("-{local_id}.sock"));
    // The length check keeps prefix and suffix from overlapping: without it
    // `window-1-2.sock`, which has no process token, would match pid 1, local
    // id 2.
    window_sockets_named(root, |name| {
        name.len() >= prefix.len() + suffix.len()
            && name.starts_with(&prefix)
            && name.ends_with(&suffix)
    })
}

/// The window socket of process `pid`, once bound: one per window, named
/// `window-<pid>-<process token>-<local id>.sock`. These suites open one
/// window per process, so more than one is an error.
pub fn window_socket(root: &Path, pid: u32) -> Result<Option<PathBuf>> {
    let mut found = process_window_sockets(root, pid)?;
    require(
        found.len() <= 1,
        format!("expected one window socket for {pid}: {found:?}"),
    )?;
    Ok(found.pop())
}

/// One request and its one-line reply over a Unix socket, 10 s for each way.
pub fn exchange(path: &Path, request: &Value) -> Result<Value> {
    let timeout = Some(Duration::from_secs(10));
    let mut connection = UnixStream::connect(path)?;
    connection.set_read_timeout(timeout)?;
    connection.set_write_timeout(timeout)?;
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    connection.write_all(&line)?;
    let mut reply = Vec::new();
    BufReader::new(connection.take(1024 * 1024)).read_until(b'\n', &mut reply)?;
    Ok(serde_json::from_slice(&reply)?)
}

static PROTOCOLS: Mutex<Option<HashMap<PathBuf, u64>>> = Mutex::new(None);

/// The daemon protocol `binary` speaks, asked once per binary with
/// `--daemon-protocol`: the suites test the built binary, whatever this
/// crate was compiled against.
pub fn daemon_protocol(binary: &Path) -> Result<u64> {
    let mut protocols = PROTOCOLS.lock().unwrap_or_else(PoisonError::into_inner);
    let protocols = protocols.get_or_insert_with(HashMap::new);
    if let Some(protocol) = protocols.get(binary) {
        return Ok(*protocol);
    }
    let output = Command::new(binary).arg("--daemon-protocol").output()?;
    require(
        output.status.success(),
        format!("{} --daemon-protocol: {}", binary.display(), output.status),
    )?;
    let protocol = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .map_err(|e| Error::Json(format!("--daemon-protocol printed no number: {e}")))?;
    protocols.insert(binary.to_path_buf(), protocol);
    Ok(protocol)
}

/// [`exchange`] with the daemon: every request carries `"protocol": N`.
pub fn daemon_exchange(path: &Path, binary: &Path, request: Value) -> Result<Value> {
    let request = with(request, "protocol", daemon_protocol(binary)?.into())?;
    exchange(path, &request)
}

/// The executables a suite starts.
#[derive(Clone, Debug)]
pub struct Binaries {
    /// `drake`, built with `gui,test-hooks` (`DRAKE_WAYLAND_DRAKE`).
    pub drake: PathBuf,
    /// `draked` (`DRAKE_WAYLAND_DRAKED`).
    pub draked: PathBuf,
    /// `drake-fsio`, the helper host (`DRAKE_WAYLAND_FSIO`).
    pub fsio: PathBuf,
    /// This crate's `hangfs`.
    pub hangfs: PathBuf,
    /// This crate's `fake-zoxide`.
    pub zoxide: PathBuf,
    /// This crate's `bindings_terminal`, the stand-in terminal and opener.
    pub terminal: PathBuf,
}

impl Binaries {
    /// Reads the Drake binaries from the environment `cargo xtask test-wayland`
    /// sets; `hangfs`, `zoxide` and `terminal` come from [`binaries!`].
    pub fn from_env(hangfs: &str, zoxide: &str, terminal: &str) -> Result<Self> {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| {
                    Error::Assertion(format!(
                        "{name} is not set: run the suites with `cargo xtask test-wayland`"
                    ))
                })
        };
        Ok(Binaries {
            drake: std::path::absolute(var("DRAKE_WAYLAND_DRAKE")?)?,
            draked: std::path::absolute(var("DRAKE_WAYLAND_DRAKED")?)?,
            fsio: std::path::absolute(var("DRAKE_WAYLAND_FSIO")?)?,
            hangfs: hangfs.into(),
            zoxide: zoxide.into(),
            terminal: terminal.into(),
        })
    }
}

/// The [`Binaries`] of a suite in this crate. A macro, because only the
/// integration tests of this crate are told where its own binaries are.
#[macro_export]
macro_rules! binaries {
    () => {
        $crate::Binaries::from_env(
            env!("CARGO_BIN_EXE_hangfs"),
            env!("CARGO_BIN_EXE_fake-zoxide"),
            env!("CARGO_BIN_EXE_bindings_terminal"),
        )
    };
}

/// Installs the stand-in terminal emulator for `$TERMINAL` as
/// `<root>/fake-terminal/alacritty`, so Drake passes it alacritty's
/// working-directory flag: each start appends `<cwd>|<arguments>` to
/// `terminal-cwd.log` beside it and exits. Returns its path.
pub fn fake_terminal(root: &Path, binaries: &Binaries) -> Result<PathBuf> {
    let dir = root.join("fake-terminal");
    std::fs::create_dir_all(&dir)?;
    let script = dir.join("alacritty");
    std::fs::copy(&binaries.terminal, &script)?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

/// Fails unless the suite runs inside a Wayland session.
pub fn require_wayland() -> Result<()> {
    require(
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()),
        "Wayland session required",
    )
}

/// A new private (0700) directory `<temporary dir>/<prefix><random>`, printed
/// as `Evidence: <path>`: the run's fixtures, logs and evidence stay there.
pub fn evidence_root(prefix: &str) -> Result<PathBuf> {
    let base = std::env::temp_dir();
    for _ in 0..100 {
        use std::hash::{BuildHasher, Hasher};
        let mut seed = std::hash::RandomState::new().build_hasher().finish();
        let name: String = (0..8)
            .map(|_| {
                let digit = u32::try_from(seed % 36).unwrap_or(0);
                seed /= 36;
                char::from_digit(digit, 36).unwrap_or('x')
            })
            .collect();
        let root = base.join(format!("{prefix}{name}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => {
                println!("Evidence: {}", root.display());
                return Ok(root);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::Assertion(format!(
        "no free evidence directory under {}",
        base.display()
    )))
}

/// Ends a run's evidence: a passing run keeps only its records, logs and
/// screenshots, so its fixtures (gigabytes of synthetic data for some suites)
/// do not pile up; a failing run keeps everything. Call it after every process
/// of the run has stopped and every mount under `root` is gone.
pub fn finish_evidence(root: &Path, outcome: Result<()>) -> Result<()> {
    if outcome.is_ok() {
        prune_evidence(root);
    }
    outcome
}

/// Removes everything under `root` but records (`*.json`), logs (`*.log`) and
/// screenshots (`*.png`), and the folders left empty. A folder on another
/// filesystem (a mount that did not go) is left as it is.
pub fn prune_evidence(root: &Path) {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = std::fs::symlink_metadata(root) {
        prune_dir(root, meta.dev());
    }
}

/// Whether `dir` is empty afterwards.
fn prune_dir(dir: &Path, dev: u64) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // A scenario may leave a folder closed; it is the run's own.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            match std::fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(_) => return false,
            }
        }
        Err(_) => return false,
    };
    let mut empty = true;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            empty = false;
            continue;
        };
        let gone = if meta.is_dir() {
            if meta.dev() == dev {
                if meta.permissions().mode() & 0o700 != 0o700 {
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
                }
                prune_dir(&path, dev) && std::fs::remove_dir(&path).is_ok()
            } else {
                false
            }
        } else {
            let kept = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e, "json" | "log" | "png"));
            !kept && std::fs::remove_file(&path).is_ok()
        };
        empty &= gone;
    }
    empty
}

/// Seconds on the monotonic clock, as the records stamp them.
pub fn monotonic() -> f64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    #[allow(clippy::cast_precision_loss)]
    let seconds = now.tv_sec as f64 + now.tv_nsec as f64 / 1e9;
    seconds
}

/// Waits for `child` to exit, for at most `timeout`; `None` if it did not.
pub fn wait_child(child: &mut Child, timeout: Duration) -> Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(POLL);
    }
}

/// Runs `command` to completion with its output captured; a command still
/// running after `timeout` is killed and fails the step.
pub fn output_with_timeout(command: &mut Command, timeout: Duration) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let stdout = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let Some(status) = wait_child(&mut child, timeout)? else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Timeout(format!("{command:?} after {timeout:?}")));
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Runs `swaymsg` with `args` in the compositor's environment; fails unless it
/// succeeds.
pub fn swaymsg(args: &[&str]) -> Result<()> {
    let status = Command::new("swaymsg")
        .args(args)
        .stdout(Stdio::null())
        .status()?;
    require(status.success(), format!("swaymsg {args:?}: {status}"))
}

/// The compositor's tree (`swaymsg -t get_tree`).
pub fn sway_tree() -> Result<Value> {
    let output = Command::new("swaymsg").args(["-t", "get_tree"]).output()?;
    require(
        output.status.success(),
        format!("swaymsg -t get_tree: {}", output.status),
    )?;
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// The rectangle of the Drake window of process `pid` in `tree`.
pub fn window_rect(tree: &Value, pid: u32) -> Option<&Value> {
    if tree["pid"].as_u64() == Some(u64::from(pid)) && tree["app_id"] == "org.drake.Drake" {
        return Some(&tree["rect"]);
    }
    ["nodes", "floating_nodes"]
        .iter()
        .filter_map(|key| tree[*key].as_array())
        .flatten()
        .find_map(|child| window_rect(child, pid))
}

/// Focuses the Drake window of process `pid` as soon as the compositor has
/// mapped it, for at most `timeout`. A process can answer on its sockets
/// before its toplevel is in the tree, and until then `swaymsg [pid=…] focus`
/// matches no window and fails.
pub fn focus_window(pid: u32, timeout: Duration) -> Result<()> {
    wait_until(
        &format!("the window of process {pid} is mapped"),
        timeout,
        || Ok(window_rect(&sway_tree()?, pid).is_some()),
    )?;
    swaymsg(&[&format!("[pid={pid}]"), "focus"])
}

/// Every live descendant of `pid`, from /proc.
pub fn descendants(pid: u32) -> Result<Vec<u32>> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|ppid| ppid.parse::<u32>().ok());
        if let Some(parent) = parent {
            children.entry(parent).or_default().push(id);
        }
    }
    let (mut found, mut todo) = (Vec::new(), vec![pid]);
    while let Some(next) = todo.pop() {
        for child in children.get(&next).into_iter().flatten() {
            found.push(*child);
            todo.push(*child);
        }
    }
    Ok(found)
}

/// `kill(2)` of `pid`; a process already gone is not an error.
pub fn kill(pid: u32, signal: Signal) -> Result<()> {
    let pid = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| Error::Assertion(format!("no such pid {pid}")))?;
    match rustix::process::kill_process(pid, signal) {
        Err(rustix::io::Errno::SRCH) | Ok(()) => Ok(()),
        Err(e) => Err(Error::Io(e.into())),
    }
}

fn signal_name(signal: Signal) -> &'static str {
    if signal == Signal::KILL {
        "SIGKILL"
    } else if signal == Signal::TERM {
        "SIGTERM"
    } else {
        "other"
    }
}

/// Signals the app under test and all its descendants together, as a
/// session stop does through the cgroup, and records it as `session-stop`.
pub fn session_stop(run: &mut Run, signal: Signal) -> Result<()> {
    let pid = run.app_pid()?;
    let mut targets = vec![pid];
    targets.extend(descendants(pid)?);
    for target in &targets {
        kill(*target, signal)?;
    }
    run.record(
        "session-stop",
        json!({"signal": signal_name(signal), "processes": targets.len()}),
    )
}

/// The median of `samples`: the mean of the middle two for an even count.
pub fn median(samples: &[f64]) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    if n == 0 {
        return f64::NAN;
    }
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        f64::midpoint(sorted[n / 2 - 1], sorted[n / 2])
    }
}

#[cfg(test)]
mod prune_tests {
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_passing_run_keeps_only_records_logs_and_screenshots() {
        let root = std::env::temp_dir().join(format!(
            "drake-prune-test-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        ));
        let backing = root.join("fuse/backing/tree");
        std::fs::create_dir_all(&backing).expect("fixture");
        std::fs::write(backing.join("big.bin"), [0u8; 4096]).expect("fixture");
        std::fs::write(root.join("observations.json"), "[]").expect("record");
        std::fs::create_dir_all(root.join("home/.local/state/drake")).expect("log dir");
        std::fs::write(root.join("home/.local/state/drake/drake.log"), "log").expect("log");
        std::fs::write(root.join("shot.png"), [0u8; 8]).expect("screenshot");
        let closed = root.join("closed");
        std::fs::create_dir(&closed).expect("closed");
        std::fs::write(closed.join("inside"), "x").expect("inside");
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).expect("close");
        super::prune_evidence(&root);
        let left = |p: &str| root.join(p).exists();
        let kept = [
            left("observations.json"),
            left("home/.local/state/drake/drake.log"),
            left("shot.png"),
        ];
        let gone = [left("fuse"), left("closed")];
        let _ = std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(kept, [true; 3], "records, logs and screenshots stay");
        assert_eq!(gone, [false; 2], "fixtures go");
    }
}

#[cfg(test)]
mod window_socket_failure_tests {
    use super::window_socket_failure;

    #[test]
    fn a_bind_error_in_the_log_is_found() {
        let log = "2026-01-01T00:00:00Z  INFO drake: start\n\
                   2026-01-01T00:00:01Z ERROR drake::window: window socket bind error: \
                   path must be shorter than SUN_LEN\n";
        assert_eq!(
            window_socket_failure(log),
            Some(
                "2026-01-01T00:00:01Z ERROR drake::window: window socket bind error: \
                 path must be shorter than SUN_LEN"
            )
        );
        assert!(window_socket_failure(
            "ERROR drake::window: window socket not bound: socket folder is not private\n"
        )
        .is_some());
        assert_eq!(window_socket_failure("INFO drake: start\n"), None);
    }
}

#[cfg(test)]
mod window_sockets_tests {
    use std::path::PathBuf;

    #[test]
    fn sockets_are_found_by_process_and_local_id() {
        let root = std::env::temp_dir().join(format!(
            "drake-window-sockets-test-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        ));
        let missing = super::window_sockets(&root).map(|s| s.len());
        let dir = root.join("runtime/drake");
        std::fs::create_dir_all(&dir).expect("fixture");
        for name in [
            "window-7-tok-1.sock",
            "window-7-tok-2.sock",
            "window-70-tok-1.sock",
            "window-7-1.sock",
            "window-7-tok-1.lock",
            "daemon.sock",
        ] {
            std::fs::write(dir.join(name), "").expect("fixture");
        }
        let names = |paths: Vec<PathBuf>| -> Vec<String> {
            paths
                .iter()
                .filter_map(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .collect()
        };
        let all = super::window_sockets(&root).map(|s| names(s.into_iter().collect()));
        let process = super::process_window_sockets(&root, 7).map(names);
        let local = super::local_window_sockets(&root, 7, 1).map(names);
        let single = super::window_socket(&root, 70).map(|s| s.is_some());
        let several = super::window_socket(&root, 7).is_err();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(missing.ok(), Some(0), "no runtime directory, no socket");
        assert_eq!(
            all.ok(),
            Some(vec![
                "window-7-1.sock".to_owned(),
                "window-7-tok-1.sock".to_owned(),
                "window-7-tok-2.sock".to_owned(),
                "window-70-tok-1.sock".to_owned(),
            ])
        );
        assert_eq!(
            process.ok(),
            Some(vec![
                "window-7-1.sock".to_owned(),
                "window-7-tok-1.sock".to_owned(),
                "window-7-tok-2.sock".to_owned(),
            ])
        );
        assert_eq!(local.ok(), Some(vec!["window-7-tok-1.sock".to_owned()]));
        assert_eq!(single.ok(), Some(true));
        assert!(several, "two sockets of one process are an error");
    }
}
