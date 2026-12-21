//! Real-Wayland checks of a graceful stop of the real app. SIGTERM reaches
//! Drake and every one of its descendants at once, as a session stop delivers
//! it, in each of these situations (one test each):
//!
//! - `held_copy`: a copy held in a real blocked FUSE write (private hangfs).
//!   Drake must not exit while the cancelled copy still undoes its work, a
//!   second SIGTERM is only logged, and once the write is released the copy
//!   rolls back, Drake exits 0 and no recovery journal is left.
//! - `ack`: a finished copy held before its result reaches the main loop
//!   (child parked on `Ack`, journal open). Drake holds until the fold sends
//!   the `Ack`; the copy is kept, no journal is left, and the next start finds
//!   nothing to recover.
//! - `undo`: an undo of a cross-device move, mid-transfer. The stop cancels
//!   it, the child compensates (held after its first restored unit, so the
//!   hold is observed), the moved files stay complete at the target, Drake
//!   exits 0.
//! - `ack_crash`: not a stop — a finished copy held before its `Ack`, then
//!   Drake and its child killed. The next start names the job completed with a
//!   filled Keep on Enter; Esc closes the prompt without an answer (journal and
//!   copy stay, the start after asks again); Enter keeps the copy and retires
//!   the journal.
//! - `queued`: a copy queued behind full worker slots never starts.
//! - `prompt`: the close-with-jobs prompt is open; the stop closes the window
//!   as "Close & cancel" does and the prompt's own answer never runs.
//! - `rename`: an inline rename is open with a new name typed; nothing is
//!   renamed.
//! - `recovery`: the recovery prompt of a left-behind journal is open; Drake
//!   exits 0 and the journal stays for the next start.
//! - `idle`: no jobs; Drake exits at once.
//! - `paste_crash`: not a stop — a byte paste held in its first write (hangfs
//!   hangs every write), then Drake killed as a crash or a lost compositor
//!   ends it. The name asked for must stay free: only the hidden part file is
//!   left.
//! - `fm1`: `drake --file-manager1` with a copy held; a `ShowFolders` whose
//!   probe is suspended across the signal, and one sent after it, open no
//!   window.
//!
//! Private XDG directories and synthetic data only. Run them with
//! `cargo xtask test-wayland graceful_stop::`; evidence (records, logs,
//! screenshots) is kept at the printed path.

mod graceful_stop {
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::hash::Hasher;
    use std::io::{self, BufRead, BufReader, Read};
    use std::os::unix::process::ExitStatusExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitStatus, Output, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use harness::{
        array, binaries, evidence_root, exchange, finish_evidence, json, output_with_timeout,
        require, require_wayland, sway_tree, swaymsg, truthy, wait_until, window_socket, Binaries,
        Error, Hangfs, Result, Run, DEFAULT_WAIT,
    };
    use rustix::process::{Pid, Signal};
    use serde_json::Value;

