// Included into `review_followup`'s `transfer_child` module; uses its real
// binary, request constructors, fixtures and `child_env`.
#[cfg(feature = "test-hooks")]
mod crash {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader, Read},
        os::unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::ExitStatusExt,
        },
        path::{Path, PathBuf},
        process::{Child, Command, ExitStatus, Stdio},
        time::{Duration, Instant},
    };
    const DEADLINE: Duration = Duration::from_secs(30);

    struct Gate {
        listener: UnixListener,
        socket: PathBuf,
        name: &'static str,
        operand: Option<PathBuf>,
        occurrence: usize,
        id: uuid::Uuid,
    }
    impl Gate {
        fn new(
            name: &'static str,
            operand: Option<PathBuf>,
            occurrence: usize,
            id: uuid::Uuid,
        ) -> Self {
            // Linux sockaddr_un has a short path limit; repository paths may be long.
            let socket = PathBuf::from(format!("/tmp/drake-crash-{}.sock", uuid::Uuid::new_v4()));
            let listener = UnixListener::bind(&socket).unwrap();
            listener.set_nonblocking(true).unwrap();
            Self {
                listener,
                socket,
                name,
                operand,
                occurrence,
                id,
            }
        }
        fn env(&self, f: &Fixture) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
            let mut env = child_env(f);
            for directory in ["config", "cache", "home", "tmp"] {
                fs::create_dir_all(f.path(directory)).unwrap();
            }
            env.extend([
                (
                    "DRAKE_TEST_SOCKET".into(),
                    self.socket.clone().into_os_string(),
                ),
                ("DRAKE_TEST_CHECKPOINT".into(), self.name.into()),
                ("DRAKE_TEST_JOB_ID".into(), self.id.to_string().into()),
                (
                    "DRAKE_TEST_OCCURRENCE".into(),
                    self.occurrence.to_string().into(),
                ),
                (
                    "DRAKE_TEST_STDERR".into(),
                    f.path("transfer.stderr").into_os_string(),
                ),
                ("HOME".into(), f.path("home").into_os_string()),
                ("XDG_CONFIG_HOME".into(), f.path("config").into_os_string()),
                ("XDG_CACHE_HOME".into(), f.path("cache").into_os_string()),
                ("TMPDIR".into(), f.path("tmp").into_os_string()),
            ]);
            if let Some(path) = &self.operand {
                env.push(("DRAKE_TEST_OPERAND".into(), path.clone().into_os_string()));
            }
            env
        }
        fn reached(&self, pid: u32) -> UnixStream {
            self.reached_job(pid, self.id)
        }
        fn reached_job(&self, pid: u32, job: uuid::Uuid) -> UnixStream {
            let end = Instant::now() + DEADLINE;
            loop {
                match self.listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_read_timeout(Some(DEADLINE)).unwrap();
                        let mut line = String::new();
                        BufReader::new(&stream)
                            .take(8192)
                            .read_line(&mut line)
                            .unwrap();
                        let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(event["checkpoint"], self.name);
                        assert_eq!(event["pid"], pid);
                        assert_eq!(event["job"], job.to_string());
                        assert_eq!(event["occurrence"], self.occurrence);
                        if let Some(path) = &self.operand {
                            assert_eq!(
                                event["operand"],
                                serde_json::json!(path.as_os_str().as_bytes())
                            );
                        }
                        return stream;
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < end =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    other => panic!("checkpoint {} not reached: {other:?}", self.name),
                }
            }
        }
    }
    impl Drop for Gate {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.socket);
        }
    }

    /// Wait for a `crash_test::signal` notification on `gate`'s socket.
    fn notify_event(gate: &Gate, name: &str, pid: u32) {
        let end = Instant::now() + DEADLINE;
        loop {
            match gate.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_read_timeout(Some(DEADLINE)).unwrap();
                    let mut line = String::new();
                    BufReader::new(stream).read_line(&mut line).unwrap();
                    let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(event["event"], name);
                    assert_eq!(event["pid"], pid);
                    return;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => panic!("notification {name}: {other:?}"),
            }
        }
    }

    fn kill(pid: u32) {
        let pid = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
    }

    struct Transfer {
        pid: u32,
        task: Option<tokio::task::JoinHandle<(TransferResult, client::TransferChild)>>,
        reaped: Option<tokio::sync::oneshot::Receiver<ExitStatus>>,
        _cancel: tokio::sync::mpsc::UnboundedSender<()>,
        killed: bool,
    }
    impl Transfer {
        fn start(f: &Fixture, gate: &Gate, req: TransferRequest, simulated: bool) -> Self {
            let (cancel, receiver) = tokio::sync::mpsc::unbounded_channel();
            let (sender, spawned) = tokio::sync::oneshot::channel();
            let (reap_sender, reaped) = tokio::sync::oneshot::channel();
            let mut env = gate.env(f);
            if simulated {
                env.push(("DRAKE_TEST_FORCE_COPY_DELETE".into(), "1".into()));
            }
            let task = drake::TOKIO.spawn(client::run_with_exe_observed(
                exe(),
                env,
                req,
                Arc::new(Progress::new()),
                receiver,
                client::ChildObservation {
                    spawned: sender,
                    reaped: reap_sender,
                    control: client::TestControl::default(),
                },
            ));
            let (pid, _pidfd) = drake::TOKIO
                .block_on(async { tokio::time::timeout(DEADLINE, spawned).await })
                .unwrap()
                .unwrap();
            Self {
                pid,
                task: Some(task),
                reaped: Some(reaped),
                _cancel: cancel,
                killed: false,
            }
        }
        fn kill_and_reap(&mut self) -> TransferResult {
            assert!(
                matches!(
                    self.reaped.as_mut().unwrap().try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                ),
                "owned child exited before kill"
            );
            kill(self.pid);
            self.killed = true;
            let (result, ack) = drake::TOKIO
                .block_on(async { tokio::time::timeout(DEADLINE, self.task.take().unwrap()).await })
                .unwrap()
                .unwrap();
            // Done's detached reap task is released without Ack, preserving WAL.
            drop(ack);
            let status = drake::TOKIO
                .block_on(async {
                    tokio::time::timeout(DEADLINE, self.reaped.take().unwrap()).await
                })
                .unwrap()
                .unwrap();
            assert_eq!(status.signal(), Some(9));
            result
        }
    }
    impl Drop for Transfer {
        fn drop(&mut self) {
            let unreaped = self.reaped.as_mut().is_some_and(|receiver| {
                matches!(
                    receiver.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                )
            });
            if !self.killed && unreaped {
                let _ = rustix::process::Pid::from_raw(i32::try_from(self.pid).unwrap())
                    .map(|pid| rustix::process::kill_process(pid, rustix::process::Signal::KILL));
            }
            if let Some(task) = self.task.take() {
                // Await the existing pump, including its real waitpid. Abort only
                // on a broken harness deadline, never to claim successful recovery.
                drake::TOKIO.block_on(async {
                    let mut task = task;
                    match tokio::time::timeout(DEADLINE, &mut task).await {
                        Ok(Ok((_, ack))) => drop(ack),
                        _ => task.abort(),
                    }
                });
            }
            if let Some(reaped) = self.reaped.take() {
                let _ =
                    drake::TOKIO.block_on(async { tokio::time::timeout(DEADLINE, reaped).await });
            }
        }
    }

    struct Driver {
        child: Child,
        output: PathBuf,
        done: bool,
    }
    impl Driver {
        fn start(f: &Fixture, gate: &Gate, mode: &str, action: &str) -> Self {
            let output = f.path(&format!("driver-{}.stdout", uuid::Uuid::new_v4()));
            let stderr = output.with_extension("stderr");
            let child = Command::new(exe())
                .args([mode, action])
                .arg(&f.0)
                .arg(gate.id.to_string())
                .envs(gate.env(f))
                .env("DRAKE_TEST_FORCE_COPY_DELETE", if action == "replay-copy" { "1" } else { "0" })
                .stdout(Stdio::from(fs::File::create(&output).unwrap()))
                .stderr(Stdio::from(fs::File::create(stderr).unwrap()))
                .spawn()
                .unwrap();
            Self {
                child,
                output,
                done: false,
            }
        }
        fn wait(&mut self) -> ExitStatus {
            let end = Instant::now() + DEADLINE;
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    self.done = true;
                    return status;
                }
                assert!(
                    Instant::now() < end,
                    "driver timeout; logs: {}",
                    self.output.display()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        fn kill_and_reap(&mut self) {
            self.child.kill().unwrap();
            assert_eq!(self.wait().signal(), Some(9));
        }
        fn diagnostics(&self) -> String {
            fs::read_to_string(self.output.with_extension("stderr")).unwrap_or_default()
        }
    }
    impl Drop for Driver {
        fn drop(&mut self) {
            if !self.done {
                let _ = self.child.kill();
                let end = Instant::now() + DEADLINE;
                loop {
                    match self.child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if Instant::now() < end => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        other => {
                            eprintln!(
                                "failed to reap driver: {other:?}; logs at {}",
                                self.output.display()
                            );
                            break;
                        }
                    }
                }
            }
        }
    }
    fn recovery(f: &Fixture, id: uuid::Uuid, action: &str) -> (bool, String) {
        let gate = Gate::new("unused", None, 1, id);
        let mut child = Driver::start(f, &gate, "--test-recovery", action);
        let status = child.wait();
        let output = fs::read_to_string(&child.output).unwrap();
        (
            status.success(),
            if status.success() {
                output.trim().into()
            } else {
                child.diagnostics()
            },
        )
    }
    fn scan(f: &Fixture, id: uuid::Uuid, count: usize) {
        assert_eq!(recovery(f, id, "scan"), (true, count.to_string()));
    }
    fn journal(f: &Fixture, id: uuid::Uuid) -> PathBuf {
        f.path(&format!("xdg-data/drake/jobs/{id}.journal"))
    }
    fn recovered(f: &Fixture, id: uuid::Uuid, action: &str) {
        let (ok, diagnostic) = recovery(f, id, action);
        assert!(ok, "{action}: {diagnostic}");
        assert!(!journal(f, id).exists());
        assert!(!journal(f, id).with_extension("reversal").exists());
        // Reverted/kept forward storage is recovery-only and must retire too.
        assert!(!journal(f, id).with_extension("staging").exists());
        assert_eq!(recovery(f, id, action), (true, "0".into()));
    }
    fn retained(f: &Fixture, id: uuid::Uuid, action: &str) {
        for _ in 0..2 {
            let (ok, message) = recovery(f, id, action);
            assert!(!ok, "{action} must refuse ambiguous state");
            assert!(
                message.contains("retained")
                    || message.contains("manual")
                    || message.contains("changed")
                    || message.contains("occupied")
                    || message.contains("incomplete"),
                "{message}"
            );
            assert!(journal(f, id).exists());
        }
    }
    fn contains_bytes(directory: &Path, expected: &[u8]) -> bool {
        fs::read_dir(directory).unwrap().any(|entry| {
            let entry = entry.unwrap();
            entry.file_type().unwrap().is_file() && fs::read(entry.path()).unwrap() == expected
        })
    }
    fn copy_request(f: &Fixture, id: uuid::Uuid) -> TransferRequest {
        TransferRequest {
            id,
            kind: JobKind::Copy,
            sources: vec![f.path("src/file")],
            dest: f.path("dst"),
            conflict: drake::core::ConflictPolicy::Overwrite,
            cohort: None,
        }
    }
    fn copy_fixture(f: &Fixture) {
        write(&f.path("src/file"), b"NEW");
        fs::create_dir_all(f.path("dst")).unwrap();
    }

    // ── Reversal helper child ────────────────────────────────────────────────
    //
    // Drives the REAL `--reversal-job` child through `reversal_helper::client`
    // (observed, so we learn its PID), blocks it at a journal checkpoint, SIGKILLs
    // it, and asserts the recovery topology a crash leaves. The exactly-once
    // `take_over` of the durable `Outcome` is covered in-process in
    // `drake_fsio::ops::reversal` and through the `--test-recovery takeover`
    // driver below; here we prove the real child leaves the journal in the state
    // recovery then resolves.

    use drake::ops::edit::FileEdit;
    use drake::ops::jobs::Direction;
    use drake::ops::reversal_helper::client::{
        run_with_exe_observed, ReversalChild, ReversalRequest, ReversalResult,
    };

    fn mkdir_undo_request(f: &Fixture, id: uuid::Uuid) -> ReversalRequest {
        ReversalRequest {
            id,
            direction: Direction::Undo,
            edit: FileEdit::MkDir {
                path: f.path("made"),
                created: std::cell::Cell::new(true),
            },
            retry: None,
            cohort: 0,
        }
    }

    struct Reversal {
        pid: u32,
        task: Option<tokio::task::JoinHandle<(ReversalResult, ReversalChild)>>,
        cancel: tokio::sync::mpsc::UnboundedSender<()>,
        progress: Arc<Progress>,
    }
    impl Reversal {
        fn start(f: &Fixture, gate: &Gate, req: ReversalRequest) -> Self {
            Self::start_env(req, gate.env(f))
        }
        fn start_env(req: ReversalRequest, env: Vec<(std::ffi::OsString, std::ffi::OsString)>) -> Self {
            let (cancel, receiver) = tokio::sync::mpsc::unbounded_channel();
            let (sender, spawned) = tokio::sync::oneshot::channel();
            let progress = Arc::new(Progress::new());
            let task = drake::TOKIO.spawn(run_with_exe_observed(
                exe(),
                env,
                req,
                progress.clone(),
                receiver,
                sender,
            ));
            let pid = drake::TOKIO
                .block_on(async { tokio::time::timeout(DEADLINE, spawned).await })
                .unwrap()
                .unwrap();
            Self { pid, task: Some(task), cancel, progress }
        }
        fn cancel_received(&self, notify: &Gate) {
            self.cancel.send(()).unwrap();
            notify_event(notify, "cancel-received", self.pid);
            assert!(!self.task.as_ref().unwrap().is_finished(), "no terminal while held at the gate");
        }
        fn join(&mut self) -> (ReversalResult, ReversalChild) {
            drake::TOKIO
                .block_on(async { tokio::time::timeout(DEADLINE, self.task.as_mut().unwrap()).await })
                .map(|joined| {
                    self.task.take();
                    joined.unwrap()
                })
                .unwrap()
        }
        /// SIGKILL the blocked child; the client reaps it and classifies the death.
        fn kill_and_join(&mut self) -> ReversalResult {
            kill(self.pid);
            let (result, _child) = drake::TOKIO
                .block_on(async { tokio::time::timeout(DEADLINE, self.task.take().unwrap()).await })
                .unwrap()
                .unwrap();
            result
        }
    }
    impl Drop for Reversal {
        fn drop(&mut self) {
            if let Some(task) = self.task.take() {
                kill(self.pid);
                drake::TOKIO.block_on(async {
                    let _ = tokio::time::timeout(DEADLINE, task).await;
                });
            }
        }
    }

    fn died(result: &ReversalResult) {
        assert!(
            matches!(result, ReversalResult::Died { .. }),
            "a SIGKILLed child must be classified Died, got {result:?}"
        );
    }

    fn cancel_env(f: &Fixture, gate: &Gate, notify: &Gate) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        let mut env = gate.env(f);
        env.push(("DRAKE_TEST_NOTIFY_SOCKET".into(), notify.socket.clone().into_os_string()));
        env
    }

    fn takeover(f: &Fixture, id: uuid::Uuid) -> serde_json::Value {
        let (ok, output) = recovery(f, id, "takeover");
        assert!(ok, "{output}");
        serde_json::from_str(&output).unwrap()
    }

    #[test]
    fn reversal_cancel_during_scan_has_no_journal_and_can_retry() {
        use drake::ops::edit::{JobKind as EditKind, Leaf};
        use std::io::Write;
        let f = Fixture::new();
        write(&f.path("into/a"), b"first");
        write(&f.path("into/b"), b"second");
        fs::create_dir_all(f.path("from")).unwrap();
        let id = uuid::Uuid::new_v4();
        let edit = FileEdit::Job {
            kind: EditKind::Move,
            leaves: vec![
                Leaf::created(f.path("from/a"), f.path("into/a")),
                Leaf::created(f.path("from/b"), f.path("into/b")),
            ],
            staging: f.path("original-staging"), shelf: vec![],
        };
        let original = format!("{edit:?}");
        let gate = Gate::new("scan-entry-counted", Some(f.path("into/a")), 1, id);
        let notify = Gate::new("cancel-received", None, 1, id);
        let req = ReversalRequest { id, direction: Direction::Undo, edit, retry: None, cohort: 0 };
        let mut child = Reversal::start_env(req, cancel_env(&f, &gate, &notify));
        let mut blocked = gate.reached(child.pid);
        await_mirrored(&child.progress, |p| p.total_items() == 1);
        assert!(!child.progress.scan_done(), "held inside the scan, not after it");
        assert!(!journal(&f, id).exists());
        child.cancel_received(&notify);
        assert!(!journal(&f, id).exists(), "Cancel did not start execution");
        blocked.write_all(b"C").unwrap();
        let (result, ack) = child.join();
        let ReversalResult::Cancelled { edit } = result else { panic!("{result:?}"); };
        assert_eq!(format!("{edit:?}"), original);
        assert_eq!(child.progress.total_items(), 1, "the second scan target was skipped");
        assert_eq!(child.progress.bytes(), 0);
        assert!(child.progress.compensation().is_none(), "no execute/compensation path");
        assert!(!journal(&f, id).exists());
        assert!(!journal(&f, id).with_extension("reversal").exists());
        assert_eq!(fs::read(f.path("into/a")).unwrap(), b"first");
        assert_eq!(fs::read(f.path("into/b")).unwrap(), b"second");
        assert!(!f.path("from/a").exists() && !f.path("from/b").exists());
        ack.ack();
        scan(&f, id, 0);

        // The unchanged edit can immediately run the same logical undo again.
        let retry_id = uuid::Uuid::new_v4();
        let unused = Gate::new("unused", None, 1, retry_id);
        let mut retry = Reversal::start(&f, &unused, ReversalRequest {
            id: retry_id, direction: Direction::Undo, edit, retry: None, cohort: 0,
        });
        let (result, ack) = retry.join();
        assert!(matches!(result, ReversalResult::Done {
            breakage: drake::ops::history::Breakage::None, retry: None, ..
        }), "{result:?}");
        assert_eq!(fs::read(f.path("from/a")).unwrap(), b"first");
        assert_eq!(fs::read(f.path("from/b")).unwrap(), b"second");
        assert!(!f.path("into/a").exists() && !f.path("into/b").exists());
        ack.ack();
    }

    #[test]
    fn reversal_cancel_failed_compensation_retains_recovery_and_foreign_data() {
        use std::io::Write;
        let f = Fixture::new();
        fs::create_dir_all(f.path("made")).unwrap();
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new("reversal-done", None, 1, id);
        let notify = Gate::new("cancel-received", None, 1, id);
        let mut child = Reversal::start_env(mkdir_undo_request(&f, id), cancel_env(&f, &gate, &notify));
        let mut blocked = gate.reached(child.pid);
        assert!(!f.path("made").exists(), "undo mutated before the cancel");
        child.cancel_received(&notify);
        // A foreign occupant prevents restoration of the removed directory.
        write(&f.path("made/foreign"), b"external data must survive");
        assert_eq!(takeover(&f, id)["state"], "contended", "live child retains its claim");
        blocked.write_all(b"C").unwrap();
        let (result, ack) = child.join();
        assert!(matches!(&result, ReversalResult::Done {
            breakage: drake::ops::history::Breakage::Transient,
            message: Some(message), retry: Some(retry), edit: Some(_),
        } if *retry == id && message.contains("cancel could not restore") && message.contains("recovery retained")), "{result:?}");
        drop(ack); // a retained failure must need no acknowledgement to exit
        scan(&f, id, 1);
        assert_eq!(takeover(&f, id)["state"], "retained");
        assert!(journal(&f, id).with_extension("reversal").is_dir());
        retained(&f, id, "revert");
        assert_eq!(fs::read(f.path("made/foreign")).unwrap(), b"external data must survive");

        fs::rename(f.path("made"), f.path("foreign-saved")).unwrap();
        recovered(&f, id, "revert"); // also repeats recovery to check idempotence
        assert!(f.path("made").is_dir());
        assert_eq!(fs::read_dir(f.path("made")).unwrap().count(), 0);
        assert_eq!(fs::read(f.path("foreign-saved/foreign")).unwrap(), b"external data must survive");
    }

    #[test]
    fn reversal_cancel_child_death_after_settlement_is_taken_over_once() {
        use std::io::Write;
        let f = Fixture::new();
        fs::create_dir_all(f.path("made")).unwrap();
        let id = uuid::Uuid::new_v4();
        let req = mkdir_undo_request(&f, id);
        let original = format!("{:?}", req.edit);
        let gate = Gate::new("reversal-done", None, 1, id);
        let settled = Gate::new("reversal-settled", None, 1, id);
        let notify = Gate::new("cancel-received", None, 1, id);
        let mut env = cancel_env(&f, &gate, &notify);
        env.push(("DRAKE_TEST_CHECKPOINT_2".into(), settled.name.into()));
        env.push(("DRAKE_TEST_SOCKET_2".into(), settled.socket.clone().into_os_string()));
        let mut child = Reversal::start_env(req, env);
        let mut blocked = gate.reached(child.pid);
        assert!(!f.path("made").exists());
        child.cancel_received(&notify);
        blocked.write_all(b"C").unwrap();
        let _held_settled = settled.reached(child.pid);
        assert!(f.path("made").is_dir(), "cancel restored the original state");
        assert!(!child.task.as_ref().unwrap().is_finished(), "terminal frame has not been sent");
        assert!(journal(&f, id).exists());
        assert_eq!(takeover(&f, id)["state"], "contended");
        died(&child.kill_and_join());

        let resolved = takeover(&f, id);
        assert_eq!(resolved["state"], "resolved");
        assert_eq!(resolved["disposition"], "cancelled", "never fold as a committed undo");
        assert_eq!(resolved["breakage"], "Transient", "history cursor must stay");
        assert!(resolved["retry"].is_null());
        assert_eq!(resolved["edit"], original, "fold the journal's original edit");
        assert!(!journal(&f, id).exists());
        assert!(!journal(&f, id).with_extension("reversal").exists());
        assert_eq!(takeover(&f, id)["state"], "absent", "no second foldable outcome");
        scan(&f, id, 0);
        assert!(f.path("made").is_dir());
    }

    #[test]
    fn killed_child_after_settle_leaves_a_settled_journal() {
        // Blocked right after the durable `Settled` record: the undo (remove dir) is
        // complete and committed, but `Done` never reached the parent. The child
        // dies → `Died`; the settled journal carries the result and a recovery scan
        // discards it safely (filesystem already final).
        let f = Fixture::new();
        fs::create_dir_all(f.path("made")).unwrap();
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new("reversal-settled", None, 1, id);
        let mut child = Reversal::start(&f, &gate, mkdir_undo_request(&f, id));
        let _blocked = gate.reached(child.pid);
        assert!(!f.path("made").exists(), "the undo removed the directory before settling");
        assert!(journal(&f, id).exists(), "a settled-but-unretired journal is present");
        died(&child.kill_and_join());
        // A fresh recovery process finds nothing to do: a settled reversal is
        // discarded, not replayed. The filesystem stays reverted.
        scan(&f, id, 0);
        assert!(!f.path("made").exists());
    }

    #[test]
    fn killed_child_before_settle_is_recovered() {
        // Blocked after the step is applied + observed but BEFORE any outcome: the
        // journal is unsettled. The child dies → `Died`; a recovery scan offers it,
        // and Revert compensates back to the pre-undo state (the directory returns).
        let f = Fixture::new();
        fs::create_dir_all(f.path("made")).unwrap();
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new("reversal-done", None, 1, id);
        let mut child = Reversal::start(&f, &gate, mkdir_undo_request(&f, id));
        let _blocked = gate.reached(child.pid);
        scan(&f, id, 0); // live child still holds the flock; nothing claimable yet
        died(&child.kill_and_join());
        scan(&f, id, 1); // now abandoned and offered for recovery
        recovered(&f, id, "revert");
        assert!(f.path("made").is_dir(), "revert restored the pre-undo directory");
    }

    // A forced copy/delete undo of a merging move that overwrote a
    // victim, through the real child. The reversal runs, in order: recreate the
    // source dir (step 1), back up then move the overwriting file home (step 2),
    // restore the victim across filesystems (step 3), move the added file home
    // (step 4). `at_pause` inspects the parent's mirrored Progress while the
    // child is held at `checkpoint`; released, the counters must end at exactly
    // the scanned total: neither before-images nor the victim restore count.
    const INCOMING: usize = 200 * 1024;
    const ADDED: usize = 100 * 1024;
    const TOTAL: u64 = (INCOMING + ADDED) as u64;

    /// `at_pause` may call its `cancel` argument, which sends Cancel and waits
    /// until the child has received it. Without a cancel the run must complete
    /// exactly; with one, the caller checks the returned result and fixture.
    fn merged_undo_progress(
        checkpoint: &'static str,
        occurrence: usize,
        at_pause: impl FnOnce(&Fixture, &Progress, &dyn Fn()),
    ) -> Option<(Fixture, ReversalResult)> {
        merged_undo_with_env(checkpoint, occurrence, &[], at_pause)
    }

    fn merged_undo_with_env(
        checkpoint: &'static str,
        occurrence: usize,
        extra_env: &[(&str, &str)],
        at_pause: impl FnOnce(&Fixture, &Progress, &dyn Fn()),
    ) -> Option<(Fixture, ReversalResult)> {
        use drake::ops::edit::{JobKind as EditKind, Leaf, Provenance};
        use std::io::Write;
        let f = Fixture::new();
        let incoming = vec![7u8; INCOMING];
        let added = vec![9u8; ADDED];
        write(&f.path("into/over"), &incoming);
        write(&f.path("into/new"), &added);
        write(&f.path("into/unrelated"), b"keep");
        // Staging on another filesystem (tmpfs /tmp vs. the target dir) makes the
        // victim restore a copy/delete instead of a rename.
        struct Staging(PathBuf);
        impl Drop for Staging {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let staging = Staging(PathBuf::from(format!("/tmp/drake-staging-{}", uuid::Uuid::new_v4())));
        write(&staging.0.join("000000"), b"OLD");
        assert_ne!(
            fs::metadata(&staging.0).unwrap().dev(),
            fs::metadata(f.path("into")).unwrap().dev(),
            "needs /tmp on a different filesystem than the target dir (e.g. /tmp on tmpfs), \
             otherwise the victim restore is a rename and the copy path goes untested"
        );
        let id = uuid::Uuid::new_v4();
        let edit = FileEdit::Job {
            kind: EditKind::Move,
            leaves: vec![Leaf {
                src: f.path("from"),
                dst: f.path("into"),
                provenance: Provenance::Merged {
                    staged: vec![drake::ops::staging::StagedRef {
                        slot: "000000".into(),
                        victim: f.path("into/over"),
                    }],
                    added: vec![f.path("into/new")],
                },
            }],
            staging: staging.0.clone(),
            shelf: vec![],
        };
        let req = ReversalRequest { id, direction: Direction::Undo, edit, retry: None, cohort: 0 };
        let gate = Gate::new(checkpoint, None, occurrence, id);
        let notify = Gate::new("cancel-received", None, 1, id);
        let mut env = gate.env(&f);
        env.push(("DRAKE_TEST_FORCE_COPY_DELETE".into(), "1".into()));
        env.push(("DRAKE_TEST_NOTIFY_SOCKET".into(), notify.socket.clone().into_os_string()));
        env.extend(extra_env.iter().map(|(k, v)| ((*k).into(), (*v).into())));
        let progress = Arc::new(Progress::new());
        let (cancel_tx, receiver) = tokio::sync::mpsc::unbounded_channel();
        let (sender, spawned) = tokio::sync::oneshot::channel();
        let task = drake::TOKIO.spawn(run_with_exe_observed(
            exe(), env, req, progress.clone(), receiver, sender,
        ));
        let pid = drake::TOKIO
            .block_on(async { tokio::time::timeout(DEADLINE, spawned).await })
            .unwrap()
            .unwrap();
        let mut blocked = gate.reached(pid);
        let cancel = || {
            cancel_tx.send(()).unwrap();
            notify_event(&notify, "cancel-received", pid);
        };
        at_pause(&f, &progress, &cancel);
        assert!(!task.is_finished(), "the reversal is still held at {checkpoint}");
        let end = Instant::now() + DEADLINE;
        blocked.write_all(b"C").unwrap();
        let mut seen = vec![progress.bytes()];
        while !task.is_finished() && Instant::now() < end {
            seen.push(progress.bytes());
            std::thread::sleep(Duration::from_millis(5));
        }
        let (result, child) = drake::TOKIO
            .block_on(async { tokio::time::timeout(DEADLINE, task).await })
            .unwrap()
            .unwrap();
        if progress.is_cancelled() {
            if matches!(result, ReversalResult::Cancelled { .. }) {
                // The parent mirrored the compensation through to its last unit.
                let compensation = progress.compensation();
                assert!(
                    matches!(compensation, Some((done, Some(total))) if total > 0 && done == total),
                    "{compensation:?}"
                );
            }
            child.ack();
            return Some((f, result));
        }
        assert!(matches!(result, ReversalResult::Done { .. }), "{result:?}");
        seen.push(progress.bytes());
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "transfer bytes never regress: {seen:?}");
        assert_eq!((progress.bytes(), progress.items()), (TOTAL, 2), "counted exactly once");
        assert!(!progress.preparing());
        assert_eq!(fs::read(f.path("from/over")).unwrap(), incoming);
        assert_eq!(fs::read(f.path("from/new")).unwrap(), added);
        assert_eq!(fs::read(f.path("into/over")).unwrap(), b"OLD");
        assert_eq!(fs::read(f.path("into/unrelated")).unwrap(), b"keep");
        child.ack();
        None
    }

    /// Poll the parent's mirrored Progress until `ready` holds or the fixed
    /// deadline passes; the caller asserts the state afterwards.
    fn await_mirrored(progress: &Progress, ready: impl Fn(&Progress) -> bool) {
        let end = Instant::now() + DEADLINE;
        while !ready(progress) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn reversal_backup_phase_streams_indeterminate_without_transfer_bytes() {
        // Occurrence 1 recreates the absent source dir (nothing to back up);
        // occurrence 2 has backed up the overwriting file, not yet moved it.
        merged_undo_progress("reversal-backed-up", 2, |f, progress, _| {
            await_mirrored(progress, |p| p.scan_done() && p.preparing() && p.total_bytes() == TOTAL);
            assert!(progress.preparing(), "backup preparation streams as indeterminate");
            assert_eq!((progress.total_bytes(), progress.total_items()), (TOTAL, 2));
            assert_eq!((progress.bytes(), progress.items()), (0, 0), "backups are not transfer work");
            let backed_up = fs::read_dir(f.path("xdg-data/drake/jobs")).unwrap().any(|e| {
                let p = e.unwrap().path();
                p.is_dir() && contains_bytes(&p, &vec![7u8; INCOMING])
            });
            assert!(backed_up, "the before-image of the overwriting file exists at the pause");
        });
    }

    #[test]
    fn reversal_streams_an_intermediate_transfer_state() {
        // Step 2 has moved the overwriting file home; the victim restore and the
        // second transfer have not started.
        merged_undo_progress("reversal-step-mutated", 2, |_, progress, _| {
            // Bytes advance during the copy, before the committed-item count.
            // Reaching the child's checkpoint does not drain the independent
            // progress pipe: the parent may still hold that earlier snapshot
            // until the next ticker frame. Wait for the item as well as bytes.
            await_mirrored(progress, |p| {
                p.bytes() == INCOMING as u64 && p.items() == 1 && !p.preparing()
            });
            assert_eq!((progress.bytes(), progress.items()), (INCOMING as u64, 1));
            assert!(0 < progress.bytes() && progress.bytes() < progress.total_bytes());
            assert_eq!(progress.total_bytes(), TOTAL);
            assert!(progress.scan_done() && !progress.preparing(), "transfer phase is determinate");
        });
    }

    // A cancel received mid-reversal stops before the next mutation,
    // compensates what already ran and settles as a cancel with the original
    // edit; the acked journal is retired.
    #[test]
    fn reversal_cancel_restores_the_state_before_the_undo() {
        let (f, result) = merged_undo_progress("reversal-step-mutated", 2, |_, _, cancel| cancel())
            .expect("the run was cancelled");
        match &result {
            ReversalResult::Cancelled { edit: FileEdit::Job { .. } } => (),
            other => panic!("expected a settled cancel, got {other:?}"),
        }
        assert!(!f.path("from/over").exists(), "the moved file went back");
        assert_eq!(fs::read(f.path("into/over")).unwrap(), vec![7u8; INCOMING]);
        assert_eq!(fs::read(f.path("into/new")).unwrap(), vec![9u8; ADDED], "step 4 did not start");
        assert_eq!(fs::read(f.path("into/unrelated")).unwrap(), b"keep");
        let jobs = f.path("xdg-data/drake/jobs");
        let end = Instant::now() + DEADLINE;
        let journal_left = || fs::read_dir(&jobs).unwrap().any(|e| {
            e.unwrap().path().extension().is_some_and(|x| x == "journal")
        });
        while journal_left() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!journal_left(), "the acked cancel retires its journal");
    }

    // A cancel that arrives during the last mutation, after every checkpoint,
    // is still seen before the commit: the whole reversal is compensated.
    #[test]
    fn cancel_during_the_last_mutation_is_honoured_before_commit() {
        // Occurrence 4 is the step that moves the added file home, the last one.
        let (f, result) = merged_undo_progress("reversal-step-mutated", 4, |_, _, cancel| cancel())
            .expect("the run was cancelled");
        assert!(matches!(result, ReversalResult::Cancelled { .. }), "{result:?}");
        assert!(!f.path("from/over").exists() && !f.path("from/new").exists());
        assert_eq!(fs::read(f.path("into/over")).unwrap(), vec![7u8; INCOMING]);
        assert_eq!(fs::read(f.path("into/new")).unwrap(), vec![9u8; ADDED]);
        assert_eq!(fs::read(f.path("into/unrelated")).unwrap(), b"keep");
    }

    // The fixed stop deadline ends once the child reports
    // `Compensating`; a restore that outlasts it still completes as a cancel.
    #[test]
    fn compensation_outlasting_the_stop_deadline_completes() {
        let started = std::cell::Cell::new(None);
        let (f, result) = merged_undo_with_env(
            "reversal-step-mutated", 2,
            &[("DRAKE_TEST_COMPENSATION_DELAY_MS", "5000")],
            |_, _, cancel| { cancel(); started.set(Some(Instant::now())); },
        ).expect("the run was cancelled");
        assert!(started.get().unwrap().elapsed() > Duration::from_secs(4), "longer than the stop deadline");
        assert!(matches!(result, ReversalResult::Cancelled { .. }), "{result:?}");
        assert!(!f.path("from/over").exists());
        assert_eq!(fs::read(f.path("into/over")).unwrap(), vec![7u8; INCOMING]);
    }

    // A restore without measurable progress for the stall limit is killed; the
    // unsettled journal stays for recovery and the result is a death, not a cancel.
    #[test]
    fn stalled_compensation_is_killed_and_retained() {
        let (f, result) = merged_undo_with_env(
            "reversal-step-mutated", 2,
            &[("DRAKE_TEST_COMPENSATION_DELAY_MS", "3000"), ("DRAKE_TEST_COMPENSATION_IDLE_MS", "300")],
            |_, _, cancel| cancel(),
        ).expect("the run was cancelled");
        match &result {
            ReversalResult::Died { message, .. } => assert!(message.contains("stalled"), "{message}"),
            other => panic!("expected a killed compensation, got {other:?}"),
        }
        assert!(fs::read_dir(f.path("xdg-data/drake/jobs")).unwrap().any(|e| {
            e.unwrap().path().extension().is_some_and(|x| x == "journal")
        }), "the interrupted compensation stays recoverable");
    }

    #[test]
    fn killed_staging_restores_only_into_empty_path() {
        for occupied in [false, true] {
            let f = Fixture::new();
            copy_fixture(&f);
            write(&f.path("dst/file"), b"OLD");
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new("victim-staged", Some(f.path("dst/file")), 1, id);
            let mut child = Transfer::start(&f, &gate, copy_request(&f, id), false);
            let _blocked = gate.reached(child.pid);
            scan(&f, id, 0);
            assert!(!f.path("dst/file").exists());
            assert!(matches!(
                child.kill_and_reap(),
                TransferResult::Failed { .. }
            ));
            scan(&f, id, 1);
            if occupied {
                write(&f.path("dst/file"), b"EXTERNAL");
                retained(&f, id, "revert");
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"EXTERNAL");
            } else {
                recovered(&f, id, "revert");
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
            }
            assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
        }
    }
    #[test]
    fn killed_part_is_cleaned_but_published_output_is_preserved() {
        for (point, published) in [("part-written", false), ("part-published", true)] {
            let f = Fixture::new();
            copy_fixture(&f);
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new(point, None, 1, id);
            let mut child = Transfer::start(&f, &gate, copy_request(&f, id), false);
            let _blocked = gate.reached(child.pid);
            scan(&f, id, 0);
            child.kill_and_reap();
            scan(&f, id, 1);
            if published {
                retained(&f, id, "revert");
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
            } else {
                recovered(&f, id, "revert");
                assert!(fs::read_dir(f.path("dst")).unwrap().next().is_none());
            }
            assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
        }
    }
    fn move_fixture(f: &Fixture, src: &Path, dst: &Path) {
        write(&src.join("a"), b"A");
        write(&src.join("b"), b"B");
        write(&src.join(std::ffi::OsStr::from_bytes(b"raw-\xff")), b"RAW");
        std::os::unix::fs::symlink("a", src.join("link")).unwrap();
        fs::create_dir_all(dst).unwrap();
        write(&f.path("unrelated"), b"KEEP");
    }
    fn move_case(point: &'static str, operand: Option<&str>, occurrence: usize, action: &str) {
        let f = Fixture::new();
        let src = f.path("src/tree");
        let dst = f.path("dst");
        move_fixture(&f, &src, &dst);
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new(
            point,
            operand.map(|p| {
                if p.is_empty() {
                    src.clone()
                } else {
                    src.join(p)
                }
            }),
            occurrence,
            id,
        );
        let req = request(id, JobKind::Move, vec![src.clone()], dst.clone());
        let mut child = Transfer::start(&f, &gate, req, true);
        let _blocked = gate.reached(child.pid);
        scan(&f, id, 0);
        child.kill_and_reap();
        scan(&f, id, 1);
        // An unrelated new child must survive surgical compensation.
        write(&src.join("external"), b"EXTERNAL");
        if action == "revert" {
            recovered(&f, id, action);
            for (name, bytes) in [("a", b"A".as_slice()), ("b", b"B".as_slice())] {
                assert_eq!(fs::read(src.join(name)).unwrap(), bytes);
            }
            assert_eq!(
                fs::read(src.join(std::ffi::OsStr::from_bytes(b"raw-\xff"))).unwrap(),
                b"RAW"
            );
            assert_eq!(fs::read_link(src.join("link")).unwrap(), Path::new("a"));
            assert!(!dst.join("tree").exists());
        } else {
            recovered(&f, id, action);
            assert_eq!(fs::read(dst.join("tree/a")).unwrap(), b"A");
            assert_eq!(fs::read(dst.join("tree/b")).unwrap(), b"B");
        }
        assert_eq!(fs::read(src.join("external")).unwrap(), b"EXTERNAL");
        assert_eq!(fs::read(f.path("unrelated")).unwrap(), b"KEEP");
    }
    // A keep-both move of a file whose name is not UTF-8 onto a clash, killed
    // at `point`; Keep leaves the source only when the kill came before its unlink.
    fn raw_keep_both_case(point: &'static str, action: &str, source_left: bool) {
        let f = Fixture::new();
        let name = std::ffi::OsStr::from_bytes(b"raw-\xff\xfe.txt");
        let src = f.path("src").join(name);
        let dst = f.path("dst");
        write(&src, b"NEW");
        write(&dst.join(name), b"OLD");
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new(point, None, 1, id);
        let req = request(id, JobKind::Move, vec![src.clone()], dst.clone());
        let mut child = Transfer::start(&f, &gate, req, true);
        let _blocked = gate.reached(child.pid);
        child.kill_and_reap();
        scan(&f, id, 1);
        recovered(&f, id, action);
        assert_eq!(fs::read(dst.join(name)).unwrap(), b"OLD");
        assert!(!dst.join("file").exists(), "the name was lost");
        let kept = dst.join(std::ffi::OsStr::from_bytes(b"raw-\xff\xfe-2.txt"));
        if action == "revert" {
            assert_eq!(fs::read(&src).unwrap(), b"NEW");
            assert!(!kept.exists());
        } else {
            assert_eq!(fs::read(&kept).unwrap(), b"NEW");
            assert_eq!(src.exists(), source_left);
        }
        assert_eq!(fs::read_dir(&dst).unwrap().count(), if action == "revert" { 1 } else { 2 });
    }
    #[test]
    fn killed_keep_both_move_of_a_raw_name_reverts_to_its_bytes() {
        raw_keep_both_case("source-unlinked", "revert", true);
    }
    #[test]
    fn killed_keep_both_move_of_a_raw_name_keeps_its_numbered_bytes() {
        raw_keep_both_case("source-unlinked", "keep", false);
    }
    #[test]
    fn killed_keep_both_move_of_a_raw_name_after_publishing_keeps_its_numbered_bytes() {
        raw_keep_both_case("part-published", "keep", true);
    }
    #[test]
    fn killed_after_delete_plan() {
        move_case("delete-plan", None, 1, "revert");
    }
    #[test]
    fn killed_before_first_unlink() {
        move_case("delete-entry-intent", None, 1, "revert");
    }
    #[test]
    fn killed_after_unlink_before_record() {
        move_case("source-unlinked", None, 1, "revert");
    }
    #[test]
    fn killed_after_completed_unlink() {
        move_case("delete-entry-done", None, 1, "revert");
    }
    #[test]
    fn killed_after_source_directory_removed() {
        move_case("source-unlinked", Some(""), 1, "revert");
    }
    #[test]
    fn keep_after_partial_source_delete() {
        move_case("source-unlinked", None, 1, "keep");
    }

    #[test]
    fn changed_or_unreadable_source_retains_manual_recovery() {
        for unreadable in [false, true] {
            let f = Fixture::new();
            let src = f.path("src/tree");
            let dst = f.path("dst");
            move_fixture(&f, &src, &dst);
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new("delete-entry-intent", Some(src.join("a")), 1, id);
            let mut child = Transfer::start(
                &f,
                &gate,
                request(id, JobKind::Move, vec![src.clone()], dst.clone()),
                true,
            );
            let _blocked = gate.reached(child.pid);
            child.kill_and_reap();
            if unreadable {
                fs::set_permissions(src.join("a"), fs::Permissions::from_mode(0o000)).unwrap();
            } else {
                write(&src.join("a"), b"CHANGED");
            }
            retained(&f, id, "revert");
            if unreadable {
                fs::set_permissions(src.join("a"), fs::Permissions::from_mode(0o600)).unwrap();
            }
            assert_eq!(
                fs::read(src.join("a")).unwrap(),
                if unreadable {
                    b"A".as_slice()
                } else {
                    b"CHANGED".as_slice()
                }
            );
            assert_eq!(fs::read(dst.join("tree/a")).unwrap(), b"A");
        }
    }
    #[test]
    fn killed_done_before_ack_is_discoverable_after_reap() {
        let f = Fixture::new();
        copy_fixture(&f);
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new("transfer-done", None, 1, id);
        let mut child = Transfer::start(&f, &gate, copy_request(&f, id), false);
        let _blocked = gate.reached(child.pid);
        scan(&f, id, 0);
        assert!(matches!(child.kill_and_reap(), TransferResult::Ok { .. }));
        scan(&f, id, 1);
        recovered(&f, id, "revert");
        assert!(!f.path("dst/file").exists());
        assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
    }

    fn reversal_fixture(f: &Fixture, action: &str) {
        copy_fixture(f);
        if action.contains("overwrite") {
            write(&f.path("dst/file"), b"OLD");
        }
        if action == "pasted" {
            write(&f.path("pasted"), b"EDITED");
        }
    }
    #[test]
    fn killed_replay_copy_removes_owned_partial_and_preserves_source() {
        for occupied in [false, true] {
            let f = Fixture::new();
            let bytes = vec![0x5a; 4 * 1024 * 1024];
            write(&f.path("src/file"), &bytes);
            fs::create_dir_all(f.path("dst")).unwrap();
            let id = uuid::Uuid::new_v4();
            let part = f.path(&format!("src/.file.drake-{id}.part"));
            let gate = Gate::new("part-progress", Some(part.clone()), 1, id);
            let mut child = Driver::start(&f, &gate, "--test-reversal", "replay-copy");
            let _blocked = gate.reached(child.child.id());
            child.kill_and_reap();
            let size = fs::metadata(&part).unwrap().len();
            assert!(size > 0 && size < bytes.len() as u64);
            assert!(!f.path("src/file").exists());
            assert_eq!(fs::read(f.path("dst/file")).unwrap(), bytes);
            if occupied {
                write(&f.path("src/file"), b"EXTERNAL");
                retained(&f, id, "revert");
                assert_eq!(fs::read(f.path("src/file")).unwrap(), b"EXTERNAL");
            } else {
                recovered(&f, id, "revert");
                assert!(!f.path("src/file").exists());
                assert!(!journal(&f, id).with_extension("reversal").exists());
            }
            assert!(!part.exists());
            assert_eq!(fs::read(f.path("dst/file")).unwrap(), bytes);
        }
    }
    #[test]
    fn killed_atomic_reversal_reverts_or_keeps_without_clobbering() {
        for action in ["revert", "keep", "occupied", "incomplete-keep"] {
            let f = Fixture::new();
            reversal_fixture(&f, "atomic");
            let id = uuid::Uuid::new_v4();
            let gate = if action == "keep" {
                Gate::new("reversal-atomic-done", None, 1, id)
            } else {
                Gate::new("reversal-atomic-renamed", Some(f.path("src/file")), 1, id)
            };
            let mut child = Driver::start(&f, &gate, "--test-reversal", "atomic");
            let _blocked = gate.reached(child.child.id());
            scan(&f, id, 0);
            child.kill_and_reap();
            scan(&f, id, 1);
            if action == "incomplete-keep" {
                retained(&f, id, "keep");
                recovered(&f, id, "revert");
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
            } else if action == "occupied" {
                write(&f.path("dst/file"), b"EXTERNAL");
                retained(&f, id, "revert");
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"EXTERNAL");
                assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
            } else {
                recovered(&f, id, action);
                let (present, absent) = if action == "revert" {
                    ("dst/file", "src/file")
                } else {
                    ("src/file", "dst/file")
                };
                assert_eq!(fs::read(f.path(present)).unwrap(), b"NEW");
                assert!(!f.path(absent).exists());
            }
        }
    }
    /// A reversal child and a transfer child of one window, killed side by
    /// side, leave two journals of different kinds; each is offered and
    /// resolved on its own, Keep and Revert each restoring exactly.
    #[test]
    fn a_killed_reversal_and_a_killed_transfer_recover_independently() {
        for (transfer_action, reversal_action) in [("keep", "revert"), ("revert", "keep")] {
            let f = Fixture::new();
            reversal_fixture(&f, "atomic");
            write(&f.path("t/src/file"), b"COPIED");
            fs::create_dir_all(f.path("t/dst")).unwrap();
            let (copy, undo) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
            let copy_gate = Gate::new("transfer-done", None, 1, copy);
            let mut transfer = Transfer::start(
                &f,
                &copy_gate,
                request(copy, JobKind::Copy, vec![f.path("t/src/file")], f.path("t/dst")),
                false,
            );
            let _held_copy = copy_gate.reached(transfer.pid);
            let undo_gate = if reversal_action == "keep" {
                Gate::new("reversal-atomic-done", None, 1, undo)
            } else {
                Gate::new("reversal-atomic-renamed", Some(f.path("src/file")), 1, undo)
            };
            let mut reversal = Driver::start(&f, &undo_gate, "--test-reversal", "atomic");
            let _held_undo = undo_gate.reached(reversal.child.id());
            assert!(matches!(transfer.kill_and_reap(), TransferResult::Ok { .. }));
            reversal.kill_and_reap();
            scan(&f, copy, 2);

            let (ok, diagnostic) = recovery(&f, copy, transfer_action);
            assert!(ok, "transfer {transfer_action}: {diagnostic}");
            assert!(!journal(&f, copy).exists());
            assert!(journal(&f, undo).exists(), "the reversal's journal is untouched");
            scan(&f, undo, 1);
            if transfer_action == "keep" {
                assert_eq!(fs::read(f.path("t/dst/file")).unwrap(), b"COPIED");
            } else {
                assert!(!f.path("t/dst/file").exists());
            }
            assert_eq!(fs::read(f.path("t/src/file")).unwrap(), b"COPIED");

            recovered(&f, undo, reversal_action);
            let (present, absent) = if reversal_action == "revert" {
                ("dst/file", "src/file")
            } else {
                ("src/file", "dst/file")
            };
            assert_eq!(fs::read(f.path(present)).unwrap(), b"NEW");
            assert!(!f.path(absent).exists());
        }
    }
    #[test]
    fn killed_unobserved_reversal_retains_both_versions() {
        for fixture in ["overwrite", "redo-overwrite"] {
            let f = Fixture::new();
            reversal_fixture(&f, fixture);
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new("reversal-step-mutated", None, 1, id);
            let mut child = Driver::start(&f, &gate, "--test-reversal", fixture);
            let _blocked = gate.reached(child.child.id());
            scan(&f, id, 0);
            child.kill_and_reap();
            scan(&f, id, 1);
            retained(&f, id, "revert");
            assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
            assert!(journal(&f, id).with_extension("reversal").is_dir());
            // Beforeimages survive even when the current output is unobserved.
            let expected = if fixture == "overwrite" {
                b"NEW"
            } else {
                b"OLD"
            };
            assert!(contains_bytes(
                &journal(&f, id).with_extension("reversal"),
                expected
            ));
            assert!(contains_bytes(&f.path("original-staging"), b"OLD"));
        }
    }
    #[test]
    fn killed_observed_reversal_recovers_twice_and_preserves_original_staging() {
        for fixture in ["overwrite", "redo-overwrite", "pasted"] {
            for action in ["revert", "keep"] {
                let f = Fixture::new();
                reversal_fixture(&f, fixture);
                let id = uuid::Uuid::new_v4();
                let gate = Gate::new(
                    if fixture == "overwrite" {
                        "reversal-applied"
                    } else {
                        "reversal-observed"
                    },
                    None,
                    1,
                    id,
                );
                let mut child = Driver::start(&f, &gate, "--test-reversal", fixture);
                let _blocked = gate.reached(child.child.id());
                scan(&f, id, 0);
                child.kill_and_reap();
                scan(&f, id, 1);
                recovered(&f, id, action);
                let path = f.path(if fixture == "pasted" {
                    "pasted"
                } else {
                    "dst/file"
                });
                if fixture == "pasted" {
                    if action == "revert" {
                        assert_eq!(fs::read(path).unwrap(), b"EDITED");
                    } else {
                        assert!(!path.exists());
                    }
                } else {
                    let old = (fixture == "overwrite") == (action == "keep");
                    assert_eq!(fs::read(path).unwrap(), if old { b"OLD" } else { b"NEW" });
                    assert!(f.path("original-staging").is_dir());
                }
                assert!(!journal(&f, id).with_extension("reversal").exists());
            }
        }
    }
    /// The symlinks in the fixture root with their targets, the temporary
    /// `.….drake-….part` links included.
    fn links(f: &Fixture) -> Vec<(String, String)> {
        let mut links: Vec<(String, String)> = fs::read_dir(&f.0)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().unwrap().is_symlink())
            .map(|e| {
                let target = fs::read_link(e.path()).unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    target.to_string_lossy().into_owned(),
                )
            })
            .collect();
        links.sort();
        links
    }
    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
    }
    #[test]
    fn killed_link_edit_forward_keeps_every_link() {
        const OLD: &str = "old-target";
        const NEW: &str = "../new-target";
        for (case, point) in [
            ("same", "link-temp-created"),
            ("same", "link-exchanged"),
            ("rename", "link-temp-created"),
            ("rename", "link-renamed"),
        ] {
            let f = Fixture::new();
            let id = uuid::Uuid::new_v4();
            let (old, new) = if case == "same" { ("link", "link") } else { ("old", "new") };
            std::os::unix::fs::symlink(OLD, f.path(old)).unwrap();
            let temp = format!(".{new}.drake-{id}.part");
            let gate = Gate::new(point, None, 1, id);
            let mut child = Driver::start(&f, &gate, "--test-reversal", &format!("link-forward-{case}"));
            let _blocked = gate.reached(child.child.id());
            child.kill_and_reap();
            // No journal for a forward mutation: what the kill leaves is final,
            // and every state keeps a link the user had or the new one.
            let expected = match (case, point) {
                ("same", "link-temp-created") => vec![(temp.as_str(), NEW), ("link", OLD)],
                ("same", _) => vec![(temp.as_str(), OLD), ("link", NEW)],
                ("rename", "link-temp-created") => vec![(temp.as_str(), NEW), ("old", OLD)],
                _ => vec![("new", NEW), ("old", OLD)],
            };
            let mut expected = pairs(&expected);
            expected.sort();
            assert_eq!(links(&f), expected, "{case} killed at {point}");
            scan(&f, id, 0);
        }
    }
    #[test]
    fn killed_link_edit_undo_recovers_or_retains_without_losing_a_link() {
        const OLD: &str = "old-target";
        const NEW: &str = "../new-target";
        for case in ["same", "rename"] {
            let swapped = if case == "same" { "link-exchanged" } else { "link-renamed" };
            for (point, action) in [
                ("link-temp-created", "revert"),
                (swapped, "retained"),
                ("reversal-observed", "revert"),
                ("reversal-observed", "keep"),
            ] {
                let f = Fixture::new();
                let id = uuid::Uuid::new_v4();
                let (old, new) = if case == "same" { ("link", "link") } else { ("old", "new") };
                std::os::unix::fs::symlink(NEW, f.path(new)).unwrap();
                let gate = Gate::new(point, None, 1, id);
                let mut child =
                    Driver::start(&f, &gate, "--test-reversal", &format!("link-undo-{case}"));
                let _blocked = gate.reached(child.child.id());
                scan(&f, id, 0);
                child.kill_and_reap();
                scan(&f, id, 1);
                let why = format!("{case} killed at {point}, {action}");
                match action {
                    "revert" => {
                        recovered(&f, id, "revert");
                        assert_eq!(links(&f), pairs(&[(new, NEW)]), "{why}");
                    }
                    "keep" => {
                        recovered(&f, id, "keep");
                        assert_eq!(links(&f), pairs(&[(old, OLD)]), "{why}");
                    }
                    _ => {
                        // Killed between the swap and its Observed record: the
                        // new link's identity is unrecorded, so recovery cannot
                        // tell it from a foreign change and keeps the backup.
                        retained(&f, id, "revert");
                        let staging = journal(&f, id).with_extension("reversal");
                        let backed_up = fs::read_dir(&staging).unwrap().any(|e| {
                            let e = e.unwrap();
                            e.file_type().unwrap().is_symlink()
                                && fs::read_link(e.path()).unwrap() == Path::new(NEW)
                        });
                        assert!(backed_up, "{why}: the link before the undo is backed up");
                        assert!(
                            links(&f).iter().any(|(n, t)| n == old && t == OLD),
                            "{why}: {:?}",
                            links(&f)
                        );
                    }
                }
            }
        }
    }
    fn directory_reversal_fixture(f: &Fixture) {
        fs::create_dir_all(f.path("src/tree/sub")).unwrap();
        fs::create_dir_all(f.path("dst/tree")).unwrap();
        fs::write(f.path("src/tree/sub/child"), b"directory bytes").unwrap();
        fs::write(f.path("dst/tree/unrelated"), b"preserve me").unwrap();
        let past = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        for p in [f.path("src/tree"), f.path("src/tree/sub")] {
            fs::set_permissions(&p, fs::Permissions::from_mode(0o750)).unwrap();
            fs::File::open(p).unwrap().set_times(fs::FileTimes::new().set_modified(past)).unwrap();
        }
    }

    #[test]
    fn killed_directory_recovery_preserves_metadata_and_ownership() {
        for (checkpoint, occupied) in [
            ("recovery-directory-prepared", false),
            ("recovery-directory-installed", false),
            ("recovery-directory-metadata", false),
            ("recovery-directory-unrecorded", false),
            ("recovery-directory-prepared", true),
        ] {
            let f = Fixture::new();
            directory_reversal_fixture(&f);
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new("reversal-applied", None, 1, id);
            let mut child = Driver::start(&f, &gate, "--test-reversal", "directory-move");
            let _blocked = gate.reached(child.child.id());
            child.kill_and_reap();
            assert!(!f.path("src/tree").exists());
            let gate = Gate::new(checkpoint, Some(f.path("src/tree")), 1, id);
            let mut child = Driver::start(&f, &gate, "--test-recovery", "revert");
            let _blocked = gate.reached(child.child.id());
            child.kill_and_reap();
            if occupied {
                // A foreign empty directory wins the target name after preparation.
                // Durable proof of the temp must never authorize this other inode.
                fs::create_dir(f.path("src/tree")).unwrap();
                fs::set_permissions(f.path("src/tree"), fs::Permissions::from_mode(0o711)).unwrap();
                let inode = fs::metadata(f.path("src/tree")).unwrap().ino();
                assert!(!recovery(&f, id, "revert").0);
                let m = fs::metadata(f.path("src/tree")).unwrap();
                assert_eq!(m.ino(), inode);
                assert_eq!(m.mode() & 0o777, 0o711);
                assert!(journal(&f, id).exists());
            } else if checkpoint == "recovery-directory-unrecorded" {
                // No durable inode proof yet: never guess ownership of the temp.
                assert!(!recovery(&f, id, "revert").0);
                assert!(journal(&f, id).exists());
                assert!(!f.path("src/tree").exists());
            } else {
                recovered(&f, id, "revert");
                assert_eq!(fs::read(f.path("src/tree/sub/child")).unwrap(), b"directory bytes");
                for p in [f.path("src/tree"), f.path("src/tree/sub")] {
                    let m = fs::metadata(p).unwrap();
                    assert_eq!((m.mtime(), m.mtime_nsec()), (1_000_000_000, 0));
                    assert_eq!(m.mode() & 0o777, 0o750);
                }
                assert!(!journal(&f, id).exists());
                assert!(fs::read_dir(f.path("src")).unwrap().all(|e|
                    !e.unwrap().file_name().as_bytes().ends_with(b".recover-dir")));
            }
            assert_eq!(fs::read(f.path("dst/tree/unrelated")).unwrap(), b"preserve me");
        }
    }

    #[test]
    fn killed_recovery_quarantine_can_be_reopened() {
        let f = Fixture::new();
        reversal_fixture(&f, "overwrite");
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new("reversal-applied", None, 1, id);
        let mut child = Driver::start(&f, &gate, "--test-reversal", "overwrite");
        let _blocked = gate.reached(child.child.id());
        child.kill_and_reap();
        let gate = Gate::new("recovery-quarantined", None, 1, id);
        let mut recovery_child = Driver::start(&f, &gate, "--test-recovery", "revert");
        let _blocked = gate.reached(recovery_child.child.id());
        scan(&f, id, 0);
        recovery_child.kill_and_reap();
        scan(&f, id, 1);
        recovered(&f, id, "revert");
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
        assert!(fs::read_dir(f.path("dst")).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .as_bytes()
            .ends_with(b".recover")));
    }
    #[test]
    fn killed_settled_reversal_only_cleans_up() {
        let f = Fixture::new();
        reversal_fixture(&f, "overwrite");
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new("reversal-settled", None, 1, id);
        let mut child = Driver::start(&f, &gate, "--test-reversal", "overwrite");
        let _blocked = gate.reached(child.child.id());
        scan(&f, id, 0);
        child.kill_and_reap();
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
        scan(&f, id, 0);
        assert!(!journal(&f, id).exists());
        recovered(&f, id, "revert");
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
        assert!(f.path("original-staging").is_dir());
    }

    #[test]
    fn keep_accepts_interrupted_copy_without_removing_occupied_output() {
        for point in ["victim-staged", "part-written", "part-published"] {
            let f = Fixture::new();
            copy_fixture(&f);
            write(&f.path("dst/file"), b"OLD");
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new(point, None, 1, id);
            let mut child = Transfer::start(&f, &gate, copy_request(&f, id), false);
            let _blocked = gate.reached(child.pid);
            scan(&f, id, 0);
            child.kill_and_reap();
            scan(&f, id, 1);
            assert!(contains_bytes(
                &journal(&f, id).with_extension("staging"),
                b"OLD"
            ));
            write(&f.path("dst/external"), b"EXTERNAL");
            recovered(&f, id, "keep");
            assert_eq!(fs::read(f.path("dst/external")).unwrap(), b"EXTERNAL");
            if point == "part-published" {
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
            } else {
                assert!(!f.path("dst/file").exists());
            }
            assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
            assert!(!fs::read_dir(f.path("dst")).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .as_bytes()
                .ends_with(b".part")));
        }
    }
    #[test]
    fn killed_reversal_restaging_preserves_both_versions() {
        for point in ["victim-staged", "part-published"] {
            let f = Fixture::new();
            reversal_fixture(&f, "redo-overwrite");
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new(point, Some(f.path("dst/file")), 1, id);
            let mut child = Driver::start(&f, &gate, "--test-reversal", "redo-overwrite");
            let _blocked = gate.reached(child.child.id());
            scan(&f, id, 0);
            child.kill_and_reap();
            scan(&f, id, 1);
            retained(&f, id, "revert");
            assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
            assert!(contains_bytes(
                &journal(&f, id).with_extension("reversal"),
                b"OLD"
            ));
            assert!(contains_bytes(&f.path("original-staging"), b"OLD"));
            if point == "part-published" {
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
            }
        }
    }
    #[test]
    fn killed_unresolved_trash_mapping_is_manual_for_both_choices() {
        let f = Fixture::new();
        reversal_fixture(&f, "overwrite");
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new("reversal-observed", None, 1, id);
        let mut child = Driver::start(&f, &gate, "--test-reversal", "overwrite");
        let _blocked = gate.reached(child.child.id());
        scan(&f, id, 0);
        child.kill_and_reap();
        scan(&f, id, 1);
        // This occurrence can be either the still-pending GIO payload observation
        // or (on a filesystem without Trash) an already-resolved source step.
        let bytes = fs::read(journal(&f, id)).unwrap();
        let records: Vec<serde_json::Value> = bytes
            .split(|b| *b == 0)
            .filter(|s| s.starts_with(b"{"))
            .map(|s| serde_json::from_slice(s).unwrap())
            .collect();
        let unresolved = records.iter().any(|r| r["record"] == "TrashIntent")
            && !records.iter().any(|r| r["record"] == "TrashDone");
        if unresolved {
            retained(&f, id, "revert");
            retained(&f, id, "keep");
        } else {
            recovered(&f, id, "revert");
        }
        assert!(contains_bytes(&f.path("original-staging"), b"OLD"));
        if unresolved {
            assert!(contains_bytes(
                &journal(&f, id).with_extension("reversal"),
                b"NEW"
            ));
        }
    }

    #[test]
    fn true_cross_device_unlink_recovery_when_fixture_pair_available() {
        let (Some(source_root), Some(dest_root)) = (
            std::env::var_os("DRAKE_CRASH_SOURCE_ROOT"),
            std::env::var_os("DRAKE_CRASH_DEST_ROOT"),
        ) else {
            eprintln!("SKIP true cross-device: set DRAKE_CRASH_SOURCE_ROOT and DRAKE_CRASH_DEST_ROOT to disposable fixture roots");
            return;
        };
        let source_root = PathBuf::from(source_root);
        let dest_root = PathBuf::from(dest_root);
        assert!(source_root.is_absolute() && dest_root.is_absolute());
        assert_ne!(
            fs::metadata(&source_root).unwrap().dev(),
            fs::metadata(&dest_root).unwrap().dev(),
            "fixture pair must have distinct device IDs"
        );
        struct External(PathBuf);
        impl Drop for External {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    eprintln!("external fixture retained: {}", self.0.display());
                } else {
                    let _ = fs::remove_dir_all(&self.0);
                }
            }
        }
        let source = External(source_root.join(format!("drake-crash-{}", uuid::Uuid::new_v4())));
        let dest = External(dest_root.join(format!("drake-crash-{}", uuid::Uuid::new_v4())));
        let f = Fixture::new();
        let src = source.0.join("tree");
        move_fixture(&f, &src, &dest.0);
        let id = uuid::Uuid::new_v4();
        let gate = Gate::new("source-unlinked", Some(src.join("a")), 1, id);
        let mut child = Transfer::start(
            &f,
            &gate,
            request(id, JobKind::Move, vec![src.clone()], dest.0.clone()),
            false,
        );
        let _blocked = gate.reached(child.pid);
        scan(&f, id, 0);
        child.kill_and_reap();
        scan(&f, id, 1);
        write(&src.join("external"), b"EXTERNAL");
        recovered(&f, id, "revert");
        assert_eq!(fs::read(src.join("a")).unwrap(), b"A");
        assert_eq!(fs::read(src.join("b")).unwrap(), b"B");
        assert_eq!(
            fs::read(src.join(std::ffi::OsStr::from_bytes(b"raw-\xff"))).unwrap(),
            b"RAW"
        );
        assert_eq!(fs::read_link(src.join("link")).unwrap(), Path::new("a"));
        assert_eq!(fs::read(src.join("external")).unwrap(), b"EXTERNAL");
        assert!(!dest.0.join("tree").exists());
    }
    include!("lifecycle_cases.rs");
}
