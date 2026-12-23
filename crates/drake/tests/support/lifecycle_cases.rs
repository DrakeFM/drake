// Included into `crash_cases.rs`'s `crash` module; uses its real binary and fixtures.
mod lifecycle {
    use super::*;
    use drake::core::{
        window_core::{self, WindowCore},
        Command as CoreCommand, CommandResult, Event as CoreEvent, JobResult,
    };
    use drake::ops::{
        jobs::JobMsg,
        transfer_helper::client::{ChildObservation, ClientFault, Lifecycle, TestControl},
    };
    use std::{cell::RefCell, io::Write, rc::Rc};

    fn await_one<T>(receiver: impl std::future::Future<Output = T>) -> T {
        drake::TOKIO
            .block_on(async { tokio::time::timeout(DEADLINE, receiver).await })
            .unwrap()
    }
    fn pidfd(pid: u32) -> rustix::fd::OwnedFd {
        rustix::process::pidfd_open(
            rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap(),
            rustix::process::PidfdFlags::empty(),
        )
        .unwrap()
    }

    struct Session {
        core: Rc<RefCell<WindowCore>>,
        finished: async_channel::Receiver<JobMsg>,
        lifecycle: tokio::sync::mpsc::UnboundedReceiver<Lifecycle>,
        events: tokio::sync::broadcast::Receiver<window_core::CoreEvent>,
        reaped: Option<tokio::sync::oneshot::Receiver<ExitStatus>>,
        release_reap: Option<tokio::sync::oneshot::Sender<()>>,
        status: Option<ExitStatus>,
        pid: u32,
        fd: rustix::fd::OwnedFd,
        id: uuid::Uuid,
        root: PathBuf,
        seen: Vec<Lifecycle>,
        folded: bool,
    }
    impl Session {
        fn start(
            f: &Fixture,
            gate: &Gate,
            peer: Option<&str>,
            fault: Option<ClientFault>,
            hold_reap: bool,
        ) -> Self {
            Self::start_env(f, gate, peer, fault, hold_reap, None)
        }
        fn start_with_notify(f: &Fixture, gate: &Gate, notify: &Path) -> Self {
            Self::start_env(f, gate, None, None, true, Some(notify))
        }
        fn start_env(
            f: &Fixture,
            gate: &Gate,
            peer: Option<&str>,
            fault: Option<ClientFault>,
            hold_reap: bool,
            notify: Option<&Path>,
        ) -> Self {
            let core = WindowCore::new(0, f.0.clone());
            let finished = core.borrow_mut().jobs.take_receiver().unwrap();
            let events = core.borrow().subscribe();
            let (spawned_tx, spawned_rx) = tokio::sync::oneshot::channel();
            let (reaped_tx, reaped_rx) = tokio::sync::oneshot::channel();
            let (events_tx, lifecycle) = tokio::sync::mpsc::unbounded_channel();
            let (release_reap, reap_gate) = if hold_reap {
                let (sender, receiver) = tokio::sync::oneshot::channel();
                (Some(sender), Some(receiver))
            } else {
                (None, None)
            };
            let mut env = gate.env(f);
            if let Some(peer) = peer {
                env.push(("DRAKE_TEST_PEER".into(), peer.into()));
            }
            if let Some(path) = notify {
                env.push((
                    "DRAKE_TEST_NOTIFY_SOCKET".into(),
                    path.as_os_str().to_owned(),
                ));
            }
            core.borrow_mut().jobs.set_test_child(
                exe(),
                env,
                ChildObservation {
                    spawned: spawned_tx,
                    reaped: reaped_tx,
                    control: TestControl {
                        events: Some(events_tx),
                        reap_gate,
                        fault,
                    },
                },
            );
            let result = window_core::dispatch(
                &core,
                CoreCommand::Copy {
                    sources: if peer == Some("no-start") {
                        vec![f.path("src/file"); 16_384]
                    } else {
                        vec![f.path("src/file"), f.path("src/second")]
                    },
                    destination: f.path("dst"),
                    conflict: drake::core::ConflictPolicy::Overwrite,
                    shelf: None,
                },
            );
            let CommandResult::JobStarted { id } = result else {
                panic!("expected JobStarted, got {result:?}")
            };
            let (pid, fd) = await_one(spawned_rx).unwrap();
            Self {
                core,
                finished,
                lifecycle,
                events,
                reaped: Some(reaped_rx),
                release_reap,
                status: None,
                pid,
                fd,
                id,
                root: f.0.clone(),
                seen: Vec::new(),
                folded: false,
            }
        }
        fn phase(&mut self, target: Lifecycle) {
            loop {
                let event = await_one(self.lifecycle.recv()).unwrap();
                self.seen.push(event);
                if event == target {
                    break;
                }
            }
        }
        fn held(&self) {
            assert!(self.core.borrow().jobs.get(self.id).is_some());
            assert!(drake::WRITE_LOCK.is_blocked(&[self.root.join("dst/file")]));
            assert!(
                self.finished.is_empty(),
                "terminal delivered before exit confirmation"
            );
            assert_eq!(self.core.borrow().undo.len(), 0);
            let unrelated = drake::WRITE_LOCK.try_guard(&[self.root.join("unrelated")]);
            assert!(unrelated.granted());
            assert!(matches!(
                window_core::dispatch(
                    &self.core,
                    CoreCommand::SetSelection {
                        window_id: 0,
                        paths: vec![self.root.join("unrelated")],
                        tab: None,
                    }
                ),
                CommandResult::Ok
            ));
            assert!(matches!(
                window_core::dispatch(
                    &self.core,
                    CoreCommand::Rename {
                        path: self.root.join("dst/file"),
                        new_name: "blocked".into(),
                    }
                ),
                CommandResult::Error { .. }
            ));
        }
        fn cancel(&self) {
            assert!(matches!(
                window_core::dispatch(
                    &self.core,
                    CoreCommand::CancelJob {
                        window_id: 0,
                        id: self.id,
                    }
                ),
                CommandResult::Text { .. }
            ));
        }
        fn release(&mut self) {
            if let Some(sender) = self.release_reap.take() {
                let _ = sender.send(());
            }
        }
        fn reap(&mut self) -> ExitStatus {
            if let Some(status) = self.status {
                return status;
            }
            let status = await_one(self.reaped.take().unwrap()).unwrap();
            self.status = Some(status);
            status
        }
        fn fold(&mut self) -> JobResult {
            let JobMsg::Finished {
                id,
                outcome,
                completion: _completion,
            } = await_one(self.finished.recv()).unwrap();
            assert_eq!(id, self.id);
            assert!(drake::WRITE_LOCK.is_blocked(&[self.root.join("dst/file")]));
            let result = window_core::handle_job_finished(&self.core, id, outcome).unwrap();
            assert!(!drake::WRITE_LOCK.is_blocked(&[self.root.join("dst/file")]));
            assert!(self.core.borrow().jobs.get(id).is_none());
            assert!(self.finished.is_empty());
            let mut terminals = 0;
            while let Ok(event) = self.events.try_recv() {
                if matches!(event.event, CoreEvent::JobFinished { id: got, .. } if got == id) {
                    terminals += 1;
                }
            }
            assert_eq!(terminals, 1);
            self.folded = true;
            result
        }
        fn count(&mut self, event: Lifecycle) -> usize {
            while let Ok(next) = self.lifecycle.try_recv() {
                self.seen.push(next);
            }
            self.seen.iter().filter(|got| **got == event).count()
        }
    }
    impl Drop for Session {
        fn drop(&mut self) {
            if self.status.is_none() {
                let _ = rustix::process::pidfd_send_signal(&self.fd, rustix::process::Signal::KILL);
            }
            self.release();
            if !self.folded {
                if let Ok(Ok(JobMsg::Finished {
                    id,
                    outcome,
                    completion: _completion,
                })) = drake::TOKIO
                    .block_on(async { tokio::time::timeout(DEADLINE, self.finished.recv()).await })
                {
                    window_core::handle_job_finished(&self.core, id, outcome);
                }
            }
            if let Some(receiver) = self.reaped.take() {
                let _ =
                    drake::TOKIO.block_on(async { tokio::time::timeout(DEADLINE, receiver).await });
            }
        }
    }
    fn fixture() -> Fixture {
        let f = Fixture::new();
        copy_fixture(&f);
        write(&f.path("src/second"), b"SECOND");
        write(&f.path("dst/file"), b"OLD");
        f
    }
    fn release(mut stream: UnixStream) {
        stream.write_all(b"C").unwrap();
    }
    fn failed(result: JobResult) -> String {
        match result {
            JobResult::Failed { message, .. } => message,
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn every_startup_error_keeps_ownership_until_reaped() {
        for fault in [
            ClientFault::MissingStdin,
            ClientFault::MissingStdout,
            ClientFault::StartWrite,
        ] {
            let f = fixture();
            let gate = Gate::new("unused", None, 1, uuid::Uuid::new_v4());
            let mut session = Session::start(&f, &gate, Some("ignore"), Some(fault), true);
            session.phase(Lifecycle::BeforeReap);
            session.held();
            assert_eq!(session.count(Lifecycle::KillSent), 1);
            session.release();
            let status = session.reap();
            assert!(status.signal() == Some(9) || status.code() == Some(91));
            assert!(failed(session.fold()).contains("transfer"));
            assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
        }
    }
    #[test]
    fn malformed_live_peer_is_stopped_before_failure_fold() {
        let f = fixture();
        let gate = Gate::new("peer-ready", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, Some("malformed"), None, true);
        release(gate.reached_job(session.pid, session.id));
        session.phase(Lifecycle::BeforeReap);
        session.held();
        assert_eq!(session.count(Lifecycle::KillSent), 1);
        session.release();
        assert_eq!(session.reap().signal(), Some(9));
        assert!(failed(session.fold()).contains("wire error"));
    }
    #[test]
    fn unexpected_exit_and_wait_error_are_not_early_completion() {
        let f = fixture();
        let gate = Gate::new("peer-ready", None, 1, uuid::Uuid::new_v4());
        let mut session =
            Session::start(&f, &gate, Some("exit"), Some(ClientFault::WaitOnce), true);
        release(gate.reached_job(session.pid, session.id));
        session.phase(Lifecycle::WaitError);
        session.held();
        let handle = session
            .core
            .borrow()
            .jobs
            .get(session.id)
            .unwrap()
            .progress
            .clone();
        assert!(handle.is_cancelled());
        assert!(handle.stop_diagnostic().unwrap().contains("Cannot confirm"));
        assert!(session
            .core
            .borrow()
            .jobs
            .summary()
            .contains("files remain locked"));
        session.release();
        assert_eq!(session.reap().code(), Some(17));
        failed(session.fold());
    }
    #[test]
    fn cancel_preserves_a_partially_consumed_frame() {
        let f = fixture();
        let gate = Gate::new("peer-fragment", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, Some("fragment"), None, false);
        let blocked = gate.reached_job(session.pid, session.id);
        session.phase(Lifecycle::ReadBytes(1));
        session.cancel();
        session.phase(Lifecycle::CancelSent);
        session.held();
        release(blocked);
        let progress = session
            .core
            .borrow()
            .jobs
            .get(session.id)
            .unwrap()
            .progress
            .clone();
        assert!(session.reap().success());
        assert!(matches!(session.fold(), JobResult::Cancelled));
        assert_eq!(progress.bytes(), 42);
        assert_eq!(progress.items(), 7);
        assert_eq!(session.count(Lifecycle::CancelSent), 1);
        assert_eq!(session.count(Lifecycle::KillSent), 0);
    }
    #[test]
    fn cancelled_event_is_not_terminal_while_peer_is_alive() {
        let f = fixture();
        let gate = Gate::new("peer-cancelled", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, Some("cancelled"), None, false);
        session.cancel();
        let blocked = gate.reached_job(session.pid, session.id);
        session.phase(Lifecycle::BeforeReap);
        session.held();
        release(blocked);
        assert!(session.reap().success());
        assert!(matches!(session.fold(), JobResult::Cancelled));
    }
    #[test]
    fn cancelled_peer_that_ignores_grace_is_killed_and_held_until_reaped() {
        let f = fixture();
        let gate = Gate::new("peer-cancelled", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, Some("cancelled"), None, true);
        session.cancel();
        // The peer emits Cancelled, then parks alive at peer-cancelled past the
        // grace window. Never released here: the client's deadline must kill it.
        let _blocked = gate.reached_job(session.pid, session.id);
        session.phase(Lifecycle::KillSent);
        session.held();
        assert_eq!(session.count(Lifecycle::KillSent), 1);
        session.release();
        assert_eq!(session.reap().signal(), Some(9));
        assert!(failed(session.fold()).contains("cleanly"));
    }
    #[test]
    fn deadline_survives_a_wait_error_after_cancelled() {
        let f = fixture();
        let gate = Gate::new("peer-cancelled", None, 1, uuid::Uuid::new_v4());
        let mut session =
            Session::start(&f, &gate, Some("cancelled"), Some(ClientFault::WaitOnce), true);
        session.cancel();
        // A wait error on the Cancelled path must not disarm the deadline.
        let _blocked = gate.reached_job(session.pid, session.id);
        session.phase(Lifecycle::WaitError);
        session.phase(Lifecycle::KillSent);
        session.held();
        assert_eq!(session.count(Lifecycle::KillSent), 1);
        session.release();
        assert_eq!(session.reap().signal(), Some(9));
        assert!(failed(session.fold()).contains("cleanly"));
    }
    #[test]
    fn cancelled_just_before_grace_end_is_clean() {
        let f = fixture();
        let gate = Gate::new("peer-cancel-received", None, 1, uuid::Uuid::new_v4());
        let mut session =
            Session::start(&f, &gate, Some("cancelled-slow-exit"), None, false);
        let cancelled_at = std::time::Instant::now();
        session.cancel();
        let blocked = gate.reached_job(session.pid, session.id);
        // Report Cancelled 200 ms before the grace ends; the exit takes 500 ms more.
        let report_at = cancelled_at
            + drake::tuning::jobs::CANCEL_GRACE.saturating_sub(std::time::Duration::from_millis(200));
        std::thread::sleep(report_at.saturating_duration_since(std::time::Instant::now()));
        release(blocked);
        assert!(session.reap().success());
        assert!(matches!(session.fold(), JobResult::Cancelled), "a clean cancel");
    }
    #[test]
    fn unsolicited_cancelled_fails_independently_of_the_kill_race() {
        let f = fixture();
        // Inactive gate: the peer never parks, so it exits on its own and the
        // immediate kill may lose the race against that clean exit. No cancel()
        // is requested. The anomaly, not the race, must decide the outcome.
        let gate = Gate::new("unused", None, 1, uuid::Uuid::new_v4());
        let mut session =
            Session::start(&f, &gate, Some("cancelled-unsolicited"), None, false);
        let _ = session.reap();
        assert!(failed(session.fold()).contains("never requested"));
    }
    #[test]
    fn retained_cleanup_cannot_be_reported_as_safe_cancel() {
        let f = fixture();
        let gate = Gate::new("unused", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, Some("retained"), None, false);
        session.cancel();
        assert!(session.reap().success());
        assert!(failed(session.fold()).contains("recovery"));
    }
    #[test]
    fn ignored_cancel_uses_one_grace_and_retains_lock_through_reap() {
        for closed in [false, true] {
            let f = fixture();
            let gate = Gate::new("peer-ready", None, 1, uuid::Uuid::new_v4());
            let mut session = Session::start(&f, &gate, Some("ignore"), None, true);
            release(gate.reached_job(session.pid, session.id));
            if closed {
                session.core.borrow_mut().jobs.close_test_cancel(session.id);
            } else {
                for _ in 0..3 {
                    session.cancel();
                }
            }
            session.phase(Lifecycle::CancelSent);
            session.held();
            session.phase(Lifecycle::BeforeReap);
            session.held();
            assert_eq!(session.count(Lifecycle::CancelSent), 1);
            assert_eq!(session.count(Lifecycle::KillSent), 1);
            session.release();
            assert_eq!(session.reap().signal(), Some(9));
            assert!(failed(session.fold()).contains("interrupted"));
        }
    }
    #[test]
    fn committed_replacement_rolls_back_before_cooperative_cancel_finishes() {
        let f = fixture();
        let gate = Gate::new(
            "leaf-committed",
            Some(f.path("src/file")),
            1,
            uuid::Uuid::new_v4(),
        );
        let notify = Gate::new("unused", None, 1, uuid::Uuid::new_v4());
        // Add the notification socket to the real child's isolated environment.
        let mut session = Session::start_with_notify(&f, &gate, &notify.socket);
        let blocked = gate.reached_job(session.pid, session.id);
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
        scan(&f, session.id, 0);
        session.cancel();
        session.phase(Lifecycle::CancelSent);
        notify_event(&notify, "cancel-received", session.pid);
        session.held();
        release(blocked);
        session.phase(Lifecycle::BeforeReap);
        session.held();
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
        assert!(!f.path("dst/second").exists());
        session.release();
        assert!(session.reap().success());
        assert!(matches!(session.fold(), JobResult::Cancelled));
        scan(&f, session.id, 0);
        assert!(!journal(&f, session.id).exists());
    }
    /// Every termination signal, to the real child only (as a session stop
    /// delivers it before the parent's own stop has run).
    fn terminate_all(session: &Session) {
        for signal in [
            rustix::process::Signal::TERM,
            rustix::process::Signal::INT,
            rustix::process::Signal::HUP,
        ] {
            rustix::process::pidfd_send_signal(&session.fd, signal).unwrap();
        }
        std::thread::sleep(Duration::from_millis(300));
        let stat = fs::read_to_string(format!("/proc/{}/stat", session.pid)).unwrap();
        let state = stat.rsplit_once(')').unwrap().1.trim_start().chars().next();
        assert!(matches!(state, Some(s) if s != 'Z'), "the child died of a termination signal");
    }
    #[test]
    fn termination_signals_leave_a_running_transfer_to_its_parent() {
        // Held after its first committed leaf: signalled, it keeps running and
        // reports nothing; the parent's later cancel is the solicited one and
        // rolls back cleanly, never "a cancellation that was never requested".
        let f = fixture();
        let gate = Gate::new(
            "leaf-committed",
            Some(f.path("src/file")),
            1,
            uuid::Uuid::new_v4(),
        );
        let notify = Gate::new("unused", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start_with_notify(&f, &gate, &notify.socket);
        let blocked = gate.reached_job(session.pid, session.id);
        terminate_all(&session);
        session.held();
        session.cancel();
        session.phase(Lifecycle::CancelSent);
        notify_event(&notify, "cancel-received", session.pid);
        release(blocked);
        session.phase(Lifecycle::BeforeReap);
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
        assert!(!f.path("dst/second").exists());
        session.release();
        assert!(session.reap().success());
        assert!(matches!(session.fold(), JobResult::Cancelled));
        assert_eq!(session.count(Lifecycle::KillSent), 0);
        assert!(!journal(&f, session.id).exists());
    }
    #[test]
    fn termination_signals_keep_a_done_transfer_waiting_for_its_ack() {
        // Done and parked on the Ack: signalled, it neither exits early nor
        // abandons the Ack, so the parent's fold still removes the journal.
        let f = fixture();
        let gate = Gate::new("transfer-done", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, None, None, false);
        let blocked = gate.reached_job(session.pid, session.id);
        terminate_all(&session);
        assert!(matches!(session.fold(), JobResult::Ok));
        release(blocked);
        assert!(session.reap().success());
        assert!(!journal(&f, session.id).exists());
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
    }
    #[test]
    fn done_folds_history_before_ack_without_waiting_for_exit() {
        let f = fixture();
        let gate = Gate::new("transfer-done", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, None, None, false);
        let blocked = gate.reached_job(session.pid, session.id);
        scan(&f, session.id, 0);
        assert!(journal(&f, session.id).exists());
        assert!(matches!(session.fold(), JobResult::Ok));
        assert_eq!(session.core.borrow().undo.len(), 1);
        release(blocked);
        assert!(session.reap().success());
        assert!(!journal(&f, session.id).exists());
        assert!(journal(&f, session.id).with_extension("staging").exists());
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
    }

    #[test]
    fn real_parent_loss_cancels_work_or_preserves_unacked_commit() {
        for point in ["leaf-committed", "transfer-done"] {
            let f = fixture();
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new(point, None, 1, id);
            let notify = Gate::new("unused", None, 1, id);
            let output = f.path("parent.stdout");
            let child = Command::new(exe())
                .args(["--test-parent", "loss"])
                .arg(&f.0)
                .arg(id.to_string())
                .envs(gate.env(&f))
                .env("DRAKE_TEST_NOTIFY_SOCKET", &notify.socket)
                .stdout(Stdio::from(fs::File::create(&output).unwrap()))
                .stderr(Stdio::from(
                    fs::File::create(output.with_extension("stderr")).unwrap(),
                ))
                .spawn()
                .unwrap();
            let mut parent = Driver {
                child,
                output,
                done: false,
            };
            let end = Instant::now() + DEADLINE;
            let (stream, pid) = loop {
                match gate.listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_read_timeout(Some(DEADLINE)).unwrap();
                        let mut line = String::new();
                        BufReader::new(&stream).read_line(&mut line).unwrap();
                        let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(event["checkpoint"], point);
                        assert_eq!(event["job"], id.to_string());
                        break (
                            stream,
                            u32::try_from(event["pid"].as_u64().unwrap()).unwrap(),
                        );
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < end =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    other => panic!("parent child checkpoint: {other:?}"),
                }
            };
            struct Orphan(rustix::fd::OwnedFd);
            impl Drop for Orphan {
                fn drop(&mut self) {
                    let _ =
                        rustix::process::pidfd_send_signal(&self.0, rustix::process::Signal::KILL);
                }
            }
            let _orphan = Orphan(pidfd(pid));
            scan(&f, id, 0);
            parent.kill_and_reap();
            notify_event(&notify, "parent-closed", pid);
            release(stream);
            let end = Instant::now() + DEADLINE;
            loop {
                let state = fs::read_to_string(format!("/proc/{pid}/stat"));
                let exited = match state {
                    Ok(stat) => stat
                        .rsplit_once(") ")
                        .is_some_and(|(_, rest)| rest.starts_with('Z')),
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                };
                if exited {
                    break;
                }
                assert!(Instant::now() < end, "orphan child did not exit");
                std::thread::sleep(Duration::from_millis(10));
            }
            if point == "leaf-committed" {
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
                assert!(!f.path("dst/second").exists());
                scan(&f, id, 0);
                assert!(!journal(&f, id).exists());
            } else {
                scan(&f, id, 1);
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
                recovered(&f, id, "revert");
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
                assert!(!f.path("dst/second").exists());
            }
            assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
        }
    }
    /// A transfer handed over to a holder process (as to `draked`), which is
    /// then killed. Held after its first leaf and the holder killed first, the
    /// helper sees its input end and rolls back (`parent-closed`). Released
    /// after its last leaf, it reports `Done` to the holder, which never
    /// acknowledges and is killed: the helper keeps its journal and recovery
    /// offers it, exactly as for a dead window.
    #[test]
    fn a_killed_holder_of_a_handed_over_transfer_recovers_as_a_dead_window() {
        use drake::ops::transfer_helper::client;
        for (occurrence, before_ack) in [(1, false), (2, true)] {
            let f = fixture();
            let id = uuid::Uuid::new_v4();
            let gate = Gate::new("leaf-committed", None, occurrence, id);
            let (cancel, cancel_rx) = tokio::sync::mpsc::unbounded_channel();
            let (detach, detach_rx) = tokio::sync::oneshot::channel();
            let request = client::TransferRequest {
                id,
                kind: drake::core::JobKind::Copy,
                sources: vec![f.path("src/file"), f.path("src/second")],
                dest: f.path("dst"),
                conflict: drake::core::ConflictPolicy::Overwrite,
                cohort: None,
            };
            let task = drake::TOKIO.spawn(client::run_with_exe_detachable(
                exe(),
                gate.env(&f),
                request,
                Arc::new(drake::ops::transfer::Progress::new()),
                cancel_rx,
                detach_rx,
            ));
            let end = Instant::now() + DEADLINE;
            let (stream, pid) = loop {
                match gate.listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_read_timeout(Some(DEADLINE)).unwrap();
                        let mut line = String::new();
                        BufReader::new(&stream).read_line(&mut line).unwrap();
                        let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(event["occurrence"], occurrence);
                        break (
                            stream,
                            u32::try_from(event["pid"].as_u64().unwrap()).unwrap(),
                        );
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < end =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    other => panic!("leaf {occurrence}: {other:?}"),
                }
            };
            let asked = detach.send(());
            let (result, _) = await_one(task).unwrap();
            assert!(
                asked.is_ok(),
                "leaf {occurrence}: the pump ended before the detach: {result:?}"
            );
            let client::TransferResult::Detached(detached) = result else {
                panic!("leaf {occurrence}: expected a detach, got {result:?}");
            };
            assert_eq!(detached.parts.pid(), Some(pid));
            // The holder keeps the helper's input and output open, as draked
            // does, and never reads or acknowledges.
            let fds = detached.parts.fds();
            let mut holder = Command::new("sleep")
                .arg("600")
                .stdin(Stdio::from(fds.stdout.try_clone_to_owned().unwrap()))
                .stdout(Stdio::from(fds.stdin.try_clone_to_owned().unwrap()))
                .spawn()
                .unwrap();
            detached.release();
            drop(cancel);
            if before_ack {
                release(stream);
                let end = Instant::now() + DEADLINE;
                while !fs::read(journal(&f, id)).is_ok_and(|raw| raw.ends_with(b"done\0\0")) {
                    assert!(Instant::now() < end, "the helper never recorded done");
                    std::thread::sleep(Duration::from_millis(10));
                }
                holder.kill().unwrap();
                holder.wait().unwrap();
            } else {
                holder.kill().unwrap();
                holder.wait().unwrap();
                release(stream);
            }
            let end = Instant::now() + DEADLINE;
            loop {
                let exited = match fs::read_to_string(format!("/proc/{pid}/stat")) {
                    Ok(stat) => stat
                        .rsplit_once(") ")
                        .is_some_and(|(_, rest)| rest.starts_with('Z')),
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                };
                if exited {
                    break;
                }
                assert!(
                    Instant::now() < end,
                    "leaf {occurrence}: the helper did not exit"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            if before_ack {
                scan(&f, id, 1);
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"NEW");
                recovered(&f, id, "revert");
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
                assert!(!f.path("dst/second").exists());
            } else {
                assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
                assert!(!f.path("dst/second").exists());
                scan(&f, id, 0);
                assert!(!journal(&f, id).exists());
            }
            assert_eq!(fs::read(f.path("src/file")).unwrap(), b"NEW");
        }
    }

    #[test]
    fn lost_window_releases_scopes_only_after_worker_exit() {
        let f = fixture();
        let gate = Gate::new("peer-ready", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, Some("ignore"), None, true);
        release(gate.reached_job(session.pid, session.id));
        session.finished.close();
        // Destroy the owning core, as the GUI's weak job pump does on close.
        session.core = WindowCore::new(1, f.0.clone());
        session.folded = true;
        session.phase(Lifecycle::BeforeReap);
        assert!(drake::WRITE_LOCK.is_blocked(&[f.path("dst/file")]));
        assert_eq!(session.count(Lifecycle::OwnershipReleased), 0);
        session.release();
        assert_eq!(session.reap().signal(), Some(9));
        session.phase(Lifecycle::OwnershipReleased);
        assert!(!drake::WRITE_LOCK.is_blocked(&[f.path("dst/file")]));
    }
    #[test]
    fn discarded_success_releases_scope_but_never_acknowledges() {
        let f = fixture();
        let gate = Gate::new("transfer-done", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, None, None, false);
        let blocked = gate.reached_job(session.pid, session.id);
        let msg = await_one(session.finished.recv()).unwrap();
        assert!(drake::WRITE_LOCK.is_blocked(&[f.path("dst/file")]));
        assert_eq!(session.core.borrow().undo.len(), 0);
        session.finished.close();
        session.core = WindowCore::new(1, f.0.clone());
        session.folded = true;
        drop(msg);
        session.phase(Lifecycle::OwnershipReleased);
        assert!(!drake::WRITE_LOCK.is_blocked(&[f.path("dst/file")]));
        release(blocked);
        assert!(session.reap().success());
        scan(&f, session.id, 1);
        recovered(&f, session.id, "revert");
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
        assert!(!f.path("dst/second").exists());
    }
    #[test]
    fn cancellation_can_stop_a_blocked_start_write() {
        let f = fixture();
        let gate = Gate::new("peer-before-start", None, 1, uuid::Uuid::new_v4());
        let mut session = Session::start(&f, &gate, Some("no-start"), None, true);
        let _blocked = gate.reached_job(session.pid, session.id);
        session.cancel();
        session.phase(Lifecycle::BeforeReap);
        session.held();
        assert_eq!(session.count(Lifecycle::KillSent), 1);
        assert_eq!(session.count(Lifecycle::CancelSent), 0); // Start is incomplete.
        session.release();
        assert_eq!(session.reap().signal(), Some(9));
        assert!(failed(session.fold()).contains("Start write"));
        assert_eq!(fs::read(f.path("dst/file")).unwrap(), b"OLD");
    }
}
