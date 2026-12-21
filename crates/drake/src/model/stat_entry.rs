use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use super::FileEntry;
use gio::prelude::*;
use glib::subclass::types::ObjectSubclassIsExt;

const BATCH_DEBOUNCE: Duration = crate::tuning::listing::STAT_BATCH_DEBOUNCE;

const MAX_BATCH: usize = crate::tuning::listing::STAT_BATCH_MAX;

const FOLD_QUEUE_CAPACITY: usize = 4;
static FOLD_SLOTS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(FOLD_QUEUE_CAPACITY)));

struct WindowQueue<T> {
    pending: HashMap<PathBuf, T>,
    // FIFO keys avoid scanning the whole hash table for each bounded flush.
    order: VecDeque<PathBuf>,
    access: bool,
}

/// One window's batch of queued paths and whether it asks for access text.
type Batch<T> = (u32, Vec<(PathBuf, T)>, bool);

struct StatQueues<T> {
    windows: HashMap<u32, WindowQueue<T>>,
    rotation: VecDeque<u32>,
}

impl<T> Default for StatQueues<T> {
    fn default() -> Self {
        Self {
            windows: HashMap::new(),
            rotation: VecDeque::new(),
        }
    }
}

impl<T> StatQueues<T> {
    fn enqueue(&mut self, window: u32, path: PathBuf, entry: T, access: bool) -> bool {
        let queue = self.windows.entry(window).or_insert_with(|| WindowQueue {
            pending: HashMap::new(),
            order: VecDeque::new(),
            access: false,
        });
        queue.access |= access;
        if queue.pending.insert(path.clone(), entry).is_some() {
            return false;
        }
        queue.order.push_back(path);
        if !self.rotation.contains(&window) {
            self.rotation.push_back(window);
        }
        true
    }

    fn take_batch(&mut self, max: usize) -> Option<Batch<T>> {
        while let Some(window) = self.rotation.pop_front() {
            let Some(queue) = self.windows.get_mut(&window) else {
                continue;
            };
            let count = queue.order.len().min(max);
            let WindowQueue {
                pending,
                order,
                access,
            } = queue;
            let batch: Vec<_> = order
                .drain(..count)
                .filter_map(|path| pending.remove(&path).map(|entry| (path, entry)))
                .collect();
            let access = *access;
            if order.is_empty() {
                self.windows.remove(&window);
            } else {
                self.rotation.push_back(window);
            }
            if !batch.is_empty() {
                return Some((window, batch, access));
            }
        }
        None
    }

    fn forget(&mut self, window: u32) {
        self.windows.remove(&window);
        self.rotation.retain(|w| *w != window);
    }

    fn is_empty(&self) -> bool {
        self.rotation.is_empty()
    }
}

type Key = (u32, PathBuf);

pub(crate) type LandedHook = Rc<dyn Fn(&[FileEntry])>;

thread_local! {
    static QUEUES: RefCell<StatQueues<FileEntry>> = RefCell::new(StatQueues::default());
    static ACCESS_RETRIES: RefCell<HashMap<Key, FileEntry>> = RefCell::new(HashMap::new());
    static IN_FLIGHT: RefCell<HashMap<Key, FileEntry>> = RefCell::new(HashMap::new());
    static BATCHES: RefCell<HashMap<u32, Vec<crate::core::effect::EffectId>>> = RefCell::new(HashMap::new());
    static FLUSH_TIMER: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    static SCANS: RefCell<HashMap<u32, u64>> = RefCell::new(HashMap::new());
    static LANDED_HOOKS: RefCell<HashMap<u32, LandedHook>> = RefCell::new(HashMap::new());
    static FOLD_QUEUE: RefCell<VecDeque<FoldBatch>> = const { RefCell::new(VecDeque::new()) };
    static FOLD_TIMER: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
}

