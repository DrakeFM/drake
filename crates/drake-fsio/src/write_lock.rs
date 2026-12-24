use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use uuid::Uuid;

fn overlaps(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// How an operation uses a path it claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    Read,
    Write,
}

/// An absolute path an operation reads or writes, captured when it starts.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Claim {
    pub path: PathBuf,
    pub access: Access,
}

impl Claim {
    pub fn read(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            access: Access::Read,
        }
    }

    pub fn write(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            access: Access::Write,
        }
    }

    /// Two claims conflict when their paths are equal or one lies under the
    /// other, unless both only read.
    pub fn clashes(&self, other: &Claim) -> bool {
        overlaps(&self.path, &other.path)
            && !(self.access == Access::Read && other.access == Access::Read)
    }
}

/// What a conflict names of the job holding the claims.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Holder {
    pub kind: String,
    pub label: String,
}

/// A running job's claim that an undo or redo would touch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub job: Uuid,
    pub kind: String,
    pub label: String,
    /// The path of the refused undo or redo.
    pub path: PathBuf,
    /// The running job's path it overlaps.
    pub claimed: PathBuf,
    pub claimed_access: Access,
}

#[derive(Default)]
struct Claims {
    holder: Holder,
    claims: Vec<Claim>,
}

/// Write admission for every job of the process, and the read and write
/// claims an undo or redo is checked against.
///
/// Admission (`try_register_job`, `try_register_claimed`, `try_guard`) checks
/// write paths against write paths only. `try_register_reversal` checks every
/// claim of the reversal against every claim of every other holder. Claims
/// are lexical: aliases (symlinked folders, bind mounts, hard links) and
/// other processes are not seen.
#[derive(Default)]
pub struct WriteLock {
    locked: Mutex<HashSet<PathBuf>>,
    by_job: Mutex<HashMap<Uuid, Vec<PathBuf>>>,
    claims: Mutex<HashMap<Uuid, Claims>>,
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
        self.try_register_claimed(id, paths, &[], Holder::default())
    }

    /// Admits job `id` when its `lock` paths overlap no locked path, as
    /// `try_register_job` does, and keeps `claims` (with `lock` as write
    /// claims) for the conflict check of undo and redo.
    pub fn try_register_claimed(
        &self,
        id: Uuid,
        lock: &[PathBuf],
        claims: &[Claim],
        holder: Holder,
    ) -> bool {
        let mut locked = self.locked.lock().unwrap();
        if lock.iter().any(|p| locked.iter().any(|q| overlaps(p, q))) {
            return false;
        }
        for p in lock {
            locked.insert(p.clone());
        }
        self.by_job.lock().unwrap().insert(id, lock.to_vec());
        // A set, not a scan: a transfer of thousands of sources claims each.
        let mut seen = HashSet::new();
        let all: Vec<Claim> = lock
            .iter()
            .cloned()
            .map(Claim::write)
            .chain(claims.iter().cloned())
            .filter(|c| seen.insert(c.clone()))
            .collect();
        self.store_claims(id, holder, all);
        true
    }

    /// Checks `claims` against every other holder's claims and, when none
    /// conflicts, registers them and locks their write paths, under one
    /// acquisition: no job can be admitted between the check and the
    /// registration.
    pub fn try_register_reversal(
        &self,
        id: Uuid,
        claims: &[Claim],
        holder: Holder,
    ) -> Result<(), Conflict> {
        let mut locked = self.locked.lock().unwrap();
        let mut by_job = self.by_job.lock().unwrap();
        let mut held = self.claims.lock().unwrap();
        if let Some(conflict) = first_conflict(&held, claims, Some(id)) {
            return Err(conflict);
        }
        let writes: Vec<PathBuf> = claims
            .iter()
            .filter(|c| c.access == Access::Write)
            .map(|c| c.path.clone())
            .collect();
        for p in &writes {
            locked.insert(p.clone());
        }
        by_job.insert(id, writes);
        if held.contains_key(&id) {
            tracing::warn!(%id, "write-lock: a reversal registers under an id that already holds claims");
        }
        held.insert(
            id,
            Claims {
                holder,
                claims: claims.to_vec(),
            },
        );
        Ok(())
    }

    /// The first registered claim, other than `except`'s, that one of
    /// `claims` conflicts with. Changes nothing: a later registration checks
    /// again.
    pub fn conflict(&self, claims: &[Claim], except: Option<Uuid>) -> Option<Conflict> {
        first_conflict(&self.claims.lock().unwrap(), claims, except)
    }

    fn store_claims(&self, id: Uuid, holder: Holder, claims: Vec<Claim>) {
        let mut held = self.claims.lock().unwrap();
        if held.contains_key(&id) {
            tracing::warn!(%id, "write-lock: a job registers under an id that already holds claims");
        }
        held.insert(id, Claims { holder, claims });
    }

    pub fn release_job(&self, id: Uuid) {
        let paths = self.by_job.lock().unwrap().remove(&id);
        if let Some(paths) = paths {
            let mut locked = self.locked.lock().unwrap();
            for p in &paths {
                locked.remove(p);
            }
        }
        self.claims.lock().unwrap().remove(&id);
    }

    pub fn rekey(&self, from: Uuid, to: Uuid) {
        let mut by_job = self.by_job.lock().unwrap();
        if let Some(paths) = by_job.remove(&from) {
            // Merged, as in `rekey_paths`: replacing would orphan `to`'s paths in
            // `locked`, where no release could reach them.
            by_job.entry(to).or_default().extend(paths);
        }
        drop(by_job);
        let mut held = self.claims.lock().unwrap();
        if let Some(moved) = held.remove(&from) {
            let entry = held.entry(to).or_insert_with(|| Claims {
                holder: moved.holder.clone(),
                claims: Vec::new(),
            });
            entry.claims.extend(moved.claims);
        }
    }

    /// Hands the paths of `keep` that `from` holds to `to`, with their claims
    /// of either access.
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
        drop(by_job);
        let mut held = self.claims.lock().unwrap();
        let Some(source) = held.get_mut(&from) else {
            return;
        };
        let holder = source.holder.clone();
        let mut taken = Vec::new();
        source.claims.retain(|c| {
            let hit = keep.contains(&c.path);
            if hit {
                taken.push(c.clone());
            }
            !hit
        });
        if !taken.is_empty() {
            held.entry(to)
                .or_insert_with(|| Claims {
                    holder,
                    claims: Vec::new(),
                })
                .claims
                .extend(taken);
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

fn first_conflict(
    held: &HashMap<Uuid, Claims>,
    claims: &[Claim],
    except: Option<Uuid>,
) -> Option<Conflict> {
    held.iter()
        .filter(|(job, _)| Some(**job) != except)
        .find_map(|(job, theirs)| {
            theirs.claims.iter().find_map(|their| {
                claims
                    .iter()
                    .find(|ours| ours.clashes(their))
                    .map(|ours| Conflict {
                        job: *job,
                        kind: theirs.holder.kind.clone(),
                        label: theirs.holder.label.clone(),
                        path: ours.path.clone(),
                        claimed: their.path.clone(),
                        claimed_access: their.access,
                    })
            })
        })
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

    fn job(lock: &WriteLock, id: u128, claims: &[Claim]) -> Uuid {
        let id = Uuid::from_u128(id);
        let writes: Vec<PathBuf> = claims
            .iter()
            .filter(|c| c.access == Access::Write)
            .map(|c| c.path.clone())
            .collect();
        let holder = Holder {
            kind: "copy".into(),
            label: format!("job {id}"),
        };
        assert!(lock.try_register_claimed(id, &writes, claims, holder));
        id
    }

    fn rename_undo(dir: &str, old: &str, new: &str) -> Vec<Claim> {
        vec![
            Claim::write(p(dir).join(old)),
            Claim::write(p(dir).join(new)),
        ]
    }

    #[test]
    fn a_running_copy_reading_b_refuses_the_undo_of_a_rename_to_b() {
        let lock = WriteLock::new();
        let copy = job(&lock, 1, &[Claim::read("/d/B"), Claim::write("/dst/B")]);
        let conflict = lock
            .try_register_reversal(
                Uuid::from_u128(9),
                &rename_undo("/d", "A", "B"),
                Holder::default(),
            )
            .expect_err("the copy reads B");
        assert_eq!(conflict.job, copy);
        assert_eq!(conflict.claimed, p("/d/B"));
        assert_eq!(conflict.path, p("/d/B"));
        assert_eq!(conflict.claimed_access, Access::Read);
        assert_eq!(conflict.label, format!("job {copy}"));
        assert!(
            !lock.is_blocked(&[p("/d/A")]),
            "a refusal registers nothing"
        );
    }

    #[test]
    fn disjoint_claims_register_and_lock_the_reversal_writes() {
        let lock = WriteLock::new();
        job(&lock, 1, &[Claim::read("/src/x"), Claim::write("/dst/x")]);
        let undo = Uuid::from_u128(9);
        assert!(lock
            .try_register_reversal(undo, &rename_undo("/d", "a", "b"), Holder::default())
            .is_ok());
        assert!(
            lock.is_blocked(&[p("/d/a")]),
            "forward jobs stay out of the reversal's paths"
        );
        lock.release_job(undo);
        assert!(!lock.is_blocked(&[p("/d/a")]));
        assert!(lock.conflict(&rename_undo("/d", "a", "b"), None).is_none());
    }

    #[test]
    fn ancestors_and_descendants_conflict_both_ways() {
        let lock = WriteLock::new();
        job(&lock, 1, &[Claim::write("/w/folder/inner/file")]);
        assert!(
            lock.conflict(&[Claim::write("/w/folder")], None).is_some(),
            "ancestor"
        );
        let lock = WriteLock::new();
        job(&lock, 1, &[Claim::write("/w/folder")]);
        assert!(
            lock.conflict(&[Claim::write("/w/folder/inner/file")], None)
                .is_some(),
            "descendant"
        );
        assert!(
            lock.conflict(&[Claim::write("/w/folder2")], None).is_none(),
            "component-wise"
        );
    }

    #[test]
    fn read_against_read_is_allowed() {
        let lock = WriteLock::new();
        job(&lock, 1, &[Claim::read("/src/a"), Claim::write("/dst/a")]);
        assert!(lock.conflict(&[Claim::read("/src/a")], None).is_none());
        assert!(lock.conflict(&[Claim::write("/src/a")], None).is_some());
    }

    #[test]
    fn an_unrelated_trash_does_not_conflict() {
        let lock = WriteLock::new();
        job(&lock, 1, &[Claim::write("/home/u/old.txt")]);
        assert!(lock
            .try_register_reversal(
                Uuid::from_u128(9),
                &[Claim::write("/home/u/other.txt")],
                Holder::default()
            )
            .is_ok());
    }

    #[test]
    fn a_mkdir_undo_conflicts_with_a_copy_into_the_folder() {
        let lock = WriteLock::new();
        job(&lock, 1, &[Claim::read("/src/f"), Claim::write("/w/new/f")]);
        assert!(lock.conflict(&[Claim::write("/w/new")], None).is_some());
    }

    #[test]
    fn every_holder_counts_whatever_window_started_it() {
        let lock = WriteLock::new();
        let other_window = job(&lock, 7, &[Claim::write("/w/x")]);
        let conflict = lock.conflict(&[Claim::write("/w/x")], None).unwrap();
        assert_eq!(conflict.job, other_window);
        assert!(
            lock.conflict(&[Claim::write("/w/x")], Some(other_window))
                .is_none(),
            "except"
        );
    }

    #[test]
    fn non_utf8_paths_are_compared_by_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9");
        let lock = WriteLock::new();
        job(&lock, 1, &[Claim::write(p("/w").join(name))]);
        assert!(lock
            .conflict(&[Claim::write(p("/w").join(name).join("x"))], None)
            .is_some());
        let other = std::ffi::OsStr::from_bytes(b"caf\xe8");
        assert!(lock
            .conflict(&[Claim::write(p("/w").join(other))], None)
            .is_none());
    }

    #[test]
    fn check_and_register_are_one_step() {
        let lock = WriteLock::new();
        let (first, second) = (Uuid::from_u128(8), Uuid::from_u128(9));
        assert!(lock
            .try_register_reversal(
                first,
                &[Claim::read("/w/a"), Claim::write("/w/b")],
                Holder::default()
            )
            .is_ok());
        let conflict = lock
            .try_register_reversal(second, &[Claim::write("/w/a")], Holder::default())
            .expect_err("the first reversal reads /w/a");
        assert_eq!(conflict.job, first);
        assert!(
            !lock.try_register_job(Uuid::from_u128(3), &[p("/w/b")]),
            "admission sees the reversal's writes"
        );
        assert!(
            lock.try_register_job(Uuid::from_u128(4), &[p("/w/a")]),
            "admission is write against write only"
        );
    }

    #[test]
    fn claims_follow_rekey_paths_and_rekey() {
        let lock = WriteLock::new();
        let (trash, reaper) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert!(lock.try_register_job(trash, &[p("/a/x"), p("/a/y")]));
        lock.rekey_paths(trash, reaper, &[p("/a/y")]);
        lock.release_job(trash);
        assert!(lock.conflict(&[Claim::write("/a/x")], None).is_none());
        assert_eq!(
            lock.conflict(&[Claim::write("/a/y")], None).unwrap().job,
            reaper
        );
        lock.release_job(reaper);
        assert!(lock.conflict(&[Claim::write("/a/y")], None).is_none());

        let (copy, reaper) = (Uuid::from_u128(3), Uuid::from_u128(4));
        job(&lock, 3, &[Claim::read("/s/f"), Claim::write("/d/f")]);
        lock.rekey(copy, reaper);
        lock.release_job(copy);
        let conflict = lock.conflict(&[Claim::write("/s/f")], None).unwrap();
        assert_eq!(conflict.job, reaper, "the reaper owns the reads too");
        lock.release_job(reaper);
        assert!(lock.conflict(&[Claim::write("/s/f")], None).is_none());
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
