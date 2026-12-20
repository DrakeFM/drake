//! The guard exists before submission so even an unpolled future reports interruption.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;

use super::matching::{components, CandView, MatchCursor, Scratch};
use super::session::{
    CandBatch, Generation, Hit, HitBatch, PassEnd, PassEndMsg, PassId, PassSpec, SessionId,
    WalkEndMsg, WalkFinish, ZoxideFinish, ZoxideMsg,
};
use crate::core::effect::{
    DType, EffectClass, EffectId, EffectMeta, EffectOutcome, EffectState, Priority,
};
use crate::headless::walk_helper::{WalkEnd, WalkEntry};

#[derive(Debug, Clone, Copy)]
pub struct PassConfig {
    pub budget: u32,
    pub hit_batch: usize,
    pub deadline: Duration,
}

impl PassConfig {
    pub fn tuned() -> Self {
        Self {
            budget: crate::tuning::recursive::MATCH_BUDGET.max(1),
            hit_batch: crate::tuning::recursive::HIT_BATCH.max(1),
            deadline: crate::tuning::recursive::PASS_DEADLINE,
        }
    }
}

pub struct PassHandle {
    pub pass: PassId,
    pub effect: EffectId,
    pub end: oneshot::Receiver<PassEndMsg>,
}

pub struct WalkHandle {
    pub effect: EffectId,
    pub end: oneshot::Receiver<WalkEndMsg>,
}

struct PassGuard {
    tx: Option<oneshot::Sender<PassEndMsg>>,
    session: SessionId,
    generation: Generation,
    pass: PassId,
    sent: u64,
}

impl PassGuard {
    fn send(&mut self, end: PassEnd) {
        if let Some(tx) = self.tx.take() {
            let msg = PassEndMsg {
                session: self.session,
                generation: self.generation,
                pass: self.pass,
                sent: self.sent,
                end,
            };
            let _ = tx.send(msg);
        }
    }
}

impl Drop for PassGuard {
    fn drop(&mut self) {
        self.send(PassEnd::Interrupted);
    }
}

struct WalkGuard {
    tx: Option<oneshot::Sender<WalkEndMsg>>,
    session: SessionId,
    sent: u64,
}

impl WalkGuard {
    fn send(&mut self, finish: WalkFinish) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(WalkEndMsg {
                session: self.session,
                sent: self.sent,
                finish,
            });
        }
    }
}

impl Drop for WalkGuard {
    fn drop(&mut self) {
        self.send(WalkFinish::Interrupted);
    }
}

pub fn submit_pass(
    spec: PassSpec,
    hits: async_channel::Sender<HitBatch>,
    cfg: PassConfig,
) -> PassHandle {
    submit_pass_as(crate::SCHEDULER.next_id(), spec, hits, cfg)
}

fn submit_pass_as(
    id: EffectId,
    spec: PassSpec,
    hits: async_channel::Sender<HitBatch>,
    cfg: PassConfig,
) -> PassHandle {
    let (tx, end) = oneshot::channel();
    let pass = spec.pass;
    let mut guard = PassGuard {
        tx: Some(tx),
        session: spec.session,
        generation: spec.generation,
        pass,
        sent: 0,
    };
    crate::SCHEDULER.submit(
        EffectMeta {
            id,
            class: EffectClass::Read,
            priority: Priority::Interactive,
            deadline: Some(cfg.deadline),
            label: crate::strings::MSG_RECURSIVE_MATCHING.into(),
            window: None,
        },
        async move {
            let end = run_pass(&spec, &hits, cfg, &mut guard).await;
            guard.send(end);
            EffectState::Done(EffectOutcome::Unit)
        },
    );
    PassHandle {
        pass,
        effect: id,
        end,
    }
}

struct Matcher {
    budget: u32,
    cursor: MatchCursor,
    scratch: Scratch,
    cfg: PassConfig,
}

