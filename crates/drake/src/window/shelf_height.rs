use std::cell::Cell;

use gtk4::glib;

const KEY: &str = "shelf_height";
const DEFAULT_PX: i32 = crate::tuning::layout::SHELF_PX;

thread_local! {
    static HEIGHT: Cell<Option<i32>> = const { Cell::new(None) };
    static LOAD_SUBMITTED: Cell<bool> = const { Cell::new(false) };
    static LOADED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn load_once(window_id: u32, on_loaded: impl FnOnce() + 'static) {
    if LOAD_SUBMITTED.with(|s| s.replace(true)) {
        return;
    }
    use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
    let (tx, rx) = async_channel::bounded::<Option<i32>>(1);
    crate::window::submit_window_effect(
        window_id,
        Priority::Background,
        EffectKind::Listing,
        None,
        "shelf height load".to_string(),
        async move {
            let stored = tokio::task::spawn_blocking(|| {
                crate::db::ui_state_load_owned(KEY).and_then(|v| v.parse::<i32>().ok())
            })
            .await
            .ok()
            .flatten()
            .filter(|px| *px > 0);
            let _ = tx.send(stored).await;
            EffectState::Done(EffectOutcome::Unit)
        },
    );
    glib::spawn_future_local(async move {
        let stored = rx.recv().await.ok().flatten();
        LOADED.with(|l| l.set(true));
        HEIGHT.with(|h| h.set(stored));
        tracing::debug!(px = ?stored, "shelf: height loaded");
        on_loaded();
    });
}

pub(super) fn height() -> i32 {
    HEIGHT.with(Cell::get).unwrap_or(DEFAULT_PX)
}

pub(super) fn user_set(px: i32, window_id: u32) {
    if px <= 0 || !LOADED.with(Cell::get) || HEIGHT.with(Cell::get) == Some(px) {
        return;
    }
    HEIGHT.with(|h| h.set(Some(px)));
    tracing::debug!(px, "shelf: height saved");
    use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
    crate::window::submit_window_effect(
        window_id,
        Priority::Background,
        EffectKind::Listing,
        None,
        "shelf height save".to_string(),
        async move {
            let _ = tokio::task::spawn_blocking(move || {
                crate::db::ui_state_save_owned(KEY, &px.to_string());
            })
            .await;
            EffectState::Done(EffectOutcome::Unit)
        },
    );
}
