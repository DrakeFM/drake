use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Key {
    Text(String),
    Size(u64),
    Time(i64),
    Info(crate::model::file_info::InfoKey),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SortSpec {
    pub key: String,
    pub descending: bool,
    pub folders_first: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub key: Key,
    pub directory: bool,
    pub index: u32,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SortRef<'a> {
    pub key: &'a Key,
    pub directory: bool,
    pub index: u32,
}

impl Record {
    pub(crate) fn as_ref(&self) -> SortRef<'_> {
        SortRef {
            key: &self.key,
            directory: self.directory,
            index: self.index,
        }
    }
}

pub(crate) fn compare(a: SortRef<'_>, b: SortRef<'_>, spec: &SortSpec) -> Ordering {
    let group = if spec.folders_first {
        b.directory.cmp(&a.directory)
    } else {
        Ordering::Equal
    };
    group
        .then_with(|| {
            if spec.descending {
                b.key.cmp(a.key)
            } else {
                a.key.cmp(b.key)
            }
        })
        .then_with(|| a.index.cmp(&b.index))
}

pub(crate) async fn sort_records(records: &[Record], spec: &SortSpec) -> Vec<u32> {
    let count = crate::model::row_u32(records.len());
    let n = count as usize;
    let mut order: Vec<u32> = (0..count).collect();
    let mut scratch = vec![0; n];
    let less_or_equal = |a: u32, b: u32| {
        !compare(
            records[a as usize].as_ref(),
            records[b as usize].as_ref(),
            spec,
        )
        .is_gt()
    };
    let mut width = 1;
    let mut work = 0;
    while width < n {
        for start in (0..n).step_by(width * 2) {
            let middle = (start + width).min(n);
            let end = (middle + width).min(n);
            let (mut a, mut b) = (start, middle);
            for slot in &mut scratch[start..end] {
                if a < middle && (b == end || less_or_equal(order[a], order[b])) {
                    *slot = order[a];
                    a += 1;
                } else {
                    *slot = order[b];
                    b += 1;
                }
                work += 1;
                if work == 2048 {
                    tokio::task::yield_now().await;
                    work = 0;
                }
            }
        }
        std::mem::swap(&mut order, &mut scratch);
        width *= 2;
    }
    order
}

