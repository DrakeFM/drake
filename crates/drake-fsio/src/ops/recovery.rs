use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::ops::edit::Provenance;
use crate::ops::staging::StagedRef;

const JOURNAL_VERSION: &[u8] = b"3";

#[cfg(unix)]
fn path_bytes(p: &Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes()
}

#[cfg(unix)]
fn bytes_to_path(raw: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(raw))
}

fn push_field(rec: &mut Vec<u8>, field: &[u8]) {
    rec.extend_from_slice(field);
    rec.push(0);
}

use uuid::Uuid;

use crate::ops::edit::{self, JobKind as EditJobKind, Leaf};
use crate::ops::journal_claim::{
    claim_journal, read_abandon_record, remove_orphan_records, AbandonRecord, Claim, Current,
    JournalClaim,
};
use drake_core::command::JobKind;

#[cfg(any(test, feature = "testing"))]
thread_local! {
    static JOBS_BASE_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "testing"))]
pub fn set_jobs_base_for_test(base: PathBuf) {
    JOBS_BASE_OVERRIDE.with(|o| *o.borrow_mut() = Some(base));
}

#[cfg(any(test, feature = "testing"))]
pub fn jobs_dir_for_test() -> PathBuf {
    let dir = jobs_dir();
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn jobs_base() -> PathBuf {
    #[cfg(any(test, feature = "testing"))]
    if let Some(base) = JOBS_BASE_OVERRIDE.with(|o| o.borrow().clone()) {
        return base;
    }
    #[cfg(test)]
    return std::env::temp_dir().join(format!("drake-test-data-{}", std::process::id()));
    #[cfg(all(not(test), feature = "testing"))]
    if std::env::var_os("XDG_DATA_HOME").is_none() {
        return std::env::temp_dir().join(format!("drake-test-data-{}", std::process::id()));
    }
    #[cfg(not(test))]
    std::env::var("XDG_DATA_HOME").map_or_else(
        |_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".local/share")
        },
        PathBuf::from,
    )
}

pub(crate) fn jobs_dir() -> PathBuf {
    jobs_base().join("drake").join("jobs")
}

pub struct RecoveryLog {
    file: Option<File>,
    path: PathBuf,
    staging: PathBuf,
    startup_error: Option<String>,
}

impl RecoveryLog {
    pub fn begin(id: Uuid, kind: JobKind) -> Self {
        let dir = jobs_dir();
        let path = dir.join(format!("{id}.journal"));
        let staging = dir.join(format!("{id}.staging"));
        let mut log = Self {
            file: None,
            path,
            staging,
            startup_error: None,
        };
        let mut created = false;
        let init = (|| -> std::io::Result<()> {
            let kind_str: &[u8] = match kind {
                JobKind::Copy => b"copy",
                JobKind::Move => b"move",
                _ => return Err(std::io::Error::other("unsupported recovery job kind")),
            };
            super::durability::create_dir_all(&dir)?;
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&log.path)?;
            created = true;
            rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
                .map_err(std::io::Error::from)?;
            log.file = Some(file);
            let mut header = Vec::new();
            push_field(&mut header, b"v");
            push_field(&mut header, JOURNAL_VERSION);
            log.write_record(&header)?;
            let mut kind_rec = Vec::new();
            push_field(&mut kind_rec, b"kind");
            push_field(&mut kind_rec, kind_str);
            log.write_record(&kind_rec)?;
            super::durability::sync_dir(&dir)?;
            Ok(())
        })();
        if let Err(e) = init {
            let mut message = e.to_string();
            if created {
                // No transfer mutation precedes a successful `ensure_ready`, so the
                // journal this call created holds no recovery information.
                log.file = None;
                let cleanup = fs::remove_file(&log.path)
                    .and_then(|()| super::durability::sync_parent(&log.path));
                if let Err(c) = cleanup {
                    use std::fmt::Write as _;
                    let _ = write!(message, "; cleanup: {c}");
                }
            }
            log.startup_error = Some(message);
        }
        log
    }

    pub fn ensure_ready(&self) -> Result<(), String> {
        match &self.startup_error {
            Some(error) => Err(format!(
                "cannot initialize recovery journal {}: {error}",
                self.path.display()
            )),
            None => Ok(()),
        }
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.staging.clone()
    }

    fn write_record(&mut self, rec: &[u8]) -> std::io::Result<()> {
        let f = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("recovery journal unavailable"))?;
        f.write_all(rec)?;
        f.write_all(&[0])?;
        f.sync_data()?;
        #[cfg(test)]
        super::durability::note_record(rec.split(|b| *b == 0).next().unwrap_or_default());
        Ok(())
    }

    pub fn record_leaf(&mut self, leaf: &Leaf) -> std::io::Result<()> {
        self.record_leaf_tag(b"leaf", leaf)
    }

    pub fn record_done(&mut self) -> std::io::Result<()> {
        let mut rec = Vec::new();
        push_field(&mut rec, b"done");
        self.write_record(&rec)
    }

    pub fn record_delete_plan(&mut self, leaf: &Leaf) -> std::io::Result<()> {
        self.record_leaf_tag(b"delete-plan", leaf)
    }

    fn record_leaf_tag(&mut self, tag: &[u8], leaf: &Leaf) -> std::io::Result<()> {
        let mut r = Vec::new();
        push_field(&mut r, tag);
        push_field(&mut r, path_bytes(&leaf.src));
        push_field(&mut r, path_bytes(&leaf.dst));
        match &leaf.provenance {
            Provenance::Created => push_field(&mut r, b"created"),
            Provenance::Replaced { staged } => {
                push_field(&mut r, b"replaced");
                push_field(&mut r, staged.slot.as_bytes());
                push_field(&mut r, path_bytes(&staged.victim));
            }
            Provenance::Merged { staged, added } | Provenance::Cleanup { staged, added } => {
                push_field(
                    &mut r,
                    if matches!(leaf.provenance, Provenance::Cleanup { .. }) {
                        b"cleanup"
                    } else {
                        b"merged"
                    },
                );
                push_field(&mut r, staged.len().to_string().as_bytes());
                for s in staged {
                    push_field(&mut r, s.slot.as_bytes());
                    push_field(&mut r, path_bytes(&s.victim));
                }
                push_field(&mut r, added.len().to_string().as_bytes());
                for a in added {
                    push_field(&mut r, path_bytes(a));
                }
            }
            Provenance::PartialMove {
                staged,
                added,
                deleted,
            } => {
                push_field(&mut r, b"partial-move");
                push_field(&mut r, staged.len().to_string().as_bytes());
                for s in staged {
                    push_field(&mut r, s.slot.as_bytes());
                    push_field(&mut r, path_bytes(&s.victim));
                }
                push_field(&mut r, added.len().to_string().as_bytes());
                for a in added {
                    push_field(&mut r, path_bytes(a));
                }
                push_field(&mut r, deleted.len().to_string().as_bytes());
                for d in deleted {
                    push_field(&mut r, path_bytes(d));
                }
            }
        }
        self.write_record(&r)
    }

    pub fn record_stage_intent(&mut self, staged: &StagedRef) -> std::io::Result<()> {
        let mut r = Vec::new();
        push_field(&mut r, b"stage-intent");
        push_field(&mut r, staged.slot.as_bytes());
        push_field(&mut r, path_bytes(&staged.victim));
        self.write_record(&r)
    }

    pub fn record_create_intent(&mut self, path: &Path) -> std::io::Result<()> {
        let mut r = Vec::new();
        push_field(&mut r, b"create-intent");
        push_field(&mut r, path_bytes(path));
        self.write_record(&r)
    }

    pub fn record_existing_directory(&mut self, path: &Path) -> std::io::Result<()> {
        let mut r = Vec::new();
        push_field(&mut r, b"existing-dir");
        push_field(&mut r, path_bytes(path));
        self.write_record(&r)
    }

    pub fn record_delete_intent(&mut self, src: &Path, dst: &Path) -> std::io::Result<()> {
        let mut r = Vec::new();
        push_field(&mut r, b"delete-intent");
        push_field(&mut r, path_bytes(src));
        push_field(&mut r, path_bytes(dst));
        self.write_record(&r)
    }

    pub fn record_delete_entry_intent(&mut self, path: &Path) -> std::io::Result<()> {
        let mut r = Vec::new();
        push_field(&mut r, b"delete-entry-intent");
        push_field(&mut r, path_bytes(path));
        self.write_record(&r)?;
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("delete-entry-intent", path);
        Ok(())
    }

    pub fn record_delete_entry_done(&mut self, path: &Path) -> std::io::Result<()> {
        let mut r = Vec::new();
        push_field(&mut r, b"delete-entry-done");
        push_field(&mut r, path_bytes(path));
        self.write_record(&r)?;
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("delete-entry-done", path);
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), String> {
        self.settle(Settled::Committed)
    }

    pub fn finish_rolled_back(mut self) -> Result<(), String> {
        self.settle(Settled::RolledBack)
    }

    fn settle(&mut self, disposition: Settled) -> Result<(), String> {
        let mut record = Vec::new();
        push_field(&mut record, b"settled");
        push_field(&mut record, disposition.bytes());
        self.write_record(&record)
            .map_err(|e| format!("settle {}: {e}", self.path.display()))?;
        retire_settled(&self.path, &self.staging, disposition)
    }

    #[cfg(test)]
    fn abandon_without_cleanup(mut self) {
        self.file = None;
    }
}