struct FoldBatch {
    results: Vec<super::stat_helper::Stat>,
    cleanup_paths: Vec<PathBuf>,
    window_id: u32,
    effect: crate::core::effect::EffectId,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

fn enqueue_fold(batch: FoldBatch) {
    FOLD_QUEUE.with(|queue| queue.borrow_mut().push_back(batch));
    arm_fold_timer();
}

fn arm_fold_timer() {
    FOLD_TIMER.with(|timer| {
        if timer.borrow().is_none() {
            let id = glib::timeout_add_local_once(Duration::from_millis(1), fold_next_batch);
            *timer.borrow_mut() = Some(id);
        }
    });
}

fn fold_next_batch() {
    FOLD_TIMER.with(|timer| {
        timer.borrow_mut().take();
    });
    let batch = FOLD_QUEUE.with(|queue| queue.borrow_mut().pop_front());
    if let Some(batch) = batch {
        fold_batch(batch);
    }
    if FOLD_QUEUE.with(|queue| !queue.borrow().is_empty()) {
        arm_fold_timer();
    }
}

fn fold_batch(batch: FoldBatch) {
    let FoldBatch {
        results,
        cleanup_paths,
        window_id,
        effect,
        _permit,
    } = batch;
    tracing::debug!(
        requested = cleanup_paths.len(),
        filled = results.len(),
        window_id,
        "stat_entry: batch returned"
    );
    BATCHES.with(|b| {
        let mut b = b.borrow_mut();
        if let Some(ids) = b.get_mut(&window_id) {
            ids.retain(|id| *id != effect);
            if ids.is_empty() {
                b.remove(&window_id);
            }
        }
    });
    let mut span = crate::perf::span("stat-fold");
    span.count(results.len());
    let mut filled: Vec<FileEntry> = Vec::with_capacity(results.len());
    for stat in &results {
        let key = (window_id, stat.path.clone());
        if let Some(entry) = IN_FLIGHT.with(|f| f.borrow().get(&key).cloned()) {
            let info_stale = (entry.size() != stat.size || entry.mtime() != stat.mtime)
                && !entry.info().is_empty();
            entry.set_meta(stat.size, stat.mtime);
            if info_stale {
                super::file_info::release(&stat.path, window_id);
                entry.set_info(String::new());
                if entry.info_bound() {
                    super::file_info::request(&entry, window_id);
                }
            }
            if let Some(access) = &stat.access {
                entry.set_access_text(access.as_str());
            }
            filled.push(entry);
        }
    }
    IN_FLIGHT.with(|f| {
        let mut f = f.borrow_mut();
        for path in &cleanup_paths {
            f.remove(&(window_id, path.clone()));
        }
    });
    let retries: Vec<_> = ACCESS_RETRIES.with(|r| {
        let mut r = r.borrow_mut();
        cleanup_paths
            .iter()
            .filter_map(|path| {
                r.remove(&(window_id, path.clone()))
                    .map(|entry| (path, entry))
            })
            .collect()
    });
    for (path, entry) in retries {
        if results.iter().any(|s| &s.path == path) {
            request_inner(&entry, window_id, true);
        }
    }
    if !results.is_empty() {
        // Clone before invoking: the hook can call back into `request_all`.
        if let Some(hook) = LANDED_HOOKS.with(|h| h.borrow().get(&window_id).cloned()) {
            hook(&filled);
        }
    }
}

pub fn forget_window(window_id: u32) {
    QUEUES.with(|q| q.borrow_mut().forget(window_id));
    SCANS.with(|s| s.borrow_mut().remove(&window_id));
    LANDED_HOOKS.with(|h| h.borrow_mut().remove(&window_id));
    ACCESS_RETRIES.with(|r| r.borrow_mut().retain(|(w, _), _| *w != window_id));
    let batches = BATCHES
        .with(|b| b.borrow_mut().remove(&window_id))
        .unwrap_or_default();
    for id in batches {
        crate::SCHEDULER.cancel(id);
    }
}

pub fn request_all(model: &super::DirModel, window_id: u32, access: bool, on_landed: LandedHook) {
    LANDED_HOOKS.with(|h| h.borrow_mut().insert(window_id, on_landed));
    let scan = SCANS.with(|s| {
        let mut s = s.borrow_mut();
        let next = s.get(&window_id).copied().unwrap_or(0).wrapping_add(1);
        s.insert(window_id, next);
        next
    });
    let generation = model.generation();
    // Snapshot the rows at scan start because a refresh can remove model slots while the scan yields.
    let entries = model.imp().items.borrow().clone();
    let model = model.downgrade();
    glib::spawn_future_local(async move {
        let mut i = 0;
        loop {
            let Some(model) = model.upgrade() else { return };
            if model.generation() != generation
                || SCANS.with(|s| s.borrow().get(&window_id).copied()) != Some(scan)
            {
                return;
            }
            let started = std::time::Instant::now();
            while i < entries.len() {
                request_inner(&entries[i], window_id, access);
                i += 1;
                if started.elapsed() >= Duration::from_millis(2) {
                    break;
                }
            }
            if i >= entries.len() {
                return;
            }
            drop(model);
            glib::timeout_future(Duration::from_millis(1)).await;
        }
    });
}

pub fn request(entry: &FileEntry, window_id: u32) {
    request_inner(entry, window_id, access_wanted());
}

fn request_inner(entry: &FileEntry, window_id: u32, access: bool) {
    if entry.meta_loaded() && (!access || !entry.access_text().is_empty()) {
        return;
    }
    let key = (window_id, entry.path());

    // Repoint in-flight work after reload so results update the live row.
    if IN_FLIGHT.with(|f| f.borrow().contains_key(&key)) {
        if access && entry.access_text().is_empty() {
            ACCESS_RETRIES.with(|r| r.borrow_mut().insert(key.clone(), entry.clone()));
        }
        IN_FLIGHT.with(|f| {
            f.borrow_mut().insert(key, entry.clone());
        });
        return;
    }
    let (window, path) = key;
    let newly_queued = QUEUES.with(|q| q.borrow_mut().enqueue(window, path, entry.clone(), access));
    if !newly_queued {
        return;
    }

    FLUSH_TIMER.with(|t| {
        if t.borrow().is_none() {
            let id = glib::timeout_add_local_once(BATCH_DEBOUNCE, flush_batch);
            *t.borrow_mut() = Some(id);
        }
    });
}

// Submit one batch per turn to keep whole-folder sorts from monopolizing GTK.
fn flush_batch() {
    let _span = crate::perf::span("stat-submit");
    FLUSH_TIMER.with(|t| {
        *t.borrow_mut() = None;
    });

    let next = QUEUES.with(|q| q.borrow_mut().take_batch(MAX_BATCH));
    if let Some((window_id, batch, access)) = next {
        submit_batch(&batch, window_id, access);
    }
    if !QUEUES.with(|q| q.borrow().is_empty()) {
        FLUSH_TIMER.with(|timer| {
            *timer.borrow_mut() = Some(glib::timeout_add_local_once(
                Duration::from_millis(1),
                flush_batch,
            ));
        });
    }
}

fn submit_batch(batch: &[(PathBuf, FileEntry)], window_id: u32, access: bool) {
    tracing::debug!(
        batch = batch.len(),
        window_id,
        "stat_entry: flushing batch to --stat-batch helper"
    );

    IN_FLIGHT.with(|f| {
        let mut f = f.borrow_mut();
        for (path, entry) in batch {
            f.insert((window_id, path.clone()), entry.clone());
        }
    });

    let paths: Vec<PathBuf> = batch.iter().map(|(p, _)| p.clone()).collect();
    let cleanup_paths = paths.clone();
    let (tx, rx) = async_channel::bounded::<(
        Vec<super::stat_helper::Stat>,
        tokio::sync::OwnedSemaphorePermit,
    )>(1);

    use crate::core::effect::{EffectClass, EffectMeta, EffectOutcome, EffectState, Priority};
    let id = crate::SCHEDULER.next_id();
    crate::window::arm_effect_row(window_id, id, crate::core::effect::EffectKind::Listing);
    BATCHES.with(|b| b.borrow_mut().entry(window_id).or_default().push(id));
    let meta = EffectMeta {
        id,
        class: EffectClass::Read,
        priority: Priority::Visible,
        deadline: None, // The helper enforces its own deadline and kill.
        label: crate::strings::msg_statting_files(batch.len()),
        window: Some(window_id),
    };
    let access =
        access || access_wanted() || batch.iter().any(|(_, e)| !e.access_text().is_empty());
    crate::SCHEDULER.submit(meta, async move {
        let results = super::stat_helper::stat_paths_for_entries(&paths, access).await;
        let permit = match FOLD_SLOTS.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(error) => return EffectState::Failed(std::io::Error::other(error.to_string())),
        };
        let _ = tx.send((results, permit)).await;
        EffectState::Done(EffectOutcome::Unit)
    });

