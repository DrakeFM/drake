use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const T0_WALL_ENV: &str = "DRAKE_PERF_T0_WALL";

static START: OnceLock<Instant> = OnceLock::new();
static LAUNCH_TO_START_US: OnceLock<Option<u64>> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
static ACTIVATED: AtomicBool = AtomicBool::new(false);
static MIN_US: AtomicU64 = AtomicU64::new(0);
static EARLY: Mutex<Vec<(&'static str, Duration)>> = Mutex::new(Vec::new());

/// The mark name that quits the process, and the quit callback.
type ExitHook = (String, Box<dyn Fn()>);

thread_local! {
    static RING: RefCell<VecDeque<Closed>> = const { RefCell::new(VecDeque::new()) };
    static SUMS: RefCell<Vec<(&'static str, u64, Duration)>> = const { RefCell::new(Vec::new()) };
    static EXIT_HOOK: RefCell<Option<ExitHook>> = const { RefCell::new(None) };
    static ONCE_SEEN: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug)]
pub struct Closed {
    pub label: &'static str,
    pub start: Instant,
    pub dur: Duration,
    pub depth: u32,
}

pub fn init() {
    let now = Instant::now();
    if START.set(now).is_err() {
        return;
    }
    let launch = std::env::var(T0_WALL_ENV)
        .ok()
        .and_then(|s| s.parse::<u128>().ok())
        .and_then(|t0| wall_ns().checked_sub(t0))
        .and_then(|ns| u64::try_from(ns / 1000).ok());
    let _ = LAUNCH_TO_START_US.set(launch);
    mark("main");
}

pub fn activate() {
    let on = tracing::enabled!(target: "drake::perf", tracing::Level::DEBUG);
    ENABLED.store(on, Ordering::Relaxed);
    let min_ms = std::env::var("DRAKE_PERF_MIN_MS")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(crate::tuning::perf::SPAN_REPORT_MS);
    MIN_US.store(
        Duration::try_from_secs_f64(min_ms / 1000.0).map_or(u64::MAX, micros),
        Ordering::Relaxed,
    );
    ACTIVATED.store(true, Ordering::Relaxed);
    let early = std::mem::take(
        &mut *EARLY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    if on {
        for (name, at) in early {
            log_mark(name, at);
        }
    }
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn wall_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

fn since_start() -> Duration {
    START.get().map_or_default(std::time::Instant::elapsed)
}

fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

pub fn mark(name: &'static str) {
    let at = since_start();
    if !ACTIVATED.load(Ordering::Relaxed) {
        EARLY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((name, at));
        return;
    }
    if enabled() {
        log_mark(name, at);
    }
    fire_exit_hook(name);
}

pub fn mark_once(name: &'static str) {
    if !enabled() && !has_exit_hook() {
        return;
    }
    let first = first_time(name);
    if first {
        mark(name);
    }
}

pub fn mark_once_ago(name: &'static str, ago: Duration) {
    if !enabled() && !has_exit_hook() {
        return;
    }
    let first = first_time(name);
    if !first {
        return;
    }
    if enabled() {
        log_mark(name, since_start().saturating_sub(ago));
    }
    fire_exit_hook(name);
}

/// Records `name` as seen on this thread; true only the first time.
fn first_time(name: &'static str) -> bool {
    ONCE_SEEN.with(|s| {
        let mut s = s.borrow_mut();
        if s.contains(&name) {
            false
        } else {
            s.push(name);
            true
        }
    })
}

pub fn seen(name: &'static str) -> bool {
    ONCE_SEEN.with(|s| s.borrow().contains(&name))
}

fn log_mark(name: &'static str, at: Duration) {
    let launch = LAUNCH_TO_START_US
        .get()
        .copied()
        .flatten()
        .map(|us| ms(Duration::from_micros(us) + at));
    tracing::debug!(
        target: "drake::perf",
        mark = name,
        since_start_ms = ms(at),
        since_launch_ms = launch,
        "perf: mark"
    );
}

pub fn script_step(step: &str) {
    if !enabled() {
        return;
    }
    tracing::debug!(target: "drake::perf", step, since_start_ms = ms(since_start()), "perf: script step");
}

pub fn set_exit_hook(quit: impl Fn() + 'static) {
    let Ok(target) = std::env::var("DRAKE_PERF_EXIT") else {
        return;
    };
    if target.is_empty() {
        return;
    }
    EXIT_HOOK.with(|h| *h.borrow_mut() = Some((target, Box::new(quit))));
}

fn has_exit_hook() -> bool {
    EXIT_HOOK.with(|h| h.borrow().is_some())
}

fn fire_exit_hook(name: &str) {
    let hook = EXIT_HOOK.with(|h| {
        let matches = h.borrow().as_ref().is_some_and(|(t, _)| t == name);
        if matches {
            h.borrow_mut().take()
        } else {
            None
        }
    });
    if let Some((_, quit)) = hook {
        tracing::debug!(target: "drake::perf", mark = name, "perf: exit mark reached");
        quit();
    }
}

#[must_use = "a span measures until it is dropped"]
pub struct Span {
    label: &'static str,
    start: Option<Instant>,
    depth: u32,
    n: Option<u64>,
}

#[inline]
pub fn span(label: &'static str) -> Span {
    if !enabled() {
        return Span {
            label,
            start: None,
            depth: 0,
            n: None,
        };
    }
    let depth = DEPTH.with(|d| {
        let v = d.get();
        d.set(v + 1);
        v
    });
    Span {
        label,
        start: Some(Instant::now()),
        depth,
        n: None,
    }
}

impl Span {
    pub fn count(&mut self, n: usize) {
        self.n = Some(n as u64);
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some(start) = self.start else { return };
        let dur = start.elapsed();
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        push_ring(Closed {
            label: self.label,
            start,
            dur,
            depth: self.depth,
        });
        if micros(dur) >= MIN_US.load(Ordering::Relaxed) {
            tracing::debug!(
                target: "drake::perf",
                span = self.label,
                ms = ms(dur),
                n = self.n,
                depth = self.depth,
                since_start_ms = ms(since_start()),
                "perf: span"
            );
        }
    }
}

fn push_ring(c: Closed) {
    let cap = crate::tuning::perf::RING_LEN.max(1);
    RING.with(|r| {
        let mut r = r.borrow_mut();
        while r.len() >= cap {
            r.pop_front();
        }
        r.push_back(c);
    });
}

pub fn recent_since(after: Instant) -> Vec<Closed> {
    RING.with(|r| {
        r.borrow()
            .iter()
            .filter(|c| c.start + c.dur > after)
            .copied()
            .collect()
    })
}

#[must_use = "an accumulation measures until it is dropped"]
pub struct Accum {
    label: &'static str,
    start: Option<Instant>,
}

#[inline]
pub fn accumulate(label: &'static str) -> Accum {
    Accum {
        label,
        start: enabled().then(Instant::now),
    }
}

impl Drop for Accum {
    fn drop(&mut self) {
        let Some(start) = self.start else { return };
        let dur = start.elapsed();
        SUMS.with(|s| {
            let mut s = s.borrow_mut();
            match s.iter_mut().find(|(l, _, _)| *l == self.label) {
                Some((_, n, d)) => {
                    *n += 1;
                    *d += dur;
                }
                None => s.push((self.label, 1, dur)),
            }
        });
    }
}

pub fn flush_accumulated(scope: &'static str) {
    if !enabled() {
        return;
    }
    let sums = SUMS.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let min_us = MIN_US.load(Ordering::Relaxed);
    for (label, n, dur) in sums {
        if micros(dur) < min_us {
            continue;
        }
        tracing::debug!(
            target: "drake::perf",
            scope,
            accum = label,
            n,
            ms = ms(dur),
            since_start_ms = ms(since_start()),
            "perf: accumulated"
        );
    }
}

pub fn record(label: &'static str, dur: Duration, n: Option<usize>) {
    if !enabled() || micros(dur) < MIN_US.load(Ordering::Relaxed) {
        return;
    }
    tracing::debug!(
        target: "drake::perf",
        span = label,
        ms = ms(dur),
        n = n.map(|n| n as u64),
        since_start_ms = ms(since_start()),
        "perf: span"
    );
}

pub fn effect(
    label: &str,
    lane: &dyn std::fmt::Debug,
    queue: Duration,
    run: Duration,
    outcome: &'static str,
) {
    if !enabled() {
        return;
    }
    if (micros(queue + run)) < MIN_US.load(Ordering::Relaxed) {
        return;
    }
    tracing::debug!(
        target: "drake::perf",
        effect = label,
        lane = ?lane,
        queue_ms = ms(queue),
        run_ms = ms(run),
        outcome,
        since_start_ms = ms(since_start()),
        "perf: effect"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_recent_spans_in_order() {
        ENABLED.store(true, Ordering::Relaxed);
        let before = Instant::now();
        {
            let _a = span("outer");
            let _b = span("inner");
        }
        let got: Vec<_> = recent_since(before)
            .iter()
            .map(|c| (c.label, c.depth))
            .collect();
        assert_eq!(got, vec![("inner", 1), ("outer", 0)]);
    }

    #[test]
    fn accumulate_sums_per_label() {
        ENABLED.store(true, Ordering::Relaxed);
        for _ in 0..3 {
            let _a = accumulate("bind");
        }
        let sums = SUMS.with(|s| s.borrow().clone());
        assert!(sums.iter().any(|(l, n, _)| *l == "bind" && *n == 3));
        SUMS.with(|s| s.borrow_mut().clear());
    }
}
