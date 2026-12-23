use super::chord::TestNames;
use super::*;
fn keymap(user: &str) -> Keymap {
    keymap_in(&DRAKE, user, 1)
}
fn keymap_in(cat: &'static Catalogue, user: &str, generation: u64) -> Keymap {
    mode_keymap_in(cat, user, generation, "normal")
}
fn mode_keymap_in(cat: &'static Catalogue, user: &str, generation: u64, mode: &str) -> Keymap {
    let table: toml::Table = user.parse().expect("test TOML");
    let bindings = table.get("bindings").and_then(|b| b.as_table());
    Keymap::build_mode(cat, bindings, &TestNames, generation, cat.mode(mode))
}
fn chord(text: &str) -> Chord {
    parse(text, &TestNames).unwrap_or_else(|| panic!("chord {text}"))
}
fn scope(name: &str) -> ScopeId {
    DRAKE.scope(name).unwrap_or_else(|| panic!("scope {name}"))
}
fn action(name: &str) -> ActionId {
    DRAKE
        .declared(name)
        .unwrap_or_else(|| panic!("action {name}"))
}
fn ctx(name: &str) -> Context<'static> {
    Context {
        scope: scope(name),
        facts: FieldFacts::default(),
        permitted: &[],
        widget: WidgetClass::Other,
        boundary: false,
    }
}
fn field(name: &str, facts: FieldFacts) -> Context<'static> {
    Context { facts, ..ctx(name) }
}
fn hit_name(h: Hit) -> String {
    format!(
        "{}@{}",
        DRAKE.action_def(h.action).name,
        DRAKE.scope_def(h.scope).name
    )
}
fn show(o: Outcome) -> String {
    match o {
        Outcome::Native {
            translated: true, ..
        } => "native (alias)".into(),
        Outcome::Native { .. } => "native".into(),
        Outcome::Consumed(_) => "consumed".into(),
        Outcome::Run {
            hit,
            translated: false,
        } => format!("run {}", hit_name(hit)),
        Outcome::Run {
            hit,
            translated: true,
        } => format!("run {} (alias)", hit_name(hit)),
        Outcome::Attempt { hit, .. } => format!("attempt {}", hit_name(hit)),
    }
}
fn all(_: Hit) -> Availability {
    Availability::Available
}
fn avail(map: &'static [(&'static str, Availability)]) -> impl FnMut(Hit) -> Availability {
    move |h| {
        let name = DRAKE.action_def(h.action).name;
        map.iter()
            .find(|(n, _)| *n == name)
            .map_or(Availability::Available, |(_, a)| *a)
    }
}
fn press(km: &Keymap, st: &mut KeyState, c: &Context, phys: u32, text: &str) -> String {
    show(km.press(st, c, phys, chord(text), &mut all))
}
fn release(km: &Keymap, st: &mut KeyState, phys: u32) -> String {
    match km.release(st, phys, &mut all) {
        ReleaseOutcome::Ignored => "ignored".into(),
        ReleaseOutcome::Consumed => "consumed".into(),
        ReleaseOutcome::Run(h) => format!("run {}", hit_name(h)),
    }
}
fn once(km: &Keymap, c: &Context, text: &str) -> String {
    press(km, &mut KeyState::default(), c, 1, text)
}
fn names(hits: Vec<Hit>) -> Vec<String> {
    hits.into_iter().map(hit_name).collect()
}
use Availability::{Available, Unavailable, Unknown};
#[test]
fn built_in_defaults_parse_without_warnings() {
    assert_eq!(keymap("").warnings(), &[] as &[Warning]);
}
#[test]
fn every_catalogue_action_has_an_implementation() {
    for def in DRAKE.actions {
        assert_eq!(def.status, Status::Implemented, "{}", def.name);
    }
}
#[test]
fn names_are_unique_and_offered_scopes_exist() {
    assert!(u8::try_from(DRAKE.scopes.len()).is_ok() && u16::try_from(DRAKE.actions.len()).is_ok());
    let mut seen = std::collections::HashSet::new();
    for def in DRAKE.actions {
        assert!(seen.insert(def.name), "duplicate action {}", def.name);
        for s in def.offered {
            assert!(
                DRAKE.scope(s).is_some(),
                "{} offered in unknown scope {s}",
                def.name
            );
        }
        if let Some(h) = def.holder {
            assert!(
                DRAKE.declared(h).is_some(),
                "{}: unknown holder {h}",
                def.name
            );
        }
    }
    for row in DRAKE.fields {
        for s in row.scopes {
            assert!(
                DRAKE.scope(s).is_some_and(|id| DRAKE.scope_def(id).field),
                "field row in non-field {s}"
            );
        }
        if let Some(a) = row.action {
            assert!(
                DRAKE.declared(a).is_some(),
                "field row names unknown action {a}"
            );
        }
    }
}
#[test]
fn declared_but_unavailable_actions_are_identities_only() {
    let mut actions = DRAKE.actions.to_vec();
    actions.push(ActionDef {
        name: "shelf.add",
        offered: &["file-view"],
        timing: PRESS,
        holder: None,
        kind: Kind::Action,
        status: Status::Unavailable,
        legacy: None,
    });
    let cat: &'static Catalogue = Box::leak(Box::new(Catalogue {
        actions: Box::leak(actions.into_boxed_slice()),
        ..DRAKE
    }));
    assert_eq!(cat.action("shelf.add"), Err(NameError::NotAvailable));
    assert_eq!(cat.action("shelf.nonsense"), Err(NameError::Unknown));
    assert!(cat.action("cut").is_ok());
    let km = keymap_in(cat, "[bindings.file-view]\n\"shelf.add\" = \"F2\"", 1);
    assert!(km
        .warnings()
        .iter()
        .any(|w| matches!(w, Warning::NotAvailable { action, .. } if action == "shelf.add")));
    let c = Context {
        scope: cat.scope("file-view").unwrap(),
        facts: FieldFacts::default(),
        permitted: &[],
        widget: WidgetClass::Other,
        boundary: false,
    };
    let out = km.press(&mut KeyState::default(), &c, 1, chord("F2"), &mut all);
    assert!(
        matches!(out, Outcome::Run { hit, .. } if cat.action_def(hit.action).name == "file.rename")
    );
}
#[test]
fn local_family_binding_beats_a_more_specific_enclosing_one() {
    let km = keymap("[bindings]\n\"cancel.selection\" = \"Ctrl+G\"\n[bindings.preview]\n\"cancel\" = \"Escape\"");
    let found = km
        .explain(action("cancel.selection"), scope("preview"))
        .unwrap();
    assert_eq!(
        (found.source, found.scope, found.set_on.as_str()),
        (Source::User, scope("preview"), "cancel")
    );
    assert_eq!(
        km.chords(action("cancel.selection"), scope("preview")),
        vec![chord("Escape")]
    );
    assert_eq!(
        km.chords(action("cancel.selection"), scope("file-view")),
        vec![chord("Ctrl+G")]
    );
}
#[test]
fn cleared_family_with_a_local_exception() {
    let km = keymap(
        "[bindings]\n\"cancel\" = []\n[bindings.preview]\n\"cancel.selection\" = \"Escape\"",
    );
    assert_eq!(
        names(km.candidates(&ctx("preview"), chord("Escape"))),
        ["cancel.selection@preview"]
    );
    assert!(
        km.explain(action("cancel"), scope("path-bar"))
            .unwrap()
            .unbound
    );
    assert_eq!(once(&km, &ctx("path-bar"), "Escape"), "consumed");
    assert!(DRAKE.action("cancel").is_ok());
}
#[test]
fn user_root_settings_beat_local_built_in_defaults() {
    let km = keymap("[bindings]\n\"cancel\" = \"Ctrl+G\"\n\"completion.accept\" = \"F9\"");
    let at_end = FieldFacts {
        caret_at_end: true,
        completion: true,
        ..FieldFacts::default()
    };
    assert_eq!(
        once(&km, &field("path-bar", at_end), "Ctrl+G"),
        "run cancel@path-bar"
    );
    assert_eq!(once(&km, &field("path-bar", at_end), "Escape"), "consumed");
    assert_eq!(
        once(&km, &field("path-bar", at_end), "F9"),
        "run completion.accept@path-bar"
    );
    assert_eq!(once(&km, &field("path-bar", at_end), "Tab"), "consumed");
    let km = keymap("[bindings]\n\"completion\" = []");
    assert_eq!(once(&km, &field("path-bar", at_end), "Tab"), "consumed");
}
#[test]
fn file_order_never_decides_between_candidates() {
    let a =
        keymap("[bindings.file-view]\n\"select.toggle\" = \"F9\"\n\"media.play-pause\" = \"F9\"");
    let b =
        keymap("[bindings.file-view]\n\"media.play-pause\" = \"F9\"\n\"select.toggle\" = \"F9\"");
    let want = ["media.play-pause@file-view", "select.toggle@file-view"];
    assert_eq!(names(a.candidates(&ctx("file-view"), chord("F9"))), want);
    assert_eq!(names(b.candidates(&ctx("file-view"), chord("F9"))), want);
}
#[test]
fn settings_problems_warn_and_valid_settings_still_apply() {
    let km = keymap(
        "[bindings]\n\"nope\" = \"F9\"\n\"cut\" = [\"Ctrl+X\", \"Hyper+Q\"]\n\"paste\" = 5\n\
         [bindings.nowhere]\n\"cut\" = \"F9\"\n[bindings.path-bar]\n\"cancel\" = \"Left\"\n\"cancel.x\" = \"Right\"\n\
         [bindings.file-view]\n\"file.rename\" = \"Ctrl+J\"",
    );
    let w = km.warnings();
    assert!(w
        .iter()
        .any(|w| matches!(w, Warning::UnknownAction { action, .. } if action == "nope")));
    assert!(w
        .iter()
        .any(|w| matches!(w, Warning::BadChord { chord, .. } if chord == "Hyper+Q")));
    assert!(w
        .iter()
        .any(|w| matches!(w, Warning::BadValue { action, .. } if action == "paste")));
    assert!(w
        .iter()
        .any(|w| matches!(w, Warning::UnknownScope { path, .. } if path == "nowhere")));
    assert!(w
        .iter()
        .any(|w| matches!(w, Warning::GtkOwned { chord, .. } if chord == "Left")));
    assert!(w.iter().any(|w| matches!(
        w,
        Warning::ShadowedByAlias {
            alias: "arrow.down",
            ..
        }
    )));
    assert!(!w
        .iter()
        .any(|w| matches!(w, Warning::GtkOwned { chord, .. } if chord == "Right")));
    assert_eq!(
        km.chords(action("cut"), Catalogue::ROOT),
        vec![chord("Ctrl+X")]
    );
    assert_eq!(
        km.chords(action("paste"), Catalogue::ROOT),
        vec![chord("Ctrl+V")]
    );
}
const SELECTION_ASYNC: &[(&str, Availability)] =
    &[("cancel.selection", Unknown), ("cancel.theater", Available)];
