mod file_manager1;
mod imp;

use gtk4::glib;
use gtk4::prelude::*;
use std::path::PathBuf;

glib::wrapper! {
    pub struct DrakeApp(ObjectSubclass<imp::DrakeApp>)
        @extends gtk4::Application, gio::Application,
        @implements gio::ActionGroup, gio::ActionMap;
}

use gtk4::gio;

thread_local! {
    static STARTUP_WARNINGS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

const HOLD_MARGIN: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
pub enum StopCause {
    Signal(i32),
}

impl std::fmt::Display for StopCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StopCause::Signal(s) => f.write_str(crate::core::stop::signal_name(*s)),
        }
    }
}

pub fn stash_startup_warnings(warnings: Vec<String>) {
    if !warnings.is_empty() {
        STARTUP_WARNINGS.with(|w| w.borrow_mut().extend(warnings));
    }
}

impl Default for DrakeApp {
    fn default() -> Self {
        Self::new()
    }
}

impl DrakeApp {
    pub fn new() -> Self {
        glib::Object::builder()
            .property("application-id", "org.drake.Drake")
            .property(
                "flags",
                gio::ApplicationFlags::NON_UNIQUE | gio::ApplicationFlags::HANDLES_COMMAND_LINE,
            )
            .build()
    }

    pub fn dispatch_open(&self, path: Option<PathBuf>) -> Option<u32> {
        let candidate = match path {
            Some(raw) => crate::core::path::absolutize(&raw),
            None => crate::navigation::home_candidate(),
        };
        self.open_window(candidate, None, None, true)
    }

    pub fn open_window_with(
        &self,
        path: PathBuf,
        reveal: Option<PathBuf>,
        startup_id: Option<&str>,
    ) -> Option<u32> {
        self.open_window(path, reveal, startup_id, false)
    }

    fn open_window(
        &self,
        path: PathBuf,
        reveal: Option<PathBuf>,
        startup_id: Option<&str>,
        cold_open: bool,
    ) -> Option<u32> {
        if crate::core::stop::stopping() {
            tracing::info!(path = %path.display(), "app: stopping; window not opened");
            return None;
        }
        let id = crate::NEXT_WINDOW_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let win = {
            let _s = crate::perf::span("window-new");
            crate::window::DrakeWindow::new(&self.clone().upcast(), id, path, reveal, cold_open)
        };
        crate::perf::mark_once("window-built");
        if let Some(token) = startup_id {
            win.set_startup_id(token);
        }
        let present_started = glib::monotonic_time();
        {
            let _s = crate::perf::span("window-present");
            win.present();
        }
        if crate::perf::enabled() && !crate::perf::seen("first-frame-chrome") {
            crate::window::latency::measure(&win, present_started, |t| {
                crate::perf::mark_once_ago(
                    "first-frame-chrome",
                    crate::window::latency::ago(t.as_ref()),
                );
                if let Some(t) = t {
                    tracing::debug!(
                        target: "drake::perf",
                        layout_ms = t.layout_ms, paint_ms = t.paint_ms,
                        present_ms = t.present_ms, wait_ms = t.wait_ms,
                        "perf: first frame (chrome) timings"
                    );
                }
            });
        }
        #[cfg(feature = "test-hooks")]
        win.start_validation();
        for msg in STARTUP_WARNINGS.with(|w| std::mem::take(&mut *w.borrow_mut())) {
            win.show_status_message(&msg, tracing::Level::WARN);
        }
        win.prompt_job_recovery_once();
        // DRAKE_POPUP_DEMO shows every popup variant, for smoke tests of the substrate.
        #[cfg(feature = "test-hooks")]
        if std::env::var_os("DRAKE_POPUP_DEMO").is_some() {
            crate::window::popup::present_demo(&win);
        }
        Some(id)
    }

    pub fn install_stop_signals(&self) {
        let (tx, rx) = async_channel::unbounded();
        if let Err(e) = crate::core::stop::forward_termination(tx) {
            tracing::warn!("stop: cannot handle termination signals ({e}); they end Drake without a graceful stop");
            return;
        }
        let app = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(signal) = rx.recv().await {
                let Some(app) = app.upgrade() else { break };
                app.stop(StopCause::Signal(signal));
            }
        });
    }

    pub fn stop(&self, cause: StopCause) {
        if !crate::core::stop::begin() {
            tracing::info!(cause = %cause, "app: stop already in progress");
            return;
        }
        let windows: Vec<crate::window::DrakeWindow> = self
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast().ok())
            .collect();
        tracing::info!(
            cause = %cause,
            windows = windows.len(),
            parked = crate::window::parked_cores(),
            live_workers = crate::ops::jobs::live_workers(),
            "app: stop"
        );
        for win in windows {
            win.close_cancelling_jobs();
        }
        if !self.hold_for_jobs() {
            let app = self.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(app) = app.upgrade() {
                    tracing::info!("app: stopped; quitting");
                    app.quit();
                }
            });
        }
    }

    pub fn hold_for_jobs(&self) -> bool {
        thread_local! {
            static HOLDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        fn pending() -> bool {
            crate::ops::jobs::live_workers() > 0 || crate::window::parked_cores() > 0
        }
        if HOLDING.with(std::cell::Cell::get) {
            return true;
        }
        if !pending() {
            return false;
        }
        HOLDING.with(|h| h.set(true));
        tracing::info!(
            workers = crate::ops::jobs::live_workers(),
            parked = crate::window::parked_cores(),
            "app: holding for the jobs of closed windows"
        );
        let hold = self.hold();
        let app = self.downgrade();
        glib::spawn_future_local(async move {
            let _hold = hold;
            use crate::ops::reversal_helper::client;
            let mut deadlines = client::ShutdownDeadlines::default();
            let mut bound: Option<std::time::Instant> = None;
            while pending() {
                let now = std::time::Instant::now();
                let windowless = app.upgrade().is_none_or(|a| a.windows().is_empty());
                let grace = crate::config::get().jobs.shutdown_grace();
                let due = deadlines.observe(
                    windowless,
                    now,
                    grace,
                    crate::ops::jobs::live_workers_from,
                    client::shutdown_cohort,
                );
                for mark in due {
                    client::kill_for_shutdown(mark);
                }
                if windowless {
                    let end = *bound.get_or_insert_with(|| {
                        now + grace + crate::tuning::jobs::SHUTDOWN_REAP_GRACE + HOLD_MARGIN
                    });
                    if now >= end && crate::ops::jobs::live_workers() == 0 {
                        tracing::warn!(
                            parked = crate::window::parked_cores(),
                            "app: shutdown bound passed; the remaining jobs are left to recovery at the next start"
                        );
                        break;
                    }
                } else {
                    bound = None;
                }
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
            }
            tracing::info!("app: jobs of closed windows ended; releasing hold");
            HOLDING.with(|h| h.set(false));
            if crate::core::stop::stopping() {
                if let Some(app) = app.upgrade() {
                    tracing::info!("app: stopped; quitting");
                    app.quit();
                }
            }
        });
        true
    }
}

static OPEN_TOKEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_open_token(token: String) {
    if let Ok(mut slot) = OPEN_TOKEN.lock() {
        *slot = Some(token);
    }
}

pub fn take_open_token() -> Option<String> {
    OPEN_TOKEN.lock().ok().and_then(|mut slot| slot.take())
}
