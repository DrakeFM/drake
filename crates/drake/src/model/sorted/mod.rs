mod delta;

pub(crate) use delta::Key;
use delta::{
    compare, insertion_gap, insertion_runs, removal_runs, sort_records, HintIndex, Record, SortRef,
    SortSpec,
};

use super::FileEntry;
use crate::core::effect::{
    EffectClass, EffectId, EffectMeta, EffectOutcome, EffectState, Priority,
};
use gio::prelude::*;
use gio::subclass::prelude::*;
use gtk4::prelude::SelectionModelExt;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Sorted {
    perm: Vec<u32>,
    hints: HashMap<PathBuf, u32>,
}

struct Snapshot {
    items: Vec<glib::Object>,
    order: Vec<u32>,
    epoch: u64,
    spec: SortSpec,
}

mod imp {
    use super::{
        Cell, EffectId, FileEntry, HashMap, HashSet, HintIndex, PathBuf, RefCell, SortSpec,
    };
    use gio::prelude::*;
    use gio::subclass::prelude::*;
    #[derive(Default)]
    pub struct SortedModel {
        pub source: RefCell<Option<gio::ListModel>>,
        pub handler: RefCell<Option<glib::SignalHandlerId>>,
        pub order: RefCell<Vec<u32>>,
        pub items: RefCell<Vec<glib::Object>>,
        pub(crate) hints: RefCell<HintIndex>,
        pub retired_hints: RefCell<Vec<HashMap<PathBuf, u32>>>,
        pub(crate) requested: RefCell<SortSpec>,
        pub(crate) published: RefCell<Option<SortSpec>>,
        pub generation: Cell<u64>,
        pub epoch: Cell<u64>,
        pub reindex_queued: Cell<bool>,
        pub streaming: Cell<bool>,
        pub stream_sort_at: Cell<usize>,
        pub touched: RefCell<HashSet<glib::Object>>,
        pub effect: Cell<Option<EffectId>>,
        pub pending: Cell<bool>,
        pub selection: glib::WeakRef<gtk4::MultiSelection>,
        pub failed: RefCell<Option<Box<dyn Fn()>>>,
        pub window: Cell<Option<u32>>,
        pub ready: RefCell<Option<Box<dyn Fn() -> bool>>>,
        pub before: RefCell<Vec<Box<dyn Fn()>>>,
        pub after: RefCell<Vec<Box<dyn Fn()>>>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for SortedModel {
        const NAME: &'static str = "DrakeSortedModel";
        type Type = super::SortedModel;
        type Interfaces = (gio::ListModel,);
    }
    impl ObjectImpl for SortedModel {
        fn dispose(&self) {
            if let Some(id) = self.effect.take() {
                crate::SCHEDULER.cancel(id);
            }
            if let (Some(source), Some(id)) = (self.source.take(), self.handler.take()) {
                source.disconnect(id);
            }
        }
    }
    impl ListModelImpl for SortedModel {
        fn item_type(&self) -> glib::Type {
            FileEntry::static_type()
        }
        fn n_items(&self) -> u32 {
            crate::model::row_u32(self.items.borrow().len())
        }
        fn item(&self, position: u32) -> Option<glib::Object> {
            self.items.borrow().get(position as usize).cloned()
        }
    }
}
glib::wrapper! { pub struct SortedModel(ObjectSubclass<imp::SortedModel>) @implements gio::ListModel; }

fn key_of(obj: &glib::Object, key: &str) -> (Key, bool) {
    obj.downcast_ref::<FileEntry>()
        .map_or((Key::Text(String::new()), false), |e| e.sort_key_of(key))
}

fn path_of(obj: &glib::Object) -> Option<PathBuf> {
    obj.downcast_ref::<FileEntry>().map(FileEntry::path)
}

fn gap_in(
    items: &[glib::Object],
    order: &[u32],
    spec: &SortSpec,
    key: &Key,
    dir: bool,
    index: u32,
) -> usize {
    let new = SortRef {
        key,
        directory: dir,
        index,
    };
    insertion_gap(items.len(), |i| {
        let (k, d) = key_of(&items[i], &spec.key);
        compare(
            SortRef {
                key: &k,
                directory: d,
                index: order[i],
            },
            new,
            spec,
        )
        .is_lt()
    })
}

impl SortedModel {
    pub fn new(source: &impl IsA<gio::ListModel>) -> Self {
        let obj: Self = glib::Object::new();
        let source = source.as_ref();
        *obj.imp().source.borrow_mut() = Some(source.clone());
        {
            let mut order = obj.imp().order.borrow_mut();
            let mut items = obj.imp().items.borrow_mut();
            for i in 0..source.n_items() {
                if let Some(item) = source.item(i) {
                    order.push(i);
                    items.push(item);
                }
            }
        }
        let weak = obj.downgrade();
        let id = source.connect_items_changed(move |_, position, removed, added| {
            if let Some(obj) = weak.upgrade() {
                obj.reconcile(position, removed, added);
            }
        });
        *obj.imp().handler.borrow_mut() = Some(id);
        obj
    }
    pub fn set_selection(&self, selection: &gtk4::MultiSelection) {
        self.imp().selection.set(Some(selection));
    }
    pub fn set_window(&self, window: u32) {
        self.imp().window.set(Some(window));
    }
    pub fn window(&self) -> Option<u32> {
        self.imp().window.get()
    }
    pub fn set_failure_handler(&self, f: impl Fn() + 'static) {
        *self.imp().failed.borrow_mut() = Some(Box::new(f));
    }
    pub fn set_reorder_ready(&self, f: impl Fn() -> bool + 'static) {
        *self.imp().ready.borrow_mut() = Some(Box::new(f));
    }
    pub fn connect_before_reorder(&self, f: impl Fn() + 'static) {
        self.imp().before.borrow_mut().push(Box::new(f));
    }
    pub fn connect_after_reorder(&self, f: impl Fn() + 'static) {
        self.imp().after.borrow_mut().push(Box::new(f));
    }

