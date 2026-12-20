use super::catalogue::{depth, Catalogue, Kind, Owner, ScopeId, Timing, Trigger, WidgetClass};
use super::chord::Chord;
use super::continuation::{ChainId, Continuation, Effect, RequestId, Stale};
use super::gesture::{Armed, Gestures, Interrupt};
use super::lookup::Keymap;
use super::{ActionId, FieldFacts};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Hit {
    pub action: ActionId,
    pub scope: ScopeId,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Candidate {
    pub hit: Hit,
    pub timing: Timing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Available,
    Unavailable,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub scope: ScopeId,
    pub facts: FieldFacts,
    pub permitted: &'a [ActionId],
    pub widget: WidgetClass,
    pub boundary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumedBy {
    Gesture,
    DrakeKey,
    HeldKey,
    Spent,
    AfterAttempt,
    NativeBlocked,
    Boundary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Native {
        chord: Chord,
        translated: bool,
    },
    Consumed(ConsumedBy),
    Run {
        hit: Hit,
        translated: bool,
    },
    Attempt {
        chain: ChainId,
        request: RequestId,
        hit: Hit,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseOutcome {
    Ignored,
    Consumed,
    Run(Hit),
}

#[derive(Debug, Default)]
pub struct KeyState {
    pub gestures: Gestures,
    pub continuation: Continuation,
    held: std::collections::HashSet<u32>,
    spent: std::collections::HashSet<u32>,
}

impl KeyState {
    pub fn interrupt(&mut self, reason: Interrupt) {
        self.continuation.invalidate(reason);
        if reason.cancels_gestures() {
            let spent = &mut self.spent;
            self.gestures.retain(|a| {
                spent.insert(a.phys);
                false
            });
        }
        if matches!(
            reason,
            Interrupt::WindowDeactivated | Interrupt::WindowDestroyed
        ) {
            self.held.clear();
            self.spent.clear();
        }
    }

    pub fn key_released(&mut self, phys: u32) {
        self.held.remove(&phys);
        self.spent.remove(&phys);
    }

    pub fn focus_moved(&mut self, keymap: &Keymap, scope: ScopeId, boundary: bool) {
        self.continuation.invalidate(Interrupt::FocusChanged);
        let spent = &mut self.spent;
        self.gestures.retain(|a| {
            let kept = keymap.offering_bounded(a.hit.action, scope, boundary) == Some(a.hit.scope);
            if !kept {
                spent.insert(a.phys);
            }
            kept
        });
    }
}

impl Keymap {
    pub(crate) fn offering(&self, action: ActionId, scope: ScopeId) -> Option<ScopeId> {
        if self.cat.offered_at(action, scope) {
            Some(scope)
        } else if !self.cat.in_modal(scope) && self.cat.offered_at(action, Catalogue::ROOT) {
            Some(Catalogue::ROOT)
        } else {
            None
        }
    }

    pub(crate) fn offering_bounded(
        &self,
        action: ActionId,
        scope: ScopeId,
        boundary: bool,
    ) -> Option<ScopeId> {
        match self.offering(action, scope) {
            Some(found) if boundary && found == Catalogue::ROOT && scope != Catalogue::ROOT => None,
            found => found,
        }
    }

    fn candidate_kind(&self, action: ActionId) -> bool {
        self.cat.implemented(action) && !matches!(self.cat.action_def(action).kind, Kind::Alias(_))
    }

    fn native_blocked(&self, ctx: &Context, chord: Chord) -> bool {
        let Some(action) = self.native_action(ctx.scope, ctx.widget, chord) else {
            return false;
        };
        self.cat.implemented(action)
            && !self
                .bound(action, ctx.scope)
                .is_some_and(|e| e.chords.contains(&chord))
    }

    pub fn eligible(&self, action: ActionId, ctx: &Context) -> Option<Hit> {
        if !self.candidate_kind(action) {
            return None;
        }
        if ctx.permitted.contains(&action) {
            return Some(Hit {
                action,
                scope: ctx.scope,
            });
        }
        self.offering_bounded(action, ctx.scope, ctx.boundary)
            .map(|scope| Hit { action, scope })
    }

    pub fn invoke(
        &self,
        st: &mut KeyState,
        ctx: &Context,
        action: ActionId,
        avail: &mut dyn FnMut(Hit) -> Availability,
    ) -> Option<Outcome> {
        let hit = self.eligible(action, ctx)?;
        let chain = st.continuation.begin();
        Some(match avail(hit) {
            Availability::Available => Outcome::Run {
                hit,
                translated: false,
            },
            Availability::Unavailable => Outcome::Consumed(ConsumedBy::AfterAttempt),
            Availability::Unknown => {
                let request = st.continuation.park(chain, self.generation, Vec::new());
                Outcome::Attempt {
                    chain,
                    request,
                    hit,
                }
            }
        })
    }

    pub fn candidates(&self, ctx: &Context, chord: Chord) -> Vec<Hit> {
        self.collect(ctx, chord)
            .into_iter()
            .map(|c| c.hit)
            .collect()
    }

    pub(crate) fn collect(&self, ctx: &Context, chord: Chord) -> Vec<Candidate> {
        let mut first = Vec::new();
        for &a in ctx.permitted {
            if !self.candidate_kind(a) || first.iter().any(|c: &Candidate| c.hit.action == a) {
                continue;
            }
            if let Some(e) = self.bound(a, ctx.scope) {
                if e.holder.is_none() && e.chords.contains(&chord) {
                    first.push(Candidate {
                        hit: Hit {
                            action: a,
                            scope: ctx.scope,
                        },
                        timing: e.timing,
                    });
                }
            }
        }
        let mut local = Vec::new();
        let mut window = Vec::new();
        for a in self.cat.ids() {
            if !self.candidate_kind(a) || first.iter().any(|c| c.hit.action == a) {
                continue;
            }
            let Some(scope) = self.offering_bounded(a, ctx.scope, ctx.boundary) else {
                continue;
            };
            let Some(e) = self.bound(a, ctx.scope) else {
                continue;
            };
            if e.holder.is_some() || !e.chords.contains(&chord) {
                continue;
            }
            let c = Candidate {
                hit: Hit { action: a, scope },
                timing: e.timing,
            };
            if scope == ctx.scope {
                local.push(c);
            } else {
                window.push(c);
            }
        }
        let key = |c: &Candidate| {
            (
                std::cmp::Reverse(depth(self.cat.action_def(c.hit.action).name)),
                c.hit.action,
            )
        };
        local.sort_by_key(key);
        window.sort_by_key(key);
        first.extend(local);
        first.extend(window);
        first
    }

    pub fn press(
        &self,
        st: &mut KeyState,
        ctx: &Context,
        phys: u32,
        chord: Chord,
        avail: &mut dyn FnMut(Hit) -> Availability,
    ) -> Outcome {
        if st.spent.contains(&phys) {
            return Outcome::Consumed(ConsumedBy::Spent);
        }
        let chain = st.continuation.begin();
        let fresh = st.held.insert(phys);
        if st.gestures.is_armed(phys) {
            return Outcome::Consumed(ConsumedBy::Gesture);
        }
        let field = self.cat.scope_def(ctx.scope).field;
        // Held-secondary chords must be tested before aliases change their ownership.
        if let Some(out) = self.held_secondary(st, ctx, phys, chord, avail) {
            return out;
        }
        if self.native_field_key(ctx.scope, chord, &ctx.facts) {
            return Outcome::Native {
                chord,
                translated: false,
            };
        }
        // Passed-on modifiers must not turn a direct binding into a different action.
        let (key, translated) = match self.translate(ctx.scope, chord) {
            Some((arrow, _))
                if (arrow.mods == super::Mods::NONE || self.collect(ctx, chord).is_empty())
                    && (!field
                        || self.field_owner(ctx.scope, arrow, ctx.facts) == Some(Owner::Drake)) =>
            {
                (arrow, true)
            }
            _ => (chord, false),
        };
        if let Some(out) = self.held_secondary(st, ctx, phys, key, avail) {
            return out;
        }
        let mut drake_owned = false;
        let mut confined = false;
        if field {
            match self
                .field_row(ctx.scope, key, ctx.facts)
                .map(|r| (r.owner, r.confined))
            {
                Some((Owner::Gtk, _)) => {
                    return Outcome::Native {
                        chord,
                        translated: false,
                    }
                }
                Some((Owner::Drake, c)) => {
                    drake_owned = true;
                    confined = c;
                }
                None => {}
            }
        }
        if confined && !fresh {
            return Outcome::Consumed(ConsumedBy::HeldKey);
        }
        let mut candidates = self.collect(ctx, key);
        if confined {
            candidates.retain(|c| c.hit.scope == ctx.scope || self.cat.is_transition(c.hit.action));
        }
        let exhausted = if drake_owned {
            Outcome::Consumed(ConsumedBy::DrakeKey)
        } else if candidates.is_empty() && self.blocked_window_binding(ctx, key) {
            Outcome::Consumed(ConsumedBy::Boundary)
        } else if self.native_blocked(ctx, chord) {
            Outcome::Consumed(ConsumedBy::NativeBlocked)
        } else {
            Outcome::Native {
                chord: key,
                translated,
            }
        };
        self.walk(
            st,
            chain,
            Some(phys),
            candidates,
            exhausted,
            translated,
            avail,
        )
    }

    fn blocked_window_binding(&self, ctx: &Context, chord: Chord) -> bool {
        let scope = ctx.scope;
        (self.cat.in_modal(scope) || ctx.boundary)
            && self.cat.ids().any(|a| {
                self.candidate_kind(a)
                    && self.cat.action_def(a).holder.is_none()
                    && self.cat.offered_at(a, Catalogue::ROOT)
                    && self
                        .bound(a, scope)
                        .is_some_and(|e| e.chords.contains(&chord))
            })
    }

    fn held_secondary(
        &self,
        st: &mut KeyState,
        ctx: &Context,
        phys: u32,
        chord: Chord,
        avail: &mut dyn FnMut(Hit) -> Availability,
    ) -> Option<Outcome> {
        let holders: Vec<Armed> = st.gestures.holders(self.generation).copied().collect();
        for holder in holders {
            for a in self.cat.ids() {
                if !self.candidate_kind(a) {
                    continue;
                }
                let Some(scope) = self.offering_bounded(a, ctx.scope, ctx.boundary) else {
                    continue;
                };
                let Some(e) = self.bound(a, ctx.scope) else {
                    continue;
                };
                if e.holder != Some(holder.hit.action)
                    || !e
                        .chords
                        .iter()
                        .any(|c| c.key == chord.key && chord.mods.contains(c.mods))
                {
                    continue;
                }
                st.gestures.mark_chorded(holder.phys);
                let hit = Hit { action: a, scope };
                return Some(match avail(hit) {
                    Availability::Available => self.fire(
                        st,
                        Some(phys),
                        Candidate {
                            hit,
                            timing: e.timing,
                        },
                        false,
                    ),
                    _ => Outcome::Consumed(ConsumedBy::Gesture),
                });
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        &self,
        st: &mut KeyState,
        chain: ChainId,
        phys: Option<u32>,
        candidates: Vec<Candidate>,
        exhausted: Outcome,
        translated: bool,
        avail: &mut dyn FnMut(Hit) -> Availability,
    ) -> Outcome {
        let mut rest = candidates.into_iter();
        while let Some(c) = rest.next() {
            match avail(c.hit) {
                Availability::Available => return self.fire(st, phys, c, translated),
                Availability::Unavailable => {}
                Availability::Unknown => {
                    let request = st.continuation.park(chain, self.generation, rest.collect());
                    return Outcome::Attempt {
                        chain,
                        request,
                        hit: c.hit,
                    };
                }
            }
        }
        exhausted
    }

    fn fire(
        &self,
        st: &mut KeyState,
        phys: Option<u32>,
        c: Candidate,
        translated: bool,
    ) -> Outcome {
        let run = Outcome::Run {
            hit: c.hit,
            translated,
        };
        let Some(phys) = phys else { return run };
        let arm = |trigger| Armed {
            phys,
            hit: c.hit,
            trigger,
            chorded: false,
            generation: self.generation,
        };
        match c.timing.trigger {
            Trigger::Release => {
                st.gestures.arm(arm(Trigger::Release));
                Outcome::Consumed(ConsumedBy::Gesture)
            }
            Trigger::Press => {
                if !c.timing.repeat {
                    st.gestures.arm(arm(Trigger::Press));
                }
                run
            }
        }
    }

    pub fn reply(
        &self,
        st: &mut KeyState,
        request: RequestId,
        effect: Effect,
        avail: &mut dyn FnMut(Hit) -> Availability,
    ) -> Result<Outcome, Stale> {
        let pending = st
            .continuation
            .take(request, self.generation)
            .inspect_err(|why| {
                tracing::debug!(?why, ?request, "bindings: stale reply dropped");
            })?;
        Ok(match effect {
            Effect::Done => Outcome::Consumed(ConsumedBy::AfterAttempt),
            Effect::NoEffect => {
                let exhausted = Outcome::Consumed(ConsumedBy::AfterAttempt);
                self.walk(
                    st,
                    pending.chain,
                    None,
                    pending.rest,
                    exhausted,
                    false,
                    avail,
                )
            }
        })
    }

    pub fn release(
        &self,
        st: &mut KeyState,
        phys: u32,
        avail: &mut dyn FnMut(Hit) -> Availability,
    ) -> ReleaseOutcome {
        st.key_released(phys);
        let Some(a) = st.gestures.disarm(phys) else {
            return ReleaseOutcome::Ignored;
        };
        if a.generation != self.generation || a.trigger != Trigger::Release || a.chorded {
            return ReleaseOutcome::Consumed;
        }
        match avail(a.hit) {
            Availability::Available => ReleaseOutcome::Run(a.hit),
            _ => ReleaseOutcome::Consumed,
        }
    }
}
