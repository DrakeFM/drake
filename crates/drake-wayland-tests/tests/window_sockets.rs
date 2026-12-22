//! Window sockets a crashed window leaves behind: a window killed with SIGKILL
//! cannot remove its `window-<pid>-<token>-<id>.sock`. The next window that
//! binds its own socket, and the next `draked` start, remove such a socket
//! once its process is gone and it refuses connections; a live window's
//! socket stays.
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