    pub fn position_of(&self, path: &std::path::Path) -> Option<u32> {
        let imp = self.imp();
        let max_probe = crate::tuning::listing::SORT_PROBE_DRIFT;
        let found = {
            let items = imp.items.borrow();
            imp.hints
                .borrow()
                .lookup(path, items.len(), max_probe, |slot| {
                    items[slot]
                        .downcast_ref::<FileEntry>()
                        .is_some_and(|e| e.path_is(path))
                })
        };
        // Hints drifted too far: re-index on idle (a sort that usually finds
        // the order unchanged and only installs exact hints).
        if imp.hints.borrow().drift() > max_probe
            && !imp.pending.get()
            && !imp.reindex_queued.replace(true)
        {
            let weak = self.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(model) = weak.upgrade() {
                    model.imp().reindex_queued.set(false);
                    if !model.imp().pending.get() {
                        model.resort();
                    }
                }
            });
        }
        found
    }
    pub fn pending(&self) -> bool {
        self.imp().pending.get()
    }
    fn ready(&self) -> bool {
        self.imp().ready.borrow().as_ref().is_none_or(|f| f())
    }

    fn reconcile(&self, position: u32, removed: u32, added: u32) {
        let mut span = crate::perf::span("sort-delta");
        span.count((removed + added) as usize);
        let imp = self.imp();
        let Some(source) = imp.source.borrow().clone() else {
            return;
        };
        let old_source_len = (source.n_items() + removed).saturating_sub(added);
        imp.epoch.set(imp.epoch.get().wrapping_add(1));

        if position == 0 && added == 0 && removed == old_source_len {
            let old = crate::model::row_u32(imp.items.borrow().len());
            let retired = std::mem::take(&mut *imp.items.borrow_mut());
            imp.order.borrow_mut().clear();
            retire(imp.hints.borrow_mut().take());
            imp.generation.set(imp.generation.get().wrapping_add(1));
            if let Some(id) = imp.effect.take() {
                crate::SCHEDULER.cancel(id);
            }
            imp.pending.set(false);
            *imp.published.borrow_mut() = Some(imp.requested.borrow().clone());
            imp.touched.borrow_mut().clear();
            {
                let mut notify = crate::perf::span("sort-clear-notify");
                notify.count(old as usize);
                self.items_changed(0, old, 0);
            }
            {
                let _retire = crate::perf::span("sort-clear-retire");
                retire_rows(retired);
            }
            return;
        }

        let mut covered: HashMap<glib::Object, usize> = HashMap::new();
        if !(removed == 0 && position >= old_source_len) {
            let mut order = imp.order.borrow_mut();
            let items = imp.items.borrow();
            for (slot, index) in order.iter_mut().enumerate() {
                if *index >= position && *index - position < removed {
                    covered.insert(items[slot].clone(), slot);
                } else if *index >= position + removed {
                    *index = *index - removed + added;
                }
            }
        }
        let mut fresh: Vec<(glib::Object, u32)> = Vec::new();
        let mut survivors: Vec<usize> = Vec::new();
        {
            let mut order = imp.order.borrow_mut();
            for j in 0..added {
                let Some(obj) = source.item(position + j) else {
                    continue;
                };
                match covered.remove(&obj) {
                    Some(slot) => {
                        order[slot] = position + j;
                        survivors.push(slot);
                    }
                    None => fresh.push((obj, position + j)),
                }
            }
        }
        let mut gone: Vec<usize> = covered.into_values().collect();
        if imp.pending.get() && !survivors.is_empty() {
            let items = imp.items.borrow();
            imp.touched
                .borrow_mut()
                .extend(survivors.iter().map(|&slot| items[slot].clone()));
        }
        let published = imp.published.borrow().clone();
        let mut moved: Vec<glib::Object> = Vec::new();
        let mut stale = false;
        if let Some(spec) = &published {
            if !survivors.is_empty()
                && survivors.len() <= crate::tuning::listing::SORT_REVALIDATE_ROWS
            {
                let out_of_place = self.out_of_place(&survivors, &gone, spec);
                if !out_of_place.is_empty() {
                    if self.ready() {
                        let order = imp.order.borrow();
                        let items = imp.items.borrow();
                        for slot in out_of_place {
                            moved.push(items[slot].clone());
                            fresh.push((items[slot].clone(), order[slot]));
                            gone.push(slot);
                        }
                    } else {
                        stale = true;
                    }
                }
            }
        }
        if gone.is_empty() && fresh.is_empty() {
            if stale {
                self.resort();
            }
            return;
        }
        let runs = removal_runs(&gone);
        if runs.len() > crate::tuning::listing::SORT_DELTA_RUNS {
            self.publish_replacement(&gone, fresh);
            self.resort();
        } else if let Some(spec) =
            published.filter(|_| fresh.len() <= crate::tuning::listing::SORT_DELTA_ROWS)
        {
            self.publish_minimal(&runs, fresh, &moved, &spec);
            if stale {
                self.resort();
            }
        } else {
            *imp.published.borrow_mut() = None;
            self.publish_removals(&runs);
            self.publish_append(fresh);
            self.resort();
        }
    }

    fn out_of_place(&self, survivors: &[usize], gone: &[usize], spec: &SortSpec) -> Vec<usize> {
        let imp = self.imp();
        let items = imp.items.borrow();
        let order = imp.order.borrow();
        let gone: HashSet<usize> = gone.iter().copied().collect();
        let at = |slot: usize| key_of(&items[slot], &spec.key);
        let mut out = Vec::new();
        for &slot in survivors {
            let (key, dir) = at(slot);
            let me = SortRef {
                key: &key,
                directory: dir,
                index: order[slot],
            };
            let prev = (0..slot).rev().find(|s| !gone.contains(s));
            let next = (slot + 1..items.len()).find(|s| !gone.contains(s));
            let after_prev = prev.is_none_or(|p| {
                let (k, d) = at(p);
                compare(
                    SortRef {
                        key: &k,
                        directory: d,
                        index: order[p],
                    },
                    me,
                    spec,
                )
                .is_lt()
            });
            let before_next = next.is_none_or(|n| {
                let (k, d) = at(n);
                compare(
                    me,
                    SortRef {
                        key: &k,
                        directory: d,
                        index: order[n],
                    },
                    spec,
                )
                .is_lt()
            });
            if !(after_prev && before_next) {
                out.push(slot);
            }
        }
        out
    }

    fn publish_removals(&self, runs: &[(usize, usize)]) {
        let imp = self.imp();
        for &(start, len) in runs {
            let removed: Vec<glib::Object> = {
                imp.order.borrow_mut().drain(start..start + len);
                imp.items.borrow_mut().drain(start..start + len).collect()
            };
            {
                let mut hints = imp.hints.borrow_mut();
                for obj in &removed {
                    if let Some(e) = obj.downcast_ref::<FileEntry>() {
                        hints.forget(&e.path());
                    }
                }
                hints.shifted(len);
            }
            self.items_changed(crate::model::row_u32(start), crate::model::row_u32(len), 0);
        }
    }

    fn publish_append(&self, mut fresh: Vec<(glib::Object, u32)>) {
        if fresh.is_empty() {
            return;
        }
        let imp = self.imp();
        fresh.sort_by_key(|f| f.1);
        let start = imp.items.borrow().len();
        let n = fresh.len();
        {
            let mut order = imp.order.borrow_mut();
            let mut items = imp.items.borrow_mut();
            let mut hints = imp.hints.borrow_mut();
            for (i, (obj, index)) in fresh.into_iter().enumerate() {
                if let Some(path) = path_of(&obj) {
                    hints.set(path, crate::model::row_u32(start + i));
                }
                order.push(index);
                items.push(obj);
            }
        }
        self.items_changed(crate::model::row_u32(start), 0, crate::model::row_u32(n));
    }

    fn publish_minimal(
        &self,
        runs: &[(usize, usize)],
        fresh: Vec<(glib::Object, u32)>,
        moved: &[glib::Object],
        spec: &SortSpec,
    ) {
        let imp = self.imp();
        let selection = imp.selection.upgrade();
        // Moved rows lose their selection bit on removal; remember it.
        let moved_selected: HashSet<glib::Object> = match &selection {
            Some(sel) if !moved.is_empty() => {
                let items = imp.items.borrow();
                let moved: HashSet<&glib::Object> = moved.iter().collect();
                items
                    .iter()
                    .enumerate()
                    .filter(|(slot, obj)| {
                        moved.contains(obj) && sel.is_selected(crate::model::row_u32(*slot))
                    })
                    .map(|(_, obj)| obj.clone())
                    .collect()
            }
            _ => HashSet::new(),
        };
        if !moved.is_empty() {
            for f in imp.before.borrow().iter() {
                f();
            }
        }
        self.publish_removals(runs);
        // Gaps against the list without the new rows, ties by the full order.
        let mut placed: Vec<(usize, Key, bool, glib::Object, u32)> = {
            let items = imp.items.borrow();
            let order = imp.order.borrow();
            fresh
                .into_iter()
                .map(|(obj, index)| {
                    let (key, dir) = key_of(&obj, &spec.key);
                    let gap = gap_in(&items, &order, spec, &key, dir, index);
                    (gap, key, dir, obj, index)
                })
                .collect()
        };
        placed.sort_by(|a, b| {
            a.0.cmp(&b.0).then_with(|| {
                compare(
                    SortRef {
                        key: &a.1,
                        directory: a.2,
                        index: a.4,
                    },
                    SortRef {
                        key: &b.1,
                        directory: b.2,
                        index: b.4,
                    },
                    spec,
                )
            })
        });
        let gaps: Vec<usize> = placed.iter().map(|p| p.0).collect();
        let mut new_slots: Vec<(glib::Object, u32)> = Vec::new();
        for (pos, first, len) in insertion_runs(&gaps) {
            {
                let mut order = imp.order.borrow_mut();
                let mut items = imp.items.borrow_mut();
                let mut hints = imp.hints.borrow_mut();
                for (k, p) in placed[first..first + len].iter().enumerate() {
                    if let Some(path) = path_of(&p.3) {
                        hints.set(path, crate::model::row_u32(pos + k));
                    }
                    if moved_selected.contains(&p.3) {
                        new_slots.push((p.3.clone(), crate::model::row_u32(pos + k)));
                    }
                }
                order.splice(pos..pos, placed[first..first + len].iter().map(|p| p.4));
                items.splice(
                    pos..pos,
                    placed[first..first + len].iter().map(|p| p.3.clone()),
                );
                hints.shifted(len);
            }
            self.items_changed(crate::model::row_u32(pos), 0, crate::model::row_u32(len));
        }
        if let (Some(sel), false) = (&selection, new_slots.is_empty()) {
            let items = imp.items.borrow().clone();
            let bits = gtk4::Bitset::new_empty();
            for (slot, obj) in items.iter().enumerate() {
                if moved_selected.contains(obj) {
                    bits.add(crate::model::row_u32(slot));
                }
            }
            sel.set_selection(&bits, &bits);
        }
        if !moved.is_empty() {
            for f in imp.after.borrow().iter() {
                f();
            }
        }
    }

    fn publish_replacement(&self, gone: &[usize], fresh: Vec<(glib::Object, u32)>) {
        let _span = crate::perf::span("sort-membership-publish");
        let imp = self.imp();
        let selection = imp.selection.upgrade();
        let gone: HashSet<usize> = gone.iter().copied().collect();
        let old_len = imp.items.borrow().len();
        let selected: HashSet<glib::Object> = match &selection {
            Some(sel) => {
                let items = imp.items.borrow();
                let bits = sel.selection();
                (0..bits.size())
                    .map_while(|i| u32::try_from(i).ok())
                    .filter_map(|i| items.get(bits.nth(i) as usize).cloned())
                    .collect()
            }
            None => HashSet::new(),
        };
        {
            let mut order = imp.order.borrow_mut();
            let mut items = imp.items.borrow_mut();
            let mut slot = 0;
            order.retain(|_| {
                let keep = !gone.contains(&slot);
                slot += 1;
                keep
            });
            let mut slot = 0;
            items.retain(|_| {
                let keep = !gone.contains(&slot);
                slot += 1;
                keep
            });
            let mut fresh = fresh;
            fresh.sort_by_key(|f| f.1);
            for (obj, index) in fresh {
                order.push(index);
                items.push(obj);
            }
        }
        *imp.published.borrow_mut() = None;
        let retired = imp.hints.borrow_mut().take();
        if !retired.is_empty() {
            imp.retired_hints.borrow_mut().push(retired);
        }
        let n = imp.items.borrow().len();
        self.items_changed(0, crate::model::row_u32(old_len), crate::model::row_u32(n));
        if let Some(sel) = selection {
            if !selected.is_empty() {
                let bits = gtk4::Bitset::new_empty();
                for (slot, obj) in imp.items.borrow().iter().enumerate() {
                    if selected.contains(obj) {
                        bits.add(crate::model::row_u32(slot));
                    }
                }
                sel.set_selection(&bits, &gtk4::Bitset::new_range(0, crate::model::row_u32(n)));
            }
        }
    }

    pub fn set_streaming(&self, streaming: bool) {
        self.imp().streaming.set(streaming);
        self.imp().stream_sort_at.set(0);
        if !streaming {
            self.resort();
        }
    }

    /// Ends streaming without its own re-sort, for a sort that is configured
    /// next: rows arriving later are placed one by one, not batched until
    /// the row count doubles.
    pub fn stop_streaming(&self) {
        if self.imp().streaming.replace(false) {
            tracing::debug!("sort: streaming ended for a sorted hit list");
        }
        self.imp().stream_sort_at.set(0);
    }

    pub fn configure(&self, key: &str, descending: bool, folders_first: bool) {
        self.imp().stream_sort_at.set(0);
        *self.imp().requested.borrow_mut() = SortSpec {
            key: key.to_owned(),
            descending,
            folders_first,
        };
        self.resort();
    }

    pub fn resort(&self) {
        let imp = self.imp();
        if imp.streaming.get() {
            let count = imp.items.borrow().len();
            if count < imp.stream_sort_at.get() {
                return;
            }
            imp.stream_sort_at.set(count.saturating_mul(2).max(512));
        }
        let generation = imp.generation.get().wrapping_add(1);
        imp.generation.set(generation);
        if let Some(id) = imp.effect.take() {
            crate::SCHEDULER.cancel(id);
        }
        imp.pending.set(true);
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            glib::timeout_future(Duration::from_millis(1)).await;
            let Some(model) = weak.upgrade() else { return };
            if model.imp().generation.get() != generation {
                return;
            }
            // Changes from here on are not in the snapshot's keys.
            model.imp().touched.borrow_mut().clear();
            let snapshot = Snapshot {
                items: model.imp().items.borrow().clone(),
                order: model.imp().order.borrow().clone(),
                epoch: model.imp().epoch.get(),
                spec: model.imp().requested.borrow().clone(),
            };
            drop(model);
            let count = snapshot.items.len();
            let mut records: Vec<Record> = Vec::with_capacity(count);
            let extract_wall = Instant::now();
            let mut extract_busy = Duration::ZERO;
            let mut slices = 0usize;
            while records.len() < count {
                let Some(model) = weak.upgrade() else {
                    retire(records);
                    return;
                };
                if model.imp().generation.get() != generation {
                    retire(records);
                    return;
                }
                let started = Instant::now();
                while records.len() < count {
                    let slot = records.len();
                    let obj = &snapshot.items[slot];
                    let (key, directory) = key_of(obj, &snapshot.spec.key);
                    records.push(Record {
                        key,
                        directory,
                        index: snapshot.order[slot],
                        path: path_of(obj).unwrap_or_default(),
                    });
                    if started.elapsed() >= Duration::from_millis(2) {
                        break;
                    }
                }
                extract_busy += started.elapsed();
                slices += 1;
                drop(model);
                if records.len() < count {
                    glib::timeout_future(Duration::from_millis(1)).await;
                }
            }
            crate::perf::record("sort-extract-busy", extract_busy, Some(records.len()));
            crate::perf::record("sort-extract-wall", extract_wall.elapsed(), Some(slices));
            let Some(model) = weak.upgrade() else {
                retire(records);
                return;
            };
            if model.imp().generation.get() != generation {
                retire(records);
                return;
            }
            let (tx, rx) = async_channel::bounded(1);
            let id = crate::SCHEDULER.next_id();
            model.imp().effect.set(Some(id));
            let retired = model.imp().retired_hints.take();
            let window = model.imp().window.get();
            if let Some(window) = window {
                crate::window::arm_effect_row(window, id, crate::core::effect::EffectKind::Listing);
            }
            let spec = snapshot.spec.clone();
            crate::SCHEDULER.submit(
                EffectMeta {
                    id,
                    class: EffectClass::Read,
                    priority: Priority::Interactive,
                    deadline: Some(Duration::from_secs(30)),
                    label: crate::strings::MSG_SORTING_FILES.into(),
                    window,
                },
                async move {
                    drop(retired);
                    let sort_started = Instant::now();
                    let perm = sort_records(&records, &spec).await;
                    crate::perf::record("sort-worker", sort_started.elapsed(), Some(perm.len()));
                    let mut hints = HashMap::with_capacity(perm.len());
                    for (slot, &record) in perm.iter().enumerate() {
                        if let Some(r) = records.get_mut(record as usize) {
                            hints.insert(std::mem::take(&mut r.path), crate::model::row_u32(slot));
                        }
                        if slot % 2048 == 0 {
                            tokio::task::yield_now().await;
                        }
                    }
                    let _ = tx.send(Sorted { perm, hints }).await;
                    EffectState::Done(EffectOutcome::Unit)
                },
            );
            drop(model);
            let result = rx.recv().await;
            loop {
                let Some(model) = weak.upgrade() else {
                    retire(result);
                    return;
                };
                if model.imp().generation.get() != generation {
                    retire(result);
                    return;
                }
                model.imp().effect.set(None);
                if model.ready() {
                    model.imp().pending.set(false);
                    match result {
                        Ok(sorted) => model.apply(snapshot, sorted),
                        Err(_) => {
                            if let Some(f) = model.imp().failed.borrow().as_ref() {
                                f();
                            }
                        }
                    }
                    break;
                }
                // Do not recycle an inline editor while its user is typing.
                drop(model);
                glib::timeout_future(Duration::from_millis(50)).await;
            }
        });
    }

    fn apply(&self, snapshot: Snapshot, sorted: Sorted) {
        let started = Instant::now();
        let imp = self.imp();
        let Sorted { perm, hints } = sorted;
        let mut new_items: Vec<glib::Object> = Vec::with_capacity(perm.len());
        let mut new_order: Vec<u32> = Vec::with_capacity(perm.len());
        for &slot in &perm {
            if let (Some(obj), Some(&index)) = (
                snapshot.items.get(slot as usize),
                snapshot.order.get(slot as usize),
            ) {
                new_items.push(obj.clone());
                new_order.push(index);
            }
        }
        let mut drift = 0usize;
        if imp.epoch.get() != snapshot.epoch {
            let current: HashMap<glib::Object, u32> = {
                let items = imp.items.borrow();
                let order = imp.order.borrow();
                items.iter().cloned().zip(order.iter().copied()).collect()
            };
            let touched = std::mem::take(&mut *imp.touched.borrow_mut());
            let before = new_items.len();
            let mut kept_items = Vec::with_capacity(before);
            let mut kept_order = Vec::with_capacity(before);
            for obj in new_items {
                if touched.contains(&obj) {
                    continue;
                }
                if let Some(&index) = current.get(&obj) {
                    kept_items.push(obj);
                    kept_order.push(index);
                }
            }
            drift += before - kept_items.len();
            let in_snapshot: HashSet<&glib::Object> = snapshot.items.iter().collect();
            let mut arrived: Vec<(glib::Object, u32)> = current
                .iter()
                .filter(|(obj, _)| !in_snapshot.contains(obj) || touched.contains(*obj))
                .map(|(obj, &index)| (obj.clone(), index))
                .collect();
            if arrived.len() > crate::tuning::listing::SORT_DELTA_ROWS {
                self.resort();
                return;
            }
            arrived.sort_by_key(|a| a.1);
            for (obj, index) in arrived {
                let (key, dir) = key_of(&obj, &snapshot.spec.key);
                let gap = gap_in(&kept_items, &kept_order, &snapshot.spec, &key, dir, index);
                kept_items.insert(gap, obj);
                kept_order.insert(gap, index);
                drift += 1;
            }
            new_items = kept_items;
            new_order = kept_order;
        }
        let mut hint_index = HintIndex::from_map(hints);
        hint_index.shifted(drift);
        let old_hints = std::mem::replace(&mut *imp.hints.borrow_mut(), hint_index).take();
        if !old_hints.is_empty() {
            imp.retired_hints.borrow_mut().push(old_hints);
        }
        *imp.published.borrow_mut() = Some(snapshot.spec);
        if *imp.items.borrow() == new_items {
            *imp.order.borrow_mut() = new_order;
            tracing::debug!(target: "drake::perf", rows = new_items.len() as u64, "perf: sort unchanged, not published");
            return;
        }
        let mut span = crate::perf::span("sort-apply");
        span.count(new_items.len());
        for f in imp.before.borrow().iter() {
            f();
        }
        let selection = imp.selection.upgrade();
        let n = crate::model::row_u32(new_items.len());
        let selected = gtk4::Bitset::new_empty();
        if let Some(sel) = &selection {
            let bits = sel.selection();
            if bits.size() == u64::from(n) && n == crate::model::row_u32(imp.items.borrow().len()) {
                selected.add_range(0, n);
            } else if bits.size() > 0 {
                let items = imp.items.borrow();
                let chosen: HashSet<&glib::Object> = (0..bits.size())
                    .map_while(|i| u32::try_from(i).ok())
                    .filter_map(|i| items.get(bits.nth(i) as usize))
                    .collect();
                for (slot, obj) in new_items.iter().enumerate() {
                    if chosen.contains(obj) {
                        selected.add(crate::model::row_u32(slot));
                    }
                }
            }
        }
        let old = crate::model::row_u32(imp.items.borrow().len());
        *imp.order.borrow_mut() = new_order;
        *imp.items.borrow_mut() = new_items;
        let publish = Instant::now();
        self.items_changed(0, old, n);
        if let Some(sel) = selection {
            sel.set_selection(&selected, &gtk4::Bitset::new_range(0, n));
        }
        tracing::debug!(
            rows = n,
            prepare_us =
                u64::try_from(publish.duration_since(started).as_micros()).unwrap_or(u64::MAX),
            publish_us = u64::try_from(publish.elapsed().as_micros()).unwrap_or(u64::MAX),
            "sort: applied permutation"
        );
        for f in imp.after.borrow().iter() {
            f();
        }
    }
}

