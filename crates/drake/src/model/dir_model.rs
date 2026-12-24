use gdk4::prelude::*;
use gio::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use super::file_entry::FileEntry;
use crate::core::effect::DType;

mod imp {
    use super::{Cell, FileEntry, FlatEnd, LazyLock, PathBuf, RefCell};
    use gdk4::prelude::*;
    use gio::subclass::prelude::*;
    use glib::subclass::Signal;

    #[derive(Default)]
    pub struct DirModel {
        pub items: RefCell<Vec<FileEntry>>,
        pub current_path: RefCell<PathBuf>,
        pub generation: Cell<u64>,
        pub loaded: Cell<bool>,
        pub refresh_generation: Cell<u64>,
        pub delta_generation: Cell<u64>,
        pub listing: Cell<Option<crate::core::effect::EffectId>>,
        pub window_id: Cell<u32>,
        /// The list this model fills, for its rows' metadata requests.
        pub list: Cell<u64>,
        pub flat: Cell<bool>,
        pub flat_dirs: Cell<u32>,
        pub hits: Cell<bool>,
        pub walk: Cell<Option<crate::core::effect::EffectId>>,
        pub walk_end: RefCell<Option<FlatEnd>>,
        pub dots: Cell<u32>,
        pub pending_creates: RefCell<Vec<PathBuf>>,
        pub create_flush: RefCell<Option<glib::SourceId>>,
        pub creates_in_flight: RefCell<std::collections::HashSet<PathBuf>>,
        pub recent: RefCell<Vec<FileEntry>>,
        pub load_touched: RefCell<std::collections::HashSet<PathBuf>>,
        pub link_queue: RefCell<std::collections::VecDeque<FileEntry>>,
        pub link_busy: Cell<bool>,
        /// The last rename onto a listed name, `(from, onto)`, while it may
        /// still be the first half of an exchange.
        pub renamed_onto: RefCell<Option<(PathBuf, PathBuf)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DirModel {
        const NAME: &'static str = "DrakeDirModel";
        type Type = super::DirModel;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for DirModel {
        fn signals() -> &'static [Signal] {
            static SIGNALS: LazyLock<Vec<Signal>> = LazyLock::new(|| {
                vec![
                    Signal::builder("load-started").build(),
                    Signal::builder("load-done").build(),
                    Signal::builder("link-tier-changed").build(),
                    Signal::builder("refreshed").build(),
                    Signal::builder("refresh-applying").build(),
                    Signal::builder("listing-applying").build(),
                    Signal::builder("listing-cleared").build(),
                    Signal::builder("refresh-failed")
                        .param_types([String::static_type()])
                        .build(),
                    Signal::builder("load-failed")
                        .param_types([String::static_type()])
                        .build(),
                    Signal::builder("flat-batch").build(),
                    Signal::builder("delta-applied").build(),
                    Signal::builder("delta-failed").build(),
                ]
            });
            &SIGNALS
        }
    }

