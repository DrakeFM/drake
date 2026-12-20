use std::collections::{HashMap, HashSet};

use super::catalogue::{
    family_chain, Catalogue, Kind, ModMatch, ModeId, Owner, ScopeId, Timing, Trigger, When,
    WidgetClass,
};
use super::chord::{self, Chord, KeyNames, Keysym};
use super::settings::{
    parse_layer, parse_mode_layer, Assignment, Binding, GestureProblem, Holder, Layer, Source,
    Warning,
};
use super::{ActionId, FieldFacts};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub source: Source,
    pub scope: ScopeId,
    pub set_on: String,
    pub unbound: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Effective<'a> {
    pub chords: &'a [Chord],
    pub timing: Timing,
    pub holder: Option<ActionId>,
}

#[derive(Debug)]
pub(crate) struct FieldRow {
    pub scopes: Vec<ScopeId>,
    pub key: Keysym,
    pub mods: ModMatch,
    pub when: When,
    pub owner: Owner,
    pub confined: bool,
}

impl FieldRow {
    fn matches_chord(&self, chord: Chord) -> bool {
        self.key == chord.key
            && match self.mods {
                ModMatch::Exact(m) => m == chord.mods,
                ModMatch::Any => true,
            }
    }
}

#[derive(Debug)]
pub struct Keymap {
    pub(crate) cat: &'static Catalogue,
    mode: Option<ModeId>,
    layers: Vec<(Source, Layer)>,
    warnings: Vec<Warning>,
    pub(crate) generation: u64,
    pub(crate) fields: Vec<FieldRow>,
    pub(crate) native: Vec<NativeRow>,
    pub(crate) arrows: HashMap<ActionId, Keysym>,
    invalid_gestures: HashSet<(ActionId, ScopeId)>,
}

#[derive(Debug)]
pub(crate) struct NativeRow {
    pub scopes: Vec<ScopeId>,
    pub widget: WidgetClass,
    pub key: Keysym,
    pub mods: ModMatch,
    pub action: ActionId,
}

fn parse_toml(text: &str, what: &str) -> toml::Table {
    text.parse::<toml::Table>().unwrap_or_else(|e| {
        tracing::error!("bindings: built-in {what} unreadable: {e}");
        toml::Table::new()
    })
}

impl Keymap {
    pub fn build(
        cat: &'static Catalogue,
        user: Option<&toml::Table>,
        names: &dyn KeyNames,
        generation: u64,
    ) -> Keymap {
        Self::build_mode(cat, user, names, generation, None)
    }

    pub fn build_mode(
        cat: &'static Catalogue,
        user: Option<&toml::Table>,
        names: &dyn KeyNames,
        generation: u64,
        mode: Option<ModeId>,
    ) -> Keymap {
        let mut warnings = Vec::new();
        let chain = mode.map_or_default(|m| cat.mode_chain(m));
        let defaults = parse_toml(cat.defaults, "defaults");
        let default_shared = parse_layer(cat, &defaults, names, Source::Default, &mut warnings);
        let mut user =
            user.map_or_default(|t| parse_layer(cat, t, names, Source::User, &mut warnings));
        let mut layers = Vec::new();
        for m in &chain {
            if let Some(l) = user.modes.remove(m) {
                layers.push((Source::User, l));
            }
        }
        layers.push((Source::User, user.shared));
        for m in &chain {
            let def = cat.mode_def(*m);
            let table = parse_toml(def.defaults, def.name);
            layers.push((
                Source::Default,
                parse_mode_layer(cat, &table, names, Source::Default, &mut warnings),
            ));
        }
        layers.push((Source::Default, default_shared.shared));
        let mut fields = Vec::new();
        for row in cat.fields {
            let Some(key) = chord::key(row.key, names) else {
                warnings.push(Warning::CatalogueKey { key: row.key });
                continue;
            };
            let scopes = row.scopes.iter().filter_map(|s| cat.scope(s)).collect();
            fields.push(FieldRow {
                scopes,
                key,
                mods: row.mods,
                when: row.when,
                owner: row.owner,
                confined: row.confined,
            });
        }
        let mut native = Vec::new();
        for row in cat.native {
            let (Some(key), Some(action)) = (chord::key(row.key, names), cat.declared(row.action))
            else {
                warnings.push(Warning::CatalogueKey { key: row.key });
                continue;
            };
            let scopes = row.scopes.iter().filter_map(|s| cat.scope(s)).collect();
            native.push(NativeRow {
                scopes,
                widget: row.widget,
                key,
                mods: row.mods,
                action,
            });
        }
        let mut arrows = HashMap::new();
        for id in cat.ids() {
            if let Kind::Alias(target) = cat.action_def(id).kind {
                match chord::key(target, names) {
                    Some(k) => {
                        arrows.insert(id, k);
                    }
                    None => warnings.push(Warning::CatalogueKey { key: target }),
                }
            }
        }
        let mut km = Keymap {
            cat,
            mode,
            layers,
            warnings,
            generation,
            fields,
            native,
            arrows,
            invalid_gestures: HashSet::new(),
        };
        km.validate_gestures(Source::Default);
        km.validate_gestures(Source::User);
        km.validate_effective_gestures();
        km.check_reachability(Source::Default);
        km.check_reachability(Source::User);
        for w in &km.warnings {
            tracing::warn!("bindings: {w:?}");
        }
        km
    }