impl Matcher {
    async fn matches(&mut self, query: &super::matching::RecursiveQuery, cand: &WalkEntry) -> bool {
        let comps = components(&cand.rel);
        let view = CandView {
            components: &comps,
            is_dir: cand.dtype == DType::Dir,
        };
        self.cursor.reset();
        loop {
            if let Some(m) = self
                .cursor
                .advance(query, &view, &mut self.scratch, &mut self.budget)
            {
                return m;
            }
            tokio::task::yield_now().await;
            self.budget = self.cfg.budget;
        }
    }

    async fn tick(&mut self) {
        if self.budget == 0 {
            tokio::task::yield_now().await;
            self.budget = self.cfg.budget;
        }
        self.budget -= 1;
    }
}

async fn cursor_verdict(
    spec: &PassSpec,
    keep: &std::path::Path,
    m: &mut Matcher,
) -> Result<bool, PassEnd> {
    if let Some(cand) = spec
        .zoxide
        .as_deref()
        .and_then(|z| z.iter().find(|c| c.rel == keep))
    {
        return Ok(m.matches(&spec.query, cand).await);
    }
    let mut index = 0;
    while index < spec.to {
        let (start, chunk) = match spec.store.chunk_at(index) {
            Ok(Some(c)) => c,
            Ok(None) => {
                return Err(PassEnd::Failed(
                    crate::strings::MSG_RECURSIVE_CANDIDATE_MISSING.into(),
                ))
            }
            Err(e) => return Err(PassEnd::Failed(e.to_string())),
        };
        let skip = index.saturating_sub(start);
        for cand in chunk.iter().skip(skip).take(spec.to.saturating_sub(index)) {
            m.tick().await;
            if cand.rel == keep {
                return Ok(m.matches(&spec.query, cand).await);
            }
        }
        let next = start.checked_add(chunk.len()).ok_or_else(|| {
            PassEnd::Failed(crate::strings::MSG_RECURSIVE_CANDIDATE_MISSING.into())
        })?;
        if next <= index {
            return Err(PassEnd::Failed(
                crate::strings::MSG_RECURSIVE_CANDIDATE_MISSING.into(),
            ));
        }
        index = next;
    }
    Ok(false)
}

async fn run_pass(
    spec: &PassSpec,
    out: &async_channel::Sender<HitBatch>,
    cfg: PassConfig,
    guard: &mut PassGuard,
) -> PassEnd {
    let mut m = Matcher {
        budget: cfg.budget,
        cursor: MatchCursor::default(),
        scratch: Scratch::default(),
        cfg,
    };
    let mut batch: Vec<Hit> = Vec::new();
    if let Some(keep) = spec.keep.as_deref() {
        let survives = match cursor_verdict(spec, keep, &mut m).await {
            Ok(s) => s,
            Err(end) => return end,
        };
        if !send(out, spec, guard, &mut batch, Some(survives)).await {
            return PassEnd::Failed(crate::strings::MSG_RECURSIVE_RECEIVER_GONE.into());
        }
    }
    for (rank, cand) in spec.zoxide.iter().flat_map(|z| z.iter()).enumerate() {
        m.tick().await;
        if m.matches(&spec.query, cand).await {
            batch.push(Hit {
                index: rank,
                cand: cand.clone(),
            });
            if batch.len() >= cfg.hit_batch && !send(out, spec, guard, &mut batch, None).await {
                return PassEnd::Failed(crate::strings::MSG_RECURSIVE_RECEIVER_GONE.into());
            }
        }
    }
    let mut chunk: Option<(usize, Arc<[WalkEntry]>)> = None;
    for index in spec.from..spec.to {
        m.tick().await;
        let in_chunk =
            |c: &(usize, Arc<[WalkEntry]>)| index.checked_sub(c.0).is_some_and(|i| i < c.1.len());
        if !chunk.as_ref().is_some_and(in_chunk) {
            chunk = match spec.store.chunk_at(index) {
                Ok(Some(c)) => Some(c),
                Ok(None) => {
                    return PassEnd::Failed(crate::strings::MSG_RECURSIVE_CANDIDATE_MISSING.into())
                }
                Err(e) => return PassEnd::Failed(e.to_string()),
            };
        }
        let Some(cand) = chunk
            .as_ref()
            .and_then(|(start, c)| index.checked_sub(*start).and_then(|i| c.get(i)))
        else {
            return PassEnd::Failed(crate::strings::MSG_RECURSIVE_CANDIDATE_MISSING.into());
        };
        if spec.skip.as_deref().is_some_and(|s| s.contains(&cand.rel)) {
            continue;
        }
        if m.matches(&spec.query, cand).await {
            batch.push(Hit {
                index,
                cand: cand.clone(),
            });
            if batch.len() >= cfg.hit_batch && !send(out, spec, guard, &mut batch, None).await {
                return PassEnd::Failed(crate::strings::MSG_RECURSIVE_RECEIVER_GONE.into());
            }
        }
    }
    if !batch.is_empty() && !send(out, spec, guard, &mut batch, None).await {
        return PassEnd::Failed(crate::strings::MSG_RECURSIVE_RECEIVER_GONE.into());
    }
    PassEnd::Done { to: spec.to }
}

