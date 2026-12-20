use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use super::matching::RecursiveQuery;
use super::term::TermError;
use crate::core::effect::EffectId;
use crate::headless::walk_helper::{WalkEnd, WalkEntry};

pub type Cand = WalkEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Generation(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PassId(pub u64);

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

pub fn cand_cost(c: &Cand) -> Option<usize> {
    use std::os::unix::ffi::OsStrExt;
    c.rel
        .as_os_str()
        .as_bytes()
        .len()
        .checked_add(std::mem::size_of::<Cand>())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError;

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the candidate store is unusable after a failure")
    }
}

#[derive(Default)]
struct StoreInner {
    chunks: Vec<Arc<[Cand]>>,
    starts: Vec<usize>,
    len: usize,
}

/// A stored chunk and the store index of its first candidate.
pub type Chunk = (usize, Arc<[Cand]>);

#[derive(Default)]
pub struct CandidateStore {
    inner: RwLock<StoreInner>,
}

impl CandidateStore {
    fn append(&self, chunk: Vec<Cand>) -> Result<usize, StoreError> {
        let mut inner = self.inner.write().map_err(|_| StoreError)?;
        let start = inner.len;
        let len = start.checked_add(chunk.len()).ok_or(StoreError)?;
        inner.chunks.push(chunk.into());
        inner.starts.push(start);
        inner.len = len;
        Ok(len)
    }

    pub fn chunk_at(&self, index: usize) -> Result<Option<Chunk>, StoreError> {
        let inner = self.inner.read().map_err(|_| StoreError)?;
        if index >= inner.len {
            return Ok(None);
        }
        let i = match inner.starts.binary_search(&index) {
            Ok(i) => i,
            Err(i) => i.checked_sub(1).ok_or(StoreError)?,
        };
        match (inner.starts.get(i), inner.chunks.get(i)) {
            (Some(&start), Some(chunk)) => Ok(Some((start, chunk.clone()))),
            _ => Err(StoreError),
        }
    }

