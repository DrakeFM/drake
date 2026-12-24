//! One Drake session: fixtures, the private environment, `draked` and one
//! `drake` window, and the validation-socket steps the suites build on.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::{
    array, exchange, monotonic, require, sway_tree, swaymsg, text, truthy, wait, wait_child,
    wait_until, window_rect, window_socket, with, Binaries, Error, Result, DEFAULT_WAIT,
};

/// A child process the run owns and stops in [`Run::stop`].
pub struct Process {
    /// The log name: output goes to `<root>/<name>.log` when the run spawned it.
    pub name: String,
    pub child: Child,
}

impl Process {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The exit status if the process has ended, without waiting.
    pub fn poll(&mut self) -> Result<Option<ExitStatus>> {
        Ok(self.child.try_wait()?)
    }

    /// Waits for the process to end; a [`Error::Timeout`] after `timeout`.
    pub fn wait(&mut self, timeout: Duration) -> Result<ExitStatus> {
        wait_child(&mut self.child, timeout)?.ok_or_else(|| {
            Error::Timeout(format!(
                "{} (pid {}) still running after {timeout:?}",
                self.name,
                self.pid()
            ))
        })
    }

    /// Sends `signal` (as `kill(2)` would).
    pub fn signal(&self, signal: rustix::process::Signal) -> Result<()> {
        rustix::process::kill_process(rustix::process::Pid::from_child(&self.child), signal)
            .map_err(|e| Error::Io(e.into()))
    }

    /// SIGTERM, up to 10 s to exit, then SIGKILL.
    pub fn terminate(&mut self) {
        if !matches!(self.poll(), Ok(None)) {
            return;
        }
        let _ = self.signal(rustix::process::Signal::TERM);
        if self.wait(Duration::from_secs(10)).is_err() {
            let _ = self.child.kill();
            let _ = self.wait(Duration::from_secs(10));
        }
    }
}

/// One Drake session under `root`.
///
/// `root` holds `runtime`, `config`, `data`, `cache` and `home` (the processes'
/// XDG directories and `HOME`), the fixture folders `A`, `B` and `destination`,
/// a fake zoxide, one log per process, `observations.json` with every
/// [`record`](Run::record), and the screenshots.
pub struct Run {
    pub root: PathBuf,
    /// The `drake` binary.
    pub binary: PathBuf,
    /// The `draked` binary; [`start`](Run::start) needs it.
    pub daemon_binary: Option<PathBuf>,
    /// Every process the run stops at the end, in start order.
    pub processes: Vec<Process>,
    /// The index in `processes` of the `drake` under test, once started.
    /// Replace it to test a restarted process.
    pub app: Option<usize>,
    /// Every event seen by [`inspect`](Run::inspect), in order.
    pub events: Vec<Value>,
    /// Every record so far, as written to `observations.json`.
    pub records: Vec<Value>,
    /// The last [`inspect`](Run::inspect) reply.
    pub last: Value,
    /// Fixture folders: `A` holds `file with spaces.txt`, `café.txt` and
    /// `plain.txt`; `B` holds `B-only.txt`; `destination` holds
    /// `destination-only.txt`.
    pub a: PathBuf,
    pub b: PathBuf,
    pub dest: PathBuf,
    /// The environment every spawned process gets; change it before spawning.
    pub env: BTreeMap<OsString, OsString>,
    /// The validation socket of test-hooks builds (`DRAKE_WAYLAND_TEST_SOCKET`).
    pub validation: PathBuf,
    /// The window socket of the window under test, once bound.
    pub wire: Option<PathBuf>,
    /// The fake zoxide (`DRAKE_TEST_ZOXIDE`) and its directory. It is driven by
    /// files beside it: `list` (printed by `query`), `delay` and `exit` (for
    /// `query`), `add_delay` and `add_exit` (for `add`); `add` appends each path
    /// to `add.log`. Renaming the binary away makes zoxide absent.
    pub zoxide_dir: PathBuf,
    pub zoxide: PathBuf,
}

