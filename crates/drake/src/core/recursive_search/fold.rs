use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::core::EditRef;

pub fn covers(changed: &Path, row: &Path) -> bool {
    row.starts_with(changed)
}

pub fn remap(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

pub fn insert_position(len: usize, rank: u32, rank_at: impl Fn(usize) -> u32) -> usize {
    let (mut lo, mut hi) = (0, len);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if rank_at(mid) <= rank {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

#[derive(Debug, Clone)]
pub struct Gone<T> {
    pub rank: u32,
    pub path: PathBuf,
    pub item: T,
}

// Callers hold default-hashed sets; a hasher parameter would only widen the window code's signature.
#[allow(clippy::implicit_hasher)]
pub fn covered_by(paths: &std::collections::HashSet<PathBuf>, row: &Path) -> bool {
    row.ancestors().any(|a| paths.contains(a))
}

#[derive(Debug, Clone)]
pub struct Tombstones<T> {
    by_edit: HashMap<EditRef, std::collections::BTreeMap<PathBuf, Gone<T>>>,
}

impl<T> Default for Tombstones<T> {
    fn default() -> Self {
        Self {
            by_edit: HashMap::new(),
        }
    }
}

impl<T> Tombstones<T> {
    pub fn bury(&mut self, edit: EditRef, gone: impl IntoIterator<Item = Gone<T>>) {
        let map = self.by_edit.entry(edit).or_default();
        for g in gone {
            map.insert(g.path.clone(), g);
        }
    }

    pub fn raise(&mut self, edit: EditRef, restored: &[(PathBuf, bool)]) -> Vec<Gone<T>> {
        let Some(map) = self.by_edit.get_mut(&edit) else {
            return Vec::new();
        };
        // Path ordering makes each complete subtree one contiguous range.
        let mut up = Vec::new();
        for (p, complete) in restored {
            if let Some(g) = map.remove(p) {
                up.push(g);
            }
            if *complete {
                let below: Vec<PathBuf> = map
                    .range::<Path, _>((
                        std::ops::Bound::Excluded(p.as_path()),
                        std::ops::Bound::Unbounded,
                    ))
                    .map(|(k, _)| k)
                    .take_while(|k| covers(p, k))
                    .cloned()
                    .collect();
                up.extend(below.iter().filter_map(|k| map.remove(k)));
            }
        }
        if map.is_empty() {
            self.by_edit.remove(&edit);
        }
        up.sort_by_key(|g| g.rank);
        up
    }

    pub fn remap(&mut self, from: &Path, to: &Path) {
        for map in self.by_edit.values_mut() {
            let keys: Vec<PathBuf> = map
                .range::<Path, _>((std::ops::Bound::Included(from), std::ops::Bound::Unbounded))
                .map(|(k, _)| k)
                .take_while(|k| covers(from, k))
                .cloned()
                .collect();
            for k in keys {
                if let (Some(mut g), Some(p)) = (map.remove(&k), remap(&k, from, to)) {
                    g.path.clone_from(&p);
                    map.insert(p, g);
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.by_edit
            .values()
            .map(std::collections::BTreeMap::len)
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.by_edit.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }
    const E1: EditRef = EditRef {
        window_id: 1,
        seq: 1,
    };
    const E2: EditRef = EditRef {
        window_id: 1,
        seq: 2,
    };

    fn gone(rank: u32, path: &str) -> Gone<()> {
        Gone {
            rank,
            path: p(path),
            item: (),
        }
    }

    #[test]
    fn a_change_covers_its_path_and_below_by_whole_components() {
        assert!(covers(Path::new("/a/b"), Path::new("/a/b")));
        assert!(covers(Path::new("/a/b"), Path::new("/a/b/c/d")));
        assert!(!covers(Path::new("/a/b"), Path::new("/a/bc")));
        assert_eq!(
            remap(Path::new("/a/b/c"), Path::new("/a/b"), Path::new("/a/x")),
            Some(p("/a/x/c"))
        );
        assert_eq!(
            remap(Path::new("/a/b"), Path::new("/a/b"), Path::new("/a/x")),
            Some(p("/a/x"))
        );
        assert_eq!(
            remap(Path::new("/a/bc"), Path::new("/a/b"), Path::new("/a/x")),
            None
        );
    }

    #[test]
    fn the_insert_position_keeps_rank_order() {
        let ranks = [1u32, 4, 7, 9];
        let at = |i: usize| ranks[i];
        assert_eq!(insert_position(4, 0, at), 0);
        assert_eq!(insert_position(4, 5, at), 2);
        assert_eq!(insert_position(4, 10, at), 4);
        assert_eq!(insert_position(0, 3, at), 0);
    }

    #[test]
    fn only_the_own_edit_and_confirmed_paths_come_back() {
        let mut t = Tombstones::default();
        t.bury(E1, [gone(5, "/r/d"), gone(6, "/r/d/x"), gone(2, "/r/a")]);
        t.bury(E2, [gone(3, "/r/b")]);
        assert!(t.raise(E2, &[(p("/r/a"), true)]).is_empty());
        let up: Vec<_> = t
            .raise(E1, &[(p("/r/d"), false)])
            .into_iter()
            .map(|g| g.path)
            .collect();
        assert_eq!(up, [p("/r/d")]);
        let up: Vec<_> = t
            .raise(E1, &[(p("/r/d/x"), false)])
            .into_iter()
            .map(|g| g.path)
            .collect();
        assert_eq!(up, [p("/r/d/x")]);
        let mut t = Tombstones::default();
        t.bury(E1, [gone(6, "/r/d/x"), gone(5, "/r/d")]);
        let up: Vec<_> = t
            .raise(E1, &[(p("/r/d"), true)])
            .into_iter()
            .map(|g| g.rank)
            .collect();
        assert_eq!(up, [5, 6]);
        assert!(t.is_empty());
    }

    #[test]
    fn a_rename_moves_buried_rows_below_it() {
        let mut t = Tombstones::default();
        t.bury(E1, [gone(1, "/r/old/a")]);
        t.remap(Path::new("/r/old"), Path::new("/r/new"));
        let up: Vec<_> = t
            .raise(E1, &[(p("/r/new/a"), false)])
            .into_iter()
            .map(|g| g.path)
            .collect();
        assert_eq!(up, [p("/r/new/a")]);
    }
}