    #[cfg(test)]
    fn chunk_count(&self) -> usize {
        self.inner.read().map_or(0, |i| i.chunks.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLimits {
    pub max_entries: usize,
    pub max_bytes: usize,
}

pub struct PassSpec {
    pub session: SessionId,
    pub generation: Generation,
    pub pass: PassId,
    pub store: Arc<CandidateStore>,
    pub from: usize,
    pub to: usize,
    pub query: Arc<RecursiveQuery>,
    pub keep: Option<PathBuf>,
    pub zoxide: Option<Arc<[Cand]>>,
    pub skip: Option<Arc<HashSet<PathBuf>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZoxideFinish {
    Ended(crate::core::zoxide::QueryEnd),
    Interrupted,
}

pub struct ZoxideMsg {
    pub session: SessionId,
    pub finish: ZoxideFinish,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZoxideNote {
    TimedOut,
    Failed(String),
}

enum ZoxidePhase {
    Pending { effect: Option<EffectId> },
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorVerdict {
    Survives(bool),
    Lost,
}

pub enum Action {
    StartPass(PassSpec),
    Cancel(EffectId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub index: usize,
    pub cand: Cand,
}

pub struct HitBatch {
    pub session: SessionId,
    pub generation: Generation,
    pub pass: PassId,
    pub seq: u64,
    pub hits: Vec<Hit>,
    pub keep: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PassEnd {
    Done { to: usize },
    Failed(String),
    Interrupted,
}

pub struct PassEndMsg {
    pub session: SessionId,
    pub generation: Generation,
    pub pass: PassId,
    pub sent: u64,
    pub end: PassEnd,
}

pub struct CandBatch {
    pub session: SessionId,
    pub seq: u64,
    pub entries: Vec<Cand>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalkFinish {
    Ended(WalkEnd),
    Interrupted,
}

pub struct WalkEndMsg {
    pub session: SessionId,
    pub sent: u64,
    pub finish: WalkFinish,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalkOutcome {
    Ended(WalkEnd),
    CappedCandidates,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub generation: Generation,
    pub candidates: usize,
    pub compared: usize,
    pub hits: usize,
    pub walk: Option<WalkOutcome>,
    pub match_stopped: Option<String>,
    pub term_error: Option<TermError>,
    pub fault: Option<String>,
    pub zoxide: Option<ZoxideNote>,
}

struct Running {
    pass: PassId,
    to: usize,
    effect: Option<EffectId>,
    received: u64,
    pending_end: Option<PassEndMsg>,
}

#[derive(Default)]
struct WalkState {
    effect: Option<EffectId>,
    received: u64,
    pending_end: Option<WalkEndMsg>,
    capped: bool,
    outcome: Option<WalkOutcome>,
}

enum Query {
    None,
    Invalid(TermError),
    Valid(Arc<RecursiveQuery>),
}

pub struct RecursiveSession {
    id: SessionId,
    root: PathBuf,
    hidden: bool,
    store: Arc<CandidateStore>,
    limits: SessionLimits,
    len: usize,
    bytes: usize,
    generation: Generation,
    query: Query,
    next_pass: u64,
    running: Option<Running>,
    compared: usize,
    hits: usize,
    match_stopped: Option<String>,
    walk: WalkState,
    fault: Option<String>,
    keep: Option<PathBuf>,
    keep_pass: Option<PassId>,
    verdict: Option<CursorVerdict>,
    zoxide: ZoxidePhase,
    zoxide_list: Arc<[Cand]>,
    zoxide_skip: Arc<HashSet<PathBuf>>,
    zoxide_note: Option<ZoxideNote>,
    zoxide_compared: bool,
}

impl RecursiveSession {
    pub fn new(root: &Path, hidden: bool, limits: SessionLimits) -> Self {
        Self {
            id: SessionId(NEXT_SESSION.fetch_add(1, Ordering::Relaxed)),
            root: root.to_path_buf(),
            hidden,
            store: Arc::default(),
            limits,
            len: 0,
            bytes: 0,
            generation: Generation(0),
            query: Query::None,
            next_pass: 0,
            running: None,
            compared: 0,
            hits: 0,
            match_stopped: None,
            walk: WalkState::default(),
            fault: None,
            keep: None,
            keep_pass: None,
            verdict: None,
            zoxide: ZoxidePhase::Closed,
            zoxide_list: Arc::from(Vec::new()),
            zoxide_skip: Arc::default(),
            zoxide_note: None,
            zoxide_compared: false,
        }
    }

    pub fn expect_zoxide(&mut self) {
        self.zoxide = ZoxidePhase::Pending { effect: None };
    }

    pub fn bind_zoxide(&mut self, effect: EffectId) {
        if let ZoxidePhase::Pending { effect: e } = &mut self.zoxide {
            *e = Some(effect);
        }
    }

    pub fn on_zoxide(&mut self, msg: ZoxideMsg) -> Vec<Action> {
        let mut actions = Vec::new();
        if msg.session != self.id || !matches!(self.zoxide, ZoxidePhase::Pending { .. }) {
            tracing::debug!(target: "drake::zoxide", session = msg.session.0, "zoxide: late reply dropped");
            return actions;
        }
        use crate::core::zoxide::QueryEnd;
        let folders = match msg.finish {
            ZoxideFinish::Ended(QueryEnd::Done(f)) => f,
            ZoxideFinish::Ended(QueryEnd::Capped(f)) => {
                tracing::info!(target: "drake::zoxide", kept = f.len(), "zoxide: answer capped");
                f
            }
            ZoxideFinish::Ended(QueryEnd::Absent) => Vec::new(),
            ZoxideFinish::Ended(QueryEnd::Failed(why)) => {
                self.zoxide_note = Some(ZoxideNote::Failed(why));
                Vec::new()
            }
            ZoxideFinish::Interrupted => {
                self.zoxide_note = Some(ZoxideNote::TimedOut);
                Vec::new()
            }
        };
        self.zoxide_skip = Arc::new(folders.iter().cloned().collect());
        self.zoxide_list = folders
            .into_iter()
            .map(|rel| Cand {
                rel,
                size: 0,
                mtime: 0,
                dtype: crate::core::effect::DType::Dir,
            })
            .collect::<Vec<_>>()
            .into();
        self.zoxide = ZoxidePhase::Closed;
        tracing::debug!(target: "drake::zoxide", folders = self.zoxide_list.len(), note = ?self.zoxide_note, "zoxide: phase closed");
        self.maybe_start(&mut actions);
        actions
    }

    pub fn zoxide_deadline(&mut self, session: SessionId) -> Vec<Action> {
        let mut actions = Vec::new();
        if session != self.id {
            return actions;
        }
        let ZoxidePhase::Pending { effect } = self.zoxide else {
            return actions;
        };
        if let Some(effect) = effect {
            actions.push(Action::Cancel(effect));
        }
        self.zoxide = ZoxidePhase::Closed;
        self.zoxide_note = Some(ZoxideNote::TimedOut);
        tracing::info!(target: "drake::zoxide", session = self.id.0, "zoxide: deadline, walk only");
        self.maybe_start(&mut actions);
        actions
    }

    pub fn zoxide_pending(&self) -> bool {
        matches!(self.zoxide, ZoxidePhase::Pending { .. })
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }

    pub fn limits(&self) -> SessionLimits {
        self.limits
    }

    pub fn is_current(&self, session: SessionId, generation: Generation) -> bool {
        session == self.id && generation == self.generation
    }

    pub fn bind_walk(&mut self, effect: EffectId) {
        self.walk.effect = Some(effect);
    }

    pub fn bind_pass(&mut self, pass: PassId, effect: EffectId) {
        if let Some(r) = self.running.as_mut().filter(|r| r.pass == pass) {
            r.effect = Some(effect);
        }
    }

    pub fn set_query(
        &mut self,
        query: Option<Result<Arc<RecursiveQuery>, TermError>>,
    ) -> (Generation, Vec<Action>) {
        self.set_query_keeping(query, None)
    }

    pub fn set_query_keeping(
        &mut self,
        query: Option<Result<Arc<RecursiveQuery>, TermError>>,
        keep: Option<PathBuf>,
    ) -> (Generation, Vec<Action>) {
        let mut actions = Vec::new();
        self.generation = Generation(self.generation.0.wrapping_add(1));
        if let Some(effect) = self.running.take().and_then(|r| r.effect) {
            actions.push(Action::Cancel(effect));
        }
        self.compared = 0;
        self.hits = 0;
        self.match_stopped = None;
        self.zoxide_compared = false;
        self.keep = keep;
        self.keep_pass = None;
        self.verdict = None;
        self.query = match query {
            None => Query::None,
            Some(Err(e)) => Query::Invalid(e),
            Some(Ok(q)) => Query::Valid(q),
        };
        self.maybe_start(&mut actions);
        (self.generation, actions)
    }

    pub fn on_candidates(&mut self, batch: CandBatch) -> Vec<Action> {
        let mut actions = Vec::new();
        if batch.session != self.id {
            return actions;
        }
        self.walk.received = self.walk.received.saturating_add(1);
        if !self.walk.capped && self.walk.outcome.is_none() && self.fault.is_none() {
            let mut keep = Vec::with_capacity(batch.entries.len());
            for c in batch.entries {
                let fits = self
                    .len
                    .checked_add(keep.len())
                    .and_then(|n| n.checked_add(1))
                    .is_some_and(|n| n <= self.limits.max_entries)
                    && cand_cost(&c)
                        .and_then(|cost| self.bytes.checked_add(cost))
                        .is_some_and(|b| b <= self.limits.max_bytes);
                if !fits {
                    self.walk.capped = true;
                    break;
                }
                // `fits` checked the sum just above.
                self.bytes = cand_cost(&c)
                    .and_then(|cost| self.bytes.checked_add(cost))
                    .unwrap_or(self.bytes);
                keep.push(c);
            }
            if !keep.is_empty() {
                match self.store.append(keep) {
                    Ok(len) => self.len = len,
                    Err(e) => self.fail(&mut actions, e.to_string()),
                }
            }
            if self.walk.capped {
                if let Some(effect) = self.walk.effect {
                    actions.push(Action::Cancel(effect));
                }
            }
            self.maybe_start(&mut actions);
        }
        self.apply_walk_end_if_complete();
        actions
    }

    pub fn on_walk_end(&mut self, msg: WalkEndMsg) {
        if msg.session != self.id || self.walk.outcome.is_some() {
            return;
        }
        self.walk.pending_end = Some(msg);
        self.apply_walk_end_if_complete();
    }

    fn apply_walk_end_if_complete(&mut self) {
        let ready = self
            .walk
            .pending_end
            .as_ref()
            .is_some_and(|m| self.walk.received >= m.sent);
        if !ready {
            return;
        }
        let Some(msg) = self.walk.pending_end.take() else {
            return;
        };
        self.walk.outcome = Some(if self.walk.capped {
            WalkOutcome::CappedCandidates
        } else {
            match msg.finish {
                WalkFinish::Ended(end) => WalkOutcome::Ended(end),
                WalkFinish::Interrupted => WalkOutcome::Interrupted,
            }
        });
    }

    pub fn on_hits(&mut self, batch: HitBatch) -> (Vec<Hit>, Vec<Action>) {
        let mut actions = Vec::new();
        if !self.is_current(batch.session, batch.generation) {
            return (Vec::new(), actions);
        }
        let Some(running) = self.running.as_mut().filter(|r| r.pass == batch.pass) else {
            return (Vec::new(), actions);
        };
        running.received = running.received.saturating_add(1);
        if let Some(survives) = batch.keep.filter(|_| self.keep_pass == Some(batch.pass)) {
            self.keep_pass = None;
            self.verdict = Some(CursorVerdict::Survives(survives));
        }
        self.hits = self.hits.saturating_add(batch.hits.len());
        self.apply_pass_end_if_complete(&mut actions);
        (batch.hits, actions)
    }

    pub fn take_cursor_verdict(&mut self) -> Option<CursorVerdict> {
        self.verdict.take()
    }

    pub fn on_pass_end(&mut self, msg: PassEndMsg) -> Vec<Action> {
        let mut actions = Vec::new();
        if !self.is_current(msg.session, msg.generation) {
            return actions;
        }
        let Some(running) = self.running.as_mut().filter(|r| r.pass == msg.pass) else {
            return actions;
        };
        running.pending_end = Some(msg);
        self.apply_pass_end_if_complete(&mut actions);
        actions
    }

    fn apply_pass_end_if_complete(&mut self, actions: &mut Vec<Action>) {
        let ready = self
            .running
            .as_ref()
            .is_some_and(|r| r.pending_end.as_ref().is_some_and(|m| r.received >= m.sent));
        if !ready {
            return;
        }
        let Some(running) = self.running.take() else {
            return;
        };
        let Some(msg) = running.pending_end else {
            return;
        };
        if self.keep_pass == Some(running.pass) {
            // All its batches arrived and none carried the verdict.
            self.keep_pass = None;
            self.verdict = Some(CursorVerdict::Lost);
        }
        match msg.end {
            PassEnd::Done { to } => {
                self.compared = to.min(running.to).max(self.compared);
                self.maybe_start(actions);
            }
            PassEnd::Failed(why) => self.match_stopped = Some(why),
            PassEnd::Interrupted => {
                self.match_stopped = Some(crate::strings::MSG_RECURSIVE_MATCH_INTERRUPTED.into());
            }
        }
    }

    fn maybe_start(&mut self, actions: &mut Vec<Action>) {
        // zoxide's folders are due once per generation, before the store.
        let zoxide_due = !self.zoxide_compared && !self.zoxide_list.is_empty();
        if self.running.is_some()
            || self.match_stopped.is_some()
            || self.fault.is_some()
            || self.zoxide_pending()
            || (self.compared >= self.len && !zoxide_due)
        {
            return;
        }
        let Query::Valid(query) = &self.query else {
            return;
        };
        self.zoxide_compared = true;
        let zoxide = zoxide_due.then(|| self.zoxide_list.clone());
        let skip = (!self.zoxide_skip.is_empty()).then(|| self.zoxide_skip.clone());
        let pass = PassId(self.next_pass);
        self.next_pass = self.next_pass.wrapping_add(1);
        self.running = Some(Running {
            pass,
            to: self.len,
            effect: None,
            received: 0,
            pending_end: None,
        });
        let keep = self.keep.take();
        if keep.is_some() {
            self.keep_pass = Some(pass);
        }
        actions.push(Action::StartPass(PassSpec {
            session: self.id,
            generation: self.generation,
            pass,
            store: self.store.clone(),
            from: self.compared,
            to: self.len,
            query: query.clone(),
            keep,
            zoxide,
            skip,
        }));
    }

    fn fail(&mut self, actions: &mut Vec<Action>, why: String) {
        self.fault = Some(why);
        if let Some(effect) = self.walk.effect {
            actions.push(Action::Cancel(effect));
        }
        if let Some(effect) = self.running.take().and_then(|r| r.effect) {
            actions.push(Action::Cancel(effect));
        }
        if self.keep.take().is_some() || self.keep_pass.take().is_some() {
            self.verdict = Some(CursorVerdict::Lost);
        }
    }

    pub fn status(&self) -> Status {
        Status {
            generation: self.generation,
            candidates: self.len,
            compared: self.compared,
            hits: self.hits,
            walk: self.walk.outcome.clone(),
            match_stopped: self.match_stopped.clone(),
            term_error: match &self.query {
                Query::Invalid(e) => Some(e.clone()),
                _ => None,
            },
            fault: self.fault.clone(),
            zoxide: self.zoxide_note.clone(),
        }
    }

    pub fn live_effects(&self) -> Vec<EffectId> {
        let walk = self.walk.effect.filter(|_| self.walk.outcome.is_none());
        let pass = self.running.as_ref().and_then(|r| r.effect);
        let zoxide = match self.zoxide {
            ZoxidePhase::Pending { effect } => effect,
            ZoxidePhase::Closed => None,
        };
        walk.into_iter().chain(pass).chain(zoxide).collect()
    }

    pub fn settled(&self) -> bool {
        self.walk.outcome.is_some()
            && self.running.is_none()
            && self.compared >= self.len
            && self.match_stopped.is_none()
            && self.fault.is_none()
            && !self.zoxide_pending()
            && (self.zoxide_compared
                || self.zoxide_list.is_empty()
                || !matches!(self.query, Query::Valid(_)))
    }

    pub fn pass_running(&self) -> Option<PassId> {
        self.running.as_ref().map(|r| r.pass)
    }

    #[cfg(test)]
    fn store(&self) -> &Arc<CandidateStore> {
        &self.store
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::effect::DType;
    use crate::core::recursive_search::matching::MatchMode;
    use crate::core::recursive_search::term::Limits;

    pub(crate) const BIG: SessionLimits = SessionLimits {
        max_entries: usize::MAX,
        max_bytes: usize::MAX,
    };

    pub(crate) fn cand(rel: &str) -> Cand {
        Cand {
            rel: rel.into(),
            size: 0,
            mtime: 0,
            dtype: if rel.ends_with('/') {
                DType::Dir
            } else {
                DType::File
            },
        }
    }

    // Returns the exact shape `set_query` takes, so tests pass it straight through.
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn query(term: &str) -> Option<Result<Arc<RecursiveQuery>, TermError>> {
        Some(
            RecursiveQuery::compile(
                term,
                MatchMode::Substring,
                crate::core::recursive_search::term::CaseRule::Smart,
                Limits::tuned(),
            )
            .map(Arc::new),
        )
    }

    fn batch(s: &RecursiveSession, seq: u64, rels: &[&str]) -> CandBatch {
        CandBatch {
            session: s.id(),
            seq,
            entries: rels.iter().map(|r| cand(r)).collect(),
        }
    }

    const NO_PASS: [(PassId, usize, usize); 0] = [];

    fn started(actions: &[Action]) -> Vec<(PassId, usize, usize)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::StartPass(p) => Some((p.pass, p.from, p.to)),
                Action::Cancel(_) => None,
            })
            .collect()
    }

    fn cancels(actions: &[Action]) -> Vec<EffectId> {
        actions
            .iter()
            .filter_map(|a| {
                if let Action::Cancel(e) = a {
                    Some(*e)
                } else {
                    None
                }
            })
            .collect()
    }

    fn end(
        s: &RecursiveSession,
        g: Generation,
        pass: PassId,
        sent: u64,
        end: PassEnd,
    ) -> PassEndMsg {
        PassEndMsg {
            session: s.id(),
            generation: g,
            pass,
            sent,
            end,
        }
    }

    fn hits(
        s: &RecursiveSession,
        g: Generation,
        pass: PassId,
        seq: u64,
        idx: &[usize],
    ) -> HitBatch {
        HitBatch {
            session: s.id(),
            generation: g,
            pass,
            seq,
            hits: idx
                .iter()
                .map(|&i| Hit {
                    index: i,
                    cand: cand("x"),
                })
                .collect(),
            keep: None,
        }
    }

    #[test]
    fn a_query_compares_all_candidates_and_late_ones_after_the_pass() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        assert!(
            started(&s.on_candidates(batch(&s, 0, &["a", "b"]))).is_empty(),
            "no query, no pass"
        );
        let (g, actions) = s.set_query(query("a"));
        let p0 = started(&actions);
        assert_eq!(p0.iter().map(|p| (p.1, p.2)).collect::<Vec<_>>(), [(0, 2)]);
        let pass = p0[0].0;
        assert_eq!(started(&s.on_candidates(batch(&s, 1, &["c"]))), NO_PASS);
        assert_eq!(s.pass_running(), Some(pass));
        let after = s.on_pass_end(end(&s, g, pass, 0, PassEnd::Done { to: 2 }));
        assert_eq!(
            started(&after)
                .iter()
                .map(|p| (p.1, p.2))
                .collect::<Vec<_>>(),
            [(2, 3)],
            "the rest after Done"
        );
        assert_eq!(s.status().compared, 2);
    }

    #[test]
    fn a_new_query_makes_the_old_one_stale_at_once() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.on_candidates(batch(&s, 0, &["a", "b"]));
        let (g1, a1) = s.set_query(query("a"));
        let p1 = started(&a1)[0].0;
        s.bind_pass(p1, EffectId(77));
        let (g2, a2) = s.set_query(query("b"));
        assert_ne!(g1, g2);
        assert_eq!(cancels(&a2), [EffectId(77)], "the old pass is cancelled");
        let p2 = started(&a2)[0].0;
        assert_ne!(p1, p2);
        let (shown, _) = s.on_hits(hits(&s, g1, p1, 0, &[0]));
        assert!(
            shown.is_empty(),
            "old hits are stale even when they arrive later"
        );
        assert!(s
            .on_pass_end(end(&s, g1, p1, 1, PassEnd::Interrupted))
            .is_empty());
        assert_eq!(
            s.pass_running(),
            Some(p2),
            "an old end never ends the new pass"
        );
        assert_eq!(s.status().match_stopped, None);
    }

    #[test]
    fn an_end_waits_for_its_announced_batches() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.on_candidates(batch(&s, 0, &["a", "b", "c"]));
        let (g, a) = s.set_query(query("a"));
        let p = started(&a)[0].0;
        s.on_candidates(batch(&s, 1, &["d"]));
        assert_eq!(
            started(&s.on_pass_end(end(&s, g, p, 2, PassEnd::Done { to: 3 }))),
            NO_PASS
        );
        assert_eq!(s.pass_running(), Some(p));
        let (h0, a0) = s.on_hits(hits(&s, g, p, 0, &[0]));
        assert_eq!(h0.len(), 1);
        assert!(started(&a0).is_empty(), "one batch still missing");
        let (h1, a1) = s.on_hits(hits(&s, g, p, 1, &[2]));
        assert_eq!(h1.len(), 1);
        assert_eq!(
            started(&a1).iter().map(|p| (p.1, p.2)).collect::<Vec<_>>(),
            [(3, 4)],
            "the next pass only now"
        );
        assert_eq!(s.status().hits, 2);
    }

    #[test]
    fn a_walk_end_waits_for_its_last_candidates() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.on_walk_end(WalkEndMsg {
            session: s.id(),
            sent: 2,
            finish: WalkFinish::Ended(WalkEnd::Complete),
        });
        assert_eq!(
            s.status().walk,
            None,
            "held: two batches announced, none arrived"
        );
        s.on_candidates(batch(&s, 0, &["a"]));
        assert_eq!(s.status().walk, None);
        s.on_candidates(batch(&s, 1, &["b"]));
        assert_eq!(s.status().walk, Some(WalkOutcome::Ended(WalkEnd::Complete)));
        assert_eq!(s.status().candidates, 2);
    }

    #[test]
    fn a_failed_or_foreign_interrupted_pass_stops_without_a_restart_loop() {
        for stop in [PassEnd::Failed("boom".into()), PassEnd::Interrupted] {
            let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
            s.on_candidates(batch(&s, 0, &["a"]));
            let (g, a) = s.set_query(query("a"));
            let p = started(&a)[0].0;
            let after = s.on_pass_end(end(&s, g, p, 0, stop.clone()));
            assert_eq!(started(&after), NO_PASS);
            assert_eq!(
                s.pass_running(),
                None,
                "the pass no longer counts as running"
            );
            assert!(s.status().match_stopped.is_some());
            assert!(
                started(&s.on_candidates(batch(&s, 1, &["b"]))).is_empty(),
                "no automatic restart: {stop:?}"
            );
            let (_, again) = s.set_query(query("a"));
            assert_eq!(started(&again).len(), 1, "a new query lifts it");
            assert_eq!(s.status().match_stopped, None);
        }
    }

    #[test]
    fn the_cap_keeps_the_fitting_prefix_stops_the_walk_and_stays_searchable() {
        let mut s = RecursiveSession::new(
            Path::new("/r"),
            false,
            SessionLimits {
                max_entries: 3,
                max_bytes: usize::MAX,
            },
        );
        s.bind_walk(EffectId(5));
        let (g, _) = s.set_query(query("a"));
        let actions = s.on_candidates(batch(&s, 0, &["a1", "a2", "a3", "a4", "a5"]));
        assert_eq!(cancels(&actions), [EffectId(5)], "the walk is stopped");
        assert_eq!(s.status().candidates, 3, "the prefix that fits is kept");
        let pass = started(&actions);
        assert_eq!(
            pass.iter().map(|p| (p.1, p.2)).collect::<Vec<_>>(),
            [(0, 3)],
            "still searchable"
        );
        s.on_candidates(batch(&s, 1, &["a6"]));
        s.on_walk_end(WalkEndMsg {
            session: s.id(),
            sent: 2,
            finish: WalkFinish::Interrupted,
        });
        assert_eq!(s.status().walk, Some(WalkOutcome::CappedCandidates));
        assert_eq!(s.status().candidates, 3, "nothing after the cap");
        let _ = g;
    }

    #[test]
    fn the_byte_bound_is_exact() {
        let one = cand_cost(&cand("abc")).unwrap();
        let mut s = RecursiveSession::new(
            Path::new("/r"),
            false,
            SessionLimits {
                max_entries: usize::MAX,
                max_bytes: 2 * one,
            },
        );
        s.on_candidates(batch(&s, 0, &["abc", "def"]));
        assert_eq!(s.status().candidates, 2, "exactly the budget fits");
        s.on_candidates(batch(&s, 1, &["ghi"]));
        assert_eq!(s.status().candidates, 2, "one byte more does not");
        s.on_walk_end(WalkEndMsg {
            session: s.id(),
            sent: 2,
            finish: WalkFinish::Ended(WalkEnd::Complete),
        });
        assert_eq!(s.status().walk, Some(WalkOutcome::CappedCandidates));
    }

    #[test]
    fn an_invalid_term_or_no_term_finds_nothing() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.on_candidates(batch(&s, 0, &["a"]));
        let (_, a) = s.set_query(query("a//"));
        assert_eq!(started(&a), NO_PASS);
        assert_eq!(s.status().term_error, Some(TermError::TrailingDoubleSlash));
        let (_, a) = s.set_query(None);
        assert_eq!(started(&a), NO_PASS);
        assert_eq!(s.status().term_error, None);
    }

    #[test]
    fn events_of_another_session_are_ignored() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        let other = RecursiveSession::new(Path::new("/o"), false, BIG);
        s.on_candidates(CandBatch {
            session: other.id(),
            seq: 0,
            entries: vec![cand("a")],
        });
        assert_eq!(s.status().candidates, 0);
    }

    #[test]
    fn a_pass_snapshot_is_o1_and_its_range_is_fixed() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        for i in 0..1000u64 {
            s.on_candidates(batch(&s, i, &["a"]));
        }
        let chunks = s.store().chunk_count();
        let before = Arc::strong_count(s.store());
        let (_, a) = s.set_query(query("a"));
        let Some(Action::StartPass(spec)) = a.into_iter().next() else {
            panic!("no pass")
        };
        assert_eq!(
            Arc::strong_count(s.store()),
            before + 1,
            "the snapshot is one Arc clone"
        );
        assert_eq!(s.store().chunk_count(), chunks, "no chunk list was built");
        s.on_candidates(batch(&s, 1000, &["a"]));
        assert_eq!(
            (spec.from, spec.to),
            (0, 1000),
            "appending does not move a started pass's range"
        );
        assert!(
            spec.store.chunk_at(1000).unwrap().is_some(),
            "the shared store grew"
        );
    }

    fn verdict(
        s: &RecursiveSession,
        g: Generation,
        pass: PassId,
        seq: u64,
        survives: bool,
    ) -> HitBatch {
        HitBatch {
            session: s.id(),
            generation: g,
            pass,
            seq,
            hits: Vec::new(),
            keep: Some(survives),
        }
    }

    #[test]
    fn the_held_cursor_rides_on_the_first_pass_of_its_generation_only() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        let (g, a) = s.set_query_keeping(query("a"), Some("a1".into()));
        assert_eq!(started(&a), NO_PASS);
        let a = s.on_candidates(batch(&s, 0, &["a0", "a1"]));
        let Some(Action::StartPass(first)) = a.into_iter().next() else {
            panic!("no pass")
        };
        assert_eq!(first.keep.as_deref(), Some(Path::new("a1")));
        s.on_candidates(batch(&s, 1, &["a2"]));
        let (shown, _) = s.on_hits(verdict(&s, g, first.pass, 0, true));
        assert!(shown.is_empty(), "a verdict carries no hits");
        assert_eq!(s.take_cursor_verdict(), Some(CursorVerdict::Survives(true)));
        assert_eq!(s.take_cursor_verdict(), None, "taken once");
        let a = s.on_pass_end(end(&s, g, first.pass, 1, PassEnd::Done { to: 2 }));
        let Some(Action::StartPass(later)) = a.into_iter().next() else {
            panic!("no later pass")
        };
        assert_eq!(later.keep, None);
    }