    impl ListModelImpl for DirModel {
        fn item_type(&self) -> glib::Type {
            FileEntry::static_type()
        }
        fn n_items(&self) -> u32 {
            crate::model::row_u32(self.items.borrow().len())
        }
        fn item(&self, position: u32) -> Option<glib::Object> {
            self.items
                .borrow()
                .get(position as usize)
                .map(|e| e.clone().upcast())
        }
    }
}

glib::wrapper! {
    pub struct DirModel(ObjectSubclass<imp::DirModel>)
        @implements gio::ListModel;
}

impl Default for DirModel {
    fn default() -> Self {
        glib::Object::new()
    }
}

pub fn max_flat_files() -> usize {
    crate::config::get().flat.max_entries
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlatEnd {
    Complete,
    Partial(crate::model::walk_helper::Unreadable),
    Capped(crate::model::walk_helper::CapCause),
    Failed(String),
    Cancelled,
}

impl FlatEnd {
    fn arbitrate(
        outcome: Option<crate::model::walk_helper::WalkEnd>,
        cancelled: bool,
    ) -> Option<FlatEnd> {
        use crate::model::walk_helper::WalkEnd;
        Some(match outcome {
            Some(WalkEnd::Complete) => FlatEnd::Complete,
            Some(WalkEnd::Partial(u)) => FlatEnd::Partial(u),
            Some(WalkEnd::Capped(cause)) => FlatEnd::Capped(cause),
            Some(WalkEnd::Failed(why)) => FlatEnd::Failed(why),
            None if cancelled => FlatEnd::Cancelled,
            None => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Appended {
    Done,
    Stale,
    Stopped,
    CountFailed,
}

struct RefreshDiff {
    keep: Vec<bool>,
    added: Vec<(OsString, DType)>,
}

/// How many walk rows one main-loop turn publishes: `size` adapts to the
/// turn's time and never exceeds `most()`, which is asked before each turn.
pub(crate) struct Batching<'a> {
    pub size: &'a mut usize,
    pub most: &'a dyn Fn() -> usize,
}

impl DirModel {
    fn begin_load(&self, path: &Path, flat: bool) -> u64 {
        let imp = self.imp();
        self.cancel_running();
        imp.loaded.set(false);
        imp.load_touched.borrow_mut().clear();
        imp.renamed_onto.replace(None);
        *imp.current_path.borrow_mut() = path.to_path_buf();
        imp.flat.set(flat);
        imp.hits.set(false);
        imp.flat_dirs.set(0);
        imp.walk_end.replace(None);
        let generation = imp.generation.get().wrapping_add(1);
        imp.generation.set(generation);
        self.emit_by_name::<()>("load-started", &[]);
        generation
    }

    fn cancel_running(&self) {
        let imp = self.imp();
        if let Some(id) = imp.listing.take() {
            crate::SCHEDULER.cancel(id);
        }
        imp.refresh_generation
            .set(imp.refresh_generation.get().wrapping_add(1));
        if let Some(walk) = imp.walk.take() {
            crate::SCHEDULER.cancel(walk);
        }
        crate::model::file_info::cancel_list(self.owner());
        imp.pending_creates.borrow_mut().clear();
        imp.creates_in_flight.borrow_mut().clear();
        if let Some(id) = imp.create_flush.borrow_mut().take() {
            id.remove();
        }
    }

    pub fn retire(&self) {
        let imp = self.imp();
        self.cancel_running();
        imp.generation.set(imp.generation.get().wrapping_add(1));
        imp.delta_generation
            .set(imp.delta_generation.get().wrapping_add(1));
    }

    pub fn flat_dirs(&self) -> u32 {
        self.imp().flat_dirs.get()
    }

    pub fn is_flat(&self) -> bool {
        self.imp().flat.get()
    }

    pub fn flat_end(&self) -> Option<FlatEnd> {
        self.imp().walk_end.borrow().clone()
    }

    pub fn load_flat(&self, root: &Path, hidden: bool) {
        use crate::core::effect::{EffectKind, EffectOutcome, EffectState, Priority};
        use crate::model::walk_helper::{walk_via_helper, WalkEnd, WalkEntry};

        let generation = self.begin_load(root, true);
        let old_count = crate::model::row_u32(self.imp().items.borrow().len());
        self.imp().items.borrow_mut().clear();
        self.imp().dots.set(0);
        self.items_changed(0, old_count, 0);

        // Backpressure to the helper prevents queuing a whole tree.
        let (tx, rx) = async_channel::bounded::<Vec<WalkEntry>>(2);
        let (applied_tx, applied_rx) = async_channel::bounded::<()>(1);
        let (end_tx, end_rx) = async_channel::bounded::<WalkEnd>(1);
        let started = std::time::Instant::now();
        tracing::info!(dir = %root.display(), hidden, "walk: start");
        let walk_root = root.to_path_buf();
        let id = crate::window::submit_window_effect(
            self.imp().window_id.get(),
            Priority::Bulk,
            EffectKind::Walking,
            None,
            crate::strings::msg_walking(root),
            async move {
                let end = walk_via_helper(&walk_root, hidden, max_flat_files(), tx).await;
                let _ = end_tx.send(end).await;
                // Keep the job cancellable until GTK has consumed its output.
                let _ = applied_rx.recv().await;
                EffectState::Done(EffectOutcome::Unit)
            },
        );
        self.imp().walk.set(Some(id));

        let model = self.clone();
        let root = root.to_path_buf();
        glib::spawn_future_local(async move {
            let current = |m: &DirModel| m.imp().generation.get() == generation;
            let mut ui_batch = 64usize;
            let mut stopped_early = false;
            let mut count_failed = false;
            while let Ok(batch) = rx.recv().await {
                let stop = || crate::SCHEDULER.is_cancelled(id);
                let flat_batch = |m: &DirModel| m.emit_by_name::<()>("flat-batch", &[]);
                match model
                    .append_records(
                        generation,
                        &root,
                        batch,
                        Batching {
                            size: &mut ui_batch,
                            most: &|| crate::tuning::listing::WALK_UI_ROWS,
                        },
                        &stop,
                        &flat_batch,
                    )
                    .await
                {
                    Appended::Done => {}
                    Appended::Stale => return,
                    Appended::Stopped => {
                        stopped_early = true;
                        break;
                    }
                    Appended::CountFailed => {
                        count_failed = true;
                        break;
                    }
                }
            }
            rx.close();
            if !current(&model) {
                return;
            }
            let outcome = if count_failed {
                Some(WalkEnd::Failed("too many folders to count".into()))
            } else if stopped_early {
                None
            } else {
                match end_rx.try_recv() {
                    Ok(end) => Some(end),
                    Err(_) if crate::SCHEDULER.is_cancelled(id) => None,
                    Err(_) => end_rx.recv().await.ok(),
                }
            };
            // Separate sorting and focus restoration from the last batch notifications.
            glib::timeout_future_with_priority(
                glib::Priority::LOW,
                std::time::Duration::from_millis(1),
            )
            .await;
            if !current(&model) {
                return;
            }
            let end = FlatEnd::arbitrate(outcome, crate::SCHEDULER.is_cancelled(id))
                .unwrap_or_else(|| FlatEnd::Failed("the walk ended without an outcome".into()));
            let _ = applied_tx.try_send(());
            model.imp().walk.set(None);
            model.imp().walk_end.replace(Some(end.clone()));
            tracing::info!(
                total = model.imp().items.borrow().len(),
                end = ?end,
                ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "walk: done"
            );
            let t = std::time::Instant::now();
            model.emit_by_name::<()>("load-done", &[]);
            tracing::debug!(
                ms = u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX),
                "walk: load-done handlers"
            );
        });
    }

    pub fn begin_hits(&self, root: &Path) -> (u64, Option<Vec<FileEntry>>) {
        let listing = self.imp().loaded.get()
            && !self.imp().flat.get()
            && !self.imp().hits.get()
            && self.current_path() == root;
        let generation = self.begin_load(root, false);
        self.imp().hits.set(true);
        let rows = std::mem::take(&mut *self.imp().items.borrow_mut());
        self.imp().dots.set(0);
        self.items_changed(0, crate::model::row_u32(rows.len()), 0);
        (generation, listing.then_some(rows))
    }

    pub fn is_hits(&self) -> bool {
        self.imp().hits.get()
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.imp().generation.get() == generation
    }

    pub(crate) async fn append_records(
        &self,
        generation: u64,
        root: &Path,
        records: Vec<crate::model::walk_helper::WalkEntry>,
        batching: Batching<'_>,
        stop: &dyn Fn() -> bool,
        on_batch: &dyn Fn(&DirModel),
    ) -> Appended {
        let Batching {
            size: ui_batch,
            most,
        } = batching;
        let mut pending = records.into_iter().peekable();
        while pending.peek().is_some() {
            // A ready receive does not yield to GTK; explicitly yield before each update.
            glib::timeout_future_with_priority(
                glib::Priority::LOW,
                std::time::Duration::from_millis(16),
            )
            .await;
            if !self.is_current(generation) {
                return Appended::Stale;
            }
            if stop() {
                return Appended::Stopped;
            }
            let t = std::time::Instant::now();
            *ui_batch = (*ui_batch).clamp(1, most().max(1));
            let mut entries: Vec<FileEntry> = Vec::with_capacity(*ui_batch);
            for w in pending.by_ref().take(*ui_batch) {
                if w.dtype == DType::Dir {
                    let Some(n) = self.imp().flat_dirs.get().checked_add(1) else {
                        return Appended::CountFailed;
                    };
                    self.imp().flat_dirs.set(n);
                }
                let entry = FileEntry::new(&root.join(&w.rel), w.dtype);
                entry.set_meta(w.size, w.mtime);
                if let Some(dir) = w.rel.parent() {
                    entry.set_flat_folder(dir.to_string_lossy().into_owned());
                }
                entries.push(entry);
            }
            let n = crate::model::row_u32(entries.len());
            let dots = count_dots(&entries);
            self.imp().dots.set(self.imp().dots.get() + dots);
            let pos = {
                let mut items = self.imp().items.borrow_mut();
                let pos = crate::model::row_u32(items.len());
                for (i, e) in entries.iter().enumerate() {
                    e.set_hit_rank(pos.saturating_add(crate::model::row_u32(i)));
                }
                items.extend(entries);
                pos
            };
            self.items_changed(pos, 0, n);
            let model_ms = u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX);
            on_batch(self);
            // Include downstream GTK handlers in the adaptive batch timing.
            tracing::debug!(
                n,
                total = pos + n,
                model_ms,
                ms = u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX),
                "rows: batch"
            );
            // GTK notifications cannot be preempted, so shrink batches after slow turns.
            if t.elapsed() > std::time::Duration::from_millis(8) {
                *ui_batch = (*ui_batch / 2).max(1);
            } else if t.elapsed() < std::time::Duration::from_millis(4) {
                *ui_batch = (*ui_batch * 2).min(most().max(1));
            }
        }
        self.resolve_links();
        Appended::Done
    }

    async fn publish_listing(
        &self,
        entries: Vec<FileEntry>,
        current: impl Fn(&DirModel) -> bool,
    ) -> Option<Vec<FileEntry>> {
        #[cfg(feature = "test-hooks")]
        crate::ops::wayland_test::listing().await;
        if !current(self) {
            return None;
        }
        self.emit_by_name::<()>("listing-applying", &[]);
        let mut fold_span = crate::perf::span("listing-fold");
        fold_span.count(entries.len());
        let old_count = crate::model::row_u32(self.imp().items.borrow().len());
        let new_count = entries.len();
        let retired = std::mem::take(&mut *self.imp().items.borrow_mut());
        let touched: Vec<_> = retired
            .iter()
            .filter(|entry| entry.with_path(|path| self.imp().load_touched.borrow().contains(path)))
            .cloned()
            .collect();
        let touched_count = crate::model::row_u32(touched.len());
        self.imp().dots.set(0);
        {
            let _span = crate::perf::span("listing-clear");
            self.items_changed(0, old_count, 0);
        }
        self.emit_by_name::<()>("listing-cleared", &[]);
        self.imp().dots.set(count_dots(&touched));
        self.imp().items.borrow_mut().extend(touched);
        if touched_count > 0 {
            self.items_changed(0, 0, touched_count);
        }
        drop(fold_span);
        // Separate viewport unbinding and first-row binding across main-loop turns.
        if old_count > 0 {
            glib::timeout_future_with_priority(
                glib::Priority::LOW,
                std::time::Duration::from_millis(1),
            )
            .await;
        }
        let mut remaining = entries.into_iter().peekable();
        let mut publish_rows = 32usize;
        loop {
            if !current(self) {
                return None;
            }
            let published_at = std::time::Instant::now();
            {
                let _span = crate::perf::span("listing-splice");
                let batch: Vec<_> = remaining
                    .by_ref()
                    .take(publish_rows)
                    .filter(|entry| {
                        entry.with_path(|path| !self.imp().load_touched.borrow().contains(path))
                    })
                    .collect();
                let count = crate::model::row_u32(batch.len());
                self.imp()
                    .dots
                    .set(self.imp().dots.get() + count_dots(&batch));
                let pos = crate::model::row_u32(self.imp().items.borrow().len());
                self.imp().items.borrow_mut().extend(batch);
                if count > 0 {
                    self.items_changed(pos, 0, count);
                }
            }
            if published_at.elapsed() > std::time::Duration::from_millis(4) {
                publish_rows = (publish_rows / 2).max(1);
            } else {
                publish_rows = (publish_rows * 2).min(256);
            }
            if remaining.peek().is_none() {
                break;
            }
            glib::timeout_future_with_priority(
                glib::Priority::LOW,
                std::time::Duration::from_millis(1),
            )
            .await;
        }
        tracing::debug!(old = old_count, new = new_count, "dir_model: load applied");
        Some(retired)
    }

    async fn finish_listing(&self, retired: Vec<FileEntry>, carried: Vec<FileEntry>) {
        self.imp().loaded.set(true);
        self.imp().load_touched.borrow_mut().clear();
        {
            let _s = crate::perf::span("listing-load-done");
            self.emit_by_name::<()>("load-done", &[]);
        }
        let mut retired = retired.into_iter().chain(carried).peekable();
        while retired.peek().is_some() {
            let started = std::time::Instant::now();
            for entry in retired.by_ref() {
                drop(entry);
                if started.elapsed() >= std::time::Duration::from_millis(2) {
                    break;
                }
            }
            if retired.peek().is_some() {
                glib::timeout_future_with_priority(
                    glib::Priority::LOW,
                    std::time::Duration::from_millis(1),
                )
                .await;
            }
        }
    }

    pub fn load_kept(&self, path: &Path, rows: Vec<FileEntry>) {
        let generation = self.begin_load(path, false);
        let refresh_generation = self.imp().refresh_generation.get();
        tracing::debug!(rows = rows.len(), path = %path.display(), "dir_model: kept listing back");
        let model = self.clone();
        glib::spawn_future_local(async move {
            let current = |model: &DirModel| {
                model.imp().generation.get() == generation
                    && model.imp().refresh_generation.get() == refresh_generation
            };
            let Some(retired) = model.publish_listing(rows, current).await else {
                return;
            };
            model.finish_listing(retired, Vec::new()).await;
        });
    }

    fn cancelled_listing(
        &self,
        id: crate::core::effect::EffectId,
        generation: u64,
        refresh: u64,
    ) -> bool {
        if !crate::SCHEDULER.is_cancelled(id) {
            return false;
        }
        if self.imp().generation.get() == generation
            && self.imp().refresh_generation.get() == refresh
        {
            self.imp().listing.set(None);
            let rows = std::mem::take(&mut *self.imp().items.borrow_mut());
            self.imp().dots.set(0);
            self.items_changed(0, crate::model::row_u32(rows.len()), 0);
            self.emit_by_name::<()>("load-done", &[]);
            self.emit_by_name::<()>("load-failed", &[&crate::strings::MSG_LISTING_STOPPED]);
            glib::spawn_future_local(async move {
                let mut rows = rows.into_iter().peekable();
                while rows.peek().is_some() {
                    for row in rows.by_ref().take(512) {
                        drop(row);
                    }
                    if rows.peek().is_some() {
                        glib::timeout_future_with_priority(
                            glib::Priority::LOW,
                            std::time::Duration::from_millis(1),
                        )
                        .await;
                    }
                }
            });
        }
        true
    }

    pub fn load(&self, path: &Path) {
        let generation = self.begin_load(path, false);
        let refresh_generation = self.imp().refresh_generation.get();

        let path_buf = path.to_path_buf();
        let (tx, rx) =
            async_channel::bounded::<Result<Vec<super::file_entry::PreparedEntry>, String>>(1);
        let (applied_tx, applied_rx) = async_channel::bounded::<()>(1);
        let sent_at: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>> =
            std::sync::Arc::default();
        let sent_at_tx = sent_at.clone();

        let window_id = self.imp().window_id.get();
        let id = crate::window::submit_window_effect(
            window_id,
            crate::core::effect::Priority::Visible,
            crate::core::effect::EffectKind::Listing,
            None,
            crate::strings::msg_loading_path(path),
            async move {
                let read_started = std::time::Instant::now();
                let result = crate::model::stat_helper::read_dir_via_helper(&path_buf)
                    .await
                    .map(|rows| {
                        crate::perf::record(
                            "listing-readdir",
                            read_started.elapsed(),
                            Some(rows.len()),
                        );
                        let sort_started = std::time::Instant::now();
                        let raw_types = crate::config::get().columns.raw_types;
                        let mut entries: Vec<_> = rows
                            .into_iter()
                            .map(|(name, kind)| {
                                super::file_entry::PreparedEntry::new(
                                    path_buf.join(name),
                                    kind,
                                    raw_types,
                                )
                            })
                            .collect();
                        let folders_first = crate::config::load_folders_first();
                        entries.sort_by(|a, b| {
                            let names = || a.sort_key.cmp(&b.sort_key);
                            if folders_first {
                                b.is_dir.cmp(&a.is_dir).then_with(names)
                            } else {
                                names()
                            }
                        });
                        crate::perf::record(
                            "listing-presort",
                            sort_started.elapsed(),
                            Some(entries.len()),
                        );
                        entries
                    });
                if crate::perf::enabled() {
                    *sent_at_tx
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(std::time::Instant::now());
                }
                let failure = result.as_ref().err().cloned();
                let _ = tx.send(result).await;
                let _ = applied_rx.recv().await;
                match failure {
                    Some(message) => {
                        crate::core::effect::EffectState::Failed(std::io::Error::other(message))
                    }
                    None => crate::core::effect::EffectState::Done(
                        crate::core::effect::EffectOutcome::Unit,
                    ),
                }
            },
        );
        self.imp().listing.set(Some(id));

        let model = self.clone();
        glib::spawn_future_local(async move {
            let result = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err(crate::strings::MSG_LISTING_STOPPED.to_owned()));
            match result {
                Ok(paths) => {
                    if let Some(sent) = *sent_at
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                    {
                        crate::perf::record("listing-handoff", sent.elapsed(), None);
                    }
                    if model.imp().generation.get() != generation
                        || model.imp().refresh_generation.get() != refresh_generation
                    {
                        return;
                    }
                    let previous = model.imp().items.borrow().clone();
                    let mut previous = previous.into_iter().peekable();
                    let mut known = std::collections::HashMap::new();
                    while previous.peek().is_some() {
                        if model.cancelled_listing(id, generation, refresh_generation) {
                            return;
                        }
                        if model.imp().generation.get() != generation
                            || model.imp().refresh_generation.get() != refresh_generation
                        {
                            return;
                        }
                        {
                            let _span = crate::perf::span("listing-carry-meta");
                            let started = std::time::Instant::now();
                            for entry in previous.by_ref() {
                                if entry.meta_loaded() {
                                    known.insert(entry.path(), entry);
                                }
                                if started.elapsed() >= std::time::Duration::from_millis(2) {
                                    break;
                                }
                            }
                        }
                        if previous.peek().is_some() {
                            glib::timeout_future_with_priority(
                                glib::Priority::LOW,
                                std::time::Duration::from_millis(1),
                            )
                            .await;
                        }
                    }
                    let mut entries = Vec::with_capacity(paths.len());
                    let mut pending = paths.into_iter().peekable();
                    while pending.peek().is_some() {
                        if model.cancelled_listing(id, generation, refresh_generation) {
                            return;
                        }
                        if model.imp().generation.get() != generation
                            || model.imp().refresh_generation.get() != refresh_generation
                        {
                            return;
                        }
                        {
                            let _span = crate::perf::span("listing-entries");
                            let started = std::time::Instant::now();
                            for prepared in pending.by_ref() {
                                let prior = known.get(&prepared.path);
                                let entry = FileEntry::from_prepared(prepared);
                                if let Some(prior) = prior {
                                    carry_entry_meta(&entry, prior);
                                }
                                entries.push(entry);
                                if started.elapsed() >= std::time::Duration::from_millis(2) {
                                    break;
                                }
                            }
                        }
                        if pending.peek().is_some() {
                            glib::timeout_future_with_priority(
                                glib::Priority::LOW,
                                std::time::Duration::from_millis(1),
                            )
                            .await;
                        }
                    }
                    let current = |model: &DirModel| {
                        !model.cancelled_listing(id, generation, refresh_generation)
                            && model.imp().generation.get() == generation
                            && model.imp().refresh_generation.get() == refresh_generation
                    };
                    let Some(retired) = model.publish_listing(entries, current).await else {
                        return;
                    };
                    model.imp().listing.set(None);
                    let _ = applied_tx.try_send(());
                    model
                        .finish_listing(retired, known.into_values().collect())
                        .await;
                }
                Err(msg) => {
                    if model.imp().generation.get() != generation
                        || model.imp().refresh_generation.get() != refresh_generation
                    {
                        return;
                    }
                    model.imp().listing.set(None);
                    tracing::warn!("{msg}");
                    let old_count = crate::model::row_u32(model.imp().items.borrow().len());
                    model.imp().items.borrow_mut().clear();
                    model.imp().dots.set(0);
                    model.items_changed(0, old_count, 0);
                    model.emit_by_name::<()>("load-done", &[]);
                    model.emit_by_name::<()>("load-failed", &[&msg]);
                }
            }
        });
    }

    pub fn current_path(&self) -> PathBuf {
        self.imp().current_path.borrow().clone()
    }

    pub fn is_loaded(&self) -> bool {
        self.imp().loaded.get()
    }

    pub fn refresh(&self, path: &Path) {
        if self.is_flat() || self.current_path() != path || !self.imp().loaded.get() {
            self.load(path);
            return;
        }
        let imp = self.imp();
        if let Some(id) = imp.listing.take() {
            crate::SCHEDULER.cancel(id);
        }
        let generation = imp.generation.get();
        let delta_generation = imp.delta_generation.get();
        let refresh = imp.refresh_generation.get().wrapping_add(1);
        imp.refresh_generation.set(refresh);
        let path_buf = path.to_path_buf();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let mut old_names = Vec::new();
            loop {
                let Some(model) = weak.upgrade() else { return };
                let imp = model.imp();
                if imp.generation.get() != generation || imp.refresh_generation.get() != refresh {
                    return;
                }
                if imp.delta_generation.get() != delta_generation {
                    model.refresh(&path_buf);
                    return;
                }
                let done = {
                    let _snapshot = crate::perf::span("refresh-snapshot");
                    let items = imp.items.borrow();
                    let end = (old_names.len() + 4096).min(items.len());
                    old_names.extend(items[old_names.len()..end].iter().map(|entry| {
                        (
                            entry.with_path(|p| p.file_name().map(std::ffi::OsStr::to_os_string)),
                            entry.is_dir(),
                        )
                    }));
                    end == items.len()
                };
                if done {
                    model.submit_refresh_listing(
                        path_buf,
                        generation,
                        delta_generation,
                        refresh,
                        old_names,
                    );
                    return;
                }
                drop(model);
                glib::timeout_future_with_priority(
                    glib::Priority::LOW,
                    std::time::Duration::from_millis(1),
                )
                .await;
            }
        });
    }

    fn submit_refresh_listing(
        &self,
        path_buf: PathBuf,
        generation: u64,
        delta_generation: u64,
        refresh: u64,
        old_names: Vec<(Option<OsString>, bool)>,
    ) {
        let imp = self.imp();
        if imp.generation.get() != generation || imp.refresh_generation.get() != refresh {
            return;
        }
        if imp.delta_generation.get() != delta_generation {
            self.refresh(&path_buf);
            return;
        }
        let refresh_path = path_buf.clone();
        let (tx, rx) = async_channel::bounded::<Result<RefreshDiff, String>>(1);
        let id = crate::window::submit_window_effect(
            imp.window_id.get(),
            crate::core::effect::Priority::Visible,
            crate::core::effect::EffectKind::Listing,
            None,
            crate::strings::msg_loading_path(&refresh_path),
            async move {
                let listed = crate::model::stat_helper::read_dir_via_helper(&path_buf)
                    .await
                    .map(|rows| {
                        let mut names: HashMap<OsString, DType> = rows.into_iter().collect();
                        let mut added = Vec::new();
                        let keep = old_names
                            .into_iter()
                            .map(|(name, was_dir)| {
                                let Some(name) = name else { return false };
                                match names.remove(&name) {
                                    Some(kind) if was_dir == matches!(kind, DType::Dir) => true,
                                    Some(kind) => {
                                        added.push((name, kind));
                                        false
                                    }
                                    None => false,
                                }
                            })
                            .collect();
                        added.extend(names);
                        RefreshDiff { keep, added }
                    });
                let _ = tx.send(listed).await;
                crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
            },
        );
        imp.listing.set(Some(id));
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(result) = rx.recv().await else { return };
            #[cfg(feature = "test-hooks")]
            crate::ops::wayland_test::listing().await;
            let Some(model) = weak.upgrade() else { return };
            let imp = model.imp();
            if imp.generation.get() != generation || imp.refresh_generation.get() != refresh {
                return;
            }
            imp.listing.set(None);
            if imp.delta_generation.get() != delta_generation {
                // Re-run from a fresh snapshot so refresh cannot undo a newer watch delta.
                model.refresh(&refresh_path);
                return;
            }
            match result {
                Ok(diff) => {
                    model.emit_by_name::<()>("refresh-applying", &[]);
                    model.apply_refresh_diff(&refresh_path, diff);
                }
                Err(msg) => {
                    tracing::warn!("refresh: {msg}");
                    model.emit_by_name::<()>("refresh-failed", &[&msg]);
                }
            }
        });
    }

    fn apply_refresh_diff(&self, path: &Path, diff: RefreshDiff) {
        let mut span = crate::perf::span("refresh-apply");
        span.count(diff.keep.len());
        self.imp().recent.borrow_mut().clear();
        let mut removed = 0usize;
        let mut first = usize::MAX;
        let mut last = 0usize;
        let old_len = self.imp().items.borrow().len();
        if old_len != diff.keep.len() {
            tracing::warn!(
                old_len,
                prepared = diff.keep.len(),
                "refresh: source changed while preparing diff"
            );
            self.refresh(path);
            return;
        }
        {
            let _diff = crate::perf::span("refresh-diff");
            let mut items = self.imp().items.borrow_mut();
            let mut index = 0usize;
            items.retain(|_| {
                let keep = diff.keep[index];
                if !keep {
                    removed += 1;
                    first = first.min(index);
                    last = index;
                }
                index += 1;
                keep
            });
        }
        if removed > 0 {
            let _notify = crate::perf::span("refresh-remove-notify");
            // One coarse notification gives the sort layer a consistent post-borrow source.
            let span = last - first + 1;
            self.items_changed(
                crate::model::row_u32(first),
                crate::model::row_u32(span),
                crate::model::row_u32(span - removed),
            );
        }
        let mut added: Vec<FileEntry> = diff
            .added
            .into_iter()
            .map(|(name, kind)| FileEntry::new(&path.join(name), kind))
            .collect();
        let new_count = added.len();
        if new_count > 0 {
            let start = crate::model::row_u32(self.imp().items.borrow().len());
            self.imp().recent.borrow_mut().clone_from(&added);
            self.imp().items.borrow_mut().append(&mut added);
            let _notify = crate::perf::span("refresh-add-notify");
            self.items_changed(start, 0, crate::model::row_u32(new_count));
        }
        {
            let _meta = crate::perf::span("refresh-invalidate-meta");
            self.imp().dots.set(count_dots(&self.imp().items.borrow()));
            for entry in self.imp().items.borrow().iter() {
                entry.invalidate_meta();
            }
        }
        tracing::debug!(
            old = old_len,
            removed,
            added = new_count,
            "dir_model: refresh reconciled"
        );
        self.emit_by_name::<()>("refreshed", &[]);
    }

    fn index_of(&self, path: &Path) -> Option<u32> {
        self.imp()
            .items
            .borrow()
            .iter()
            .position(|e| e.path_is(path))
            .map(crate::model::row_u32)
    }

    pub fn apply_created(&self, path: &Path) -> bool {
        let imp = self.imp();
        imp.renamed_onto.replace(None);
        if !imp.loaded.get() {
            imp.load_touched.borrow_mut().insert(path.to_path_buf());
        }
        if self.index_of(path).is_some() {
            return true;
        }
        imp.delta_generation
            .set(imp.delta_generation.get().wrapping_add(1));
        {
            let mut pending = imp.pending_creates.borrow_mut();
            if !pending.iter().any(|p| p == path) {
                pending.push(path.to_path_buf());
            }
        }
        if imp.create_flush.borrow().is_none() {
            let weak = self.downgrade();
            let id = glib::timeout_add_local_once(
                crate::tuning::listing::STAT_BATCH_DEBOUNCE,
                move || {
                    if let Some(model) = weak.upgrade() {
                        model.imp().create_flush.borrow_mut().take();
                        model.flush_creates();
                    }
                },
            );
            *imp.create_flush.borrow_mut() = Some(id);
        }
        true
    }

    fn flush_creates(&self) {
        let imp = self.imp();
        let paths: Vec<PathBuf> = std::mem::take(&mut *imp.pending_creates.borrow_mut());
        if paths.is_empty() {
            return;
        }
        imp.creates_in_flight
            .borrow_mut()
            .extend(paths.iter().cloned());
        let batch = paths.clone();
        let generation = imp.generation.get();
        let window_id = imp.window_id.get();
        let (tx, rx) = async_channel::bounded::<Vec<crate::model::stat_helper::Stat>>(1);
        use crate::core::effect::{EffectClass, EffectMeta, EffectOutcome, EffectState, Priority};
        let id = crate::SCHEDULER.next_id();
        crate::window::arm_effect_row(window_id, id, crate::core::effect::EffectKind::Listing);
        let meta = EffectMeta {
            id,
            class: EffectClass::Read,
            priority: Priority::Visible,
            deadline: None,
            label: crate::strings::msg_statting_files(paths.len()),
            window: Some(window_id),
        };
        crate::SCHEDULER.submit(meta, async move {
            let stats = crate::headless::stat_helper::stat_links(&paths).await;
            let _ = tx.send(stats).await;
            EffectState::Done(EffectOutcome::Unit)
        });
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let stats = rx.recv().await.unwrap_or_default();
            let Some(model) = weak.upgrade() else { return };
            let imp = model.imp();
            if imp.generation.get() != generation {
                return;
            }
            let mut entries = Vec::new();
            for stat in stats {
                if !imp.creates_in_flight.borrow_mut().remove(&stat.path)
                    || model.index_of(&stat.path).is_some()
                {
                    continue;
                }
                let kind = if stat.link.is_some() {
                    DType::Symlink
                } else if stat.is_dir {
                    DType::Dir
                } else {
                    DType::File
                };
                let entry = FileEntry::new(&stat.path, kind);
                entry.set_meta(stat.size, stat.mtime);
                if let Some(target) = &stat.link {
                    entry.mark_link_tried();
                    entry.set_link_target(target);
                }
                entries.push(entry);
            }
            let unstatted = {
                let mut in_flight = imp.creates_in_flight.borrow_mut();
                batch.iter().filter(|path| in_flight.remove(*path)).count()
            };
            if unstatted > 0 {
                tracing::debug!(
                    unstatted,
                    "dir_model: created paths without a stat, reloading instead"
                );
                model.emit_by_name::<()>("delta-failed", &[]);
            }
            if entries.is_empty() {
                return;
            }
            imp.delta_generation
                .set(imp.delta_generation.get().wrapping_add(1));
            imp.dots.set(imp.dots.get() + count_dots(&entries));
            let start = {
                let mut items = imp.items.borrow_mut();
                let start = crate::model::row_u32(items.len());
                items.extend(entries.iter().cloned());
                start
            };
            let n = crate::model::row_u32(entries.len());
            tracing::debug!(rows = n, "dir_model: incremental insert");
            *imp.recent.borrow_mut() = entries;
            model.items_changed(start, 0, n);
            model.emit_by_name::<()>("delta-applied", &[]);
        });
    }

    pub fn take_recent(&self) -> Vec<FileEntry> {
        std::mem::take(&mut *self.imp().recent.borrow_mut())
    }

    pub fn apply_deleted(&self, path: &Path) -> bool {
        let imp = self.imp();
        imp.renamed_onto.replace(None);
        if !imp.loaded.get() {
            imp.load_touched.borrow_mut().insert(path.to_path_buf());
        }
        imp.delta_generation
            .set(imp.delta_generation.get().wrapping_add(1));
        self.imp()
            .pending_creates
            .borrow_mut()
            .retain(|p| p != path);
        self.imp().creates_in_flight.borrow_mut().remove(path);
        let Some(pos) = self.index_of(path) else {
            return true;
        };
        let removed = self.imp().items.borrow_mut().remove(pos as usize);
        let dots = count_dots(std::slice::from_ref(&removed));
        self.imp()
            .dots
            .set(self.imp().dots.get().saturating_sub(dots));
        tracing::debug!(path = %path.display(), pos, "dir_model: incremental remove");
        self.items_changed(pos, 1, 0);
        true
    }

    pub(crate) fn resolve_links(&self) {
        let generation = self.generation();
        {
            let items = self.imp().items.borrow();
            let mut queue = self.imp().link_queue.borrow_mut();
            for e in items.iter() {
                if e.link_kind() == crate::model::file_entry::LinkKind::Unknown && !e.link_tried() {
                    e.mark_link_tried();
                    queue.push_back(e.clone());
                }
            }
        }
        if self.imp().link_busy.replace(true) {
            return;
        }
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            loop {
                let Some(model) = weak.upgrade() else { return };
                if model.generation() != generation {
                    model.imp().link_queue.borrow_mut().clear();
                    model.imp().link_busy.set(false);
                    model.resolve_links_if_any();
                    return;
                }
                let chunk: Vec<FileEntry> = {
                    let mut q = model.imp().link_queue.borrow_mut();
                    let n = q.len().min(LINK_CHUNK);
                    q.drain(..n).collect()
                };
                if chunk.is_empty() {
                    model.imp().link_busy.set(false);
                    return;
                }
                drop(model);
                let paths: Vec<PathBuf> = chunk.iter().map(FileEntry::path).collect();
                let (tx, rx) = tokio::sync::oneshot::channel();
                let id = crate::SCHEDULER.next_id();
                crate::SCHEDULER.submit(
                    crate::core::effect::EffectMeta {
                        id,
                        class: crate::core::effect::EffectClass::Read,
                        priority: crate::core::effect::Priority::Background,
                        deadline: None,
                        label: crate::strings::msg_resolving_links(paths.len()),
                        window: None,
                    },
                    async move {
                        let _ = tx.send(crate::headless::stat_helper::stat_links(&paths).await);
                        crate::core::effect::EffectState::Done(
                            crate::core::effect::EffectOutcome::Unit,
                        )
                    },
                );
                let stats = rx.await.unwrap_or_default();
                let Some(model) = weak.upgrade() else { return };
                if model.generation() != generation {
                    tracing::debug!(n = chunk.len(), "links: stale result dropped");
                    continue;
                }
                let by_path: std::collections::HashMap<&Path, &crate::headless::stat_helper::Stat> =
                    stats.iter().map(|s| (s.path.as_path(), s)).collect();
                let mut dirs = Vec::new();
                let mut resolved = 0usize;
                for e in &chunk {
                    let path = e.path();
                    if let Some(target) = by_path.get(path.as_path()).and_then(|s| s.link.as_ref())
                    {
                        e.set_link_target(target);
                        resolved += 1;
                        if matches!(target, crate::headless::stat_helper::LinkTarget::Dir) {
                            dirs.push(e.clone());
                        }
                    }
                }
                // Coalesce folder-link tier changes: per-row resorting shifts the sorted list repeatedly.
                if resolved > 0 {
                    model.emit_by_name::<()>("link-tier-changed", &[]);
                }
                tracing::debug!(
                    n = chunk.len(),
                    resolved,
                    dirs = dirs.len(),
                    "links: chunk resolved"
                );
            }
        });
    }

    fn resolve_links_if_any(&self) {
        let any = self.imp().items.borrow().iter().any(|e| {
            e.link_kind() == crate::model::file_entry::LinkKind::Unknown && !e.link_tried()
        });
        if any {
            self.resolve_links();
        }
    }

    pub(crate) fn take_run(&self, pos: u32, n: u32) -> Vec<FileEntry> {
        let taken: Vec<FileEntry> = {
            let mut items = self.imp().items.borrow_mut();
            let start = (pos as usize).min(items.len());
            let end = start.saturating_add(n as usize).min(items.len());
            items.drain(start..end).collect()
        };
        if taken.is_empty() {
            return taken;
        }
        let dots = count_dots(&taken);
        self.imp()
            .dots
            .set(self.imp().dots.get().saturating_sub(dots));
        self.items_changed(pos, crate::model::row_u32(taken.len()), 0);
        taken
    }

    pub(crate) fn put_run(&self, pos: u32, entries: Vec<FileEntry>) {
        if entries.is_empty() {
            return;
        }
        let n = crate::model::row_u32(entries.len());
        let dots = count_dots(&entries);
        let pos = {
            let mut items = self.imp().items.borrow_mut();
            let at = (pos as usize).min(items.len());
            items.splice(at..at, entries);
            crate::model::row_u32(at)
        };
        self.imp()
            .dots
            .set(self.imp().dots.get().saturating_add(dots));
        self.items_changed(pos, 0, n);
    }

    pub(crate) fn changed_run(&self, pos: u32, n: u32) {
        let len = crate::model::row_u32(self.imp().items.borrow().len());
        let n = n.min(len.saturating_sub(pos));
        if n > 0 {
            self.items_changed(pos, n, n);
        }
    }

    pub(crate) fn row_count(&self) -> usize {
        self.imp().items.borrow().len()
    }

    pub fn entries_changed(&self, entries: &[FileEntry]) {
        if entries.is_empty() {
            return;
        }
        let wanted: std::collections::HashSet<&FileEntry> = entries.iter().collect();
        let positions: Vec<u32> = self
            .imp()
            .items
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, e)| wanted.contains(e))
            .map(|(i, _)| crate::model::row_u32(i))
            .collect();
        let mut i = 0;
        while i < positions.len() {
            let start = positions[i];
            let mut len = 1;
            while i + (len as usize) < positions.len() && positions[i + len as usize] == start + len
            {
                len += 1;
            }
            self.items_changed(start, len, len);
            i += len as usize;
        }
    }

    pub fn apply_renamed(&self, old: &Path, new: &Path) -> bool {
        if old == new {
            return true;
        }
        let imp = self.imp();
        if !imp.loaded.get() {
            imp.load_touched
                .borrow_mut()
                .extend([old.to_path_buf(), new.to_path_buf()]);
        }
        imp.delta_generation
            .set(imp.delta_generation.get().wrapping_add(1));
        let first_half = imp.renamed_onto.take();
        if exchange_second_half(first_half.as_ref(), old, new) {
            tracing::debug!(
                a = %old.display(),
                b = %new.display(),
                "dir_model: rename exchange, both names stay"
            );
            self.apply_changed(old);
            self.apply_created(new);
            return true;
        }
        if self.index_of(new).is_some() {
            self.apply_deleted(old);
            imp.renamed_onto
                .replace(Some((old.to_path_buf(), new.to_path_buf())));
            return self.apply_changed(new);
        }
        let Some(pos) = self.index_of(old) else {
            self.apply_deleted(old);
            return self.apply_created(new);
        };
        let Some(entry) = self.entry_at(pos) else {
            return false;
        };
        let was_dot = entry.is_dot();
        entry.rename_to(new);
        let dots = self.imp().dots.get();
        match (was_dot, entry.is_dot()) {
            (false, true) => self.imp().dots.set(dots + 1),
            (true, false) => self.imp().dots.set(dots.saturating_sub(1)),
            _ => {}
        }
        tracing::debug!(old = %old.display(), new = %new.display(), pos, "dir_model: rename in place");
        self.items_changed(pos, 1, 1);
        true
    }

    pub fn apply_changed(&self, path: &Path) -> bool {
        let Some(pos) = self.index_of(path) else {
            return false;
        };
        if let Some(entry) = self.imp().items.borrow().get(pos as usize).cloned() {
            entry.invalidate_meta();
            crate::model::stat_entry::request(&entry, self.owner());
        }
        true
    }

    pub fn generation(&self) -> u64 {
        self.imp().generation.get()
    }

    pub fn entry_at(&self, pos: u32) -> Option<FileEntry> {
        self.imp().items.borrow().get(pos as usize).cloned()
    }

    pub fn set_window_id(&self, id: u32) {
        self.imp().window_id.set(id);
    }

    pub fn window_id(&self) -> u32 {
        self.imp().window_id.get()
    }

    /// Names the list this model fills: its rows' stat and info requests
    /// are that list's own.
    pub fn set_list(&self, list: u64) {
        self.imp().list.set(list);
    }

    /// The owner of this model's rows' metadata requests.
    pub fn owner(&self) -> crate::model::ListOwner {
        crate::model::ListOwner {
            window: self.imp().window_id.get(),
            list: self.imp().list.get(),
        }
    }

    pub fn mark_cut(&self, cut: &std::collections::HashSet<PathBuf>) {
        mark_cut_in(&self.imp().items.borrow(), cut);
    }

    pub fn mark_pinned(&self, pinned: Option<&Path>) {
        for e in self.imp().items.borrow().iter() {
            let is = pinned == Some(e.path().as_path());
            if e.pinned() != is {
                e.set_pinned(is);
            }
        }
    }
}

