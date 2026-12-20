use std::cell::Cell;

use gtk4::glib;
use gtk4::prelude::*;

#[allow(clippy::cast_precision_loss)] // a tuned slide of a few hundred milliseconds
const DURATION_US: f64 = crate::tuning::sidebar::SLIDE.as_micros() as f64;

pub(super) fn ease_out(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

// Frame-clock microseconds since the slide began and paned positions in pixels.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(super) fn slide(
    paned: &gtk4::Paned,
    to: i32,
    done: impl Fn(&gtk4::Paned) + 'static,
) -> gtk4::TickCallbackId {
    let from = paned.position();
    let start = Cell::new(None::<i64>);
    paned.add_tick_callback(move |p, clock| {
        let now = clock.frame_time();
        let t0 = start.get().unwrap_or(now);
        start.set(Some(t0));
        let t = ((now - t0) as f64 / DURATION_US).clamp(0.0, 1.0);
        p.set_position((f64::from(from) + f64::from(to - from) * ease_out(t)).round() as i32);
        if t < 1.0 {
            return glib::ControlFlow::Continue;
        }
        done(p);
        glib::ControlFlow::Break
    })
}

#[cfg(test)]
mod tests {
    use super::ease_out;

    #[test]
    fn ease_out_starts_fast_and_lands_exactly() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert!(ease_out(0.5) > 0.5);
    }
}
