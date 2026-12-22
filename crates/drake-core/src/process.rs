use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const POLL: Duration = Duration::from_millis(25);

pub fn output_unless(
    cmd: &mut Command,
    cancelled: &dyn Fn() -> bool,
) -> std::io::Result<Option<Output>> {
    use std::os::unix::process::CommandExt;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A separate group lets cancellation kill forked helpers too.
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    loop {
        if let Some(status) = child.try_wait()? {
            let stdout = out.join().unwrap_or_default();
            let stderr = err.join().unwrap_or_default();
            return Ok(Some(Output {
                status,
                stdout,
                stderr,
            }));
        }
        if cancelled() {
            match i32::try_from(child.id())
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                Some(pgid) => {
                    let _ =
                        rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
                }
                None => {
                    let _ = child.kill();
                }
            }
            let _ = child.wait();
            let _ = out.join();
            let _ = err.join();
            tracing::debug!("process: child killed on cancel");
            return Ok(None);
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn completes_with_output_when_not_cancelled() {
        let out = output_unless(
            Command::new("sh").args(["-c", "echo hi; echo err >&2"]),
            &|| false,
        )
        .unwrap()
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hi\n");
        assert_eq!(out.stderr, b"err\n");
    }

    #[test]
    fn cancel_kills_a_long_running_child_promptly() {
        let flag = Arc::new(AtomicBool::new(false));
        let setter = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            setter.store(true, Ordering::Relaxed);
        });
        let t0 = std::time::Instant::now();
        let out = output_unless(Command::new("sleep").arg("10"), &|| {
            flag.load(Ordering::Relaxed)
        })
        .unwrap();
        assert!(out.is_none());
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "took {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn cancel_kills_the_childs_own_children_too() {
        let pid_file =
            std::env::temp_dir().join(format!("drake-process-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&pid_file);
        let script = format!(
            "sleep 300 & echo $! > '{0}.tmp' && mv '{0}.tmp' '{0}'; wait",
            pid_file.display()
        );
        let watched = pid_file.clone();
        let t0 = std::time::Instant::now();
        let out = output_unless(Command::new("sh").args(["-c", &script]), &|| {
            watched.exists() || t0.elapsed() > Duration::from_secs(5)
        })
        .unwrap();
        assert!(out.is_none());
        let grandchild = std::fs::read_to_string(&pid_file).unwrap();
        let _ = std::fs::remove_file(&pid_file);
        let grandchild: u32 = grandchild
            .trim()
            .parse()
            .unwrap_or_else(|e| panic!("grandchild pid {grandchild:?}: {e}"));
        let proc_dir = std::path::PathBuf::from(format!("/proc/{grandchild}"));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while proc_dir.exists() && std::time::Instant::now() < deadline {
            let state = std::fs::read_to_string(proc_dir.join("stat")).unwrap_or_default();
            // `Z` (zombie) and `X` (being reaped) are both dead.
            if matches!(state.split_whitespace().nth(2), Some("Z" | "X")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let state = std::fs::read_to_string(proc_dir.join("stat")).unwrap_or_default();
        assert!(
            state.is_empty() || matches!(state.split_whitespace().nth(2), Some("Z" | "X")),
            "grandchild still running: {state}"
        );
    }
}