// Thumbnail work uses the Background lane so decode bursts cannot starve navigation.

// The session cache is mtime-validated and bounded by [thumbnails] cache_entries; evictions fall back to disk.
fn thumb_cache_cap() -> usize {
    crate::config::get().thumbnails.cache_entries
}

// The 100 MP limit bounds full-resolution decode memory for pathological images.
const MAX_THUMB_PIXELS: u64 = 100 * 1_000_000;

const LINK_CHUNK: usize = 64;

struct ThumbCache {
    map: HashMap<PathBuf, (u64, gdk4::Texture, u64)>,
    tick: u64,
}

impl ThumbCache {
    fn get(&mut self, path: &Path, mtime: u64) -> Option<gdk4::Texture> {
        self.tick += 1;
        let tick = self.tick;
        let (cached_mtime, tex, last_used) = self.map.get_mut(path)?;
        if *cached_mtime != mtime {
            return None;
        }
        *last_used = tick;
        Some(tex.clone())
    }

    fn insert(&mut self, path: PathBuf, mtime: u64, tex: gdk4::Texture) {
        self.tick += 1;
        let cap = thumb_cache_cap();
        if self.map.len() >= cap && !self.map.contains_key(&path) {
            // Sweep least-recently-used entries below the cap; a linked list adds needless bookkeeping.
            let mut stamps: Vec<u64> = self.map.values().map(|&(_, _, t)| t).collect();
            stamps.sort_unstable();
            let evict = self.map.len() + 1 - cap * 3 / 4;
            let cutoff = stamps[evict - 1];
            self.map.retain(|_, &mut (_, _, t)| t > cutoff);
        }
        self.map.insert(path, (mtime, tex, self.tick));
    }
}

