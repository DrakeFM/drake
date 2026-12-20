use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gtk4::glib;

const KEY: &str = "detail_col_widths";
pub(crate) const MIN_WIDTH: i32 = 64;
pub(crate) const MAX_WIDTH: i32 = 16384;
pub(crate) const NAME_OVERFLOW: &str = "name-overflow";
type Widths = HashMap<String, i32>;

#[derive(Default)]
struct State {
    widths: Widths,
    // Auto resets must beat late loads.
    pending: HashMap<String, Option<i32>>,
    loading: bool,
    loaded: bool,
    saving: bool,
    revision: u64,
    saved: u64,
}

impl State {
    fn set(&mut self, key: &str, width: Option<i32>) -> bool {
        if self.loaded && self.widths.get(key).copied() == width {
            return false;
        }
        if !self.loaded {
            self.pending.insert(key.to_string(), width);
        }
        match width {
            Some(width) => {
                self.widths.insert(key.to_string(), width);
            }
            None => {
                self.widths.remove(key);
            }
        }
        self.revision += 1;
        true
    }

    fn begin_save(&mut self) -> Option<(String, u64)> {
        if !self.loaded || self.saving || self.saved == self.revision {
            return None;
        }
        self.saving = true;
        Some((
            serde_json::to_string(&self.widths).expect("integer widths"),
            self.revision,
        ))
    }

    fn finish_save(&mut self, revision: u64, completed: bool) {
        self.saving = false;
        if completed {
            self.saved = revision;
        }
    }

    fn finish_load(&mut self, mut stored: Widths) {
        for (key, width) in self.pending.drain() {
            match width {
                Some(width) => {
                    stored.insert(key, width);
                }
                None => {
                    stored.remove(&key);
                }
            }
        }
        self.widths = stored;
        self.loaded = true;
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static LISTENERS: RefCell<Vec<Weak<dyn Fn()>>> = RefCell::default();
}

pub(crate) fn subscribe(listener: &Rc<dyn Fn()>) {
    LISTENERS.with(|listeners| listeners.borrow_mut().push(Rc::downgrade(listener)));
}

fn notify() {
    let callbacks = LISTENERS.with(|listeners| {
        let mut listeners = listeners.borrow_mut();
        listeners.retain(|listener| listener.strong_count() > 0);
        listeners
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
    });
    for callback in callbacks {
        callback();
    }
}

pub(crate) fn load_once(window_id: u32) {
    if STATE.with(|state| {
        let mut state = state.borrow_mut();
        if state.loading {
            return true;
        }
        state.loading = true;
        false
    }) {
        return;
    }
    use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
    let (tx, rx) = async_channel::bounded(1);
    crate::window::submit_window_effect(
        window_id,
        Priority::Background,
        EffectKind::Listing,
        None,
        "detail column widths load".to_string(),
        async move {
            let stored = tokio::task::spawn_blocking(|| crate::db::ui_state_load_owned(KEY))
                .await
                .ok()
                .flatten();
            let _ = tx.send(stored).await;
            EffectState::Done(EffectOutcome::Unit)
        },
    );
    glib::spawn_future_local(async move {
        let stored = rx.recv().await.ok().flatten();
        STATE.with(|state| {
            state
                .borrow_mut()
                .finish_load(stored.as_deref().and_then(decode).unwrap_or_default());
        });
        notify();
        persist(window_id);
    });
}

pub(crate) fn manual_widths() -> Widths {
    STATE.with(|state| state.borrow().widths.clone())
}

#[cfg(test)]
pub(crate) fn set(key: &str, width: Option<i32>) {
    set_many(&[(key, width)]);
}

/// Views must not observe a half-updated separator.
pub(crate) fn set_many(widths: &[(&str, Option<i32>)]) {
    let changed = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let mut changed = false;
        for (key, width) in widths {
            changed |= state.set(key, width.map(|w| w.clamp(MIN_WIDTH, MAX_WIDTH)));
        }
        changed
    });
    if changed {
        notify();
    }
}

