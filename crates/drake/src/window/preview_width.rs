use std::cell::Cell;
use std::time::Duration;

use gtk4::glib;

const KEY: &str = "preview_width_share";
const DEFAULT_SHARE: f64 = crate::tuning::layout::PREVIEW_SHARE;
const MIN_PREVIEW_PX: i32 = 80;
const MIN_FILE_LIST_PX: i32 = 80;
pub(super) const SAVE_DEBOUNCE: Duration = crate::tuning::layout::SAVE_DEBOUNCE;

thread_local! {
    static SHARE: Cell<Option<f64>> = const { Cell::new(None) };
    static LOAD_SUBMITTED: Cell<bool> = const { Cell::new(false) };
    static LOADED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn load_once(window_id: u32) {
    if LOAD_SUBMITTED.with(|s| s.replace(true)) {
        return;
    }
    use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
    let (tx, rx) = async_channel::bounded::<Option<f64>>(1);
    crate::window::submit_window_effect(
        window_id,
        Priority::Background,
        EffectKind::Preview,
        None,
        "preview width load".to_string(),
        async move {
            let stored = tokio::task::spawn_blocking(|| {
                crate::db::ui_state_load_owned(KEY).and_then(|v| v.parse::<f64>().ok())
            })
            .await
            .ok()
            .flatten()
            .filter(|s| (0.0..1.0).contains(s));
            let _ = tx.send(stored).await;
            EffectState::Done(EffectOutcome::Unit)
        },
    );
    glib::spawn_future_local(async move {
        let stored = rx.recv().await.ok().flatten();
        LOADED.with(|l| l.set(true));
        SHARE.with(|s| s.set(stored));
        tracing::debug!(share = ?stored, "preview: width loaded");
    });
}

pub(super) fn share() -> f64 {
    SHARE.with(Cell::get).unwrap_or(DEFAULT_SHARE)
}

pub(super) fn collapses_sidebar(share: f64, row: i32, narrow: i32, min_file_view: i32) -> bool {
    preview_px(share, row, narrow).is_none_or(|px| narrow - px < min_file_view)
}

#[allow(clippy::cast_possible_truncation)] // a share of a pixel width rounds back into i32 pixels
pub(super) fn preview_px(share: f64, row: i32, paned: i32) -> Option<i32> {
    let max = paned - MIN_FILE_LIST_PX;
    (max >= MIN_PREVIEW_PX)
        .then(|| ((share * f64::from(row)).round() as i32).clamp(MIN_PREVIEW_PX, max))
}

pub(super) fn user_set(px: i32, row: i32, window_id: u32) {
    if px > 0 && row > 0 {
        user_set_share(f64::from(px) / f64::from(row), window_id);
    }
}

pub(super) fn user_set_share(share: f64, window_id: u32) {
    if !LOADED.with(Cell::get)
        || SHARE
            .with(Cell::get)
            .is_some_and(|s| (s - share).abs() < 0.001)
    {
        return;
    }
    SHARE.with(|s| s.set(Some(share)));
    tracing::debug!(share, "preview: width saved");
    use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
    crate::window::submit_window_effect(
        window_id,
        Priority::Background,
        EffectKind::Preview,
        None,
        "preview width save".to_string(),
        async move {
            let _ = tokio::task::spawn_blocking(move || {
                crate::db::ui_state_save_owned(KEY, &format!("{share:.4}"));
            })
            .await;
            EffectState::Done(EffectOutcome::Unit)
        },
    );
}

const NOTCHES: &[f64] = crate::tuning::layout::NOTCHES;
#[cfg_attr(not(feature = "preview-rich"), allow(dead_code))]
pub(super) const WIDEST_NOTCH: f64 = NOTCHES[NOTCHES.len() - 1];
const NOTCH_SLACK_PX: i32 = 8;

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Share(f64),
    EnterTheater,
    LeaveTheater,
    Close,
    Stay,
}