impl Run {
    /// Creates the fixtures and the environment under `root`, an existing empty
    /// directory; starts nothing.
    pub fn new(root: &Path, binaries: &Binaries) -> Result<Self> {
        let private = |path: &Path| fs::DirBuilder::new().mode(0o700).create(path);
        for name in [
            "runtime",
            "config",
            "data",
            "cache",
            "home",
            "A",
            "B",
            "destination",
        ] {
            private(&root.join(name))?;
        }
        let (a, b, dest) = (root.join("A"), root.join("B"), root.join("destination"));
        for name in ["file with spaces.txt", "café.txt", "plain.txt"] {
            fs::write(a.join(name), "A fixture\n")?;
        }
        fs::write(b.join("B-only.txt"), "B fixture\n")?;
        fs::write(dest.join("destination-only.txt"), "Destination fixture\n")?;

        let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        let mut display = PathBuf::from(
            env.get(OsStr::new("WAYLAND_DISPLAY"))
                .cloned()
                .unwrap_or_else(|| "wayland-0".into()),
        );
        if !display.is_absolute() {
            let runtime = env.get(OsStr::new("XDG_RUNTIME_DIR")).ok_or_else(|| {
                Error::Assertion("XDG_RUNTIME_DIR is needed to find the display".into())
            })?;
            display = Path::new(runtime).join(display);
        }
        let validation = root.join("runtime").join("validation.sock");
        let zoxide_dir = root.join("zoxide-fake");
        private(&zoxide_dir)?;
        let zoxide = zoxide_dir.join("zoxide");
        fs::copy(&binaries.zoxide, &zoxide)?;
        fs::set_permissions(&zoxide, fs::Permissions::from_mode(0o755))?;
        for (key, value) in [
            ("WAYLAND_DISPLAY", display.into_os_string()),
            ("GDK_BACKEND", "wayland".into()),
            ("DRAKE_LOG", "debug".into()),
            ("HOME", root.join("home").into()),
            ("XDG_RUNTIME_DIR", root.join("runtime").into()),
            ("XDG_CONFIG_HOME", root.join("config").into()),
            ("XDG_DATA_HOME", root.join("data").into()),
            ("XDG_CACHE_HOME", root.join("cache").into()),
            ("DRAKE_WAYLAND_TEST_SOCKET", validation.clone().into()),
            ("DRAKE_TEST_ZOXIDE", zoxide.clone().into()),
        ] {
            env.insert(key.into(), value);
        }
        Ok(Run {
            root: root.to_path_buf(),
            binary: binaries.drake.clone(),
            daemon_binary: Some(binaries.draked.clone()),
            processes: Vec::new(),
            app: None,
            events: Vec::new(),
            records: Vec::new(),
            last: Value::Null,
            a,
            b,
            dest,
            env,
            validation,
            wire: None,
            zoxide_dir,
            zoxide,
        })
    }

    /// Sets (or with `None` removes) one variable of [`env`](Run::env).
    pub fn set_env(&mut self, key: &str, value: Option<&OsStr>) {
        match value {
            Some(value) => self.env.insert(key.into(), value.to_owned()),
            None => self.env.remove(OsStr::new(key)),
        };
    }

    /// The daemon's socket in the private runtime directory.
    pub fn daemon_socket(&self) -> PathBuf {
        self.root.join("runtime/drake/daemon.sock")
    }

    /// Starts `draked`, then one `drake --debug <A>` window, and waits until
    /// the window is mapped and lists `A`.
    pub fn start(&mut self) -> Result<()> {
        self.start_daemon()?;
        self.start_gui("gui")?;
        wait_until("first mapped file view", DEFAULT_WAIT, || {
            Ok(truthy(&self.inspect()?["mapped"]) && truthy(&self.last["paths"]))
        })?;
        let (title, pid) = (self.last["title"].clone(), self.app_pid()?);
        self.record("startup", json!({"title": title, "pid": pid}))
    }