    glib::spawn_future_local(async move {
        let (results, permit) = match rx.recv().await {
            Ok((results, permit)) => (results, Some(permit)),
            Err(_) => (Vec::new(), None),
        };
        enqueue_fold(FoldBatch {
            results,
            cleanup_paths,
            window_id,
            effect: id,
            _permit: permit,
        });
    });
}

fn access_wanted() -> bool {
    crate::config::get()
        .columns
        .order
        .as_ref()
        .is_some_and(|cols| cols.iter().any(|c| c == "acl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(i: usize) -> PathBuf {
        PathBuf::from(format!("/fixture/{i}"))
    }

    #[test]
    fn a_batch_is_bounded_and_uses_the_latest_binding() {
        let mut q = StatQueues::default();
        for i in 0..MAX_BATCH + 3 {
            assert!(q.enqueue(1, path(i), i, false));
        }
        assert!(!q.enqueue(1, path(MAX_BATCH + 1), usize::MAX, false));
        let (window, first, _) = q.take_batch(MAX_BATCH).expect("first batch");
        assert_eq!((window, first.len()), (1, MAX_BATCH));
        let (_, second, _) = q.take_batch(MAX_BATCH).expect("second batch");
        assert_eq!(second.len(), 3);
        assert_eq!(
            second
                .iter()
                .find(|(p, _)| p == &path(MAX_BATCH + 1))
                .map(|(_, e)| *e),
            Some(usize::MAX)
        );
        assert!(q.take_batch(MAX_BATCH).is_none());
        assert!(q.is_empty());
    }

    #[test]
    fn the_same_path_is_queued_once_per_window() {
        let mut q = StatQueues::default();
        assert!(q.enqueue(1, path(0), "a", false));
        assert!(q.enqueue(2, path(0), "b", false));
        let mut got = Vec::new();
        while let Some((window, batch, _)) = q.take_batch(MAX_BATCH) {
            got.push((window, batch));
        }
        assert_eq!(
            got,
            vec![(1, vec![(path(0), "a")]), (2, vec![(path(0), "b")])]
        );
    }

    #[test]
    fn every_batch_has_one_owner_and_windows_take_turns() {
        let mut q = StatQueues::default();
        for i in 0..5 {
            q.enqueue(1, path(i), (1, i), false);
        }
        for i in 0..2 {
            q.enqueue(2, path(100 + i), (2, i), false);
        }
        let mut owners = Vec::new();
        while let Some((window, batch, _)) = q.take_batch(2) {
            assert!(
                batch.iter().all(|(_, (w, _))| *w == window),
                "mixed batch for {window}"
            );
            owners.push(window);
        }
        assert_eq!(owners, vec![1, 2, 1, 1]);
    }

    #[test]
    fn a_rebind_does_not_change_another_windows_batch() {
        let mut q = StatQueues::default();
        q.enqueue(1, path(0), "a", false);
        q.enqueue(2, path(0), "b", false);
        q.enqueue(1, path(0), "a2", false);
        let (window, batch, _) = q.take_batch(MAX_BATCH).expect("batch");
        assert_eq!((window, batch), (1, vec![(path(0), "a2")]));
    }

    #[test]
    fn access_is_per_window_and_resets_with_the_queue() {
        let mut q = StatQueues::default();
        q.enqueue(1, path(0), (), true);
        q.enqueue(2, path(1), (), false);
        assert_eq!(
            q.take_batch(MAX_BATCH).map(|(w, _, a)| (w, a)),
            Some((1, true))
        );
        assert_eq!(
            q.take_batch(MAX_BATCH).map(|(w, _, a)| (w, a)),
            Some((2, false))
        );
        q.enqueue(1, path(2), (), false);
        assert_eq!(
            q.take_batch(MAX_BATCH).map(|(w, _, a)| (w, a)),
            Some((1, false))
        );
    }

    #[test]
    fn forgetting_a_window_drops_only_its_queue() {
        let mut q = StatQueues::default();
        q.enqueue(1, path(0), 1, false);
        q.enqueue(2, path(0), 2, false);
        q.forget(1);
        assert_eq!(
            q.take_batch(MAX_BATCH).map(|(w, b, _)| (w, b)),
            Some((2, vec![(path(0), 2)]))
        );
        assert!(q.take_batch(MAX_BATCH).is_none());
    }
}
