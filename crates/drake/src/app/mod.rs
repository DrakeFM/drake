mod file_manager1;
mod imp;
pub mod presence;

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

    /// `drake [PATH]`: a path opens it in a fresh window. Without one, the
    /// window brings back the last window's panes and tabs when tab restore
    /// is on, no other Drake window is open and a layout is stored; otherwise
    /// it opens the last folder, or home. A launch by draked (`open_token`)
    /// always opens fresh. Every window gets the remembered size.
    pub fn dispatch_open(&self, path: Option<PathBuf>, by_daemon: bool, extra: Vec<PathBuf>) {
        let hold = self.hold();
        let app = self.clone();
        glib::spawn_future_local(async move {
            let _hold = hold;
            let may_restore = path.is_none() && !by_daemon;
            let stored = load_stored(may_restore).await;
            let (candidate, layout) = match path {
                Some(raw) => {
                    tracing::info!(path = %raw.display(), "startup: a path opens a fresh window");
                    (crate::core::path::absolutize(&raw), None)
                }
                None if by_daemon => {
                    tracing::info!("startup: draked opens a fresh window on home");
                    (crate::navigation::home_candidate(), None)
                }
                None => {
                    let restore_on = crate::config::get().tabs.restore;
                    if let Some(Err(why)) = &stored.layout {
                        tracing::warn!("startup: the stored tab layout is not used: {why}");
                    }
                    let (start, why) = crate::session::decide(
                        restore_on,
                        stored.other_window_open,
                        stored.layout,
                        stored.last_folder,
                        crate::navigation::home_candidate(),
                    );
                    match start {
                        crate::session::Start::Restore(layout) => {
                            tracing::info!(
                                ?why,
                                tabs = layout.tabs().count(),
                                secondary = layout.wants_secondary(),
                                "startup: the last window's tabs come back"
                            );
                            (
                                layout
                                    .primary
                                    .tabs
                                    .first()
                                    .map_or_else(crate::navigation::home_candidate, |t| {
                                        t.folder.path()
                                    }),
                                Some(layout),
                            )
                        }
                        crate::session::Start::Fresh(folder) => {
                            tracing::info!(?why, folder = %folder.display(), "startup: a fresh window opens");
                            (folder, None)
                        }
                    }
                }
            };
            let opening = if layout.is_some() {
                crate::window::Opening::Restore
            } else {
                crate::window::Opening::ColdOpen
            };
            let id = app.open_window(candidate, opening, None, stored.size, layout.as_ref());
            if !extra.is_empty() {
                let ignored = extra
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(", ");
                tracing::warn!(window_id = ?id, "ignored extra arguments: {ignored}");
            }
        });
    }

    /// Opens a fresh window on `path`, revealing `reveal`, with the
    /// remembered size; for "Show in folder" from other programs.
    pub async fn open_window_with(
        &self,
        path: PathBuf,
        reveal: Option<PathBuf>,
        startup_id: Option<&str>,
    ) -> Option<u32> {
        let size = load_stored(false).await.size;
        let opening = match reveal {
            Some(file) => crate::window::Opening::Reveal(file),
            None => crate::window::Opening::Navigate,
        };
        self.open_window(path, opening, startup_id, size, None)
    }

    fn open_window(
        &self,
        path: PathBuf,
        opening: crate::window::Opening,
        startup_id: Option<&str>,
        size: Option<crate::session::WindowSize>,
        layout: Option<&crate::session::Layout>,
    ) -> Option<u32> {
        if crate::core::stop::stopping() {
            tracing::info!(path = %path.display(), "app: stopping; window not opened");
            return None;
        }
        let id = crate::NEXT_WINDOW_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let win = {
            let _s = crate::perf::span("window-new");
            crate::window::DrakeWindow::new(&self.clone().upcast(), id, path, opening, layout)
        };
        if let Some(size) = size {
            tracing::debug!(
                window_id = id,
                width = size.width,
                height = size.height,
                maximized = size.maximized,
                "window: the remembered size applies"
            );
            win.set_default_size(size.width, size.height);
            if size.maximized {
                win.maximize();
            }
        }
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

/// What a window start reads from the UI database and the window lock.
struct Stored {
    size: Option<crate::session::WindowSize>,
    layout: Option<Result<crate::session::Layout, crate::session::Unusable>>,
    last_folder: Option<PathBuf>,
    other_window_open: bool,
}

/// The window size as this process knows it.
#[derive(Clone, Copy)]
enum KnownSize {
    /// Not read from the UI database yet.
    Unread,
    /// Read or saved: the size, or none stored.
    Known(Option<crate::session::WindowSize>),
}

thread_local! {
    static WINDOW_SIZE: std::cell::Cell<KnownSize> = const { std::cell::Cell::new(KnownSize::Unread) };
}

/// The size a closing window saves, for the next window of this process.
pub fn remember_window_size(size: crate::session::WindowSize) {
    WINDOW_SIZE.with(|s| s.set(KnownSize::Known(Some(size))));
}

/// Reads the window size, and with `layout` the stored layout, the last
/// folder and whether another Drake window is open, off the main loop. A
/// window size this process already knows is not read again.
async fn load_stored(layout: bool) -> Stored {
    use crate::session::{self, Layout, WindowSize};
    let known_size = WINDOW_SIZE.with(std::cell::Cell::get);
    if !layout {
        if let KnownSize::Known(size) = known_size {
            return Stored {
                size,
                layout: None,
                last_folder: None,
                other_window_open: false,
            };
        }
    }
    let read = crate::TOKIO.spawn(async move {
        let other_window_open = if layout {
            presence::other_window_open().await
        } else {
            false
        };
        let values = tokio::task::spawn_blocking(move || {
            let conn = match crate::db::open() {
                Ok(conn) => conn,
                Err(e) => {
                    tracing::warn!("startup: the UI database cannot be opened ({e}); nothing remembered applies");
                    return (None, None, None);
                }
            };
            let size = crate::db::ui_state_load(&conn, session::WINDOW_SIZE_KEY);
            if !layout {
                return (size, None, None);
            }
            (
                size,
                crate::db::ui_state_load(&conn, session::LAYOUT_KEY),
                crate::db::ui_state_load(&conn, session::LAST_FOLDER_KEY),
            )
        })
        .await
        .unwrap_or((None, None, None));
        (values, other_window_open)
    });
    let ((size, stored_layout, last_folder), other_window_open) =
        read.await.unwrap_or(((None, None, None), false));
    let size = size.and_then(|text| {
        let decoded = WindowSize::decode(&text);
        if decoded.is_none() {
            tracing::warn!(stored = %text, "startup: the stored window size is not used");
        }
        decoded
    });
    WINDOW_SIZE.with(|s| s.set(KnownSize::Known(size)));
    let last_folder = last_folder.and_then(|text| session::decode_folder(&text));
    tracing::debug!(size = ?size, layout_stored = stored_layout.is_some(), last_folder = ?last_folder,
        other_window_open, "startup: remembered state read");
    Stored {
        size,
        layout: stored_layout.map(|text| Layout::decode(&text)),
        last_folder,
        other_window_open,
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