async fn send(
    out: &async_channel::Sender<HitBatch>,
    spec: &PassSpec,
    guard: &mut PassGuard,
    batch: &mut Vec<Hit>,
    keep: Option<bool>,
) -> bool {
    let msg = HitBatch {
        session: spec.session,
        generation: spec.generation,
        pass: spec.pass,
        seq: guard.sent,
        hits: std::mem::take(batch),
        keep,
    };
    if out.send(msg).await.is_err() {
        return false;
    }
    guard.sent = guard.sent.saturating_add(1);
    true
}

pub struct ZoxideHandle {
    pub effect: EffectId,
    pub end: oneshot::Receiver<ZoxideMsg>,
}

struct ZoxideGuard {
    tx: Option<oneshot::Sender<ZoxideMsg>>,
    session: SessionId,
}

impl ZoxideGuard {
    fn send(&mut self, finish: ZoxideFinish) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(ZoxideMsg {
                session: self.session,
                finish,
            });
        }
    }
}

impl Drop for ZoxideGuard {
    fn drop(&mut self) {
        self.send(ZoxideFinish::Interrupted);
    }
}

pub fn submit_zoxide(
    session: SessionId,
    program: std::ffi::OsString,
    root: std::path::PathBuf,
    hidden: bool,
    limits: crate::core::zoxide::QueryLimits,
    deadline: Duration,
) -> ZoxideHandle {
    let (tx, end) = oneshot::channel();
    let mut guard = ZoxideGuard {
        tx: Some(tx),
        session,
    };
    let id = crate::SCHEDULER.next_id();
    crate::SCHEDULER.submit(
        EffectMeta {
            id,
            class: EffectClass::Read,
            priority: Priority::Interactive,
            deadline: Some(deadline),
            label: crate::strings::MSG_ZOXIDE_QUERY.into(),
            window: None,
        },
        async move {
            #[cfg(feature = "test-hooks")]
            if let Err(e) = crate::ops::wayland_test::zoxide().await {
                tracing::warn!(target: "drake::zoxide", error = %e, "zoxide: gate");
            }
            let started = std::time::Instant::now();
            let end = crate::core::zoxide::query(&program, &root, hidden, limits).await;
            let end = probe_zoxide(&root, end).await;
            tracing::debug!(target: "drake::zoxide", ?end, ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX), "zoxide: query");
            guard.send(ZoxideFinish::Ended(end));
            EffectState::Done(EffectOutcome::Unit)
        },
    );
    ZoxideHandle { effect: id, end }
}