thread_local! {
    static THUMB_CACHE: RefCell<ThumbCache> =
        RefCell::new(ThumbCache { map: HashMap::new(), tick: 0 });
}

fn submit_thumb_effect<F>(window_id: u32, path: &Path, work: F) -> crate::core::effect::EffectId
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    use crate::core::effect::{EffectClass, EffectMeta, EffectOutcome, EffectState, Priority};
    let id = crate::SCHEDULER.next_id();
    crate::window::arm_effect_row(window_id, id, crate::core::effect::EffectKind::Thumbnails);
    let meta = EffectMeta {
        id,
        class: EffectClass::Read,
        priority: Priority::Background,
        deadline: None,
        label: crate::strings::msg_decoding_thumbnail(path),
        window: Some(window_id),
    };
    crate::SCHEDULER.submit(meta, async move {
        work.await;
        EffectState::Done(EffectOutcome::Unit)
    });
    id
}

pub(crate) struct ThumbnailRequest {
    effect: std::rc::Rc<Cell<Option<crate::core::effect::EffectId>>>,
    entry: glib::WeakRef<FileEntry>,
}

impl Drop for ThumbnailRequest {
    fn drop(&mut self) {
        if let Some(id) = self.effect.take() {
            crate::SCHEDULER.cancel(id);
        }
        if let Some(entry) = self.entry.upgrade() {
            entry.set_thumbnail(None::<gdk4::Texture>);
        }
    }
}