const NOT_THEATER: &[(&str, Availability)] = &[
    ("cancel.selection", Unknown),
    ("cancel.theater", Unavailable),
];
fn attempt(o: Outcome) -> RequestId {
    match o {
        Outcome::Attempt { request, .. } => request,
        other => panic!("expected an attempt, got {}", show(other)),
    }
}
#[test]
fn preview_escape_follows_its_chain() {
    let km = keymap("");
    assert_eq!(
        names(km.candidates(&ctx("preview"), chord("Escape"))),
        [
            "cancel.selection@preview",
            "cancel.theater@preview",
            "cancel@preview"
        ]
    );
    let mut st = KeyState::default();
    let sync = &[
        ("cancel.selection", Unavailable),
        ("cancel.theater", Unavailable),
    ];
    assert_eq!(
        show(km.press(
            &mut st,
            &ctx("preview"),
            1,
            chord("Escape"),
            &mut avail(sync)
        )),
        "run cancel@preview"
    );
    let mut st = KeyState::default();
    let out = km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(SELECTION_ASYNC),
    );
    assert_eq!(show(out), "attempt cancel.selection@preview");
    let r = attempt(out);
    let next = km
        .reply(&mut st, r, Effect::NoEffect, &mut avail(SELECTION_ASYNC))
        .unwrap();
    assert_eq!(show(next), "run cancel.theater@preview");
    let r = attempt(km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(NOT_THEATER),
    ));
    let next = km
        .reply(&mut st, r, Effect::NoEffect, &mut avail(NOT_THEATER))
        .unwrap();
    assert_eq!(show(next), "run cancel@preview");
    let r = attempt(km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(SELECTION_ASYNC),
    ));
    assert_eq!(
        show(km.reply(&mut st, r, Effect::Done, &mut all).unwrap()),
        "consumed"
    );
    assert_eq!(st.continuation.pending(), None);
}
#[test]
fn a_second_escape_supersedes_the_first_pending_check() {
    let km = keymap("");
    let mut st = KeyState::default();
    let first = attempt(km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(SELECTION_ASYNC),
    ));
    let second = attempt(km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(SELECTION_ASYNC),
    ));
    assert_ne!(first, second);
    assert_eq!(
        km.reply(&mut st, first, Effect::NoEffect, &mut all),
        Err(Stale::OtherRequest)
    );
    assert_eq!(st.continuation.pending().map(|p| p.1), Some(second));
    assert_eq!(
        show(
            km.reply(
                &mut st,
                second,
                Effect::NoEffect,
                &mut avail(SELECTION_ASYNC)
            )
            .unwrap()
        ),
        "run cancel.theater@preview"
    );
    assert_eq!(
        km.reply(&mut st, first, Effect::NoEffect, &mut all),
        Err(Stale::NothingPending)
    );
}
#[test]
fn an_interrupt_drops_the_pending_check() {
    let km = keymap("");
    for reason in [
        Interrupt::FocusChanged,
        Interrupt::ContentChanged,
        Interrupt::PopupOpened,
        Interrupt::WindowDeactivated,
    ] {
        let mut st = KeyState::default();
        let r = attempt(km.press(
            &mut st,
            &ctx("preview"),
            1,
            chord("Escape"),
            &mut avail(SELECTION_ASYNC),
        ));
        st.interrupt(reason);
        assert_eq!(
            km.reply(&mut st, r, Effect::NoEffect, &mut all),
            Err(Stale::NothingPending),
            "{reason:?}"
        );
    }
}
#[test]
fn an_older_attempt_of_the_same_chain_is_stale() {
    let km = keymap("");
    let both: &[(&str, Availability)] =
        &[("cancel.selection", Unknown), ("cancel.theater", Unknown)];
    let mut st = KeyState::default();
    let r1 = attempt(km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(both),
    ));
    let r2 = attempt(
        km.reply(&mut st, r1, Effect::NoEffect, &mut avail(both))
            .unwrap(),
    );
    assert_ne!(r1, r2);
    assert_eq!(
        km.reply(&mut st, r1, Effect::NoEffect, &mut all),
        Err(Stale::OtherRequest)
    );
    assert_eq!(
        show(km.reply(&mut st, r2, Effect::NoEffect, &mut all).unwrap()),
        "run cancel@preview"
    );
}
#[test]
fn a_reply_after_a_keymap_change_is_stale() {
    let old = keymap_in(&DRAKE, "", 1);
    let new = keymap_in(&DRAKE, "", 2);
    let mut st = KeyState::default();
    let r = attempt(old.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(SELECTION_ASYNC),
    ));
    assert_eq!(
        new.reply(&mut st, r, Effect::NoEffect, &mut all),
        Err(Stale::OldKeymap)
    );
}
#[test]
fn an_exhausted_chain_after_an_attempt_is_consumed() {
    let km = keymap("[bindings.preview]\n\"cancel\" = []\n\"cancel.selection\" = \"Escape\"");
    let mut st = KeyState::default();
    let r = attempt(km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(SELECTION_ASYNC),
    ));
    assert_eq!(
        show(km.reply(&mut st, r, Effect::NoEffect, &mut all).unwrap()),
        "consumed"
    );
}
fn mid_text() -> FieldFacts {
    FieldFacts {
        completion: true,
        ..FieldFacts::default()
    }
}
fn at_end() -> FieldFacts {
    FieldFacts {
        caret_at_end: true,
        completion: true,
        ..FieldFacts::default()
    }
}
#[test]
fn right_completes_only_at_the_end_tab_anywhere() {
    let km = keymap("");
    assert_eq!(once(&km, &field("path-bar", mid_text()), "Right"), "native");
    assert_eq!(
        once(&km, &field("path-bar", at_end()), "Right"),
        "run completion.accept-at-end@path-bar"
    );
    assert_eq!(
        once(&km, &field("path-bar", at_end()), "Shift+Right"),
        "native"
    );
    let no_completion = FieldFacts {
        caret_at_end: true,
        ..FieldFacts::default()
    };
    assert_eq!(
        once(&km, &field("path-bar", no_completion), "Right"),
        "native"
    );
    let selected = FieldFacts {
        selection: true,
        ..at_end()
    };
    assert_eq!(once(&km, &field("path-bar", selected), "Right"), "native");
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "Tab"),
        "run completion.accept@path-bar"
    );
    assert_eq!(
        once(&km, &field("popup.link.target", mid_text()), "Tab"),
        "run completion.accept@popup.link.target"
    );
    let none = &[("completion.accept", Unavailable)];
    let out = km.press(
        &mut KeyState::default(),
        &field("path-bar", mid_text()),
        1,
        chord("Tab"),
        &mut avail(none),
    );
    assert_eq!(show(out), "consumed");
}
#[test]
fn both_acceptance_actions_on_f9_keep_their_own_conditions() {
    let km = keymap("[bindings.path-bar]\n\"completion.accept\" = \"F9\"\n\"completion.accept-at-end\" = \"F9\"");
    assert_eq!(
        names(km.candidates(&field("path-bar", mid_text()), chord("F9"))),
        [
            "completion.accept@path-bar",
            "completion.accept-at-end@path-bar"
        ]
    );
    assert_eq!(once(&km, &field("path-bar", mid_text()), "Tab"), "consumed");
    assert_eq!(once(&km, &field("path-bar", at_end()), "Right"), "consumed");
    assert_eq!(once(&km, &field("path-bar", mid_text()), "Right"), "native");
}
#[test]
fn segment_deletion_after_unbinding_never_becomes_gtk_word_deletion() {
    let km = keymap("[bindings.path-bar]\n\"delete.segment\" = []");
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "Ctrl+BackSpace"),
        "consumed"
    );
    let selected = FieldFacts {
        selection: true,
        ..mid_text()
    };
    assert_eq!(
        once(&km, &field("path-bar", selected), "Ctrl+BackSpace"),
        "native"
    );
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "BackSpace"),
        "native"
    );
    let km = keymap(
        "[bindings.path-bar]\n\"delete.segment\" = []\n\"completion.accept\" = \"Ctrl+BackSpace\"",
    );
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "Ctrl+BackSpace"),
        "run completion.accept@path-bar"
    );
}
#[test]
fn window_keys_reach_fields_unless_native_editing_owns_them() {
    let km = keymap("");
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "F5"),
        "run view.refresh@"
    );
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "BackSpace"),
        "native"
    );
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "Ctrl+C"),
        "native"
    );
    assert_eq!(
        once(
            &km,
            &field("file-view.rename", FieldFacts::default()),
            "Escape"
        ),
        "run cancel@file-view.rename"
    );
    assert_eq!(
        once(
            &km,
            &field("file-view.rename", FieldFacts::default()),
            "Down"
        ),
        "run confirm.step-down@file-view.rename"
    );
    let inline = FieldFacts {
        inline: true,
        ..FieldFacts::default()
    };
    assert_eq!(
        once(&km, &field("file-view.rename", inline), "Page_Down"),
        "consumed"
    );
    assert_eq!(
        once(
            &km,
            &field("file-view.rename", FieldFacts::default()),
            "Page_Down"
        ),
        "native"
    );
    assert_eq!(
        once(
            &km,
            &field("preview.find", FieldFacts::default()),
            "Shift+Return"
        ),
        "run find.previous@preview.find"
    );
}
const LEFT_RIGHT_ALIASES: &str =
    "[bindings]\n\"arrow.left\" = \"Ctrl+Shift+J\"\n\"arrow.right\" = \"Ctrl+Shift+K\"";