    const SECOND: Duration = Duration::from_secs(1);

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn sleep_ms(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn path_text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    /// What a case runs on besides the session.
    #[derive(Clone, Copy)]
    enum Mount {
        None,
        /// hangfs with its default threshold.
        Hangfs,
        /// hangfs whose writes hang once a file reaches this many MiB.
        HangfsAfterMb(&'static str),
    }

    /// Mounts hangfs under `root`; `after_mb` sets its threshold through the
    /// environment it inherits, as its only way to take one.
    fn mount_hangfs(root: &Path, binaries: &Binaries, after_mb: Option<&str>) -> Result<Hangfs> {
        if let Some(after_mb) = after_mb {
            std::env::set_var("HANGFS_AFTER_MB", after_mb);
        }
        let mounted = Hangfs::new(root, binaries);
        if after_mb.is_some() {
            std::env::remove_var("HANGFS_AFTER_MB");
        }
        mounted
    }

    /// One session: fixtures, `draked` and one window, then (for `mount`) a
    /// private hangfs; `scenario` runs, and the session is torn down whatever
    /// it returned.
    fn session(
        case: &str,
        mount: Mount,
        scenario: impl FnOnce(&mut Run, Option<&mut Hangfs>) -> Result<()>,
    ) {
        if let Err(error) = run_session(case, mount, scenario) {
            panic!("{case}: {error}");
        }
    }

    fn run_session(
        case: &str,
        mount: Mount,
        scenario: impl FnOnce(&mut Run, Option<&mut Hangfs>) -> Result<()>,
    ) -> Result<()> {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root(&format!("drake-stop-{case}-"))?;
        let mut run = Run::new(&root, &binaries)?;
        let mut fs = None;
        let outcome = (|| {
            run.start()?;
            let after_mb = match mount {
                Mount::None => None,
                Mount::Hangfs => Some(None),
                Mount::HangfsAfterMb(mb) => Some(Some(mb)),
            };
            if let Some(after_mb) = after_mb {
                let fsroot = root.join("fuse");
                fs::create_dir(&fsroot)?;
                fs = Some(mount_hangfs(&fsroot, &binaries, after_mb)?);
            }
            scenario(&mut run, fs.as_mut())?;
            run.record("PASS", Value::Null)
        })();
        if let Err(error) = &outcome {
            let _ = run.record("FAIL", json!({"error": error.to_string()}));
        }
        if let Some(fs) = &fs {
            fs.release();
        }
        run.stop();
        let unmounted = fs.as_mut().map_or(Ok(()), Hangfs::stop);
        finish_evidence(&root, outcome.and(unmounted))
    }

    fn mounted(fs: Option<&mut Hangfs>) -> Result<&mut Hangfs> {
        fs.ok_or_else(|| Error::Assertion("hangfs not mounted".into()))
    }

    /// Every live descendant of `pid`, from /proc.
    fn descendants(pid: u32) -> Result<Vec<u32>> {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for entry in fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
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
    fn kill(pid: u32, signal: Signal) -> Result<()> {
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

    /// Signals Drake and all its descendants together, like a cgroup stop.
    fn session_stop(run: &mut Run, signal: Signal) -> Result<()> {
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

    /// `text` without its ANSI colour sequences (`ESC [ <digits;> m`).
    fn strip_ansi(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("\x1b[") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let digits = after
                .find(|c: char| !(c.is_ascii_digit() || c == ';'))
                .unwrap_or(after.len());
            if after[digits..].starts_with('m') {
                rest = &after[digits + 1..];
            } else {
                out.push_str("\x1b[");
                rest = after;
            }
        }
        out.push_str(rest);
        out
    }

    /// The log `<root>/<name>.log`, colours removed.
    fn log_text(run: &Run, name: &str) -> Result<String> {
        let bytes = fs::read(run.root.join(format!("{name}.log")))?;
        Ok(strip_ansi(&String::from_utf8_lossy(&bytes)))
    }

    /// The recovery journals left in the private data directory, sorted.
    fn journals(run: &Run) -> Result<Vec<String>> {
        let mut found = Vec::new();
        match fs::read_dir(run.root.join("data/drake/jobs")) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path.extension().is_some_and(|e| e == "journal") {
                        if let Some(name) = path.file_name() {
                            found.push(name.to_string_lossy().into_owned());
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        found.sort();
        Ok(found)
    }

    /// A fingerprint of a file's bytes (`SipHash` over the whole content, fed in
    /// fixed 1 MiB blocks), to tell whether a file changed within one test.
    fn digest(path: &Path) -> Result<u64> {
        let mut file = File::open(path)?;
        let mut hasher = std::hash::DefaultHasher::new();
        let mut block = vec![0; 1024 * 1024];
        let mut total = 0u64;
        loop {
            let mut filled = 0;
            while filled < block.len() {
                let n = file.read(&mut block[filled..])?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                break;
            }
            hasher.write(&block[..filled]);
            total += filled as u64;
        }
        hasher.write_u64(total);
        Ok(hasher.finish())
    }

    /// Writes `bytes` random bytes from the kernel to a new file at `path`.
    fn random_file(path: &Path, bytes: u64) -> Result<()> {
        let mut source = File::open("/dev/urandom")?.take(bytes);
        let mut output = File::create(path)?;
        let copied = io::copy(&mut source, &mut output)?;
        require(
            copied == bytes,
            format!("{copied} random bytes, not {bytes}"),
        )
    }

    /// The compositor ids of the Drake windows of process `pid`.
    fn windows_of(pid: u32) -> Result<Vec<Value>> {
        fn walk(node: &Value, pid: u32, found: &mut Vec<Value>) {
            if node["pid"].as_u64() == Some(u64::from(pid)) && node["app_id"] == "org.drake.Drake" {
                found.push(node["id"].clone());
            }
            for key in ["nodes", "floating_nodes"] {
                for child in node[key].as_array().into_iter().flatten() {
                    walk(child, pid, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(&sway_tree()?, pid, &mut found);
        Ok(found)
    }

    /// The exit code, or the negated signal number of a killed process.
    fn returncode(status: ExitStatus) -> i32 {
        status
            .code()
            .or_else(|| status.signal().map(|s| -s))
            .unwrap_or(i32::MIN)
    }

    fn app_running(run: &mut Run) -> Result<bool> {
        Ok(run.app()?.poll()?.is_none())
    }

    fn logged(run: &Run, name: &str, needle: &str) -> Result<bool> {
        Ok(log_text(run, name)?.contains(needle))
    }

    /// Waits for the exit; it must be 0 and through the stop path.
    fn stopped(run: &mut Run, name: &str, timeout: Duration) -> Result<String> {
        let started = Instant::now();
        let status = run.app()?.wait(timeout)?;
        let text = log_text(run, name)?;
        let code = returncode(status);
        let after_s = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        run.record("exited", json!({"code": code, "after_s": after_s}))?;
        require(code == 0, format!("exit code {code}"))?;
        require(text.contains("app: stop"), "stop not logged")?;
        require(
            text.contains("app: stopped; quitting"),
            "did not quit through the stop path",
        )?;
        require(
            !text.contains("shutdown bound passed"),
            "a job ran into the overall bound",
        )?;
        let pid = run.app_pid()?;
        require(
            window_socket(&run.root, pid)?.is_none(),
            "window socket left behind",
        )?;
        Ok(text)
    }

    /// Starts the real GUI again on the same private XDG data.
    fn restart(run: &mut Run, name: &str) -> Result<()> {
        match fs::remove_file(&run.validation) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        run.start_gui(name)?;
        wait_until("restarted window mapped", DEFAULT_WAIT, || {
            Ok(truthy(&run.inspect()?["mapped"]))
        })
    }

    fn close_window(run: &mut Run) -> Result<()> {
        let id = run.window_id()?;
        require(
            run.command("close_window", json!({"window_id": id}))?["result"] == "ok",
            "close request",
        )?;
        run.app()?.wait(secs(15)).map(drop)
    }

    fn popup_open(run: &mut Run) -> Result<bool> {
        Ok(truthy(&run.inspect()?["keys"]["popup_open"]))
    }

    fn focus(run: &mut Run) -> Result<()> {
        let criterion = format!("[pid={}]", run.app_pid()?);
        swaymsg(&[&criterion, "focus"])?;
        wait_until("window active", DEFAULT_WAIT, || {
            Ok(truthy(&run.inspect()?["keys"]["active"]))
        })
    }

    /// Synthetic input through `wtype`, in the compositor's environment.
    fn wtype(args: &[&str]) -> Result<()> {
        let status = Command::new("wtype").args(args).status()?;
        require(status.success(), format!("wtype {args:?}: {status}"))
    }

    fn held_copy_job(run: &mut Run, fs: &mut Hangfs) -> Result<PathBuf> {
        let source = run.a.join("large synthetic.bin");
        File::create(&source)?.set_len(128 * 1024 * 1024)?;
        fs.arm()?;
        let id = run.job(
            "copy",
            json!({"sources": [path_text(&source)], "destination": path_text(&fs.mount),
                   "conflict": "overwrite"}),
        )?;
        fs.reached()?;
        run.held_row(&id, false)?;
        let left = journals(run)?;
        require(!left.is_empty(), "the running copy has a recovery journal")?;
        run.record("held-copy", json!({"id": id, "journals": left}))?;
        Ok(source)
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn held_copy() {
        session("held-copy", Mount::Hangfs, |run, fs| {
            let fs = mounted(fs)?;
            let source = held_copy_job(run, fs)?;
            session_stop(run, Signal::TERM)?;
            wait_until("stop logged", DEFAULT_WAIT, || {
                logged(run, "gui", "app: stop")
            })?;
            // The copy is still blocked: Drake holds for it instead of exiting.
            std::thread::sleep(SECOND);
            require(
                app_running(run)?,
                "Drake exited while its cancelled copy was still undoing",
            )?;
            require(
                logged(run, "gui", "holding for the jobs of closed windows")?,
                "no hold for the parked copy",
            )?;
            run.app()?.signal(Signal::TERM)?;
            wait_until("repeat logged", DEFAULT_WAIT, || {
                logged(run, "gui", "stop already in progress")
            })?;
            require(app_running(run)?, "a second SIGTERM ended Drake")?;
            run.record("holding", json!({"repeat_logged": true}))?;
            fs.release();
            stopped(run, "gui", secs(45))?;
            require(
                journals(run)?.is_empty(),
                "a recovery journal was left behind",
            )?;
            let name = source.file_name().unwrap_or_default();
            require(
                !fs.backing.join(name).exists(),
                "the cancelled copy was not rolled back",
            )
        });
    }

    /// A 2 MiB random file in `A`, copied into `destination` and held on its
    /// `Ack`; returns the copy and its fingerprint.
    fn parked_copy(run: &mut Run) -> Result<(String, PathBuf, u64)> {
        let source = run.a.join("finished synthetic.bin");
        random_file(&source, 2 * 1024 * 1024)?;
        let expected = digest(&source)?;
        run.arm("ack")?;
        let id = run.job(
            "copy",
            json!({"sources": [path_text(&source)], "destination": path_text(&run.dest),
                   "conflict": "overwrite"}),
        )?;
        run.reached()?;
        let target = run.dest.join("finished synthetic.bin");
        Ok((id, target, expected))
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn ack() {
        session("ack", Mount::None, |run, _| {
            let (id, target, expected) = parked_copy(run)?;
            require(target.exists(), "the held copy had not finished")?;
            require(
                !journals(run)?.is_empty(),
                "a child parked on Ack keeps its journal",
            )?;
            require(
                !run.events.iter().any(|e| e["id"] == id.as_str()),
                "the job folded before the gate",
            )?;
            let left = journals(run)?;
            run.record("parked-on-ack", json!({"id": id, "journals": left}))?;
            session_stop(run, Signal::TERM)?;
            wait_until("stop logged", DEFAULT_WAIT, || {
                logged(run, "gui", "app: stop")
            })?;
            std::thread::sleep(SECOND);
            require(
                app_running(run)?,
                "Drake exited before the finished copy was acknowledged",
            )?;
            require(
                !journals(run)?.is_empty(),
                "the journal went before the Ack",
            )?;
            let lifecycle = run.control("lifecycle", Value::Null)?;
            require(
                lifecycle["parked_cores"] == 1,
                format!("core not parked with the pending job: {lifecycle}"),
            )?;
            run.record("holding", json!({"lifecycle": lifecycle}))?;
            run.control("release", Value::Null)?;
            stopped(run, "gui", secs(45))?;
            require(
                journals(run)?.is_empty(),
                "the Ack did not reach the child: journal left",
            )?;
            require(
                digest(&target)? == expected,
                "the finished copy was not kept intact",
            )?;
            restart(run, "gui-next")?;
            wait_until("recovery scan at the next start", secs(20), || {
                logged(run, "gui-next", "recovery: scan folded")
            })?;
            let scan: Vec<String> = log_text(run, "gui-next")?
                .lines()
                .filter(|line| line.contains("recovery: scan folded"))
                .map(str::to_owned)
                .collect();
            require(
                scan.last().is_some_and(|line| line.contains("n=0")),
                format!("the next start found something to recover: {scan:?}"),
            )?;
            require(!popup_open(run)?, "a prompt opened at the next start")?;
            run.record("next-start", json!({"scan": scan.last()}))?;
            close_window(run)
        });
    }

    /// Restarts as `name` and waits for the recovery prompt in the active
    /// window.
    fn recovery_prompt(run: &mut Run, name: &str) -> Result<()> {
        restart(run, name)?;
        wait_until("recovery prompt open", secs(30), || popup_open(run))?;
        focus(run)
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn ack_crash() {
        session("ack-crash", Mount::None, |run, _| {
            let (_, target, expected) = parked_copy(run)?;
            let left = journals(run)?;
            require(
                target.exists() && !left.is_empty(),
                "the copy is not parked on its Ack",
            )?;
            session_stop(run, Signal::KILL)?;
            run.app()?.wait(secs(10))?;
            let raw = fs::read(run.root.join("data/drake/jobs").join(&left[0]))?;
            require(
                raw.ends_with(b"done\0\0"),
                "the journal does not end in done",
            )?;
            recovery_prompt(run, "gui-recovery-esc")?;
            run.screenshot_sized("ack-crash-prompt", 900, 600)?;
            wtype(&["-k", "Escape"])?;
            wait_until("Esc closed the prompt", DEFAULT_WAIT, || {
                Ok(!popup_open(run)?)
            })?;
            std::thread::sleep(SECOND);
            let text = log_text(run, "gui-recovery-esc")?;
            require(
                !text.contains("recovery: rollback submitted"),
                "Esc answered the prompt",
            )?;
            require(journals(run)? == left, "Esc changed the journals")?;
            require(digest(&target)? == expected, "Esc changed the copy")?;
            let now = journals(run)?;
            run.record("esc-deferred", json!({"journals": now}))?;
            close_window(run)?;
            recovery_prompt(run, "gui-recovery")?;
            wtype(&["-k", "Return"])?;
            wait_until("Enter kept the job", secs(20), || {
                logged(run, "gui-recovery", "recovery: done what=\"keep\"")
            })?;
            require(journals(run)?.is_empty(), "Keep left the journal")?;
            require(
                digest(&target)? == expected,
                "Enter reverted the completed copy",
            )?;
            close_window(run)
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn undo() {
        session("undo", Mount::Hangfs, |run, fs| {
            let fs = mounted(fs)?;
            let source = run.a.join("moved-synthetic");
            fs::create_dir(&source)?;
            let mut expected = BTreeMap::new();
            for i in 0..24 {
                let path = source.join(format!("f{i:02}.bin"));
                random_file(&path, 40 * 1024 * 1024)?;
                expected.insert(format!("f{i:02}.bin"), digest(&path)?);
            }
            let target = fs.mount.join("moved-synthetic");
            fs.release();
            let id = run.job(
                "move",
                json!({"sources": [path_text(&source)], "destination": path_text(&fs.mount),
                       "conflict": "overwrite"}),
            )?;
            run.terminal(&id, "ok")?;
            require(!source.exists(), "forward move left its source")?;
            run.arm("compensation")?;
            let id = run.job("undo", Value::Null)?;
            wait_until("undo under way", secs(120), || {
                run.inspect()?;
                require(
                    !run.events.iter().any(|e| e["id"] == id.as_str()),
                    "undo ended before the stop",
                )?;
                let jobs = array(&run.last["jobs"], "jobs")?;
                Ok(jobs
                    .iter()
                    .find(|j| j["id"] == id.as_str())
                    .is_some_and(|job| {
                        let total = job["total_bytes"].as_f64().unwrap_or(0.0);
                        truthy(&job["scan_done"])
                            && truthy(&job["total_bytes"])
                            && job["bytes"].as_f64().unwrap_or(0.0) >= 0.15 * total
                    }))
            })?;
            session_stop(run, Signal::TERM)?;
            wait_until("compensation held after its first unit", secs(30), || {
                Ok(truthy(
                    &run.control("lifecycle", Value::Null)?["gate"]["reached"],
                ))
            })?;
            require(app_running(run)?, "Drake exited during compensation")?;
            require(
                logged(run, "gui", "reversal compensating")?,
                "no compensation log",
            )?;
            let lifecycle = run.control("lifecycle", Value::Null)?;
            run.record("compensating", json!({"lifecycle": lifecycle}))?;
            run.control("release", Value::Null)?;
            let text = stopped(run, "gui", secs(60))?;
            let failed: Vec<&str> = text
                .lines()
                .filter(|line| line.contains(id.as_str()) && line.to_lowercase().contains("fail"))
                .collect();
            require(
                failed.is_empty(),
                format!("the cancelled undo failed instead of compensating: {failed:?}"),
            )?;
            let mut got = BTreeMap::new();
            for entry in fs::read_dir(&target)? {
                let path = entry?.path();
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                got.insert(name.into_owned(), digest(&path)?);
            }
            require(
                got == expected,
                "compensation did not restore the moved files at the target",
            )?;
            require(
                !source.exists() || fs::read_dir(&source)?.next().is_none(),
                "compensation left files at the source",
            )?;
            require(
                journals(run)?.is_empty(),
                "journal left after a complete compensation",
            )
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn queued() {
        session("queued", Mount::None, |run, _| {
            let source = run.a.join("plain.txt");
            let copied = run.dest.join("plain.txt");
            let held = run.control("hold-slots", json!({"hold": true}))?["held"].clone();
            require(held.as_i64().unwrap_or(0) > 0, "no worker slot to hold")?;
            let id = run.job(
                "copy",
                json!({"sources": [path_text(&source)], "destination": path_text(&run.dest),
                       "conflict": "overwrite"}),
            )?;
            sleep_ms(500);
            require(!copied.exists(), "the copy started with every slot held")?;
            run.record("queued", json!({"id": id, "slots_held": held}))?;
            session_stop(run, Signal::TERM)?;
            let text = stopped(run, "gui", secs(15))?;
            require(
                text.contains("queued transfer dequeued before it started"),
                "not dequeued",
            )?;
            require(!copied.exists(), "the queued copy ran")?;
            require(journals(run)?.is_empty(), "journal left behind")
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn prompt() {
        session("prompt", Mount::Hangfs, |run, fs| {
            let fs = mounted(fs)?;
            let source = held_copy_job(run, fs)?;
            let id = run.window_id()?;
            require(
                run.command("close_window", json!({"window_id": id}))?["result"] == "ok",
                "close request",
            )?;
            wait_until("close-with-jobs prompt open", DEFAULT_WAIT, || {
                popup_open(run)
            })?;
            run.record("prompt-open", Value::Null)?;
            session_stop(run, Signal::TERM)?;
            wait_until("stop logged", DEFAULT_WAIT, || {
                logged(run, "gui", "app: stop")
            })?;
            std::thread::sleep(SECOND);
            require(
                app_running(run)?,
                "Drake exited while the cancelled copy was still undoing",
            )?;
            fs.release();
            let text = stopped(run, "gui", secs(45))?;
            let closes: Vec<&str> = text
                .lines()
                .filter(|line| line.contains("close, cancelling jobs"))
                .collect();
            let ends: Vec<&str> = text
                .lines()
                .filter(|line| line.contains("cancelled") && line.contains("job "))
                .collect();
            run.record(
                "cancel-path",
                json!({"closes": closes.len(), "ends": ends.len()}),
            )?;
            require(
                closes.len() == 1,
                format!("expected one close through the cancel path: {closes:?}"),
            )?;
            require(
                ends.len() == 1,
                format!("expected the copy to end cancelled once: {ends:?}"),
            )?;
            require(
                journals(run)?.is_empty(),
                "a recovery journal was left behind",
            )?;
            let name = source.file_name().unwrap_or_default();
            require(
                !fs.backing.join(name).exists(),
                "the cancelled copy was not rolled back",
            )
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn rename() {
        session("rename", Mount::None, |run, _| {
            focus(run)?;
            let target = run.a.join("plain.txt");
            let wanted = path_text(&target);
            wait_until("cursor on plain.txt", secs(10), || {
                if run.inspect()?["keys"]["cursor"] == wanted.as_str() {
                    return Ok(true);
                }
                wtype(&["-k", "Down"])?;
                sleep_ms(100);
                Ok(false)
            })?;
            wtype(&["-k", "F2"])?;
            wait_until("rename field open", DEFAULT_WAIT, || {
                Ok(truthy(&run.inspect()?["keys"]["renaming"]))
            })?;
            wtype(&["-M", "ctrl", "-k", "a", "-m", "ctrl"])?;
            wtype(&["renamed-by-stop.txt"])?;
            sleep_ms(300);
            let renaming = run.inspect()?["keys"]["renaming"].clone();
            run.record("rename-open", json!({"renaming": renaming}))?;
            session_stop(run, Signal::TERM)?;
            stopped(run, "gui", secs(15))?;
            let mut names = Vec::new();
            for entry in fs::read_dir(&run.a)? {
                names.push(entry?.file_name().to_string_lossy().into_owned());
            }
            names.sort();
            run.record("names", json!({"names": names}))?;
            require(target.exists(), "the open rename was committed by the stop")?;
            require(
                !run.a.join("renamed-by-stop.txt").exists(),
                "the open rename was committed by the stop",
            )
        });
    }

    /// Whether a `transfer-job` process of this run (its environment names
    /// `root`) is still alive.
    fn transfer_child_alive(root: &Path) -> Result<bool> {
        let root = path_text(root);
        for entry in fs::read_dir("/proc")? {
            let path = entry?.path();
            let is_pid = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
            if !is_pid {
                continue;
            }
            let Ok(cmdline) = fs::read(path.join("cmdline")) else {
                continue;
            };
            if !cmdline.windows(12).any(|w| w == b"transfer-job") {
                continue;
            }
            let Ok(environ) = fs::read(path.join("environ")) else {
                continue;
            };
            if String::from_utf8_lossy(&environ).contains(&root) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn recovery() {
        session("recovery", Mount::Hangfs, |run, fs| {
            let fs = mounted(fs)?;
            held_copy_job(run, fs)?;
            // Leave a journal as a crash would: SIGKILL Drake and its children,
            // then let the blocked write return so the killed child can die.
            session_stop(run, Signal::KILL)?;
            run.app()?.wait(secs(10))?;
            fs.release();
            let root = run.root.clone();
            wait_until("killed transfer child gone", secs(20), || {
                Ok(!transfer_child_alive(&root)?)
            })?;
            let left = journals(run)?;
            require(!left.is_empty(), "the crash left no journal")?;
            restart(run, "gui-recovery")?;
            wait_until("recovery prompt open", secs(30), || popup_open(run))?;
            run.record("recovery-prompt", json!({"journals": left}))?;
            session_stop(run, Signal::TERM)?;
            stopped(run, "gui-recovery", secs(15))?;
            let now = journals(run)?;
            require(
                now == left,
                format!("the unanswered prompt changed the journals: {now:?}"),
            )
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn idle() {
        session("idle", Mount::None, |run, _| {
            session_stop(run, Signal::TERM)?;
            let started = Instant::now();
            stopped(run, "gui", secs(10))?;
            require(
                started.elapsed() < secs(3),
                "an idle stop took longer than 3 s",
            )
        });
    }

    fn backing_names(fs: &Hangfs) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&fs.backing)? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn paste_crash() {
        session("paste-crash", Mount::HangfsAfterMb("0"), |run, fs| {
            let fs = mounted(fs)?;
            let target = fs.mount.join("pasted.bin");
            fs.arm()?;
            let bytes: Vec<u8> = (0..16).flat_map(|_| 0..=255u8).collect();
            let id = run.job(
                "paste_bytes",
                json!({"path": path_text(&target), "bytes": bytes}),
            )?;
            fs.reached()?;
            run.held_row(&id, false)?;
            let parts: Vec<String> = backing_names(fs)?
                .into_iter()
                .filter(|n| {
                    n.starts_with(".pasted.bin.drake-")
                        && Path::new(n).extension().is_some_and(|e| e == "part")
                })
                .collect();
            let backing = backing_names(fs)?;
            run.record("paste-held", json!({"id": id, "backing": backing}))?;
            require(
                !fs.backing.join("pasted.bin").exists(),
                "the paste writes under the name asked for",
            )?;
            require(!parts.is_empty(), "the paste writes no part file")?;
            session_stop(run, Signal::KILL)?;
            fs.release();
            let code = returncode(run.app()?.wait(secs(20))?);
            let backing = backing_names(fs)?;
            run.record("killed", json!({"code": code, "backing": backing}))?;
            require(code == -Signal::KILL.as_raw(), format!("exit {code}"))?;
            require(
                !fs.backing.join("pasted.bin").exists(),
                "a killed paste left a file under the name asked for",
            )
        });
    }

    /// `folder` as a `file://` URI, percent-encoding all but unreserved bytes
    /// and `/`.
    fn file_uri(folder: &Path) -> String {
        use std::fmt::Write;
        use std::os::unix::ffi::OsStrExt;
        let mut uri = String::from("file://");
        for byte in folder.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~/".contains(byte) {
                uri.push(char::from(*byte));
            } else {
                let _ = write!(uri, "%{byte:02X}");
            }
        }
        uri
    }

    /// `ShowFolders([folder])` on the private session bus.
    fn fm1_show(env: &BTreeMap<OsString, OsString>, folder: &Path) -> Result<Output> {
        output_with_timeout(
            Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.FileManager1",
                ])
                .args(["--object-path", "/org/freedesktop/FileManager1"])
                .args(["--method", "org.freedesktop.FileManager1.ShowFolders"])
                .arg(format!("['{}']", file_uri(folder)))
                .arg("")
                .env_clear()
                .envs(env),
            secs(10),
        )
    }

    /// Sends `command` straight to the socket of window `local_id` of `pid`.
    fn window_cmd(root: &Path, pid: u32, local_id: u32, command: &Value) -> Result<Value> {
        let sockets = window_sockets(root, pid, local_id)?;
        require(
            sockets.len() == 1,
            format!("window {local_id} socket: {sockets:?}"),
        )?;
        exchange(&sockets[0], command)
    }

    /// `<root>/runtime/drake/window-<pid>-*-<local_id>.sock`.
    fn window_sockets(root: &Path, pid: u32, local_id: u32) -> Result<Vec<PathBuf>> {
        let (prefix, suffix) = (format!("window-{pid}-"), format!("-{local_id}.sock"));
        let mut found = Vec::new();
        match fs::read_dir(root.join("runtime/drake")) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    if name.starts_with(&prefix) && name.ends_with(&suffix) {
                        found.push(path.clone());
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(found)
    }

    /// A private session bus, `draked`, then `drake --debug --file-manager1`
    /// as the app under test. Returns the bus's stdout, held open for the
    /// bus's lifetime.
    fn start_file_manager(run: &mut Run) -> Result<std::process::ChildStdout> {
        let mut bus = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .env_clear()
            .envs(&run.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = bus.stdout.take();
        run.adopt(bus, "dbus");
        let stdout = stdout.ok_or_else(|| Error::Assertion("dbus-daemon has no stdout".into()))?;
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let read = reader.read_line(&mut line);
            let _ = sender.send(read.map(|_| (line, reader.into_inner())));
        });
        let (address, stdout) = receiver
            .recv_timeout(secs(10))
            .map_err(|_| Error::Timeout("private session bus address".into()))??;
        let address = address.trim().to_owned();
        require(!address.is_empty(), "private session bus did not start")?;
        run.set_env("DBUS_SESSION_BUS_ADDRESS", Some(address.as_ref()));
        // Done effects log their id and label only at trace; an unowned
        // completion is then traceable to its source.
        run.set_env(
            "DRAKE_LOG",
            Some("debug,drake::core::scheduler=trace".as_ref()),
        );
        run.start_daemon()?;
        let binary = run.binary.clone();
        let index = run.spawn(
            [
                binary.as_os_str(),
                "--debug".as_ref(),
                "--file-manager1".as_ref(),
            ],
            "gui",
        )?;
        run.app = Some(index);
        Ok(stdout)
    }

    /// A `--file-manager1` process: window 1 holds a copy in a blocked write;
    /// the hangfs daemon is stopped, so a `ShowFolders` into its mount
    /// suspends in the folder probe; the signal arrives; the daemon continues,
    /// the probe resolves, and the window it would open is refused. A second
    /// `ShowFolders` after the signal opens none either.
    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn fm1() {
        if let Err(error) = run_fm1() {
            panic!("fm1: {error}");
        }
    }

    fn run_fm1() -> Result<()> {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root("drake-stop-fm1-")?;
        let mut run = Run::new(&root, &binaries)?;
        let mut fs: Option<Hangfs> = None;
        let mut bus_output = None;
        let outcome = (|| {
            bus_output = Some(start_file_manager(&mut run)?);
            let fsroot = root.join("fuse");
            fs::create_dir(&fsroot)?;
            let fs = fs.insert(mount_hangfs(&fsroot, &binaries, Some("1"))?);
            fm1_scenario(&mut run, fs)
        })();
        if let Err(error) = &outcome {
            let _ = run.record("FAIL", json!({"error": error.to_string()}));
        }
        if let Some(fs) = &fs {
            fs.release();
        }
        // No window socket is bound to close; ending the processes ends every
        // window and the bus.
        for process in run.processes.iter_mut().rev() {
            process.terminate();
        }
        drop(bus_output);
        let unmounted = fs.as_mut().map_or(Ok(()), Hangfs::stop);
        finish_evidence(&root, outcome.and(unmounted))
    }

    fn fm1_scenario(run: &mut Run, fs: &mut Hangfs) -> Result<()> {
        let log = run.root.join("home/.local/state/drake/drake.log");
        let log_text = || -> Result<String> {
            match fs::read(&log) {
                Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
                Err(e) => Err(e.into()),
            }
        };
        let opened = || -> Result<usize> { Ok(log_text()?.matches("file-manager1: open").count()) };
        fs::create_dir(fs.backing.join("probe-target"))?;
        let d1 = run.root.join("j1");
        fs::create_dir(&d1)?;
        wait_until(
            "FileManager1 service on the private bus",
            DEFAULT_WAIT,
            || Ok(fm1_show(&run.env, &d1)?.status.success()),
        )?;
        let pid = run.app_pid()?;
        wait_until("first window mapped", DEFAULT_WAIT, || {
            Ok(windows_of(pid)?.len() == 1)
        })?;
        let root = run.root.clone();
        wait_until("window socket", DEFAULT_WAIT, || {
            Ok(!window_sockets(&root, pid, 1)?.is_empty())
        })?;
        let source = d1.join("big.bin");
        fs::write(&source, vec![0u8; 4 * 1024 * 1024])?;
        fs.arm()?;
        let started = window_cmd(
            &root,
            pid,
            1,
            &json!({"op": "copy", "sources": [path_text(&source)],
                    "destination": path_text(&fs.mount)}),
        )?;
        require(
            started["result"] == "job_started",
            format!("job did not start: {started}"),
        )?;
        fs.reached()?;
        require(opened()? == 1, "the first window was not logged as opened")?;
        let hangfs_pid = fs.process.id();
        kill(hangfs_pid, Signal::STOP)?;
        let suspended = (|| {
            let reply = fm1_show(&run.env, &fs.mount.join("probe-target"))?;
            run.record(
                "show-before",
                json!({"returncode": reply.status.code(),
                       "stderr": String::from_utf8_lossy(&reply.stderr).trim()}),
            )?;
            wait_until("ShowFolders reached Drake", DEFAULT_WAIT, || {
                Ok(log_text()?.contains("probe-target"))
            })?;
            sleep_ms(500);
            require(opened()? == 1, "the probe did not suspend")?;
            session_stop(run, Signal::TERM)?;
            wait_until("stop logged", DEFAULT_WAIT, || {
                Ok(log_text()?.contains("app: stop"))
            })
        })();
        let continued = kill(hangfs_pid, Signal::CONT);
        suspended?;
        continued?;
        wait_until("suspended reveal refused", secs(30), || {
            Ok(log_text()?.contains("app: stopping; window not opened"))
        })?;
        let after = fm1_show(&run.env, &d1)?;
        run.record(
            "show-after",
            json!({"returncode": after.status.code(),
                   "stderr": String::from_utf8_lossy(&after.stderr).trim()}),
        )?;
        std::thread::sleep(SECOND);
        require(
            app_running(run)?,
            "Drake exited while the cancelled copy was still undoing",
        )?;
        let windows = windows_of(pid)?;
        require(
            windows.is_empty(),
            format!("a window is open during the stop: {windows:?}"),
        )?;
        fs.release();
        let code = returncode(run.app()?.wait(secs(45))?);
        run.record("exited", json!({"code": code}))?;
        require(code == 0, format!("exit code {code}"))?;
        require(
            log_text()?.contains("app: stopped; quitting"),
            "did not quit through the stop path",
        )?;
        let opened = opened()?;
        require(
            opened == 3,
            format!(
                "expected both requests through the probe: {}",
                opened.saturating_sub(1)
            ),
        )?;
        require(
            log_text()?
                .matches("app: stopping; window not opened")
                .count()
                == 2,
            "not both windows refused",
        )?;
        require(
            !fs.backing.join("big.bin").exists(),
            "the cancelled copy was not rolled back",
        )?;
        run.record("PASS", Value::Null)
    }
}
