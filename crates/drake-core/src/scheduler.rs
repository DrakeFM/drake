use std::collections::HashMap;
use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Notify, Semaphore};

use crate::effect::{EffectId, EffectMeta, EffectState, Priority};

const NAV_SLOTS: usize = crate::tuning::scheduler::NAV_SLOTS;
const VISIBLE_SLOTS: usize = crate::tuning::scheduler::VISIBLE_SLOTS;
const INTERACTIVE_SLOTS: usize = crate::tuning::scheduler::INTERACTIVE_SLOTS;
const BACKGROUND_SLOTS: usize = crate::tuning::scheduler::BACKGROUND_SLOTS;
const BULK_SLOTS: usize = crate::tuning::scheduler::BULK_SLOTS;

struct Lanes {
    nav: Arc<Semaphore>,
    visible: Arc<Semaphore>,
    interactive: Arc<Semaphore>,
    background: Arc<Semaphore>,
    bulk: Arc<Semaphore>,
}

impl Lanes {
    fn new() -> Self {
        Lanes {
            nav: Arc::new(Semaphore::new(NAV_SLOTS)),
            visible: Arc::new(Semaphore::new(VISIBLE_SLOTS)),
            interactive: Arc::new(Semaphore::new(INTERACTIVE_SLOTS)),
            background: Arc::new(Semaphore::new(BACKGROUND_SLOTS)),
            bulk: Arc::new(Semaphore::new(BULK_SLOTS)),
        }
    }

    fn for_priority(&self, p: Priority) -> Arc<Semaphore> {
        match p {
            Priority::Nav => self.nav.clone(),
            Priority::Visible => self.visible.clone(),
            Priority::Interactive => self.interactive.clone(),
            Priority::Background => self.background.clone(),
            Priority::Bulk => self.bulk.clone(),
        }
    }
}

#[derive(Default)]
struct CancelState {
    set: Mutex<HashSet<EffectId>>,
    stale_before: AtomicU64,
    waiters: Mutex<HashMap<EffectId, Arc<Notify>>>,
}

impl CancelState {
    fn waiter(&self, id: EffectId) -> Arc<Notify> {
        self.waiters
            .lock()
            .unwrap()
            .entry(id)
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    fn forget(&self, id: EffectId) {
        self.waiters.lock().unwrap().remove(&id);
    }

    fn cancel(&self, id: EffectId) {
        self.set.lock().unwrap().insert(id);
        if let Some(n) = self.waiters.lock().unwrap().get(&id) {
            n.notify_waiters();
        }
    }

    fn cancel_stale(&self, before: EffectId) {
        let watermark = self
            .stale_before
            .fetch_max(before.0, Ordering::Relaxed)
            .max(before.0);
        // Every id below the watermark already reads as cancelled through it.
        self.set.lock().unwrap().retain(|id| id.0 >= watermark);
        for (id, n) in self.waiters.lock().unwrap().iter() {
            if id.0 < before.0 {
                n.notify_waiters();
            }
        }
    }

    fn is_cancelled(&self, id: EffectId) -> bool {
        id.0 < self.stale_before.load(Ordering::Relaxed) || self.set.lock().unwrap().contains(&id)
    }
}

#[derive(Debug)]
pub struct Completion {
    pub id: EffectId,
    pub window: Option<u32>,
    pub state: EffectState,
}

struct TerminalGuard {
    completion: Option<(async_channel::Sender<Completion>, Arc<CancelState>)>,
    id: EffectId,
    window: Option<u32>,
    label: String,
}

impl TerminalGuard {
    fn finish(&mut self, state: EffectState) {
        if let Some((tx, cancel)) = self.completion.take() {
            cancel.forget(self.id);
            // Unbounded, so `try_send` cannot fail from backpressure.
            let _ = tx.try_send(Completion {
                id: self.id,
                window: self.window,
                state,
            });
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.completion.is_some() {
            tracing::error!(
                id = self.id.0, label = %self.label,
                "effect ended without a terminal state (panicked or dropped); reporting it failed"
            );
            self.finish(EffectState::Failed(std::io::Error::other(
                "the effect stopped unexpectedly (internal error)",
            )));
        }
    }
}

pub struct Scheduler {
    next_id: AtomicU64,
    lanes: Lanes,
    cancel: Arc<CancelState>,
    tx: async_channel::Sender<Completion>,
    rx: async_channel::Receiver<Completion>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    pub fn new() -> Self {
        let (tx, rx) = async_channel::unbounded();
        Scheduler {
            next_id: AtomicU64::new(1),
            lanes: Lanes::new(),
            cancel: Arc::new(CancelState::default()),
            tx,
            rx,
        }
    }