pub(crate) fn insertion_gap(len: usize, mut before: impl FnMut(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, len);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if before(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

// Reverse order keeps earlier removal indices valid.
pub(crate) fn removal_runs(slots: &[usize]) -> Vec<(usize, usize)> {
    let mut sorted = slots.to_vec();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    sorted.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for slot in sorted {
        match runs.last_mut() {
            Some((start, len)) if *start == slot + 1 => {
                *start = slot;
                *len += 1;
            }
            _ => runs.push((slot, 1)),
        }
    }
    runs
}

pub(crate) fn insertion_runs(gaps: &[usize]) -> Vec<(usize, usize, usize)> {
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    for (i, &gap) in gaps.iter().enumerate() {
        match runs.last_mut() {
            Some((pos, first, len)) if *pos - *first == gap && *first + *len == i => *len += 1,
            _ => runs.push((gap + i, i, 1)),
        }
    }
    runs
}

#[derive(Default)]
pub(crate) struct HintIndex {
    map: HashMap<PathBuf, u32>,
    drift: u32,
}

impl HintIndex {
    pub(crate) fn from_map(map: HashMap<PathBuf, u32>) -> Self {
        Self { map, drift: 0 }
    }

    pub(crate) fn drift(&self) -> u32 {
        self.drift
    }

    pub(crate) fn shifted(&mut self, n: usize) {
        self.drift = self
            .drift
            .saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
    }

    pub(crate) fn set(&mut self, path: PathBuf, slot: u32) {
        self.map.insert(path, slot);
    }

    pub(crate) fn forget(&mut self, path: &Path) {
        self.map.remove(path);
    }

    pub(crate) fn take(&mut self) -> HashMap<PathBuf, u32> {
        self.drift = 0;
        std::mem::take(&mut self.map)
    }

    pub(crate) fn lookup(
        &self,
        path: &Path,
        len: usize,
        max_probe: u32,
        is_at: impl Fn(usize) -> bool,
    ) -> Option<u32> {
        let row = crate::model::row_u32;
        if let Some(&hinted) = self.map.get(path) {
            let hint = hinted as usize;
            if hint < len && is_at(hint) {
                return Some(hinted);
            }
            let radius = self.drift.min(max_probe) as usize;
            for d in 1..=radius {
                if let Some(slot) = hint.checked_sub(d).filter(|&s| s < len && is_at(s)) {
                    return Some(row(slot));
                }
                if hint + d < len && is_at(hint + d) {
                    return Some(row(hint + d));
                }
            }
        }
        (0..len).find(|&slot| is_at(slot)).map(row)
    }
}

#[cfg(test)]
// Fixtures hold at most a few hundred records, far inside `u32`.
#[allow(clippy::cast_possible_truncation)]
mod tests {
    use super::*;

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
    }

    fn specs() -> Vec<SortSpec> {
        let mut out = Vec::new();
        for key in ["name", "size"] {
            for descending in [false, true] {
                for folders_first in [false, true] {
                    out.push(SortSpec {
                        key: key.into(),
                        descending,
                        folders_first,
                    });
                }
            }
        }
        out
    }

    fn records(rng: &mut Lcg, n: usize, key: &str) -> Vec<Record> {
        (0..n)
            .map(|i| Record {
                key: if key == "size" {
                    Key::Size(rng.below(7) as u64)
                } else {
                    Key::Text(["", "a", "b", "b2", "c"][rng.below(5)].to_string())
                },
                directory: rng.below(4) == 0,
                index: i as u32,
                path: PathBuf::from(format!("/r/{i}")),
            })
            .collect()
    }

    fn reference(records: &[Record], ids: &[u32], spec: &SortSpec) -> Vec<u32> {
        let mut v = ids.to_vec();
        v.sort_by(|&a, &b| {
            compare(
                records[a as usize].as_ref(),
                records[b as usize].as_ref(),
                spec,
            )
        });
        v
    }

    fn insert_all(
        list: &mut Vec<u32>,
        fresh: &[u32],
        records: &[Record],
        spec: &SortSpec,
    ) -> Vec<(usize, usize, usize)> {
        let at = |id: u32| records[id as usize].as_ref();
        let mut placed: Vec<(usize, u32)> = fresh
            .iter()
            .map(|&id| {
                (
                    insertion_gap(list.len(), |i| compare(at(list[i]), at(id), spec).is_lt()),
                    id,
                )
            })
            .collect();
        placed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| compare(at(a.1), at(b.1), spec)));
        let gaps: Vec<usize> = placed.iter().map(|p| p.0).collect();
        let runs = insertion_runs(&gaps);
        for &(pos, first, len) in &runs {
            assert!(pos <= list.len(), "insert out of bounds");
            let ids: Vec<u32> = placed[first..first + len].iter().map(|p| p.1).collect();
            list.splice(pos..pos, ids);
        }
        runs
    }

    #[test]
    fn merge_sort_equals_the_reference_order() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut rng = Lcg(1);
        for spec in specs() {
            for n in [0, 1, 2, 7, 64, 500] {
                let recs = records(&mut rng, n, &spec.key);
                let all: Vec<u32> = (0..n as u32).collect();
                assert_eq!(
                    rt.block_on(sort_records(&recs, &spec)),
                    reference(&recs, &all, &spec),
                    "{spec:?} n={n}"
                );
            }
        }
    }

    #[test]
    fn descending_keeps_directories_first_and_ties_in_model_order() {
        let recs: Vec<Record> = [(2, false), (1, true), (3, false), (3, false)]
            .iter()
            .enumerate()
            .map(|(i, &(size, directory))| Record {
                key: Key::Size(size),
                directory,
                index: i as u32,
                path: PathBuf::new(),
            })
            .collect();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let desc = SortSpec {
            key: "size".into(),
            descending: true,
            folders_first: true,
        };
        let asc = SortSpec {
            key: "size".into(),
            descending: false,
            folders_first: false,
        };
        assert_eq!(rt.block_on(sort_records(&recs, &desc)), vec![1, 2, 3, 0]);
        assert_eq!(rt.block_on(sort_records(&recs, &asc)), vec![1, 0, 2, 3]);
    }

    #[test]
    fn inserts_land_where_a_full_sort_puts_them() {
        let mut rng = Lcg(2);
        for spec in specs() {
            for _ in 0..40 {
                let n = 1 + rng.below(120);
                let recs = records(&mut rng, n, &spec.key);
                let mut ids: Vec<u32> = (0..n as u32).collect();
                for i in (1..ids.len()).rev() {
                    ids.swap(i, rng.below(i + 1));
                }
                let split = rng.below(n + 1);
                let mut list = reference(&recs, &ids[..split], &spec);
                let mut fresh = ids[split..].to_vec();
                if rng.below(2) == 0 {
                    for id in fresh.drain(..) {
                        insert_all(&mut list, &[id], &recs, &spec);
                    }
                } else {
                    insert_all(&mut list, &fresh, &recs, &spec);
                }
                assert_eq!(list, reference(&recs, &ids, &spec), "{spec:?}");
            }
        }
    }

    #[test]
    fn removals_keep_the_rest_in_order() {
        let mut rng = Lcg(3);
        for spec in specs() {
            for _ in 0..40 {
                let n = 1 + rng.below(120);
                let recs = records(&mut rng, n, &spec.key);
                let all: Vec<u32> = (0..n as u32).collect();
                let mut list = reference(&recs, &all, &spec);
                let slots: Vec<usize> = (0..rng.below(n + 1)).map(|_| rng.below(n)).collect();
                let runs = removal_runs(&slots);
                for &(start, len) in &runs {
                    assert!(start + len <= list.len(), "removal out of bounds");
                    list.drain(start..start + len);
                }
                let mut gone: Vec<usize> = slots.clone();
                gone.sort_unstable();
                gone.dedup();
                let kept: Vec<u32> = reference(&recs, &all, &spec)
                    .into_iter()
                    .enumerate()
                    .filter(|(slot, _)| gone.binary_search(slot).is_err())
                    .map(|(_, id)| id)
                    .collect();
                assert_eq!(list, kept);
                assert_eq!(list, reference(&recs, &kept, &spec));
            }
        }
    }

    #[test]
    fn a_changed_key_moves_its_row_into_place() {
        let mut rng = Lcg(4);
        for spec in specs() {
            for _ in 0..40 {
                let n = 2 + rng.below(100);
                let mut recs = records(&mut rng, n, &spec.key);
                let all: Vec<u32> = (0..n as u32).collect();
                let mut list = reference(&recs, &all, &spec);
                let changed: Vec<u32> = (0..=rng.below(5)).map(|_| rng.below(n) as u32).collect();
                let fresh_keys = records(&mut rng, n, &spec.key);
                for &id in &changed {
                    recs[id as usize].key = fresh_keys[id as usize].key.clone();
                }
                let slots: Vec<usize> = changed
                    .iter()
                    .map(|id| list.iter().position(|x| x == id).unwrap())
                    .collect();
                for (start, len) in removal_runs(&slots) {
                    list.drain(start..start + len);
                }
                let mut moved = changed.clone();
                moved.sort_unstable();
                moved.dedup();
                insert_all(&mut list, &moved, &recs, &spec);
                assert_eq!(list, reference(&recs, &all, &spec), "{spec:?}");
            }
        }
    }

    #[test]
    fn hint_lookup_is_exact_after_drift() {
        let mut rng = Lcg(5);
        let mut list: Vec<PathBuf> = (0..200).map(|i| PathBuf::from(format!("/p/{i}"))).collect();
        let mut hints = HintIndex::from_map(
            list.iter()
                .enumerate()
                .map(|(i, p)| (p.clone(), i as u32))
                .collect(),
        );
        for step in 0..300 {
            if rng.below(2) == 0 && !list.is_empty() {
                let slot = rng.below(list.len());
                let gone = list.remove(slot);
                hints.forget(&gone);
            } else {
                let slot = rng.below(list.len() + 1);
                let path = PathBuf::from(format!("/new/{step}"));
                list.insert(slot, path.clone());
                hints.set(path, slot as u32);
            }
            hints.shifted(1);
            for (slot, path) in list.iter().enumerate() {
                assert_eq!(
                    hints.lookup(path, list.len(), 8, |s| &list[s] == path),
                    Some(slot as u32)
                );
            }
            assert_eq!(
                hints.lookup(Path::new("/missing"), list.len(), 8, |s| list[s]
                    == Path::new("/missing")),
                None
            );
        }
    }

    #[test]
    fn runs_group_adjacent_slots_and_gaps() {
        assert_eq!(
            removal_runs(&[5, 3, 4, 9, 9, 0]),
            vec![(9, 1), (3, 3), (0, 1)]
        );
        assert_eq!(removal_runs(&[]), vec![]);
        assert_eq!(
            insertion_runs(&[0, 0, 2, 2, 2, 7]),
            vec![(0, 0, 2), (4, 2, 3), (12, 5, 1)]
        );
        assert_eq!(insertion_gap(0, |_| unreachable!()), 0);
        assert_eq!(insertion_gap(5, |i| i < 3), 3);
    }
}
