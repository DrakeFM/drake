use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct MarkSet {
    next: u64,
    by_path: HashMap<PathBuf, u64>,
    order: BTreeMap<u64, PathBuf>,
}

impl MarkSet {
    pub fn from_paths(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut set = Self::default();
        for p in paths {
            set.insert(p);
        }
        set
    }

    pub fn insert(&mut self, path: PathBuf) -> bool {
        if self.by_path.contains_key(&path) {
            return false;
        }
        let seq = self.next;
        self.next = self.next.saturating_add(1);
        self.order.insert(seq, path.clone());
        self.by_path.insert(path, seq);
        true
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        match self.by_path.remove(path) {
            Some(seq) => {
                self.order.remove(&seq);
                true
            }
            None => false,
        }
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.by_path.contains_key(path)
    }

    pub fn len(&self) -> usize {
        self.by_path.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_path.is_empty()
    }

    pub fn clear(&mut self) {
        self.by_path.clear();
        self.order.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = &PathBuf> {
        self.order.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn marks_keep_their_order_and_their_place() {
        let mut m = MarkSet::from_paths([p("/r/b"), p("/r/a")]);
        assert!(m.insert(p("/r/c")));
        assert!(!m.insert(p("/r/b")), "already marked: its place is kept");
        assert_eq!(
            m.iter().cloned().collect::<Vec<_>>(),
            [p("/r/b"), p("/r/a"), p("/r/c")]
        );
        assert!(m.remove(Path::new("/r/a")));
        assert!(!m.remove(Path::new("/r/a")));
        assert!(m.insert(p("/r/a")), "marked again: at the end");
        assert_eq!(
            m.iter().cloned().collect::<Vec<_>>(),
            [p("/r/b"), p("/r/c"), p("/r/a")]
        );
        assert_eq!(m.len(), 3);
        assert!(m.contains(Path::new("/r/c")));
        m.clear();
        assert!(m.is_empty() && m.iter().next().is_none());
    }
}