    pub fn catalogue(&self) -> &'static Catalogue {
        self.cat
    }

    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn mode(&self) -> Option<ModeId> {
        self.mode
    }

    fn assignment(&self, action: ActionId, scope: ScopeId) -> Option<(Found, &Assignment)> {
        let name = self.cat.action_def(action).name;
        for (source, layer) in &self.layers {
            let source = *source;
            for s in self.cat.chain(scope) {
                for key in family_chain(name) {
                    if let Some(a) = layer.map.get(&(s, key.to_string())) {
                        let found = Found {
                            source,
                            scope: s,
                            set_on: key.to_string(),
                            unbound: matches!(a, Assignment::Unbound),
                        };
                        return Some((found, a));
                    }
                }
            }
        }
        None
    }

    pub fn explain(&self, action: ActionId, scope: ScopeId) -> Option<Found> {
        self.assignment(action, scope).map(|(f, _)| f)
    }

    pub fn chords(&self, action: ActionId, scope: ScopeId) -> Vec<Chord> {
        self.bound(action, scope)
            .map_or_default(|e| e.chords.to_vec())
    }

    pub(crate) fn bound(&self, action: ActionId, scope: ScopeId) -> Option<Effective<'_>> {
        if self.invalid_gestures.contains(&(action, scope)) {
            return None;
        }
        let Some((_, Assignment::Bound(b))) = self.assignment(action, scope) else {
            return None;
        };
        Some(self.effective(action, b))
    }

    fn effective<'a>(&self, action: ActionId, b: &'a Binding) -> Effective<'a> {
        let def = self.cat.action_def(action);
        let trigger = b.trigger.unwrap_or(def.timing.trigger);
        let repeat = trigger == Trigger::Press && b.repeat.unwrap_or(def.timing.repeat);
        let holder = match b.holder {
            Holder::Default => def.holder.and_then(|h| self.cat.declared(h)),
            Holder::None => None,
            Holder::Action(h) => Some(h),
        };
        Effective {
            chords: &b.chords,
            timing: Timing { trigger, repeat },
            holder,
        }
    }

    pub fn native_action(
        &self,
        scope: ScopeId,
        widget: WidgetClass,
        chord: Chord,
    ) -> Option<ActionId> {
        self.native
            .iter()
            .find(|r| {
                r.widget == widget
                    && r.key == chord.key
                    && match r.mods {
                        ModMatch::Exact(m) => m == chord.mods,
                        ModMatch::Any => true,
                    }
                    && r.scopes.contains(&scope)
            })
            .map(|r| r.action)
    }

    pub(crate) fn field_owner(
        &self,
        scope: ScopeId,
        chord: Chord,
        facts: FieldFacts,
    ) -> Option<Owner> {
        self.field_row(scope, chord, facts).map(|r| r.owner)
    }

    pub(crate) fn field_row(
        &self,
        scope: ScopeId,
        chord: Chord,
        facts: FieldFacts,
    ) -> Option<&FieldRow> {
        self.fields
            .iter()
            .find(|r| r.scopes.contains(&scope) && r.matches_chord(chord) && r.when.matches(&facts))
    }

    pub fn native_field_key(&self, scope: ScopeId, chord: Chord, facts: &FieldFacts) -> bool {
        self.cat.scope_def(scope).field
            && self.field_owner(scope, chord, *facts) == Some(Owner::Gtk)
    }

    // Validate after inheritance: a holder timing change also invalidates catalogue-defined dependants.
    fn validate_effective_gestures(&mut self) {
        let mut invalid = HashSet::new();
        let mut warnings = Vec::new();
        for def in self.cat.scopes {
            let Some(scope) = self.cat.scope(def.name) else {
                continue;
            };
            for action in self.cat.ids() {
                if self.offering(action, scope).is_none() {
                    continue;
                }
                let Some((found, Assignment::Bound(binding))) = self.assignment(action, scope)
                else {
                    continue;
                };
                let effective = self.effective(action, binding);
                let problem = if effective.timing.trigger == Trigger::Release
                    && binding.repeat == Some(true)
                {
                    Some(GestureProblem::ReleaseRepeat)
                } else if let Some(holder) = effective.holder {
                    match self.assignment(holder, scope) {
                        Some((_, Assignment::Bound(b)))
                            if self.cat.implemented(holder)
                                && self.offering(holder, scope).is_some() =>
                        {
                            let held = self.effective(holder, b);
                            if held.holder.is_some() {
                                Some(GestureProblem::NestedHold)
                            } else if held.timing.trigger != Trigger::Release
                                || b.repeat == Some(true)
                            {
                                Some(GestureProblem::HolderNotRelease)
                            } else {
                                None
                            }
                        }
                        _ => Some(GestureProblem::HolderNotRelease),
                    }
                } else {
                    None
                };
                if let Some(problem) = problem {
                    invalid.insert((action, scope));
                    warnings.push(Warning::BadGesture {
                        source: found.source,
                        scope: def.name.to_string(),
                        action: self.cat.action_def(action).name.to_string(),
                        problem,
                    });
                }
            }
        }
        self.invalid_gestures = invalid;
        self.warnings.extend(warnings);
    }

    fn validate_gestures(&mut self, source: Source) {
        let mut invalid = Vec::new();
        let entries = self
            .layers
            .iter()
            .enumerate()
            .filter(|(_, (s, _))| *s == source)
            .flat_map(|(i, (_, layer))| layer.map.iter().map(move |entry| (i, entry)));
        for (i, ((scope, key), a)) in entries {
            let Assignment::Bound(b) = a else { continue };
            let action = self.cat.declared(key);
            let trigger = b
                .trigger
                .or(action.map(|id| self.cat.action_def(id).timing.trigger));
            if trigger == Some(Trigger::Release) && b.repeat == Some(true) {
                invalid.push((i, *scope, key.clone(), GestureProblem::ReleaseRepeat));
                continue;
            }
            if let Holder::Action(h) = b.holder {
                let problem = match self.bound(h, *scope) {
                    Some(e) if e.holder.is_some() => Some(GestureProblem::NestedHold),
                    Some(e) if e.timing.trigger == Trigger::Release => None,
                    _ => Some(GestureProblem::HolderNotRelease),
                };
                if let Some(p) = problem {
                    invalid.push((i, *scope, key.clone(), p));
                }
            }
        }
        for (i, scope, key, problem) in invalid {
            self.layers[i].1.map.remove(&(scope, key.clone()));
            let scope = self.cat.scope_def(scope).name.to_string();
            self.warnings.push(Warning::BadGesture {
                source,
                scope,
                action: key,
                problem,
            });
        }
    }

    /// Alias conflicts are warned only when the alias consumes the whole chord; extra modifiers pass through.
    fn check_reachability(&mut self, source: Source) {
        let mut found = Vec::new();
        for ((scope, key), a) in self
            .layers
            .iter()
            .filter(|(s, _)| *s == source)
            .flat_map(|(_, l)| &l.map)
        {
            let Assignment::Bound(b) = a else { continue };
            let alias_key = self
                .cat
                .declared(key)
                .is_some_and(|id| matches!(self.cat.action_def(id).kind, Kind::Alias(_)));
            for (c, text) in b.chords.iter().zip(&b.texts) {
                let rows: Vec<&FieldRow> = self
                    .fields
                    .iter()
                    .filter(|r| r.scopes.contains(scope) && r.matches_chord(*c))
                    .collect();
                if rows.iter().any(|r| r.owner == Owner::Gtk)
                    && rows.iter().all(|r| r.owner == Owner::Gtk)
                {
                    found.push(Warning::GtkOwned {
                        source,
                        scope: self.cat.scope_def(*scope).name.to_string(),
                        action: key.clone(),
                        chord: text.clone(),
                    });
                }
                match self.translate(*scope, *c) {
                    Some((arrow, alias)) if !alias_key && arrow.mods == super::Mods::NONE => {
                        found.push(Warning::ShadowedByAlias {
                            source,
                            scope: self.cat.scope_def(*scope).name.to_string(),
                            action: key.clone(),
                            chord: text.clone(),
                            alias: self.cat.action_def(alias).name,
                        });
                    }
                    _ => {}
                }
            }
        }
        self.warnings.extend(found);
    }

    /// The most-specific alias wins (ties: catalogue order); only its modifiers are consumed, once.
    pub(crate) fn translate(&self, scope: ScopeId, chord: Chord) -> Option<(Chord, ActionId)> {
        let mut best: Option<(u32, Chord, ActionId)> = None;
        for (&alias, &arrow) in self.arrows_in_order() {
            if !self.cat.implemented(alias) {
                continue;
            }
            let Some(e) = self.bound(alias, scope) else {
                continue;
            };
            for c in e.chords {
                if c.key == chord.key && chord.mods.contains(c.mods) {
                    let n = c.mods.count();
                    if best.is_none_or(|(m, _, _)| n > m) {
                        best = Some((n, Chord::new(arrow, chord.mods.without(c.mods)), alias));
                    }
                }
            }
        }
        best.map(|(_, c, a)| (c, a))
    }

    fn arrows_in_order(&self) -> impl Iterator<Item = (&ActionId, &Keysym)> {
        let mut v: Vec<_> = self.arrows.iter().collect();
        v.sort_by_key(|(id, _)| **id);
        v.into_iter()
    }
}
