use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use uuid::Uuid;

fn overlaps(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

#[derive(Default)]
pub struct WriteLock {
    locked: Mutex<HashSet<PathBuf>>,
    by_job: Mutex<HashMap<Uuid, Vec<PathBuf>>>,
}

impl WriteLock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_blocked(&self, paths: &[PathBuf]) -> bool {
        let locked = self.locked.lock().unwrap();
        paths.iter().any(|p| locked.iter().any(|q| overlaps(p, q)))
    }

    pub fn try_register_job(&self, id: Uuid, paths: &[PathBuf]) -> bool {
        let mut locked = self.locked.lock().unwrap();
        if paths.iter().any(|p| locked.iter().any(|q| overlaps(p, q))) {
            return false;
        }
        for p in paths {
            locked.insert(p.clone());
        }
        self.by_job.lock().unwrap().insert(id, paths.to_vec());
        true
    }

    pub fn release_job(&self, id: Uuid) {
        let paths = self.by_job.lock().unwrap().remove(&id);
        if let Some(paths) = paths {
            let mut locked = self.locked.lock().unwrap();
            for p in &paths {
                locked.remove(p);
            }
        }
    }

    pub fn rekey(&self, from: Uuid, to: Uuid) {
        let mut by_job = self.by_job.lock().unwrap();
        if let Some(paths) = by_job.remove(&from) {
            // Merged, as in `rekey_paths`: replacing would orphan `to`'s paths in
            // `locked`, where no release could reach them.
            by_job.entry(to).or_default().extend(paths);
        }
    }

    pub fn rekey_paths(&self, from: Uuid, to: Uuid, keep: &[PathBuf]) {
        let mut by_job = self.by_job.lock().unwrap();
        let Some(paths) = by_job.get_mut(&from) else {
            return;
        };
        let mut moved = Vec::new();
        paths.retain(|p| {
            let hit = keep.contains(p);
            if hit {
                moved.push(p.clone());
            }
            !hit
        });
        if !moved.is_empty() {
            by_job.entry(to).or_default().extend(moved);
        }
    }

    pub fn try_guard(&self, paths: &[PathBuf]) -> WriteGuard<'_> {
        let mut locked = self.locked.lock().unwrap();
        let granted = !paths.iter().any(|p| locked.iter().any(|q| overlaps(p, q)));
        if granted {
            for p in paths {
                locked.insert(p.clone());
            }
        }
        drop(locked);
        WriteGuard {
            lock: self,
            paths: if granted { paths.to_vec() } else { Vec::new() },
            granted,
        }
    }
}

pub struct WriteGuard<'a> {
    lock: &'a WriteLock,
    paths: Vec<PathBuf>,
    granted: bool,
}

impl WriteGuard<'_> {
    pub fn granted(&self) -> bool {
        self.granted
    }
}

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        if self.paths.is_empty() {
            return;
        }
        let mut locked = self.lock.locked.lock().unwrap();
        for p in &self.paths {
            locked.remove(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rekey_onto_a_live_job_merges() {
        let lock = WriteLock::new();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let pa = vec![PathBuf::from("/w/a")];
        let pb = vec![PathBuf::from("/w/b")];
        assert!(lock.try_register_job(a, &pa));
        assert!(lock.try_register_job(b, &pb));
        lock.rekey(a, b);
        lock.release_job(b);
        assert!(!lock.is_blocked(&pa));
        assert!(!lock.is_blocked(&pb));
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn overlap_predicate() {
        assert!(overlaps(&p("/a/b"), &p("/a/b")));
        assert!(overlaps(&p("/a/b"), &p("/a")));
        assert!(overlaps(&p("/a"), &p("/a/b")));
        assert!(overlaps(&p("/a/b/c"), &p("/a")));
        assert!(!overlaps(&p("/a/b"), &p("/a/c")));
        assert!(!overlaps(&p("/a/b"), &p("/x")));
        // `starts_with` is component-wise, so /a/bc is NOT under /a/b
        assert!(!overlaps(&p("/a/bc"), &p("/a/b")));
    }

    #[test]
    fn rekey_paths_moves_only_the_kept_subset() {
        let wl = WriteLock::new();
        let (job, reaper, other) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        assert!(wl.try_register_job(job, &[p("/a/x"), p("/a/y"), p("/a/z")]));
        wl.rekey_paths(job, reaper, &[p("/a/y"), p("/not/held")]);
        wl.release_job(job);
        assert!(
            wl.try_register_job(other, &[p("/a/x")]),
            "a confirmed path is freed by the job's finish"
        );
        assert!(
            wl.is_blocked(&[p("/a/y")]),
            "the in-flight path stays with the reaper"
        );
        assert!(
            !wl.is_blocked(&[p("/not/held")]),
            "a path the job never held is not locked"
        );
        wl.release_job(reaper);
        assert!(!wl.is_blocked(&[p("/a/y")]));
        wl.rekey_paths(Uuid::from_u128(9), reaper, &[p("/a/x")]);
        wl.release_job(other);
        assert!(!wl.is_blocked(&[p("/a/x")]));
    }

    #[test]
    fn rekey_keeps_the_scope_locked_until_the_new_owner_releases() {
        let wl = WriteLock::new();
        let (job, reaper, other) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        assert!(wl.try_register_job(job, &[p("/a/b")]));
        wl.rekey(job, reaper);
        wl.release_job(job);
        assert!(
            !wl.try_register_job(other, &[p("/a/b/c")]),
            "still locked by the reaper"
        );
        wl.release_job(reaper);
        assert!(wl.try_register_job(other, &[p("/a/b/c")]));
        wl.rekey(Uuid::from_u128(9), reaper);
        assert!(!wl.is_blocked(&[p("/x")]));
    }

    #[test]
    fn job_register_blocks_overlap_and_releases() {
        let wl = WriteLock::new();
        let id1 = Uuid::from_u128(1);
        let id2 = Uuid::from_u128(2);

        assert!(wl.try_register_job(id1, &[p("/a/b")]));
        assert!(wl.is_blocked(&[p("/a/b/c")]));
        assert!(!wl.try_register_job(id2, &[p("/a/b/c")]));
        assert!(wl.try_register_job(id2, &[p("/x")]));

        wl.release_job(id1);
        assert!(!wl.is_blocked(&[p("/a/b/c")]));
        wl.release_job(id2);
        assert!(!wl.is_blocked(&[p("/x")]));
    }

    #[test]
    fn release_is_idempotent() {
        let wl = WriteLock::new();
        let id = Uuid::from_u128(1);
        assert!(wl.try_register_job(id, &[p("/a")]));
        wl.release_job(id);
        wl.release_job(id);
        assert!(!wl.is_blocked(&[p("/a")]));
    }

    #[test]
    fn guard_locks_and_releases_on_drop() {
        let wl = WriteLock::new();
        {
            let g = wl.try_guard(&[p("/a/b")]);
            assert!(g.granted());
            assert!(wl.is_blocked(&[p("/a/b")]));
            let g2 = wl.try_guard(&[p("/a")]);
            assert!(!g2.granted());
        }
        assert!(!wl.is_blocked(&[p("/a/b")]));
    }
}