async fn probe_zoxide(
    root: &std::path::Path,
    end: crate::core::zoxide::QueryEnd,
) -> crate::core::zoxide::QueryEnd {
    use crate::core::zoxide::QueryEnd;
    let (folders, capped) = match end {
        QueryEnd::Done(f) => (f, false),
        QueryEnd::Capped(f) => (f, true),
        other => return other,
    };
    if folders.is_empty() {
        return if capped {
            QueryEnd::Capped(folders)
        } else {
            QueryEnd::Done(folders)
        };
    }
    let abs: Vec<std::path::PathBuf> = folders.iter().map(|r| root.join(r)).collect();
    let dirs: std::collections::HashSet<std::path::PathBuf> =
        crate::headless::stat_helper::stat_paths_detailed(&abs)
            .await
            .into_iter()
            .filter(|s| s.is_dir)
            .map(|s| s.path)
            .collect();
    let before = folders.len();
    let kept: Vec<_> = folders
        .into_iter()
        .zip(abs)
        .filter(|(_, a)| dirs.contains(a))
        .map(|(r, _)| r)
        .collect();
    tracing::debug!(target: "drake::zoxide", listed = before, kept = kept.len(), "zoxide: probed");
    if capped {
        QueryEnd::Capped(kept)
    } else {
        QueryEnd::Done(kept)
    }
}

pub fn submit_recursive_walk(
    session: SessionId,
    root: std::path::PathBuf,
    hidden: bool,
    cap: usize,
    out: async_channel::Sender<CandBatch>,
) -> WalkHandle {
    let label = crate::strings::msg_walking(&root);
    submit_walk(session, label, out, move |tx| async move {
        crate::headless::walk_helper::walk_via_helper(&root, hidden, cap, tx).await
    })
}

