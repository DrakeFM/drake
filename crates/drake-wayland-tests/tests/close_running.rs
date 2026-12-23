//! Real-Wayland checks of closing the last window while operations run. With
//! `draked` running, the close hands the running jobs over to it without a
//! prompt; without it, the close asks and "Close & cancel" cancels. One test
//! each:
//!
//! - `copy_handed_over`: a copy held in a blocked FUSE write (private hangfs).
//!   The close returns at once, Drake exits within seconds, `draked` lists
//!   the copy running; released, it completes under `draked`, its journal is
//!   retired and the next start finds nothing to recover.
//! - `trash_handed_over`: a trash batch of six files held after its second
//!   file. Handed over; released, `draked` trashes the other four.
//! - `undo_handed_over`: the undo of a move out of a hangfs mount, held in
//!   its blocked write back into it. Handed over; released, `draked` finishes
//!   the undo, acknowledges it and its journal is retired.
//! - `two_jobs_handed_over`: the held copy and the held trash at one close.
//! - `daemon_stop_rolls_back`: a handed-over held copy, then SIGTERM to
//!   `draked`: it cancels the copy, which rolls back once released; `draked`
//!   exits 0 and no journal is left.
//! - `daemon_stop_kills_stuck`: the same, never released: `draked` kills the
//!   helper at the job's grace and exits 0; released afterwards, the journal
//!   stays and the next start offers it.
//! - `daemon_killed`: SIGKILL to `draked` holding the copy; released, the
//!   helper sees its input end and rolls back by itself.
//! - `abi_mismatch`: `draked` links another helper ABI (simulated by
//!   `DRAKE_TEST_HELPER_ABI`): the close asks, as without `draked`, and the
//!   `close_window` routed through `draked` answers that the window stays open.
//! - `window_killed_after_send`: Drake held right after the point of no
//!   return (gate `handover`) and killed there with `SIGKILL`; `draked` completes the copy.
//! - `no_daemon`: `draked` gone before the close (the window socket needs it
//!   at startup): the close asks; "Close & cancel" rolls back.
//!
//! Private XDG directories, a private session bus and synthetic data only.
//! Run them with `cargo xtask test-wayland close_running`; evidence (records,
//! logs) is kept at the printed path.

mod close_running {
    use std::ffi::OsStr;
    use std::fs::{self, File};
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use harness::{
        array, binaries, daemon_exchange, evidence_root, finish_evidence, json, kill, require,
        require_wayland, text, truthy, wait, wait_until, Binaries, Error, Hangfs, Result, Run,
        DEFAULT_WAIT,
    };
    use rustix::process::Signal;
    use serde_json::Value;

    const CONFIG: &str = "[timeouts]\nmutate_ms = 120000\n[jobs]\nshutdown_grace_secs = 4\n";
    const COPY_BYTES: u64 = 16 * 1024 * 1024;