pub fn finish_committed_job(id: Uuid, kind: JobKind) -> Result<(), String> {
    if !matches!(kind, JobKind::Copy | JobKind::Move) {
        return Ok(());
    }
    let path = jobs_dir().join(format!("{id}.journal"));
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("open committed journal {}: {e}", path.display()))?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|e| format!("claim committed journal {}: {e}", path.display()))?;
    append_settled(&file, &path, Settled::Committed)?;
    retire_settled(&path, &path.with_extension("staging"), Settled::Committed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settled {
    Committed,
    RolledBack,
    Kept,
}
impl Settled {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Committed => b"committed",
            Self::RolledBack => b"rolled-back",
            Self::Kept => b"kept",
        }
    }
}

fn append_settled(mut file: &File, path: &Path, disposition: Settled) -> Result<(), String> {
    // Also terminate v1 text journals or torn framing before the complete terminal marker.
    file.write_all(b"\0\0settled\0")
        .and_then(|()| file.write_all(disposition.bytes()))
        .and_then(|()| file.write_all(b"\0\0"))
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("settle {}: {e}", path.display()))
}

fn retire_settled(journal: &Path, staging: &Path, disposition: Settled) -> Result<(), String> {
    if disposition != Settled::Committed {
        super::staging::discard_staging_durable(staging)?;
    }
    match fs::remove_file(journal) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(format!("remove settled journal {}: {e}", journal.display())),
    }
    super::durability::sync_parent(journal).map_err(|e| e.to_string())
}

fn settled_record(bytes: &[u8]) -> Option<Settled> {
    if !bytes.ends_with(b"\0\0") {
        return None;
    }
    let end = &bytes[..bytes.len().saturating_sub(2)];
    let start = end
        .windows(2)
        .rposition(|w| w == b"\0\0")
        .map_or(0, |i| i + 2);
    match &end[start..] {
        b"settled\0committed" => Some(Settled::Committed),
        b"settled\0rolled-back" => Some(Settled::RolledBack),
        b"settled\0kept" => Some(Settled::Kept),
        _ => None,
    }
}

#[derive(Debug)]
pub struct IncompleteJob {
    pub journal: PathBuf,
    pub staging: PathBuf,
    pub kind: JobKind,
    pub leaves: Vec<Leaf>,
    pub pending_creates: Vec<PathBuf>,
    pub pending_deletes: Vec<(PathBuf, PathBuf)>,
    pub completed: bool,
    claim: Option<JournalClaim>,
    settled: Option<Settled>,
    reversal: Option<String>,
}