pub(crate) fn request_thumbnail(entry: &FileEntry, window_id: u32) -> Option<ThumbnailRequest> {
    let mime = entry.mime_type();
    let video = mime.starts_with("video/");
    if !video && !mime.starts_with("image/") {
        return None;
    }
    let path = entry.path();
    // Read cache candidates here, but validate their mtime off the GTK thread.
    let cached = THUMB_CACHE.with(|cache| {
        cache
            .borrow()
            .map
            .get(&path)
            .map(|(mtime, texture, _)| (*mtime, texture.clone()))
    });
    let cached_mtime = cached.as_ref().map(|(mtime, _)| *mtime);
    let (tx, rx) = async_channel::bounded(1);
    let work_path = path.clone();
    let id = submit_thumb_effect(window_id, &path, async move {
        let result = tokio::time::timeout(thumb_decode_deadline(), async move {
            let stat_path = work_path.clone();
            let mtime = tokio::task::spawn_blocking(move || file_mtime_secs(&stat_path))
                .await
                .ok()
                .flatten()?;
            if cached_mtime == Some(mtime) {
                return Some((mtime, None));
            }
            let (_, width, height, bytes) = if video {
                decode_video_thumbnail(work_path, mtime).await?
            } else {
                decode_thumbnail(work_path, mtime).await?
            };
            Some((mtime, Some((width, height, bytes))))
        })
        .await
        .ok()
        .flatten();
        let _ = tx.send(result).await;
    });
    let effect = std::rc::Rc::new(Cell::new(Some(id)));
    let pending = effect.clone();
    let weak = entry.downgrade();
    let target = weak.clone();
    glib::spawn_future_local(async move {
        let result = rx.recv().await;
        // Prevent a recycled tile from accepting a late result for its shared FileEntry.
        if pending.take().is_none() {
            return;
        }
        let Ok(Some((mtime, pixels))) = result else {
            return;
        };
        let Some(entry) = target.upgrade() else {
            return;
        };
        let texture = if let Some((width, height, bytes)) = pixels {
            // Cached PNGs come from disk; a size GDK cannot address gets no thumbnail.
            let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
                return;
            };
            let texture = gdk4::MemoryTexture::new(
                w,
                h,
                gdk4::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(bytes),
                width as usize * 4,
            )
            .upcast::<gdk4::Texture>();
            THUMB_CACHE.with(|cache| {
                cache
                    .borrow_mut()
                    .insert(path.clone(), mtime, texture.clone());
            });
            texture
        } else {
            // Retain the candidate during validation so another tile cannot evict its texture.
            let Some((_, texture)) = cached else { return };
            THUMB_CACHE.with(|cache| {
                cache.borrow_mut().get(&path, mtime);
            });
            texture
        };
        entry.set_thumbnail(Some(texture));
    });
    Some(ThumbnailRequest {
        effect,
        entry: weak,
    })
}

