//! Window sockets a crashed window leaves behind: a window killed with SIGKILL
//! cannot remove its `window-<pid>-<token>-<id>.sock`. The next window that
//! binds its own socket, and the next `draked` start, remove such a socket
//! once its process is gone and it refuses connections; a live window's
//! socket stays. A window whose socket path is too long for a Unix socket
//! says so in its status bar.
//!
//! Run it with `cargo xtask test-wayland window_sockets`.

use std::path::{Path, PathBuf};

use harness::{
    binaries, evidence_root, finish_evidence, require, require_wayland, wait_until, window_socket,
    Error, Result, Run, DEFAULT_WAIT,
};
use rustix::process::Signal;

/// Kills the process at `index` in `run` with SIGKILL and waits for it.
fn kill(run: &mut Run, index: usize) -> Result<()> {
    let process = run
        .processes
        .get_mut(index)
        .ok_or_else(|| Error::Assertion(format!("no process {index}")))?;
    process.signal(Signal::KILL)?;
    process.wait(DEFAULT_WAIT)?;
    Ok(())
}

/// The window under test's socket.
fn own_socket(run: &mut Run) -> Result<PathBuf> {
    let pid = run.app_pid()?;
    window_socket(&run.root, pid)?.ok_or_else(|| Error::Assertion("window socket absent".into()))
}

/// Kills the window under test and returns the socket it left.
fn crash_window(run: &mut Run) -> Result<PathBuf> {
    let socket = own_socket(run)?;
    let index = run
        .app
        .ok_or_else(|| Error::Assertion("no window under test".into()))?;
    kill(run, index)?;
    require(socket.exists(), "a killed window leaves its socket")?;
    Ok(socket)
}

/// Restarts `draked`: kills the running one and starts another.
fn restart_daemon(run: &mut Run) -> Result<()> {
    let index = run
        .processes
        .iter()
        .position(|p| p.name == "daemon" && p.child.id() != 0)
        .ok_or_else(|| Error::Assertion("no daemon".into()))?;
    kill(run, index)?;
    run.processes[index].name = "daemon-killed".into();
    std::fs::remove_file(run.daemon_socket())?;
    run.start_daemon()
}

fn gone(path: &Path) -> bool {
    !path.exists()
}

fn scenario(run: &mut Run) -> Result<()> {
    run.start()?;
    let first = crash_window(run)?;
    run.start_gui("second")?;
    wait_until("the next window removes the orphan", DEFAULT_WAIT, || {
        Ok(gone(&first))
    })?;
    let second = crash_window(run)?;
    restart_daemon(run)?;
    wait_until("draked's start removes the orphan", DEFAULT_WAIT, || {
        Ok(gone(&second))
    })?;
    run.start_gui("third")?;
    let third = own_socket(run)?;
    run.start_gui("fourth")?;
    restart_daemon(run)?;
    std::thread::sleep(std::time::Duration::from_secs(1));
    require(
        third.exists() && own_socket(run)?.exists(),
        "a window binding and draked's start keep live windows' sockets",
    )
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn orphaned_window_sockets_are_swept() {
    let outcome = (|| -> Result<()> {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root("drake-window-sockets-")?;
        let mut run = Run::new(&root, &binaries)?;
        println!("evidence {}", root.display());
        let outcome = scenario(&mut run);
        run.stop();
        finish_evidence(&root, outcome)
    })();
    if let Err(error) = outcome {
        panic!("{error}");
    }
}

/// Longest path `bind(2)` takes for a Unix socket: `sun_path` holds 108 bytes
/// with the terminating NUL.
const SOCKET_PATH_MAX: usize = 107;

/// A window whose socket path is too long for a Unix socket runs on without
/// one: it says so in its status bar, and the harness names the cause instead
/// of timing out.
fn too_long_scenario(run: &mut Run) -> Result<()> {
    run.start_daemon()?;
    let refused = run.start_gui("gui");
    let Err(error) = refused else {
        return Err(Error::Assertion(
            "a window socket path over the limit was bound".into(),
        ));
    };
    require(
        error.to_string().contains("without its window socket"),
        format!("the harness names the unbound window socket: {error}"),
    )?;
    let validation = run.validation.clone();
    wait_until(
        "validation socket",
        DEFAULT_WAIT,
        || Ok(validation.exists()),
    )?;
    let shown = harness::wait("the status bar names the socket path", DEFAULT_WAIT, || {
        let status = run.inspect()?["keys"]["status_text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        Ok(status.contains("socket path").then_some(status))
    })?;
    run.record("socket-too-long", serde_json::json!({ "status": shown }))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn a_window_socket_path_over_the_limit_is_reported() {
    let outcome = (|| -> Result<()> {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root("drake-window-sockets-")?;
        // `<deep>/runtime/drake/daemon.sock` still fits; the window's
        // `window-<pid>-<32 hex>-<id>.sock` beside it does not.
        let fixed = root.as_os_str().len() + "/runtime/drake/".len();
        let pad = (SOCKET_PATH_MAX - "daemon.sock".len())
            .checked_sub(fixed + 1)
            .filter(|pad| *pad > 0)
            .ok_or_else(|| {
                Error::Assertion(format!("evidence root too long: {}", root.display()))
            })?;
        let deep = root.join("p".repeat(pad));
        std::fs::create_dir(&deep)?;
        let window_len = fixed + pad + 1 + "window-1--1.sock".len() + 32;
        require(
            window_len > SOCKET_PATH_MAX,
            format!("the window socket path would fit: {window_len} bytes"),
        )?;
        let mut run = Run::new(&deep, &binaries)?;
        let outcome = too_long_scenario(&mut run);
        run.stop();
        finish_evidence(&root, outcome)
    })();
    if let Err(error) = outcome {
        panic!("{error}");
    }
}