    struct Session {
        run: Run,
        binaries: Binaries,
        daemon: Option<usize>,
        fs: Option<Hangfs>,
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn path_text(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    fn bus_address(log: &Path) -> Result<String> {
        let address = wait("private session bus address", DEFAULT_WAIT, || {
            let output = fs::read_to_string(log).unwrap_or_default();
            Ok(output
                .split_once('\n')
                .map(|(line, _)| line.trim().to_owned()))
        })?;
        require(!address.is_empty(), "private session bus did not start")?;
        Ok(address)
    }

    fn session(
        name: &str,
        daemon: bool,
        env: &[(&str, &str)],
        body: impl FnOnce(&mut Session) -> Result<()>,
    ) {
        if let Err(e) = run_session(name, daemon, env, body) {
            panic!("{name}: {e}");
        }
    }

    fn run_session(
        name: &str,
        daemon: bool,
        env: &[(&str, &str)],
        body: impl FnOnce(&mut Session) -> Result<()>,
    ) -> Result<()> {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root(&format!("dcr-{name}-"))?;
        let mut s = Session {
            run: Run::new(&root, &binaries)?,
            binaries,
            daemon: None,
            fs: None,
        };
        let outcome = (|| -> Result<()> {
            let cfg = root.join("config/drake");
            fs::create_dir_all(&cfg)?;
            fs::write(cfg.join("drake.toml"), CONFIG)?;
            // Notifications of failed jobs go to a private bus, never the desktop's.
            s.run.spawn(
                [
                    "dbus-daemon",
                    "--session",
                    "--nofork",
                    "--nopidfile",
                    "--print-address=1",
                ],
                "dbus",
            )?;
            let address = bus_address(&root.join("dbus.log"))?;
            s.run
                .set_env("DBUS_SESSION_BUS_ADDRESS", Some(OsStr::new(&address)));
            for (key, value) in env {
                s.run.set_env(key, Some(OsStr::new(value)));
            }
            if daemon {
                s.run.start_daemon()?;
                s.daemon = Some(s.run.processes.len() - 1);
            }
            s.run.start_gui("gui")?;
            wait_until("first mapped file view", DEFAULT_WAIT, || {
                Ok(truthy(&s.run.inspect()?["mapped"]) && truthy(&s.run.last["paths"]))
            })?;
            body(&mut s)
        })();
        if let Err(e) = &outcome {
            let _ = s.run.record("FAIL", json!({"error": e.to_string()}));
        }
        if let Some(fs) = &s.fs {
            fs.release();
        }
        s.run.stop();
        let unmounted = s.fs.as_mut().map_or(Ok(()), Hangfs::stop);
        finish_evidence(&root, outcome.and(unmounted))
    }

    /// A process log without its colour escapes.
    fn log_text(run: &Run, name: &str) -> String {
        let raw = fs::read_to_string(run.root.join(format!("{name}.log"))).unwrap_or_default();
        let mut out = String::with_capacity(raw.len());
        let mut chars = raw.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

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

    /// A copy of a synthetic file into a fresh hangfs mount, held in a really
    /// blocked write. Returns the job id and the copy's backing path.
    fn held_copy(s: &mut Session) -> Result<(String, PathBuf)> {
        let fsroot = s.run.root.join("fuse");
        fs::create_dir(&fsroot)?;
        let mut hangfs = Hangfs::with_threshold(&fsroot, &s.binaries, Some("1"))?;
        let source = s.run.a.join("large synthetic.bin");
        File::create(&source)?.set_len(COPY_BYTES)?;
        hangfs.arm()?;
        let id = s.run.job(
            "copy",
            json!({"sources": [path_text(&source)], "destination": path_text(&hangfs.mount),
                   "conflict": "overwrite"}),
        )?;
        hangfs.reached()?;
        s.run.held_row(&id, false)?;
        let target = hangfs.backing.join("large synthetic.bin");
        s.fs = Some(hangfs);
        Ok((id, target))
    }

    fn release_copy(s: &Session) {
        if let Some(fs) = &s.fs {
            fs.release();
        }
    }

    /// A trash batch of six files held after the second one is trashed.
    /// Returns the job id, the folder and the release file.
    fn held_trash(s: &mut Session) -> Result<(String, PathBuf, PathBuf)> {
        let dir = s.run.root.join("T");
        fs::create_dir(&dir)?;
        let mut paths = Vec::new();
        for i in 0..6 {
            let p = dir.join(format!("f{i}.txt"));
            fs::write(&p, format!("{i}\n"))?;
            paths.push(path_text(&p));
        }
        let release = s.run.root.join("trash-release");
        s.run.control(
            "trash-hold",
            json!({"hold": format!("after-done:1@{}", release.display())}),
        )?;
        let r = s.run.command("trash", json!({"paths": paths}))?;
        require(r["result"] == "job_started", &r)?;
        let id = text(&r["id"], "job id")?.to_owned();
        let f1 = dir.join("f1.txt");
        wait_until("two files trashed", DEFAULT_WAIT, || Ok(!f1.exists()))?;
        Ok((id, dir, release))
    }

    fn left_in(dir: &Path) -> Result<Vec<String>> {
        let mut left: Vec<String> = fs::read_dir(dir)?
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        Ok(left)
    }

    /// Closes the window through its socket; returns how long Drake took to
    /// exit after the close returned.
    fn close_window(s: &mut Session) -> Result<Duration> {
        let id = s.run.window_id()?;
        let reply = s.run.command("close_window", json!({"window_id": id}))?;
        s.run.record("close-reply", reply.clone())?;
        require(reply["result"] == "ok", format!("close reply: {reply}"))?;
        let t0 = Instant::now();
        let status = s.run.app()?.wait(secs(30))?;
        let took = t0.elapsed();
        s.run.record(
            "app-exit",
            json!({"status": format!("{status:?}"), "after_s": took.as_secs_f64()}),
        )?;
        require(status.success(), format!("drake exited with {status:?}"))?;
        Ok(took)
    }

    fn held_jobs(s: &Session) -> Result<Vec<Value>> {
        let reply = daemon_exchange(
            &s.run.daemon_socket(),
            &s.run.binary,
            json!({"cmd": "ListHeldJobs"}),
        )?;
        require(reply["kind"] == "held_jobs", &reply)?;
        Ok(array(&reply["jobs"], "jobs")?.clone())
    }

    fn held(s: &Session, id: &str) -> Result<Value> {
        held_jobs(s)?
            .into_iter()
            .find(|j| j["id"] == id)
            .ok_or_else(|| Error::Assertion(format!("draked does not list job {id}")))
    }

    fn until_held_ended(s: &mut Session, id: &str) -> Result<Value> {
        let job = wait(&format!("held job {id} ended"), secs(45), || {
            let job = held(s, id)?;
            Ok((job["state"] == "ended").then_some(job))
        })?;
        s.run.record("held-ended", job.clone())?;
        Ok(job)
    }

    fn daemon(s: &mut Session) -> Result<&mut harness::Process> {
        let index = s
            .daemon
            .ok_or_else(|| Error::Assertion("no draked in this session".into()))?;
        s.run
            .processes
            .get_mut(index)
            .ok_or_else(|| Error::Assertion("draked index outside the processes".into()))
    }

    /// The window closed without a prompt, Drake exited within seconds, and
    /// draked lists `id` running.
    fn handed_over(s: &mut Session, id: &str) -> Result<()> {
        let took = close_window(s)?;
        require(
            took < secs(6),
            format!("drake took {took:?} to exit after a hand-over"),
        )?;
        let log = log_text(&s.run, "gui");
        require(
            log.contains("decision=\"hand-over\""),
            "the close plan did not hand over",
        )?;
        require(
            log.contains("point of no return"),
            "no point of no return was logged",
        )?;
        let job = held(s, id)?;
        s.run.record("held-after-close", job.clone())?;
        require(job["state"] == "running", &job)
    }

    /// Starts `draked` again when it is gone: a window binds its socket
    /// only with `draked` running.
    fn daemon_for_next_start(s: &mut Session) -> Result<()> {
        if daemon(s)?.poll()?.is_some() {
            s.run.start_daemon()?;
            s.daemon = Some(s.run.processes.len() - 1);
        }
        Ok(())
    }

    /// A fresh start finds nothing to recover and opens no prompt.
    fn next_start_clean(s: &mut Session) -> Result<()> {
        daemon_for_next_start(s)?;
        let _ = fs::remove_file(&s.run.validation);
        s.run.start_gui("gui-next")?;
        wait_until("restarted window mapped", DEFAULT_WAIT, || {
            Ok(truthy(&s.run.inspect()?["mapped"]))
        })?;
        wait_until("recovery scan at the next start", secs(20), || {
            Ok(log_text(&s.run, "gui-next").contains("recovery: scan folded"))
        })?;
        let log = log_text(&s.run, "gui-next");
        let scan = log
            .lines()
            .rfind(|l| l.contains("recovery: scan folded"))
            .unwrap_or_default();
        require(scan.contains("n=0"), format!("found something: {scan}"))?;
        std::thread::sleep(secs(1));
        require(
            !truthy(&s.run.inspect()?["keys"]["popup_open"]),
            "a prompt opened at the next start",
        )
    }

    /// A fresh start offers the left-behind journal.
    fn next_start_offers(s: &mut Session) -> Result<()> {
        daemon_for_next_start(s)?;
        let _ = fs::remove_file(&s.run.validation);
        s.run.start_gui("gui-next")?;
        wait_until("recovery prompt at the next start", secs(30), || {
            Ok(truthy(&s.run.inspect()?["keys"]["popup_open"]))
        })?;
        s.run.record("next-start-offers", Value::Null)
    }

    fn copy_completed(s: &mut Session, id: &str, target: &Path) -> Result<()> {
        release_copy(s);
        let job = until_held_ended(s, id)?;
        require(
            job["failed"] == false && text(&job["outcome"], "outcome")?.starts_with("done"),
            &job,
        )?;
        require(
            fs::metadata(target)?.len() == COPY_BYTES,
            "the copy is not complete",
        )?;
        wait_until("journal retired after the Ack", secs(10), || {
            Ok(journals(&s.run)?.is_empty())
        })?;
        require(
            log_text(&s.run, "daemon").contains("ack sent"),
            "draked sent no Ack",
        )
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn copy_handed_over() {
        session("copy", true, &[], |s| {
            let (id, target) = held_copy(s)?;
            handed_over(s, &id)?;
            copy_completed(s, &id, &target)?;
            next_start_clean(s)
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn trash_handed_over() {
        session("trash", true, &[], |s| {
            let (id, dir, release) = held_trash(s)?;
            handed_over(s, &id)?;
            require(left_in(&dir)?.len() == 4, "files moved before the release")?;
            fs::write(&release, "")?;
            let job = until_held_ended(s, &id)?;
            require(
                job["failed"] == false
                    && text(&job["outcome"], "outcome")? == "done: 6 item(s) trashed",
                &job,
            )?;
            require(left_in(&dir)?.is_empty(), "files left after the batch")?;
            next_start_clean(s)
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn undo_handed_over() {
        session("undo", true, &[], |s| {
            let fsroot = s.run.root.join("fuse");
            fs::create_dir(&fsroot)?;
            let mut hangfs = Hangfs::with_threshold(&fsroot, &s.binaries, Some("1"))?;
            hangfs.release();
            let original = hangfs.backing.join("moved synthetic.bin");
            File::create(&original)?.set_len(COPY_BYTES)?;
            let id = s.run.job(
                "move",
                json!({"sources": [path_text(&hangfs.mount.join("moved synthetic.bin"))],
                       "destination": path_text(&s.run.a), "conflict": "overwrite"}),
            )?;
            s.run.terminal(&id, "ok")?;
            require(!original.exists(), "the forward move left its source")?;
            hangfs.arm()?;
            let undo = s.run.window_job("undo", Value::Null)?;
            hangfs.reached()?;
            s.run.held_row(&undo, true)?;
            s.fs = Some(hangfs);
            handed_over(s, &undo)?;
            require(held(s, &undo)?["kind"] == "reversal", "not a reversal")?;
            release_copy(s);
            let job = until_held_ended(s, &undo)?;
            require(
                job["failed"] == false && text(&job["outcome"], "outcome")?.starts_with("done"),
                &job,
            )?;
            require(
                fs::metadata(&original)?.len() == COPY_BYTES,
                "the undo did not move the file back",
            )?;
            require(
                !s.run.a.join("moved synthetic.bin").exists(),
                "the undo left the moved file",
            )?;
            wait_until("reversal journal retired after the Ack", secs(10), || {
                Ok(journals(&s.run)?.is_empty())
            })?;
            next_start_clean(s)
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn two_jobs_handed_over() {
        session("two", true, &[], |s| {
            let (copy, target) = held_copy(s)?;
            let (trash, dir, release) = held_trash(s)?;
            let took = close_window(s)?;
            require(took < secs(6), format!("drake took {took:?}"))?;
            let jobs = held_jobs(s)?;
            s.run.record("held-after-close", json!({"jobs": jobs}))?;
            for id in [&copy, &trash] {
                require(
                    held(s, id)?["state"] == "running",
                    format!("{id} not running"),
                )?;
            }
            fs::write(&release, "")?;
            copy_completed(s, &copy, &target)?;
            let job = until_held_ended(s, &trash)?;
            require(job["failed"] == false, &job)?;
            require(left_in(&dir)?.is_empty(), "files left after the batch")?;
            next_start_clean(s)
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn daemon_stop_rolls_back() {
        session("daemon-stop", true, &[], |s| {
            let (id, target) = held_copy(s)?;
            handed_over(s, &id)?;
            daemon(s)?.signal(Signal::TERM)?;
            wait_until("draked cancels the held copy", DEFAULT_WAIT, || {
                Ok(log_text(&s.run, "daemon").contains("cause=\"SIGTERM\""))
            })?;
            std::thread::sleep(secs(1));
            release_copy(s);
            let status = daemon(s)?.wait(secs(20))?;
            s.run
                .record("daemon-exit", json!({"status": format!("{status:?}")}))?;
            require(status.success(), format!("draked exited with {status:?}"))?;
            let log = log_text(&s.run, "daemon");
            require(
                log.contains("cancelled; rolled back"),
                "the copy did not roll back under draked",
            )?;
            require(!target.exists(), "the rolled-back copy is still there")?;
            wait_until("journal retired after the rollback", secs(10), || {
                Ok(journals(&s.run)?.is_empty())
            })
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn daemon_stop_kills_stuck() {
        session("daemon-stuck", true, &[], |s| {
            let (id, _) = held_copy(s)?;
            handed_over(s, &id)?;
            let t0 = Instant::now();
            daemon(s)?.signal(Signal::TERM)?;
            let status = daemon(s)?.wait(secs(20))?;
            let took = t0.elapsed();
            s.run.record(
                "daemon-exit",
                json!({"status": format!("{status:?}"), "after_s": took.as_secs_f64()}),
            )?;
            require(status.success(), format!("draked exited with {status:?}"))?;
            require(
                took >= secs(4) && took < secs(10),
                format!("draked stopped after {took:?}, its grace is 4 s"),
            )?;
            let log = log_text(&s.run, "daemon");
            require(
                log.contains("stop deadline passed; killing the helper"),
                "draked did not kill the stuck helper",
            )?;
            release_copy(s);
            std::thread::sleep(secs(2));
            require(
                !journals(&s.run)?.is_empty(),
                "the killed copy left no journal",
            )?;
            next_start_offers(s)
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn daemon_killed() {
        session("daemon-killed", true, &[], |s| {
            let (id, target) = held_copy(s)?;
            handed_over(s, &id)?;
            let pid = daemon(s)?.pid();
            kill(pid, Signal::KILL)?;
            daemon(s)?.wait(secs(10))?;
            release_copy(s);
            wait_until("the helper rolled back by itself", secs(30), || {
                Ok(journals(&s.run)?.is_empty() && !target.exists())
            })?;
            next_start_clean(s)
        });
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn abi_mismatch() {
        session(
            "abi",
            true,
            &[("DRAKE_TEST_HELPER_ABI", "another-build")],
            |s| {
                let (_, target) = held_copy(s)?;
                close_and_cancel(s, true)?;
                let log = log_text(&s.run, "gui");
                require(
                    log.contains("reason=\"draked links another helper ABI\""),
                    "the close plan did not name the ABI",
                )?;
                require(held_jobs(s)?.is_empty(), "draked holds a job")?;
                require(!target.exists(), "the cancelled copy is still there")
            },
        );
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn window_killed_after_send() {
        let release = std::env::temp_dir().join(format!("dcr-handover-{}", std::process::id()));
        let _ = fs::remove_file(&release);
        let release_text = path_text(&release);
        session(
            "window-killed",
            true,
            &[("DRAKE_TEST_HANDOVER_HOLD", &release_text)],
            |s| {
                let (id, target) = held_copy(s)?;
                let window = s.run.window_id()?;
                s.run
                    .command("close_window", json!({"window_id": window}))?;
                wait_until("held after the point of no return", secs(10), || {
                    Ok(log_text(&s.run, "gui").contains("test gate handover: held after the send"))
                })?;
                let pid = s.run.app_pid()?;
                kill(pid, Signal::KILL)?;
                s.run.app()?.wait(secs(10))?;
                require(held(s, &id)?["state"] == "running", "draked lost the job")?;
                copy_completed(s, &id, &target)
            },
        );
        let _ = fs::remove_file(&release);
    }

    /// The close asks, and its reply says so; "Close & cancel jobs" cancels
    /// and Drake exits. `routed`: the close goes through `draked`.
    fn close_and_cancel(s: &mut Session, routed: bool) -> Result<()> {
        let result = if routed {
            let reply = daemon_exchange(
                &s.run.daemon_socket(),
                &s.run.binary,
                json!({"cmd": "ListWindows"}),
            )?;
            let windows = array(&reply["windows"], "windows")?;
            require(windows.len() == 1, &reply)?;
            let public = windows[0]["id"].clone();
            let reply = daemon_exchange(
                &s.run.daemon_socket(),
                &s.run.binary,
                json!({"cmd": "Cmd", "command": {"op": "close_window", "window_id": public}}),
            )?;
            require(reply["kind"] == "cmd", &reply)?;
            reply["result"].clone()
        } else {
            let window = s.run.window_id()?;
            s.run
                .command("close_window", json!({"window_id": window}))?
        };
        s.run.record("close-reply", result.clone())?;
        require(
            result["result"] == "error"
                && text(&result["message"], "message")?.contains("asks whether to cancel"),
            format!("the close reply hides the open prompt: {result}"),
        )?;
        wait_until("Close & cancel clicked", secs(10), || {
            match s
                .run
                .control("click-label", json!({"label": "Close & cancel jobs"}))
            {
                Ok(_) => Ok(true),
                Err(Error::Assertion(_)) => Ok(false),
                Err(e) => Err(e),
            }
        })?;
        std::thread::sleep(secs(1));
        release_copy(s);
        let status = s.run.app()?.wait(secs(30))?;
        s.run
            .record("app-exit", json!({"status": format!("{status:?}")}))?;
        require(status.success(), format!("drake exited with {status:?}"))?;
        wait_until("journal retired after the rollback", secs(10), || {
            Ok(journals(&s.run)?.is_empty())
        })
    }

    #[test]
    #[ignore = "needs the private compositor of cargo xtask test-wayland"]
    fn no_daemon() {
        session("no-daemon", true, &[], |s| {
            let (_, target) = held_copy(s)?;
            let pid = daemon(s)?.pid();
            kill(pid, Signal::KILL)?;
            daemon(s)?.wait(secs(10))?;
            close_and_cancel(s, false)?;
            let log = log_text(&s.run, "gui");
            require(
                log.contains("reason=\"draked is not running\""),
                "the close plan did not name the missing draked",
            )?;
            require(!target.exists(), "the cancelled copy is still there")
        });
    }
}