const THUMB_WRITE_BUCKET: &str = "x-large";
const THUMB_READ_BUCKETS: [&str; 2] = ["x-large", "large"];
/// The edge of the largest XDG thumbnail size (`xx-large`); a cached file
/// claiming more is not a thumbnail, and its size would drive the decode buffer.
const THUMB_MAX_PX: u32 = 1024;

/// The deadline bounds Background permit use on a hung mount; `spawn_blocking` itself cannot be reclaimed.
fn thumb_decode_deadline() -> std::time::Duration {
    crate::config::get().timeouts.thumbnail()
}

/// The child deadline reclaims a timed-out video decoder without leaking a blocking thread.
fn vthumb_tool_deadline() -> std::time::Duration {
    crate::config::get().timeouts.video_thumbnail()
}

/// Use the canonical percent-encoded URI because hand-built URIs produce different cache keys for spaces and non-ASCII paths.
fn thumb_uri(path: &Path) -> Option<String> {
    glib::filename_to_uri(path, None)
        .ok()
        .map(|u| u.to_string())
}

// Callers hold default-hashed sets; a hasher parameter would only widen the window code's signature.
#[allow(clippy::implicit_hasher)]
pub fn mark_cut_in(entries: &[FileEntry], cut: &std::collections::HashSet<PathBuf>) {
    for e in entries {
        let is = cut.contains(&e.path());
        if e.cut() != is {
            e.set_cut(is);
        }
    }
}