    pub fn next_id(&self) -> EffectId {
        EffectId(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    pub fn completions(&self) -> async_channel::Receiver<Completion> {
        self.rx.clone()
    }

    pub fn submit<F>(&self, meta: EffectMeta, fut: F) -> EffectId
    where
        F: Future<Output = EffectState> + Send + 'static,
    {
        let EffectMeta {
            id,
            priority,
            deadline,
            label,
            window,
            ..
        } = meta;
        let lane = self.lanes.for_priority(priority);
        let cancel = self.cancel.clone();
        let tx = self.tx.clone();
        let waiter = cancel.waiter(id);
        let submitted = std::time::Instant::now();

        let guard = TerminalGuard {
            completion: Some((tx, cancel.clone())),
            id,
            window,
            label: label.clone(),
        };

        crate::TOKIO.spawn(async move {
            let mut guard = guard;
            // Enable first so cancellation cannot be lost between the check and select.
            let notified = waiter.notified();
            tokio::pin!(notified);
            let already = notified.as_mut().enable();
            if already || cancel.is_cancelled(id) {
                guard.finish(EffectState::Abandoned);
                return;
            }
            let acquired = tokio::select! {
                biased;
                () = notified.as_mut() => None,
                permit = lane.acquire_owned() => Some(permit),
            };
            let _permit = match acquired {
                None => {
                    guard.finish(EffectState::Abandoned);
                    return;
                }
                Some(Ok(p)) => p,
                Some(Err(_)) => {
                    guard.finish(EffectState::Failed(std::io::Error::other(
                        "effect scheduler lane closed",
                    )));
                    return;
                }
            };
            let permitted = std::time::Instant::now();
            if cancel.is_cancelled(id) {
                guard.finish(EffectState::Abandoned);
                return;
            }
            let state = match deadline {
                Some(d) => {
                    tokio::select! {
                        biased;
                        () = notified.as_mut() => EffectState::Abandoned,
                        r = tokio::time::timeout(d, fut) => match r {
                            Ok(s) => s,
                            Err(_) => EffectState::TimedOut,
                        },
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        () = notified.as_mut() => EffectState::Abandoned,
                        s = fut => s,
                    }
                }
            };
            crate::perf::effect(
                &label,
                &priority,
                permitted - submitted,
                permitted.elapsed(),
                state.outcome_name(),
            );
            match &state {
                EffectState::TimedOut => {
                    tracing::debug!(id = id.0, ?priority, %label, "effect timed out");
                }
                EffectState::Abandoned => {
                    tracing::debug!(id = id.0, ?priority, %label, "effect abandoned");
                }
                EffectState::Failed(e) => {
                    tracing::debug!(id = id.0, ?priority, %label, error = %e, "effect failed");
                }
                EffectState::Deferred(_) => {
                    tracing::debug!(id = id.0, ?priority, %label, "effect deferred (human decision)");
                }
                EffectState::Done(_) => {
                    tracing::trace!(id = id.0, ?priority, %label, "effect done");
                }
                EffectState::Pending | EffectState::Running => {}
            }
            guard.finish(state);
        });

        id
    }

    pub fn cancel(&self, id: EffectId) {
        self.cancel.cancel(id);
    }

    pub fn is_cancelled(&self, id: EffectId) -> bool {
        self.cancel.is_cancelled(id)
    }

    pub fn cancel_stale(&self, before: EffectId) {
        self.cancel.cancel_stale(before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::{EffectClass, EffectOutcome};
    use std::time::Duration;

    fn meta(id: EffectId, priority: Priority, deadline: Option<Duration>) -> EffectMeta {
        EffectMeta {
            id,
            class: EffectClass::Read,
            priority,
            deadline,
            label: format!("test-{}", id.0),
            window: None,
        }
    }

    #[test]
    fn buffered_consumers_observe_explicit_and_stale_cancellation() {
        let sched = Scheduler::new();
        let first = sched.next_id();
        let second = sched.next_id();
        assert!(!sched.is_cancelled(first));
        sched.cancel(first);
        assert!(sched.is_cancelled(first));
        assert!(!sched.is_cancelled(second));
        let current = sched.next_id();
        sched.cancel_stale(current);
        assert!(sched.is_cancelled(second));
        assert!(!sched.is_cancelled(current));
    }

    #[test]
    fn a_stale_watermark_prunes_explicit_cancels_without_changing_answers() {
        let sched = Scheduler::new();
        let ids: Vec<EffectId> = (0..100).map(|_| sched.next_id()).collect();
        for id in &ids {
            sched.cancel(*id);
        }
        let current = sched.next_id();
        sched.cancel(current);
        sched.cancel_stale(current);
        assert!(ids.iter().all(|id| sched.is_cancelled(*id)));
        assert!(
            sched.is_cancelled(current),
            "an explicit cancel at the watermark stays"
        );
        assert_eq!(
            sched.cancel.set.lock().unwrap().len(),
            1,
            "ids below the watermark are answered by it, not kept in the set"
        );
    }

    #[test]
    fn done_effect_reports_done() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let id = sched.next_id();
        sched.submit(meta(id, Priority::Background, None), async {
            EffectState::Done(EffectOutcome::Unit)
        });
        let Completion {
            id: got_id, state, ..
        } = crate::TOKIO.block_on(rx.recv()).unwrap();
        assert_eq!(got_id, id);
        assert!(matches!(state, EffectState::Done(EffectOutcome::Unit)));
    }

    #[test]
    fn deadline_yields_timed_out() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let id = sched.next_id();
        sched.submit(
            meta(id, Priority::Background, Some(Duration::from_millis(20))),
            async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                EffectState::Done(EffectOutcome::Unit)
            },
        );
        let Completion { state, .. } = crate::TOKIO.block_on(rx.recv()).unwrap();
        assert!(matches!(state, EffectState::TimedOut));
    }

    #[test]
    fn cancel_before_run_is_abandoned() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let id = sched.next_id();
        sched.cancel(id);
        sched.submit(meta(id, Priority::Background, None), async {
            EffectState::Done(EffectOutcome::Unit)
        });
        let Completion { state, .. } = crate::TOKIO.block_on(rx.recv()).unwrap();
        assert!(matches!(state, EffectState::Abandoned));
    }

