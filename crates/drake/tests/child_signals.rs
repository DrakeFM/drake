//! Termination signals in helper children,
//! through both dispatchers (`drake` and `drake-fsio`): a child that changes
//! files catches `SIGTERM`, `SIGINT` and `SIGHUP` and keeps running until its
//! parent ends it (here: a closed stdin); a read-only child still dies of
//! them. The handler's presence is read from `/proc/<pid>/status` (`SigCgt`),
//! so no signal is sent before it is installed.
#![cfg(all(feature = "gui", feature = "test-hooks"))]

use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{kill_process, Pid, Signal};

fn sibling_helper() -> PathBuf {
    let helper = Path::new(env!("CARGO_BIN_EXE_drake")).with_file_name("drake-fsio");
    assert!(
        helper.exists(),
        "{} is missing: build it with `cargo build -p drake-fsio` first",
        helper.display()
    );
    helper
}

const MUTATING: [&str; 5] = [
    "--transfer-job",
    "--reversal-job",
    "--trash-batch",
    "--mutate-one",
    "--bookmark-edit",
];
const SIGNALS: [Signal; 3] = [Signal::TERM, Signal::INT, Signal::HUP];

fn binaries() -> [(&'static str, PathBuf); 2] {
    [
        ("drake", PathBuf::from(env!("CARGO_BIN_EXE_drake"))),
        ("drake-fsio", sibling_helper()),
    ]
}

fn spawn(exe: &PathBuf, mode: &str, root: &std::path::Path) -> Child {
    Command::new(exe)
        .arg(mode)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("HOME", root.join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// The caught-signal mask of `pid`, from `/proc/<pid>/status`.
fn caught(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix("SigCgt:"))
        .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
        .unwrap_or(0)
}

fn catches_all(pid: u32) -> bool {
    let mask = caught(pid);
    SIGNALS.iter().all(|s| mask & (1 << (s.as_raw() - 1)) != 0)
}

fn send(child: &Child, signal: Signal) {
    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    kill_process(pid, signal).unwrap();
}

fn wait_for(child: &mut Child, limit: Duration) -> Option<std::process::ExitStatus> {
    let end = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() > end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn mutating_children_outlive_termination_signals_until_their_parent_ends_them() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("child-signals-{}", uuid::Uuid::new_v4()));
    for dir in ["data", "config", "home"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    for (name, exe) in binaries() {
        for mode in MUTATING {
            let mut child = spawn(&exe, mode, &root);
            let end = Instant::now() + Duration::from_secs(10);
            while !catches_all(child.id()) {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "{name} {mode} exited before installing its handler"
                );
                assert!(
                    Instant::now() < end,
                    "{name} {mode} never caught the termination signals"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            for signal in SIGNALS {
                send(&child, signal);
            }
            assert!(
                wait_for(&mut child, Duration::from_millis(300)).is_none(),
                "{name} {mode} died of a termination signal"
            );
            // Its parent ends it: the request stream closes before any request.
            let mut stdin = child.stdin.take().unwrap();
            let _ = stdin.flush();
            drop(stdin);
            let status = wait_for(&mut child, Duration::from_secs(10))
                .unwrap_or_else(|| panic!("{name} {mode} did not end on EOF"));
            assert_eq!(
                status.signal(),
                None,
                "{name} {mode} ended by a signal: {status:?}"
            );
        }
        // A read-only child keeps the default action.
        let mut child = spawn(&exe, "--stat-batch", &root);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            caught(child.id()) & (1 << (Signal::TERM.as_raw() - 1)),
            0,
            "{name} --stat-batch catches SIGTERM"
        );
        send(&child, Signal::TERM);
        let status = wait_for(&mut child, Duration::from_secs(5)).expect("the stat child ended");
        assert_eq!(
            status.signal(),
            Some(Signal::TERM.as_raw()),
            "{name} --stat-batch: {status:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