    #[test]
    fn a_stale_verdict_is_dropped_and_a_pass_without_one_reports_it_lost() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.on_candidates(batch(&s, 0, &["a0", "a1"]));
        let (g1, a1) = s.set_query_keeping(query("a"), Some("a1".into()));
        let p1 = started(&a1)[0].0;
        let (g2, a2) = s.set_query_keeping(query("a1"), Some("a1".into()));
        let p2 = started(&a2)[0].0;
        s.on_hits(verdict(&s, g1, p1, 0, true));
        assert_eq!(
            s.take_cursor_verdict(),
            None,
            "the old generation's verdict is stale"
        );
        s.on_pass_end(end(&s, g2, p2, 0, PassEnd::Interrupted));
        assert_eq!(s.take_cursor_verdict(), Some(CursorVerdict::Lost));
        s.on_hits(verdict(&s, g2, p2, 0, true));
        assert_eq!(s.take_cursor_verdict(), None);
    }

    fn zoxide_done(s: &RecursiveSession, folders: &[&str]) -> ZoxideMsg {
        ZoxideMsg {
            session: s.id(),
            finish: ZoxideFinish::Ended(crate::core::zoxide::QueryEnd::Done(
                folders.iter().map(PathBuf::from).collect(),
            )),
        }
    }

    #[test]
    fn no_pass_starts_while_zoxide_is_pending_then_zoxide_comes_first() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.expect_zoxide();
        s.bind_zoxide(EffectId(77));
        let (_, a) = s.set_query(query("a"));
        assert_eq!(started(&a), NO_PASS);
        let a = s.on_candidates(batch(&s, 0, &["a1", "deep/a2"]));
        assert!(
            started(&a).is_empty(),
            "walk candidates are kept, no pass while pending"
        );
        assert!(!s.settled());
        let a = s.on_zoxide(zoxide_done(&s, &["deep/a2", "z/a3"]));
        let Some(Action::StartPass(spec)) = a.into_iter().next() else {
            panic!("no pass after zoxide")
        };
        let z: Vec<_> = spec
            .zoxide
            .as_deref()
            .unwrap()
            .iter()
            .map(|c| c.rel.clone())
            .collect();
        assert_eq!(
            z,
            [PathBuf::from("deep/a2"), PathBuf::from("z/a3")],
            "zoxide's folders, in its order"
        );
        assert!(spec
            .zoxide
            .as_deref()
            .unwrap()
            .iter()
            .all(|c| c.dtype == DType::Dir));
        assert!(
            spec.skip.as_deref().unwrap().contains(Path::new("deep/a2")),
            "the walk's record of it is skipped"
        );
        assert_eq!((spec.from, spec.to), (0, 2));
        let a = s.on_pass_end(end(
            &s,
            spec.generation,
            spec.pass,
            0,
            PassEnd::Done { to: 2 },
        ));
        assert_eq!(started(&a), NO_PASS);
        let a = s.on_candidates(batch(&s, 1, &["a4"]));
        let Some(Action::StartPass(later)) = a.into_iter().next() else {
            panic!("no later pass")
        };
        assert!(later.zoxide.is_none() && later.skip.is_some());
        let (_, a) = s.set_query(query("a"));
        let Some(Action::StartPass(next)) =
            a.into_iter().find(|a| matches!(a, Action::StartPass(_)))
        else {
            panic!()
        };
        assert!(next.zoxide.is_some());
    }

    #[test]
    fn zoxide_alone_starts_a_pass_with_an_empty_store() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.expect_zoxide();
        s.set_query(query("a"));
        let a = s.on_zoxide(zoxide_done(&s, &["a"]));
        assert_eq!(
            started(&a).len(),
            1,
            "zoxide's folders are compared before the walk sent anything"
        );
    }

    #[test]
    fn the_deadline_closes_a_pending_phase_and_a_late_reply_is_dropped() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.expect_zoxide();
        s.bind_zoxide(EffectId(77));
        s.set_query(query("a"));
        s.on_candidates(batch(&s, 0, &["a1"]));
        let other = RecursiveSession::new(Path::new("/r"), false, BIG);
        assert!(s.zoxide_deadline(other.id()).is_empty());
        assert!(s.zoxide_pending());
        let a = s.zoxide_deadline(s.id());
        assert_eq!(cancels(&a), [EffectId(77)], "the query is stopped");
        assert_eq!(started(&a).len(), 1, "the walk's hits are released");
        assert_eq!(s.status().zoxide, Some(ZoxideNote::TimedOut));
        let a = s.on_zoxide(zoxide_done(&s, &["a9"]));
        assert!(a.is_empty());
        assert!(
            s.zoxide_deadline(s.id()).is_empty(),
            "a second deadline changes nothing"
        );
    }

    #[test]
    fn a_failed_or_absent_zoxide_closes_the_phase_walk_only() {
        use crate::core::zoxide::QueryEnd;
        for (finish, note) in [
            (
                ZoxideFinish::Ended(QueryEnd::Failed("boom".into())),
                Some(ZoxideNote::Failed("boom".into())),
            ),
            (ZoxideFinish::Ended(QueryEnd::Absent), None),
        ] {
            let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
            s.expect_zoxide();
            s.set_query(query("a"));
            s.on_candidates(batch(&s, 0, &["a1"]));
            let a = s.on_zoxide(ZoxideMsg {
                session: s.id(),
                finish,
            });
            let Some(Action::StartPass(spec)) = a.into_iter().next() else {
                panic!("walk only")
            };
            assert!(spec.zoxide.is_none() && spec.skip.is_none());
            assert_eq!(s.status().zoxide, note);
        }
    }

    #[test]
    fn a_held_end_reports_lost_only_after_the_verdict_had_its_chance() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.on_candidates(batch(&s, 0, &["a0"]));
        let (g, a) = s.set_query_keeping(query("a"), Some("a0".into()));
        let p = started(&a)[0].0;
        s.on_pass_end(end(&s, g, p, 1, PassEnd::Done { to: 1 }));
        assert_eq!(s.take_cursor_verdict(), None);
        s.on_hits(verdict(&s, g, p, 0, false));
        assert_eq!(
            s.take_cursor_verdict(),
            Some(CursorVerdict::Survives(false))
        );
    }
}