/// Wait for the blocking write before saving the next snapshot.
pub(crate) fn persist(window_id: u32) {
    let snapshot = STATE.with(|state| state.borrow_mut().begin_save());
    let Some((payload, revision)) = snapshot else {
        return;
    };
    use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
    let (tx, rx) = async_channel::bounded(1);
    crate::window::submit_window_effect(
        window_id,
        Priority::Background,
        EffectKind::Listing,
        None,
        "detail column widths save".to_string(),
        async move {
            let _ = tokio::task::spawn_blocking(move || {
                let result = crate::db::open().and_then(|conn| {
                    conn.execute(
                        "INSERT INTO ui_state (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = ?2",
                        rusqlite::params![KEY, payload],
                    )
                });
                if let Err(error) = &result {
                    tracing::warn!(%error, "detail column widths save failed");
                }
                // Keep the sender here so effect cancellation cannot overlap SQLite writes.
                let _ = tx.send_blocking(result.is_ok());
            })
            .await;
            EffectState::Done(EffectOutcome::Unit)
        },
    );
    glib::spawn_future_local(async move {
        let completed = rx.recv().await.unwrap_or(false);
        STATE.with(|state| state.borrow_mut().finish_save(revision, completed));
        if completed {
            persist(window_id);
        }
    });
}

fn decode(s: &str) -> Option<Widths> {
    let mut map: Widths = serde_json::from_str(s).ok()?;
    map.retain(|key, width| {
        matches!(
            key.as_str(),
            "name" | "size" | "mtime" | "type" | "info" | "git" | "folder" | "acl" | NAME_OVERFLOW
        ) && (MIN_WIDTH..=MAX_WIDTH).contains(width)
    });
    Some(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_load_preserves_early_drag_and_auto_reset() {
        let mut state = State::default();
        state.set("name", Some(420));
        state.set("info", None);
        state.finish_load(decode(r#"{"name":200,"info":240,"size":80}"#).unwrap());
        assert_eq!(state.widths.get("name"), Some(&420));
        assert!(!state.widths.contains_key("info"));
        assert_eq!(state.widths.get("size"), Some(&80));
        assert_eq!(state.revision, 2);
        assert!(!state.set("name", Some(420)));
    }

    #[test]
    fn saves_serialize_and_coalesce_changes_during_a_write() {
        let mut state = State::default();
        state.set("name", Some(200));
        assert!(state.begin_save().is_none(), "wait for the stored widths");
        state.finish_load(Widths::new());
        let (_, first) = state.begin_save().unwrap();
        state.set("name", Some(300));
        state.set("info", Some(180));
        assert!(state.begin_save().is_none(), "one write in flight");
        state.finish_save(first, true);
        let (payload, second) = state.begin_save().unwrap();
        assert!(second > first);
        assert_eq!(
            decode(&payload),
            Some(HashMap::from([("name".into(), 300), ("info".into(), 180)]))
        );
        state.finish_save(second, false);
        assert!(state.begin_save().is_some(), "failed writes remain dirty");
        state.finish_save(second, true);
        assert!(state.begin_save().is_none());
    }

    #[test]
    fn stored_widths_are_bounded_and_known() {
        assert!(decode("broken").is_none());
        let widths = decode(r#"{"name":-1,"size":2147483647,"alien":100,"info":180}"#).unwrap();
        assert_eq!(widths, HashMap::from([("info".into(), 180)]));
        assert_eq!(
            decode(&serde_json::to_string(&widths).unwrap()),
            Some(widths)
        );
    }

    #[test]
    fn the_name_overflow_override_is_stored_and_cleared() {
        let widths = decode(r#"{"name-overflow":180,"name":240}"#).unwrap();
        assert_eq!(widths.get(NAME_OVERFLOW), Some(&180));
        let mut state = State::default();
        state.finish_load(widths);
        assert!(state.set(NAME_OVERFLOW, None));
        assert!(!state.widths.contains_key(NAME_OVERFLOW));
        assert_eq!(state.widths.get("name"), Some(&240));
    }
}
