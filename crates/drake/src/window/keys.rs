use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gtk4::gdk;
use gtk4::glib::translate::IntoGlib;

use crate::core::binding::{Chord, KeyNames, Keymap, Keysym, ModeId, Mods, ScopeId, DRAKE};

pub struct GdkNames;

impl KeyNames for GdkNames {
    fn keysym(&self, name: &str) -> Option<Keysym> {
        gdk::Key::from_name(name).map(normal_key)
    }
}

fn normal_key(key: gdk::Key) -> Keysym {
    let key = if key == gdk::Key::ISO_Left_Tab {
        gdk::Key::Tab
    } else {
        key.to_lower()
    };
    Keysym(key.into_glib())
}

pub fn normalize(key: gdk::Key, mods: gdk::ModifierType) -> Chord {
    let mut m = Mods::NONE;
    for (mask, bit) in [
        (gdk::ModifierType::CONTROL_MASK, Mods::CTRL),
        (gdk::ModifierType::SHIFT_MASK, Mods::SHIFT),
        (gdk::ModifierType::ALT_MASK, Mods::ALT),
        (gdk::ModifierType::SUPER_MASK, Mods::SUPER),
    ] {
        if mods.contains(mask) {
            m = m.union(bit);
        }
    }
    Chord::new(normal_key(key), m)
}

struct Current {
    source: Arc<crate::config::Config>,
    keymaps: Vec<Rc<Keymap>>,
}

thread_local! {
    static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) };
    static HINT_MODE: Cell<Option<ModeId>> = const { Cell::new(None) };
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

fn keymaps() -> Vec<Rc<Keymap>> {
    let config = crate::config::get();
    CURRENT.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.as_ref() {
            Some(c) if Arc::ptr_eq(&c.source, &config) => c.keymaps.clone(),
            _ => {
                let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
                let keymaps: Vec<Rc<Keymap>> = DRAKE
                    .mode_ids()
                    .map(|m| {
                        Rc::new(Keymap::build_mode(
                            &DRAKE,
                            Some(&config.bindings),
                            &GdkNames,
                            generation,
                            Some(m),
                        ))
                    })
                    .collect();
                tracing::debug!(generation, modes = keymaps.len(), "bindings: keymaps built");
                *slot = Some(Current {
                    source: config,
                    keymaps: keymaps.clone(),
                });
                keymaps
            }
        }
    })
}

pub fn keymap(mode: ModeId) -> Rc<Keymap> {
    let all = keymaps();
    if let Some(k) = all.get(mode.index()) {
        k.clone()
    } else {
        tracing::error!(?mode, "bindings: no keymap for this mode");
        Rc::new(Keymap::build(&DRAKE, None, &GdkNames, 0))
    }
}

pub fn set_hint_mode(mode: ModeId) {
    HINT_MODE.with(|m| m.set(Some(mode)));
}

fn scope(name: &str) -> Option<ScopeId> {
    let id = DRAKE.scope(name);
    if id.is_none() {
        tracing::error!(scope = name, "bindings: unknown scope asked for a hint");
    }
    id
}

fn chords(action: &str, scope_name: &str) -> Vec<Chord> {
    let (Some(id), Some(scope)) = (DRAKE.declared(action), scope(scope_name)) else {
        tracing::error!(action, "bindings: unknown action asked for a hint");
        return Vec::new();
    };
    let mode = HINT_MODE
        .with(std::cell::Cell::get)
        .or_else(|| DRAKE.first_mode());
    let Some(mode) = mode else { return Vec::new() };
    keymap(mode).chords(id, scope)
}

pub fn hint(action: &str, scope: &str) -> Option<String> {
    let c = chords(action, scope).into_iter().next()?;
    Some(chord_label(c))
}

pub fn chord_label(c: Chord) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (bit, name) in [
        (Mods::CTRL, "Ctrl"),
        (Mods::SHIFT, "Shift"),
        (Mods::ALT, "Alt"),
        (Mods::SUPER, "Super"),
    ] {
        if c.mods.contains(bit) {
            parts.push(name.to_string());
        }
    }
    let key = gdk::Key::from_name(key_name(c.key).unwrap_or_default())
        .and_then(|k| k.to_upper().name())
        .map_or_default(|n| n.to_string());
    parts.push(key);
    parts.join("+")
}

fn key_name(sym: Keysym) -> Option<String> {
    KNOWN_NAMES
        .iter()
        .find(|n| GdkNames.keysym(n) == Some(sym))
        .map(std::string::ToString::to_string)
        .or_else(|| {
            char::from_u32(sym.0)
                .filter(char::is_ascii_graphic)
                .map(|c| c.to_string())
        })
}

const KNOWN_NAMES: &[&str] = &[
    "space",
    "Escape",
    "Return",
    "KP_Enter",
    "Tab",
    "BackSpace",
    "Delete",
    "Insert",
    "Home",
    "End",
    "Page_Up",
    "Page_Down",
    "Left",
    "Right",
    "Up",
    "Down",
    "Menu",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
];

pub fn warnings() -> Vec<String> {
    let mut seen = Vec::new();
    for km in keymaps() {
        for w in km.warnings() {
            if !seen.contains(w) {
                seen.push(w.clone());
            }
        }
    }
    seen.iter().map(crate::strings::msg_binding).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdk_names_normalize_like_key_presses() {
        let n = GdkNames;
        assert_eq!(n.keysym("J"), n.keysym("j"));
        assert_eq!(n.keysym("ISO_Left_Tab"), n.keysym("Tab"));
        let shift_tab = normalize(gdk::Key::ISO_Left_Tab, gdk::ModifierType::SHIFT_MASK);
        assert_eq!(
            Some(shift_tab),
            crate::core::binding::parse("Shift+Tab", &n)
        );
        let upper = normalize(
            gdk::Key::Z,
            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::LOCK_MASK,
        );
        assert_eq!(Some(upper), crate::core::binding::parse("Ctrl+z", &n));
    }

    #[test]
    fn built_in_bindings_compile_with_gdk_names_without_warnings() {
        for mode in DRAKE.mode_ids() {
            let km = Keymap::build_mode(&DRAKE, None, &GdkNames, 1, Some(mode));
            assert_eq!(
                km.warnings(),
                &[] as &[crate::core::binding::Warning],
                "{}",
                DRAKE.mode_def(mode).name
            );
        }
    }

    #[test]
    fn chord_labels_read_as_written() {
        let c = crate::core::binding::parse("Ctrl+Shift+z", &GdkNames).unwrap();
        assert_eq!(chord_label(c), "Ctrl+Shift+Z");
        assert_eq!(
            chord_label(crate::core::binding::parse("F5", &GdkNames).unwrap()),
            "F5"
        );
    }

    #[test]
    fn every_legacy_action_name_maps_to_one_catalogue_action() {
        let legacy: Vec<&str> = DRAKE.actions.iter().filter_map(|a| a.legacy).collect();
        let unique: std::collections::BTreeSet<&str> = legacy.iter().copied().collect();
        assert_eq!(legacy.len(), 31);
        assert_eq!(unique.len(), legacy.len());
    }
}
