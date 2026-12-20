use std::collections::HashMap;

use super::catalogue::{Catalogue, ModeId, ScopeId, Trigger};
use super::chord::{self, Chord, KeyNames};
use super::ActionId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    User,
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GestureProblem {
    UnknownField(String),
    BadKeys,
    BadTrigger,
    BadRepeat,
    BadHolder,
    UnknownHolder(String),
    HolderNotRelease,
    NestedHold,
    ReleaseRepeat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    UnknownScope {
        source: Source,
        path: String,
    },
    UnknownAction {
        source: Source,
        scope: String,
        action: String,
    },
    BadValue {
        source: Source,
        scope: String,
        action: String,
    },
    BadChord {
        source: Source,
        scope: String,
        action: String,
        chord: String,
    },
    BadGesture {
        source: Source,
        scope: String,
        action: String,
        problem: GestureProblem,
    },
    NotAvailable {
        source: Source,
        scope: String,
        action: String,
    },
    GtkOwned {
        source: Source,
        scope: String,
        action: String,
        chord: String,
    },
    ShadowedByAlias {
        source: Source,
        scope: String,
        action: String,
        chord: String,
        alias: &'static str,
    },
    CatalogueKey {
        key: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holder {
    Default,
    None,
    Action(ActionId),
}

#[derive(Debug, Clone)]
pub(crate) struct Binding {
    pub chords: Vec<Chord>,
    pub texts: Vec<String>,
    pub trigger: Option<Trigger>,
    pub repeat: Option<bool>,
    pub holder: Holder,
}

#[derive(Debug, Clone)]
pub(crate) enum Assignment {
    Unbound,
    Bound(Binding),
}

#[derive(Debug, Default)]
pub(crate) struct Layer {
    pub map: HashMap<(ScopeId, String), Assignment>,
}

#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub shared: Layer,
    pub modes: HashMap<ModeId, Layer>,
}

pub(crate) fn parse_layer(
    cat: &Catalogue,
    table: &toml::Table,
    names: &dyn KeyNames,
    source: Source,
    warnings: &mut Vec<Warning>,
) -> Parsed {
    let mut parsed = Parsed::default();
    let mut p = Parser {
        cat,
        names,
        source,
        warnings,
        layer: &mut parsed.shared,
        modes: Some(&mut parsed.modes),
    };
    p.scope(Catalogue::ROOT, table);
    parsed
}

pub(crate) fn parse_mode_layer(
    cat: &Catalogue,
    table: &toml::Table,
    names: &dyn KeyNames,
    source: Source,
    warnings: &mut Vec<Warning>,
) -> Layer {
    let mut layer = Layer::default();
    let mut p = Parser {
        cat,
        names,
        source,
        warnings,
        layer: &mut layer,
        modes: None,
    };
    p.scope(Catalogue::ROOT, table);
    layer
}

struct Parser<'a> {
    cat: &'a Catalogue,
    names: &'a dyn KeyNames,
    source: Source,
    warnings: &'a mut Vec<Warning>,
    layer: &'a mut Layer,
    modes: Option<&'a mut HashMap<ModeId, Layer>>,
}