pub(super) fn notch_step(
    px: i32,
    row: i32,
    narrow: i32,
    min_file_view: i32,
    theater: bool,
    grow: bool,
) -> Step {
    if theater {
        return if grow { Step::Stay } else { Step::LeaveTheater };
    }
    let reached = |share: f64| {
        let paned = if collapses_sidebar(share, row, narrow, min_file_view) {
            row
        } else {
            narrow
        };
        preview_px(share, row, paned).map(|n| (share, n))
    };
    let found = if grow {
        NOTCHES
            .iter()
            .filter_map(|&s| reached(s))
            .find(|&(_, n)| n > px + NOTCH_SLACK_PX)
    } else {
        NOTCHES
            .iter()
            .rev()
            .filter_map(|&s| reached(s))
            .find(|&(_, n)| n < px - NOTCH_SLACK_PX)
    };
    match found {
        Some((share, _)) => Step::Share(share),
        None if grow => Step::EnterTheater,
        None => Step::Close,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: i32 = 1000;
    const NARROW: i32 = 800;
    const MIN_FILE_VIEW: i32 = 100;

    #[test]
    fn notches_step_through_the_sidebar_collapse_into_theater() {
        assert_eq!(
            notch_step(300, ROW, NARROW, MIN_FILE_VIEW, false, true),
            Step::Share(0.4)
        );
        assert_eq!(
            notch_step(305, ROW, NARROW, MIN_FILE_VIEW, false, true),
            Step::Share(0.4),
            "within slack of a notch"
        );
        assert_eq!(
            notch_step(455, ROW, NARROW, MIN_FILE_VIEW, false, true),
            Step::Share(0.5),
            "a dragged width"
        );
        assert_eq!(
            notch_step(455, ROW, NARROW, MIN_FILE_VIEW, false, false),
            Step::Share(0.4)
        );
        assert_eq!(
            notch_step(600, ROW, NARROW, MIN_FILE_VIEW, false, true),
            Step::Share(0.7)
        );
        assert_eq!(
            notch_step(700, ROW, NARROW, MIN_FILE_VIEW, false, true),
            Step::Share(0.8)
        );
        assert_eq!(
            notch_step(800, ROW, NARROW, MIN_FILE_VIEW, false, true),
            Step::Share(0.9)
        );
        assert_eq!(
            notch_step(900, ROW, NARROW, MIN_FILE_VIEW, false, true),
            Step::EnterTheater
        );
        assert_eq!(
            notch_step(900, ROW, NARROW, MIN_FILE_VIEW, true, true),
            Step::Stay
        );
        assert_eq!(
            notch_step(900, ROW, NARROW, MIN_FILE_VIEW, true, false),
            Step::LeaveTheater
        );
        assert_eq!(
            notch_step(900, ROW, NARROW, MIN_FILE_VIEW, false, false),
            Step::Share(0.8)
        );
        assert_eq!(
            notch_step(200, ROW, NARROW, MIN_FILE_VIEW, false, false),
            Step::Close
        );
    }

    #[test]
    fn nothing_fits_in_a_tiny_row() {
        assert_eq!(
            notch_step(100, 150, 120, MIN_FILE_VIEW, false, true),
            Step::EnterTheater
        );
        assert_eq!(
            notch_step(100, 150, 120, MIN_FILE_VIEW, false, false),
            Step::Close
        );
    }

    #[test]
    fn share_scales_with_the_row_and_keeps_the_minimums() {
        assert_eq!(preview_px(0.5, 1600, 1400), Some(800));
        assert_eq!(
            preview_px(0.5, 800, 600),
            Some(400),
            "a halved window keeps the share"
        );
        assert_eq!(preview_px(0.9, 1000, 800), Some(800 - MIN_FILE_LIST_PX));
        assert_eq!(preview_px(0.05, 1200, 1000), Some(MIN_PREVIEW_PX));
        assert_eq!(
            preview_px(0.5, 200, 150),
            None,
            "too narrow for both minimums"
        );
    }

    #[test]
    fn collapse_follows_the_file_list_width() {
        assert!(
            !collapses_sidebar(0.7, ROW, NARROW, MIN_FILE_VIEW),
            "100 px file list left"
        );
        assert!(
            collapses_sidebar(0.8, ROW, NARROW, MIN_FILE_VIEW),
            "clamped to 80 px"
        );
        assert!(collapses_sidebar(0.3, 200, 150, MIN_FILE_VIEW));
    }
}
