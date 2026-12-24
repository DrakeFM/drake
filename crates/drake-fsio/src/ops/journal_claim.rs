use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

use uuid::Uuid;

#[derive(Debug)]
pub enum Claim {
    Claimed(JournalClaim),
    Absent,
    Held,
    Changed,
    Error(io::Error),
}

#[derive(Debug)]
pub struct JournalClaim {
    file: File,
    path: PathBuf,
    dev: u64,
    ino: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Current {
    Same,
    Retired,
    Changed,
}

#[cfg(test)]
type AfterLockHook = Box<dyn Fn(&Path)>;

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_LOCK: std::cell::RefCell<Option<AfterLockHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn claim_after_drop(path: &Path) -> Claim {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match claim_journal(path) {
            Claim::Held if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            other => return other,
        }
    }
}

pub fn claim_journal(path: &Path) -> Claim {
    let file = match OpenOptions::new().read(true).append(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Claim::Absent,
        Err(e) => return Claim::Error(e),
    };
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => return Claim::Held,
        Err(e) => return Claim::Error(e.into()),
    }
    #[cfg(test)]
    AFTER_LOCK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook(path);
        }
    });
    let meta = match file.metadata() {
        Ok(meta) => meta,
        Err(e) => return Claim::Error(e),
    };
    let claim = JournalClaim {
        file,
        path: path.to_path_buf(),
        dev: meta.dev(),
        ino: meta.ino(),
    };
    match claim.current() {
        Ok(Current::Same) => Claim::Claimed(claim),
        Ok(Current::Retired | Current::Changed) => Claim::Changed,
        Err(e) => Claim::Error(e),
    }
}