impl IncompleteJob {
    pub fn revert(&self) -> Result<(), String> {
        if self.reversal.is_some() {
            return super::reversal::recover(
                self.claim.as_ref().ok_or("recovery claim missing")?,
                false,
            )
            .map_err(|e| e.to_string());
        }
        self.check_claim()?;
        if let Some(settled) = self.current_settled()? {
            return retire_settled(&self.journal, &self.staging, settled);
        }
        let ek = match self.kind {
            JobKind::Copy => EditJobKind::Copy,
            JobKind::Move => EditJobKind::Move,
            _ => return Err("unsupported recovery job kind".into()),
        };
        if let Some((src, dst)) = self.pending_deletes.first() {
            return Err(format!(
                "move source deletion may be incomplete: {} → {}; recovery data retained at {}",
                src.display(),
                dst.display(),
                self.journal.display()
            ));
        }
        // Children before parents: an interrupted file lives in this job's part
        // file, whose name proves ownership; a pending directory emptied by that
        // holds no data, whoever made it, so it goes too. A non-empty one stays
        // for the conflict check below.
        self.remove_part_files()?;
        for path in self.pending_creates.iter().rev() {
            if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
                match fs::remove_dir(path) {
                    Ok(()) => super::durability::sync_parent(path).map_err(|e| e.to_string())?,
                    Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => (),
                    Err(e) => {
                        return Err(format!("remove pending directory {}: {e}", path.display()))
                    }
                }
            }
        }
        // A create intent says only that this path *may* be ours. If it is
        // occupied now, neither delete it nor infer ownership from its name.
        // Check before restoring staged victims, which may legitimately fill
        // one of these empty paths during the rollback below.
        if let Some(path) = self
            .pending_creates
            .iter()
            .find(|path| fs::symlink_metadata(path).is_ok())
        {
            return Err(format!(
                "uncommitted destination at {}; backup and journal retained at {} and {}",
                path.display(),
                self.staging.display(),
                self.journal.display()
            ));
        }
        match edit::rollback_job(ek, &self.leaves, &self.staging) {
            Ok(()) => {
                // A crash can predate the leaf record. Never sweep an unnamed
                // blob just because every *known* inverse succeeded.
                let empty = match fs::read_dir(&self.staging) {
                    Ok(mut entries) => entries.next().is_none(),
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                };
                if empty {
                    self.settle_claimed(Settled::RolledBack)
                } else {
                    Err(format!(
                        "unclaimed backups at {}; recovery journal retained",
                        self.staging.display()
                    ))
                }
            }
            Err(e) => Err(format!(
                "recovery revert of {} failed; journal retained: {e}",
                self.journal.display()
            )),
        }
    }

    pub fn discard(&self) -> Result<(), String> {
        if self.reversal.is_some() {
            return super::reversal::recover(
                self.claim.as_ref().ok_or("recovery claim missing")?,
                true,
            )
            .map_err(|e| e.to_string());
        }
        self.check_claim()?;
        if let Some(settled) = self.current_settled()? {
            return retire_settled(&self.journal, &self.staging, settled);
        }
        self.remove_part_files()?;
        // Keep may be chosen after a mutation's barrier failed. Make the chosen
        // on-disk state durable before destroying its recovery backups.
        let paths = self
            .leaves
            .iter()
            .flat_map(|leaf| [&leaf.src, &leaf.dst])
            .chain(self.pending_creates.iter())
            .chain(
                self.pending_deletes
                    .iter()
                    .flat_map(|(src, dst)| [src, dst]),
            );
        let mut synced = Vec::<PathBuf>::new();
        for path in paths {
            if synced.iter().any(|root| path.starts_with(root)) {
                continue;
            }
            match fs::symlink_metadata(path) {
                Ok(_) => super::durability::sync_tree(path).map_err(|e| e.to_string())?,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    super::durability::sync_existing_parent(path).map_err(|e| e.to_string())?;
                }
                Err(e) => return Err(format!("inspect kept path {}: {e}", path.display())),
            }
            synced.push(path.clone());
        }
        self.settle_claimed(Settled::Kept)
    }

    fn check_claim(&self) -> Result<(), String> {
        match self.claim.as_ref().map(JournalClaim::current) {
            None | Some(Ok(Current::Same | Current::Retired)) => Ok(()),
            Some(Ok(Current::Changed)) => Err(format!(
                "journal {} was replaced while claimed; nothing done",
                self.journal.display()
            )),
            Some(Err(e)) => Err(format!("check journal {}: {e}", self.journal.display())),
        }
    }

    fn current_settled(&self) -> Result<Option<Settled>, String> {
        let read = match &self.claim {
            Some(claim) => match claim.current() {
                Ok(Current::Same) => claim.bytes(MAX_TRANSFER_JOURNAL),
                Ok(Current::Retired) => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
                Ok(Current::Changed) => {
                    return Err(format!(
                        "journal {} was replaced while claimed; nothing done",
                        self.journal.display()
                    ))
                }
                Err(e) => Err(e),
            },
            None => fs::read(&self.journal),
        };
        match read {
            Ok(bytes) => Ok(settled_record(&bytes).or(self.settled)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(Some(self.settled.unwrap_or(Settled::Committed)))
            }
            Err(e) => Err(format!("read journal {}: {e}", self.journal.display())),
        }
    }

    fn settle_claimed(&self, disposition: Settled) -> Result<(), String> {
        // Scan's writable flock is retained throughout; without one, the journal is
        // claimed here first.
        let owned;
        let claim = match &self.claim {
            Some(claim) => claim,
            None => match claim_journal(&self.journal) {
                Claim::Claimed(claim) => {
                    owned = claim;
                    &owned
                }
                _ => return Err(format!("cannot claim {}", self.journal.display())),
            },
        };
        append_settled(claim.file(), &self.journal, disposition)?;
        retire_settled(&self.journal, &self.staging, disposition)
    }

    fn remove_part_files(&self) -> Result<(), String> {
        let Some(id) = self.journal.file_stem().and_then(|s| s.to_str()) else {
            return Ok(());
        };
        for path in &self.pending_creates {
            let part = crate::ops::transfer::part_path(path, id);
            if fs::symlink_metadata(&part).is_ok_and(|m| m.is_file()) {
                fs::remove_file(&part).map_err(|e| {
                    format!(
                        "remove partial copy {}: {e}; journal retained at {}",
                        part.display(),
                        self.journal.display()
                    )
                })?;
                super::durability::sync_parent(&part).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    pub fn describe(&self) -> String {
        if let Some(direction) = &self.reversal {
            return format!(
                "interrupted {} (Revert restores its starting state)",
                direction.to_lowercase()
            );
        }
        let verb = match self.kind {
            JobKind::Copy => "copy",
            JobKind::Move => "move",
            _ => "operation",
        };
        if self.completed {
            return format!(
                "completed {verb} of {} item(s); Drake ended before it was recorded",
                self.leaves.len()
            );
        }
        let pending = self.pending_creates.len() + self.pending_deletes.len();
        if pending == 0 {
            format!("{verb} of {} item(s)", self.leaves.len())
        } else {
            format!(
                "{verb}: {} recorded item(s), {pending} uncommitted path(s)",
                self.leaves.len()
            )
        }
    }
}

const MAX_TRANSFER_JOURNAL: u64 = 256 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct Scan {
    pub jobs: Vec<IncompleteJob>,
    pub held: Vec<HeldJournal>,
}

#[derive(Debug)]
pub struct HeldJournal {
    pub path: PathBuf,
    pub record: Option<AbandonRecord>,
}

pub fn scan_incomplete() -> Scan {
    let mut out = Scan::default();
    let dir = jobs_dir();
    let Ok(rd) = fs::read_dir(&dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("journal") {
            continue;
        }
        let claim = match claim_journal(&p) {
            Claim::Claimed(claim) => claim,
            Claim::Held => {
                out.held.push(HeldJournal {
                    record: read_abandon_record(&p),
                    path: p,
                });
                continue;
            }
            Claim::Absent | Claim::Changed => continue,
            Claim::Error(e) => {
                tracing::warn!(
                    "cannot claim recovery journal {}; retained for manual resolution: {e}",
                    p.display()
                );
                continue;
            }
        };
        let bytes = claim.bytes(MAX_TRANSFER_JOURNAL).ok();
        if bytes.as_deref().is_some_and(super::reversal::headerless) {
            if let Err(e) = super::reversal::retire_headerless(&p) {
                tracing::warn!(
                    "cannot remove interrupted reversal journal {}: {e}",
                    p.display()
                );
            }
            continue;
        }
        let parsed = bytes.and_then(|bytes| parse_journal(&p, &bytes));
        if let Some((mut job, reversal_settled)) = parsed {
            job.claim = Some(claim);
            if job.reversal.is_some() && reversal_settled {
                if let Err(e) = job.discard() {
                    tracing::warn!("settled reversal cleanup pending: {e}");
                }
            } else if let Some(settled) = job.settled {
                if let Err(e) = retire_settled(&job.journal, &job.staging, settled) {
                    tracing::warn!("settled recovery cleanup pending: {e}");
                }
            } else {
                out.jobs.push(job);
            }
        } else {
            tracing::warn!(
                "cannot parse recovery journal {}; retained for manual resolution",
                p.display()
            );
        }
    }
    remove_orphan_records(&dir);
    out
}

#[cfg(test)]
pub(crate) fn scan_after_drop() -> Scan {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let scan = scan_incomplete();
        if scan.held.is_empty() || std::time::Instant::now() >= deadline {
            return scan;
        }
        drop(scan);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn parse_journal(path: &Path, bytes: &[u8]) -> Option<(IncompleteJob, bool)> {
    if bytes.starts_with(b"v\x004\0\0") {
        let reversal = super::reversal::Journal::parse(bytes).ok()?;
        let settled = reversal.settled();
        return Some((
            IncompleteJob {
                journal: path.into(),
                staging: path.with_extension("reversal"),
                kind: JobKind::Mutate,
                leaves: Vec::new(),
                pending_creates: Vec::new(),
                pending_deletes: Vec::new(),
                completed: false,
                claim: None,
                settled: None,
                reversal: Some(reversal.direction),
            },
            settled,
        ));
    }
    let staging = path.with_extension("staging");
    let settled = settled_record(bytes);
    let terminal_records: [&[u8]; 3] = [
        b"settled\0committed\0\0",
        b"settled\0rolled-back\0\0",
        b"settled\0kept\0\0",
    ];
    if settled.is_none()
        && terminal_records
            .iter()
            .any(|record| bytes.windows(record.len()).any(|w| w == *record))
    {
        tracing::warn!(
            "invalid data after settlement in {}; retained for manual resolution",
            path.display()
        );
        return None;
    }
    let (kind, leaves, pending_creates, pending_deletes, completed) = if bytes.starts_with(b"v\0") {
        parse_v2(bytes)?
    } else {
        let (kind, leaves) = parse_v1(bytes);
        (kind, leaves, Vec::new(), Vec::new(), false)
    };
    Some((
        IncompleteJob {
            journal: path.to_path_buf(),
            staging,
            kind: kind?,
            leaves,
            pending_creates,
            pending_deletes,
            completed,
            claim: None,
            settled,
            reversal: None,
        },
        false,
    ))
}

#[allow(clippy::type_complexity)]
fn parse_v2(
    bytes: &[u8],
) -> Option<(
    Option<JobKind>,
    Vec<Leaf>,
    Vec<PathBuf>,
    Vec<(PathBuf, PathBuf)>,
    bool,
)> {
    let mut kind = None;
    let mut leaves = Vec::new();
    let mut stage_intents = Vec::new();
    let mut pending_creates = Vec::new();
    let mut pending_deletes = Vec::new();
    let mut pending_plan: Option<Leaf> = None;
    let mut delete_entries = Vec::new();
    let mut completed_entries = Vec::new();
    // `done` counts only as the last record: anything after it reopens the job.
    let mut done = false;
    // One pass over the fields, one reused record buffer: the parse never holds a
    // slice per field of the whole journal.
    let mut fields = bytes.split(|&b| b == 0).peekable();
    let mut buf: Vec<&[u8]> = Vec::new();
    let mut ended = false;
    while !ended {
        buf.clear();
        // A record is complete when its fields end in the empty field of a `\0\0`
        // separator; the final record of a journal cut short by a crash is not.
        let mut complete = false;
        loop {
            match fields.next() {
                Some(f) if !f.is_empty() => buf.push(f),
                Some(_) => {
                    complete = fields.peek().is_some();
                    break;
                }
                None => {
                    ended = true;
                    break;
                }
            }
        }
        let rec = buf.as_slice();
        let Some(&tag) = rec.first() else { continue };
        done = tag == b"done";
        // A written record that does not parse is corruption, not a torn
        // write: skipping it would lose an intent or a plan, and rollback or
        // keep would then discard backups or leave entries behind. Only the
        // final record of a journal cut short by a crash may be skipped.
        let parsed = if tag == b"v" {
            if !matches!(rec.get(1).copied(), Some(b"2" | b"3")) {
                return None;
            }
            rec.len() == 2
        } else if tag == b"kind" {
            kind = match rec.get(1).copied() {
                Some(b"copy") => Some(JobKind::Copy),
                Some(b"move") => Some(JobKind::Move),
                _ => None,
            };
            kind.is_some() && rec.len() == 2
        } else if tag == b"done" {
            rec.len() == 1
        } else if tag == b"leaf" {
            let leaf = parse_v2_leaf(rec);
            let parsed = leaf.is_some();
            if let Some(leaf) = leaf {
                leaves.push(leaf);
                // A parsed committed/residual leaf closes the current source's
                // intent interval. Sources run serially within a job.
                stage_intents.clear();
                pending_creates.clear();
                pending_deletes.clear();
                pending_plan = None;
                delete_entries.clear();
                completed_entries.clear();
            }
            parsed
        } else if tag == b"settled" {
            if bytes.ends_with(b"\0\0") && settled_record(bytes).is_none() {
                return None;
            }
            true
        } else if tag == b"delete-plan" {
            pending_plan = parse_v2_leaf(rec);
            if pending_plan.is_some() {
                stage_intents.clear();
                pending_creates.clear();
                pending_deletes.clear();
                delete_entries.clear();
                completed_entries.clear();
            }
            pending_plan.is_some()
        } else if tag == b"delete-entry-intent" {
            if let [_, path] = rec {
                delete_entries.push(bytes_to_path(path));
            }
            rec.len() == 2
        } else if tag == b"delete-entry-done" {
            if let [_, path] = rec {
                let path = bytes_to_path(path);
                if let Some(i) = delete_entries.iter().rposition(|p| *p == path) {
                    delete_entries.remove(i);
                }
                completed_entries.push(path);
            }
            rec.len() == 2
        } else if tag == b"stage-intent" {
            let staged = match rec {
                [_, slot, victim] => std::str::from_utf8(slot).ok().map(|slot| StagedRef {
                    slot: slot.to_string(),
                    victim: bytes_to_path(victim),
                }),
                _ => None,
            };
            let parsed = staged.is_some();
            stage_intents.extend(staged);
            parsed
        } else if tag == b"create-intent" {
            if let [_, path] = rec {
                pending_creates.push(bytes_to_path(path));
            }
            rec.len() == 2
        } else if tag == b"existing-dir" {
            if let [_, path] = rec {
                let path = bytes_to_path(path);
                if let Some(i) = pending_creates.iter().rposition(|p| *p == path) {
                    pending_creates.remove(i);
                }
            }
            rec.len() == 2
        } else if tag == b"delete-intent" {
            if let [_, src, dst] = rec {
                pending_deletes.push((bytes_to_path(src), bytes_to_path(dst)));
            }
            rec.len() == 3
        } else {
            // No writer produces another tag; a damaged tag hides any record.
            false
        };
        if complete && !parsed {
            return None;
        }
    }
    if settled_record(bytes).is_some() {
        return Some((kind, Vec::new(), Vec::new(), Vec::new(), false));
    }
    let completed = done
        && stage_intents.is_empty()
        && pending_creates.is_empty()
        && pending_deletes.is_empty()
        && pending_plan.is_none()
        && delete_entries.is_empty();
    // Only the final, unclosed source interval can be incomplete. Its staged
    // victims are restored when the original path is empty; occupied paths are
    // left alone and the journal stays available for manual resolution.
    for staged in stage_intents {
        leaves.push(Leaf {
            src: staged.victim.clone(),
            dst: staged.victim.clone(),
            provenance: Provenance::Cleanup {
                staged: vec![staged],
                added: Vec::new(),
            },
        });
    }
    if let Some(mut plan) = pending_plan {
        if let Provenance::PartialMove { deleted, .. } = &mut plan.provenance {
            *deleted = completed_entries;
            for path in delete_entries {
                // The write-ahead intent may precede an unlink that never ran.
                // A missing source means the unlink happened before its durable
                // completion record; an occupied source is left untouched.
                match fs::symlink_metadata(&path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => deleted.push(path),
                    Ok(_) => {
                        let same_copy = path
                            .strip_prefix(&plan.src)
                            .ok()
                            .and_then(|rel| same_entry_content(&path, &plan.dst.join(rel)).ok())
                            .unwrap_or(false);
                        if !same_copy {
                            pending_deletes.push((path, plan.dst.clone()));
                        }
                    }
                    Err(_) => pending_deletes.push((path, plan.dst.clone())),
                }
            }
            leaves.push(plan);
        } else {
            return None;
        }
    }
    Some((kind, leaves, pending_creates, pending_deletes, completed))
}

fn same_entry_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let ma = fs::symlink_metadata(a)?;
    let mb = fs::symlink_metadata(b)?;
    if ma.file_type().is_symlink() || mb.file_type().is_symlink() {
        return Ok(ma.file_type().is_symlink()
            && mb.file_type().is_symlink()
            && fs::read_link(a)? == fs::read_link(b)?);
    }
    if ma.is_dir() || mb.is_dir() {
        return Ok(ma.is_dir() && mb.is_dir());
    }
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return Ok(false);
    }
    let mut left = fs::File::open(a)?;
    let mut right = fs::File::open(b)?;
    let mut x = vec![0u8; 64 * 1024];
    let mut y = vec![0u8; 64 * 1024];
    let mut remaining = ma.len();
    while remaining > 0 {
        let n = usize::try_from(remaining).map_or(x.len(), |r| r.min(x.len()));
        left.read_exact(&mut x[..n])?;
        right.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    Ok(true)
}

fn parse_v2_leaf(rec: &[&[u8]]) -> Option<Leaf> {
    let src = bytes_to_path(rec.get(1)?);
    let dst = bytes_to_path(rec.get(2)?);
    let tag: &[u8] = rec.get(3)?;
    let provenance = if tag == b"created" {
        Provenance::Created
    } else if tag == b"replaced" {
        let slot = std::str::from_utf8(rec.get(4)?).ok()?.to_string();
        let victim = bytes_to_path(rec.get(5)?);
        Provenance::Replaced {
            staged: StagedRef { slot, victim },
        }
    } else if tag == b"merged" || tag == b"cleanup" || tag == b"partial-move" {
        let mut i = 4;
        let n_staged: usize = std::str::from_utf8(rec.get(i)?).ok()?.parse().ok()?;
        i += 1;
        // A count comes from the journal: it must fit in the fields that remain,
        // so no allocation exceeds the record's own length.
        if n_staged > rec.len().saturating_sub(i) / 2 {
            return None;
        }
        let mut staged = Vec::with_capacity(n_staged);
        for _ in 0..n_staged {
            let slot = std::str::from_utf8(rec.get(i)?).ok()?.to_string();
            let victim = bytes_to_path(rec.get(i + 1)?);
            staged.push(StagedRef { slot, victim });
            i += 2;
        }
        let n_added: usize = std::str::from_utf8(rec.get(i)?).ok()?.parse().ok()?;
        i += 1;
        if n_added > rec.len().saturating_sub(i) {
            return None;
        }
        let mut added = Vec::with_capacity(n_added);
        for _ in 0..n_added {
            added.push(bytes_to_path(rec.get(i)?));
            i += 1;
        }
        if tag == b"partial-move" {
            let n_deleted: usize = std::str::from_utf8(rec.get(i)?).ok()?.parse().ok()?;
            i += 1;
            if n_deleted > rec.len().saturating_sub(i) {
                return None;
            }
            let mut deleted = Vec::with_capacity(n_deleted);
            for _ in 0..n_deleted {
                deleted.push(bytes_to_path(rec.get(i)?));
                i += 1;
            }
            Provenance::PartialMove {
                staged,
                added,
                deleted,
            }
        } else if tag == b"cleanup" {
            Provenance::Cleanup { staged, added }
        } else {
            Provenance::Merged { staged, added }
        }
    } else {
        return None;
    };
    Some(Leaf {
        src,
        dst,
        provenance,
    })
}

fn parse_v1(bytes: &[u8]) -> (Option<JobKind>, Vec<Leaf>) {
    let content = String::from_utf8_lossy(bytes);
    let mut kind = None;
    let mut leaves = Vec::new();
    for line in content.lines() {
        let mut it = line.splitn(3, '\t');
        match it.next() {
            Some("kind") => {
                kind = match it.next() {
                    Some("copy") => Some(JobKind::Copy),
                    Some("move") => Some(JobKind::Move),
                    _ => None,
                };
            }
            Some("leaf") => {
                if let (Some(s), Some(d)) = (it.next(), it.next()) {
                    leaves.push(Leaf::created(PathBuf::from(s), PathBuf::from(d)));
                }
            }
            _ => {}
        }
    }
    (kind, leaves)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abandoned_with(
        name: &str,
        tail: &[&[u8]],
    ) -> (PathBuf, Uuid, PathBuf, Option<IncompleteJob>) {
        let root = std::env::temp_dir().join(format!("drake-{name}-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        let dst = root.join("destination");
        fs::write(&dst, b"copied").unwrap();
        log.record_leaf(&Leaf::created(root.join("src"), dst.clone()))
            .unwrap();
        for rec in tail {
            log.write_record(rec).unwrap();
        }
        log.abandon_without_cleanup();
        let job = find_by_id(id);
        (root, id, dst, job)
    }

    #[test]
    fn a_done_journal_is_offered_as_completed_and_keep_leaves_the_copy() {
        let (root, id, dst, job) = abandoned_with("done", &[b"done\0"]);
        let job = job.expect("an unacknowledged journal is offered");
        assert!(job.completed);
        assert!(
            job.describe().starts_with("completed copy of 1 item(s)"),
            "{}",
            job.describe()
        );
        job.discard().unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"copied");
        assert!(!jobs_dir().join(format!("{id}.journal")).exists());
        drop(job);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn done_counts_only_as_the_last_record_with_no_intent_open() {
        let (root, _, _, job) = abandoned_with("no-done", &[]);
        assert!(!job.expect("offered").completed, "no done record");
        fs::remove_dir_all(root).unwrap();
        let (root, _, _, job) = abandoned_with(
            "done-then-intent",
            &[b"done\0", b"create-intent\0/elsewhere\0"],
        );
        assert!(
            !job.expect("offered").completed,
            "a record after done reopens the job"
        );
        fs::remove_dir_all(root).unwrap();
        let (root, _, _, job) = abandoned_with(
            "intent-then-done",
            &[b"create-intent\0/elsewhere\0", b"done\0"],
        );
        let job = job.expect("offered");
        assert!(
            !job.completed,
            "an open intent before done is not a completed job"
        );
        assert!(!job.describe().starts_with("completed"));
        drop(job);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settled_committed_journal_is_cleaned_without_reverting_destination() {
        let root = std::env::temp_dir().join(format!("drake-settled-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        let dst = root.join("destination");
        fs::write(&dst, b"committed").unwrap();
        let staging = log.staging_dir();
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("000000"), b"backup").unwrap();
        log.record_leaf(&Leaf::created(root.join("src"), dst.clone()))
            .unwrap();
        log.write_record(b"settled\0committed\0").unwrap();
        log.abandon_without_cleanup();
        assert!(find_by_id(id).is_none());
        assert_eq!(fs::read(dst).unwrap(), b"committed");
        assert_eq!(fs::read(staging.join("000000")).unwrap(), b"backup");
        assert!(!jobs_dir().join(format!("{id}.journal")).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keep_cleanup_failure_and_same_handle_retry_never_revert() {
        use crate::ops::durability::TestProbe;
        let root = std::env::temp_dir().join(format!("drake-keep-retry-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        let dst = root.join("destination");
        fs::write(&dst, b"keep").unwrap();
        let staging = log.staging_dir();
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("000000"), b"backup").unwrap();
        log.record_leaf(&Leaf::created(root.join("src"), dst.clone()))
            .unwrap();
        log.abandon_without_cleanup();
        let job = find_by_id(id).unwrap();
        let probe = TestProbe::start(Some((staging, 5)));
        assert!(job.discard().is_err());
        assert!(job.journal.exists());
        assert_eq!(
            settled_record(&fs::read(&job.journal).unwrap()),
            Some(Settled::Kept)
        );
        drop(probe);
        job.revert().unwrap();
        assert_eq!(fs::read(dst).unwrap(), b"keep");
        drop(job);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn torn_settlement_does_not_suppress_recovery() {
        let bytes = b"v\x003\0\0kind\0copy\0\0leaf\0/src\0/dst\0created\0\0settled\0committed\0";
        assert_eq!(settled_record(bytes), None);
        assert_eq!(parse_v2(bytes).unwrap().1.len(), 1);
        assert!(parse_v2(b"v\x0099\0\0kind\0copy\0\0").is_none());
        let v2 = b"v\x002\0\0kind\0copy\0\0leaf\0/src\0/dst/\xff\0created\0\0";
        let (kind, leaves, _, _, _) = parse_v2(v2).unwrap();
        assert_eq!(kind, Some(JobKind::Copy));
        assert_eq!(path_bytes(&leaves[0].dst), b"/dst/\xff");
    }

    #[test]
    fn settlement_with_trailing_garbage_is_retained_without_replay() {
        let root = std::env::temp_dir().join(format!("drake-settled-tail-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        let dst = root.join("destination");
        fs::write(&dst, b"committed").unwrap();
        log.record_leaf(&Leaf::created(root.join("src"), dst.clone()))
            .unwrap();
        log.write_record(b"settled\0committed\0").unwrap();
        log.file
            .as_mut()
            .unwrap()
            .write_all(b"unexpected tail")
            .unwrap();
        log.abandon_without_cleanup();
        assert!(find_by_id(id).is_none());
        assert!(jobs_dir().join(format!("{id}.journal")).exists());
        assert_eq!(fs::read(dst).unwrap(), b"committed");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn scan_lists_held_journals_apart_and_skips_errors() {
        let root = std::env::temp_dir().join(format!("drake-scan-held-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.clone());
        let dir = jobs_dir_for_test();
        let held = dir.join(format!("{}.journal", Uuid::new_v4()));
        fs::write(&held, "kind\tcopy\nleaf\t/a\t/b\n").unwrap();
        let Claim::Claimed(owner) = claim_journal(&held) else {
            panic!("owner claim")
        };
        fs::write(
            held.with_extension("abandoned"),
            "pid\t42\njob\t00000000-0000-0000-0000-000000000001\nkilled_unix_ms\t5\nbuild\tx\n",
        )
        .unwrap();
        fs::create_dir(dir.join(format!("{}.journal", Uuid::new_v4()))).unwrap();
        let orphan = dir.join(format!("{}.abandoned", Uuid::new_v4()));
        fs::write(&orphan, "pid\t1\n").unwrap();

        let scan = scan_incomplete();
        assert!(scan.jobs.is_empty(), "{:?}", scan.jobs);
        assert_eq!(scan.held.len(), 1, "{:?}", scan.held);
        assert_eq!(scan.held[0].path, held);
        assert_eq!(scan.held[0].record.as_ref().map(|r| r.pid), Some(42));
        assert!(!orphan.exists(), "a record without a journal is removed");
        assert_eq!(
            fs::read(&held).unwrap(),
            b"kind\tcopy\nleaf\t/a\t/b\n",
            "a held journal is untouched"
        );

        drop(owner);
        assert_eq!(scan_after_drop().jobs.len(), 1, "claimable once released");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_abandonment_record_that_cannot_be_written_only_logs() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("drake-record-ro-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.clone());
        let dir = jobs_dir_for_test();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        let id = Uuid::new_v4();
        crate::ops::journal_claim::write_abandon_record(
            id,
            &AbandonRecord {
                pid: 7,
                job_id: id,
                killed_at: std::time::SystemTime::now(),
            },
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            fs::read_dir(&dir).unwrap().next().is_none(),
            "nothing left behind"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_settlement_survives_cleanup_failure() {
        let root = std::env::temp_dir().join(format!("drake-v1-settled-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.clone());
        let dir = jobs_dir_for_test();
        let id = Uuid::new_v4();
        let journal = dir.join(format!("{id}.journal"));
        fs::write(&journal, "kind\tcopy\nleaf\t/a\t/b\n").unwrap();
        let Claim::Claimed(claim) = claim_journal(&journal) else {
            panic!("claim")
        };
        append_settled(claim.file(), &journal, Settled::Kept).unwrap();
        drop(claim);
        assert_eq!(
            settled_record(&fs::read(&journal).unwrap()),
            Some(Settled::Kept)
        );
        assert!(find_by_id(id).is_none());
        assert!(!journal.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unsupported_journal_directory_prevents_mutation_start() {
        use crate::ops::durability::TestProbe;
        let root = std::env::temp_dir().join(format!("drake-init-sync-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.clone());
        let _probe = TestProbe::start(Some((root.join("drake/jobs"), 95)));
        let log = RecoveryLog::begin(Uuid::new_v4(), JobKind::Copy);
        assert!(log.ensure_ready().unwrap_err().contains("does not support"));
        assert!(!log.path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn uncommitted_stage_intent_restores_victim_after_restart() {
        let tmp = std::env::temp_dir().join(format!("drake-stage-intent-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let victim = tmp.join("destination/item");
        fs::create_dir_all(victim.parent().unwrap()).unwrap();
        fs::write(&victim, b"ORIGINAL").unwrap();
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        log.ensure_ready().unwrap();
        let staged = StagedRef {
            slot: "000000".into(),
            victim: victim.clone(),
        };
        log.record_stage_intent(&staged).unwrap();
        crate::ops::staging::stage_victim(&log.staging_dir(), &victim, staged.slot.clone())
            .unwrap();
        log.record_create_intent(&victim).unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        assert_eq!(found.leaves.len(), 1);
        found.revert().unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"ORIGINAL");
        assert!(!found.journal.exists());
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn uncommitted_stage_intent_preserves_new_occupant() {
        let tmp = std::env::temp_dir().join(format!("drake-stage-conflict-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let victim = tmp.join("destination/item");
        fs::create_dir_all(victim.parent().unwrap()).unwrap();
        fs::write(&victim, b"ORIGINAL").unwrap();
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        log.ensure_ready().unwrap();
        let staged = StagedRef {
            slot: "000000".into(),
            victim: victim.clone(),
        };
        log.record_stage_intent(&staged).unwrap();
        crate::ops::staging::stage_victim(&log.staging_dir(), &victim, staged.slot.clone())
            .unwrap();
        log.record_create_intent(&victim).unwrap();
        fs::write(&victim, b"OCCUPANT").unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        assert!(found.revert().is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"OCCUPANT");
        assert_eq!(
            fs::read(staged.blob_path(&found.staging)).unwrap(),
            b"ORIGINAL"
        );
        assert!(found.journal.exists());
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn committed_leaf_supersedes_stage_intent() {
        let tmp = std::env::temp_dir().join(format!("drake-stage-committed-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        log.ensure_ready().unwrap();
        let staged = StagedRef {
            slot: "000000".into(),
            victim: tmp.join("destination/item"),
        };
        log.record_stage_intent(&staged).unwrap();
        log.record_create_intent(&staged.victim).unwrap();
        log.record_leaf(&Leaf {
            src: tmp.join("source/item"),
            dst: staged.victim.clone(),
            provenance: Provenance::Replaced { staged },
        })
        .unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        assert_eq!(found.leaves.len(), 1);
        assert_eq!(found.pending_creates, Vec::<PathBuf>::new());
        found.discard().unwrap();
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    #[ignore = "loads the whole suite with spawns; run with --include-ignored"]
    fn an_abandoned_journal_is_found_while_other_threads_spawn() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        use std::sync::Arc;
        let stop = Arc::new(AtomicBool::new(false));
        let spawners: Vec<_> = (0..4)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut n = 0u64;
                    while !stop.load(SeqCst) {
                        let _ = std::process::Command::new("true").status();
                        n += 1;
                    }
                    n
                })
            })
            .collect();
        let tmp = std::env::temp_dir().join(format!("drake-abandon-spawn-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let mut missing = 0;
        for _ in 0..300 {
            let id = Uuid::new_v4();
            let mut log = RecoveryLog::begin(id, JobKind::Copy);
            log.record_leaf(&Leaf::created("/a/x".into(), "/b/x".into()))
                .unwrap();
            log.abandon_without_cleanup();
            match find_by_id(id) {
                Some(job) => job.discard().unwrap(),
                None => missing += 1,
            }
        }
        stop.store(true, SeqCst);
        let spawned: u64 = spawners.into_iter().map(|t| t.join().unwrap()).sum();
        let _ = fs::remove_dir_all(tmp);
        assert!(
            spawned > 100,
            "the spawners ran alongside: {spawned} spawns"
        );
        assert_eq!(missing, 0, "abandoned journals not found");
    }

    #[test]
    fn uncommitted_creation_never_deletes_an_occupant() {
        let tmp = std::env::temp_dir().join(format!("drake-create-intent-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let dst = tmp.join("destination/item");
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        log.record_create_intent(&dst).unwrap();
        fs::write(&dst, b"UNPROVEN").unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        assert_eq!(found.pending_creates, vec![dst.clone()]);
        assert!(found.revert().is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"UNPROVEN");
        assert!(found.journal.exists());
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn interrupted_copy_reverts_its_part_file_and_empty_dir() {
        let tmp = std::env::temp_dir().join(format!("drake-part-revert-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let root = tmp.join("destination/tree");
        let file = root.join("big.bin");
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        log.ensure_ready().unwrap();
        log.record_create_intent(&root).unwrap();
        fs::create_dir_all(&root).unwrap();
        log.record_create_intent(&file).unwrap();
        let part = crate::ops::transfer::part_path(&file, &id.to_string());
        fs::write(&part, b"HALF").unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        found.revert().unwrap();
        assert!(!part.exists());
        assert!(!root.exists());
        assert!(tmp.join("destination").exists());
        assert!(!found.journal.exists());
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn pending_dir_with_foreign_content_stays_a_conflict() {
        let tmp = std::env::temp_dir().join(format!("drake-part-conflict-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let root = tmp.join("destination/tree");
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        log.ensure_ready().unwrap();
        log.record_create_intent(&root).unwrap();
        fs::create_dir_all(&root).unwrap();
        let file = root.join("item");
        log.record_create_intent(&file).unwrap();
        fs::write(root.join("unrelated"), b"KEEP").unwrap();
        fs::write(
            crate::ops::transfer::part_path(&file, &id.to_string()),
            b"HALF",
        )
        .unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        assert!(found.revert().is_err());
        assert_eq!(fs::read(root.join("unrelated")).unwrap(), b"KEEP");
        assert!(!crate::ops::transfer::part_path(&file, &id.to_string()).exists());
        assert!(found.journal.exists());
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn source_delete_intent_requires_manual_resolution() {
        let tmp = std::env::temp_dir().join(format!("drake-delete-intent-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Move);
        log.record_delete_intent(&tmp.join("src"), &tmp.join("dst"))
            .unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        assert_eq!(found.pending_deletes.len(), 1);
        assert!(found.revert().is_err());
        assert!(found.journal.exists());
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn existing_merge_directory_does_not_claim_creation() {
        let tmp = std::env::temp_dir().join(format!("drake-existing-dir-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let root = tmp.join("merge");
        let child = root.join("new");
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        log.record_create_intent(&root).unwrap();
        log.record_existing_directory(&root).unwrap();
        log.record_create_intent(&child).unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        assert_eq!(found.pending_creates, vec![child]);
        found.discard().unwrap();
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn partial_move_deletions_survive_journal_restart() {
        let tmp = std::env::temp_dir().join(format!("drake-partial-journal-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let src = tmp.join("src/item");
        let dst = tmp.join("dst/item");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(&dst, b"RECOVER ME").unwrap();
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Move);
        log.ensure_ready().unwrap();
        log.record_leaf(&Leaf {
            src: src.clone(),
            dst: dst.clone(),
            provenance: Provenance::PartialMove {
                staged: vec![],
                added: vec![dst.clone()],
                deleted: vec![src.clone()],
            },
        })
        .unwrap();
        log.abandon_without_cleanup();
        let found = find_by_id(id).unwrap();
        assert!(matches!(&found.leaves[0].provenance,
            Provenance::PartialMove { deleted, .. } if deleted == std::slice::from_ref(&src)));
        found.revert().unwrap();
        assert_eq!(fs::read(&src).unwrap(), b"RECOVER ME");
        assert!(!dst.exists());
        assert!(!found.journal.exists());
        drop(found);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn journal_collision_never_truncates_existing_recovery() {
        let tmp = std::env::temp_dir().join(format!("drake-journal-collision-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let id = Uuid::new_v4();
        let first = RecoveryLog::begin(id, JobKind::Copy);
        first.ensure_ready().unwrap();
        let before = fs::read(&first.path).unwrap();
        let second = RecoveryLog::begin(id, JobKind::Move);
        assert!(second.ensure_ready().is_err());
        assert_eq!(fs::read(&first.path).unwrap(), before);
        drop(second);
        drop(first);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn recovery_never_discards_an_unrecorded_backup() {
        let tmp = std::env::temp_dir().join(format!("drake-orphan-backup-{}", Uuid::new_v4()));
        set_jobs_base_for_test(tmp.clone());
        let id = Uuid::new_v4();
        let log = RecoveryLog::begin(id, JobKind::Copy);
        log.ensure_ready().unwrap();
        let staging = log.staging_dir();
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("000000"), b"ORIGINAL").unwrap();
        log.abandon_without_cleanup();
        let job = find_by_id(id).unwrap();
        assert!(job.revert().is_err());
        assert!(job.journal.exists());
        assert_eq!(fs::read(staging.join("000000")).unwrap(), b"ORIGINAL");
        drop(job);
        fs::remove_dir_all(tmp).unwrap();
    }

    fn find_by_id(id: Uuid) -> Option<IncompleteJob> {
        let stem = id.to_string();
        scan_after_drop()
            .jobs
            .into_iter()
            .find(|j| j.journal.file_stem().and_then(|s| s.to_str()) == Some(stem.as_str()))
    }

    #[test]
    fn crash_during_source_deletion_restores_only_missing_entries() {
        let root = std::env::temp_dir().join(format!("drake-delete-crash-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        for name in ["a", "b"] {
            fs::write(src.join(name), name).unwrap();
            fs::write(dst.join(name), name).unwrap();
        }
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Move);
        log.ensure_ready().unwrap();
        log.record_delete_plan(&Leaf {
            src: src.clone(),
            dst: dst.clone(),
            provenance: Provenance::PartialMove {
                staged: vec![],
                added: vec![dst.clone(), dst.join("a"), dst.join("b")],
                deleted: vec![],
            },
        })
        .unwrap();
        log.record_delete_entry_intent(&src.join("a")).unwrap();
        fs::remove_file(src.join("a")).unwrap();
        log.record_delete_entry_done(&src.join("a")).unwrap();
        log.record_delete_entry_intent(&src.join("b")).unwrap();
        log.abandon_without_cleanup();

        let job = find_by_id(id).unwrap();
        assert_eq!(job.pending_deletes.len(), 0);
        job.revert().unwrap();
        assert_eq!(fs::read(src.join("a")).unwrap(), b"a");
        assert_eq!(fs::read(src.join("b")).unwrap(), b"b");
        assert!(!dst.exists());
        drop(job);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn crash_after_unlink_before_done_restores_missing_source() {
        let root = std::env::temp_dir().join(format!("drake-delete-intent-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(&root).unwrap();
        fs::write(&src, b"content").unwrap();
        fs::write(&dst, b"content").unwrap();
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Move);
        log.ensure_ready().unwrap();
        log.record_delete_plan(&Leaf {
            src: src.clone(),
            dst: dst.clone(),
            provenance: Provenance::PartialMove {
                staged: vec![],
                added: vec![dst.clone()],
                deleted: vec![],
            },
        })
        .unwrap();
        log.record_delete_entry_intent(&src).unwrap();
        fs::remove_file(&src).unwrap();
        log.abandon_without_cleanup();
        let job = find_by_id(id).unwrap();
        job.revert().unwrap();
        assert_eq!(fs::read(&src).unwrap(), b"content");
        assert!(!dst.exists());
        drop(job);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn changed_copy_after_unclosed_unlink_intent_is_retained() {
        let root = std::env::temp_dir().join(format!("drake-delete-conflict-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        fs::create_dir_all(&root).unwrap();
        let src = root.join("src");
        let dst = root.join("dst");
        fs::write(&src, b"original").unwrap();
        fs::write(&dst, b"original").unwrap();
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Move);
        log.ensure_ready().unwrap();
        log.record_delete_plan(&Leaf {
            src: src.clone(),
            dst: dst.clone(),
            provenance: Provenance::PartialMove {
                staged: vec![],
                added: vec![dst.clone()],
                deleted: vec![],
            },
        })
        .unwrap();
        log.record_delete_entry_intent(&src).unwrap();
        fs::write(&dst, b"changed").unwrap();
        log.abandon_without_cleanup();
        let job = find_by_id(id).unwrap();
        assert!(job.revert().is_err());
        assert_eq!(fs::read(&src).unwrap(), b"original");
        assert_eq!(fs::read(&dst).unwrap(), b"changed");
        assert!(job.journal.exists());
        drop(job);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn journal_survives_crash_and_finish_removes_it() {
        let tmp = std::env::temp_dir().join(format!("drake-recovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        set_jobs_base_for_test(tmp.clone());

        let crashed = Uuid::new_v4();
        let mut log = RecoveryLog::begin(crashed, JobKind::Copy);
        log.record_leaf(&Leaf::created("/a/x".into(), "/b/x".into()))
            .unwrap();
        log.record_leaf(&Leaf::created("/a/y".into(), "/b/y".into()))
            .unwrap();
        log.abandon_without_cleanup();

        let found = find_by_id(crashed).expect("crashed journal should be found");
        assert_eq!(found.kind, JobKind::Copy);
        assert_eq!(found.leaves.len(), 2);
        assert_eq!(found.leaves[1].dst, PathBuf::from("/b/y"));

        found.discard().unwrap();
        assert!(find_by_id(crashed).is_none());

        let clean = Uuid::new_v4();
        let mut log = RecoveryLog::begin(clean, JobKind::Move);
        log.record_leaf(&Leaf::created("/a".into(), "/b".into()))
            .unwrap();
        log.finish().unwrap();
        assert!(find_by_id(clean).is_none());
    }

    #[test]
    fn failed_journal_init_leaves_no_journal() {
        let root = std::env::temp_dir().join(format!("drake-failed-init-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let dir = jobs_dir();
        let id = Uuid::new_v4();
        // The first barrier on the jobs dir belongs to its creation, the second
        // makes the header and kind records durable.
        let probe = super::super::durability::TestProbe::start_after(dir.clone(), 5, 1);
        let log = RecoveryLog::begin(id, JobKind::Copy);
        drop(probe);
        assert!(log.ensure_ready().is_err());
        drop(log);
        assert!(!dir.join(format!("{id}.journal")).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupt_leaf_count_is_retained_not_allocated() {
        let root = std::env::temp_dir().join(format!("drake-corrupt-count-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let corrupt = Uuid::new_v4();
        let mut log = RecoveryLog::begin(corrupt, JobKind::Copy);
        let huge = (usize::MAX / 2).to_string();
        let mut rec = b"leaf\0/src/dir\0/dst/dir\0merged\0".to_vec();
        rec.extend_from_slice(huge.as_bytes());
        rec.extend_from_slice(b"\0");
        log.write_record(&rec).unwrap();
        log.abandon_without_cleanup();
        let valid = Uuid::new_v4();
        let mut log = RecoveryLog::begin(valid, JobKind::Copy);
        log.record_leaf(&Leaf::created(root.join("src"), root.join("dst")))
            .unwrap();
        log.abandon_without_cleanup();

        let scan = scan_after_drop();
        let stem = |j: &IncompleteJob| {
            j.journal
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
        };
        assert!(scan.jobs.iter().any(|j| stem(j) == Some(valid.to_string())));
        assert!(!scan
            .jobs
            .iter()
            .any(|j| stem(j) == Some(corrupt.to_string())));
        drop(scan);
        assert!(jobs_dir().join(format!("{corrupt}.journal")).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_complete_leaf_retains_the_journal_and_its_staging() {
        let root = std::env::temp_dir().join(format!("drake-malformed-leaf-{}", Uuid::new_v4()));
        set_jobs_base_for_test(root.join("data"));
        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        let staging = log.staging_dir();
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("000000"), b"backup").unwrap();
        log.record_leaf(&Leaf::created(root.join("src"), root.join("dst")))
            .unwrap();
        log.write_record(b"leaf\0/src/x\0/dst/x\0bogus\0").unwrap();
        log.abandon_without_cleanup();
        assert!(find_by_id(id).is_none(), "a corrupt journal is not offered");
        assert!(jobs_dir().join(format!("{id}.journal")).exists());
        assert_eq!(fs::read(staging.join("000000")).unwrap(), b"backup");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn torn_final_leaf_is_skipped_and_the_job_offered() {
        use std::io::Write as _;
        for torn in [
            &b"leaf\0/src/x\0/dst/x\0repl"[..],
            b"leaf\0/src/x\0/dst/x\0replaced\0",
        ] {
            let root = std::env::temp_dir().join(format!("drake-torn-leaf-{}", Uuid::new_v4()));
            set_jobs_base_for_test(root.join("data"));
            let id = Uuid::new_v4();
            let mut log = RecoveryLog::begin(id, JobKind::Copy);
            log.record_leaf(&Leaf::created(root.join("src"), root.join("dst")))
                .unwrap();
            log.abandon_without_cleanup();
            OpenOptions::new()
                .append(true)
                .open(jobs_dir().join(format!("{id}.journal")))
                .unwrap()
                .write_all(torn)
                .unwrap();
            let job = find_by_id(id).expect("a torn final record keeps the job offered");
            assert_eq!(job.leaves.len(), 1);
            drop(job);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn malformed_complete_record_of_any_kind_retains_the_journal() {
        for bad in [
            &b"delete-plan\0/src/x\0/dst/x\0bogus\0"[..],
            b"delete-plan\0/src/x\0",
            b"stage-intent\x00000000\x00",
            b"stage-intent\0\xff\0/dst/x\0",
            b"create-intent\0",
            b"create-intent\0/dst/x\0/dst/y\0",
            b"existing-dir\0",
            b"delete-intent\0/src/x\0",
            b"delete-entry-intent\0",
            b"delete-entry-done\0",
            b"kind\0copy\0move\0",
            b"done\0extra\0",
            b"lea\x01\0/src/x\0/dst/x\0created\0",
        ] {
            let root = std::env::temp_dir().join(format!("drake-malformed-{}", Uuid::new_v4()));
            set_jobs_base_for_test(root.join("data"));
            let id = Uuid::new_v4();
            let mut log = RecoveryLog::begin(id, JobKind::Move);
            log.record_leaf(&Leaf::created(root.join("src"), root.join("dst")))
                .unwrap();
            log.write_record(bad).unwrap();
            log.record_create_intent(&root.join("dst2")).unwrap();
            log.abandon_without_cleanup();
            let offered = find_by_id(id).is_some();
            let kept = jobs_dir().join(format!("{id}.journal")).exists();
            fs::remove_dir_all(root).unwrap();
            assert!(
                !offered,
                "a corrupt record was skipped: {}",
                String::from_utf8_lossy(bad)
            );
            assert!(kept, "the corrupt journal is kept");
        }
    }

    #[test]
    fn torn_final_record_of_any_kind_is_skipped_and_the_job_offered() {
        use std::io::Write as _;
        for torn in [
            &b"delete-plan\0/src/x\0/dst/x\0partial-mo"[..],
            b"stage-intent\x00000000\x00",
            b"delete-intent\0/src/x\0/ds",
            b"create-int",
        ] {
            let root = std::env::temp_dir().join(format!("drake-torn-{}", Uuid::new_v4()));
            set_jobs_base_for_test(root.join("data"));
            let id = Uuid::new_v4();
            let mut log = RecoveryLog::begin(id, JobKind::Move);
            log.record_leaf(&Leaf::created(root.join("src"), root.join("dst")))
                .unwrap();
            log.abandon_without_cleanup();
            OpenOptions::new()
                .append(true)
                .open(jobs_dir().join(format!("{id}.journal")))
                .unwrap()
                .write_all(torn)
                .unwrap();
            let offered = find_by_id(id).map(|job| job.leaves.len());
            fs::remove_dir_all(root).unwrap();
            assert_eq!(
                offered,
                Some(1),
                "a torn final record retained the job: {}",
                String::from_utf8_lossy(torn)
            );
        }
    }

    #[test]
    fn journal_v3_roundtrips_provenance_and_tabbed_names() {
        let tmp = std::env::temp_dir().join(format!("drake-recovery-v2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        set_jobs_base_for_test(tmp.clone());

        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        let tabbed = PathBuf::from("/dst/we\tird\nname");
        log.record_leaf(&Leaf {
            src: "/src/a".into(),
            dst: tabbed.clone(),
            provenance: Provenance::Replaced {
                staged: StagedRef {
                    slot: "000000".into(),
                    victim: tabbed.clone(),
                },
            },
        })
        .unwrap();
        log.record_leaf(&Leaf {
            src: "/src/dir".into(),
            dst: "/dst/dir".into(),
            provenance: Provenance::Merged {
                staged: vec![StagedRef {
                    slot: "000001".into(),
                    victim: "/dst/dir/x".into(),
                }],
                added: vec!["/dst/dir/y".into(), "/dst/dir/z".into()],
            },
        })
        .unwrap();
        log.abandon_without_cleanup();

        let found = find_by_id(id).expect("v2 journal found");
        assert_eq!(found.kind, JobKind::Copy);
        assert_eq!(found.leaves.len(), 2);
        assert_eq!(found.leaves[0].dst, tabbed);
        match &found.leaves[0].provenance {
            Provenance::Replaced { staged } => {
                assert_eq!(staged.slot, "000000");
                assert_eq!(staged.victim, tabbed);
            }
            other => panic!("expected Replaced, got {other:?}"),
        }
        match &found.leaves[1].provenance {
            Provenance::Merged { staged, added } => {
                assert_eq!(staged.len(), 1);
                assert_eq!(staged[0].victim, PathBuf::from("/dst/dir/x"));
                assert_eq!(
                    added,
                    &vec![PathBuf::from("/dst/dir/y"), PathBuf::from("/dst/dir/z")]
                );
            }
            other => panic!("expected Merged, got {other:?}"),
        }
        found.discard().unwrap();
    }

    #[test]
    fn finish_keeps_staging_for_undo_rolled_back_sweeps_it() {
        let tmp = std::env::temp_dir().join(format!("drake-recovery-keep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        set_jobs_base_for_test(tmp.clone());

        let a = Uuid::new_v4();
        let log = RecoveryLog::begin(a, JobKind::Copy);
        let staging = log.staging_dir();
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("000000"), b"VICTIM").unwrap();
        log.finish().unwrap();
        assert!(
            staging.join("000000").exists(),
            "clean finish must keep staged victims for undo"
        );
        assert!(find_by_id(a).is_none(), "journal dropped on clean finish");

        let b = Uuid::new_v4();
        let log = RecoveryLog::begin(b, JobKind::Copy);
        let staging_b = log.staging_dir();
        fs::create_dir_all(&staging_b).unwrap();
        fs::write(staging_b.join("000000"), b"VICTIM").unwrap();
        log.finish_rolled_back().unwrap();
        assert!(!staging_b.exists(), "rolled-back finish sweeps staging");
    }

    #[test]
    fn journal_v1_backcompat_parses_as_created() {
        let tmp = std::env::temp_dir().join(format!("drake-recovery-v1-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        set_jobs_base_for_test(tmp.clone());
        let dir = jobs_dir_for_test();

        let id = Uuid::new_v4();
        let path = dir.join(format!("{id}.journal"));
        fs::write(&path, "kind\tcopy\nleaf\t/a/x\t/b/x\nleaf\t/a/y\t/b/y\n").unwrap();

        let found = find_by_id(id).expect("v1 journal found");
        assert_eq!(found.kind, JobKind::Copy);
        assert_eq!(found.leaves.len(), 2);
        assert!(matches!(found.leaves[0].provenance, Provenance::Created));
        assert_eq!(found.leaves[1].dst, PathBuf::from("/b/y"));
        found.discard().unwrap();
    }

    #[test]
    fn live_journal_is_skipped_until_finished() {
        let tmp = std::env::temp_dir().join(format!("drake-recovery-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        set_jobs_base_for_test(tmp.clone());

        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Copy);
        log.record_leaf(&Leaf::created("/a/x".into(), "/b/x".into()))
            .unwrap();
        let scan = scan_incomplete();
        assert!(
            scan.jobs.is_empty(),
            "a live (locked) journal must not be offered"
        );
        assert_eq!(scan.held.len(), 1, "the live journal is listed as held");
        drop(scan);
        log.finish().unwrap();
        assert!(find_by_id(id).is_none(), "a finished journal is gone");
    }

    #[test]
    fn abandoned_journal_is_offered() {
        let tmp = std::env::temp_dir().join(format!("drake-recovery-aband-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        set_jobs_base_for_test(tmp.clone());

        let id = Uuid::new_v4();
        let mut log = RecoveryLog::begin(id, JobKind::Move);
        log.record_leaf(&Leaf::created("/a/x".into(), "/b/x".into()))
            .unwrap();
        log.abandon_without_cleanup();

        let found = find_by_id(id).expect("an abandoned journal must be offered");
        assert_eq!(found.kind, JobKind::Move);
        assert_eq!(found.leaves.len(), 1);
        found.discard().unwrap();
        assert!(find_by_id(id).is_none(), "discard removes it");
    }
}