pub fn submit_walk<S, F>(
    session: SessionId,
    label: String,
    out: async_channel::Sender<CandBatch>,
    source: S,
) -> WalkHandle
where
    S: FnOnce(async_channel::Sender<Vec<WalkEntry>>) -> F + Send + 'static,
    F: std::future::Future<Output = WalkEnd> + Send + 'static,
{
    let (tx, end) = oneshot::channel();
    let mut guard = WalkGuard {
        tx: Some(tx),
        session,
        sent: 0,
    };
    let id = crate::SCHEDULER.next_id();
    crate::SCHEDULER.submit(
        EffectMeta {
            id,
            class: EffectClass::Read,
            priority: Priority::Bulk,
            deadline: None,
            label,
            window: None,
        },
        async move {
            // Bounded forwarding propagates backpressure to the walker.
            let (inner_tx, inner_rx) = async_channel::bounded::<Vec<WalkEntry>>(2);
            let forward = async {
                while let Ok(entries) = inner_rx.recv().await {
                    let msg = CandBatch {
                        session,
                        seq: guard.sent,
                        entries,
                    };
                    if out.send(msg).await.is_err() {
                        break;
                    }
                    guard.sent = guard.sent.saturating_add(1);
                }
                inner_rx.close();
            };
            let (walk_end, ()) = tokio::join!(source(inner_tx), forward);
            guard.send(WalkFinish::Ended(walk_end));
            EffectState::Done(EffectOutcome::Unit)
        },
    );
    WalkHandle { effect: id, end }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::recursive_search::session::tests::{cand, query, BIG};
    use crate::core::recursive_search::session::{Action, RecursiveSession, WalkOutcome};
    use std::path::Path;

    const FAST: PassConfig = PassConfig {
        budget: 64,
        hit_batch: 2,
        deadline: Duration::from_secs(10),
    };

    fn start(actions: Vec<Action>) -> Option<PassSpec> {
        actions.into_iter().find_map(|a| {
            if let Action::StartPass(p) = a {
                Some(p)
            } else {
                None
            }
        })
    }

    fn session_with(n: usize) -> RecursiveSession {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        let entries = (0..n).map(|i| cand(&format!("a{i:05}"))).collect();
        s.on_candidates(CandBatch {
            session: s.id(),
            seq: 0,
            entries,
        });
        s
    }

    fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        crate::TOKIO.block_on(f)
    }

    #[test]
    fn a_pass_sends_its_hits_in_order_then_exactly_one_done() {
        let mut s = session_with(9);
        let (_, actions) = s.set_query(query("a"));
        let spec = start(actions).expect("a pass");
        let (tx, rx) = async_channel::bounded(16);
        let handle = submit_pass(spec, tx, FAST);
        s.bind_pass(handle.pass, handle.effect);
        let end = block(handle.end).expect("one end");
        assert_eq!(end.end, PassEnd::Done { to: 9 });
        assert_eq!(end.sent, 5, "9 hits in batches of 2");
        let mut shown = Vec::new();
        while let Ok(b) = rx.try_recv() {
            shown.extend(s.on_hits(b).0.into_iter().map(|h| h.index));
        }
        assert_eq!(shown, (0..9).collect::<Vec<_>>(), "discovery order");
        s.on_pass_end(end);
        assert_eq!(s.pass_running(), None);
        assert_eq!(s.status().compared, 9);
    }

    #[test]
    fn a_full_data_channel_does_not_hold_back_the_end_of_a_cancelled_pass() {
        let mut s = session_with(50);
        let (_, actions) = s.set_query(query("a"));
        let spec = start(actions).expect("a pass");
        let (tx, rx) = async_channel::bounded(1);
        let handle = submit_pass(spec, tx, FAST);
        s.bind_pass(handle.pass, handle.effect);
        block(async {
            while rx.is_empty() {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        let (_, actions) = s.set_query(query("a0"));
        let cancelled: Vec<_> = actions
            .iter()
            .filter_map(|a| {
                if let Action::Cancel(e) = a {
                    Some(*e)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(cancelled, [handle.effect]);
        crate::SCHEDULER.cancel(handle.effect);
        let end = block(handle.end).expect("the end arrives over its one-shot");
        assert_eq!(end.end, PassEnd::Interrupted);
        assert_eq!(end.sent, 1, "only the fully sent batch counts");
        let next = start(actions).expect("the new query's pass starts at once");
        assert_eq!((next.from, next.to), (0, 50));
    }

    #[test]
    fn a_pass_cancelled_before_it_starts_still_ends_once() {
        let mut s = session_with(3);
        let (_, actions) = s.set_query(query("a"));
        let spec = start(actions).expect("a pass");
        let id = crate::SCHEDULER.next_id();
        crate::SCHEDULER.cancel(id);
        let (tx, rx) = async_channel::bounded(16);
        let handle = submit_pass_as(id, spec, tx, FAST);
        s.bind_pass(handle.pass, handle.effect);
        let end = block(handle.end).expect("one end, though it never ran");
        assert_eq!((end.end.clone(), end.sent), (PassEnd::Interrupted, 0));
        assert!(rx.try_recv().is_err(), "it never ran");
        s.on_pass_end(end);
        assert_eq!(s.pass_running(), None, "no longer running");
    }

    #[test]
    fn a_pass_that_outruns_its_deadline_is_interrupted_once() {
        let mut s = session_with(2000);
        let (_, actions) = s.set_query(query("a"));
        let spec = start(actions).expect("a pass");
        let (tx, rx) = async_channel::bounded(1);
        let handle = submit_pass(
            spec,
            tx,
            PassConfig {
                budget: 64,
                hit_batch: 1,
                deadline: Duration::from_millis(50),
            },
        );
        let end = block(handle.end).expect("one end");
        assert_eq!(
            (end.end.clone(), end.sent),
            (PassEnd::Interrupted, 1),
            "one batch got through"
        );
        s.bind_pass(handle.pass, handle.effect);
        assert!(s.on_pass_end(end).is_empty());
        assert!(s.status().match_stopped.is_none(), "held");
        let b = rx.try_recv().expect("the sent batch");
        let (shown, actions) = s.on_hits(b);
        assert_eq!(shown.len(), 1);
        assert!(actions.is_empty(), "no restart");
        assert!(
            s.status().match_stopped.is_some(),
            "after its data: {:?}",
            s.status()
        );
    }

    fn pass_with_keep(rels: &[&str], term: &str, keep: Option<&str>) -> Vec<HitBatch> {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.on_candidates(CandBatch {
            session: s.id(),
            seq: 0,
            entries: rels.iter().map(|r| cand(r)).collect(),
        });
        let (_, actions) = s.set_query_keeping(query(term), keep.map(Into::into));
        let spec = start(actions).expect("a pass");
        let (tx, rx) = async_channel::bounded(64);
        let handle = submit_pass(spec, tx, FAST);
        let end = block(handle.end).expect("one end");
        assert!(matches!(end.end, PassEnd::Done { .. }), "{:?}", end.end);
        let mut out = Vec::new();
        while let Ok(b) = rx.try_recv() {
            out.push(b);
        }
        assert_eq!(out.len() as u64, end.sent);
        out
    }

    fn hit_rels(batches: &[HitBatch]) -> Vec<String> {
        batches
            .iter()
            .flat_map(|b| &b.hits)
            .map(|h| h.cand.rel.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_cursor_verdict_comes_first_with_the_pass_s_own_criteria() {
        let folder = ["x", "src/", "a/src", "src/b"];
        let with = pass_with_keep(&folder, "src/", Some("src"));
        assert_eq!(
            with[0].keep,
            Some(true),
            "the folder `src` is a hit of `src/`"
        );
        assert!(
            with[0].hits.is_empty() && with[0].seq == 0,
            "the verdict is the first batch, without hits"
        );
        assert!(with[1..].iter().all(|b| b.keep.is_none()));
        let without = pass_with_keep(&folder, "src/", None);
        assert_eq!(
            hit_rels(&with),
            hit_rels(&without),
            "hit order unchanged by the verdict"
        );
        let file = pass_with_keep(&["x", "src", "a/src"], "src/", Some("src"));
        assert_eq!(
            file[0].keep,
            Some(false),
            "a file `src` is no hit of `src/`"
        );
        let none = pass_with_keep(&folder, "src", Some("gone/src"));
        assert_eq!(none[0].keep, Some(false));
    }

    #[test]
    fn zoxide_folders_come_first_and_the_walk_does_not_repeat_them() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        s.expect_zoxide();
        let entries = ["src/", "a/src/", "deep/x/src/", "srcfile"]
            .iter()
            .map(|r| cand(r))
            .collect();
        s.on_candidates(CandBatch {
            session: s.id(),
            seq: 0,
            entries,
        });
        s.set_query_keeping(query("src"), Some("deep/x/src".into()));
        let msg = crate::core::recursive_search::session::ZoxideMsg {
            session: s.id(),
            finish: ZoxideFinish::Ended(crate::core::zoxide::QueryEnd::Done(vec![
                "deep/x/src".into(),
                "z/notsrc".into(),
            ])),
        };
        let spec = start(s.on_zoxide(msg)).expect("a pass");
        let (tx, rx) = async_channel::bounded(64);
        let handle = submit_pass(spec, tx, FAST);
        block(handle.end).expect("one end");
        let mut batches = Vec::new();
        while let Ok(b) = rx.try_recv() {
            batches.push(b);
        }
        assert_eq!(
            batches[0].keep,
            Some(true),
            "the held cursor found among zoxide's folders"
        );
        assert_eq!(
            hit_rels(&batches),
            ["deep/x/src", "z/notsrc", "src/", "a/src/", "srcfile"],
            "zoxide first in its order, then discovery order, no repeat"
        );
    }

    #[test]
    fn a_zoxide_query_has_exactly_one_end() {
        let s = RecursiveSession::new(Path::new("/r"), false, BIG);
        let missing = std::ffi::OsString::from("/nonexistent/drake-no-zoxide");
        let limits = crate::core::zoxide::QueryLimits {
            max_bytes: 1024,
            max_entries: 10,
        };
        let h = submit_zoxide(
            s.id(),
            missing,
            "/r".into(),
            false,
            limits,
            Duration::from_secs(5),
        );
        let msg = block(h.end).expect("one end");
        assert_eq!(
            msg.finish,
            ZoxideFinish::Ended(crate::core::zoxide::QueryEnd::Absent)
        );
        let h = submit_zoxide(
            s.id(),
            "sleep".into(),
            "/r".into(),
            false,
            limits,
            Duration::from_secs(5),
        );
        crate::SCHEDULER.cancel(h.effect);
        let msg = block(h.end).expect("one end");
        assert!(matches!(
            msg.finish,
            ZoxideFinish::Interrupted | ZoxideFinish::Ended(_)
        ));
    }

    #[test]
    fn a_pass_dropped_before_its_verdict_reports_it_lost() {
        let mut s = session_with(3);
        let (_, actions) = s.set_query_keeping(query("a"), Some("a00001".into()));
        let spec = start(actions).expect("a pass");
        let id = crate::SCHEDULER.next_id();
        crate::SCHEDULER.cancel(id);
        let (tx, rx) = async_channel::bounded(16);
        let handle = submit_pass_as(id, spec, tx, FAST);
        s.bind_pass(handle.pass, handle.effect);
        let end = block(handle.end).expect("one end");
        assert!(rx.try_recv().is_err(), "it never ran");
        s.on_pass_end(end);
        assert_eq!(
            s.take_cursor_verdict(),
            Some(crate::core::recursive_search::session::CursorVerdict::Lost)
        );
    }

    #[test]
    fn the_walk_forwards_batches_and_ends_after_them() {
        let mut s = RecursiveSession::new(Path::new("/r"), false, BIG);
        let (tx, rx) = async_channel::bounded(8);
        let handle = submit_walk(s.id(), "walk".into(), tx, |inner| async move {
            for i in 0..3 {
                if inner.send(vec![cand(&format!("f{i}"))]).await.is_err() {
                    return WalkEnd::Failed("closed".into());
                }
            }
            WalkEnd::Complete
        });
        s.bind_walk(handle.effect);
        let end = block(handle.end).expect("one end");
        assert_eq!(end.sent, 3);
        s.on_walk_end(end);
        assert_eq!(s.status().walk, None);
        while let Ok(b) = rx.try_recv() {
            s.on_candidates(b);
        }
        assert_eq!(s.status().walk, Some(WalkOutcome::Ended(WalkEnd::Complete)));
        assert_eq!(s.status().candidates, 3);
    }

    #[test]
    fn stopping_the_walk_at_the_cap_ends_the_source_and_keeps_capped() {
        let mut s = RecursiveSession::new(
            Path::new("/r"),
            false,
            crate::core::recursive_search::session::SessionLimits {
                max_entries: 2,
                max_bytes: usize::MAX,
            },
        );
        let (tx, rx) = async_channel::bounded(8);
        let (closed_tx, closed_rx) = oneshot::channel::<()>();
        let handle = submit_walk(s.id(), "walk".into(), tx, |inner| async move {
            let _closed = closed_tx;
            let mut i = 0u32;
            loop {
                if inner.send(vec![cand(&format!("f{i}"))]).await.is_err() {
                    return WalkEnd::Failed("closed".into());
                }
                i += 1;
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        s.bind_walk(handle.effect);
        let mut cancel = None;
        block(async {
            while cancel.is_none() {
                if let Ok(b) = rx.recv().await {
                    for a in s.on_candidates(b) {
                        if let Action::Cancel(e) = a {
                            cancel = Some(e);
                        }
                    }
                }
            }
        });
        assert_eq!(cancel, Some(handle.effect), "the cap stops the walk");
        crate::SCHEDULER.cancel(handle.effect);
        assert!(block(closed_rx).is_err(), "the source was dropped");
        let end = block(handle.end).expect("one end");
        assert_eq!(end.finish, WalkFinish::Interrupted);
        while let Ok(b) = rx.try_recv() {
            s.on_candidates(b);
        }
        s.on_walk_end(end);
        assert_eq!(
            s.status().walk,
            Some(WalkOutcome::CappedCandidates),
            "the stop's Interrupted does not override"
        );
        assert_eq!(s.status().candidates, 2);
    }
}