impl JournalClaim {
    pub fn file(&self) -> &File {
        &self.file
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn into_file(self) -> File {
        self.file
    }

    pub fn current(&self) -> io::Result<Current> {
        let linked = self.file.metadata()?.nlink() > 0;
        match fs::symlink_metadata(&self.path) {
            Ok(meta) if linked && meta.dev() == self.dev && meta.ino() == self.ino => {
                Ok(Current::Same)
            }
            Ok(_) => Ok(Current::Changed),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(if linked {
                Current::Changed
            } else {
                Current::Retired
            }),
            Err(e) => Err(e),
        }
    }

    pub fn bytes(&self, limit: u64) -> io::Result<Vec<u8>> {
        let len = self.file.metadata()?.len();
        if len > limit {
            return Err(io::Error::other(format!(
                "journal {} exceeds size limit",
                self.path.display()
            )));
        }
        let mut out = vec![0u8; usize::try_from(len).map_err(io::Error::other)?];
        let mut at = 0usize;
        while at < out.len() {
            match self.file.read_at(&mut out[at..], at as u64) {
                Ok(0) => {
                    out.truncate(at);
                    break;
                }
                Ok(n) => at += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbandonRecord {
    pub pid: u32,
    pub job_id: Uuid,
    pub killed_at: std::time::SystemTime,
}

fn record_path(journal_id: Uuid) -> PathBuf {
    super::recovery::jobs_dir().join(format!("{journal_id}.abandoned"))
}

fn record_path_for(journal: &Path) -> PathBuf {
    journal.with_extension("abandoned")
}

pub fn write_abandon_record(journal_id: Uuid, record: &AbandonRecord) {
    let path = record_path(journal_id);
    let tmp = path.with_extension(format!("abandoned.{}.tmp", Uuid::new_v4()));
    let killed_ms = record
        .killed_at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let text = format!(
        "pid\t{}\njob\t{}\nkilled_unix_ms\t{}\nbuild\t{}\n",
        record.pid,
        record.job_id,
        killed_ms,
        drake_core::version::GIT_SHA,
    );
    let written = (|| -> io::Result<()> {
        let file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all_at(text.as_bytes(), 0)?;
        file.sync_all()?;
        fs::rename(&tmp, &path)?;
        super::durability::sync_parent(&path)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        tracing::warn!(%journal_id, "cannot write abandonment record {}: {e}", path.display());
    }
}

pub fn read_abandon_record(journal: &Path) -> Option<AbandonRecord> {
    let text = fs::read_to_string(record_path_for(journal)).ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('\t'))
    };
    Some(AbandonRecord {
        pid: field("pid")?.parse().ok()?,
        job_id: field("job")?.parse().ok()?,
        killed_at: std::time::UNIX_EPOCH
            + std::time::Duration::from_millis(field("killed_unix_ms")?.parse().ok()?),
    })
}

pub fn remove_abandon_record(journal: &Path) {
    let path = record_path_for(journal);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!("cannot remove abandonment record {}: {e}", path.display()),
    }
}

pub fn remove_orphan_records(dir: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.as_bytes();
        let stem = name.split(|&b| b == b'.').next().unwrap_or_default();
        let is_record = name.ends_with(b".abandoned")
            || (name.windows(11).any(|w| w == b".abandoned.") && name.ends_with(b".tmp"));
        let journal = [stem, b".journal"].concat();
        let journal = std::ffi::OsStr::from_bytes(&journal);
        if is_record && !dir.join(journal).exists() {
            if let Err(e) = fs::remove_file(&path) {
                tracing::warn!(
                    "cannot remove orphaned abandonment record {}: {e}",
                    path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drake-claim-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn abandon_record_is_made_durable() {
        let base = scratch();
        super::super::recovery::set_jobs_base_for_test(base.clone());
        let jobs = super::super::recovery::jobs_dir_for_test();
        let id = Uuid::new_v4();
        let probe = super::super::durability::TestProbe::start(None);
        write_abandon_record(
            id,
            &AbandonRecord {
                pid: 1,
                job_id: Uuid::new_v4(),
                killed_at: std::time::SystemTime::now(),
            },
        );
        let trace = probe.trace();
        drop(probe);
        assert!(record_path(id).exists());
        assert!(
            trace.contains(&super::super::durability::TestEvent::Barrier(jobs)),
            "{trace:?}"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_second_claim_on_the_same_journal_is_held() {
        let dir = scratch();
        let path = dir.join("a.journal");
        fs::write(&path, b"x").unwrap();
        let Claim::Claimed(first) = claim_journal(&path) else {
            panic!("first claim")
        };
        assert!(matches!(claim_journal(&path), Claim::Held));
        drop(first);
        assert!(matches!(claim_after_drop(&path), Claim::Claimed(_)));
        assert!(matches!(
            claim_journal(&dir.join("missing.journal")),
            Claim::Absent
        ));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_journal_replaced_or_unlinked_while_claiming_is_changed() {
        let dir = scratch();
        let path = dir.join("b.journal");
        for unlink_only in [false, true] {
            fs::write(&path, b"old").unwrap();
            AFTER_LOCK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |p: &Path| {
                    fs::remove_file(p).unwrap();
                    if !unlink_only {
                        fs::write(p, b"new").unwrap();
                    }
                }));
            });
            assert!(
                matches!(claim_journal(&path), Claim::Changed),
                "unlink_only={unlink_only}"
            );
            AFTER_LOCK.with(|h| *h.borrow_mut() = None);
            let _ = fs::remove_file(&path);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn current_tells_same_retired_and_changed_apart() {
        let dir = scratch();
        let path = dir.join("c.journal");
        fs::write(&path, b"one").unwrap();
        let Claim::Claimed(claim) = claim_journal(&path) else {
            panic!("claim")
        };
        assert_eq!(claim.current().unwrap(), Current::Same);
        fs::remove_file(&path).unwrap();
        assert_eq!(claim.current().unwrap(), Current::Retired);
        fs::write(&path, b"two").unwrap();
        assert_eq!(claim.current().unwrap(), Current::Changed);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bytes_reads_the_whole_inode_after_appends_and_truncation() {
        let dir = scratch();
        let path = dir.join("d.journal");
        fs::write(&path, b"abc").unwrap();
        let Claim::Claimed(claim) = claim_journal(&path) else {
            panic!("claim")
        };
        assert_eq!(claim.bytes(1024).unwrap(), b"abc");
        let clone = claim.file().try_clone().unwrap();
        use std::io::Write;
        (&clone).write_all(b"def").unwrap();
        assert_eq!(claim.bytes(1024).unwrap(), b"abcdef");
        clone.set_len(2).unwrap();
        assert_eq!(claim.bytes(1024).unwrap(), b"ab");
        assert!(claim.bytes(1).is_err(), "size limit");
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"other").unwrap();
        assert_eq!(claim.bytes(1024).unwrap(), b"ab");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn records_round_trip_and_orphans_are_removed() {
        let dir = scratch();
        let journal = dir.join(format!("{}.journal", Uuid::new_v4()));
        fs::write(&journal, b"j").unwrap();
        let record = AbandonRecord {
            pid: 4711,
            job_id: Uuid::new_v4(),
            killed_at: std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_123),
        };
        let path = record_path_for(&journal);
        fs::write(
            &path,
            format!(
                "pid\t4711\njob\t{}\nkilled_unix_ms\t1700000000123\nbuild\tx\n",
                record.job_id
            ),
        )
        .unwrap();
        assert_eq!(read_abandon_record(&journal), Some(record));
        remove_orphan_records(&dir);
        assert!(path.exists(), "its journal exists");
        fs::remove_file(&journal).unwrap();
        remove_orphan_records(&dir);
        assert!(!path.exists(), "orphan removed");
        remove_abandon_record(&journal);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_record_whose_name_is_not_utf8_is_matched_to_its_journal_by_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let dir = scratch();
        let name = |b: &[u8]| dir.join(std::ffi::OsStr::from_bytes(b));
        fs::write(name(b"j\xff.journal"), b"j").unwrap();
        fs::write(name(b"j\xff.abandoned"), b"r").unwrap();
        fs::write(name(b"j\xfe.abandoned"), b"r").unwrap();
        remove_orphan_records(&dir);
        assert!(name(b"j\xff.abandoned").exists(), "its journal exists");
        assert!(!name(b"j\xfe.abandoned").exists(), "orphan removed");
        fs::remove_dir_all(&dir).unwrap();
    }
}
