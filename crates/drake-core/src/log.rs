//! Logging spine: a `tracing` subscriber that fans events into
//!
//! 1. a file at `$XDG_STATE_HOME/drake/{drake,draked}.log`,
//! 2. stderr (always for draked, with `--debug` for drake),
//! 3. the **active window's** bottom status bar (drake only — draked has
//!    no UI).
//!
//! Window-aware routing is the integral piece: every error/warning the
//! user causes in window N appears in window N's status bar, never in
//! some other window or in the daemon's stderr.
//!
//! ## Adding window context
//!
//! At the dispatcher (`WindowCore::dispatch`) we open a `tracing::span!`
//! carrying `window_id = self.window_id`. Any event emitted inside the
//! span — no matter how deep — inherits that field, and the status-bar
//! layer routes by it.
//!
//! ```ignore
//! let _span = tracing::info_span!("dispatch", window_id = self.window_id).entered();
//! tracing::warn!("trash failed: {e}");   // → window N's status bar
//! ```

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;

#[derive(Debug, Clone)]
pub struct StatusMsg {
    pub window_id: u32,
    pub level: tracing::Level,
    pub text: String,
}

pub struct StatusRouter {
    senders: Mutex<Vec<(u32, u64, async_channel::Sender<StatusMsg>)>>,
    next_token: std::sync::atomic::AtomicU64,
}

/// Names one `register` call, so `unregister` removes that sender and never a
/// later one registered under the same window id.
#[derive(Debug, Clone, Copy)]
pub struct StatusRegistration {
    window_id: u32,
    token: u64,
}

impl StatusRouter {
    fn new() -> Self {
        Self {
            senders: Mutex::new(Vec::new()),
            next_token: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn register(
        &self,
        window_id: u32,
    ) -> (async_channel::Receiver<StatusMsg>, StatusRegistration) {
        let (tx, rx) = async_channel::bounded(32);
        let token = self
            .next_token
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut g = self.senders.lock().unwrap();
        g.retain(|(id, _, _)| *id != window_id);
        g.push((window_id, token, tx));
        (rx, StatusRegistration { window_id, token })
    }

    pub fn unregister(&self, registration: StatusRegistration) {
        let mut g = self.senders.lock().unwrap();
        g.retain(|(id, token, _)| !(*id == registration.window_id && *token == registration.token));
    }

    fn route(&self, msg: StatusMsg) {
        let g = self.senders.lock().unwrap();
        if let Some((_, _, tx)) = g.iter().find(|(id, _, _)| *id == msg.window_id) {
            let _ = tx.try_send(msg);
        }
    }
}

static ROUTER: OnceLock<StatusRouter> = OnceLock::new();
pub fn router() -> &'static StatusRouter {
    ROUTER.get_or_init(StatusRouter::new)
}

pub struct StatusBarLayer;

impl<S> Layer<S> for StatusBarLayer
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        let level = *event.metadata().level();
        if level > tracing::Level::WARN {
            return;
        }

        let mut v = FieldGrabber::default();
        event.record(&mut v);
        if v.window_id.is_none() {
            if let Some(scope) = ctx.event_scope(event) {
                for span in scope.from_root() {
                    let ext = span.extensions();
                    if let Some(stored) = ext.get::<WindowIdStore>() {
                        v.window_id = Some(stored.0);
                    }
                }
            }
        }

        let (Some(window_id), Some(text)) = (v.window_id, v.message) else {
            return;
        };
        router().route(StatusMsg {
            window_id,
            level,
            text,
        });
    }

    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: Context<'_, S>,
    ) {
        let mut v = FieldGrabber::default();
        attrs.record(&mut v);
        if let Some(window_id) = v.window_id {
            if let Some(span) = ctx.span(id) {
                span.extensions_mut().insert(WindowIdStore(window_id));
            }
        }
    }
}

struct WindowIdStore(u32);

#[derive(Default)]
struct FieldGrabber {
    window_id: Option<u32>,
    message: Option<String>,
}

impl Visit for FieldGrabber {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "window_id" {
            self.window_id = u32::try_from(value).ok();
        }
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        if field.name() == "window_id" {
            self.window_id = u32::try_from(value).ok();
        }
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        }
    }
}

// ── Initialisation ───────────────────────────────────────────────────────────

fn log_dir() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME").map_or_else(
        |_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".local/state")
        },
        PathBuf::from,
    );
    let dir = base.join("drake");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type FileLayer<S> = tracing_subscriber::fmt::Layer<
    S,
    tracing_subscriber::fmt::format::DefaultFields,
    tracing_subscriber::fmt::format::Format,
    tracing_appender::non_blocking::NonBlocking,
>;

/// A log file in the state directory, written off the calling thread.
fn file_layer<S>(name: &str) -> (FileLayer<S>, tracing_appender::non_blocking::WorkerGuard) {
    let appender = tracing_appender::rolling::never(log_dir(), name);
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let layer = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(true);
    (layer, guard)
}

fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_env("DRAKE_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
}

/// Initialise tracing for the `drake` binary.
pub fn init_drake(debug: bool) -> tracing_appender::non_blocking::WorkerGuard {
    let (file_layer, guard) = file_layer("drake.log");

    // Detached launches have stdio at /dev/null; mirror only in foreground debug mode.
    let stderr_layer = debug.then(|| {
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_target(true)
    });

    let filter = filter();

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .with(StatusBarLayer)
        .with(PerfJsonLayer::from_env())
        .init();

    crate::perf::activate();
    guard
}

pub struct PerfJsonLayer {
    out: Mutex<std::io::LineWriter<std::fs::File>>,
}

impl PerfJsonLayer {
    fn from_env() -> Option<Self> {
        let path = std::env::var_os("DRAKE_PERF_JSON")?;
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            Ok(f) => Some(Self {
                out: Mutex::new(std::io::LineWriter::new(f)),
            }),
            Err(e) => {
                eprintln!(
                    "drake: DRAKE_PERF_JSON {}: {e}",
                    PathBuf::from(&path).display()
                );
                None
            }
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for PerfJsonLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        if event.metadata().target() != "drake::perf" {
            return;
        }
        let mut v = JsonFields(serde_json::Map::new());
        event.record(&mut v);
        v.0.insert(
            "t_wall_ns".into(),
            serde_json::Value::String(crate::perf::wall_ns().to_string()),
        );
        v.0.insert("pid".into(), serde_json::Value::from(std::process::id()));
        let line = serde_json::Value::Object(v.0).to_string();
        let mut out = self
            .out
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = std::io::Write::write_all(&mut *out, line.as_bytes());
        let _ = std::io::Write::write_all(&mut *out, b"\n");
    }
}

struct JsonFields(serde_json::Map<String, serde_json::Value>);

impl Visit for JsonFields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0
            .insert(field.name().into(), serde_json::Value::from(value));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0
            .insert(field.name().into(), serde_json::Value::from(value));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0
            .insert(field.name().into(), serde_json::Value::from(value));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0
            .insert(field.name().into(), serde_json::Value::from(value));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0
            .insert(field.name().into(), serde_json::Value::from(value));
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(
            field.name().into(),
            serde_json::Value::from(format!("{value:?}")),
        );
    }
}

pub fn init_draked() -> tracing_appender::non_blocking::WorkerGuard {
    let (file_layer, guard) = file_layer("draked.log");

    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(true);

    let filter = filter();

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .init();

    guard
}