    /// Starts `draked` and waits for its socket.
    pub fn start_daemon(&mut self) -> Result<()> {
        let daemon = self
            .daemon_binary
            .clone()
            .ok_or_else(|| Error::Assertion("no draked binary".into()))?;
        self.spawn([daemon.as_os_str()], "daemon")?;
        let socket = self.daemon_socket();
        wait_until("private daemon startup", DEFAULT_WAIT, || {
            Ok(socket.exists())
        })
    }

    /// Stops the running `draked` (SIGTERM, up to 10 s): the window keeps its
    /// socket, and closing the last window with jobs asks again, as without
    /// `draked`.
    pub fn stop_daemon(&mut self) -> Result<()> {
        let daemon = self
            .processes
            .iter_mut()
            .rev()
            .filter(|p| p.name == "daemon")
            .find_map(|p| matches!(p.poll(), Ok(None)).then_some(p))
            .ok_or_else(|| Error::Assertion("no running draked".into()))?;
        daemon.signal(rustix::process::Signal::TERM)?;
        let status = daemon.wait(Duration::from_secs(10))?;
        self.record("daemon-stopped", json!({"status": format!("{status:?}")}))
    }

    /// Starts `drake --debug <A>` as the app under test, logging to
    /// `<name>.log`, and waits for its validation and window sockets.
    pub fn start_gui(&mut self, name: &str) -> Result<()> {
        let a = self.a.clone();
        self.start_gui_with(name, &[a.as_os_str()])
    }

    /// Starts `drake --debug <args>` as the app under test, logging to
    /// `<name>.log`, and waits for its validation and window sockets.
    pub fn start_gui_with(&mut self, name: &str, args: &[&OsStr]) -> Result<()> {
        let binary = self.binary.clone();
        let mut argv = vec![binary.as_os_str(), OsStr::new("--debug")];
        argv.extend_from_slice(args);
        let index = self.spawn(argv, name)?;
        self.app = Some(index);
        let pid = self.app_pid()?;
        let (root, validation) = (self.root.clone(), self.validation.clone());
        let log = root.join(format!("{name}.log"));
        let wire = wait("real window sockets", DEFAULT_WAIT, || {
            let written = fs::read_to_string(&log).unwrap_or_default();
            if let Some(line) = crate::window_socket_failure(&written) {
                return Err(Error::Assertion(format!(
                    "drake runs without its window socket: {line}"
                )));
            }
            Ok(if validation.exists() {
                window_socket(&root, pid)?
            } else {
                None
            })
        })?;
        self.wire = Some(wire);
        Ok(())
    }

