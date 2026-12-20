use gtk4::glib;
use gtk4::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

thread_local! {
    static LAST_KEY: Cell<Option<(u32, i64)>> = const { Cell::new(None) };
}

// Presentation feedback can arrive a refresh or two later; the clock retains 16 frames.
const READ_AFTER: std::time::Duration = std::time::Duration::from_millis(100);

/// Frame timings are microsecond spans, exact in f64 far beyond any real frame.
#[allow(clippy::cast_precision_loss)]
fn us_to_ms(us: i64) -> f64 {
    us as f64 / 1000.0
}

fn enabled() -> bool {
    tracing::enabled!(tracing::Level::DEBUG) || crate::perf::enabled()
}

pub(crate) fn install(window: &gtk4::Window) {
    if !enabled() {
        return;
    }
    // Capture before widget handlers can stop the event.
    let input = gtk4::EventControllerLegacy::new();
    input.set_propagation_phase(gtk4::PropagationPhase::Capture);
    input.connect_event(|_, event| {
        if matches!(
            event.event_type(),
            gtk4::gdk::EventType::KeyPress | gtk4::gdk::EventType::ButtonRelease
        ) {
            LAST_KEY.with(|k| k.set(Some((event.time(), glib::monotonic_time()))));
        }
        glib::Propagation::Proceed
    });
    window.add_controller(input);
}

pub(crate) fn install_perf_flush(window: &gtk4::Window) {
    if !crate::perf::enabled() {
        return;
    }
    window.connect_realize(|w| {
        if let Some(clock) = w.frame_clock() {
            clock.connect_after_paint(|_| crate::perf::flush_accumulated("frame"));
        }
    });
}

pub(crate) fn trace(widget: &impl IsA<gtk4::Widget>, label: &'static str, started: i64) {
    if !enabled() {
        return;
    }
    let key_us = LAST_KEY
        .with(std::cell::Cell::get)
        .filter(|&(_, received)| received <= started)
        .map(|(ms, _)| i64::from(ms) * 1000);
    measure(widget, started, move |t| {
        let Some(t) = t else {
            tracing::debug!(label, "latency: frame timings gone");
            return;
        };
        if crate::perf::enabled() {
            tracing::debug!(
                target: "drake::perf",
                label,
                input_ms = key_us.map(|k| us_to_ms(started - k)),
                handler_ms = t.handler_ms,
                wait_ms = t.wait_ms,
                layout_ms = t.layout_ms,
                paint_ms = t.paint_ms,
                present_ms = t.present_ms,
                total_ms = key_us.zip(t.presented_us).map(|(k, p)| us_to_ms(p - k)),
                "perf: key → screen"
            );
        }
        tracing::debug!(
            label,
            input_ms = key_us.map(|k| us_to_ms(started - k)),
            handler_ms = t.handler_ms,
            wait_ms = t.wait_ms,
            layout_ms = t.layout_ms,
            paint_ms = t.paint_ms,
            present_ms = t.present_ms,
            total_ms = key_us.zip(t.presented_us).map(|(k, p)| us_to_ms(p - k)),
            refresh_ms = t.refresh_ms,
            complete = t.complete,
            "latency: key → screen"
        );
    });
}

pub(crate) fn ago(t: Option<&FrameTimes>) -> std::time::Duration {
    let Some(at) = t.and_then(|t| t.presented_us.or(t.paint_end_us)) else {
        return std::time::Duration::ZERO;
    };
    let us = (glib::monotonic_time() - at).max(0);
    std::time::Duration::from_micros(u64::try_from(us).unwrap_or(0))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameTimes {
    pub handler_ms: f64,
    pub wait_ms: f64,
    pub layout_ms: Option<f64>,
    pub paint_ms: Option<f64>,
    pub present_ms: Option<f64>,
    pub presented_us: Option<i64>,
    pub paint_end_us: Option<i64>,
    pub refresh_ms: f64,
    pub complete: bool,
}

impl FrameTimes {
    #[cfg(test)]
    #[allow(clippy::wrong_self_convention)] // called on borrowed timings in the detail view's tests
    pub(crate) fn to_screen_ms(&self) -> Option<f64> {
        self.present_ms.map(|p| {
            self.handler_ms
                + self.wait_ms
                + self.layout_ms.unwrap_or(0.0)
                + self.paint_ms.unwrap_or(0.0)
                + p
        })
    }
}

pub(crate) fn measure(
    widget: &impl IsA<gtk4::Widget>,
    started: i64,
    done: impl FnOnce(Option<FrameTimes>) + 'static,
) {
    let handler_end = glib::monotonic_time();
    let Some(clock) = widget.frame_clock() else {
        return;
    };

    let layout_at = Rc::new(Cell::new(0i64));
    let paint_at = Rc::new(Cell::new(0i64));
    let ids: Rc<Cell<Option<[glib::SignalHandlerId; 3]>>> = Rc::new(Cell::new(None));
    let l = layout_at.clone();
    let on_layout = clock.connect_layout(move |_| {
        if l.get() == 0 {
            l.set(glib::monotonic_time());
        }
    });
    let p = paint_at.clone();
    let on_paint = clock.connect_paint(move |_| {
        if p.get() == 0 {
            p.set(glib::monotonic_time());
        }
    });
    let ids_after = ids.clone();
    let done = Rc::new(Cell::new(Some(done)));
    let on_after = clock.connect_after_paint(move |clock| {
        let Some(handlers) = ids_after.take() else {
            return;
        };
        for id in handlers {
            clock.disconnect(id);
        }
        let counter = clock.frame_counter();
        let after_paint = glib::monotonic_time();
        let (layout_at, paint_at) = (layout_at.get(), paint_at.get());
        let clock = clock.clone();
        let done = done.clone();
        glib::timeout_add_local_once(READ_AFTER, move || {
            let Some(done) = done.take() else { return };
            let Some(t) = clock.timings(counter) else {
                done(None);
                return;
            };
            let ms = |a: i64, b: i64| us_to_ms(b - a);
            let frame_start = t.frame_time();
            let presented = t.presentation_time();
            let paint_end = if paint_at > 0 { paint_at } else { after_paint };
            done(Some(FrameTimes {
                handler_ms: ms(started, handler_end),
                wait_ms: ms(handler_end, frame_start),
                layout_ms: (layout_at > 0).then(|| ms(frame_start, layout_at)),
                paint_ms: (layout_at > 0).then(|| ms(layout_at, paint_end)),
                present_ms: (presented > 0).then(|| ms(paint_end, presented)),
                presented_us: (presented > 0).then_some(presented),
                paint_end_us: Some(paint_end),
                refresh_ms: us_to_ms(t.refresh_interval()),
                complete: t.is_complete(),
            }));
        });
    });
    ids.set(Some([on_layout, on_paint, on_after]));
}