fn count_dots(entries: &[FileEntry]) -> u32 {
    crate::model::row_u32(entries.iter().filter(|e| e.is_dot()).count())
}

fn carry_entry_meta(entry: &FileEntry, previous: &FileEntry) {
    *entry.imp().size.borrow_mut() = *previous.imp().size.borrow();
    *entry.imp().mtime.borrow_mut() = *previous.imp().mtime.borrow();
    entry
        .imp()
        .size_text
        .borrow_mut()
        .clone_from(&previous.imp().size_text.borrow());
    entry
        .imp()
        .mtime_text
        .borrow_mut()
        .clone_from(&previous.imp().mtime_text.borrow());
    entry.invalidate_meta();
}

fn thumb_cache_path(path: &Path, bucket: &str) -> Option<PathBuf> {
    let uri = thumb_uri(path)?;
    let hash = format!("{:x}", md5::compute(uri.as_bytes()));
    let cache_dir = dirs_cache()?;
    Some(cache_dir.join(bucket).join(format!("{hash}.png")))
}

fn dirs_cache() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs_home().map(|h| h.join(".cache")))?;
    Some(base.join("thumbnails"))
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn file_mtime_secs(path: &Path) -> Option<u64> {
    use std::time::UNIX_EPOCH;
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn check_thumbnail_cache(path: &Path, mtime: u64) -> Option<(u32, u32, Vec<u8>)> {
    THUMB_READ_BUCKETS.iter().find_map(|bucket| {
        let cache_path = thumb_cache_path(path, bucket)?;
        read_cached_png(&cache_path, mtime)
    })
}

fn read_cached_png(cache_path: &Path, mtime: u64) -> Option<(u32, u32, Vec<u8>)> {
    let file = std::fs::File::open(cache_path).ok()?;
    let decoder = png::Decoder::new(file);
    let mut reader = decoder.read_info().ok()?;

    let cached_mtime: Option<u64> = reader
        .info()
        .uncompressed_latin1_text
        .iter()
        .find(|chunk| chunk.keyword == "Thumb::MTime")
        .and_then(|chunk| chunk.text.trim().parse().ok());

    if cached_mtime != Some(mtime) {
        return None;
    }
    let header = reader.info();
    if header.width > THUMB_MAX_PX
        || header.height > THUMB_MAX_PX
        || header.bit_depth != png::BitDepth::Eight
    {
        return None;
    }

    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];

    let (w, h) = (info.width, info.height);
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(w as usize * h as usize * 4);
            for px in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(px);
                out.push(255);
            }
            out
        }
        _ => return None,
    };
    Some((w, h, rgba))
}

fn write_thumbnail_cache(path: &Path, mtime: u64, width: u32, height: u32, rgba: &[u8]) {
    use std::os::unix::fs::OpenOptionsExt;

    let Some(cache_path) = thumb_cache_path(path, THUMB_WRITE_BUCKET) else {
        return;
    };
    let Some(uri) = thumb_uri(path) else { return };
    if let Some(dir) = cache_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }

    // Write with mode 0600 to a unique temporary file, then rename so readers never see a partial PNG.
    let tmp = cache_path.with_extension(format!("png.drake{}.tmp", std::process::id()));
    let Ok(file) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
    else {
        return;
    };
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let _ = encoder.add_text_chunk("Thumb::URI".into(), uri);
    let _ = encoder.add_text_chunk("Thumb::MTime".into(), mtime.to_string());
    let ok = encoder
        .write_header()
        .and_then(|mut w| w.write_image_data(rgba))
        .is_ok();
    if !ok || std::fs::rename(&tmp, &cache_path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ThumbDecodePlan {
    Skip,
    Uncapped,
    Capped,
}

fn plan_thumb_decode(path: &Path) -> ThumbDecodePlan {
    match imagesize::size(path) {
        Ok(d) if (d.width as u64).saturating_mul(d.height as u64) > MAX_THUMB_PIXELS => {
            ThumbDecodePlan::Skip
        }
        Ok(_) => ThumbDecodePlan::Uncapped,
        Err(_) => ThumbDecodePlan::Capped,
    }
}

pub(crate) enum VettedDecode {
    Image(image::DynamicImage),
    OverBudget,
    Failed,
}

/// Check header dimensions before decoding: huge images can expand from a few MB on disk to over a GiB in memory.
pub(crate) fn decode_vetted(path: &Path) -> VettedDecode {
    let Ok(reader) = image::ImageReader::open(path) else {
        return VettedDecode::Failed;
    };
    let Ok(mut reader) = reader.with_guessed_format() else {
        return VettedDecode::Failed;
    };
    match plan_thumb_decode(path) {
        ThumbDecodePlan::Skip => return VettedDecode::OverBudget,
        ThumbDecodePlan::Uncapped => reader.no_limits(),
        ThumbDecodePlan::Capped => {}
    }
    match reader.decode() {
        Ok(img) => VettedDecode::Image(img),
        Err(_) => VettedDecode::Failed,
    }
}

async fn decode_thumbnail(path: PathBuf, mtime: u64) -> Option<(PathBuf, u32, u32, Vec<u8>)> {
    tokio::task::spawn_blocking(move || {
        use std::time::Instant;
        let t0 = Instant::now();

        if let Some((w, h, rgba)) = check_thumbnail_cache(&path, mtime) {
            tracing::debug!(
                path = %path.display(), elapsed_us = t0.elapsed().as_micros(),
                "thumb cache hit"
            );
            return Some((path, w, h, rgba));
        }

        let img = match decode_vetted(&path) {
            VettedDecode::Image(img) => img,
            VettedDecode::OverBudget => {
                tracing::debug!(
                    path = %path.display(),
                    "thumb skipped: image exceeds the decode pixel budget"
                );
                return None;
            }
            VettedDecode::Failed => return None,
        };
        let img = img.thumbnail(512, 512);
        let rgba = img.to_rgba8();
        let (w, h) = (rgba.width(), rgba.height());
        let raw = rgba.into_raw();
        tracing::debug!(
            path = %path.display(), w, h, elapsed_us = t0.elapsed().as_micros(),
            "thumb decoded"
        );
        write_thumbnail_cache(&path, mtime, w, h, &raw);
        Some((path, w, h, raw))
    })
    .await
    .ok()
    .flatten()
}

async fn decode_video_thumbnail(path: PathBuf, mtime: u64) -> Option<(PathBuf, u32, u32, Vec<u8>)> {
    let cached = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || check_thumbnail_cache(&path, mtime))
            .await
            .ok()
            .flatten()
    };
    if let Some((w, h, rgba)) = cached {
        tracing::debug!(path = %path.display(), "video thumb cache hit");
        return Some((path, w, h, rgba));
    }

    let Ok(scratch) = private_scratch_dir(&std::env::temp_dir()) else {
        return None;
    };
    let tmp = scratch.join("thumb.jpg");

    // Use a killable child because a timed-out synchronous process on spawn_blocking cannot be cancelled.
    let mut cmd = tokio::process::Command::new("ffmpegthumbnailer");
    cmd.arg("-i")
        .arg(&path)
        .arg("-o")
        .arg(&tmp)
        .args(["-s", "512", "-q", "4"])
        .kill_on_drop(true);
    let ok = matches!(
        tokio::time::timeout(vthumb_tool_deadline(), cmd.status()).await,
        Ok(Ok(status)) if status.success()
    );

    if !ok {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!(
                path = %path.display(),
                "ffmpegthumbnailer failed, timed out, or is not installed — video thumbnails disabled"
            );
        });
        let _ = tokio::fs::remove_dir_all(&scratch).await;
        return None;
    }

    tokio::task::spawn_blocking(move || {
        let img = image::open(&tmp).ok();
        let _ = std::fs::remove_dir_all(&scratch);
        let img = img?.thumbnail(512, 512);
        let rgba = img.to_rgba8();
        let (w, h) = (rgba.width(), rgba.height());
        let raw = rgba.into_raw();
        tracing::debug!(path = %path.display(), w, h, "video thumb decoded");
        write_thumbnail_cache(&path, mtime, w, h, &raw);
        Some((path, w, h, raw))
    })
    .await
    .ok()
    .flatten()
}