fn retire_rows(rows: Vec<glib::Object>) {
    glib::spawn_future_local(async move {
        let mut rows = rows.into_iter().peekable();
        while rows.peek().is_some() {
            let started = Instant::now();
            for row in rows.by_ref() {
                drop(row);
                if started.elapsed() >= Duration::from_millis(2) {
                    break;
                }
            }
            if rows.peek().is_some() {
                glib::timeout_future_with_priority(glib::Priority::LOW, Duration::from_millis(1))
                    .await;
            }
        }
    });
}

fn retire(value: impl Send + 'static) {
    crate::SCHEDULER.submit(
        EffectMeta {
            id: crate::SCHEDULER.next_id(),
            class: EffectClass::Read,
            priority: Priority::Background,
            deadline: None,
            label: "Releasing sort snapshot".into(),
            window: None,
        },
        async move {
            drop(value);
            EffectState::Done(EffectOutcome::Unit)
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires GTK display; run with --ignored --test-threads=1"]
    fn async_sort_integration() {
        gtk4::init().expect("GTK display");
        let source = gio::ListStore::new::<FileEntry>();
        let count: u32 = std::env::var("DRAKE_SORT_ROWS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(50_000);
        let entries: Vec<_> = (0..count)
            .rev()
            .map(|i| {
                let entry = FileEntry::new(
                    &std::path::PathBuf::from(format!("/fixture/file{i}")),
                    crate::core::effect::DType::File,
                );
                entry.set_meta(u64::from(i), i64::from(i));
                entry
            })
            .collect();
        source.splice(0, 0, &entries);
        let model = SortedModel::new(&source);
        let selection = gtk4::MultiSelection::new(Some(model.clone()));
        model.set_selection(&selection);
        let wait = || {
            let ctx = glib::MainContext::default();
            let started = Instant::now();
            let mut worst = Duration::ZERO;
            while model.pending() {
                assert!(
                    started.elapsed() < Duration::from_secs(20),
                    "sort timed out"
                );
                let tick = Instant::now();
                ctx.iteration(false);
                worst = worst.max(tick.elapsed());
                if !ctx.pending() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            eprintln!(
                "sort {count}: elapsed={:?}, worst main-loop turn={worst:?}",
                started.elapsed()
            );
        };
        model.configure("name", false, true);
        selection.select_item(17, true);
        let selected = selection.item(17).unwrap();
        wait();
        assert_eq!(
            model.item(0).and_downcast::<FileEntry>().unwrap().name(),
            "file0"
        );
        assert_eq!(
            selection.item(selection.selection().nth(0)).unwrap(),
            selected
        );
        model.configure("size", true, true);
        let deadline = Instant::now();
        while model.imp().effect.get().is_none() {
            assert!(deadline.elapsed() < Duration::from_secs(20));
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        model.configure("name", true, true);
        selection.select_item(123, true);
        let selected = selection.item(123).unwrap();
        wait();
        assert_eq!(
            model.item(0).and_downcast::<FileEntry>().unwrap().name(),
            format!("file{}", count - 1)
        );
        assert_eq!(
            selection.item(selection.selection().nth(0)).unwrap(),
            selected
        );
        model.set_reorder_ready(|| false);
        model.configure("name", false, false);
        let replacement = FileEntry::new(
            std::path::Path::new("/new/only"),
            crate::core::effect::DType::File,
        );
        let until = Instant::now();
        while until.elapsed() < Duration::from_millis(200) {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(model.pending());
        assert_eq!(
            model.item(0).and_downcast::<FileEntry>().unwrap().name(),
            format!("file{}", count - 1)
        );
        source.splice(0, source.n_items(), std::slice::from_ref(&replacement));
        model.set_reorder_ready(|| true);
        wait();
        assert_eq!(model.n_items(), 1);
        assert_eq!(model.item(0).unwrap(), replacement);
        selection.select_item(0, true);
        let added = FileEntry::new(
            std::path::Path::new("/new/another"),
            crate::core::effect::DType::File,
        );
        source.insert(0, &added);
        wait();
        assert_eq!(
            selection.item(selection.selection().nth(0)).unwrap(),
            replacement
        );
        source.remove(0);
        wait();
        assert_eq!(
            selection.item(selection.selection().nth(0)).unwrap(),
            replacement
        );
    }

    fn assert_sorted(model: &SortedModel) {
        let spec = model.imp().published.borrow().clone().expect("published");
        let items = model.imp().items.borrow();
        let order = model.imp().order.borrow();
        for i in 1..items.len() {
            let (ka, da) = key_of(&items[i - 1], &spec.key);
            let (kb, db) = key_of(&items[i], &spec.key);
            assert!(
                compare(
                    SortRef {
                        key: &ka,
                        directory: da,
                        index: order[i - 1]
                    },
                    SortRef {
                        key: &kb,
                        directory: db,
                        index: order[i]
                    },
                    &spec
                )
                .is_lt(),
                "out of order at {i}"
            );
        }
    }

    fn selected_objects(selection: &gtk4::MultiSelection) -> Vec<glib::Object> {
        let bits = selection.selection();
        let mut v: Vec<glib::Object> = (0..bits.size())
            .filter_map(|i| selection.item(bits.nth(u32::try_from(i).unwrap())))
            .collect();
        v.sort_by_key(|o| o.as_ptr() as usize);
        v
    }

    #[test]
    #[ignore = "requires GTK display; run with --ignored --test-threads=1"]
    fn incremental_changes_integration() {
        gtk4::init().expect("GTK display");
        let count: u32 = std::env::var("DRAKE_SORT_ROWS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(50_000);
        let entry = |name: String, size: u64| {
            let e = FileEntry::new(
                &std::path::PathBuf::from(format!("/fixture/{name}")),
                crate::core::effect::DType::File,
            );
            e.set_meta(size, i64::try_from(size).unwrap());
            e
        };
        let source = gio::ListStore::new::<FileEntry>();
        let entries: Vec<_> = (0..count)
            .map(|i| entry(format!("file{i}"), u64::from(i) * 2))
            .collect();
        source.splice(0, 0, &entries);
        let model = SortedModel::new(&source);
        let selection = gtk4::MultiSelection::new(Some(model.clone()));
        model.set_selection(&selection);
        let ctx = glib::MainContext::default();
        let wait = || {
            let started = Instant::now();
            while model.pending() {
                assert!(
                    started.elapsed() < Duration::from_secs(20),
                    "sort timed out"
                );
                ctx.iteration(false);
                if !ctx.pending() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        };
        model.configure("size", true, true);
        wait();
        assert_sorted(&model);
        for slot in [5, 10, 20] {
            selection.select_item(slot, false);
        }
        let selected = selected_objects(&selection);
        assert_eq!(selected.len(), 3);
        let signals: std::rc::Rc<RefCell<Vec<(u32, u32, u32)>>> = std::rc::Rc::default();
        {
            let signals = signals.clone();
            model.connect_items_changed(move |_, p, r, a| signals.borrow_mut().push((p, r, a)));
        }
        let timed = |label: &str, f: &dyn Fn()| {
            let t = Instant::now();
            f();
            eprintln!("{label} {count}: {:?}", t.elapsed());
        };

        let big = entry("big".into(), u64::from(count) * 2 + 1);
        timed("append", &|| source.append(&big));
        assert_eq!(*signals.borrow(), vec![(0, 0, 1)]);
        assert!(!model.pending());
        assert_eq!(model.item(0).unwrap(), big.clone().upcast::<glib::Object>());
        assert_eq!(selected_objects(&selection), selected);
        assert_sorted(&model);

        signals.borrow_mut().clear();
        let mid = entry("mid".into(), u64::from(count) + 1);
        source.insert(0, &mid);
        assert_eq!(signals.borrow().len(), 1);
        assert_eq!(signals.borrow()[0].1, 0);
        assert_sorted(&model);
        assert_eq!(selected_objects(&selection), selected);

        signals.borrow_mut().clear();
        let victim = selected[0].clone();
        let pos = source.find(&victim).expect("in source");
        timed("remove", &|| source.remove(pos));
        let other = source.find(&mid).expect("in source");
        source.remove(other);
        assert_eq!(
            signals
                .borrow()
                .iter()
                .filter(|s| s.1 == 1 && s.2 == 0)
                .count(),
            2
        );
        assert_eq!(signals.borrow().len(), 2);
        let mut rest = selected[1..].to_vec();
        rest.sort_by_key(|o| o.as_ptr() as usize);
        assert_eq!(selected_objects(&selection), rest);
        assert_sorted(&model);

        signals.borrow_mut().clear();
        let mover = rest[0].clone();
        mover
            .downcast_ref::<FileEntry>()
            .unwrap()
            .set_meta(u64::from(count) * 4, 0);
        let pos = source.find(&mover).expect("in source");
        timed("move", &|| source.items_changed(pos, 1, 1));
        assert_eq!(signals.borrow().len(), 2, "{:?}", signals.borrow());
        assert_eq!(model.item(0).unwrap(), mover);
        assert_eq!(selected_objects(&selection), rest);
        assert_sorted(&model);

        model.configure("name", false, true);
        let late = entry("file25000x".into(), 7);
        source.append(&late);
        wait();
        assert_sorted(&model);
        assert!(model
            .position_of(std::path::Path::new("/fixture/file25000x"))
            .is_some());

        model.configure("size", true, true);
        let started = Instant::now();
        while model.imp().effect.get().is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "sort never reached its worker"
            );
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        let changing: FileEntry = model.item(100).and_downcast().unwrap();
        changing.set_meta(u64::from(count) * 8, 0);
        let pos = source.find(&changing).expect("in source");
        source.items_changed(pos, 1, 1);
        wait();
        assert_sorted(&model);
        assert_eq!(
            model.item(0).unwrap(),
            changing.clone().upcast::<glib::Object>()
        );

        model.set_reorder_ready(|| false);
        model.configure("size", false, true);
        let until = Instant::now();
        while until.elapsed() < Duration::from_millis(200) {
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(model.pending());
        let during = entry("during".into(), 3);
        source.append(&during);
        model.set_reorder_ready(|| true);
        wait();
        assert_sorted(&model);
        assert_eq!(model.n_items(), source.n_items());
        for slot in (0..model.n_items()).step_by(997) {
            let e = model.item(slot).and_downcast::<FileEntry>().unwrap();
            assert_eq!(model.position_of(&e.path()), Some(slot));
        }

        model.configure("name", true, true);
        model.set_streaming(true);
        source.remove_all();
        assert_eq!(model.n_items(), 0);
        assert_eq!(selection.selection().size(), 0);
        assert!(model
            .position_of(std::path::Path::new("/fixture/during"))
            .is_none());
        for batch in entries.chunks(1024).take(8) {
            source.splice(source.n_items(), 0, batch);
            ctx.iteration(false);
        }
        model.set_streaming(false);
        wait();
        assert_sorted(&model);
        assert_eq!(model.n_items(), source.n_items());
    }

    /// A sorted hit list: a column chosen while rows stream in. More rows
    /// than the delta budget arrive while the sort runs, then more in small
    /// batches; with streaming ended they all end up in place. Under
    /// streaming the re-sort these arrivals need waits for the row count to
    /// double, and the list stays unsorted meanwhile.
    #[test]
    #[ignore = "requires GTK display; run with --ignored --test-threads=1"]
    fn a_sort_chosen_while_rows_stream_places_later_rows() {
        gtk4::init().expect("GTK display");
        let source = gio::ListStore::new::<FileEntry>();
        let entries: Vec<_> = (0..1900u64)
            .map(|i| {
                let e = FileEntry::new(
                    &std::path::PathBuf::from(format!("/fixture/hit{i}")),
                    crate::core::effect::DType::File,
                );
                // Sizes disagree with the arrival order.
                e.set_meta((i * 7919) % 1901, 0);
                e
            })
            .collect();
        let model = SortedModel::new(&source);
        let selection = gtk4::MultiSelection::new(Some(model.clone()));
        model.set_selection(&selection);
        let ctx = glib::MainContext::default();
        let settle = || {
            let started = Instant::now();
            while model.pending() || ctx.pending() {
                assert!(
                    started.elapsed() < Duration::from_secs(20),
                    "sort timed out"
                );
                ctx.iteration(false);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        model.set_streaming(true);
        source.splice(0, 0, &entries[..1000]);
        settle();
        model.stop_streaming();
        model.configure("size", false, false);
        // Rows that arrive once the sort has taken its snapshot.
        let started = Instant::now();
        while model.imp().effect.get().is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "sort never started"
            );
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        source.splice(source.n_items(), 0, &entries[1000..1600]);
        settle();
        for batch in entries[1600..].chunks(100) {
            source.splice(source.n_items(), 0, batch);
            ctx.iteration(false);
        }
        settle();
        assert_eq!(model.n_items(), 1900);
        assert_sorted(&model);
    }
}