    #[test]
    fn stale_drop_abandons_older_ids() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let old = sched.next_id();
        let fresh = sched.next_id();
        sched.cancel_stale(fresh);
        sched.submit(meta(old, Priority::Visible, None), async {
            EffectState::Done(EffectOutcome::Unit)
        });
        let Completion {
            id: got_id, state, ..
        } = crate::TOKIO.block_on(rx.recv()).unwrap();
        assert_eq!(got_id, old);
        assert!(matches!(state, EffectState::Abandoned));
    }

    #[test]
    fn cancel_mid_flight_abandons_promptly() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let id = sched.next_id();
        sched.submit(meta(id, Priority::Background, None), async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            EffectState::Done(EffectOutcome::Unit)
        });
        let got = crate::TOKIO.block_on(async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            sched.cancel(id);
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("cancel must abandon promptly, not after the sleep")
                .unwrap()
        });
        assert_eq!(got.id, id);
        assert!(matches!(got.state, EffectState::Abandoned));
    }

    #[test]
    fn vip_lane_not_starved_by_background() {
        let sched = Scheduler::new();
        let rx = sched.completions();

        for _ in 0..(BACKGROUND_SLOTS + 2) {
            let id = sched.next_id();
            sched.submit(meta(id, Priority::Background, None), async {
                tokio::time::sleep(Duration::from_millis(400)).await;
                EffectState::Done(EffectOutcome::Unit)
            });
        }
        let vip = sched.next_id();
        sched.submit(meta(vip, Priority::Visible, None), async {
            EffectState::Done(EffectOutcome::Unit)
        });

        let got = crate::TOKIO.block_on(async {
            tokio::time::timeout(Duration::from_millis(150), async {
                loop {
                    let Completion { id, state: st, .. } = rx.recv().await.unwrap();
                    if id == vip {
                        return matches!(st, EffectState::Done(_));
                    }
                }
            })
            .await
        });
        assert_eq!(
            got,
            Ok(true),
            "VIP effect was starved by the Background lane"
        );
    }

    #[test]
    fn nav_lane_not_starved_by_visible() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        for _ in 0..(VISIBLE_SLOTS + 4) {
            let id = sched.next_id();
            sched.submit(meta(id, Priority::Visible, None), async {
                tokio::time::sleep(Duration::from_millis(400)).await;
                EffectState::Done(EffectOutcome::Unit)
            });
        }
        let nav = sched.next_id();
        sched.submit(meta(nav, Priority::Nav, None), async {
            EffectState::Done(EffectOutcome::Unit)
        });
        let got = crate::TOKIO.block_on(async {
            tokio::time::timeout(Duration::from_millis(150), async {
                loop {
                    let Completion { id, state: st, .. } = rx.recv().await.unwrap();
                    if id == nav {
                        return matches!(st, EffectState::Done(_));
                    }
                }
            })
            .await
        });
        assert_eq!(got, Ok(true), "Nav effect was starved by the Visible lane");
    }

    fn saturate(sched: &Scheduler, priority: Priority, slots: usize) -> Vec<EffectId> {
        let free_after = sched.lanes.for_priority(priority).available_permits() - slots;
        let ids = (0..slots)
            .map(|_| {
                let id = sched.next_id();
                sched.submit(meta(id, priority, None), async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    EffectState::Done(EffectOutcome::Unit)
                })
            })
            .collect();
        wait_lane_full(sched, priority, free_after);
        ids
    }

    fn wait_lane_full(sched: &Scheduler, priority: Priority, free: usize) {
        let lane = sched.lanes.for_priority(priority);
        crate::TOKIO.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), async {
                while lane.available_permits() > free {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("blockers never took their slots");
        });
    }

    fn completion_of(
        rx: &async_channel::Receiver<Completion>,
        id: EffectId,
        limit: Duration,
    ) -> Option<EffectState> {
        crate::TOKIO.block_on(async {
            tokio::time::timeout(limit, async {
                loop {
                    let c = rx.recv().await.ok()?;
                    if c.id == id {
                        return Some(c.state);
                    }
                }
            })
            .await
            .ok()
            .flatten()
        })
    }

    #[test]
    fn cancel_while_queued_abandons_promptly() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let blockers = saturate(&sched, Priority::Bulk, BULK_SLOTS);
        let queued = sched.next_id();
        sched.submit(meta(queued, Priority::Bulk, None), async {
            EffectState::Done(EffectOutcome::Unit)
        });
        crate::TOKIO.block_on(async { tokio::time::sleep(Duration::from_millis(30)).await });
        sched.cancel(queued);
        let got = completion_of(&rx, queued, Duration::from_secs(2));
        for id in blockers {
            sched.cancel(id);
        }
        assert!(
            matches!(got, Some(EffectState::Abandoned)),
            "queued cancel: {got:?}"
        );
    }

    #[test]
    fn stale_drop_wakes_a_queued_effect() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let queued = sched.next_id();
        let blockers = saturate(&sched, Priority::Bulk, BULK_SLOTS);
        sched.submit(meta(queued, Priority::Bulk, None), async {
            EffectState::Done(EffectOutcome::Unit)
        });
        crate::TOKIO.block_on(async { tokio::time::sleep(Duration::from_millis(30)).await });
        sched.cancel_stale(blockers[0]);
        let got = completion_of(&rx, queued, Duration::from_secs(2));
        for id in blockers {
            sched.cancel(id);
        }
        assert!(
            matches!(got, Some(EffectState::Abandoned)),
            "stale queued: {got:?}"
        );
    }

    #[test]
    fn deadline_does_not_count_queue_time() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let blocker = sched.next_id();
        let release = Arc::new(Notify::new());
        let mut blockers = saturate(&sched, Priority::Bulk, BULK_SLOTS - 1);
        {
            let release = release.clone();
            sched.submit(meta(blocker, Priority::Bulk, None), async move {
                release.notified().await;
                EffectState::Done(EffectOutcome::Unit)
            });
        }
        wait_lane_full(&sched, Priority::Bulk, 0);
        let queued = sched.next_id();
        sched.submit(
            meta(queued, Priority::Bulk, Some(Duration::from_millis(100))),
            async { EffectState::Done(EffectOutcome::Unit) },
        );
        crate::TOKIO.block_on(async { tokio::time::sleep(Duration::from_millis(300)).await });
        release.notify_one();
        let got = completion_of(&rx, queued, Duration::from_secs(2));
        blockers.push(blocker);
        for id in blockers {
            sched.cancel(id);
        }
        assert!(
            matches!(got, Some(EffectState::Done(_))),
            "queue time counted: {got:?}"
        );
    }

    #[test]
    fn a_panicking_effect_reports_failed() {
        let sched = Scheduler::new();
        let rx = sched.completions();
        let id = sched.next_id();
        sched.submit(meta(id, Priority::Background, None), async {
            panic!("test effect panics on purpose");
        });
        let got = completion_of(&rx, id, Duration::from_secs(2));
        assert!(
            matches!(got, Some(EffectState::Failed(_))),
            "panicked effect: {got:?}"
        );
        assert!(
            sched.cancel.waiters.lock().unwrap().get(&id).is_none(),
            "cancel signal leaked"
        );
    }
}