/// A new folder under `base` that only this user can enter, with a random name; it
/// fails rather than reuse a folder that already exists, so no other process can place
/// or replace the files written into it.
fn private_scratch_dir(base: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = base.join(format!("drake-vthumb-{}", uuid::Uuid::new_v4().simple()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// Whether the rename `old` → `new` is the second half of an exchange
/// (`RENAME_EXCHANGE`) whose first half was `first`.
///
/// An exchange swaps two names and reaches the watcher as two renames, the
/// second the exact reverse of the first: `a` → `b` onto a listed `b`, then
/// `b` → `a`. Both names exist afterwards. Taken alone, the second rename
/// would move `b`'s row to `a`, and the name that stays would leave the list.
fn exchange_second_half(first: Option<&(PathBuf, PathBuf)>, old: &Path, new: &Path) -> bool {
    first.is_some_and(|(from, onto)| onto == old && from == new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_the_exact_reverse_of_a_rename_onto_a_listed_name_is_an_exchange() {
        let (a, b, c) = (
            Path::new("/d/.a.part"),
            Path::new("/d/b"),
            Path::new("/d/c"),
        );
        let first = (a.to_path_buf(), b.to_path_buf());
        assert!(exchange_second_half(Some(&first), b, a));
        assert!(!exchange_second_half(None, b, a), "a plain rename");
        assert!(
            !exchange_second_half(Some(&first), a, b),
            "the same rename again"
        );
        assert!(
            !exchange_second_half(Some(&first), b, c),
            "onward to a third name"
        );
        assert!(
            !exchange_second_half(Some(&first), c, a),
            "another name back"
        );
    }

    fn cached_png(dir: &Path, name: &str, w: u32, h: u32, depth: png::BitDepth) -> PathBuf {
        let path = dir.join(name);
        let file = std::fs::File::create(&path).expect("create png");
        let mut enc = png::Encoder::new(file, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(depth);
        enc.add_text_chunk("Thumb::MTime".into(), "7".into())
            .expect("text chunk");
        let mut writer = enc.write_header().expect("header");
        let bytes_per_px = if depth == png::BitDepth::Sixteen {
            8
        } else {
            4
        };
        writer
            .write_image_data(&vec![0u8; (w * h * bytes_per_px) as usize])
            .expect("image data");
        path
    }

    #[test]
    fn a_cached_thumbnail_larger_than_any_bucket_or_not_8_bit_is_ignored() {
        let dir = crate::scratch::Scratch::new("drake-thumb-dims");
        let fits = cached_png(&dir, "fits.png", 256, 256, png::BitDepth::Eight);
        let huge = cached_png(&dir, "huge.png", 2048, 2048, png::BitDepth::Eight);
        let wide = cached_png(&dir, "wide.png", 64, 64, png::BitDepth::Sixteen);
        let read = |p: &Path| read_cached_png(p, 7).map(|(w, h, rgba)| (w, h, rgba.len()));
        let (fits, huge, wide) = (read(&fits), read(&huge), read(&wide));
        assert_eq!(fits, Some((256, 256, 256 * 256 * 4)));
        assert_eq!(huge, None, "the header's size was decoded unchecked");
        assert_eq!(wide, None, "16-bit samples were taken for 8-bit RGBA");
    }

    #[test]
    fn scratch_folders_are_private_and_never_shared() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir();
        let a = private_scratch_dir(&base).expect("scratch");
        let b = private_scratch_dir(&base).expect("scratch");
        assert_ne!(a, b, "two thumbnails never share a folder");
        let mode = std::fs::metadata(&a)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode & 0o077, 0, "group and others get no access: {mode:o}");
        let _ = std::fs::remove_dir(&a);
        let _ = std::fs::remove_dir(&b);
    }

    #[test]
    fn a_walk_that_ended_keeps_its_outcome_and_only_a_running_one_is_cancelled() {
        use crate::model::walk_helper::{CapCause, Unreadable, WalkEnd};
        let partial = Unreadable {
            dirs: 1,
            entries: 0,
            first: Some(("locked".into(), "denied".into())),
        };
        for cancelled in [false, true] {
            assert_eq!(
                FlatEnd::arbitrate(Some(WalkEnd::Complete), cancelled),
                Some(FlatEnd::Complete)
            );
            assert_eq!(
                FlatEnd::arbitrate(Some(WalkEnd::Capped(CapCause::Rows)), cancelled),
                Some(FlatEnd::Capped(CapCause::Rows))
            );
            let queue = CapCause::Queue("full".into());
            assert_eq!(
                FlatEnd::arbitrate(Some(WalkEnd::Capped(queue.clone())), cancelled),
                Some(FlatEnd::Capped(queue))
            );
            assert_eq!(
                FlatEnd::arbitrate(Some(WalkEnd::Partial(partial.clone())), cancelled),
                Some(FlatEnd::Partial(partial.clone()))
            );
            assert_eq!(
                FlatEnd::arbitrate(Some(WalkEnd::Failed("x".into())), cancelled),
                Some(FlatEnd::Failed("x".into()))
            );
        }
        assert_eq!(FlatEnd::arbitrate(None, true), Some(FlatEnd::Cancelled));
        assert_eq!(FlatEnd::arbitrate(None, false), None);
    }

    #[test]
    #[ignore = "GTK thumbnail lifecycle; run alone with --ignored --test-threads=1"]
    fn thumbnail_request_lifetime() {
        gtk4::init().expect("GTK display");
        let path = write_temp("lifecycle.png", &[]);
        image::RgbaImage::new(8, 4).save(&path).unwrap();
        let entry = FileEntry::new(&path, DType::File);
        let wait = |request: &ThumbnailRequest| {
            let start = std::time::Instant::now();
            while request.effect.get().is_some()
                && start.elapsed() < std::time::Duration::from_secs(5)
            {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(
                request.effect.get().is_none(),
                "thumbnail effect did not complete"
            );
        };
        let request = request_thumbnail(&entry, 0).unwrap();
        wait(&request);
        let first = entry.thumbnail().expect("decoded pixels");
        assert_eq!((first.width(), first.height()), (512, 256));
        drop(request);
        assert!(
            entry.thumbnail().is_none(),
            "recycling releases entry texture"
        );

        let request = request_thumbnail(&entry, 0).unwrap();
        wait(&request);
        assert_eq!(
            entry.thumbnail().as_ref(),
            Some(&first),
            "validated session cache reused"
        );
        drop(request);

        let request = request_thumbnail(&entry, 0).unwrap();
        drop(request);
        let until = std::time::Instant::now() + std::time::Duration::from_millis(50);
        while std::time::Instant::now() < until {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            entry.thumbnail().is_none(),
            "late result after cancellation"
        );

        let mtime = file_mtime_secs(&path).unwrap();
        image::RgbaImage::new(16, 16).save(&path).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new().set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime + 3),
                ),
            )
            .unwrap();
        let request = request_thumbnail(&entry, 0).unwrap();
        wait(&request);
        assert_eq!(
            entry.thumbnail().unwrap().height(),
            512,
            "changed file invalidates cache"
        );
        drop(request);
        std::fs::remove_file(path).unwrap();
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut b = vec![137, 80, 78, 71, 13, 10, 26, 10];
        b.extend_from_slice(&13u32.to_be_bytes());
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&[8, 2, 0, 0, 0]);
        b.extend_from_slice(&[0, 0, 0, 0]);
        b
    }

    fn write_temp(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drake_thumbtest_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(bytes).unwrap();
        path
    }

    #[test]
    fn small_image_decodes_uncapped() {
        let p = write_temp("small.png", &png_header(100, 100));
        assert_eq!(plan_thumb_decode(&p), ThumbDecodePlan::Uncapped);
    }

    #[test]
    fn giant_image_is_skipped() {
        let p = write_temp("giant.png", &png_header(60_000, 60_000));
        assert_eq!(plan_thumb_decode(&p), ThumbDecodePlan::Skip);
    }

    #[test]
    fn budget_boundary() {
        let over = write_temp("over.png", &png_header(10_001, 10_000));
        assert_eq!(plan_thumb_decode(&over), ThumbDecodePlan::Skip);
        let under = write_temp("under.png", &png_header(10_000, 10_000));
        assert_eq!(plan_thumb_decode(&under), ThumbDecodePlan::Uncapped);
    }

    #[test]
    fn unreadable_header_falls_back_to_capped() {
        let p = write_temp("notimage.bin", b"this is not an image at all");
        assert_eq!(plan_thumb_decode(&p), ThumbDecodePlan::Capped);
    }
}