impl Parser<'_> {
    fn scope_name(&self, scope: ScopeId) -> String {
        self.cat.scope_def(scope).name.to_string()
    }

    fn scope(&mut self, scope: ScopeId, table: &toml::Table) {
        for (key, value) in table {
            let known = self.cat.declared(key).is_some() || self.cat.is_family(key);
            if let toml::Value::Table(sub) = value {
                if !sub.contains_key("keys") {
                    if scope == Catalogue::ROOT {
                        if let (Some(mode), Some(modes)) =
                            (self.cat.mode(key), self.modes.as_deref_mut())
                        {
                            let layer = modes.entry(mode).or_default();
                            let mut p = Parser {
                                cat: self.cat,
                                names: self.names,
                                source: self.source,
                                warnings: &mut *self.warnings,
                                layer,
                                modes: None,
                            };
                            p.scope(Catalogue::ROOT, sub);
                            continue;
                        }
                    }
                    if let Some(child) = self.cat.child(scope, key) {
                        self.scope(child, sub);
                        continue;
                    }
                    if !known {
                        let parent = self.scope_name(scope);
                        let path = if parent.is_empty() {
                            key.clone()
                        } else {
                            format!("{parent}.{key}")
                        };
                        self.warnings.push(Warning::UnknownScope {
                            source: self.source,
                            path,
                        });
                        continue;
                    }
                }
            }
            if !known {
                self.warnings.push(Warning::UnknownAction {
                    source: self.source,
                    scope: self.scope_name(scope),
                    action: key.clone(),
                });
                continue;
            }
            if let Some(id) = self
                .cat
                .declared(key)
                .filter(|id| !self.cat.implemented(*id))
            {
                self.warnings.push(Warning::NotAvailable {
                    source: self.source,
                    scope: self.scope_name(scope),
                    action: self.cat.action_def(id).name.to_string(),
                });
            }
            if let Some(a) = self.assignment(scope, key, value) {
                self.layer.map.insert((scope, key.clone()), a);
            }
        }
    }

    fn assignment(
        &mut self,
        scope: ScopeId,
        action: &str,
        value: &toml::Value,
    ) -> Option<Assignment> {
        match value {
            toml::Value::Table(t) => self.gesture(scope, action, t),
            other => {
                let texts = self.chord_texts(scope, action, other)?;
                if texts.is_empty() {
                    return Some(Assignment::Unbound);
                }
                let binding = self.binding(scope, action, texts)?;
                Some(Assignment::Bound(binding))
            }
        }
    }

    fn chord_texts(
        &mut self,
        scope: ScopeId,
        action: &str,
        value: &toml::Value,
    ) -> Option<Vec<String>> {
        let bad = |p: &mut Self| {
            p.warnings.push(Warning::BadValue {
                source: p.source,
                scope: p.scope_name(scope),
                action: action.to_string(),
            });
            None
        };
        match value {
            toml::Value::String(s) => Some(vec![s.clone()]),
            toml::Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        toml::Value::String(s) => out.push(s.clone()),
                        _ => return bad(self),
                    }
                }
                Some(out)
            }
            _ => bad(self),
        }
    }

    fn binding(&mut self, scope: ScopeId, action: &str, texts: Vec<String>) -> Option<Binding> {
        let mut chords = Vec::new();
        let mut kept = Vec::new();
        for text in texts {
            match chord::parse(&text, self.names) {
                Some(c) => {
                    chords.push(c);
                    kept.push(text);
                }
                None => self.warnings.push(Warning::BadChord {
                    source: self.source,
                    scope: self.scope_name(scope),
                    action: action.to_string(),
                    chord: text,
                }),
            }
        }
        if chords.is_empty() {
            return None;
        }
        Some(Binding {
            chords,
            texts: kept,
            trigger: None,
            repeat: None,
            holder: Holder::Default,
        })
    }

    fn gesture(&mut self, scope: ScopeId, action: &str, t: &toml::Table) -> Option<Assignment> {
        let problem = |p: &mut Self, problem| {
            p.warnings.push(Warning::BadGesture {
                source: p.source,
                scope: p.scope_name(scope),
                action: action.to_string(),
                problem,
            });
        };
        for field in t.keys() {
            if !matches!(field.as_str(), "keys" | "trigger" | "repeat" | "while-held") {
                problem(self, GestureProblem::UnknownField(field.clone()));
            }
        }
        let Some(texts) = t.get("keys").and_then(|v| match v {
            toml::Value::String(s) => Some(vec![s.clone()]),
            toml::Value::Array(items) => items
                .iter()
                .map(|i| i.as_str().map(str::to_string))
                .collect(),
            _ => None,
        }) else {
            problem(self, GestureProblem::BadKeys);
            return None;
        };
        let trigger = match t.get("trigger") {
            None => None,
            Some(toml::Value::String(s)) if s == "press" => Some(Trigger::Press),
            Some(toml::Value::String(s)) if s == "release" => Some(Trigger::Release),
            Some(_) => {
                problem(self, GestureProblem::BadTrigger);
                return None;
            }
        };
        let repeat = match t.get("repeat") {
            None => None,
            Some(toml::Value::Boolean(b)) => Some(*b),
            Some(_) => {
                problem(self, GestureProblem::BadRepeat);
                return None;
            }
        };
        let holder = match t.get("while-held") {
            None => Holder::Default,
            Some(toml::Value::Boolean(false)) => Holder::None,
            Some(toml::Value::String(name)) => {
                if let Some(id) = self.cat.declared(name) {
                    Holder::Action(id)
                } else {
                    problem(self, GestureProblem::UnknownHolder(name.clone()));
                    return None;
                }
            }
            Some(_) => {
                problem(self, GestureProblem::BadHolder);
                return None;
            }
        };
        if trigger == Some(Trigger::Release) && repeat == Some(true) {
            problem(self, GestureProblem::ReleaseRepeat);
            return None;
        }
        if texts.is_empty() {
            return Some(Assignment::Unbound);
        }
        let mut b = self.binding(scope, action, texts)?;
        b.trigger = trigger;
        b.repeat = repeat;
        b.holder = holder;
        Some(Assignment::Bound(b))
    }
}