#[test]
fn aliases_translate_once_and_pass_other_modifiers_through() {
    let km = keymap(LEFT_RIGHT_ALIASES);
    let fv = scope("file-view");
    assert_eq!(
        km.translate(fv, chord("Ctrl+Shift+J")).map(|t| t.0),
        Some(chord("Left"))
    );
    assert_eq!(
        km.translate(fv, chord("Ctrl+J")).map(|t| t.0),
        Some(chord("Down"))
    );
    assert_eq!(
        km.translate(fv, chord("Alt+Ctrl+J")).map(|t| t.0),
        Some(chord("Alt+Down"))
    );
    assert_eq!(
        km.translate(fv, chord("Alt+Ctrl+Shift+J")).map(|t| t.0),
        Some(chord("Alt+Left"))
    );
    assert_eq!(km.translate(fv, chord("J")), None);
    assert_eq!(
        once(&km, &ctx("file-view"), "Ctrl+J"),
        "run cursor.down@file-view (alias)"
    );
    assert_eq!(
        once(&km, &ctx("sidebar"), "Ctrl+Shift+K"),
        "run move.right@sidebar (alias)"
    );
    assert_eq!(
        once(&km, &ctx("file-view"), "Ctrl+Shift+K"),
        "run cursor.right@file-view (alias)"
    );
    let normal = keymap("");
    assert_eq!(
        once(&normal, &ctx("file-view"), "Ctrl+Shift+K"),
        "run select.shrink.up@file-view"
    );
    assert_eq!(
        once(&normal, &ctx("file-view"), "Ctrl+Shift+J"),
        "run select.shrink.down@file-view"
    );
    assert_eq!(
        once(&normal, &ctx("file-view"), "Ctrl+Shift+H"),
        "run select.shrink.left@file-view"
    );
    assert_eq!(
        once(&normal, &ctx("file-view"), "Ctrl+Shift+L"),
        "run select.shrink.right@file-view"
    );
    assert_eq!(
        once(&normal, &ctx("file-view"), "Ctrl+BackSpace"),
        "run nav.forward@"
    );
    assert_eq!(
        once(
            &normal,
            &field(
                "path-bar",
                FieldFacts {
                    selection: true,
                    ..mid_text()
                }
            ),
            "Ctrl+BackSpace"
        ),
        "native"
    );
    assert_eq!(
        normal
            .translate(scope("sidebar"), chord("Ctrl+Shift+J"))
            .map(|t| t.0),
        Some(chord("Shift+Down"))
    );
    let km = keymap("[bindings]\n\"arrow.up\" = \"Down\"");
    assert_eq!(
        km.translate(fv, chord("Ctrl+J")).map(|t| t.0),
        Some(chord("Down"))
    );
    assert_eq!(
        km.translate(fv, chord("Down")).map(|t| t.0),
        Some(chord("Up"))
    );
}
#[test]
fn native_editing_wins_over_an_alias_in_a_field() {
    let km = keymap(LEFT_RIGHT_ALIASES);
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "Ctrl+J"),
        "run completion.next@path-bar (alias)"
    );
    let out = km.press(
        &mut KeyState::default(),
        &field("path-bar", mid_text()),
        1,
        chord("Ctrl+Shift+J"),
        &mut all,
    );
    assert_eq!(
        out,
        Outcome::Native {
            chord: chord("Ctrl+Shift+J"),
            translated: false
        }
    );
    assert_eq!(
        once(&km, &field("path-bar", at_end()), "Ctrl+Shift+K"),
        "run completion.accept-at-end@path-bar (alias)"
    );
}
#[test]
fn an_unclaimed_alias_tells_the_window_to_perform_the_arrow() {
    let km = keymap(LEFT_RIGHT_ALIASES);
    let nothing = &[
        ("media.seek.backward", Unavailable),
        ("scroll.left", Unavailable),
        ("focus.previous", Unavailable),
    ];
    let out = km.press(
        &mut KeyState::default(),
        &ctx("preview"),
        1,
        chord("Ctrl+Shift+J"),
        &mut avail(nothing),
    );
    assert_eq!(
        out,
        Outcome::Native {
            chord: chord("Left"),
            translated: true
        }
    );
}
#[test]
fn f3_tap_toggles_on_release_and_repeats_arm_nothing() {
    let km = keymap("");
    let mut st = KeyState::default();
    assert_eq!(press(&km, &mut st, &ctx("file-view"), 3, "F3"), "consumed");
    assert_eq!(press(&km, &mut st, &ctx("file-view"), 3, "F3"), "consumed");
    assert_eq!(press(&km, &mut st, &ctx("file-view"), 3, "F3"), "consumed");
    assert_eq!(release(&km, &mut st, 3), "run preview.toggle@");
    assert_eq!(release(&km, &mut st, 3), "ignored");
    assert!(st.gestures.is_idle());
}
#[test]
fn f3_held_with_arrows_steps_width_and_spends_the_tap() {
    let km = keymap("");
    let mut st = KeyState::default();
    let fv = ctx("file-view");
    assert_eq!(press(&km, &mut st, &fv, 3, "F3"), "consumed");
    assert_eq!(
        press(&km, &mut st, &fv, 9, "Left"),
        "run preview.width.wider@"
    );
    assert_eq!(
        press(&km, &mut st, &fv, 9, "Left"),
        "run preview.width.wider@"
    );
    assert_eq!(release(&km, &mut st, 9), "ignored");
    assert_eq!(
        press(&km, &mut st, &fv, 10, "Ctrl+Right"),
        "run preview.width.narrower@"
    );
    assert_eq!(release(&km, &mut st, 3), "consumed");
    assert_eq!(
        press(&km, &mut st, &fv, 9, "Left"),
        "run cursor.left@file-view"
    );
}
#[test]
fn a_secondary_at_its_limit_still_spends_the_tap() {
    let km = keymap("");
    let mut st = KeyState::default();
    let fv = ctx("file-view");
    press(&km, &mut st, &fv, 3, "F3");
    let limit = &[("preview.width.wider", Unavailable)];
    assert_eq!(
        show(km.press(&mut st, &fv, 9, chord("Left"), &mut avail(limit))),
        "consumed"
    );
    assert_eq!(release(&km, &mut st, 3), "consumed");
}
#[test]
fn f3_held_steps_width_even_from_a_text_field() {
    let km = keymap("");
    let mut st = KeyState::default();
    let pb = field("path-bar", mid_text());
    assert_eq!(press(&km, &mut st, &pb, 3, "F3"), "consumed");
    assert_eq!(
        press(&km, &mut st, &pb, 9, "Left"),
        "run preview.width.wider@"
    );
    assert_eq!(release(&km, &mut st, 3), "consumed");
    assert_eq!(press(&km, &mut st, &pb, 9, "Left"), "native");
}
#[test]
fn interrupts_cancel_a_held_key_without_running_its_release() {
    let km = keymap("");
    for reason in [
        Interrupt::WindowDeactivated,
        Interrupt::WindowDestroyed,
        Interrupt::PopupOpened,
        Interrupt::ScopeLost,
        Interrupt::ConfigReloaded,
    ] {
        let mut st = KeyState::default();
        press(&km, &mut st, &ctx("file-view"), 3, "F3");
        st.interrupt(reason);
        assert_eq!(release(&km, &mut st, 3), "ignored", "{reason:?}");
    }
    let mut st = KeyState::default();
    press(&km, &mut st, &ctx("file-view"), 3, "F3");
    st.interrupt(Interrupt::FocusChanged);
    assert_eq!(release(&km, &mut st, 3), "run preview.toggle@");
    let mut st = KeyState::default();
    press(&km, &mut st, &ctx("file-view"), 3, "F3");
    let newer = keymap_in(&DRAKE, "", 2);
    assert_eq!(release(&newer, &mut st, 3), "consumed");
}
#[test]
fn a_popup_bounds_held_keys_too() {
    let km = keymap("");
    let mut st = KeyState::default();
    assert_eq!(press(&km, &mut st, &ctx("popup"), 3, "F3"), "consumed");
    assert_eq!(release(&km, &mut st, 3), "ignored");
}
#[test]
fn f4_runs_once_per_physical_press() {
    let km = keymap("");
    let mut st = KeyState::default();
    let fv = ctx("file-view");
    assert_eq!(press(&km, &mut st, &fv, 4, "F4"), "run view.mode@");
    assert_eq!(press(&km, &mut st, &fv, 4, "F4"), "consumed");
    assert_eq!(release(&km, &mut st, 4), "consumed");
    assert_eq!(press(&km, &mut st, &fv, 4, "F4"), "run view.mode@");
}
#[test]
fn shift_f3_does_not_arm_f3() {
    let km = keymap("");
    let mut st = KeyState::default();
    let fv = ctx("file-view");
    assert_eq!(
        press(&km, &mut st, &fv, 3, "Shift+F3"),
        "run preview.theater@"
    );
    assert_eq!(
        press(&km, &mut st, &fv, 9, "Left"),
        "run cursor.left@file-view"
    );
    assert_eq!(release(&km, &mut st, 3), "ignored");
}
#[test]
fn rebinding_carries_the_timing_and_the_hold() {
    let km = keymap("[bindings]\n\"preview.toggle\" = \"F9\"");
    let mut st = KeyState::default();
    let fv = ctx("file-view");
    assert_eq!(press(&km, &mut st, &fv, 3, "F3"), "native");
    assert_eq!(press(&km, &mut st, &fv, 7, "F9"), "consumed");
    assert_eq!(
        press(&km, &mut st, &fv, 9, "Left"),
        "run preview.width.wider@"
    );
    assert_eq!(release(&km, &mut st, 7), "consumed");
    assert_eq!(press(&km, &mut st, &fv, 7, "F9"), "consumed");
    assert_eq!(release(&km, &mut st, 7), "run preview.toggle@");
    let km = keymap("[bindings]\n\"preview.width.wider\" = { keys = \"F10\", while-held = false }");
    assert!(km.warnings().is_empty(), "{:?}", km.warnings());
    assert_eq!(once(&km, &fv, "F10"), "run preview.width.wider@");
}
#[test]
fn invalid_gestures_warn_and_are_never_armed() {
    let km = keymap(
        "[bindings]\n\
         \"preview.toggle\" = { keys = \"F9\", repeat = true }\n\
         \"cut\" = { keys = \"F10\", while-held = \"nav.forward\" }\n\
         \"paste\" = { keys = \"F2\", while-held = \"nope\" }\n\
         \"view.mode\" = { keys = \"F4\", trigger = \"release\", while-held = \"preview.toggle\" }\n\
         \"copy\" = { keys = \"F6\", while-held = \"view.mode\" }\n\
         \"find\" = { keys = \"Ctrl+F\", trigger = \"sometimes\" }\n\
         \"nav.up\" = { keys = \"Alt+Up\", colour = \"red\" }\n\
         \"nav.back\" = { trigger = \"press\" }",
    );
    let problems: Vec<&GestureProblem> = km
        .warnings()
        .iter()
        .filter_map(|w| match w {
            Warning::BadGesture { problem, .. } => Some(problem),
            _ => None,
        })
        .collect();
    for want in [
        GestureProblem::ReleaseRepeat,
        GestureProblem::HolderNotRelease,
        GestureProblem::UnknownHolder("nope".into()),
        GestureProblem::NestedHold,
        GestureProblem::BadTrigger,
        GestureProblem::UnknownField("colour".into()),
        GestureProblem::BadKeys,
    ] {
        assert!(
            problems.contains(&&want),
            "missing {want:?} in {problems:?}"
        );
    }
    assert_eq!(
        km.chords(action("preview.toggle"), Catalogue::ROOT),
        vec![chord("F3")]
    );
    assert_eq!(
        km.chords(action("cut"), Catalogue::ROOT),
        vec![chord("Ctrl+X")]
    );
    let mut st = KeyState::default();
    assert_eq!(press(&km, &mut st, &ctx("file-view"), 7, "F9"), "native");
}
#[test]
fn popups_never_reach_the_window_behind_them() {
    let km = keymap("[bindings]\n\"file.trash\" = \"Escape\"\n\"view.refresh\" = \"Return\"");
    assert_eq!(
        names(km.candidates(&ctx("popup"), chord("Escape"))),
        ["cancel@popup"]
    );
    assert_eq!(
        names(km.candidates(&ctx("popup"), chord("Return"))),
        ["confirm.control@popup", "confirm@popup"]
    );
    assert_eq!(once(&km, &ctx("popup"), "F5"), "native");
    assert_eq!(
        once(&km, &field("popup.field", FieldFacts::default()), "Escape"),
        "run cancel@popup.field"
    );
    assert_eq!(once(&km, &ctx("menu"), "F2"), "consumed");
    let rows = [action("file.rename")];
    let menu = Context {
        permitted: &rows,
        ..ctx("menu")
    };
    assert_eq!(once(&km, &menu, "F2"), "run file.rename@menu");
    let km = keymap("[bindings]\n\"file.rename\" = \"Down\"");
    let menu = Context {
        permitted: &rows,
        ..ctx("menu")
    };
    assert_eq!(
        names(km.candidates(&menu, chord("Down"))),
        ["file.rename@menu", "move.down@menu"]
    );
}
#[test]
fn file_view_escape_is_one_compound_cancel_and_children_keep_their_own() {
    let km = keymap("");
    assert_eq!(
        names(km.candidates(&ctx("file-view"), chord("Escape"))),
        ["cancel@file-view"]
    );
    assert_eq!(
        names(km.candidates(&ctx("file-view.headers"), chord("Escape"))),
        ["cancel@file-view.headers"]
    );
    assert_eq!(
        once(&km, &ctx("file-view.headers"), "Tab"),
        "run focus.body@file-view.headers"
    );
    assert_eq!(
        once(&km, &ctx("file-view"), "Tab"),
        "run focus.headers@file-view"
    );
}
#[test]
fn ctrl_arrow_is_region_navigation_first_then_the_lists_own_motion() {
    let km = keymap("");
    assert_eq!(
        names(km.candidates(&ctx("file-view"), chord("Ctrl+Left"))),
        ["region.left@"]
    );
    assert_eq!(
        once(&km, &ctx("file-view"), "Ctrl+Left"),
        "run region.left@"
    );
    let no_region = &[("region.left", Unavailable)];
    let out = km.press(
        &mut KeyState::default(),
        &ctx("file-view"),
        1,
        chord("Ctrl+Left"),
        &mut avail(no_region),
    );
    assert_eq!(
        out,
        Outcome::Native {
            chord: chord("Ctrl+Left"),
            translated: false
        }
    );
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "Ctrl+Left"),
        "native"
    );
}
#[test]
fn ctrl_c_in_the_preview_document_never_copies_files() {
    let km = keymap("");
    assert_eq!(
        names(km.candidates(&ctx("preview"), chord("Ctrl+C"))),
        ["copy.selection@preview", "copy@"]
    );
    assert_eq!(
        once(&km, &ctx("preview"), "Ctrl+C"),
        "run copy.selection@preview"
    );
    let toolbar = &[("copy.selection", Unavailable)];
    let out = km.press(
        &mut KeyState::default(),
        &ctx("preview"),
        1,
        chord("Ctrl+C"),
        &mut avail(toolbar),
    );
    assert_eq!(show(out), "run copy@");
}
#[test]
fn space_prefers_media_then_the_native_meaning() {
    let km = keymap("");
    assert_eq!(
        names(km.candidates(&ctx("file-view"), chord("space"))),
        ["media.play-pause@file-view", "select.toggle@file-view"]
    );
    assert_eq!(
        names(km.candidates(&ctx("preview"), chord("space"))),
        ["media.play-pause@preview", "confirm.control@preview"]
    );
    assert_eq!(
        names(km.candidates(&ctx("header"), chord("space"))),
        ["confirm.control@header"]
    );
    let no_media = &[("media.play-pause", Unavailable)];
    let out = km.press(
        &mut KeyState::default(),
        &ctx("file-view"),
        1,
        chord("space"),
        &mut avail(no_media),
    );
    assert_eq!(show(out), "run select.toggle@file-view");
}
#[test]
fn ctrl_f_still_finds_although_type_ahead_is_in_its_family() {
    let km = keymap("");
    assert_eq!(
        names(km.candidates(&ctx("file-view"), chord("Ctrl+F"))),
        ["find@"]
    );
}
fn drake_keymap(user: &str) -> Keymap {
    keymap_in(&DRAKE, user, 1)
}
#[test]
fn a_local_binding_wins_without_arming_the_window_gesture() {
    let km = drake_keymap("[bindings.sidebar]\n\"confirm\" = \"F4\"");
    let mut st = KeyState::default();
    assert_eq!(
        press(&km, &mut st, &ctx("sidebar"), 4, "F4"),
        "run confirm@sidebar"
    );
    assert!(st.gestures.is_idle());
    assert_eq!(once(&km, &ctx("header"), "F4"), "run view.mode@");
}
#[test]
fn unavailable_local_action_falls_back_to_the_window_action() {
    let km = drake_keymap("[bindings.sidebar]\n\"menu.context\" = \"Ctrl+C\"");
    assert_eq!(
        once(&km, &ctx("sidebar"), "Ctrl+C"),
        "run menu.context@sidebar"
    );
    let unavailable = &[("menu.context", Unavailable)];
    let out = km.press(
        &mut KeyState::default(),
        &ctx("sidebar"),
        1,
        chord("Ctrl+C"),
        &mut avail(unavailable),
    );
    assert_eq!(show(out), "run copy@");
    let neither = &[("menu.context", Unavailable), ("copy", Unavailable)];
    let out = km.press(
        &mut KeyState::default(),
        &ctx("sidebar"),
        1,
        chord("Ctrl+C"),
        &mut avail(neither),
    );
    assert_eq!(show(out), "native");
}
#[test]
fn consumption_says_why() {
    let km = drake_keymap("[bindings.path-bar]\n\"delete.segment\" = []");
    let mut st = KeyState::default();
    let pb = field("path-bar", mid_text());
    assert_eq!(
        km.press(&mut st, &ctx("file-view"), 3, chord("F3"), &mut all),
        Outcome::Consumed(ConsumedBy::Gesture)
    );
    assert_eq!(
        km.press(&mut st, &ctx("file-view"), 3, chord("F3"), &mut all),
        Outcome::Consumed(ConsumedBy::Gesture)
    );
    assert_eq!(
        km.press(&mut st, &pb, 5, chord("Ctrl+BackSpace"), &mut all),
        Outcome::Consumed(ConsumedBy::DrakeKey)
    );
}
#[test]
fn text_fields_keep_gtks_own_editing_keys() {
    let km = drake_keymap("");
    let pb = field("path-bar", mid_text());
    for key in [
        "Ctrl+Z",
        "Ctrl+Shift+Z",
        "Ctrl+Y",
        "Ctrl+A",
        "Ctrl+Shift+Left",
        "Shift+Insert",
        "Menu",
    ] {
        assert_eq!(once(&km, &pb, key), "native", "{key} in the path bar");
        assert_eq!(
            once(&km, &field("file-view.rename", FieldFacts::default()), key),
            "native",
            "{key} in rename"
        );
    }
    assert_eq!(once(&km, &pb, "Alt+Left"), "run tab.previous@");
    assert_eq!(once(&km, &pb, "Ctrl+H"), "run view.hidden@");
    assert_eq!(once(&km, &pb, "Ctrl+L"), "run path-bar.edit@");
    assert_eq!(once(&km, &ctx("file-view"), "Ctrl+Z"), "run history.undo@");
}
#[test]
fn invoking_by_name_respects_the_same_boundaries_as_keys() {
    let km = drake_keymap("");
    let view_mode = action("view.mode");
    assert_eq!(
        km.eligible(view_mode, &ctx("file-view"))
            .map(hit_name)
            .as_deref(),
        Some("view.mode@")
    );
    assert_eq!(
        km.eligible(view_mode, &field("path-bar", mid_text()))
            .map(hit_name)
            .as_deref(),
        Some("view.mode@")
    );
    for modal in ["popup", "popup.field", "menu", "picker.filter"] {
        assert_eq!(km.eligible(view_mode, &ctx(modal)), None, "{modal}");
    }
    assert_eq!(
        km.eligible(action("cancel"), &ctx("popup"))
            .map(hit_name)
            .as_deref(),
        Some("cancel@popup")
    );
    assert_eq!(
        km.eligible(action("cancel.selection"), &ctx("file-view")),
        None
    );
    assert_eq!(km.eligible(action("arrow.down"), &ctx("file-view")), None);
}
fn spent(o: Outcome) -> bool {
    o == Outcome::Consumed(ConsumedBy::Spent)
}
#[test]
fn a_key_held_across_an_interrupt_stays_spent_until_released() {
    let km = drake_keymap("");
    let fv = ctx("file-view");
    for reason in [
        Interrupt::ModeChanged,
        Interrupt::PopupOpened,
        Interrupt::ConfigReloaded,
        Interrupt::ScopeLost,
    ] {
        let mut st = KeyState::default();
        assert_eq!(press(&km, &mut st, &fv, 3, "F3"), "consumed", "{reason:?}");
        st.interrupt(reason);
        assert!(
            spent(km.press(&mut st, &fv, 3, chord("F3"), &mut all)),
            "{reason:?}"
        );
        assert!(
            spent(km.press(&mut st, &fv, 3, chord("F3"), &mut all)),
            "{reason:?}"
        );
        assert_eq!(
            release(&km, &mut st, 3),
            "ignored",
            "{reason:?}: the release toggles nothing"
        );
        assert_eq!(press(&km, &mut st, &fv, 3, "F3"), "consumed", "{reason:?}");
        assert_eq!(
            release(&km, &mut st, 3),
            "run preview.toggle@",
            "{reason:?}"
        );
    }
}
#[test]
fn a_once_per_press_key_runs_once_across_an_interrupt() {
    let km = drake_keymap("");
    let fv = ctx("file-view");
    let mut st = KeyState::default();
    assert_eq!(press(&km, &mut st, &fv, 4, "F4"), "run view.mode@");
    st.interrupt(Interrupt::ModeChanged);
    assert!(
        spent(km.press(&mut st, &fv, 4, chord("F4"), &mut all)),
        "its repeat does not run view.mode again"
    );
    release(&km, &mut st, 4);
    assert_eq!(press(&km, &mut st, &fv, 4, "F4"), "run view.mode@");
}
#[test]
fn a_hold_dropped_by_a_focus_move_stays_spent() {
    let km = drake_keymap("");
    let fv = ctx("file-view");
    let mut st = KeyState::default();
    press(&km, &mut st, &fv, 3, "F3");
    st.focus_moved(&km, scope("popup"), false);
    st.focus_moved(&km, scope("file-view"), false);
    assert!(
        spent(km.press(&mut st, &fv, 3, chord("F3"), &mut all)),
        "the repeat does not arm again"
    );
    assert_eq!(release(&km, &mut st, 3), "ignored");
    assert_eq!(press(&km, &mut st, &fv, 3, "F3"), "consumed");
    assert_eq!(release(&km, &mut st, 3), "run preview.toggle@");
}
#[test]
fn a_spent_repeat_leaves_another_keys_pending_check() {
    let km = drake_keymap("");
    let mut st = KeyState::default();
    press(&km, &mut st, &ctx("file-view"), 3, "F3");
    st.interrupt(Interrupt::ModeChanged);
    let r = attempt(km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(SELECTION_ASYNC),
    ));
    assert!(spent(km.press(
        &mut st,
        &ctx("preview"),
        3,
        chord("F3"),
        &mut all
    )));
    assert!(
        km.reply(&mut st, r, Effect::NoEffect, &mut all).is_ok(),
        "the spent repeat superseded the pending check"
    );
}
#[test]
fn losing_the_keyboard_forgets_a_spent_key() {
    let km = drake_keymap("");
    let fv = ctx("file-view");
    for reason in [Interrupt::WindowDeactivated, Interrupt::WindowDestroyed] {
        let mut st = KeyState::default();
        press(&km, &mut st, &fv, 3, "F3");
        st.interrupt(reason);
        assert_eq!(press(&km, &mut st, &fv, 3, "F3"), "consumed", "{reason:?}");
        assert_eq!(
            release(&km, &mut st, 3),
            "run preview.toggle@",
            "{reason:?}"
        );
    }
}
#[test]
fn an_unarmed_repeating_key_keeps_repeating_after_an_interrupt() {
    let km = drake_keymap("");
    let fv = ctx("file-view");
    let mut st = KeyState::default();
    let first = press(&km, &mut st, &fv, 116, "Down");
    assert!(first.starts_with("run "), "{first}");
    st.interrupt(Interrupt::ConfigReloaded);
    assert_eq!(press(&km, &mut st, &fv, 116, "Down"), first);
}
#[test]
fn a_hold_survives_focus_moves_within_its_owning_scope_only() {
    let km = drake_keymap("");
    let mut st = KeyState::default();
    press(&km, &mut st, &ctx("file-view"), 3, "F3");
    st.focus_moved(&km, scope("preview"), false);
    st.focus_moved(&km, scope("path-bar"), false);
    assert_eq!(
        press(&km, &mut st, &ctx("path-bar"), 9, "Left"),
        "run preview.width.wider@"
    );
    assert_eq!(release(&km, &mut st, 3), "consumed");
    press(&km, &mut st, &ctx("file-view"), 3, "F3");
    st.focus_moved(&km, scope("popup"), false);
    assert_eq!(release(&km, &mut st, 3), "ignored");
    let km = keymap(
        "[bindings.file-view]\n\"select.toggle\" = { keys = \"F9\", trigger = \"release\" }",
    );
    let mut st = KeyState::default();
    assert_eq!(press(&km, &mut st, &ctx("file-view"), 7, "F9"), "consumed");
    st.focus_moved(&km, scope("file-view"), false);
    assert_eq!(release(&km, &mut st, 7), "run select.toggle@file-view");
    press(&km, &mut st, &ctx("file-view"), 7, "F9");
    st.focus_moved(&km, scope("sidebar"), false);
    assert_eq!(release(&km, &mut st, 7), "ignored");
    let r = attempt(km.press(
        &mut st,
        &ctx("preview"),
        1,
        chord("Escape"),
        &mut avail(SELECTION_ASYNC),
    ));
    st.focus_moved(&km, scope("preview"), false);
    assert_eq!(
        km.reply(&mut st, r, Effect::NoEffect, &mut all),
        Err(Stale::NothingPending)
    );
}
#[test]
fn window_keys_behind_a_dialog_reach_neither_the_window_nor_gtk() {
    let km = drake_keymap("");
    for key in ["Ctrl+Tab", "F6", "Ctrl+Left", "F4", "F5"] {
        let out = km.press(
            &mut KeyState::default(),
            &ctx("popup"),
            1,
            chord(key),
            &mut all,
        );
        assert_eq!(
            out,
            Outcome::Consumed(ConsumedBy::Boundary),
            "{key} in a dialog"
        );
    }
    assert_eq!(once(&km, &ctx("popup"), "Tab"), "run focus.next@popup");
    assert_eq!(
        once(&km, &field("popup.field", FieldFacts::default()), "Ctrl+Z"),
        "native"
    );
    assert_eq!(
        once(
            &km,
            &field("popup.field", FieldFacts::default()),
            "Ctrl+Left"
        ),
        "native"
    );
    assert_eq!(once(&km, &ctx("popup"), "F9"), "native");
    assert_eq!(once(&km, &ctx("menu"), "Ctrl+Tab"), "consumed");
    let on_button = Context {
        widget: WidgetClass::Button,
        ..ctx("popup")
    };
    for key in ["Left", "Right", "Up", "Down"] {
        assert_eq!(
            once(&km, &on_button, key),
            "native",
            "{key} on a dialog button"
        );
    }
}
#[test]
fn an_alias_cannot_take_a_native_source_chord_in_a_field() {
    for source in ["Ctrl+Z", "Ctrl+C", "Ctrl+A", "Ctrl+Left"] {
        let km = keymap(&format!("[bindings]\n\"arrow.down\" = \"{source}\""));
        for name in [
            "path-bar",
            "file-view.rename",
            "picker.filter",
            "menu.picker.filter",
        ] {
            assert_eq!(
                once(&km, &field(name, mid_text()), source),
                "native",
                "{source} in {name}"
            );
        }
        assert_eq!(
            once(&km, &ctx("file-view"), source),
            "run cursor.down@file-view (alias)"
        );
    }
    let km = keymap("[bindings]\n\"arrow.down\" = \"Ctrl+BackSpace\"");
    let selected = FieldFacts {
        selection: true,
        ..mid_text()
    };
    assert_eq!(
        once(&km, &field("path-bar", selected), "Ctrl+BackSpace"),
        "native"
    );
    assert_eq!(
        once(&km, &field("path-bar", mid_text()), "Ctrl+BackSpace"),
        "run completion.next@path-bar (alias)"
    );
}
#[test]
fn default_hold_dependencies_are_checked_after_local_inheritance() {
    let km = keymap(
        r#"[bindings.path-bar]
"preview.toggle" = { keys = "F3", trigger = "press", repeat = false }
"#,
    );
    assert!(km
        .warnings()
        .iter()
        .any(|w| matches!(w, Warning::BadGesture {
        scope, action, problem: GestureProblem::HolderNotRelease, ..
    } if scope == "path-bar" && action == "preview.width.wider")));
    assert_eq!(
        km.chords(action("preview.width.wider"), scope("path-bar")),
        [] as [Chord; 0]
    );
    assert_ne!(
        km.chords(action("preview.width.wider"), scope("file-view")),
        [] as [Chord; 0]
    );
    let mut state = KeyState::default();
    assert_eq!(
        press(&km, &mut state, &ctx("file-view"), 3, "F3"),
        "consumed"
    );
    assert_eq!(
        press(&km, &mut state, &ctx("file-view"), 9, "Left"),
        "run preview.width.wider@"
    );
    let km = keymap("[bindings.path-bar]\n\"preview.toggle\" = \"F9\"");
    assert!(km.warnings().is_empty(), "{:?}", km.warnings());
    assert_ne!(
        km.chords(action("preview.width.wider"), scope("path-bar")),
        [] as [Chord; 0]
    );
}
#[test]
fn default_holds_reject_unbound_holders_but_can_be_explicitly_removed() {
    let km = keymap(
        r#"[bindings]
"preview.toggle" = []
"preview.width.wider" = { keys = "F9", while-held = false }
"#,
    );
    assert!(km
        .warnings()
        .iter()
        .any(|w| matches!(w, Warning::BadGesture {
        action, problem: GestureProblem::HolderNotRelease, ..
    } if action == "preview.width.narrower")));
    assert_eq!(
        km.chords(action("preview.width.narrower"), Catalogue::ROOT),
        [] as [Chord; 0]
    );
    assert_eq!(
        once(&km, &ctx("file-view"), "F9"),
        "run preview.width.wider@"
    );
}
#[test]
fn a_family_cannot_give_release_actions_repeat_timing() {
    let km = keymap(
        r#"[bindings]
"preview" = { keys = "F9", repeat = true }
"#,
    );
    assert!(km
        .warnings()
        .iter()
        .any(|w| matches!(w, Warning::BadGesture {
        action, problem: GestureProblem::ReleaseRepeat, ..
    } if action == "preview.toggle")));
    assert_eq!(
        km.chords(action("preview.toggle"), Catalogue::ROOT),
        [] as [Chord; 0]
    );
    assert_eq!(
        km.chords(action("preview.width.wider"), Catalogue::ROOT),
        [] as [Chord; 0]
    );
}
fn on(widget: WidgetClass, name: &str) -> Context<'static> {
    Context {
        widget,
        ..ctx(name)
    }
}
fn native_blocked(km: &Keymap, c: &Context, key: &str) -> bool {
    km.press(&mut KeyState::default(), c, 1, chord(key), &mut all)
        == Outcome::Consumed(ConsumedBy::NativeBlocked)
}
#[test]
fn gtks_native_list_routes_follow_the_bindings() {
    let list = on(WidgetClass::ListItem, "file-view");
    let km = drake_keymap("");
    assert_eq!(once(&km, &list, "Ctrl+A"), "run select.all@file-view");
    assert_eq!(once(&km, &list, "Ctrl+slash"), "run select.all@file-view");
    assert_eq!(once(&km, &list, "Return"), "run confirm@file-view");
    let km = drake_keymap("[bindings.file-view]\n\"select.all\" = []\n\"confirm\" = []");
    assert!(native_blocked(&km, &list, "Ctrl+A"));
    assert!(native_blocked(&km, &list, "Ctrl+slash"));
    assert!(native_blocked(&km, &list, "Return"));
    let km = drake_keymap("[bindings.file-view]\n\"select.all\" = \"F9\"");
    assert_eq!(once(&km, &list, "F9"), "run select.all@file-view");
    assert!(native_blocked(&km, &list, "Ctrl+A"));
    let km =
        drake_keymap("[bindings.file-view]\n\"select.all\" = \"F9\"\n\"select.none\" = \"Ctrl+A\"");
    assert_eq!(once(&km, &list, "Ctrl+A"), "run select.none@file-view");
    let km = mode_keymap_in(
        &DRAKE,
        "[bindings.file-view]\n\"move.down\" = []",
        1,
        "shallow",
    );
    assert!(native_blocked(&km, &list, "Down"));
    assert_eq!(once(&km, &list, "Up"), "run move.up@file-view");
    let km = drake_keymap("");
    assert_eq!(once(&km, &list, "Down"), "run cursor.down@file-view");
}
#[test]
fn ctrl_alt_arrows_do_what_ctrl_arrows_do_in_each_mode() {
    let list = on(WidgetClass::ListItem, "file-view");
    let shallow = mode_keymap_in(&DRAKE, "", 1, "shallow");
    let deep = drake_keymap("");
    for dir in ["Up", "Down", "Left", "Right"] {
        let ctrl = format!("Ctrl+{dir}");
        let ctrl_alt = format!("Ctrl+Alt+{dir}");
        for km in [&shallow, &deep] {
            assert_eq!(
                once(km, &list, &ctrl_alt),
                once(km, &list, &ctrl),
                "{ctrl_alt}"
            );
        }
        assert_eq!(
            once(&shallow, &list, &ctrl_alt),
            format!("run cursor.{}@file-view", dir.to_lowercase())
        );
        assert_eq!(
            once(&deep, &list, &ctrl_alt),
            format!("run region.{}@", dir.to_lowercase())
        );
    }
}
#[test]
fn each_mode_gives_the_file_view_s_keys_its_own_meaning() {
    let list = on(WidgetClass::ListItem, "file-view");
    let shallow = mode_keymap_in(&DRAKE, "", 1, "shallow");
    assert_eq!(once(&shallow, &list, "Down"), "run move.down@file-view");
    assert_eq!(once(&shallow, &list, "Home"), "run move.first@file-view");
    assert_eq!(
        once(&shallow, &list, "Ctrl+Down"),
        "run cursor.down@file-view"
    );
    assert_eq!(
        once(&shallow, &list, "Shift+Down"),
        "run select.extend.down@file-view"
    );
    assert_eq!(
        once(&shallow, &list, "Shift+End"),
        "run select.extend.last@file-view"
    );
    assert!(shallow
        .translate(scope("file-view"), chord("Ctrl+J"))
        .is_none());
    assert!(native_blocked(&shallow, &list, "Ctrl+Shift+Down"));
    let normal = drake_keymap("");
    assert_eq!(once(&normal, &list, "Down"), "run cursor.down@file-view");
    assert_eq!(once(&normal, &list, "Home"), "run cursor.first@file-view");
    assert_eq!(once(&normal, &list, "Ctrl+Down"), "run region.down@");
    assert_eq!(
        once(&normal, &list, "Shift+Down"),
        "run select.grow.down@file-view"
    );
    assert_eq!(
        once(&normal, &list, "Ctrl+Shift+Down"),
        "run select.shrink.down@file-view"
    );
    assert_eq!(
        once(&normal, &list, "Ctrl+J"),
        "run cursor.down@file-view (alias)"
    );
    let sidebar = on(WidgetClass::ListBoxRow, "sidebar");
    assert_eq!(once(&shallow, &sidebar, "Down"), "run move.down@sidebar");
    assert_eq!(once(&normal, &sidebar, "Down"), "run move.down@sidebar");
}
#[test]
fn native_routes_depend_on_the_focused_widget() {
    let km = drake_keymap("[bindings.file-view.headers]\n\"confirm\" = \"Return\"");
    let header = on(WidgetClass::Button, "file-view.headers");
    assert!(native_blocked(&km, &header, "space"));
    assert_eq!(
        once(&km, &header, "Return"),
        "run confirm@file-view.headers"
    );
    let km = drake_keymap("");
    let no_media = &[("media.play-pause", Unavailable)];
    let out = km.press(
        &mut KeyState::default(),
        &on(WidgetClass::ListItem, "file-view"),
        1,
        chord("space"),
        &mut avail(no_media),
    );
    assert_eq!(show(out), "run select.toggle@file-view");
    let km = drake_keymap("[bindings.file-view]\n\"select.all\" = []");
    assert_eq!(
        once(&km, &on(WidgetClass::Other, "file-view"), "Ctrl+A"),
        "native"
    );
    let km = drake_keymap("[bindings.header]\n\"confirm.control\" = []");
    assert!(native_blocked(
        &km,
        &on(WidgetClass::Button, "header"),
        "Return"
    ));
}
#[test]
fn exact_chords_in_the_file_view_before_and_after() {
    let km = drake_keymap("");
    let list = on(WidgetClass::ListItem, "file-view");
    for key in ["Shift+Escape", "Alt+Escape", "Ctrl+Escape"] {
        assert_eq!(once(&km, &list, key), "native", "{key}");
    }
    assert_eq!(once(&km, &list, "Alt+Down"), "native");
    assert_eq!(once(&km, &list, "Alt+Up"), "run focus.tabs@");
    assert_eq!(once(&km, &list, "Ctrl+Shift+BackSpace"), "run nav.up@");
    assert_eq!(once(&km, &list, "Ctrl+Down"), "run region.down@");
    let km = drake_keymap("[bindings]\n\"region.down\" = []");
    assert!(native_blocked(&km, &list, "Ctrl+Down"));
    let km = drake_keymap(
        "[bindings]\n\"region.down\" = []\n[bindings.file-view]\n\"cursor.down\" = \"Ctrl+Down\"",
    );
    assert_eq!(once(&km, &list, "Ctrl+Down"), "run cursor.down@file-view");
}
#[test]
fn the_preview_resolves_by_focused_widget() {
    let km = drake_keymap(LEFT_RIGHT_ALIASES);
    let doc = on(WidgetClass::Document, "preview");
    let seek = on(WidgetClass::Range, "preview");
    let button = on(WidgetClass::Button, "preview");
    let in_doc = &[
        ("media.seek.forward", Unavailable),
        ("media.seek.backward", Unavailable),
    ];
    let on_seek = &[
        ("scroll.up", Unavailable),
        ("scroll.down", Unavailable),
        ("scroll.left", Unavailable),
        ("scroll.right", Unavailable),
    ];
    let on_button = &[
        ("scroll.left", Unavailable),
        ("scroll.right", Unavailable),
        ("scroll.up", Unavailable),
        ("scroll.down", Unavailable),
        ("media.seek.forward", Unavailable),
        ("media.seek.backward", Unavailable),
    ];
    let run = |c: &Context, key: &str, a: &'static [(&'static str, Availability)]| {
        show(km.press(&mut KeyState::default(), c, 1, chord(key), &mut avail(a)))
    };
    assert_eq!(run(&doc, "Down", in_doc), "run scroll.down@preview");
    assert_eq!(
        run(&doc, "Ctrl+J", in_doc),
        "run scroll.down@preview (alias)"
    );
    assert_eq!(run(&seek, "Up", on_seek), "run media.seek.forward@preview");
    assert_eq!(
        run(&seek, "Ctrl+Shift+J", on_seek),
        "run media.seek.backward@preview (alias)"
    );
    assert_eq!(run(&button, "Down", on_button), "run focus.next@preview");
    assert_eq!(run(&button, "Tab", on_button), "run focus.next@preview");
    assert_eq!(once(&km, &doc, "Ctrl+C"), "run copy.selection@preview");
    assert_eq!(
        names(km.candidates(&doc, chord("Escape"))),
        [
            "cancel.selection@preview",
            "cancel.theater@preview",
            "cancel@preview"
        ]
    );
}
#[test]
fn gtks_native_preview_routes_follow_the_bindings() {
    let km = drake_keymap("[bindings.preview]\n\"scroll.down\" = []");
    let doc = on(WidgetClass::Document, "preview");
    let only = &[
        ("focus.next", Unavailable),
        ("media.seek.backward", Unavailable),
    ];
    let out = km.press(
        &mut KeyState::default(),
        &doc,
        1,
        chord("Down"),
        &mut avail(only),
    );
    assert_eq!(out, Outcome::Consumed(ConsumedBy::NativeBlocked));
    let km = drake_keymap("[bindings.preview]\n\"media.seek.forward\" = \"F9\"");
    let seek = on(WidgetClass::Range, "preview");
    let not_toolbar = &[
        ("focus.next", Unavailable),
        ("focus.previous", Unavailable),
        ("scroll.right", Unavailable),
        ("scroll.up", Unavailable),
    ];
    for key in ["Right", "Up"] {
        let out = km.press(
            &mut KeyState::default(),
            &seek,
            1,
            chord(key),
            &mut avail(not_toolbar),
        );
        assert_eq!(out, Outcome::Consumed(ConsumedBy::NativeBlocked), "{key}");
    }
    assert_eq!(once(&km, &seek, "F9"), "run media.seek.forward@preview");
    let km =
        drake_keymap("[bindings.preview]\n\"confirm.control\" = []\n\"media.play-pause\" = []");
    let button = on(WidgetClass::Button, "preview");
    assert!(native_blocked(&km, &button, "Return"));
    assert!(native_blocked(&km, &button, "space"));
    let km = drake_keymap("[bindings.preview]\n\"copy.selection\" = []");
    let no_file_copy = &[("copy", Unavailable)];
    let out = km.press(
        &mut KeyState::default(),
        &doc,
        1,
        chord("Ctrl+C"),
        &mut avail(no_file_copy),
    );
    assert_eq!(out, Outcome::Consumed(ConsumedBy::NativeBlocked));
}
#[test]
fn sidebar_bindings_replace_native_row_routes() {
    let row = on(WidgetClass::ListBoxRow, "sidebar");
    for (action, key) in [
        ("confirm", "Return"),
        ("select.toggle", "Ctrl+space"),
        ("move.down", "Down"),
        ("move.up", "Up"),
        ("move.left", "Left"),
        ("move.right", "Right"),
        ("focus.next-group", "Tab"),
        ("focus.previous-group", "Shift+Tab"),
    ] {
        assert_eq!(
            once(&drake_keymap(""), &row, key),
            format!("run {action}@sidebar")
        );
        let unbound = format!("[bindings.sidebar]\n\"{action}\" = []");
        assert!(native_blocked(&drake_keymap(&unbound), &row, key));
        let rebound = format!("[bindings.sidebar]\n\"{action}\" = \"F9\"");
        let km = drake_keymap(&rebound);
        assert!(native_blocked(&km, &row, key));
        assert_eq!(once(&km, &row, "F9"), format!("run {action}@sidebar"));
        let reused = format!("{rebound}\n\"menu.context\" = \"{key}\"");
        assert_eq!(
            once(&drake_keymap(&reused), &row, key),
            "run menu.context@sidebar"
        );
    }
    let km = drake_keymap("");
    assert!(native_blocked(&km, &row, "Shift+Down"));
    assert_eq!(once(&km, &row, "Alt+Tab"), "native");
}
#[test]
fn header_bindings_replace_native_button_routes() {
    let button = on(WidgetClass::Button, "header");
    for (action, key) in [
        ("confirm.control", "Return"),
        ("confirm.control", "space"),
        ("focus.next", "Tab"),
        ("focus.next", "Right"),
        ("focus.previous", "Shift+Tab"),
        ("focus.previous", "Left"),
    ] {
        assert_eq!(
            once(&drake_keymap(""), &button, key),
            format!("run {action}@header")
        );
        let unbound = format!("[bindings.header]\n\"{action}\" = []");
        assert!(native_blocked(&drake_keymap(&unbound), &button, key));
        let rebound = format!("[bindings.header]\n\"{action}\" = \"F9\"");
        let km = drake_keymap(&rebound);
        assert!(native_blocked(&km, &button, key));
        assert_eq!(once(&km, &button, "F9"), format!("run {action}@header"));
        let other = if action == "confirm.control" {
            "focus.next"
        } else {
            "confirm.control"
        };
        let reused = format!("{rebound}\n\"{other}\" = \"{key}\"");
        assert_eq!(
            once(&drake_keymap(&reused), &button, key),
            format!("run {other}@header")
        );
    }
    let km = drake_keymap("");
    assert_eq!(once(&km, &button, "Alt+Left"), "run tab.previous@");
    assert_eq!(once(&km, &button, "Alt+Right"), "run tab.next@");
    assert_eq!(once(&km, &button, "Alt+Down"), "native");
}
#[test]
fn path_bar_keys_run_through_the_resolver() {
    let km = drake_keymap("");
    let pb = field("path-bar", mid_text());
    for (key, action) in [
        ("Return", "confirm"),
        ("KP_Enter", "confirm"),
        ("Escape", "cancel"),
        ("Tab", "completion.accept"),
        ("Shift+Tab", "completion.next"),
        ("Down", "completion.next"),
        ("Up", "completion.previous"),
        ("Ctrl+BackSpace", "delete.segment"),
    ] {
        assert_eq!(
            once(&km, &pb, key),
            format!("run {action}@path-bar"),
            "{key}"
        );
    }
    assert_eq!(
        once(&km, &field("path-bar", at_end()), "Right"),
        "run completion.accept-at-end@path-bar"
    );
}
#[test]
fn path_bar_chords_are_exact() {
    let km = drake_keymap("");
    let pb = field("path-bar", mid_text());
    let in_text = &[("region.up", Unavailable), ("region.down", Unavailable)];
    for key in [
        "Shift+Escape",
        "Ctrl+Escape",
        "Alt+Escape",
        "Alt+Tab",
        "Shift+Return",
        "Ctrl+Return",
        "Alt+Return",
    ] {
        let out = km.press(
            &mut KeyState::default(),
            &pb,
            1,
            chord(key),
            &mut avail(in_text),
        );
        assert_eq!(show(out), "native", "{key}");
    }
    for key in ["Ctrl+Up", "Ctrl+Down", "Shift+Up", "Shift+Down", "Alt+Down"] {
        let out = km.press(
            &mut KeyState::default(),
            &pb,
            1,
            chord(key),
            &mut avail(in_text),
        );
        assert_eq!(out, Outcome::Consumed(ConsumedBy::DrakeKey), "{key}");
    }
    assert_eq!(once(&km, &pb, "Alt+Up"), "run focus.tabs@");
}
#[test]
fn path_bar_unbinding_and_rebinding_hold() {
    let pb = field("path-bar", mid_text());
    let km = drake_keymap("[bindings.path-bar]\n\"confirm\" = []\n\"cancel\" = []");
    for key in ["Return", "KP_Enter", "Escape"] {
        let out = km.press(&mut KeyState::default(), &pb, 1, chord(key), &mut all);
        assert_eq!(out, Outcome::Consumed(ConsumedBy::DrakeKey), "{key}");
    }
    let km = drake_keymap("[bindings.path-bar]\n\"confirm\" = \"F9\"");
    assert_eq!(once(&km, &pb, "F9"), "run confirm@path-bar");
    assert_eq!(once(&km, &pb, "Return"), "consumed");
    let km = drake_keymap(
        "[bindings.path-bar]\n\"confirm\" = \"F9\"\n\"completion.accept\" = \"Return\"",
    );
    assert_eq!(once(&km, &pb, "Return"), "run completion.accept@path-bar");
}
fn inline_rename() -> Context<'static> {
    field(
        "file-view.rename",
        FieldFacts {
            inline: true,
            ..FieldFacts::default()
        },
    )
}
fn popover_rename() -> Context<'static> {
    Context {
        boundary: true,
        ..field("file-view.rename", FieldFacts::default())
    }
}
#[test]
fn rename_keys_run_through_the_resolver_inline_and_in_the_popover() {
    let km = drake_keymap("");
    for c in [inline_rename(), popover_rename()] {
        for (key, action) in [
            ("Escape", "cancel"),
            ("Return", "confirm"),
            ("KP_Enter", "confirm"),
            ("Up", "confirm.step-up"),
            ("Down", "confirm.step-down"),
        ] {
            assert_eq!(
                once(&km, &c, key),
                format!("run {action}@file-view.rename"),
                "{key}"
            );
        }
        assert_eq!(
            once(&km, &c, "Ctrl+J"),
            "run confirm.step-down@file-view.rename (alias)"
        );
        assert_eq!(once(&km, &c, "Ctrl+Z"), "native", "text undo stays GTK's");
    }
    for key in ["Page_Down", "Ctrl+Page_Up"] {
        assert_eq!(once(&km, &inline_rename(), key), "consumed", "{key} inline");
        assert_eq!(
            once(&km, &popover_rename(), key),
            "native",
            "{key} in the popover"
        );
    }
}
#[test]
fn rename_chords_are_exact_and_keep_their_reach() {
    let km = drake_keymap("");
    let in_text = &[("region.up", Unavailable), ("region.down", Unavailable)];
    for key in ["Shift+Escape", "Ctrl+Escape"] {
        let out = km.press(
            &mut KeyState::default(),
            &inline_rename(),
            1,
            chord(key),
            &mut avail(in_text),
        );
        assert_eq!(show(out), "native", "{key} inline");
    }
    for key in ["Shift+Up", "Ctrl+Down", "Shift+Down", "Ctrl+Shift+Up"] {
        let out = km.press(
            &mut KeyState::default(),
            &inline_rename(),
            1,
            chord(key),
            &mut avail(in_text),
        );
        assert_eq!(out, Outcome::Consumed(ConsumedBy::DrakeKey), "{key} inline");
    }
    assert_eq!(once(&km, &inline_rename(), "Alt+Up"), "run focus.tabs@");
    assert_eq!(once(&km, &inline_rename(), "F5"), "run view.refresh@");
    for key in ["F5", "Ctrl+H", "F2"] {
        let out = km.press(
            &mut KeyState::default(),
            &popover_rename(),
            1,
            chord(key),
            &mut all,
        );
        assert_eq!(
            out,
            Outcome::Consumed(ConsumedBy::Boundary),
            "{key} in the popover"
        );
    }
    assert_eq!(
        once(&km, &popover_rename(), "Alt+Up"),
        "consumed",
        "the field's Up, nav.up kept out"
    );
    for key in ["Shift+Escape", "Ctrl+Escape", "Alt+Escape"] {
        let out = km.press(
            &mut KeyState::default(),
            &popover_rename(),
            1,
            chord(key),
            &mut all,
        );
        assert_eq!(
            out,
            Outcome::Consumed(ConsumedBy::DrakeKey),
            "{key} in the popover"
        );
    }
    let mut st = KeyState::default();
    assert_eq!(press(&km, &mut st, &popover_rename(), 3, "F3"), "consumed");
    assert_eq!(
        release(&km, &mut st, 3),
        "ignored",
        "a boundary arms no window hold"
    );
}
#[test]
fn rename_unbinding_and_rebinding_hold() {
    let km = drake_keymap("[bindings.file-view.rename]\n\"cancel\" = []\n\"confirm\" = []");
    for c in [inline_rename(), popover_rename()] {
        for key in ["Escape", "Return", "KP_Enter"] {
            let out = km.press(&mut KeyState::default(), &c, 1, chord(key), &mut all);
            assert_eq!(out, Outcome::Consumed(ConsumedBy::DrakeKey), "{key}");
        }
    }
    let km = drake_keymap(
        "[bindings.file-view.rename]\n\"cancel\" = \"F9\"\n\"confirm.step-down\" = \"Escape\"",
    );
    for c in [inline_rename(), popover_rename()] {
        assert_eq!(once(&km, &c, "F9"), "run cancel@file-view.rename");
        assert_eq!(
            once(&km, &c, "Escape"),
            "run confirm.step-down@file-view.rename"
        );
        assert_eq!(once(&km, &c, "Down"), "consumed");
    }
}
#[test]
fn moving_onto_a_boundary_surface_cancels_a_window_hold() {
    let km = drake_keymap("");
    let mut st = KeyState::default();
    assert_eq!(press(&km, &mut st, &ctx("file-view"), 3, "F3"), "consumed");
    st.focus_moved(&km, scope("file-view.rename"), false);
    assert!(
        !st.gestures.is_idle(),
        "inline rename keeps the window's F3"
    );
    st.focus_moved(&km, scope("file-view.rename"), true);
    assert!(st.gestures.is_idle(), "the rename popover cancels it");
    assert_eq!(release(&km, &mut st, 3), "ignored");
}
#[test]
fn preview_find_keys_run_through_the_resolver() {
    let km = drake_keymap("");
    let find = field("preview.find", FieldFacts::default());
    for (key, action) in [
        ("Return", "find.next"),
        ("KP_Enter", "find.next"),
        ("Shift+Return", "find.previous"),
        ("Shift+KP_Enter", "find.previous"),
        ("Escape", "cancel"),
    ] {
        assert_eq!(
            once(&km, &find, key),
            format!("run {action}@preview.find"),
            "{key}"
        );
    }
    for key in [
        "Ctrl+Return",
        "Alt+Return",
        "Ctrl+Shift+Return",
        "Shift+Escape",
        "Ctrl+Escape",
    ] {
        assert_eq!(once(&km, &find, key), "native", "{key}");
    }
    let km = drake_keymap("[bindings.preview.find]\n\"find.next\" = []\n\"cancel\" = []");
    for key in ["Return", "KP_Enter", "Escape"] {
        let out = km.press(&mut KeyState::default(), &find, 1, chord(key), &mut all);
        assert_eq!(out, Outcome::Consumed(ConsumedBy::DrakeKey), "{key}");
    }
    let km =
        drake_keymap("[bindings.preview.find]\n\"find.next\" = \"F9\"\n\"cancel\" = \"Return\"");
    assert_eq!(once(&km, &find, "F9"), "run find.next@preview.find");
    assert_eq!(once(&km, &find, "Return"), "run cancel@preview.find");
}
fn in_popover(c: Context<'static>) -> Context<'static> {
    Context {
        widget: WidgetClass::Popover,
        ..c
    }
}
#[test]
fn menu_keys_run_through_the_resolver() {
    let km = drake_keymap("");
    let menu = in_popover(ctx("menu"));
    for (key, action) in [
        ("Down", "move.down"),
        ("Up", "move.up"),
        ("Return", "confirm"),
        ("KP_Enter", "confirm"),
        ("Escape", "cancel"),
        ("Left", "menu.back"),
        ("Right", "menu.drill"),
        ("Menu", "menu.close"),
    ] {
        assert_eq!(once(&km, &menu, key), format!("run {action}@menu"), "{key}");
    }
    let picker = in_popover(field("picker.filter", FieldFacts::default()));
    for (key, action) in [
        ("Down", "move.down"),
        ("Up", "move.up"),
        ("Return", "confirm"),
        ("Escape", "cancel"),
    ] {
        assert_eq!(
            once(&km, &picker, key),
            format!("run {action}@picker.filter"),
            "{key}"
        );
        let drill = in_popover(field("menu.picker.filter", FieldFacts::default()));
        assert_eq!(
            once(&km, &drill, key),
            format!("run {action}@menu.picker.filter"),
            "{key}"
        );
    }
    let target = field("popup.link.target", mid_text());
    for (key, action) in [
        ("Return", "confirm"),
        ("KP_Enter", "confirm"),
        ("Tab", "completion.accept"),
        ("Escape", "cancel"),
    ] {
        assert_eq!(
            once(&km, &target, key),
            format!("run {action}@popup.link.target"),
            "{key}"
        );
    }
}
#[test]
fn a_menu_row_hotkey_is_a_permitted_action_at_the_menu_scope() {
    let rows = [action("file.rename"), action("copy")];
    let menu = Context {
        permitted: &rows,
        ..in_popover(ctx("menu"))
    };
    let km = drake_keymap("");
    assert_eq!(once(&km, &menu, "F2"), "run file.rename@menu");
    assert_eq!(once(&km, &menu, "Ctrl+C"), "run copy@menu");
    assert_eq!(once(&km, &menu, "F5"), "consumed");
    let km = drake_keymap("[bindings.menu]\n\"file.rename\" = \"F9\"");
    assert_eq!(once(&km, &menu, "F9"), "run file.rename@menu");
    assert_eq!(once(&km, &menu, "F2"), "native");
    assert_eq!(once(&km, &ctx("file-view"), "F2"), "run file.rename@");
    let km = drake_keymap("[bindings.menu]\n\"copy\" = []");
    assert_eq!(once(&km, &menu, "Ctrl+C"), "native");
}
#[test]
fn menu_chords_are_exact_and_unbinding_holds() {
    let km = drake_keymap("");
    let menu = in_popover(ctx("menu"));
    for key in ["Shift+Escape", "Ctrl+Escape", "Alt+Escape"] {
        let out = km.press(&mut KeyState::default(), &menu, 1, chord(key), &mut all);
        assert_eq!(out, Outcome::Consumed(ConsumedBy::NativeBlocked), "{key}");
        let picker = in_popover(field("picker.filter", FieldFacts::default()));
        let out = km.press(&mut KeyState::default(), &picker, 1, chord(key), &mut all);
        assert_eq!(
            out,
            Outcome::Consumed(ConsumedBy::NativeBlocked),
            "{key} in a picker"
        );
    }
    assert_eq!(once(&km, &menu, "Ctrl+Down"), "consumed");
    assert_eq!(once(&km, &menu, "Shift+Down"), "native");
    assert_eq!(once(&km, &menu, "Shift+Return"), "native");
    let km = drake_keymap("[bindings.menu]\n\"move.down\" = []\n\"cancel\" = []");
    for key in ["Down", "Ctrl+Down", "Escape"] {
        let out = km.press(&mut KeyState::default(), &menu, 1, chord(key), &mut all);
        assert!(matches!(out, Outcome::Consumed(_)), "{key}: {out:?}");
    }
    let km = drake_keymap("[bindings.menu]\n\"move.down\" = \"F9\"\n\"menu.close\" = \"Down\"");
    assert_eq!(once(&km, &menu, "F9"), "run move.down@menu");
    assert_eq!(once(&km, &menu, "Down"), "run menu.close@menu");
}
#[test]
fn centred_dialog_keys_run_through_the_resolver() {
    let km = drake_keymap("");
    let on_button = Context {
        widget: WidgetClass::Button,
        ..ctx("popup")
    };
    let not_a_button = &[("confirm.control", Unavailable)];
    assert_eq!(once(&km, &on_button, "Return"), "run confirm.control@popup");
    assert_eq!(once(&km, &on_button, "space"), "run confirm.control@popup");
    let out = km.press(
        &mut KeyState::default(),
        &ctx("popup"),
        1,
        chord("Return"),
        &mut avail(not_a_button),
    );
    assert_eq!(show(out), "run confirm@popup");
    let form = field("popup.field", FieldFacts::default());
    for (key, action) in [
        ("Return", "confirm"),
        ("KP_Enter", "confirm"),
        ("Escape", "cancel"),
    ] {
        assert_eq!(
            once(&km, &form, key),
            format!("run {action}@popup.field"),
            "{key}"
        );
    }
    for key in ["Shift+Return", "Ctrl+Escape", "Shift+Escape"] {
        let out = km.press(
            &mut KeyState::default(),
            &ctx("popup"),
            1,
            chord(key),
            &mut avail(not_a_button),
        );
        assert_eq!(show(out), "native", "{key}");
    }
    let km = drake_keymap(
        "[bindings.popup]\n\"confirm\" = []\n\"confirm.control\" = []\n\"cancel\" = []",
    );
    for key in ["Return", "space"] {
        let out = km.press(
            &mut KeyState::default(),
            &on_button,
            1,
            chord(key),
            &mut all,
        );
        assert_eq!(out, Outcome::Consumed(ConsumedBy::NativeBlocked), "{key}");
    }
    assert_eq!(once(&km, &on_button, "Escape"), "native");
    for key in ["Return", "Escape"] {
        let out = km.press(&mut KeyState::default(), &form, 1, chord(key), &mut all);
        assert_eq!(
            out,
            Outcome::Consumed(ConsumedBy::DrakeKey),
            "{key} in a field"
        );
    }
    let km = drake_keymap("[bindings.popup]\n\"cancel\" = \"F9\"\n\"focus.next\" = \"Escape\"");
    assert_eq!(once(&km, &on_button, "F9"), "run cancel@popup");
    assert_eq!(once(&km, &on_button, "Escape"), "run focus.next@popup");
}
#[test]
fn named_character_arguments_match_printable_fallback() {
    for c in ['a', 'é', '界', '🦆'] {
        assert!(Kind::Printable.accepts_character(Some(c)));
        assert!(!Kind::Action.accepts_character(Some(c)));
    }
    for c in [' ', '\t', '\n', '\0', '\u{2003}'] {
        assert!(!Kind::Printable.accepts_character(Some(c)));
    }
    assert!(!Kind::Printable.accepts_character(None));
    assert!(Kind::Action.accepts_character(None));
    assert!(!Kind::Alias("Left").accepts_character(None));
    assert!(!Kind::Alias("Left").accepts_character(Some('a')));
}
#[test]
fn named_command_character_is_optional_and_one_unicode_scalar() {
    use crate::core::Command;
    let bare = r#"{"op":"action","window_id":1,"action":"view.mode"}"#;
    let cmd: Command = serde_json::from_str(bare).expect("a command without a character");
    assert!(matches!(
        cmd,
        Command::Action {
            character: None,
            ..
        }
    ));
    let encoded = serde_json::to_value(cmd).expect("serialize");
    assert!(encoded.get("character").is_none());
    let mut value = serde_json::json!({"op":"action", "window_id":1, "action":"find.type-ahead", "character":"é"});
    assert!(matches!(
        serde_json::from_value::<Command>(value.clone()).expect("Unicode"),
        Command::Action {
            character: Some('é'),
            ..
        }
    ));
    for invalid in ["", "ab", "e\u{301}"] {
        value["character"] = invalid.into();
        assert!(serde_json::from_value::<Command>(value.clone()).is_err());
    }
}
const EXECUTOR_SOURCES: &[(&str, &str)] = &[
    ("key_router.rs", include_str!("../../window/key_router.rs")),
    (
        "region_actions.rs",
        include_str!("../../window/region_actions.rs"),
    ),
    ("popup/list.rs", include_str!("../../window/popup/list.rs")),
    ("popup/menu.rs", include_str!("../../window/popup/menu.rs")),
    ("popup/mod.rs", include_str!("../../window/popup/mod.rs")),
    ("mod.rs", include_str!("../../window/mod.rs")),
    ("tabs.rs", include_str!("../../window/tabs.rs")),
];
fn documented_executors() -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for (file, text) in EXECUTOR_SOURCES {
        for line in text.lines() {
            let Some(rest) = line.trim_start().strip_prefix("// binding: ") else {
                continue;
            };
            let (names, scopes) = rest
                .split_once(" (")
                .unwrap_or_else(|| panic!("{file}: no scope in `{line}`"));
            let scopes = scopes
                .split_once(')')
                .unwrap_or_else(|| panic!("{file}: unclosed scope in `{line}`"))
                .0;
            for name in names.split(" / ") {
                for scope in scopes.split(", ") {
                    let scope = if scope == "window" { "" } else { scope };
                    out.push((file.to_string(), name.to_string(), scope.to_string()));
                }
            }
        }
    }
    out
}
#[test]
fn every_offered_action_has_a_documented_executor() {
    let documented = documented_executors();
    let covers = |action: &str, scope: &str| {
        documented.iter().any(|(_, name, s)| {
            s == scope
                && (name == action
                    || name
                        .strip_suffix(".*")
                        .is_some_and(|f| action.starts_with(&format!("{f}."))))
        })
    };
    let mut missing = Vec::new();
    for id in DRAKE.ids() {
        let def = DRAKE.action_def(id);
        if !DRAKE.implemented(id) || matches!(def.kind, Kind::Alias(_)) {
            continue;
        }
        for scope in def.offered {
            if !covers(def.name, scope) {
                missing.push(format!("{}@{}", def.name, scope));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "offered without a documented executor: {missing:?}"
    );
    let stale: Vec<_> = documented
        .iter()
        .filter(|(_, name, scope)| {
            let offered =
                |a: &ActionDef| a.offered.contains(&scope.as_str()) && DRAKE.scope(scope).is_some();
            match name.strip_suffix(".*") {
                Some(f) => !DRAKE
                    .actions
                    .iter()
                    .any(|a| a.name.starts_with(&format!("{f}.")) && offered(a)),
                None => !DRAKE.actions.iter().any(|a| a.name == name && offered(a)),
            }
        })
        .collect();
    assert!(
        stale.is_empty(),
        "executor comments naming no offered action: {stale:?}"
    );
}
fn mode_catalogue() -> &'static Catalogue {
    let policy = |name| DRAKE.mode_def(DRAKE.mode(name).unwrap()).policy;
    let modes: &'static [ModeDef] = Box::leak(Box::new([
        ModeDef {
            name: "shallow",
            parent: None,
            defaults: "\"view.refresh\" = \"F9\"",
            policy: policy("shallow"),
            indicator: "S",
        },
        ModeDef {
            name: "normal",
            parent: None,
            defaults: "",
            policy: policy("normal"),
            indicator: "N",
        },
        ModeDef {
            name: "search",
            parent: Some("normal"),
            defaults: "\"view.refresh\" = \"F10\"",
            policy: policy("normal"),
            indicator: "Q",
        },
    ]));
    Box::leak(Box::new(Catalogue { modes, ..DRAKE }))
}
fn refresh_chords(cat: &'static Catalogue, user: &str, mode: &str) -> Vec<Chord> {
    let table: toml::Table = user.parse().expect("test TOML");
    let bindings = table.get("bindings").and_then(|b| b.as_table());
    let km = Keymap::build_mode(cat, bindings, &TestNames, 1, cat.mode(mode));
    km.chords(cat.declared("view.refresh").unwrap(), Catalogue::ROOT)
}
#[test]
fn a_mode_s_own_bindings_come_before_the_shared_part_and_its_parent_s_after_it() {
    let cat = mode_catalogue();
    assert_eq!(refresh_chords(cat, "", "shallow"), vec![chord("F9")]);
    assert_eq!(refresh_chords(cat, "", "normal"), vec![chord("F5")]);
    assert_eq!(refresh_chords(cat, "", "search"), vec![chord("F10")]);
    assert_eq!(
        cat.mode_chain(cat.mode("search").unwrap()),
        vec![cat.mode("search").unwrap(), cat.mode("normal").unwrap()]
    );
}
#[test]
fn the_user_beats_every_built_in_binding_and_mode_tables_follow_the_chain() {
    let cat = mode_catalogue();
    let shared = "[bindings]\n\"view.refresh\" = \"F1\"";
    assert_eq!(refresh_chords(cat, shared, "shallow"), vec![chord("F1")]);
    let normal = "[bindings.normal]\n\"view.refresh\" = \"F6\"";
    assert_eq!(refresh_chords(cat, normal, "normal"), vec![chord("F6")]);
    assert_eq!(refresh_chords(cat, normal, "search"), vec![chord("F6")]);
    assert_eq!(refresh_chords(cat, normal, "shallow"), vec![chord("F9")]);
    let unbound = "[bindings.shallow]\n\"view.refresh\" = []";
    assert_eq!(refresh_chords(cat, unbound, "shallow"), Vec::<Chord>::new());
    assert_eq!(refresh_chords(cat, unbound, "normal"), vec![chord("F5")]);
}
#[test]
fn an_unknown_mode_table_is_an_unknown_scope() {
    let km = keymap_in(&DRAKE, "[bindings.deep]\n\"view.refresh\" = \"F1\"", 1);
    assert!(km
        .warnings()
        .iter()
        .any(|w| matches!(w, Warning::UnknownScope { path, .. } if path == "deep")));
}
#[test]
fn each_transition_is_available_only_from_its_source_mode() {
    let shallow = DRAKE.mode("shallow").unwrap();
    let normal = DRAKE.mode("normal").unwrap();
    let to_normal = DRAKE.declared("mode.shallow-normal").unwrap();
    let to_shallow = DRAKE.declared("mode.normal-shallow").unwrap();
    assert_eq!(DRAKE.transition(shallow, to_normal), Some(normal));
    assert_eq!(DRAKE.transition(normal, to_shallow), Some(shallow));
    assert_eq!(DRAKE.transition(shallow, to_shallow), None);
    assert_eq!(DRAKE.transition(normal, to_normal), None);
    assert!(DRAKE.is_transition(to_normal) && DRAKE.is_transition(to_shallow));
    assert!(!DRAKE.is_transition(DRAKE.declared("view.refresh").unwrap()));
    assert_eq!(DRAKE.first_mode(), Some(shallow));
}
#[test]
fn transitions_have_their_own_empty_built_in_bindings() {
    for mode in DRAKE.mode_ids() {
        let km = Keymap::build_mode(&DRAKE, None, &TestNames, 1, Some(mode));
        for name in ["mode.shallow-normal", "mode.normal-shallow"] {
            let id = DRAKE.declared(name).unwrap();
            let found = km.explain(id, Catalogue::ROOT).expect("set explicitly");
            assert!(found.unbound && found.set_on == name, "{name}: {found:?}");
        }
        assert_eq!(
            km.warnings(),
            &[] as &[Warning],
            "{}",
            DRAKE.mode_def(mode).name
        );
    }
    let km = keymap("[bindings]\n\"mode.shallow-normal\" = \"F1\"");
    assert_eq!(
        km.chords(
            DRAKE.declared("mode.shallow-normal").unwrap(),
            Catalogue::ROOT
        ),
        vec![chord("F1")]
    );
    assert_eq!(
        km.chords(
            DRAKE.declared("mode.normal-shallow").unwrap(),
            Catalogue::ROOT
        ),
        [] as [Chord; 0]
    );
}
#[test]
fn normal_frees_letters_for_hjkl_slash_and_n() {
    let normal = drake_keymap("");
    let list = on(WidgetClass::ListItem, "file-view");
    assert_eq!(once(&normal, &list, "j"), "run cursor.down@file-view");
    assert_eq!(once(&normal, &list, "k"), "run cursor.up@file-view");
    assert_eq!(
        once(&normal, &list, "Shift+j"),
        "run select.grow.down@file-view"
    );
    assert_eq!(once(&normal, &list, "slash"), "run mode.normal-search@");
    assert_eq!(
        once(&normal, &list, "Shift+slash"),
        "run mode.normal-search@"
    );
    assert_eq!(once(&normal, &list, "n"), "run search.next@file-view");
    assert_eq!(
        once(&normal, &list, "Shift+n"),
        "run search.previous@file-view"
    );
    let shallow = mode_keymap_in(&DRAKE, "", 1, "shallow");
    assert_eq!(once(&shallow, &list, "j"), "native");
    assert_eq!(once(&shallow, &list, "slash"), "native");
}
#[test]
fn the_search_line_types_text_and_keeps_four_keys() {
    let search = mode_keymap_in(&DRAKE, "", 1, "search");
    let line = field("search-line", FieldFacts::default());
    for key in ["j", "n", "space", "BackSpace", "Left", "Home"] {
        assert_eq!(
            once(&search, &line, key),
            "native",
            "{key} is text in the search line"
        );
    }
    let no_recursive = &[("mode.search-recursive", Unavailable)];
    for key in ["slash", "Shift+slash"] {
        let typed = show(search.press(
            &mut KeyState::default(),
            &line,
            1,
            chord(key),
            &mut avail(no_recursive),
        ));
        assert_eq!(typed, "native", "{key} with text is text");
        let empty = field(
            "search-line",
            FieldFacts {
                empty: true,
                ..FieldFacts::default()
            },
        );
        assert_eq!(
            once(&search, &empty, key),
            "run mode.search-recursive@",
            "{key} on the empty line"
        );
    }
    let empty = field(
        "search-line",
        FieldFacts {
            empty: true,
            ..FieldFacts::default()
        },
    );
    assert_eq!(
        once(&search, &empty, "BackSpace"),
        "run search.back@search-line"
    );
    let no_step = &[("search.back", Unavailable)];
    let r = show(search.press(
        &mut KeyState::default(),
        &empty,
        1,
        chord("BackSpace"),
        &mut avail(no_step),
    ));
    assert_eq!(r, "consumed", "no step left: nothing, not nav.back");
    assert_eq!(once(&search, &empty, "Shift+BackSpace"), "native");
    let on_folder = &[
        ("mode.search-confirm.file", Unavailable),
        ("mode.search-open.file", Unavailable),
        ("mode.search-confirm", Unavailable),
    ];
    let on_file = &[
        ("search.enter", Unavailable),
        ("mode.search-confirm.folder", Unavailable),
        ("mode.search-confirm", Unavailable),
    ];
    let no_match = &[
        ("search.enter", Unavailable),
        ("mode.search-confirm.folder", Unavailable),
        ("mode.search-confirm.file", Unavailable),
        ("mode.search-open.file", Unavailable),
    ];
    let press = |key: &str, a: &'static [(&'static str, Availability)]| {
        show(search.press(
            &mut KeyState::default(),
            &line,
            1,
            chord(key),
            &mut avail(a),
        ))
    };
    for key in ["Return", "KP_Enter"] {
        assert_eq!(press(key, on_folder), "run search.enter@search-line");
        assert_eq!(
            press(key, on_file),
            "run mode.search-confirm.file@",
            "Enter lands on a file, never opens it by default"
        );
        assert_eq!(press(key, no_match), "run mode.search-confirm@");
    }
    for key in ["Shift+Return", "Shift+KP_Enter"] {
        assert_eq!(press(key, on_folder), "run mode.search-confirm.folder@");
        assert_eq!(press(key, on_file), "run mode.search-confirm.file@");
        assert_eq!(press(key, no_match), "run mode.search-confirm@");
    }
    assert_eq!(once(&search, &line, "Escape"), "run mode.search-cancel@");
    assert_eq!(once(&search, &line, "Down"), "run search.next@search-line");
    assert_eq!(
        once(&search, &line, "Up"),
        "run search.previous@search-line"
    );
    assert_eq!(once(&search, &line, "Tab"), "run search.next@search-line");
    assert_eq!(
        once(&search, &line, "Shift+Tab"),
        "run search.previous@search-line"
    );
    assert_eq!(
        once(&search, &on(WidgetClass::ListItem, "file-view"), "j"),
        "run cursor.down@file-view"
    );
}
#[test]
fn a_line_step_needs_a_fresh_backspace() {
    let search = mode_keymap_in(&DRAKE, "", 1, "search");
    let text = field("search-line", FieldFacts::default());
    let empty = field(
        "search-line",
        FieldFacts {
            empty: true,
            ..FieldFacts::default()
        },
    );
    let mut st = KeyState::default();
    assert_eq!(press(&search, &mut st, &text, 22, "BackSpace"), "native");
    assert_eq!(press(&search, &mut st, &empty, 22, "BackSpace"), "consumed");
    assert_eq!(
        press(&search, &mut st, &empty, 22, "BackSpace"),
        "consumed",
        "further repeats too"
    );
    release(&search, &mut st, 22);
    assert_eq!(
        press(&search, &mut st, &empty, 22, "BackSpace"),
        "run search.back@search-line"
    );
    assert_eq!(
        press(&search, &mut st, &empty, 22, "BackSpace"),
        "consumed",
        "its own repeat"
    );
    for reason in [
        Interrupt::ModeChanged,
        Interrupt::PopupOpened,
        Interrupt::ConfigReloaded,
        Interrupt::ScopeLost,
    ] {
        st.interrupt(reason);
        assert_eq!(
            press(&search, &mut st, &empty, 22, "BackSpace"),
            "consumed",
            "{reason:?}"
        );
    }
    st.interrupt(Interrupt::WindowDeactivated);
    assert_eq!(
        press(&search, &mut st, &empty, 22, "BackSpace"),
        "run search.back@search-line"
    );
    let mut st = KeyState::default();
    assert_eq!(
        press(&search, &mut st, &text, 116, "Down"),
        "run search.next@search-line"
    );
    assert_eq!(
        press(&search, &mut st, &text, 116, "Down"),
        "run search.next@search-line"
    );
}
#[test]
fn the_recursive_line_types_slash_and_keeps_its_keys() {
    let recursive = mode_keymap_in(&DRAKE, "", 1, "recursive");
    let line = field("search-line", FieldFacts::default());
    let empty = field(
        "search-line",
        FieldFacts {
            empty: true,
            ..FieldFacts::default()
        },
    );
    for key in [
        "j",
        "n",
        "space",
        "slash",
        "Shift+slash",
        "BackSpace",
        "Left",
    ] {
        assert_eq!(
            once(&recursive, &line, key),
            "native",
            "{key} is text in the recursive line"
        );
    }
    assert_eq!(once(&recursive, &empty, "slash"), "native");
    let press = |c: &Context, key: &str, a: &'static [(&'static str, Availability)]| {
        show(recursive.press(&mut KeyState::default(), c, 1, chord(key), &mut avail(a)))
    };
    const ON_FOLDER: &[(&str, Availability)] = &[
        ("mode.recursive-flat", Unavailable),
        ("mode.recursive-confirm", Unavailable),
        ("mode.recursive-confirm.file", Unavailable),
        ("mode.recursive-open.file", Unavailable),
        ("recursive.open.file", Unavailable),
    ];
    const ON_FILE: &[(&str, Availability)] = &[
        ("recursive.enter", Unavailable),
        ("mode.recursive-flat", Unavailable),
        ("mode.recursive-confirm", Unavailable),
        ("mode.recursive-confirm.folder", Unavailable),
    ];
    const EMPTY_LINE: &[(&str, Availability)] = &[
        ("recursive.enter", Unavailable),
        ("mode.recursive-confirm", Unavailable),
        ("mode.recursive-confirm.folder", Unavailable),
        ("mode.recursive-confirm.file", Unavailable),
        ("mode.recursive-open.file", Unavailable),
        ("recursive.open.file", Unavailable),
    ];
    const NO_HIT: &[(&str, Availability)] = &[
        ("recursive.enter", Unavailable),
        ("mode.recursive-flat", Unavailable),
        ("mode.recursive-confirm", Unavailable),
        ("mode.recursive-confirm.folder", Unavailable),
        ("mode.recursive-confirm.file", Unavailable),
        ("mode.recursive-open.file", Unavailable),
        ("recursive.open.file", Unavailable),
    ];
    assert_eq!(
        press(&line, "Return", ON_FOLDER),
        "run recursive.enter@search-line"
    );
    assert_eq!(
        press(&empty, "Return", EMPTY_LINE),
        "run mode.recursive-flat@"
    );
    assert_eq!(
        press(&line, "Return", ON_FILE),
        "run mode.recursive-confirm.file@"
    );
    assert_eq!(press(&line, "Return", NO_HIT), "consumed");
    assert_eq!(
        press(&line, "Shift+Return", ON_FOLDER),
        "run mode.recursive-confirm.folder@"
    );
    assert_eq!(
        press(&line, "Shift+Return", ON_FILE),
        "run mode.recursive-confirm.file@"
    );
    assert_eq!(
        once(&recursive, &empty, "BackSpace"),
        "run recursive.back@search-line"
    );
    assert_eq!(
        press(&empty, "BackSpace", &[("recursive.back", Unavailable)]),
        "run mode.recursive-search@"
    );
    let none = &[
        ("recursive.back", Unavailable),
        ("mode.recursive-search", Unavailable),
    ];
    assert_eq!(
        press(&empty, "BackSpace", none),
        "consumed",
        "no step left: nothing, not nav.back"
    );
    assert_eq!(
        once(&recursive, &line, "Escape"),
        "run mode.recursive-cancel@"
    );
    assert_eq!(
        once(&recursive, &line, "Down"),
        "run search.next@search-line"
    );
    assert_eq!(
        once(&recursive, &line, "Tab"),
        "run search.next@search-line"
    );
    assert_eq!(
        once(&recursive, &line, "Shift+Tab"),
        "run search.previous@search-line"
    );
    assert_eq!(
        once(&recursive, &on(WidgetClass::ListItem, "file-view"), "j"),
        "run cursor.down@file-view"
    );
}
#[test]
fn recursive_edges_leave_from_their_source_mode_only() {
    let (normal, search, recursive) = (
        DRAKE.mode("normal").unwrap(),
        DRAKE.mode("search").unwrap(),
        DRAKE.mode("recursive").unwrap(),
    );
    let id = |n: &str| DRAKE.declared(n).unwrap();
    assert_eq!(
        DRAKE.transition(search, id("mode.search-recursive")),
        Some(recursive)
    );
    assert_eq!(DRAKE.transition(normal, id("mode.search-recursive")), None);
    assert_eq!(
        DRAKE.transition(recursive, id("mode.recursive-search")),
        Some(search)
    );
    for edge in [
        "mode.recursive-flat",
        "mode.recursive-confirm",
        "mode.recursive-confirm.folder",
        "mode.recursive-confirm.file",
        "mode.recursive-open.file",
        "mode.recursive-cancel",
    ] {
        assert_eq!(
            DRAKE.transition(recursive, id(edge)),
            Some(normal),
            "{edge}"
        );
        assert_eq!(DRAKE.transition(search, id(edge)), None, "{edge}");
    }
    assert_eq!(
        DRAKE.transition(recursive, id("mode.search-recursive")),
        None
    );
    assert_eq!(DRAKE.mode_chain(recursive), vec![recursive, normal]);
}
#[test]
fn search_line_enter_actions_are_the_users_to_bind() {
    const ON_FOLDER: &[(&str, Availability)] = &[
        ("mode.search-confirm.file", Unavailable),
        ("mode.search-open.file", Unavailable),
        ("mode.search-confirm", Unavailable),
    ];
    const ON_FILE: &[(&str, Availability)] = &[
        ("search.enter", Unavailable),
        ("mode.search-confirm.folder", Unavailable),
        ("mode.search-confirm", Unavailable),
    ];
    let line = field("search-line", FieldFacts::default());
    let press = |km: &Keymap, key: &str, a: &'static [(&'static str, Availability)]| {
        show(km.press(
            &mut KeyState::default(),
            &line,
            1,
            chord(key),
            &mut avail(a),
        ))
    };
    let opens = mode_keymap_in(
        &DRAKE,
        r#"
        [bindings.search]
        "mode.search-open.file" = "Return"
        "mode.search-confirm.file" = "Shift+Return"
    "#,
        1,
        "search",
    );
    assert_eq!(
        press(&opens, "Return", ON_FILE),
        "run mode.search-open.file@"
    );
    assert_eq!(
        press(&opens, "Shift+Return", ON_FILE),
        "run mode.search-confirm.file@"
    );
    assert_eq!(
        press(&opens, "Return", ON_FOLDER),
        "run search.enter@search-line",
        "folders still open on Enter"
    );
    let no_land = mode_keymap_in(
        &DRAKE,
        r#"
        [bindings.search]
        "mode.search-confirm.file" = []
    "#,
        1,
        "search",
    );
    assert_eq!(press(&no_land, "Return", ON_FILE), "consumed");
    assert_eq!(
        press(&no_land, "Return", ON_FOLDER),
        "run search.enter@search-line"
    );
    let family = mode_keymap_in(
        &DRAKE,
        r#"
        [bindings.search]
        "mode.search-confirm" = "F9"
    "#,
        1,
        "search",
    );
    assert_eq!(
        press(&family, "F9", ON_FOLDER),
        "run mode.search-confirm.folder@"
    );
    assert_eq!(
        press(&family, "F9", ON_FILE),
        "run mode.search-confirm.file@"
    );
    let both = mode_keymap_in(
        &DRAKE,
        r#"
        [bindings.search]
        "mode.search-open.file" = "Ctrl+Return"
        "search.open.file" = "Alt+Return"
    "#,
        1,
        "search",
    );
    assert_eq!(
        press(&both, "Ctrl+Return", ON_FILE),
        "run mode.search-open.file@"
    );
    assert_eq!(
        press(&both, "Alt+Return", ON_FILE),
        "run search.open.file@search-line"
    );
    let line_scope = DRAKE.scope("search-line").unwrap();
    for (mode, action) in [
        ("search", "mode.search-open.file"),
        ("search", "search.open.file"),
        ("recursive", "mode.recursive-open.file"),
        ("recursive", "recursive.open.file"),
    ] {
        let defaults = mode_keymap_in(&DRAKE, "", 1, mode);
        let open = DRAKE.declared(action).unwrap();
        assert!(
            defaults.chords(open, line_scope).is_empty(),
            "{action} unbound in {mode}"
        );
    }
}
#[test]
fn search_edges_leave_from_their_source_mode_only() {
    let (shallow, normal, search) = (
        DRAKE.mode("shallow").unwrap(),
        DRAKE.mode("normal").unwrap(),
        DRAKE.mode("search").unwrap(),
    );
    let id = |n: &str| DRAKE.declared(n).unwrap();
    assert_eq!(
        DRAKE.transition(normal, id("mode.normal-search")),
        Some(search)
    );
    assert_eq!(DRAKE.transition(shallow, id("mode.normal-search")), None);
    for confirm in [
        "mode.search-confirm",
        "mode.search-confirm.folder",
        "mode.search-confirm.file",
        "mode.search-open.file",
    ] {
        assert_eq!(
            DRAKE.transition(search, id(confirm)),
            Some(normal),
            "{confirm}"
        );
        assert_eq!(DRAKE.transition(normal, id(confirm)), None, "{confirm}");
    }
    assert_eq!(
        DRAKE.transition(search, id("mode.search-cancel")),
        Some(normal)
    );
    assert_eq!(DRAKE.transition(normal, id("mode.search-confirm")), None);
    assert_eq!(DRAKE.transition(search, id("mode.normal-shallow")), None);
    assert_eq!(DRAKE.mode_chain(search), vec![search, normal]);
}