    /// Starts `argv` with [`env`](Run::env), stdout and stderr to
    /// `<root>/<name>.log`; returns its index in [`processes`](Run::processes).
    pub fn spawn<I, S>(&mut self, argv: I, name: &str) -> Result<usize>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let env = self.env.clone();
        self.spawn_with_env(argv, name, &env)
    }

    /// [`spawn`](Run::spawn) with another environment.
    pub fn spawn_with_env<I, S>(
        &mut self,
        argv: I,
        name: &str,
        env: &BTreeMap<OsString, OsString>,
    ) -> Result<usize>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut argv = argv.into_iter();
        let program = argv
            .next()
            .ok_or_else(|| Error::Assertion("empty argv".into()))?;
        let log = File::create(self.root.join(format!("{name}.log")))?;
        let child = Command::new(program)
            .args(argv)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        Ok(self.adopt(child, name))
    }

    /// Takes a process the suite started itself into the run, to be stopped
    /// with the others; returns its index.
    pub fn adopt(&mut self, child: Child, name: &str) -> usize {
        self.processes.push(Process {
            name: name.to_owned(),
            child,
        });
        self.processes.len() - 1
    }

    /// The `drake` under test.
    pub fn app(&mut self) -> Result<&mut Process> {
        let index = self
            .app
            .ok_or_else(|| Error::Assertion("drake was not started".into()))?;
        self.processes
            .get_mut(index)
            .ok_or_else(|| Error::Assertion("app index outside the processes".into()))
    }

    pub fn app_pid(&mut self) -> Result<u32> {
        Ok(self.app()?.pid())
    }

    /// Adds a record (`values`: a JSON object, or null) stamped with its name
    /// and the monotonic time, rewrites `observations.json` and prints it.
    pub fn record(&mut self, name: &str, values: Value) -> Result<()> {
        let mut record = json!({"name": name, "monotonic": monotonic()});
        if let Value::Object(values) = &values {
            for (key, value) in values {
                record[key] = value.clone();
            }
        }
        self.records.push(record);
        fs::write(
            self.root.join("observations.json"),
            serde_json::to_vec_pretty(&self.records)?,
        )?;
        let printed = if values.is_null() { json!({}) } else { values };
        println!("{name} {printed}");
        Ok(())
    }

    /// Sends `action` with `values` to the validation socket; a reply with an
    /// `error` fails the step.
    pub fn control(&mut self, action: &str, values: Value) -> Result<Value> {
        let request = with(values, "action", action.into())?;
        let result = exchange(&self.validation, &request)?;
        require(result.get("error").is_none(), &result)?;
        Ok(result)
    }

    /// The window's state; keeps it in [`last`](Run::last) and its new events
    /// in [`events`](Run::events).
    pub fn inspect(&mut self) -> Result<&Value> {
        self.last = self.control("inspect", Value::Null)?;
        if let Some(events) = self.last["events"].as_array() {
            self.events.extend(events.iter().cloned());
        }
        Ok(&self.last)
    }

    /// Sends command `op` with `values` to the window socket; returns the reply.
    pub fn command(&self, op: &str, values: Value) -> Result<Value> {
        let wire = self
            .wire
            .as_ref()
            .ok_or_else(|| Error::Assertion("no window socket".into()))?;
        exchange(wire, &with(values, "op", op.into())?)
    }

    /// The window's own id; its socket refuses commands for any other.
    pub fn window_id(&mut self) -> Result<Value> {
        Ok(self.inspect()?["keys"]["window_id"].clone())
    }

    /// Starts a job with [`command`](Run::command); returns its id.
    pub fn job(&self, op: &str, values: Value) -> Result<String> {
        let result = self.command(op, values)?;
        require(result["result"] == "job_started", &result)?;
        Ok(text(&result["id"], "job id")?.to_owned())
    }

    /// Starts a job with a command addressed to this window: `values` gets
    /// the window's id. Returns the job's id.
    pub fn window_job(&mut self, op: &str, values: Value) -> Result<String> {
        let window = self.window_id()?;
        self.job(op, with(values, "window_id", window)?)
    }

    /// Waits up to 45 s for the one terminal event of job `id`, checks its
    /// outcome, waits for the job and its row to go, records it, and returns
    /// the event.
    pub fn terminal(&mut self, id: &str, outcome: &str) -> Result<Value> {
        let event = wait(&format!("terminal {id}"), Duration::from_secs(45), || {
            self.inspect()?;
            let matches: Vec<&Value> = self.events.iter().filter(|e| e["id"] == id).collect();
            require(matches.len() <= 1, "duplicate terminal event")?;
            Ok(matches.first().map(|e| (*e).clone()))
        })?;
        require(event["result"]["outcome"] == outcome, &event)?;
        wait_until("job removed", DEFAULT_WAIT, || {
            Ok(!array(&self.inspect()?["jobs"], "jobs")?
                .iter()
                .any(|j| j["id"] == id))
        })?;
        require(
            !array(&self.last["rows"], "rows")?
                .iter()
                .any(|r| r["id"] == id),
            "terminal row retained",
        )?;
        let depth = self.last["history_depth"].clone();
        self.record(
            "terminal",
            json!({"id": id, "event": event, "history_depth": depth}),
        )?;
        Ok(event)
    }

    /// Navigates through the path bar and waits until the folder's rows are
    /// shown.
    pub fn goto(&mut self, path: &Path) -> Result<()> {
        self.goto_with(path, true, false)
    }

    /// Navigates through the path bar (`gui`) or the window socket, and waits
    /// until the folder is rendered and navigation history grew; `empty`: the
    /// folder has no rows, so a loaded empty listing is the end state.
    pub fn goto_with(&mut self, path: &Path, gui: bool, empty: bool) -> Result<()> {
        let previous_history = array(&self.inspect()?["nav_history"], "nav_history")?.len();
        let started = Instant::now();
        let target = path.to_string_lossy().into_owned();
        if gui {
            self.control("path", json!({"text": target}))?;
        } else {
            let window = self.window_id()?;
            require(
                self.command("navigate", json!({"window_id": window, "path": target}))?["result"]
                    == "ok",
                "IPC navigation failed",
            )?;
        }
        wait_until("rendered navigation", DEFAULT_WAIT, || {
            let state = self.inspect()?;
            Ok(state["snapshot"]["cwd"] == target.as_str()
                && state["model_path"] == target.as_str()
                && truthy(&state["model_loaded"])
                && (empty || truthy(&state["paths"]))
                && array(&state["nav_history"], "nav_history")?.len() > previous_history)
        })?;
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.record(
            "navigate",
            json!({"path": target, "gui": gui, "elapsed_ms": elapsed_ms}),
        )
    }

    /// Arms the test-hooks checkpoint `name`: the next job to reach it holds
    /// there until released.
    pub fn arm(&mut self, name: &str) -> Result<()> {
        self.control("arm", json!({"name": name})).map(drop)
    }

    /// Waits until a job holds at the armed checkpoint.
    pub fn reached(&mut self) -> Result<()> {
        wait_until("checkpoint reached", DEFAULT_WAIT, || {
            Ok(truthy(&self.inspect()?["gate"]["reached"]))
        })
    }

    /// Waits for the mapped jobs-bar row of running job `id`, checks whether it
    /// is a reversal and that the job has no terminal event yet; returns it.
    pub fn held_row(&mut self, id: &str, reversal: bool) -> Result<Value> {
        let row = wait("mapped running job row", DEFAULT_WAIT, || {
            self.inspect()?;
            Ok(array(&self.last["rows"], "rows")?
                .iter()
                .find(|r| r["id"] == id && truthy(&r["mapped"]))
                .cloned())
        })?;
        require(row["reversal"] == reversal, &row)?;
        require(
            !self.events.iter().any(|e| e["id"] == id),
            "premature terminal event",
        )?;
        Ok(row)
    }

    /// [`screenshot_sized`](Run::screenshot_sized) at 1600x680, or 700x520 for
    /// a name containing `failure`.
    pub fn screenshot(&mut self, name: &str) -> Result<()> {
        let (width, height) = if name.contains("failure") {
            (700, 520)
        } else {
            (1600, 680)
        };
        self.screenshot_sized(name, width, height)
    }

    /// Floats and resizes only this run's window to `width`x`height`, centred
    /// and focused, and waits for that allocation. A step that derives pointer
    /// coordinates from widget geometry sets the size first, so its clicks do
    /// not depend on the size the compositor would tile the window to.
    pub fn set_window_size(&mut self, width: u64, height: u64) -> Result<()> {
        let pid = self.app_pid()?;
        let criterion = format!("[pid={pid}]");
        let resize = format!("resize set width {width} px height {height} px");
        swaymsg(&[&criterion, "floating enable"])?;
        swaymsg(&[&criterion, &resize])?;
        swaymsg(&[&criterion, "move position center"])?;
        swaymsg(&[&criterion, "focus"])?;
        let allocated = wait_until(
            &format!("requested {width}x{height} window allocation"),
            DEFAULT_WAIT,
            || {
                let state = self.inspect()?;
                if state["width"] == width && state["height"] == height {
                    return Ok(true);
                }
                // The configure from entering floating mode can arrive after the
                // first resize. Reissue until the client has the requested size.
                swaymsg(&[&criterion, &resize])?;
                swaymsg(&[&criterion, "move position center"])?;
                Ok(false)
            },
        );
        if let Err(error) = allocated {
            let actual = [self.last["width"].clone(), self.last["height"].clone()];
            self.record(
                "allocation-failed",
                json!({"requested_size": [width, height], "actual_widget_size": actual}),
            )?;
            return Err(match error {
                Error::Timeout(description) => {
                    Error::Timeout(format!("{description}; actual {}x{}", actual[0], actual[1]))
                }
                other => other,
            });
        }
        Ok(())
    }

    /// [`set_window_size`](Run::set_window_size), then waits for two real GTK
    /// paints and captures the window's compositor rectangle with `grim` into
    /// `<root>/<name>.png`.
    pub fn screenshot_sized(&mut self, name: &str, width: u64, height: u64) -> Result<()> {
        let cwd = PathBuf::from(text(&self.inspect()?["snapshot"]["cwd"], "cwd")?);
        require(cwd.starts_with(&self.root), "screenshot outside fixture")?;
        self.set_window_size(width, height)?;
        let pid = self.app_pid()?;
        // Sway respects client minimum sizes for floating windows; capture and
        // report the actual dimensions rather than assuming the request.
        for _ in 0..2 {
            let before = self.control("paint", Value::Null)?["paint_count"]
                .as_u64()
                .unwrap_or(0);
            wait_until("real GTK after-paint", DEFAULT_WAIT, || {
                Ok(self.inspect()?["paint_count"].as_u64().unwrap_or(0) > before)
            })?;
        }
        let tree = sway_tree()?;
        let rect = window_rect(&tree, pid)
            .ok_or_else(|| Error::Assertion("own window absent from compositor".into()))?;
        let geometry = format!(
            "{},{} {}x{}",
            rect["x"], rect["y"], rect["width"], rect["height"]
        );
        let file = format!("{name}.png");
        let status = Command::new("grim")
            .args(["-g", &geometry])
            .arg(self.root.join(&file))
            .status()?;
        require(status.success(), format!("grim: {status}"))?;
        let actual = [self.last["width"].clone(), self.last["height"].clone()];
        self.record(
            "screenshot",
            json!({"file": file, "geometry": geometry, "requested_size": [width, height],
                   "actual_widget_size": actual}),
        )
    }

    /// Ends the session and keeps the evidence: releases a held checkpoint,
    /// cancels every job but reversals and waits up to 15 s for them to end,
    /// closes the window, then stops every process (SIGTERM, 10 s, SIGKILL)
    /// in reverse start order. Failures here are recorded, never raised.
    pub fn stop(&mut self) {
        let app_alive = self
            .app()
            .and_then(Process::poll)
            .is_ok_and(|status| status.is_none());
        if self.validation.exists() && app_alive {
            let held = self
                .inspect()
                .is_ok_and(|state| truthy(&state["gate"]["name"]));
            if held {
                let _ = self.control("release", Value::Null);
            }
            let cancelled = self.cancel_jobs();
            if cancelled.is_err() {
                let _ = self.record(
                    "cleanup-warning",
                    json!({"message": "job completion not confirmed; evidence retained"}),
                );
            }
            let _ = self.window_id().and_then(|id| {
                self.command("close_window", json!({"window_id": id}))?;
                self.app()?.wait(Duration::from_secs(10))
            });
        }
        for process in self.processes.iter_mut().rev() {
            process.terminate();
        }
    }

    fn cancel_jobs(&mut self) -> Result<()> {
        let jobs = array(&self.inspect()?["jobs"], "jobs")?.clone();
        let window = self.window_id()?;
        for job in jobs {
            if !truthy(&job["reversal"]) {
                self.command(
                    "cancel_job",
                    json!({"window_id": window, "id": job["id"].clone()}),
                )?;
            }
        }
        wait_until(
            "cleanup waits for job exit",
            Duration::from_secs(15),
            || Ok(!truthy(&self.inspect()?["jobs"])),
        )
    }
}
