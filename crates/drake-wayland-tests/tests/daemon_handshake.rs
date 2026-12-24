//! The window's version probe before it registers with `draked`: a window
//! asks the daemon socket `Hello` and registers only with a daemon of its
//! own protocol. Against a stand-in daemon that answers with another
//! protocol, or with no reply it can read, the window runs standalone: it
//! logs why, binds no window socket and still works. Against the `draked` of
//! the same build it binds its socket and `draked` lists it.
//!
//! Run it with `cargo xtask test-wayland daemon_handshake`. Evidence (records
//! and logs) is kept at the printed path.

use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use harness::{
    array, binaries, daemon_exchange, daemon_protocol, evidence_root, finish_evidence, json,
    require, require_wayland, swaymsg, truthy, wait_until, window_socket, Result, Run,
    DEFAULT_WAIT,
};

/// A stand-in daemon on `draked`'s socket: it answers every request line
/// with `reply` and keeps the requests it read.
struct StandIn {
    requests: Arc<Mutex<Vec<String>>>,
}

impl StandIn {
    fn start(socket: &Path, reply: &str) -> Result<Self> {
        let listener = UnixListener::bind(socket)?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (seen, reply) = (requests.clone(), format!("{reply}\n"));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_ok() {
                    seen.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(line.trim().to_owned());
                    let _ = stream.write_all(reply.as_bytes());
                }
            }
        });
        Ok(StandIn { requests })
    }

    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn log_text(run: &Run, name: &str) -> String {
    fs::read_to_string(run.root.join(format!("{name}.log"))).unwrap_or_default()
}

/// Starts `drake --debug <A>` as `name` without waiting for a window
/// socket, and waits until its window lists `A`.
fn start_standalone(run: &mut Run, name: &str) -> Result<()> {
    let (binary, a) = (run.binary.clone(), run.a.clone());
    let index = run.spawn(
        [binary.as_os_str(), OsStr::new("--debug"), a.as_os_str()],
        name,
    )?;
    run.app = Some(index);
    let validation = run.validation.clone();
    wait_until(
        "validation socket",
        DEFAULT_WAIT,
        || Ok(validation.exists()),
    )?;
    wait_until("mapped file view", DEFAULT_WAIT, || {
        Ok(truthy(&run.inspect()?["mapped"]) && truthy(&run.last["paths"]))
    })
}

/// Ends the window under test and removes its validation socket for the next.
fn end_window(run: &mut Run) -> Result<()> {
    run.app()?.terminate();
    match fs::remove_file(&run.validation) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// One window against a stand-in answering `reply`: it probes, logs
/// `warning`, binds no window socket and navigates standalone.
fn refused(run: &mut Run, name: &str, reply: &str, warning: &str) -> Result<()> {
    let socket = run.daemon_socket();
    let stand_in = StandIn::start(&socket, reply)?;
    start_standalone(run, name)?;
    wait_until(
        &format!("{name}: the window says why"),
        DEFAULT_WAIT,
        || Ok(log_text(run, name).contains(warning)),
    )?;
    // The probe has been answered: a socket it would bind now is there.
    std::thread::sleep(Duration::from_secs(1));
    let pid = run.app_pid()?;
    require(
        window_socket(&run.root, pid)?.is_none(),
        format!("{name}: the window bound its socket against the stand-in"),
    )?;
    let requests = stand_in.requests();
    require(
        requests.iter().any(|r| r.contains("\"Hello\"")),
        format!("{name}: the stand-in was not asked Hello: {requests:?}"),
    )?;
    let b = run.b.clone();
    run.goto(&b)?;
    // Focus moves away and back: an active window reports focus to a daemon
    // that registered it, and only to that one.
    swaymsg(&["workspace", "drake-elsewhere"])?;
    wait_until(
        &format!("{name}: the window is inactive"),
        DEFAULT_WAIT,
        || Ok(!truthy(&run.inspect()?["keys"]["active"])),
    )?;
    let pid = run.app_pid()?;
    swaymsg(&[&format!("[pid={pid}]"), "focus"])?;
    wait_until(
        &format!("{name}: the window is active again"),
        DEFAULT_WAIT,
        || Ok(truthy(&run.inspect()?["keys"]["active"])),
    )?;
    end_window(run)?;
    // The close has run: an unregistration it sends has arrived by now.
    std::thread::sleep(Duration::from_secs(1));
    let requests = stand_in.requests();
    run.record(
        "handshake-refused",
        json!({"case": name, "reply": reply, "requests": requests}),
    )?;
    require(
        requests.iter().all(|r| r.contains("\"Hello\"")),
        format!("{name}: the refused daemon got more than the probe: {requests:?}"),
    )?;
    fs::remove_file(&socket)?;
    Ok(())
}

fn scenario(run: &mut Run) -> Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(run.root.join("runtime/drake"))?;
    let protocol = daemon_protocol(&run.binary)?;
    let other = json!({"kind": "hello", "git_sha": "0000000", "semver": "0.0.0",
                       "protocol": protocol + 1})
    .to_string();
    refused(
        run,
        "gui-other-protocol",
        &other,
        "daemon speaks another protocol — running standalone",
    )?;
    refused(
        run,
        "gui-no-reply",
        "not a reply",
        "daemon did not answer the version probe",
    )?;
    run.start_daemon()?;
    run.start_gui("gui-same-build")?;
    let pid = run.app_pid()?;
    let socket = window_socket(&run.root, pid)?;
    require(socket.is_some(), "the window bound no socket with draked")?;
    let (daemon, binary) = (run.daemon_socket(), run.binary.clone());
    let listed = wait_until("draked lists the window", DEFAULT_WAIT, || {
        let reply = daemon_exchange(&daemon, &binary, json!({"cmd": "ListWindows"}))?;
        Ok(reply["kind"] == "windows" && !array(&reply["windows"], "windows")?.is_empty())
    });
    listed?;
    run.record("handshake-registered", json!({"protocol": protocol}))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn a_window_registers_only_with_a_daemon_of_its_protocol() {
    let outcome = (|| -> Result<()> {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root("drake-handshake-")?;
        let mut run = Run::new(&root, &binaries)?;
        let outcome = scenario(&mut run);
        run.stop();
        finish_evidence(&root, outcome)
    })();
    if let Err(error) = outcome {
        panic!("{error}");
    }
}
