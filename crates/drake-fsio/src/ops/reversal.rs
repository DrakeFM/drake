use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::journal_claim::{self, Claim, Current, JournalClaim};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    durability,
    edit::FileEdit,
    transfer::Progress,
    undo::{Breakage, Direction, Edit, MaybeErr},
};

const MAX_ENTRIES: usize = 1_000_000;
const MAX_JOURNAL: u64 = 256 * 1024 * 1024;
/// Most nodes a trashed folder may have to be undone by an atomic move with a
/// per-node check; a larger one takes the before-image path.
const MAX_TREE_NODES: usize = 100_000;
const PREFIX: &[u8] = b"v\x004\0\0";

thread_local! {
    static ACTIVE: RefCell<Option<Rc<RefCell<Log>>>> = const { RefCell::new(None) };
    static DEPTH: RefCell<usize> = const { RefCell::new(0) };
    static PROGRESS: RefCell<Option<Arc<Progress>>> = const { RefCell::new(None) };
    static STOP: std::cell::Cell<Stop> = const { std::cell::Cell::new(Stop::Running) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Running,
    Cancelled,
    Failed,
}

fn stop_first(reason: Stop) {
    if active() && STOP.with(std::cell::Cell::get) == Stop::Running {
        STOP.with(|s| s.set(reason));
    }
}

pub(crate) fn note_cancel() {
    stop_first(Stop::Cancelled);
}

pub(crate) fn note_failure() {
    stop_first(Stop::Failed);
}

pub(crate) fn checkpoint() -> io::Result<()> {
    if current_progress().is_some_and(|p| p.is_cancelled()) {
        note_cancel();
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "reversal cancelled",
        ));
    }
    Ok(())
}

pub(crate) fn current_progress() -> Option<Arc<Progress>> {
    PROGRESS.with(|p| p.borrow().clone())
}

pub(crate) struct Preparation(Option<(Arc<Progress>, bool)>);
pub(crate) fn preparation() -> Preparation {
    let Some(shared) = current_progress().filter(|_| active()) else {
        return Preparation(None);
    };
    let was_preparing = shared.preparing();
    shared.set_preparing(true);
    let private = Arc::new(Progress::sharing_cancel(&shared));
    PROGRESS.with(|p| *p.borrow_mut() = Some(private));
    Preparation(Some((shared, was_preparing)))
}
impl Drop for Preparation {
    fn drop(&mut self) {
        if let Some((shared, was_preparing)) = self.0.take() {
            shared.set_preparing(was_preparing);
            PROGRESS.with(|slot| *slot.borrow_mut() = Some(shared));
        }
    }
}

fn raw(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}
fn path(bytes: &[u8]) -> PathBuf {
    std::ffi::OsString::from_vec(bytes.to_vec()).into()
}
fn error(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(message.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Identity {
    dev: u64,
    ino: u64,
    mode: u32,
    size: u64,
    uid: u32,
    gid: u32,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
}
impl Identity {
    fn directory(&self) -> bool {
        self.mode & 0o170_000 == 0o040_000
    }
    fn same(&self, other: &Self) -> bool {
        if self.directory() && other.directory() {
            // Child compensation changes directory times. Empty-only removal
            // independently refuses unrelated children.
            self.dev == other.dev
                && self.ino == other.ino
                && self.mode == other.mode
                && self.uid == other.uid
                && self.gid == other.gid
        } else {
            self == other
        }
    }
    fn renamed(&self, other: &Self) -> bool {
        self.dev == other.dev
            && self.ino == other.ino
            && self.mode == other.mode
            && self.uid == other.uid
            && self.gid == other.gid
            && (self.directory()
                || (self.size == other.size
                    && self.mtime == other.mtime
                    && self.mtime_ns == other.mtime_ns))
    }
}
fn identity(p: &Path) -> io::Result<Option<Identity>> {
    match fs::symlink_metadata(p) {
        Ok(m) => Ok(Some(Identity {
            dev: m.dev(),
            ino: m.ino(),
            mode: m.mode(),
            size: m.size(),
            uid: m.uid(),
            gid: m.gid(),
            mtime: m.mtime(),
            mtime_ns: m.mtime_nsec(),
            ctime: m.ctime(),
            ctime_ns: m.ctime_nsec(),
        })),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(error(format!("inspect {}: {e}", p.display()))),
    }
}
fn matches(a: Option<&Identity>, b: Option<&Identity>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.same(b),
        _ => false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    path: Vec<u8>,
    before: Option<Identity>,
    slot: Option<String>,
    backup: Option<Identity>,
    #[serde(default)]
    hardlink: Option<Vec<u8>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "record", deny_unknown_fields)]
enum Record {
    AtomicIntent {
        index: usize,
        from: Vec<u8>,
        to: Vec<u8>,
        before: Identity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nodes: Option<Vec<(Vec<u8>, Identity)>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trash_record: Option<(Vec<u8>, Identity)>,
        /// The first hop of a case-only rename: the name its second hop gives
        /// the entry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        case_target: Option<Vec<u8>>,
    },
    AtomicDone {
        index: usize,
        after: Option<Identity>,
    },
    AtomicRestore {
        index: usize,
    },
    AtomicRestored {
        index: usize,
        state: Identity,
    },
    Header {
        id: Uuid,
        direction: String,
        edit: serde_json::Value,
        operands: Vec<Vec<u8>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Vec<u8>>,
    },
    Intent {
        step: usize,
        entries: Vec<Entry>,
    },
    Enroll {
        step: usize,
        entries: Vec<Entry>,
    },
    Observed {
        step: usize,
        after: Vec<Option<Identity>>,
    },
    Done {
        step: usize,
    },
    TrashIntent {
        step: usize,
    },
    TrashDone {
        step: usize,
    },
    TrashRef {
        src: Vec<u8>,
        info: Vec<u8>,
        payload: Vec<u8>,
        dev: u64,
        ino: u64,
    },
    LeafApplied {
        index: usize,
        leaf: serde_json::Value,
    },
    PartIntent {
        path: Vec<u8>,
    },
    RestoreIntent {
        step: usize,
        entry: usize,
    },
    Restored {
        step: usize,
        entry: usize,
        state: Option<Identity>,
    },
    DirReconstructed {
        step: usize,
        entry: usize,
        state: Option<Identity>,
    },
    Settled {
        disposition: String,
    },
    Outcome {
        disposition: String,
        breakage: String,
        retry: Option<Uuid>,
        edit: Vec<u8>,
    },
}
#[derive(Debug, Clone)]
struct Step {
    entries: Vec<Entry>,
    after: Option<Vec<Option<Identity>>>,
    done: bool,
}
#[derive(Debug, Clone)]
struct AtomicMove {
    from: Vec<u8>,
    to: Vec<u8>,
    before: Identity,
    nodes: Option<Vec<(Vec<u8>, Identity)>>,
    trash_record: Option<(Vec<u8>, Identity)>,
    case_target: Option<Vec<u8>>,
    after: Option<Identity>,
    done: bool,
    restoring: bool,
    restored: Option<Identity>,
}
#[derive(Debug, Clone, Copy)]
enum Mutation {
    Step(usize),
    Atomic(usize),
}
/// The latest compensation record naming a path, as `compensated_matches` needs it.
#[derive(Debug, Clone)]
enum CompRef {
    AtomicFrom {
        index: usize,
        state: Identity,
    },
    AtomicTo,
    Restored {
        step: usize,
        entry: usize,
        state: Option<Identity>,
    },
}
#[derive(Debug)]
pub(crate) struct Journal {
    moves: Vec<AtomicMove>,
    order: Vec<Mutation>,
    records: Vec<Record>,
    steps: Vec<Step>,
    pub(crate) direction: String,
    settled: Option<String>,
    restored: BTreeMap<(usize, usize), Option<Identity>>,
    reconstructed: BTreeMap<(usize, usize), Option<Identity>>,
    restoring: BTreeSet<(usize, usize)>,
    trash_pending: BTreeSet<usize>,
    /// Trash records in the order of each source's last record; a repeated source
    /// empties its earlier slot, as `retain` followed by `push` would.
    trash_refs: Vec<Option<super::edit::TrashRef>>,
    trash_ref_slot: BTreeMap<Vec<u8>, usize>,
    /// Per path, the latest compensation record that names it, in record order.
    last_compensation: std::collections::HashMap<Vec<u8>, CompRef>,
    applied: BTreeMap<usize, serde_json::Value>,
    valid_len: u64,
    parts: BTreeSet<Vec<u8>>,
    outcome: Option<ResolvedOutcome>,
    origin: Option<FileEdit>,
}

#[derive(Debug, Clone)]
pub struct ResolvedOutcome {
    pub disposition: String,
    pub breakage: Breakage,
    pub retry: Option<Uuid>,
    pub edit: Option<FileEdit>,
}

impl Journal {
    #[cfg(test)]
    pub(crate) fn read(p: &Path) -> io::Result<Self> {
        let f = File::open(p)?;
        if f.metadata()?.len() > MAX_JOURNAL {
            return Err(error("reversal journal exceeds size limit"));
        }
        Self::parse(&fs::read(p)?)
    }

    pub(crate) fn read_claimed(claim: &JournalClaim) -> io::Result<Self> {
        Self::parse(&claim.bytes(MAX_JOURNAL)?)
    }

    pub(crate) fn parse(bytes: &[u8]) -> io::Result<Self> {
        if !bytes.starts_with(PREFIX) {
            return Err(error("unsupported reversal journal version"));
        }
        let mut j = Self {
            moves: Vec::new(),
            order: Vec::new(),
            records: Vec::new(),
            steps: Vec::new(),
            direction: String::new(),
            settled: None,
            restored: BTreeMap::new(),
            reconstructed: BTreeMap::new(),
            restoring: BTreeSet::new(),
            trash_pending: BTreeSet::new(),
            trash_refs: Vec::new(),
            trash_ref_slot: BTreeMap::new(),
            last_compensation: std::collections::HashMap::new(),
            applied: BTreeMap::new(),
            valid_len: PREFIX.len() as u64,
            parts: BTreeSet::new(),
            outcome: None,
            origin: None,
        };
        let mut start = PREFIX.len();
        while start < bytes.len() {
            if j.settled.is_some() {
                return Err(error(
                    "data after reversal settlement; manual resolution required",
                ));
            }
            let Some(len) = bytes[start..].windows(2).position(|w| w == b"\0\0") else {
                break;
            };
            let r: Record = serde_json::from_slice(&bytes[start..start + len])
                .map_err(|e| error(format!("invalid reversal record: {e}")))?;
            j.accept(r)?;
            start += len + 2;
            j.valid_len = start as u64;
        }
        if j.direction.is_empty() {
            return Err(error("missing reversal header"));
        }
        Ok(j)
    }
    fn accept(&mut self, record: Record) -> io::Result<()> {
        match &record {
            Record::AtomicIntent {
                index,
                from,
                to,
                before,
                nodes,
                trash_record,
                case_target,
            } => {
                if self.direction.is_empty() || *index != self.moves.len() || *index >= MAX_ENTRIES
                {
                    return Err(error("invalid atomic move intent"));
                }
                validate_path(from)?;
                validate_path(to)?;
                if let Some((info, _)) = trash_record {
                    validate_path(info)?;
                }
                if let Some(target) = case_target {
                    validate_path(target)?;
                }
                if nodes.as_ref().is_some_and(|n| n.len() > MAX_TREE_NODES) {
                    return Err(error("atomic move node list too large"));
                }
                self.moves.push(AtomicMove {
                    from: from.clone(),
                    to: to.clone(),
                    before: before.clone(),
                    nodes: nodes.clone(),
                    trash_record: trash_record.clone(),
                    case_target: case_target.clone(),
                    after: None,
                    done: false,
                    restoring: false,
                    restored: None,
                });
                self.order.push(Mutation::Atomic(*index));
            }
            Record::AtomicDone { index, after } => {
                let m = self
                    .moves
                    .get_mut(*index)
                    .ok_or_else(|| error("unknown atomic move"))?;
                if m.done || after.as_ref().is_some_and(|a| !m.before.renamed(a)) {
                    return Err(error("invalid atomic completion"));
                }
                m.after.clone_from(after);
                m.done = true;
            }
            Record::AtomicRestore { index } => {
                self.moves
                    .get_mut(*index)
                    .ok_or_else(|| error("unknown atomic compensation"))?
                    .restoring = true;
            }
            Record::AtomicRestored { index, state } => {
                let m = self
                    .moves
                    .get_mut(*index)
                    .ok_or_else(|| error("unknown atomic compensation result"))?;
                if !m.restoring || !m.before.renamed(state) {
                    return Err(error("invalid atomic compensation result"));
                }
                m.restored = Some(state.clone());
            }
            Record::Header {
                id: _,
                direction,
                operands,
                edit,
                origin,
            } => {
                if let Some(bytes) = origin {
                    self.origin = Some(
                        super::reversal_helper::wire::decode_edit(bytes)
                            .map_err(|e| error(format!("invalid reversal origin edit: {e}")))?,
                    );
                }
                if !self.records.is_empty() || !matches!(direction.as_str(), "Undo" | "Redo") {
                    return Err(error("invalid reversal header"));
                }
                if !matches!(
                    edit.get("variant").and_then(serde_json::Value::as_str),
                    Some(
                        "Job"
                            | "Rename"
                            | "Trash"
                            | "TrashBatch"
                            | "TrashExact"
                            | "MkDir"
                            | "Touch"
                            | "PastedBytes"
                            | "Symlink"
                            | "Hardlink"
                            | "LinkReplaced"
                    )
                ) {
                    return Err(error("unknown reversal edit variant"));
                }
                for p in operands {
                    validate_path(p)?;
                }
                self.direction.clone_from(direction);
            }
            Record::Intent { step, entries } => {
                if self.direction.is_empty()
                    || *step != self.steps.len()
                    || entries.len() > MAX_ENTRIES
                {
                    return Err(error("invalid reversal step"));
                }
                for e in entries {
                    validate_path(&e.path)?;
                    if let Some(p) = &e.hardlink {
                        validate_path(p)?;
                    }
                    if let Some(s) = &e.slot {
                        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
                            return Err(error("invalid reversal backup slot"));
                        }
                    }
                    if e.before.is_some() != e.slot.is_some()
                        || e.slot.is_some() != e.backup.is_some()
                    {
                        return Err(error("incomplete reversal before image"));
                    }
                }
                self.steps.push(Step {
                    entries: entries.clone(),
                    after: None,
                    done: false,
                });
                self.order.push(Mutation::Step(*step));
            }
            Record::Observed { step, after } => {
                let s = self
                    .steps
                    .get_mut(*step)
                    .ok_or_else(|| error("unknown reversal step"))?;
                if s.after.is_some() || after.len() != s.entries.len() {
                    return Err(error("invalid step observation"));
                }
                s.after = Some(after.clone());
            }
            Record::Enroll { step, entries } => {
                let s = self
                    .steps
                    .get_mut(*step)
                    .ok_or_else(|| error("unknown extended step"))?;
                if s.after.is_some() || s.entries.len().saturating_add(entries.len()) > MAX_ENTRIES
                {
                    return Err(error("invalid step extension"));
                }
                for e in entries {
                    validate_path(&e.path)?;
                    if e.before.is_some()
                        || e.slot.is_some()
                        || e.backup.is_some()
                        || s.entries.iter().any(|old| old.path == e.path)
                    {
                        return Err(error("invalid new staging entry"));
                    }
                }
                s.entries.extend(entries.clone());
            }
            Record::Done { step } => {
                let s = self
                    .steps
                    .get_mut(*step)
                    .ok_or_else(|| error("unknown completed step"))?;
                if s.after.is_none() || s.done {
                    return Err(error("completion without observation"));
                }
                s.done = true;
            }
            Record::RestoreIntent { step, entry } => {
                if self
                    .steps
                    .get(*step)
                    .and_then(|s| s.entries.get(*entry))
                    .is_none()
                {
                    return Err(error("unknown compensation entry"));
                }
                self.restoring.insert((*step, *entry));
            }
            Record::TrashIntent { step } => {
                if *step >= self.steps.len() {
                    return Err(error("Trash intent without before image"));
                }
                self.trash_pending.insert(*step);
            }
            Record::TrashDone { step } => {
                if !self.trash_pending.remove(step) {
                    return Err(error("Trash mapping without intent"));
                }
            }
            Record::TrashRef {
                src,
                info,
                payload,
                dev,
                ino,
            } => {
                for p in [src, info, payload] {
                    validate_path(p)?;
                }
                if let Some(old) = self
                    .trash_ref_slot
                    .insert(src.clone(), self.trash_refs.len())
                {
                    self.trash_refs[old] = None;
                }
                self.trash_refs.push(Some(super::edit::TrashRef {
                    src: path(src),
                    info: path(info),
                    payload: path(payload),
                    dev: *dev,
                    ino: *ino,
                }));
            }
            Record::LeafApplied { index, leaf } => {
                if *index >= MAX_ENTRIES || self.applied.insert(*index, leaf.clone()).is_some() {
                    return Err(error("invalid replay leaf completion"));
                }
            }
            Record::PartIntent { path: p } => {
                validate_path(p)?;
                let Some(Record::Header { id, .. }) = self.records.first() else {
                    return Err(error("part intent without header"));
                };
                let filename = path(p)
                    .file_name()
                    .ok_or_else(|| error("missing part filename"))?
                    .as_bytes()
                    .to_vec();
                if !filename.starts_with(b".")
                    || !filename.ends_with(format!(".drake-{id}.part").as_bytes())
                {
                    return Err(error("part filename does not identify its reversal"));
                }
                self.parts.insert(p.clone());
            }
            Record::Restored { step, entry, state } => {
                if !self.restoring.contains(&(*step, *entry)) {
                    return Err(error("compensation without intent"));
                }
                self.restored.insert((*step, *entry), state.clone());
            }
            Record::DirReconstructed { step, entry, state } => {
                if !self.restoring.contains(&(*step, *entry)) {
                    return Err(error("directory reconstruction without intent"));
                }
                if !state.as_ref().is_some_and(Identity::directory)
                    || !self
                        .steps
                        .get(*step)
                        .and_then(|s| s.entries.get(*entry))
                        .and_then(|e| e.before.as_ref())
                        .is_some_and(Identity::directory)
                    || self.restored.contains_key(&(*step, *entry))
                    || self.reconstructed.contains_key(&(*step, *entry))
                {
                    return Err(error("invalid or duplicate directory reconstruction"));
                }
                self.reconstructed.insert((*step, *entry), state.clone());
            }
            Record::Outcome {
                disposition,
                breakage,
                retry,
                edit,
            } => {
                if !matches!(
                    disposition.as_str(),
                    "committed" | "rolled-back" | "kept" | "failed" | "cancelled"
                ) {
                    return Err(error("invalid reversal outcome disposition"));
                }
                let breakage_val = match breakage.as_str() {
                    "none" => Breakage::None,
                    "transient" => Breakage::Transient,
                    "permanent" => Breakage::Permanent,
                    _ => return Err(error("invalid reversal outcome breakage")),
                };
                if disposition == "cancelled"
                    && (breakage_val != Breakage::Transient || retry.is_some())
                {
                    return Err(error("cancelled outcome must be transient without retry"));
                }
                let edit_val = super::reversal_helper::wire::decode_edit(edit)
                    .map_err(|e| error(format!("invalid reversal outcome edit: {e}")))?;
                self.outcome = Some(ResolvedOutcome {
                    disposition: disposition.clone(),
                    breakage: breakage_val,
                    retry: *retry,
                    edit: Some(edit_val),
                });
            }
            Record::Settled { disposition } => {
                if !matches!(
                    disposition.as_str(),
                    "committed" | "rolled-back" | "kept" | "cancelled"
                ) {
                    return Err(error("invalid reversal disposition"));
                }
                if disposition == "cancelled"
                    && self
                        .outcome
                        .as_ref()
                        .is_none_or(|o| o.disposition != "cancelled")
                {
                    return Err(error("cancel settlement without cancelled outcome"));
                }
                let closed = self.trash_pending.is_empty()
                    && self.steps.iter().all(|s| s.done)
                    && self.moves.iter().all(|m| m.done);
                if disposition == "committed"
                    && (!closed
                        || !self.restoring.is_empty()
                        || self.moves.iter().any(|m| m.restoring))
                {
                    return Err(error("commit before reversal completion"));
                }
                if disposition == "kept"
                    && (!self.trash_pending.is_empty()
                        || self.steps.iter().any(|s| s.after.is_none())
                        || self.moves.iter().any(|m| !m.done))
                {
                    return Err(error("Keep before reversal ownership is established"));
                }
                if matches!(disposition.as_str(), "rolled-back" | "cancelled")
                    && (!self.trash_pending.is_empty()
                        || self.steps.iter().enumerate().any(|(step, s)| {
                            s.entries.iter().enumerate().any(|(entry, e)| {
                                !self.restored.contains_key(&(step, entry))
                                    && !s
                                        .after
                                        .as_ref()
                                        .is_some_and(|a| unchanged_entry(e, a[entry].as_ref()))
                            })
                        })
                        || self
                            .moves
                            .iter()
                            .any(|m| m.restored.is_none() && !(m.done && m.after.is_none())))
                {
                    return Err(error("rollback settlement before compensation"));
                }
                self.settled = Some(disposition.clone());
            }
        }
        match &record {
            Record::AtomicRestored { index, state } => {
                if let Some(m) = self.moves.get(*index) {
                    // Inserted `to` first: a record naming the path as both keeps `from`.
                    self.last_compensation
                        .insert(m.to.clone(), CompRef::AtomicTo);
                    self.last_compensation.insert(
                        m.from.clone(),
                        CompRef::AtomicFrom {
                            index: *index,
                            state: state.clone(),
                        },
                    );
                }
            }
            Record::Restored { step, entry, state } => {
                if let Some(e) = self.steps.get(*step).and_then(|s| s.entries.get(*entry)) {
                    self.last_compensation.insert(
                        e.path.clone(),
                        CompRef::Restored {
                            step: *step,
                            entry: *entry,
                            state: state.clone(),
                        },
                    );
                }
            }
            _ => (),
        }
        self.records.push(record);
        Ok(())
    }
    /// How the recovery prompt names this interrupted reversal: a rename
    /// names the entry's starting and target paths in the direction it runs.
    pub(crate) fn describe(&self) -> String {
        let direction = self.direction.to_lowercase();
        if let Some(FileEdit::Rename { dir, old, new }) = &self.origin {
            let (from, to) = if self.direction == "Undo" {
                (new, old)
            } else {
                (old, new)
            };
            return format!(
                "interrupted {direction} of the rename {} to {} (Keep finishes it, Revert \
                 restores {})",
                dir.join(from).display(),
                to.to_string_lossy(),
                dir.join(from).display()
            );
        }
        format!("interrupted {direction} (Revert restores its starting state)")
    }

    pub(crate) fn settled(&self) -> bool {
        self.settled.is_some()
    }
    /// The captured Trash records, one per source, in the order of their last record.
    fn trash_refs(&self) -> Vec<super::edit::TrashRef> {
        self.trash_refs.iter().flatten().cloned().collect()
    }
    pub(crate) fn outcome(&self) -> Option<&ResolvedOutcome> {
        self.outcome.as_ref()
    }
    pub(crate) fn settled_disposition(&self) -> Option<&str> {
        self.settled.as_deref()
    }
    pub(crate) fn compensation_started(&self) -> bool {
        !self.restoring.is_empty()
            || !self.restored.is_empty()
            || !self.reconstructed.is_empty()
            || self
                .moves
                .iter()
                .any(|m| m.restoring || m.restored.is_some())
    }
}
fn validate_path(p: &[u8]) -> io::Result<()> {
    if p.contains(&0) || !path(p).is_absolute() {
        return Err(error("invalid absolute reversal operand"));
    }
    Ok(())
}

pub(crate) struct Log {
    file: File,
    path: PathBuf,
    staging: PathBuf,
    journal: Journal,
    poisoned: bool,
}
impl Log {
    fn begin(
        id: Uuid,
        direction: Direction,
        edit: &FileEdit,
        retry: Option<Uuid>,
    ) -> io::Result<Self> {
        let dir = super::recovery::jobs_dir();
        durability::create_dir_all(&dir)?;
        let id = retry.unwrap_or(id);
        let p = dir.join(format!("{id}.journal"));
        let staging = dir.join(format!("{id}.reversal"));
        if retry.is_some() {
            let claim = match journal_claim::claim_journal(&p) {
                Claim::Claimed(claim) => claim,
                Claim::Held => return Err(io::Error::from(io::ErrorKind::WouldBlock)),
                Claim::Absent => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "pending reversal journal is gone",
                    ))
                }
                Claim::Changed => return Err(error("pending reversal journal was replaced")),
                Claim::Error(e) => return Err(e),
            };
            journal_claim::remove_abandon_record(&p);
            let journal = Journal::read_claimed(&claim)?;
            let file = claim.into_file();
            if journal.settled()
                || !journal.restoring.is_empty()
                || journal.moves.iter().any(|m| !m.done || m.restoring)
                || !journal.trash_pending.is_empty()
                || journal.steps.iter().any(|s| !s.done)
            {
                return Err(error(format!(
                    "reversal needs recovery before retry: {}",
                    p.display()
                )));
            }
            if journal.direction != format!("{direction:?}") {
                return Err(error("pending reversal has a different direction"));
            }
            file.set_len(journal.valid_len)?;
            file.sync_all()?;
            let log = Self {
                file,
                path: p,
                staging,
                journal,
                poisoned: false,
            };
            log.verify_current()?;
            return Ok(log);
        }
        let header = Record::Header {
            id,
            direction: format!("{direction:?}"),
            edit: describe_edit(edit),
            operands: edit.lock_paths().iter().map(|p| raw(p)).collect(),
            origin: Some(super::reversal_helper::wire::encode_edit(edit)),
        };
        if !commit_records_fit(&header)? {
            return Err(error("too large to undo; nothing changed"));
        }
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(true)
            .open(&p)?;
        let mut staging_created = false;
        Self::init_new(
            file,
            p.clone(),
            staging.clone(),
            header,
            edit,
            &mut staging_created,
        )
        .map_err(|e| {
            use std::fmt::Write as _;
            // Nothing is mutated before `begin` returns `Ok`, so what this call
            // created holds no recovery information. Staging goes first and the
            // journal last, as in `retire`, so no staging outlives its journal.
            let mut message = e.to_string();
            if staging_created {
                if let Err(c) = super::staging::discard_staging_durable(&staging) {
                    let _ = write!(message, "; cleanup: {c}");
                    return io::Error::new(e.kind(), message);
                }
            }
            if let Err(c) = fs::remove_file(&p) {
                let _ = write!(message, "; cleanup: {c}");
            } else if let Err(c) = durability::sync_parent(&p) {
                let _ = write!(message, "; cleanup: {c}");
            }
            io::Error::new(e.kind(), message)
        })
    }
    fn init_new(
        file: fs::File,
        p: PathBuf,
        staging: PathBuf,
        header: Record,
        edit: &FileEdit,
        staging_created: &mut bool,
    ) -> io::Result<Self> {
        rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
        let mut log = Self {
            file,
            path: p,
            staging,
            journal: Journal {
                moves: Vec::new(),
                order: Vec::new(),
                records: Vec::new(),
                steps: Vec::new(),
                direction: String::new(),
                settled: None,
                restored: BTreeMap::new(),
                reconstructed: BTreeMap::new(),
                restoring: BTreeSet::new(),
                trash_pending: BTreeSet::new(),
                trash_refs: Vec::new(),
                trash_ref_slot: BTreeMap::new(),
                last_compensation: std::collections::HashMap::new(),
                applied: BTreeMap::new(),
                valid_len: PREFIX.len() as u64,
                parts: BTreeSet::new(),
                outcome: None,
                origin: None,
            },
            poisoned: false,
        };
        log.file.write_all(PREFIX)?;
        log.append(header)?;
        durability::sync_parent(&log.path)?;
        fs::create_dir(&log.staging)?;
        *staging_created = true;
        fs::set_permissions(&log.staging, fs::Permissions::from_mode(0o700))?;
        durability::sync_node(&log.staging)?;
        if let FileEdit::PastedBytes { data, .. } = edit {
            let p = log.staging.join("clipboard");
            let mut f = OpenOptions::new().write(true).create_new(true).open(&p)?;
            f.write_all(data)?;
            f.sync_all()?;
            durability::sync_parent(&p)?;
        }
        Ok(log)
    }
    fn append(&mut self, r: Record) -> io::Result<()> {
        if self.poisoned {
            return Err(error("reversal journal write failed; recovery required"));
        }
        let data = serde_json::to_vec(&r).map_err(error)?;
        if self
            .file
            .metadata()?
            .len()
            .saturating_add(data.len() as u64 + 2)
            > MAX_JOURNAL
        {
            return Err(error(
                "reversal journal size limit reached; backups retained",
            ));
        }
        #[cfg(feature = "test-hooks")]
        let checkpoint = match &r {
            Record::Intent { .. } => Some("reversal-intent"),
            Record::Observed { .. } => Some("reversal-observed"),
            Record::Done { .. } => Some("reversal-done"),
            Record::Outcome { .. } => Some("reversal-outcome"),
            Record::Settled { .. } => Some("reversal-settled"),
            Record::AtomicDone { .. } => Some("reversal-atomic-done"),
            Record::AtomicRestored { .. } => Some("reversal-atomic-restored"),
            _ => None,
        };
        let result = (|| {
            self.file.write_all(&data)?;
            self.file.write_all(b"\0\0")?;
            self.file.sync_all()?;
            self.journal.accept(r)
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        #[cfg(feature = "test-hooks")]
        if result.is_ok() {
            if let Some(name) = checkpoint {
                super::crash_test::hit(name, &self.path);
            }
        }
        result
    }
    fn append_batch(&mut self, records: Vec<Record>) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        if self.poisoned {
            return Err(error("reversal journal write failed; recovery required"));
        }
        let mut buf = Vec::new();
        for r in &records {
            buf.extend_from_slice(&serde_json::to_vec(r).map_err(error)?);
            buf.extend_from_slice(b"\0\0");
        }
        if !self.fits(buf.len() as u64)? {
            return Err(error(
                "reversal journal size limit reached; backups retained",
            ));
        }
        let result = (|| {
            self.file.write_all(&buf)?;
            self.file.sync_all()?;
            for r in records {
                self.journal.accept(r)?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        #[cfg(feature = "test-hooks")]
        if result.is_ok() {
            super::crash_test::hit("reversal-batch", &self.path);
        }
        result
    }

    fn fits(&self, extra: u64) -> io::Result<bool> {
        Ok(self.file.metadata()?.len().saturating_add(extra) <= MAX_JOURNAL)
    }

    fn cleanup_trash_records(&self) -> io::Result<()> {
        if !matches!(self.journal.settled.as_deref(), Some("committed" | "kept")) {
            return Ok(());
        }
        let mut dirs = BTreeSet::new();
        for m in &self.journal.moves {
            let (Some((info, id)), true, Some(_)) = (&m.trash_record, m.done, &m.after) else {
                continue;
            };
            let p = path(info);
            match identity(&p)? {
                Some(current) if current.same(id) => match fs::remove_file(&p) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                },
                Some(_) => {
                    tracing::warn!(record = %p.display(), "trash record replaced meanwhile; left in place");
                }
                None => (),
            }
            if let Some(dir) = p.parent() {
                dirs.insert(dir.to_path_buf());
            }
        }
        #[cfg(feature = "test-hooks")]
        if !dirs.is_empty() {
            super::crash_test::hit("reversal-records-unlinked", &self.path);
        }
        for dir in dirs {
            durability::sync_dir(&dir)?;
        }
        Ok(())
    }

    fn verify_current(&self) -> io::Result<()> {
        let mut expected = BTreeMap::new();
        for mutation in &self.journal.order {
            let s = match mutation {
                Mutation::Step(step) => &self.journal.steps[*step],
                Mutation::Atomic(index) => {
                    let m = &self.journal.moves[*index];
                    if !m.done {
                        return Err(error("incomplete atomic reversal; recover before retry"));
                    }
                    if let Some(after) = &m.after {
                        expected.insert(m.from.clone(), None);
                        expected.insert(m.to.clone(), Some(after.clone()));
                    }
                    continue;
                }
            };
            let after = s
                .after
                .as_ref()
                .ok_or_else(|| error("unobserved reversal mutation; manual resolution required"))?;
            for (e, a) in s.entries.iter().zip(after) {
                if unchanged_entry(e, a.as_ref()) {
                    continue;
                }
                expected.insert(e.path.clone(), a.clone());
            }
        }
        for (p, state) in &expected {
            let now = identity(&path(p))?;
            if matches(now.as_ref(), state.as_ref())
                || (state.is_none() && now.is_some() && folded_onto_expected(p, &expected)?)
            {
                continue;
            }
            return Err(error(format!(
                "reversal path changed: {}; backups retained",
                path(p).display()
            )));
        }
        Ok(())
    }
    fn settle(&mut self, disposition: &str) -> io::Result<()> {
        self.append(Record::Settled {
            disposition: disposition.into(),
        })?;
        self.retire()
    }
    fn write_outcome(
        &mut self,
        disposition: &str,
        breakage: Breakage,
        retry: Option<Uuid>,
        edit: &FileEdit,
    ) -> io::Result<()> {
        let breakage = match breakage {
            Breakage::None => "none",
            Breakage::Transient => "transient",
            Breakage::Permanent => "permanent",
        };
        self.append(Record::Outcome {
            disposition: disposition.into(),
            breakage: breakage.into(),
            retry,
            edit: super::reversal_helper::wire::encode_edit(edit),
        })
    }
    fn commit(
        &mut self,
        disposition: &str,
        breakage: Breakage,
        retry: Option<Uuid>,
        edit: &FileEdit,
    ) -> io::Result<()> {
        self.write_outcome(disposition, breakage, retry, edit)?;
        self.append(Record::Settled {
            disposition: disposition.into(),
        })
    }
    pub(crate) fn retire(&self) -> io::Result<()> {
        self.cleanup_trash_records()?;
        super::staging::discard_staging_durable(&self.staging).map_err(error)?;
        match fs::remove_file(&self.path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        journal_claim::remove_abandon_record(&self.path);
        durability::sync_parent(&self.path)
    }
}

struct Scope;
impl Scope {
    fn enter() -> bool {
        DEPTH.with(|d| {
            let mut n = d.borrow_mut();
            *n += 1;
            *n == 1
        })
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        DEPTH.with(|d| {
            let mut n = d.borrow_mut();
            *n = n.saturating_sub(1);
        });
    }
}

/// Whether the journal can hold `header`, the commit `Outcome` and the longest
/// `Settled` record: `PREFIX + 2·(header + 2) + settled_max ≤ MAX_JOURNAL`. The
/// outcome carries the same encoded edit as the header's `origin`, so for
/// `PastedBytes` and `Job` this is the commit budget. A trash outcome grows to
/// `TrashExact`, so for trash variants the check is necessary, not sufficient.
fn commit_records_fit(header: &Record) -> io::Result<bool> {
    let overflow = || error("reversal record size overflow");
    let h = serde_json::to_vec(header).map_err(error)?.len() as u64;
    let settled = serde_json::to_vec(&Record::Settled {
        disposition: "rolled-back".into(),
    })
    .map_err(error)?
    .len() as u64;
    let need = h
        .checked_add(2)
        .and_then(|r| r.checked_mul(2))
        .and_then(|n| n.checked_add(PREFIX.len() as u64))
        .and_then(|n| n.checked_add(settled + 2))
        .ok_or_else(overflow)?;
    Ok(need <= MAX_JOURNAL)
}

/// Whether a reversal journal holds no complete record after its prefix. `Log::begin`
/// appends the header as the first record and `execute` mutates nothing before
/// `begin` returns, so such a journal is the remnant of an interrupted `begin`.
pub(crate) fn headerless(bytes: &[u8]) -> bool {
    bytes
        .strip_prefix(PREFIX)
        .is_some_and(|rest| !rest.windows(2).any(|w| w == b"\0\0"))
}

/// Removes the remnant of an interrupted `Log::begin` held under the caller's
/// claim: staging first and the journal last, as in `Log::retire`.
pub(crate) fn retire_headerless(journal: &Path) -> io::Result<()> {
    super::staging::discard_staging_durable(&journal.with_extension("reversal")).map_err(error)?;
    match fs::remove_file(journal) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    journal_claim::remove_abandon_record(journal);
    durability::sync_parent(journal)
}

pub(crate) fn active() -> bool {
    ACTIVE.with(|a| a.borrow().is_some())
}

pub(crate) fn transfer_paths(src: &Path, dst: &Path, moving: bool) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    plan_transfer(src, dst, moving, 0, &mut out)?;
    Ok(out)
}
fn plan_transfer(
    src: &Path,
    dst: &Path,
    moving: bool,
    depth: usize,
    out: &mut Vec<PathBuf>,
) -> io::Result<()> {
    if depth > 128 || out.len() >= MAX_ENTRIES {
        return Err(error("reversal traversal limit exceeded"));
    }
    let m = fs::symlink_metadata(src)?;
    if moving {
        out.push(src.into());
    }
    out.push(dst.into());
    if m.is_dir() {
        for e in fs::read_dir(src)? {
            let e = e?;
            plan_transfer(&e.path(), &dst.join(e.file_name()), moving, depth + 1, out)?;
        }
    } else if identity(dst)?.is_some_and(|i| i.directory()) {
        tree_paths(dst, depth, out)?;
    }
    Ok(())
}
pub(crate) fn tree_paths(p: &Path, depth: usize, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if depth > 128 || out.len() >= MAX_ENTRIES {
        return Err(error("reversal traversal limit exceeded"));
    }
    out.push(p.into());
    if identity(p)?.is_some_and(|i| i.directory()) {
        for e in fs::read_dir(p)? {
            tree_paths(&e?.path(), depth + 1, out)?;
        }
    }
    Ok(())
}

pub(crate) fn io_step<T>(paths: Vec<PathBuf>, f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    io_step_link(paths, None, f)
}
pub(crate) fn io_step_link<T>(
    paths: Vec<PathBuf>,
    hardlink: Option<&(PathBuf, PathBuf)>,
    f: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let outer = Scope::enter();
    let _scope = Scope;
    let log = ACTIVE.with(|a| a.borrow().clone());
    let Some(log) = log.filter(|_| outer) else {
        return f();
    };
    checkpoint()?;
    let paths: BTreeSet<_> = paths.into_iter().collect();
    if paths.len() > MAX_ENTRIES {
        return Err(error("too many reversal operands"));
    }
    let step = log.borrow().journal.steps.len();
    let mut entries = Vec::new();
    let preparing = preparation();
    for (n, p) in paths.into_iter().enumerate() {
        validate_path(&raw(&p))?;
        let before = identity(&p)?;
        let link = hardlink
            .filter(|(link, _)| link == &p)
            .map(|(_, target)| raw(target));
        if let Ok(m) = fs::symlink_metadata(&p) {
            if !m.is_dir() && m.nlink() > 1 && link.is_none() {
                return Err(io::Error::new(io::ErrorKind::Unsupported,
                    format!("cannot preserve uncaptured hard-link relationships for {}; reversal refused", p.display())));
            }
        }
        let slot = before.as_ref().map(|_| format!("{step}-{n}"));
        let mut backup = None;
        if let Some(slot) = &slot {
            let b = log.borrow().staging.join(slot);
            if before.as_ref().is_some_and(Identity::directory) {
                fs::create_dir(&b)?;
                copy_directory_metadata(&p, &b)?;
                durability::sync_node(&b)?;
            } else {
                super::transfer::copy_replay(&p, &b, super::transfer::TransferOpts::default())
                    .map_err(|e| error(e.to_string()))?;
                durability::sync_node(&b)?;
            }
            if !matches(identity(&p)?.as_ref(), before.as_ref()) {
                return Err(error(format!(
                    "path changed while backing up {}",
                    p.display()
                )));
            }
            backup = identity(&b)?;
        }
        entries.push(Entry {
            path: raw(&p),
            before,
            slot,
            backup,
            hardlink: link,
        });
    }
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit("reversal-backed-up", &log.borrow().path);
    drop(preparing);
    checkpoint()?;
    log.borrow_mut().append(Record::Intent {
        step,
        entries: entries.clone(),
    })?;
    let result = f();
    if result.is_err() {
        note_failure();
    }
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit("reversal-step-mutated", &log.borrow().path);
    let entries = log.borrow().journal.steps[step].entries.clone();
    let after: Vec<_> = entries
        .iter()
        .map(|e| identity(&path(&e.path)))
        .collect::<io::Result<_>>()?;
    log.borrow_mut().append(Record::Observed {
        step,
        after: after.clone(),
    })?;
    for (e, state) in entries.iter().zip(&after) {
        let p = path(&e.path);
        if state.is_some() {
            durability::sync_node(&p)?;
        } else {
            durability::sync_existing_parent(&p)?;
        }
    }
    log.borrow_mut().append(Record::Done { step })?;
    result
}

pub(crate) fn enroll_staging(paths: &[PathBuf]) -> io::Result<()> {
    if DEPTH.with(|d| *d.borrow()) == 0 {
        return Ok(());
    }
    let Some(log) = ACTIVE.with(|a| a.borrow().clone()) else {
        return Ok(());
    };
    let step = log
        .borrow()
        .journal
        .steps
        .iter()
        .rposition(|s| s.after.is_none())
        .ok_or_else(|| error("missing outer reversal step"))?;
    let mut entries = Vec::new();
    for p in paths {
        if log.borrow().journal.steps[step]
            .entries
            .iter()
            .any(|e| e.path == raw(p))
            || entries.iter().any(|e: &Entry| e.path == raw(p))
        {
            continue;
        }
        if identity(p)?.is_some() {
            return Err(error(format!(
                "unexpected existing staging entry {}",
                p.display()
            )));
        }
        entries.push(Entry {
            path: raw(p),
            before: None,
            slot: None,
            backup: None,
            hardlink: None,
        });
    }
    if !entries.is_empty() {
        log.borrow_mut().append(Record::Enroll { step, entries })?;
    }
    Ok(())
}
pub(crate) fn part_id() -> Option<String> {
    ACTIVE.with(|a| {
        a.borrow()
            .as_ref()
            .filter(|l| {
                l.borrow()
                    .journal
                    .steps
                    .last()
                    .is_some_and(|s| s.after.is_none())
            })
            .and_then(|l| {
                l.borrow()
                    .path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
    })
}
pub(crate) fn intend_part(p: &Path) -> io::Result<()> {
    enroll_staging(&[p.into()])?;
    if let Some(log) = ACTIVE.with(|a| a.borrow().clone()) {
        log.borrow_mut()
            .append(Record::PartIntent { path: raw(p) })?;
    }
    Ok(())
}
pub(crate) fn string_step<T>(
    paths: Vec<PathBuf>,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    io_step(paths, || f().map_err(error)).map_err(|e| e.to_string())
}

/// How the names `from` and `to` of one directory relate to its entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Alias {
    /// Not two names of one entry: at most one resolves, they resolve to
    /// different inodes, or the listing holds both (two hard links).
    No,
    /// Both resolve to one entry, which the listing holds under `to`'s exact
    /// name: the entry already has the name a move to `to` gives it.
    Named,
    /// Both resolve to one entry, and the listing holds no entry under `to`'s
    /// exact name: a case-insensitive (or name-normalising) directory folds
    /// `to` onto the entry.
    Unnamed,
}

/// Whether `to` is another name of the entry `from` names. One inode is not
/// enough: two hard links in one directory are two entries, and the listing
/// holds both names. Only a name the listing lacks can be an alias.
pub(crate) fn alias(from: &Path, to: &Path) -> io::Result<Alias> {
    let (Some(dir), Some(from_name), Some(to_name)) =
        (from.parent(), from.file_name(), to.file_name())
    else {
        return Ok(Alias::No);
    };
    if to.parent() != Some(dir) || from_name == to_name {
        return Ok(Alias::No);
    }
    let (Some(f), Some(t)) = (identity(from)?, identity(to)?) else {
        return Ok(Alias::No);
    };
    if f.dev != t.dev || f.ino != t.ino {
        return Ok(Alias::No);
    }
    let (mut from_listed, mut to_listed) = (false, false);
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        from_listed |= name == from_name;
        to_listed |= name == to_name;
    }
    Ok(match (from_listed, to_listed) {
        (true, true) => Alias::No,
        (false, true) => Alias::Named,
        (_, false) => Alias::Unnamed,
    })
}

/// Gives the entry `from` names the exact name `to`, which the directory
/// already resolves to that entry. A rename between two names of one entry
/// changes nothing (and fails with `EEXIST` under `RENAME_NOREPLACE`), so the
/// entry moves through `.drake-<journal id>-<move index>.case` in the same
/// directory: two journaled atomic moves, each undone by `restore_atomic`.
/// Neither name of a hop is an alias of the other, so a crash between or
/// within the hops reverts like any atomic move. The first hop records `to`,
/// so that Keep after a crash between the hops takes the second.
fn rename_alias(from: &Path, to: &Path) -> io::Result<()> {
    let Some(log) = ACTIVE.with(|a| a.borrow().clone()) else {
        return Err(error("case-only rename outside a reversal"));
    };
    let (id, index) = {
        let log = log.borrow();
        let id = log
            .path
            .file_stem()
            .ok_or_else(|| error("missing reversal id"))?
            .to_string_lossy()
            .into_owned();
        (id, log.journal.moves.len())
    };
    let dir = from
        .parent()
        .ok_or_else(|| error("move source has no parent"))?;
    let via = dir.join(format!(".drake-{id}-{index}.case"));
    if !try_atomic_move_as(from, &via, Some(to))? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "case-only rename of {} needs an atomic rename; nothing changed",
                from.display()
            ),
        ));
    }
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit("reversal-case-hidden", &via);
    if !try_atomic_move(&via, to)? {
        return Err(error(format!(
            "{} appeared during a case-only rename; the entry waits at {}",
            to.display(),
            via.display()
        )));
    }
    Ok(())
}

pub(crate) fn move_step(from: &Path, to: &Path) -> io::Result<()> {
    if take_pending_case_hop(to)? {
        return Ok(());
    }
    match alias(from, to)? {
        Alias::No => {}
        Alias::Named => return Ok(()),
        Alias::Unnamed => return rename_alias(from, to),
    }
    if try_atomic_move(from, to)? {
        return Ok(());
    }
    let paths = transfer_paths(from, to, true)?;
    io_step(paths, || {
        durability::sync_node(from)?;
        durability::sync_rename(from, to)?;
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            from,
            rustix::fs::CWD,
            to,
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
        durability::sync_rename(from, to)
    })
}

pub(crate) fn try_atomic_move(from: &Path, to: &Path) -> io::Result<bool> {
    try_atomic_move_as(from, to, None)
}

/// `try_atomic_move`; `case_target` marks the move as the first hop of a
/// case-only rename to that name.
fn try_atomic_move_as(from: &Path, to: &Path, case_target: Option<&Path>) -> io::Result<bool> {
    let Some(log) = ACTIVE.with(|a| a.borrow().clone()) else {
        return Ok(false);
    };
    if DEPTH.with(|d| *d.borrow()) != 0 || identity(to)?.is_some() {
        return Ok(false);
    }
    #[cfg(feature = "test-hooks")]
    if super::crash_test::force_copy_delete() {
        return Ok(false);
    }
    checkpoint()?;
    let mut log = log.borrow_mut();
    atomic_move_in(&mut log, from, to, case_target)
}

/// One journaled `RENAME_NOREPLACE` of `from` to `to` in `log`: its intent,
/// the rename, and its completion, each durable before the next. False, with
/// nothing recorded, when `to` is on another filesystem.
fn atomic_move_in(
    log: &mut Log,
    from: &Path,
    to: &Path,
    case_target: Option<&Path>,
) -> io::Result<bool> {
    let before = identity(from)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "move source missing"))?;
    let parent = to
        .parent()
        .ok_or_else(|| error("move target has no parent"))?;
    if fs::metadata(parent)?.dev() != before.dev {
        return Ok(false);
    }
    durability::sync_node(from)?;
    durability::sync_rename(from, to)?;
    let index = log.journal.moves.len();
    log.append(Record::AtomicIntent {
        index,
        from: raw(from),
        to: raw(to),
        before,
        nodes: None,
        trash_record: None,
        case_target: case_target.map(raw),
    })?;
    match rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {
            #[cfg(feature = "test-hooks")]
            super::crash_test::hit("reversal-atomic-renamed", to);
            durability::sync_rename(from, to)?;
            let after = identity(to)?.ok_or_else(|| error("moved entry disappeared"))?;
            log.append(Record::AtomicDone {
                index,
                after: Some(after),
            })?;
            Ok(true)
        }
        Err(e) => {
            log.append(Record::AtomicDone { index, after: None })?;
            Err(e.into())
        }
    }
}

pub(crate) fn max_entries() -> usize {
    MAX_ENTRIES
}

pub(crate) struct TrashUndo {
    pub payload: PathBuf,
    pub target: PathBuf,
    pub info: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrashUndone {
    Moved,
    Refused,
    NotAttempted,
}

fn tree_identities(root: &Path, dev: u64) -> io::Result<Vec<(Vec<u8>, Identity)>> {
    let refuse = |why: &str| Err(io::Error::new(io::ErrorKind::Unsupported, why.to_string()));
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 128 {
            return refuse("folder too deep for an atomic undo");
        }
        for entry in fs::read_dir(&dir)? {
            let p = entry?.path();
            let m = fs::symlink_metadata(&p)?;
            if m.dev() != dev {
                return refuse("mount point inside a trashed folder");
            }
            if !m.is_dir() && m.nlink() > 1 {
                return refuse("hard link inside a trashed folder");
            }
            let Some(id) = identity(&p)? else { continue };
            let rel = p
                .strip_prefix(root)
                .map_err(|_| error("node outside its folder"))?;
            out.push((raw(rel), id));
            if out.len() > MAX_TREE_NODES {
                return refuse("trashed folder too large for an atomic undo");
            }
            if m.is_dir() {
                stack.push((p, depth + 1));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn same_nodes(now: &[(Vec<u8>, Identity)], then: &[(Vec<u8>, Identity)]) -> bool {
    now.len() == then.len()
        && now
            .iter()
            .zip(then)
            .all(|((a, x), (b, y))| a == b && y.same(x))
}

fn barrier(anchor: &Path, fallback: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    #[cfg(feature = "test-hooks")]
    if super::crash_test::force_no_syncfs() {
        return fallback();
    }
    let fd = rustix::fs::open(
        anchor,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    match rustix::fs::syncfs(&fd) {
        Ok(()) => Ok(()),
        Err(e) if e == rustix::io::Errno::NOSYS || e == rustix::io::Errno::OPNOTSUPP => fallback(),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn restore_trash_group(items: &[TrashUndo]) -> io::Result<Vec<TrashUndone>> {
    struct Plan<'a> {
        k: usize,
        item: &'a TrashUndo,
        before: Identity,
        nodes: Option<Vec<(Vec<u8>, Identity)>>,
        record: Identity,
    }
    let mut out = vec![TrashUndone::Refused; items.len()];
    let Some(log) = ACTIVE.with(|a| a.borrow().clone()) else {
        return Ok(out);
    };
    if DEPTH.with(|d| *d.borrow()) != 0 {
        return Ok(out);
    }
    #[cfg(feature = "test-hooks")]
    if super::crash_test::force_copy_delete() {
        return Ok(out);
    }
    checkpoint()?;
    let mut plans: Vec<Plan> = Vec::new();
    let mut dev = None;
    for (k, item) in items.iter().enumerate() {
        let Some(before) = identity(&item.payload)? else {
            continue;
        };
        if identity(&item.target)?.is_some() || dev.is_some_and(|d| d != before.dev) {
            continue;
        }
        let Some(parent) = item.target.parent() else {
            continue;
        };
        match fs::metadata(parent) {
            Ok(m) if m.is_dir() && m.dev() == before.dev => (),
            _ => continue,
        }
        let Some(record) = identity(&item.info)? else {
            continue;
        };
        let nodes = if before.directory() {
            match tree_identities(&item.payload, before.dev) {
                Ok(n) => Some(n),
                Err(e) if e.kind() == io::ErrorKind::Unsupported => continue,
                Err(e) => return Err(e),
            }
        } else if fs::symlink_metadata(&item.payload)?.nlink() > 1 {
            continue;
        } else {
            None
        };
        dev = Some(before.dev);
        plans.push(Plan {
            k,
            item,
            before,
            nodes,
            record,
        });
    }
    let Some(first) = plans.first() else {
        return Ok(out);
    };
    let anchor = first
        .item
        .payload
        .parent()
        .ok_or_else(|| error("trash payload has no folder"))?
        .to_path_buf();

    barrier(&anchor, || {
        for p in &plans {
            if p.nodes.is_some() {
                durability::sync_tree(&p.item.payload)?;
            } else {
                durability::sync_node(&p.item.payload)?;
            }
            if let Some(parent) = p.item.target.parent() {
                durability::sync_dir(parent)?;
            }
        }
        Ok(())
    })?;
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit("reversal-group-barrier1", &anchor);

    let base = log.borrow().journal.moves.len();
    let intents: Vec<Record> = plans
        .iter()
        .enumerate()
        .map(|(n, p)| Record::AtomicIntent {
            index: base + n,
            from: raw(&p.item.payload),
            to: raw(&p.item.target),
            before: p.before.clone(),
            nodes: p.nodes.clone(),
            trash_record: Some((raw(&p.item.info), p.record.clone())),
            case_target: None,
        })
        .collect();
    let estimate: u64 = intents
        .iter()
        .map(|r| serde_json::to_vec(r).map(|v| v.len() as u64 + 2))
        .sum::<Result<u64, _>>()
        .map_err(error)?;
    if !log.borrow().fits(estimate.saturating_mul(2))? {
        return Ok(out);
    }
    log.borrow_mut().append_batch(intents)?;

    let mut afters: Vec<Option<Option<Identity>>> = vec![None; plans.len()];
    let mut stopped = None;
    for (n, p) in plans.iter().enumerate() {
        if let Err(e) = checkpoint() {
            stopped = Some(e);
            break;
        }
        let in_place = identity(&p.item.payload)?.is_some_and(|i| p.before.renamed(&i))
            && identity(&p.item.target)?.is_none()
            && match &p.nodes {
                Some(nodes) => same_nodes(&tree_identities(&p.item.payload, p.before.dev)?, nodes),
                None => true,
            };
        if !in_place {
            afters[n] = Some(None);
            continue;
        }
        afters[n] = Some(
            match rustix::fs::renameat_with(
                rustix::fs::CWD,
                &p.item.payload,
                rustix::fs::CWD,
                &p.item.target,
                rustix::fs::RenameFlags::NOREPLACE,
            ) {
                Ok(()) => {
                    let after = identity(&p.item.target)?
                        .ok_or_else(|| error("restored entry disappeared"))?;
                    if !p.before.renamed(&after) {
                        return Err(error(
                            "restored entry changed during its rename; journal retained",
                        ));
                    }
                    Some(after)
                }
                Err(_) => None,
            },
        );
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("reversal-group-renamed", &p.item.target);
    }

    barrier(&anchor, || {
        for (n, p) in plans.iter().enumerate() {
            if matches!(afters[n], Some(Some(_))) {
                durability::sync_rename(&p.item.payload, &p.item.target)?;
            }
        }
        Ok(())
    })?;
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit("reversal-group-barrier2", &anchor);

    let mut results = Vec::new();
    for (n, p) in plans.iter().enumerate() {
        let Some(after) = &afters[n] else {
            out[p.k] = TrashUndone::NotAttempted;
            continue;
        };
        results.push(Record::AtomicDone {
            index: base + n,
            after: after.clone(),
        });
        if after.is_some() {
            results.push(Record::TrashRef {
                src: raw(&p.item.target),
                info: raw(&p.item.info),
                payload: raw(&p.item.payload),
                dev: p.before.dev,
                ino: p.before.ino,
            });
            out[p.k] = TrashUndone::Moved;
        }
    }
    log.borrow_mut().append_batch(results)?;
    match stopped {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

pub(crate) fn trash(paths: &[PathBuf]) -> super::transfer::Outcome {
    let mut out = super::transfer::Outcome::default();
    let mut every_failure_no_trash = true;
    for original in paths {
        let mut affected = Vec::new();
        let result = tree_paths(original, 0, &mut affected).and_then(|()| {
            let roots = super::edit::restore_search_dirs(original);
            let before = trash_infos(&roots)?;
            io_step(affected, || {
                let log = ACTIVE
                    .with(|a| a.borrow().clone())
                    .ok_or_else(|| error("missing reversal journal"))?;
                let step = log
                    .borrow()
                    .journal
                    .steps
                    .len()
                    .checked_sub(1)
                    .ok_or_else(|| error("missing Trash before image"))?;
                log.borrow_mut().append(Record::TrashIntent { step })?;
                let result = super::transfer::trash_unjournaled(std::slice::from_ref(original));
                let after = trash_infos(&roots)?;
                let candidates: Vec<_> = after
                    .difference(&before)
                    .filter_map(|info| match trash_original(info) {
                        Ok(p) if super::edit::same_location(&p, original) => Some(Ok(info.clone())),
                        Ok(_) => None,
                        Err(e) => Some(Err(e)),
                    })
                    .collect::<io::Result<_>>()?;
                if result.committed.is_empty()
                    && candidates.is_empty()
                    && identity(original)?.is_some()
                {
                    log.borrow_mut().append(Record::TrashDone { step })?;
                    return Ok(result);
                }
                if candidates.len() != 1 {
                    return Err(error(
                        "cannot identify exact Trash payload; recovery retained",
                    ));
                }
                let info = &candidates[0];
                let root = info
                    .parent()
                    .and_then(Path::parent)
                    .ok_or_else(|| error("invalid Trash info path"))?;
                let stem = info
                    .file_stem()
                    .ok_or_else(|| error("invalid Trash payload name"))?;
                let payload = root.join("files").join(stem);
                let mut added = vec![info.clone()];
                tree_paths(&payload, 0, &mut added)?;
                let added: BTreeSet<_> = added.into_iter().collect();
                let new_step = log.borrow().journal.steps.len();
                let entries: Vec<_> = added
                    .iter()
                    .map(|p| Entry {
                        path: raw(p),
                        before: None,
                        slot: None,
                        backup: None,
                        hardlink: None,
                    })
                    .collect();
                let observations = added
                    .iter()
                    .map(|p| identity(p))
                    .collect::<io::Result<Vec<_>>>()?;
                if observations.iter().any(Option::is_none) {
                    return Err(error("Trash payload vanished; recovery retained"));
                }
                log.borrow_mut().append(Record::Intent {
                    step: new_step,
                    entries,
                })?;
                log.borrow_mut().append(Record::Observed {
                    step: new_step,
                    after: observations,
                })?;
                for p in &added {
                    durability::sync_node(p)?;
                }
                log.borrow_mut().append(Record::Done { step: new_step })?;
                log.borrow_mut().append(Record::TrashDone { step })?;
                let m = fs::symlink_metadata(&payload)?;
                remember_trash(&super::edit::TrashRef {
                    src: original.clone(),
                    info: info.clone(),
                    payload,
                    dev: m.dev(),
                    ino: m.ino(),
                })?;
                Ok(result)
            })
        });
        match result {
            Ok(result) => {
                out.committed.extend(result.committed);
                if result.error.is_some() {
                    every_failure_no_trash &= result.no_trash;
                }
                if out.error.is_none() {
                    out.error = result.error;
                }
            }
            Err(e) => {
                every_failure_no_trash = false;
                if out.error.is_none() {
                    out.error = Some(e.to_string());
                }
            }
        }
    }
    out.no_trash = out.error.is_some() && every_failure_no_trash;
    out
}
pub(crate) fn remember_trash(e: &super::edit::TrashRef) -> io::Result<()> {
    if let Some(log) = ACTIVE.with(|a| a.borrow().clone()) {
        log.borrow_mut().append(Record::TrashRef {
            src: raw(&e.src),
            info: raw(&e.info),
            payload: raw(&e.payload),
            dev: e.dev,
            ino: e.ino,
        })?;
    }
    Ok(())
}
pub(crate) fn merge_trash_refs(
    edit: &FileEdit,
    captured: Vec<super::edit::TrashRef>,
) -> Vec<super::edit::TrashRef> {
    use std::collections::HashMap;
    let (order, known): (Vec<PathBuf>, Vec<super::edit::TrashRef>) = match edit {
        FileEdit::TrashExact { entries } => (
            entries.iter().map(|e| e.src.clone()).collect(),
            entries.clone(),
        ),
        FileEdit::TrashBatch { srcs } => (srcs.clone(), Vec::new()),
        FileEdit::Trash { src } => (vec![src.clone()], Vec::new()),
        _ => (Vec::new(), Vec::new()),
    };
    let mut known: HashMap<PathBuf, super::edit::TrashRef> =
        known.into_iter().map(|r| (r.src.clone(), r)).collect();
    let mut fresh: Vec<Option<super::edit::TrashRef>> = captured.into_iter().map(Some).collect();
    let by_src: HashMap<PathBuf, usize> = fresh
        .iter()
        .enumerate()
        .filter_map(|(k, r)| r.as_ref().map(|r| (r.src.clone(), k)))
        .collect();
    let mut out = Vec::with_capacity(order.len());
    for src in &order {
        if let Some(r) = by_src.get(src).and_then(|&k| fresh[k].take()) {
            out.push(r);
        } else if let Some(r) = known.remove(src) {
            out.push(r);
        }
    }
    out.extend(fresh.into_iter().flatten());
    out
}

fn trash_infos(roots: &[PathBuf]) -> io::Result<BTreeSet<PathBuf>> {
    let mut infos = BTreeSet::new();
    for root in roots {
        let rd = match fs::read_dir(root.join("info")) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for e in rd {
            let p = e?.path();
            if p.extension().is_some_and(|e| e == "trashinfo") {
                infos.insert(p);
            }
            if infos.len() > MAX_ENTRIES {
                return Err(error("Trash scan limit exceeded"));
            }
        }
    }
    Ok(infos)
}
fn trash_original(info: &Path) -> io::Result<PathBuf> {
    let bytes = fs::read(info)?;
    if bytes.len() > 1024 * 1024 {
        return Err(error("oversized Trash metadata"));
    }
    let text = std::str::from_utf8(&bytes).map_err(error)?;
    let original = text
        .lines()
        .find_map(|l| l.strip_prefix("Path="))
        .map(|s| PathBuf::from(super::edit::percent_decode(s)))
        .ok_or_else(|| error("Trash metadata has no original path"))?;
    if original.is_absolute() {
        return Ok(original);
    }
    if original
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(error("invalid relative Trash path"));
    }
    let root = info
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| error("invalid Trash root"))?;
    let parent = root.parent().ok_or_else(|| error("invalid Trash mount"))?;
    let mount = if parent.file_name().is_some_and(|n| n == ".Trash") {
        parent
            .parent()
            .ok_or_else(|| error("invalid shared Trash mount"))?
    } else {
        parent
    };
    Ok(mount.join(original))
}

pub(crate) struct ResultInfo {
    pub(crate) breakage: Breakage,
    pub(crate) message: Option<String>,
    pub(crate) retry: Option<Uuid>,
    pub(crate) edit: FileEdit,
    pub(crate) cancelled: bool,
}

fn redo_job(
    kind: super::edit::JobKind,
    leaves: &mut [super::edit::Leaf],
    staging: &Path,
    log: &Rc<RefCell<Log>>,
) -> io::Result<()> {
    use super::edit::{JobKind, Provenance};
    if leaves.iter().any(|l| {
        matches!(
            l.provenance,
            Provenance::Cleanup { .. } | Provenance::PartialMove { .. }
        )
    }) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "an unfinished transfer cannot be redone",
        ));
    }
    let mut first = None;
    for (index, leaf) in leaves.iter_mut().enumerate() {
        if let Some(done) = log.borrow().journal.applied.get(&index) {
            if *done != describe_leaf(leaf) {
                return Err(error(
                    "completed redo provenance unavailable; recover before retry",
                ));
            }
            continue;
        }
        if let Err(e) = checkpoint() {
            first.get_or_insert(e);
            break;
        }
        if let Err(e) = fs::symlink_metadata(&leaf.src) {
            note_failure();
            first.get_or_insert(e);
            continue;
        }
        if matches!(leaf.provenance, Provenance::Created) && identity(&leaf.dst)?.is_some() {
            note_failure();
            first.get_or_insert_with(|| {
                error(format!(
                    "redo destination occupied: {}; recover before retry",
                    leaf.dst.display()
                ))
            });
            continue;
        }
        let moving = kind == JobKind::Move;
        if moving {
            match try_atomic_move(&leaf.src, &leaf.dst) {
                Ok(true) => {
                    leaf.provenance = Provenance::Created;
                    log.borrow_mut().append(Record::LeafApplied {
                        index,
                        leaf: describe_leaf(leaf),
                    })?;
                    continue;
                }
                Ok(false) => (),
                Err(e) => {
                    note_failure();
                    first.get_or_insert(e);
                    continue;
                }
            }
        }
        let mut paths = transfer_paths(&leaf.src, &leaf.dst, moving)?;
        paths.push(staging.into());
        match io_step(paths, || {
            super::transfer::redo_exact(&leaf.src, &leaf.dst, moving, staging)
                .map_err(|e| error(e.to_string()))
        }) {
            Ok(provenance) => {
                leaf.provenance = provenance;
                log.borrow_mut().append(Record::LeafApplied {
                    index,
                    leaf: describe_leaf(leaf),
                })?;
            }
            Err(e) => {
                first.get_or_insert(e);
            }
        }
    }
    match first {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn describe_leaf(l: &super::edit::Leaf) -> serde_json::Value {
    let edit = FileEdit::Job {
        kind: super::edit::JobKind::Copy,
        leaves: vec![l.clone()],
        staging: PathBuf::from("/"),
        shelf: Vec::new(),
    };
    describe_edit(&edit)["leaves"][0].clone()
}

fn copy_directory_metadata(src: &Path, dst: &Path) -> io::Result<()> {
    use rustix::fs::{getxattr, listxattr, removexattr, setxattr, XattrFlags};
    let m = fs::symlink_metadata(src)?;
    let f = File::open(dst)?;
    let dm = f.metadata()?;
    if (m.uid(), m.gid()) != (dm.uid(), dm.gid()) {
        rustix::fs::fchown(
            &f,
            Some(rustix::fs::Uid::from_raw(m.uid())),
            Some(rustix::fs::Gid::from_raw(m.gid())),
        )?;
    }
    fs::set_permissions(dst, m.permissions())?;
    f.set_times(
        fs::FileTimes::new()
            .set_accessed(m.accessed()?)
            .set_modified(m.modified()?),
    )?;
    let mut names = vec![0u8; 64 * 1024];
    let n = match listxattr(src, names.as_mut_slice()) {
        Ok(n) => n,
        Err(e) if e == rustix::io::Errno::OPNOTSUPP => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut dst_names = vec![0u8; 64 * 1024];
    let dst_n = match listxattr(dst, dst_names.as_mut_slice()) {
        Ok(n) => n,
        Err(e) if e == rustix::io::Errno::OPNOTSUPP => {
            tracing::debug!(source = %src.display(), destination = %dst.display(),
                "directory metadata: destination does not support extended attributes; skipping xattr copy");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    for name in dst_names[..dst_n]
        .split(|b| *b == 0)
        .filter(|n| !n.is_empty())
    {
        if !names[..n]
            .split(|b| *b == 0)
            .any(|original| original == name)
        {
            removexattr(dst, std::ffi::OsStr::from_bytes(name))?;
        }
    }
    for name in names[..n].split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let name = std::ffi::OsStr::from_bytes(name);
        let mut value = vec![0u8; 64 * 1024];
        let n = getxattr(src, name, value.as_mut_slice())?;
        setxattr(dst, name, &value[..n], XattrFlags::empty())?;
    }
    Ok(())
}
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn run(
    id: Uuid,
    direction: Direction,
    edit: FileEdit,
    retry: Option<Uuid>,
) -> ResultInfo {
    let (log, info) = execute(id, direction, edit, retry, None);
    if let Some(log) = log {
        if info.retry.is_none() {
            if let Err(e) = log.retire() {
                tracing::warn!("reversal cleanup pending at {}: {e}", log.path.display());
            }
        }
    }
    info
}

pub(crate) fn execute(
    id: Uuid,
    direction: Direction,
    mut edit: FileEdit,
    retry: Option<Uuid>,
    progress: Option<Arc<Progress>>,
) -> (Option<Log>, ResultInfo) {
    let journal_id = retry.unwrap_or(id);
    let log = match Log::begin(id, direction, &edit, retry) {
        Ok(log) => Rc::new(RefCell::new(log)),
        Err(e) => {
            return (
                None,
                ResultInfo {
                    breakage: Breakage::Transient,
                    message: Some(format!("cannot prepare reversal: {e}")),
                    retry,
                    edit,
                    cancelled: false,
                },
            )
        }
    };
    ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
    PROGRESS.with(|p| *p.borrow_mut() = progress);
    STOP.with(|s| s.set(Stop::Running));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.with(|a| *a.borrow_mut() = None);
            PROGRESS.with(|p| *p.borrow_mut() = None);
            STOP.with(|s| s.set(Stop::Running));
        }
    }
    let reset = Reset;
    let staging_ready = match &edit {
        FileEdit::Job { staging, .. } => match fs::symlink_metadata(staging) {
            Ok(m) if !m.is_dir() => Err(error(format!(
                "unexpected staging store {}; reversal refused",
                staging.display()
            ))),
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        _ => Ok(()),
    };
    #[cfg(feature = "test-hooks")]
    let staging_ready = staging_ready.and_then(|()| super::wayland_test::reversal());
    let result = staging_ready
        .and_then(|()| checkpoint())
        .and_then(|()| match direction {
            Direction::Undo => edit.undo(&mut ()),
            Direction::Redo => match &mut edit {
                FileEdit::Job {
                    kind,
                    leaves,
                    staging,
                    ..
                } => redo_job(*kind, leaves, staging, &log),
                _ => redo_simple(&mut edit, &log),
            },
        });
    // The commit decision point: a cancel requested before the outcome is
    // written wins, even when the last mutation finished after every
    // checkpoint; the caller then compensates the whole reversal. A cancel
    // arriving after this point loses to the durable commit.
    let cancelled = match &result {
        Err(_) => STOP.with(std::cell::Cell::get) == Stop::Cancelled,
        Ok(()) => current_progress().is_some_and(|p| p.is_cancelled()),
    };
    drop(reset);
    #[cfg(feature = "test-hooks")]
    if result.is_ok() {
        super::crash_test::hit("reversal-applied", &log.borrow().path);
    }
    let mut breakage = result.breakage();
    let mut message = result.err().map(|e| e.to_string());
    let mut retry = Some(journal_id);
    if breakage == Breakage::None && !cancelled {
        if matches!(
            edit,
            FileEdit::Trash { .. } | FileEdit::TrashBatch { .. } | FileEdit::TrashExact { .. }
        ) {
            let captured = log.borrow().journal.trash_refs();
            let entries = merge_trash_refs(&edit, captured);
            if !entries.is_empty() {
                edit = FileEdit::TrashExact { entries };
            }
        }
        let finish = log
            .borrow_mut()
            .commit("committed", Breakage::None, None, &edit);
        match finish {
            Ok(()) => retry = None,
            Err(e) => {
                breakage = Breakage::Transient;
                message = Some(format!("reversal commit failed; recovery retained: {e}"));
            }
        }
    } else if cancelled {
        breakage = Breakage::Transient;
    } else if no_mutations(&log.borrow().journal) {
        let steps = log.borrow().journal.steps.clone();
        let original_breakage = breakage;
        let mark = (|| -> io::Result<()> {
            for (step, s) in steps.iter().enumerate() {
                for (entry, e) in s.entries.iter().enumerate() {
                    log.borrow_mut()
                        .append(Record::RestoreIntent { step, entry })?;
                    log.borrow_mut().append(Record::Restored {
                        step,
                        entry,
                        state: e.before.clone(),
                    })?;
                }
            }
            Ok(())
        })();
        let finish = mark.and_then(|()| {
            log.borrow_mut()
                .commit("rolled-back", original_breakage, None, &edit)
        });
        if let Err(e) = finish {
            breakage = Breakage::Transient;
            message = Some(format!("reversal failed; recovery retained: {e}"));
        } else {
            retry = None;
        }
    } else {
        breakage = Breakage::Transient;
        let _ =
            log.borrow_mut()
                .write_outcome("failed", Breakage::Transient, Some(journal_id), &edit);
        message = Some(format!(
            "{}; recovery retained at {}",
            message.unwrap_or_default(),
            log.borrow().path.display()
        ));
    }
    let info = ResultInfo {
        breakage,
        message,
        retry,
        edit,
        cancelled,
    };
    let log = Rc::try_unwrap(log).ok().map(RefCell::into_inner);
    (log, info)
}

pub(crate) fn finish_cancel(log: &mut Log, counter: &Compensation) -> io::Result<FileEdit> {
    let original = log
        .journal
        .origin
        .clone()
        .ok_or_else(|| error("journal does not record its original edit; recovery retained"))?;
    compensate(log, Some(counter))?;
    log.commit("cancelled", Breakage::Transient, None, &original)?;
    Ok(original)
}

pub(crate) fn record_cancel_failure(log: &mut Log, edit: &FileEdit, retry: Uuid) {
    let _ = log.write_outcome("failed", Breakage::Transient, Some(retry), edit);
}

pub enum TakeOver {
    Resolved(ResolvedOutcome),
    Retained,
    Absent,
    Contended,
}

pub fn take_over(journal_id: Uuid) -> TakeOver {
    let dir = super::recovery::jobs_dir();
    let path = dir.join(format!("{journal_id}.journal"));
    let claim = match journal_claim::claim_journal(&path) {
        Claim::Claimed(claim) => claim,
        Claim::Absent => return TakeOver::Absent,
        Claim::Held | Claim::Changed | Claim::Error(_) => return TakeOver::Contended,
    };
    let Ok(j) = Journal::read_claimed(&claim) else {
        return TakeOver::Retained;
    };
    let resolved: Option<ResolvedOutcome> = match j.settled_disposition() {
        Some("committed") => Some(
            j.outcome()
                .filter(|o| o.disposition == "committed" && o.retry.is_none())
                .cloned()
                .unwrap_or(ResolvedOutcome {
                    disposition: "committed".into(),
                    breakage: Breakage::None,
                    retry: None,
                    edit: None,
                }),
        ),
        Some(disp @ ("rolled-back" | "kept")) => Some(
            j.outcome()
                .filter(|o| o.disposition == disp && o.retry.is_none())
                .cloned()
                .unwrap_or(ResolvedOutcome {
                    disposition: disp.into(),
                    breakage: Breakage::Transient,
                    retry: None,
                    edit: None,
                }),
        ),
        Some("cancelled") => j
            .outcome()
            .filter(|o| o.disposition == "cancelled" && o.retry.is_none() && o.edit.is_some())
            .cloned(),
        Some(_) => None,
        None => j
            .outcome()
            .filter(|o| o.retry.is_none() && !j.compensation_started())
            .cloned(),
    };
    // "Resolved" is returned only once a durable `Settled` record exists; cleanup
    // happens only through `retire`, which removes the journal last. A settled
    // remnant is cleanup-only for the next scan.
    match resolved {
        Some(o)
            if matches!(
                o.disposition.as_str(),
                "committed" | "rolled-back" | "kept" | "cancelled"
            ) =>
        {
            if !matches!(claim.current(), Ok(Current::Same)) {
                return TakeOver::Retained;
            }
            let settle = || -> io::Result<Log> {
                let mut log = Log {
                    file: claim.file().try_clone()?,
                    path: path.clone(),
                    staging: path.with_extension("reversal"),
                    journal: Journal::read_claimed(&claim)?,
                    poisoned: false,
                };
                log.file.set_len(log.journal.valid_len)?;
                log.file.sync_all()?;
                if !log.journal.settled() {
                    log.append(Record::Settled {
                        disposition: o.disposition.clone(),
                    })?;
                }
                Ok(log)
            };
            match settle() {
                Ok(log) => {
                    if let Err(e) = log.retire() {
                        tracing::warn!(journal = %path.display(), "takeover settled the reversal; cleanup pending: {e}");
                    }
                    TakeOver::Resolved(o)
                }
                Err(e) => {
                    tracing::warn!(journal = %path.display(), "takeover kept the journal: settlement not durable: {e}");
                    TakeOver::Retained
                }
            }
        }
        // An outcome whose disposition is no settlement (`failed`) cannot be made
        // durable as `Settled`; the journal stays for recovery.
        Some(_) | None => TakeOver::Retained,
    }
}

fn no_mutations(j: &Journal) -> bool {
    j.trash_pending.is_empty()
        && j.moves.iter().all(|m| m.done && m.after.is_none())
        && j.steps.iter().all(|s| {
            s.done
                && s.after
                    .as_ref()
                    .is_some_and(|after| s.entries.iter().zip(after).all(|(e, a)| e.before == *a))
        })
}

fn redo_simple(edit: &mut FileEdit, log: &Rc<RefCell<Log>>) -> io::Result<()> {
    let operand = match edit {
        FileEdit::MkDir { path, created }
        | FileEdit::Touch { path, created }
        | FileEdit::PastedBytes { path, created, .. } => Some((path.clone(), created.get())),
        FileEdit::Symlink {
            link_path, created, ..
        }
        | FileEdit::Hardlink {
            link_path, created, ..
        } => Some((link_path.clone(), created.get())),
        _ => None,
    };
    if let Some((p, true)) = operand {
        if identity(&p)?.is_some() {
            let owned = log.borrow().journal.steps.iter().any(|s| {
                s.done
                    && s.entries
                        .iter()
                        .zip(s.after.iter().flatten())
                        .any(|(e, a)| e.path == raw(&p) && e.before.is_none() && a.is_some())
            });
            if owned {
                return durability::sync_node(&p);
            }
            return Err(error(format!(
                "redo destination occupied: {}; occupant preserved",
                p.display()
            )));
        }
    }
    edit.edit(&mut ())
}

/// Whether the name `p`, expected absent, only finds an entry expected under
/// another exact name of its directory: a case-insensitive directory resolves
/// the old name of a case-only rename to the renamed entry. The listing must
/// hold the other name and not `p` (`Alias::Named`), and that entry's own
/// expected state is checked under its name.
fn folded_onto_expected(
    p: &[u8],
    expected: &BTreeMap<Vec<u8>, Option<Identity>>,
) -> io::Result<bool> {
    for (q, state) in expected {
        if q.as_slice() != p && state.is_some() && alias(&path(p), &path(q))? == Alias::Named {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The case-only renames of `journal` whose entry waits under the hidden name
/// of the first hop: (hidden name, target), for each first hop that moved
/// the entry and no later move took on. A second hop that ran and failed
/// counts as not taken.
fn pending_case_hops(journal: &Journal) -> Vec<(PathBuf, PathBuf)> {
    let moves = &journal.moves;
    moves
        .iter()
        .enumerate()
        .filter_map(|(index, m)| {
            let target = m.case_target.as_ref()?;
            let taken_on = moves
                .iter()
                .skip(index + 1)
                .any(|n| n.from == m.to && n.after.is_some());
            (m.after.is_some() && !taken_on).then(|| (path(&m.to), path(target)))
        })
        .collect()
}

/// Keep keeps the result: a case-only rename whose entry waits under its
/// hidden name after the first hop takes its second hop now.
fn finish_case_hops(log: &mut Log) -> io::Result<()> {
    for (via, target) in pending_case_hops(&log.journal) {
        if identity(&target)?.is_some() || !atomic_move_in(log, &via, &target, None)? {
            return Err(error(format!(
                "{} is taken; the entry waits at {} and Revert restores it",
                target.display(),
                via.display()
            )));
        }
    }
    Ok(())
}

/// A retried reversal whose case-only rename to `to` died between its hops
/// finds the entry under neither name of the rename: it waits under the first
/// hop's hidden name, which the journal records with `to` as its target.
/// Takes that second hop; false when the active journal has none pending.
fn take_pending_case_hop(to: &Path) -> io::Result<bool> {
    let Some(log) = ACTIVE.with(|a| a.borrow().clone()) else {
        return Ok(false);
    };
    let via = pending_case_hops(&log.borrow().journal)
        .into_iter()
        .find(|(_, target)| target == to)
        .map(|(via, _)| via);
    let Some(via) = via else {
        return Ok(false);
    };
    if identity(&via)?.is_none() {
        return Ok(false);
    }
    if identity(to)?.is_some() || !try_atomic_move(&via, to)? {
        return Err(error(format!(
            "{} is taken; the entry waits at {} and Revert restores it",
            to.display(),
            via.display()
        )));
    }
    Ok(true)
}

/// Reverts the retained journal `id` of a reversal that failed after a
/// mutation, as Revert in the recovery prompt does.
pub(crate) fn revert_retained(id: Uuid) -> io::Result<()> {
    let path = super::recovery::jobs_dir().join(format!("{id}.journal"));
    match journal_claim::claim_journal(&path) {
        Claim::Claimed(claim) => recover(&claim, false),
        Claim::Absent => Err(error(format!("{} is gone", path.display()))),
        Claim::Held => Err(io::Error::from(io::ErrorKind::WouldBlock)),
        Claim::Changed => Err(error(format!("{} was replaced", path.display()))),
        Claim::Error(e) => Err(e),
    }
}

pub(crate) fn recover(claim: &JournalClaim, keep: bool) -> io::Result<()> {
    let journal = claim.path();
    let j = match claim.current()? {
        Current::Same => Journal::read_claimed(claim)?,
        Current::Retired => {
            return match fs::symlink_metadata(journal.with_extension("reversal")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => durability::sync_parent(journal),
                _ => Err(error(
                    "retired reversal still has recovery storage; manual resolution required",
                )),
            }
        }
        Current::Changed => {
            return Err(error(format!(
                "reversal journal {} was replaced while claimed; nothing done",
                journal.display()
            )))
        }
    };
    let mut log = Log {
        file: claim.file().try_clone()?,
        path: journal.into(),
        staging: journal.with_extension("reversal"),
        journal: j,
        poisoned: false,
    };
    log.file.set_len(log.journal.valid_len)?;
    log.file.sync_all()?;
    if log.journal.settled() {
        return log.retire();
    }
    if keep {
        preflight_compensation(&mut log)?;
        if !log.journal.restoring.is_empty() || log.journal.moves.iter().any(|m| m.restoring) {
            return Err(error("compensation already started; finish Revert first"));
        }
        log.verify_current()?;
        finish_case_hops(&mut log)?;
        for m in &log.journal.moves {
            if m.after.is_some() {
                // A later move may have taken this move's entry on, as the
                // second hop of a case-only rename does.
                let to = path(&m.to);
                if identity(&to)?.is_some() {
                    durability::sync_node(&to)?;
                } else {
                    durability::sync_existing_parent(&to)?;
                }
                durability::sync_existing_parent(&path(&m.from))?;
            }
        }
        for s in &log.journal.steps {
            for e in &s.entries {
                let p = path(&e.path);
                if identity(&p)?.is_some() {
                    durability::sync_node(&p)?;
                } else {
                    durability::sync_existing_parent(&p)?;
                }
            }
        }
        return log.settle("kept");
    }
    compensate(&mut log, None)?;
    log.settle("rolled-back")
}

fn preflight_compensation(log: &mut Log) -> io::Result<()> {
    if !log.journal.trash_pending.is_empty() {
        return Err(error(format!(
            "uncertain Trash mapping; inspect original paths and Trash; backups retained at {}",
            log.staging.display()
        )));
    }
    for p in &log.journal.parts {
        super::transfer::remove_owned_entry(&path(p)).map_err(error)?;
    }
    let mut last_restored = BTreeMap::new();
    for r in &log.journal.records {
        if let Record::AtomicRestored { index, state } = r {
            let m = &log.journal.moves[*index];
            last_restored.insert(m.from.clone(), Some(state.clone()));
            last_restored.insert(m.to.clone(), None);
        }
        if let Record::Restored { step, entry, state } = r {
            last_restored.insert(
                log.journal.steps[*step].entries[*entry].path.clone(),
                state.clone(),
            );
        }
    }
    // A name restored absent may find the entry restored under another case
    // of it, as the old name of a case-only rename does.
    for (p, state) in &last_restored {
        let now = identity(&path(p))?;
        if matches(now.as_ref(), state.as_ref())
            || (state.is_none() && now.is_some() && folded_onto_expected(p, &last_restored)?)
        {
            continue;
        }
        return Err(error(format!(
            "restored path changed: {}",
            path(p).display()
        )));
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Compensation {
    pub(crate) done: std::sync::atomic::AtomicU64,
    pub(crate) total: std::sync::atomic::AtomicU64,
    pub(crate) known: std::sync::atomic::AtomicBool,
    pub(crate) bytes: Arc<Progress>,
}

fn compensate(log: &mut Log, counter: Option<&Compensation>) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    preflight_compensation(log)?;
    struct Uninstall;
    impl Drop for Uninstall {
        fn drop(&mut self) {
            PROGRESS.with(|p| *p.borrow_mut() = None);
        }
    }
    let _uninstall = counter.map(|c| {
        let total: usize = log
            .journal
            .order
            .iter()
            .map(|m| match m {
                Mutation::Step(step) => log.journal.steps[*step].entries.len(),
                Mutation::Atomic(_) => 1,
            })
            .sum();
        c.total.store(total as u64, Ordering::Relaxed);
        c.known.store(true, Ordering::Release);
        PROGRESS.with(|p| *p.borrow_mut() = Some(c.bytes.clone()));
        Uninstall
    });
    let unit = || {
        if let Some(c) = counter {
            #[cfg_attr(not(feature = "test-hooks"), allow(unused_variables))]
            let done = c.done.fetch_add(1, Ordering::Relaxed) + 1;
            #[cfg(feature = "test-hooks")]
            if done == 1 {
                super::wayland_test::compensation(|| {
                    super::reversal_helper::wire::Event::CompensationProgress {
                        done_units: c.done.load(Ordering::Relaxed),
                        total_units: c
                            .known
                            .load(Ordering::Acquire)
                            .then(|| c.total.load(Ordering::Relaxed)),
                        bytes: c.bytes.bytes(),
                    }
                });
            }
        }
    };
    #[cfg(feature = "test-hooks")]
    if counter.is_some() {
        super::crash_test::compensation_delay();
    }
    for mutation in log.journal.order.clone().into_iter().rev() {
        let step = match mutation {
            Mutation::Step(step) => step,
            Mutation::Atomic(index) => {
                restore_atomic(log, index)?;
                unit();
                continue;
            }
        };
        let entries = log.journal.steps[step].entries.clone();
        let mut order: Vec<_> = (0..entries.len()).collect();
        order.sort_by_key(|&n| {
            (
                entries[n].before.is_some(),
                if entries[n].before.is_none() {
                    usize::MAX - path(&entries[n].path).components().count()
                } else {
                    path(&entries[n].path).components().count()
                },
            )
        });
        for n in order {
            restore_entry(log, step, n)?;
            unit();
        }
        // Child restoration changes parent times. Finalize directory metadata
        // postorder, only for directories with a `DirReconstructed` record (rebuilt or
        // survived, in this or an interrupted run), and
        // only from an unchanged retained before-image. This records the single
        // authoritative `Restored` for the directory (its final state), so an
        // interruption before it leaves no stale intermediate state to reject.
        for n in (0..entries.len()).rev() {
            let e = &entries[n];
            if !e.before.as_ref().is_some_and(Identity::directory)
                || !log.journal.reconstructed.contains_key(&(step, n))
                || log.journal.restored.contains_key(&(step, n))
            {
                continue;
            }
            let p = path(&e.path);
            let slot = e
                .slot
                .as_ref()
                .ok_or_else(|| error("missing directory before image"))?;
            let b = log.staging.join(slot);
            validate_directory_image(e, &b)?;
            restore_directory(log, step, n, e, &p)?;
            copy_directory_metadata(&b, &p)?;
            #[cfg(feature = "test-hooks")]
            super::crash_test::hit("recovery-directory-metadata", &p);
            durability::sync_node(&p)?;
            log.append(Record::Restored {
                step,
                entry: n,
                state: identity(&p)?,
            })?;
        }
    }
    Ok(())
}
fn restore_entry(log: &mut Log, step: usize, n: usize) -> io::Result<()> {
    let e = log.journal.steps[step].entries[n].clone();
    if log.journal.steps[step]
        .after
        .as_ref()
        .is_some_and(|a| unchanged_entry(&e, a[n].as_ref()))
    {
        return Ok(());
    }
    let p = path(&e.path);
    if log.journal.restored.contains_key(&(step, n)) {
        return Ok(());
    }
    if e.before.as_ref().is_some_and(Identity::directory) {
        return restore_directory(log, step, n, &e, &p);
    }
    let current = identity(&p)?;
    let before_matches = matches(current.as_ref(), e.before.as_ref())
        || compensated_matches(&log.journal, &e.path, e.before.as_ref(), current.as_ref());
    let after = log.journal.steps[step].after.as_ref().map(|a| &a[n]);
    let started = log.journal.restoring.contains(&(step, n));
    // After its own `RestoreIntent`, a hard-link entry may already hold the re-link
    // of its target: accepted only for exactly the target's inode, which this step
    // links back. Linking changes the inode's ctime, so `before` cannot match.
    let relinked = match (&e.hardlink, &e.before, &current) {
        (Some(target), Some(before), Some(c)) if started => identity(&path(target))?
            .is_some_and(|t| before.renamed(&t) && c.dev == t.dev && c.ino == t.ino),
        _ => false,
    };
    let from_backup = relinked
        || match (&current, &e.backup) {
            (Some(c), Some(b)) => b.renamed(c),
            _ => false,
        };
    let q = quarantine_path(log, step, n, &p)?;
    if started && identity(&q)?.is_some() {
        let expected = after
            .and_then(Option::as_ref)
            .ok_or_else(|| error("unobserved recovery quarantine; manual resolution required"))?;
        quarantine_remove(log, step, n, &p, expected)?;
    }
    if !before_matches
        && !(started && (current.is_none() || from_backup))
        && !after.is_some_and(|a| {
            matches(current.as_ref(), a.as_ref())
                || compensated_matches(&log.journal, &e.path, a.as_ref(), current.as_ref())
        })
    {
        return Err(error(format!(
            "ambiguous or changed reversal path {}; backups retained at {}",
            p.display(),
            log.staging.display()
        )));
    }
    if !started {
        log.append(Record::RestoreIntent { step, entry: n })?;
    }
    if !before_matches && !from_backup {
        if let Some(current) = &current {
            quarantine_remove(log, step, n, &p, current)?;
        }
        if let Some(slot) = &e.slot {
            let b = log.staging.join(slot);
            if let Some(target) = &e.hardlink {
                let target = path(target);
                let t = identity(&target)?
                    .ok_or_else(|| error("hard-link target missing; backup retained"))?;
                let original = e
                    .before
                    .as_ref()
                    .ok_or_else(|| error("missing hard-link identity"))?;
                if !original.renamed(&t) {
                    return Err(error("hard-link target changed; backup retained"));
                }
                fs::hard_link(&target, &p)?;
                durability::sync_node(&p)?;
            } else {
                let backup = identity(&b)?
                    .ok_or_else(|| error(format!("missing reversal backup {}", b.display())))?;
                if !matches(Some(&backup), e.backup.as_ref()) {
                    return Err(error("reversal backup changed"));
                }
                super::staging::restore_victim(
                    &log.staging,
                    &super::staging::StagedRef {
                        slot: slot.clone(),
                        victim: p.clone(),
                    },
                    &p,
                )
                .map_err(error)?;
            }
        }
    }
    if identity(&p)?.is_some() {
        durability::sync_node(&p)?;
    } else {
        durability::sync_existing_parent(&p)?;
    }
    log.append(Record::Restored {
        step,
        entry: n,
        state: identity(&p)?,
    })
}

fn validate_directory_image(e: &Entry, image: &Path) -> io::Result<()> {
    let actual = identity(image)?;
    if actual.is_none() || actual != e.backup {
        return Err(error(format!(
            "reversal directory backup changed or missing: {}; backups retained",
            image.display()
        )));
    }
    Ok(())
}

fn reconstruction_path(log: &Log, step: usize, n: usize, p: &Path) -> io::Result<PathBuf> {
    Ok(quarantine_path(log, step, n, p)?.with_extension("recover-dir"))
}

fn restore_directory(log: &mut Log, step: usize, n: usize, e: &Entry, p: &Path) -> io::Result<()> {
    let slot = e
        .slot
        .as_ref()
        .ok_or_else(|| error("missing directory before image"))?;
    validate_directory_image(e, &log.staging.join(slot))?;
    let current = identity(p)?;
    let temporary = reconstruction_path(log, step, n, p)?;
    if let Some(rec) = log.journal.reconstructed.get(&(step, n)).cloned() {
        let rec = rec.ok_or_else(|| error("reconstructed directory without identity"))?;
        if let Some(c) = &current {
            if !c.directory() || c.dev != rec.dev || c.ino != rec.ino {
                return Err(error(format!(
                    "reversal directory {} changed since reconstruction; backups retained",
                    p.display()
                )));
            }
            if identity(&temporary)?.is_some() {
                return Err(error(
                    "both reconstruction paths occupied; backups retained",
                ));
            }
        } else {
            if identity(&temporary)? != Some(rec) {
                return Err(error(
                    "prepared recovery directory changed or missing; backups retained",
                ));
            }
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                &temporary,
                rustix::fs::CWD,
                p,
                rustix::fs::RenameFlags::NOREPLACE,
            )?;
            #[cfg(feature = "test-hooks")]
            super::crash_test::hit("recovery-directory-installed", p);
        }
        return durability::sync_node(p);
    }
    let before = e
        .before
        .as_ref()
        .ok_or_else(|| error("directory entry without before image"))?;
    let started = log.journal.restoring.contains(&(step, n));
    let observed = log.journal.steps[step]
        .after
        .as_ref()
        .map(|states| &states[n]);
    let survived = current
        .as_ref()
        .is_some_and(|c| c.directory() && c.dev == before.dev && c.ino == before.ino)
        && (matches(current.as_ref(), e.before.as_ref())
            || observed.is_some_and(|state| matches(current.as_ref(), state.as_ref()))
            || compensated_matches(&log.journal, &e.path, e.before.as_ref(), current.as_ref()));
    if current.is_some() && !survived {
        return Err(error(format!(
            "reversal path {} is occupied by an unexpected entry; backups retained",
            p.display()
        )));
    }
    if !started {
        log.append(Record::RestoreIntent { step, entry: n })?;
    }
    if survived {
        log.append(Record::DirReconstructed {
            step,
            entry: n,
            state: current,
        })?;
        return Ok(());
    }
    // Create atomically with private permissions (no mkdir/chmod exposure window).
    // An existing temporary entry without a recorded inode is ambiguous.
    fs::DirBuilder::new().mode(0o700).create(&temporary)?;
    durability::sync_node(&temporary)?;
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit("recovery-directory-unrecorded", p);
    log.append(Record::DirReconstructed {
        step,
        entry: n,
        state: identity(&temporary)?,
    })?;
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit("recovery-directory-prepared", p);
    restore_directory(log, step, n, e, p)
}

fn restore_atomic(log: &mut Log, index: usize) -> io::Result<()> {
    let m = log.journal.moves[index].clone();
    if m.restored.is_some() || (m.done && m.after.is_none()) {
        return Ok(());
    }
    let from = path(&m.from);
    let to = path(&m.to);
    let f = identity(&from)?;
    let t = identity(&to)?;
    let already = f.as_ref().is_some_and(|f| m.before.renamed(f)) && t.is_none();
    if !(already || (f.is_none() && t.as_ref().is_some_and(|t| m.before.renamed(t)))) {
        return Err(error(format!(
            "atomic reversal paths changed: {} and {}; journal retained",
            from.display(),
            to.display()
        )));
    }
    // A trashed folder moves back only with exactly the nodes it had: an added,
    // removed or changed node keeps the journal.
    if !already {
        if let Some(nodes) = &m.nodes {
            if !same_nodes(&tree_identities(&to, m.before.dev)?, nodes) {
                return Err(error(format!(
                    "{} changed inside since the undo; journal retained",
                    to.display()
                )));
            }
        }
    }
    if !m.restoring {
        log.append(Record::AtomicRestore { index })?;
    }
    if !already {
        durability::sync_rename(&to, &from)?;
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            &to,
            rustix::fs::CWD,
            &from,
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
        let restored =
            identity(&from)?.ok_or_else(|| error("restored atomic inode disappeared"))?;
        if !m.before.renamed(&restored) {
            return Err(error(
                "atomic recovery occupant changed; both paths retained",
            ));
        }
    }
    durability::sync_rename(&to, &from)?;
    let state = identity(&from)?.ok_or_else(|| error("restored atomic source missing"))?;
    log.append(Record::AtomicRestored { index, state })
}
fn unchanged_entry(e: &Entry, after: Option<&Identity>) -> bool {
    !e.before.as_ref().is_some_and(Identity::directory) && matches(e.before.as_ref(), after)
}

fn quarantine_remove(
    log: &Log,
    step: usize,
    n: usize,
    p: &Path,
    expected: &Identity,
) -> io::Result<()> {
    let q = quarantine_path(log, step, n, p)?;
    if identity(&q)?.is_some() {
        if identity(p)?.is_some() {
            return Err(error(format!(
                "both recovery paths occupied: {} and {}",
                p.display(),
                q.display()
            )));
        }
    } else {
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            p,
            rustix::fs::CWD,
            &q,
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("recovery-quarantined", p);
        durability::sync_parent(&q)?;
    }
    let moved = identity(&q)?.ok_or_else(|| error("quarantined entry disappeared"))?;
    if !expected.renamed(&moved) {
        let restore = rustix::fs::renameat_with(
            rustix::fs::CWD,
            &q,
            rustix::fs::CWD,
            p,
            rustix::fs::RenameFlags::NOREPLACE,
        );
        durability::sync_parent(p)?;
        return Err(error(format!(
            "recovery occupant changed; retained at {} (restore: {restore:?})",
            q.display()
        )));
    }
    if let Err(e) = super::transfer::remove_owned_entry(&q) {
        let restore = rustix::fs::renameat_with(
            rustix::fs::CWD,
            &q,
            rustix::fs::CWD,
            p,
            rustix::fs::RenameFlags::NOREPLACE,
        );
        durability::sync_parent(p)?;
        return Err(error(format!("{e}; quarantine restore: {restore:?}")));
    }
    durability::sync_parent(p)
}
fn quarantine_path(log: &Log, step: usize, n: usize, p: &Path) -> io::Result<PathBuf> {
    let parent = p
        .parent()
        .ok_or_else(|| error("cannot compensate a filesystem root"))?;
    let id = log
        .path
        .file_stem()
        .ok_or_else(|| error("missing reversal id"))?
        .to_string_lossy();
    Ok(parent.join(format!(".drake-{id}-{step}-{n}.recover")))
}

fn compensated_matches(
    j: &Journal,
    p: &[u8],
    original: Option<&Identity>,
    current: Option<&Identity>,
) -> bool {
    match j.last_compensation.get(p) {
        Some(CompRef::AtomicFrom { index, state }) => {
            original.is_some_and(|i| j.moves[*index].before.renamed(i))
                && matches(Some(state), current)
        }
        Some(CompRef::AtomicTo) => original.is_none() && current.is_none(),
        Some(CompRef::Restored { step, entry, state }) => {
            let e = &j.steps[*step].entries[*entry];
            matches(e.before.as_ref(), original) && matches(state.as_ref(), current)
        }
        None => false,
    }
}
fn describe_edit(edit: &FileEdit) -> serde_json::Value {
    use super::edit::Provenance;
    use serde_json::json;
    let staged = |s: &super::staging::StagedRef| json!({"slot": s.slot, "victim": raw(&s.victim)});
    match edit {
        FileEdit::Job {
            kind,
            leaves,
            staging,
            shelf,
        } => {
            let leaves: Vec<_> = leaves.iter().map(|l| {
                let provenance = match &l.provenance {
                    Provenance::Created => json!({"kind": "Created"}),
                    Provenance::Replaced { staged: s } => json!({"kind": "Replaced", "staged": staged(s)}),
                    Provenance::Merged { staged: ss, added } | Provenance::Cleanup { staged: ss, added } =>
                        json!({"kind": if matches!(l.provenance, Provenance::Merged { .. }) { "Merged" } else { "Cleanup" },
                            "staged": ss.iter().map(staged).collect::<Vec<_>>(), "added": added.iter().map(|p| raw(p)).collect::<Vec<_>>()}),
                    Provenance::PartialMove { staged: ss, added, deleted } => json!({"kind": "PartialMove",
                        "staged": ss.iter().map(staged).collect::<Vec<_>>(), "added": added.iter().map(|p| raw(p)).collect::<Vec<_>>(),
                        "deleted": deleted.iter().map(|p| raw(p)).collect::<Vec<_>>()}),
                };
                json!({"src": raw(&l.src), "dst": raw(&l.dst), "provenance": provenance})
            }).collect();
            json!({"variant": "Job", "kind": format!("{kind:?}"), "leaves": leaves, "staging": raw(staging),
                "shelf": shelf.iter().map(|p| raw(p)).collect::<Vec<_>>()})
        }
        FileEdit::Rename { dir, old, new } => {
            json!({"variant": "Rename", "dir": raw(dir), "old": old.as_bytes(), "new": new.as_bytes()})
        }
        FileEdit::Trash { src } => json!({"variant": "Trash", "src": raw(src)}),
        FileEdit::TrashBatch { srcs } => {
            json!({"variant": "TrashBatch", "srcs": srcs.iter().map(|p| raw(p)).collect::<Vec<_>>()})
        }
        FileEdit::TrashExact { entries } => {
            json!({"variant": "TrashExact", "entries": entries.iter().map(|e|
            json!({"src": raw(&e.src), "info": raw(&e.info), "payload": raw(&e.payload), "dev": e.dev, "ino": e.ino})).collect::<Vec<_>>()})
        }
        FileEdit::MkDir { path, created }
        | FileEdit::Touch { path, created }
        | FileEdit::PastedBytes { path, created, .. } => {
            json!({"variant": match edit { FileEdit::MkDir { .. } => "MkDir", FileEdit::Touch { .. } => "Touch", _ => "PastedBytes" },
                "path": raw(path), "created": created.get(),
                "payload_file": if matches!(edit, FileEdit::PastedBytes { .. }) { Some("clipboard") } else { None }})
        }
        FileEdit::Symlink {
            target,
            link_path,
            created,
        }
        | FileEdit::Hardlink {
            target,
            link_path,
            created,
        } => {
            json!({"variant": if matches!(edit, FileEdit::Symlink { .. }) { "Symlink" } else { "Hardlink" },
                "target": raw(target), "link_path": raw(link_path), "created": created.get()})
        }
        FileEdit::LinkReplaced {
            dir,
            old_name,
            old_target,
            new_name,
            new_target,
        } => json!({"variant": "LinkReplaced", "dir": raw(dir), "old_name": old_name.as_bytes(),
            "old_target": raw(old_target), "new_name": new_name.as_bytes(), "new_target": raw(new_target)}),
    }
}

#[cfg(test)]
mod tests {
    use super::super::edit::{JobKind, Leaf, Provenance};
    use super::*;
    use std::cell::Cell;
    use std::sync::Arc;

    fn take_over_after_drop(journal_id: Uuid) -> TakeOver {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match take_over(journal_id) {
                TakeOver::Contended if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                other => return other,
            }
        }
    }

    fn begin_retry_after_drop(direction: Direction, edit: &FileEdit, retry: Uuid) -> Log {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match Log::begin(Uuid::new_v4(), direction, edit, Some(retry)) {
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                other => return other.unwrap(),
            }
        }
    }

    fn run_retry_after_drop(direction: Direction, mut edit: FileEdit, token: Uuid) -> ResultInfo {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let r = run(Uuid::new_v4(), direction, edit, Some(token));
            let held = r.message.as_deref().is_some_and(|m| {
                m.starts_with("cannot prepare reversal:")
                    && m.contains(&io::Error::from(io::ErrorKind::WouldBlock).to_string())
            });
            if !held || std::time::Instant::now() >= deadline {
                return r;
            }
            edit = r.edit;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("drake-reversal-{}", Uuid::new_v4()));
            fs::create_dir(&p).unwrap();
            super::super::recovery::set_jobs_base_for_test(p.join("data"));
            Self(p)
        }
        fn p(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
        // Fixture methods borrow the fixture so its jobs base stays installed for the call.
        #[allow(clippy::unused_self)]
        fn abandoned(&self, direction: Direction, edit: &mut FileEdit) -> PathBuf {
            let log = Rc::new(RefCell::new(
                Log::begin(Uuid::new_v4(), direction, edit, None).unwrap(),
            ));
            let p = log.borrow().path.clone();
            ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
            let result = match direction {
                Direction::Undo => edit.undo(&mut ()),
                Direction::Redo => match edit {
                    FileEdit::Job {
                        kind,
                        leaves,
                        staging,
                        ..
                    } => redo_job(*kind, leaves, staging, &log),
                    _ => edit.edit(&mut ()),
                },
            };
            ACTIVE.with(|a| *a.borrow_mut() = None);
            result.unwrap();
            drop(log);
            p
        }
        #[allow(clippy::unused_self)]
        fn recover(&self, journal: &Path, keep: bool) -> io::Result<()> {
            match journal_claim::claim_after_drop(journal) {
                Claim::Claimed(claim) => recover(&claim, keep),
                Claim::Error(e) => Err(e),
                other => Err(error(format!(
                    "cannot claim {}: {other:?}",
                    journal.display()
                ))),
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            ACTIVE.with(|a| *a.borrow_mut() = None);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn execute_records_durable_outcome_for_takeover() {
        let f = Fixture::new();
        let dir = f.p("made");
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let edit = FileEdit::MkDir {
            path: dir.clone(),
            created: Cell::new(true),
        };
        let (log, info) = execute(id, Direction::Undo, edit, None, None);
        assert_eq!(info.breakage, Breakage::None);
        assert!(info.retry.is_none(), "a committed reversal is settled");
        assert!(!dir.exists(), "undo of mkdir removed the directory");
        drop(log);
        assert!(
            super::super::recovery::jobs_dir_for_test()
                .join(format!("{id}.journal"))
                .exists(),
            "an un-retired settled journal must survive for takeover"
        );
        match take_over_after_drop(id) {
            TakeOver::Resolved(o) => {
                assert_eq!(o.breakage, Breakage::None);
                assert!(o.retry.is_none());
                assert!(matches!(o.edit, Some(FileEdit::MkDir { .. })));
            }
            _ => panic!("expected Resolved from the durable Outcome record"),
        }
        assert!(matches!(take_over_after_drop(id), TakeOver::Absent));
        assert!(!super::super::recovery::jobs_dir_for_test()
            .join(format!("{id}.journal"))
            .exists());
    }

    #[test]
    fn execute_with_progress_counts_replayed_bytes_and_items() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a"), vec![1u8; 4096]).unwrap();
        fs::write(src.join("sub/b"), vec![2u8; 1000]).unwrap();
        let expected = super::super::transfer::Progress::new();
        super::super::transfer::scan(std::slice::from_ref(&src), &expected);
        let edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf::created(src, dst.clone())],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let progress = Arc::new(super::super::transfer::Progress::new());
        let (_log, info) = execute(
            Uuid::new_v4(),
            Direction::Redo,
            edit,
            None,
            Some(progress.clone()),
        );
        assert_eq!(info.breakage, Breakage::None, "{:?}", info.message);
        assert_eq!(fs::read(dst.join("sub/b")).unwrap(), vec![2u8; 1000]);
        assert_eq!(progress.bytes(), expected.total_bytes());
        assert_eq!(progress.items(), expected.total_items());
        assert!(
            current_progress().is_none(),
            "execute clears the thread-local on return"
        );
    }

    #[test]
    fn journal_backup_is_not_counted_as_transfer() {
        let f = Fixture::new();
        let dst = f.p("dst");
        fs::write(f.p("src"), vec![3u8; 5000]).unwrap();
        fs::write(&dst, vec![3u8; 5000]).unwrap();
        let edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf::created(f.p("src"), dst.clone())],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let progress = Arc::new(super::super::transfer::Progress::new());
        let (_log, info) = execute(
            Uuid::new_v4(),
            Direction::Undo,
            edit,
            None,
            Some(progress.clone()),
        );
        assert_eq!(info.breakage, Breakage::None, "{:?}", info.message);
        assert!(!dst.exists());
        assert_eq!((progress.bytes(), progress.items()), (0, 0));
        assert!(
            !progress.preparing(),
            "preparation phase ends with the step"
        );
    }

    #[test]
    fn merging_redo_move_counts_transfer_exactly_once() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a"), vec![1u8; 3000]).unwrap();
        fs::write(src.join("sub/b"), vec![2u8; 700]).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(dst.join("unrelated"), b"keep").unwrap();
        let expected = super::super::transfer::Progress::new();
        super::super::transfer::scan(std::slice::from_ref(&src), &expected);
        let edit = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![Leaf {
                src: src.clone(),
                dst: dst.clone(),
                provenance: Provenance::Merged {
                    staged: vec![],
                    added: vec![],
                },
            }],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let progress = Arc::new(super::super::transfer::Progress::new());
        let (_log, info) = execute(
            Uuid::new_v4(),
            Direction::Redo,
            edit,
            None,
            Some(progress.clone()),
        );
        assert_eq!(info.breakage, Breakage::None, "{:?}", info.message);
        assert!(!src.exists());
        assert_eq!(fs::read(dst.join("sub/b")).unwrap(), vec![2u8; 700]);
        assert_eq!(fs::read(dst.join("unrelated")).unwrap(), b"keep");
        assert_eq!(progress.bytes(), expected.total_bytes());
        assert_eq!(progress.items(), expected.total_items());
    }

    #[test]
    fn preparation_scope_hides_counter_and_restores_on_unwind() {
        let progress = Arc::new(super::super::transfer::Progress::new());
        PROGRESS.with(|p| *p.borrow_mut() = Some(progress.clone()));
        {
            let _scope = preparation();
            assert!(current_progress().is_some_and(|p| Arc::ptr_eq(&p, &progress)));
            assert!(!progress.preparing());
        }
        let f = Fixture::new();
        let edit = FileEdit::MkDir {
            path: f.p("x"),
            created: Cell::new(true),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log));
        let shared = |p: &Option<Arc<super::super::transfer::Progress>>| {
            p.as_ref().is_some_and(|p| Arc::ptr_eq(p, &progress))
        };
        {
            let _outer = preparation();
            let private = current_progress();
            assert!(
                private.is_some() && !shared(&private),
                "backups count privately"
            );
            assert!(progress.preparing());
            {
                let _inner = preparation();
                assert!(progress.preparing());
            }
            assert!(progress.preparing(), "an inner scope keeps the outer phase");
            assert!(!shared(&current_progress()));
            progress.request_cancel();
            assert!(
                current_progress().is_some_and(|p| p.is_cancelled()),
                "backups observe cancel"
            );
        }
        assert!(current_progress().is_some_and(|p| Arc::ptr_eq(&p, &progress)));
        assert!(!progress.preparing());
        let unwound = std::panic::catch_unwind(|| {
            let _scope = preparation();
            panic!("backup failed");
        });
        assert!(unwound.is_err());
        assert!(current_progress().is_some_and(|p| Arc::ptr_eq(&p, &progress)));
        assert!(!progress.preparing());
        PROGRESS.with(|p| *p.borrow_mut() = None);
        ACTIVE.with(|a| *a.borrow_mut() = None);
    }

    #[test]
    fn cancel_before_start_mutates_nothing() {
        let f = Fixture::new();
        let (src, dst) = (f.p("src"), f.p("dst"));
        fs::write(&dst, b"moved").unwrap();
        let edit = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![Leaf::created(src.clone(), dst.clone())],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let progress = Arc::new(super::super::transfer::Progress::new());
        progress.request_cancel();
        let (log, info) = execute(Uuid::new_v4(), Direction::Undo, edit, None, Some(progress));
        assert!(info.cancelled);
        assert_eq!(info.breakage, Breakage::Transient);
        assert!(info.retry.is_some(), "the caller settles the cancel");
        let mut log = log.unwrap();
        let original = finish_cancel(&mut log, &Compensation::default()).unwrap();
        assert!(matches!(original, FileEdit::Job { .. }));
        assert_eq!(
            Journal::read(&log.path).unwrap().settled_disposition(),
            Some("cancelled")
        );
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"moved");
    }

    #[test]
    fn cancelled_retry_folds_the_journals_original_edit() {
        let f = Fixture::new();
        let id = Uuid::new_v4();
        let original = FileEdit::MkDir {
            path: f.p("original"),
            created: Cell::new(true),
        };
        drop(Log::begin(id, Direction::Undo, &original, None).unwrap());
        let rewritten = FileEdit::MkDir {
            path: f.p("rewritten"),
            created: Cell::new(true),
        };
        let mut log = begin_retry_after_drop(Direction::Undo, &rewritten, id);
        match finish_cancel(&mut log, &Compensation::default()).unwrap() {
            FileEdit::MkDir { path, .. } => assert_eq!(path, f.p("original")),
            other => panic!("expected the original edit, got {other}"),
        }
    }

    #[test]
    fn a_failure_before_a_cancel_stays_a_failure() {
        let f = Fixture::new();
        let edit = FileEdit::MkDir {
            path: f.p("x"),
            created: Cell::new(true),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        let progress = Arc::new(super::super::transfer::Progress::new());
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        PROGRESS.with(|p| *p.borrow_mut() = Some(progress.clone()));
        STOP.with(|s| s.set(Stop::Running));
        note_failure();
        progress.request_cancel();
        assert!(checkpoint().is_err(), "a cancel still stops further work");
        assert_eq!(STOP.with(std::cell::Cell::get), Stop::Failed);
        ACTIVE.with(|a| *a.borrow_mut() = None);
        PROGRESS.with(|p| *p.borrow_mut() = None);
        STOP.with(|s| s.set(Stop::Running));
    }

    #[test]
    fn execute_without_progress_leaves_no_thread_local() {
        let f = Fixture::new();
        let src = f.p("src");
        fs::write(&src, b"payload").unwrap();
        let edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf::created(src, f.p("dst"))],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let (_log, info) = execute(Uuid::new_v4(), Direction::Redo, edit, None, None);
        assert_eq!(info.breakage, Breakage::None, "{:?}", info.message);
        assert_eq!(fs::read(f.p("dst")).unwrap(), b"payload");
        assert!(current_progress().is_none());
    }

    #[test]
    fn cancelled_outcome_must_be_transient_without_retry() {
        let f = Fixture::new();
        let edit = FileEdit::MkDir {
            path: f.p("x"),
            created: Cell::new(true),
        };
        for (breakage, retry) in [
            (Breakage::None, None),
            (Breakage::Transient, Some(Uuid::new_v4())),
        ] {
            let mut log = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
            assert!(log
                .write_outcome("cancelled", breakage, retry, &edit)
                .is_err());
        }
        let mut log = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        log.write_outcome("cancelled", Breakage::Transient, None, &edit)
            .unwrap();
        let o = Journal::read(&log.path)
            .unwrap()
            .outcome()
            .cloned()
            .unwrap();
        assert_eq!(
            (o.disposition.as_str(), o.breakage, o.retry),
            ("cancelled", Breakage::Transient, None)
        );
    }

    #[test]
    fn cancelled_settlement_requires_cancelled_outcome() {
        let f = Fixture::new();
        let edit = FileEdit::MkDir {
            path: f.p("x"),
            created: Cell::new(true),
        };
        let mut rejected = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        rejected
            .write_outcome("rolled-back", Breakage::Transient, None, &edit)
            .unwrap();
        assert!(rejected
            .append(Record::Settled {
                disposition: "cancelled".into()
            })
            .is_err());
        let _ = fs::remove_file(&rejected.path);
        drop(rejected);

        let mut log = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        log.write_outcome("cancelled", Breakage::Transient, None, &edit)
            .unwrap();
        log.append(Record::Settled {
            disposition: "cancelled".into(),
        })
        .unwrap();
        let j = Journal::read(&log.path).unwrap();
        assert_eq!(j.settled_disposition(), Some("cancelled"));
        let p = log.path.clone();
        drop(log);
        assert!(
            super::super::recovery::scan_incomplete().jobs.is_empty(),
            "a settled cancel is not offered"
        );
        for _ in 0..100 {
            if !p.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            assert!(super::super::recovery::scan_incomplete().jobs.is_empty());
        }
        assert!(!p.exists(), "the scan discards a settled cancel");
    }

    #[test]
    fn cancelled_settlement_requires_full_compensation() {
        let f = Fixture::new();
        let p = f.p("x");
        fs::write(&p, b"before").unwrap();
        let edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(true),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        io_step(vec![p.clone()], || fs::write(&p, b"changed")).unwrap();
        ACTIVE.with(|a| *a.borrow_mut() = None);
        log.borrow_mut()
            .write_outcome("cancelled", Breakage::Transient, None, &edit)
            .unwrap();
        assert!(log
            .borrow_mut()
            .append(Record::Settled {
                disposition: "cancelled".into()
            })
            .is_err());
    }

    #[test]
    fn takeover_folds_a_settled_cancel_exactly_once() {
        let f = Fixture::new();
        let id = Uuid::new_v4();
        let edit = FileEdit::MkDir {
            path: f.p("x"),
            created: Cell::new(true),
        };
        let mut log = Log::begin(id, Direction::Undo, &edit, None).unwrap();
        log.write_outcome("cancelled", Breakage::Transient, None, &edit)
            .unwrap();
        log.append(Record::Settled {
            disposition: "cancelled".into(),
        })
        .unwrap();
        drop(log);
        match take_over_after_drop(id) {
            TakeOver::Resolved(o) => {
                assert_eq!(
                    (o.disposition.as_str(), o.breakage, o.retry),
                    ("cancelled", Breakage::Transient, None)
                );
                assert!(matches!(o.edit, Some(FileEdit::MkDir { .. })));
            }
            _ => panic!("expected the settled cancel"),
        }
        assert!(
            matches!(take_over_after_drop(id), TakeOver::Absent),
            "folded once, then retired"
        );
    }

    #[test]
    fn recover_refuses_a_journal_replaced_after_the_claim() {
        let root = std::env::temp_dir().join(format!("drake-claim-replaced-{}", Uuid::new_v4()));
        super::super::recovery::set_jobs_base_for_test(root.clone());
        let dir = super::super::recovery::jobs_dir_for_test();
        let j = dir.join(format!("{}.journal", Uuid::new_v4()));
        fs::write(&j, PREFIX).unwrap();
        let Claim::Claimed(claim) = journal_claim::claim_journal(&j) else {
            panic!("claim")
        };
        fs::remove_file(&j).unwrap();
        let replacement = [PREFIX, b"replacement"].concat();
        fs::write(&j, &replacement).unwrap();
        let err = recover(&claim, false).unwrap_err();
        assert!(err.to_string().contains("replaced"), "{err}");
        let err = recover(&claim, true).unwrap_err();
        assert!(err.to_string().contains("replaced"), "{err}");
        assert_eq!(
            fs::read(&j).unwrap(),
            replacement,
            "the replacement is untouched"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn takeover_keeps_a_retained_failure_journal() {
        let f = Fixture::new();
        let id = Uuid::new_v4();
        let edit = FileEdit::MkDir {
            path: f.p("x"),
            created: Cell::new(true),
        };
        let mut log = Log::begin(id, Direction::Undo, &edit, None).unwrap();
        log.write_outcome("failed", Breakage::Transient, Some(id), &edit)
            .unwrap();
        drop(log);
        assert!(matches!(take_over_after_drop(id), TakeOver::Retained));
        assert!(
            super::super::recovery::jobs_dir_for_test()
                .join(format!("{id}.journal"))
                .exists(),
            "takeover must retain a failed reversal's recovery data"
        );
    }

    #[test]
    fn successful_retry_outcome_supersedes_a_prior_failure() {
        let f = Fixture::new();
        let id = Uuid::new_v4();
        let edit = FileEdit::MkDir {
            path: f.p("x"),
            created: Cell::new(true),
        };
        let mut log = Log::begin(id, Direction::Undo, &edit, None).unwrap();
        log.write_outcome("failed", Breakage::Transient, Some(id), &edit)
            .unwrap();
        log.write_outcome("committed", Breakage::None, None, &edit)
            .unwrap();
        drop(log);
        match take_over_after_drop(id) {
            TakeOver::Resolved(o) => {
                assert_eq!(o.breakage, Breakage::None);
                assert!(o.retry.is_none());
            }
            _ => panic!("the superseding committed outcome must win over the prior failure"),
        }
    }

    #[test]
    fn takeover_keeps_a_settled_journal_while_staging_remains() {
        if rustix::process::geteuid().is_root() {
            return;
        }
        let f = Fixture::new();
        let dir = f.p("made");
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let mut edit = FileEdit::MkDir {
            path: dir.clone(),
            created: Cell::new(true),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(id, Direction::Undo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        edit.undo(&mut ()).unwrap();
        ACTIVE.with(|a| *a.borrow_mut() = None);
        log.borrow_mut()
            .write_outcome("committed", Breakage::None, None, &edit)
            .unwrap();
        let journal = log.borrow().path.clone();
        let staging = log.borrow().staging.clone();
        drop(log);
        let locked = staging.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("private"), b"copy").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();

        assert!(matches!(take_over_after_drop(id), TakeOver::Resolved(_)));
        assert!(journal.exists(), "the journal outlives its staging");
        assert!(Journal::parse(&fs::read(&journal).unwrap())
            .unwrap()
            .settled());
        assert!(locked.join("private").exists());

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        let scan = super::super::recovery::scan_after_drop();
        assert!(scan.jobs.is_empty());
        drop(scan);
        assert!(!journal.exists());
        assert!(!staging.exists());
    }

    #[test]
    fn takeover_refuses_an_outcome_after_compensation_started() {
        let f = Fixture::new();
        let dir = f.p("made");
        fs::create_dir(&dir).unwrap();
        let id = Uuid::new_v4();
        let mut edit = FileEdit::MkDir {
            path: dir.clone(),
            created: Cell::new(true),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(id, Direction::Undo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        edit.undo(&mut ()).unwrap();
        ACTIVE.with(|a| *a.borrow_mut() = None);
        assert!(!dir.exists());
        log.borrow_mut()
            .write_outcome("committed", Breakage::None, None, &edit)
            .unwrap();
        log.borrow_mut()
            .append(Record::RestoreIntent { step: 0, entry: 0 })
            .unwrap();
        log.borrow_mut()
            .append(Record::Restored {
                step: 0,
                entry: 0,
                state: None,
            })
            .unwrap();
        drop(log);
        assert!(matches!(take_over_after_drop(id), TakeOver::Retained));
        assert!(
            super::super::recovery::jobs_dir_for_test()
                .join(format!("{id}.journal"))
                .exists(),
            "takeover must retain a journal whose compensation was interrupted"
        );
    }

    #[test]
    fn takeover_refuses_an_outcome_after_atomic_compensation_started() {
        let f = Fixture::new();
        let from = f.p("from");
        let to = f.p("to");
        fs::write(&from, b"sole copy").unwrap();
        let id = Uuid::new_v4();
        let edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "from".into(),
            new: "to".into(),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(id, Direction::Redo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        assert!(try_atomic_move(&from, &to).unwrap());
        ACTIVE.with(|a| *a.borrow_mut() = None);
        log.borrow_mut()
            .write_outcome("committed", Breakage::None, None, &edit)
            .unwrap();
        {
            let mut g = log.borrow_mut();
            restore_atomic(&mut g, 0).unwrap();
        }
        drop(log);
        assert!(matches!(take_over_after_drop(id), TakeOver::Retained));
        assert!(
            super::super::recovery::jobs_dir_for_test()
                .join(format!("{id}.journal"))
                .exists(),
            "takeover must retain a journal whose atomic compensation was interrupted"
        );
    }

    #[test]
    fn takeover_honors_a_recovery_rollback_settlement_over_a_committed_outcome() {
        let f = Fixture::new();
        let from = f.p("from");
        let to = f.p("to");
        fs::write(&from, b"sole copy").unwrap();
        let id = Uuid::new_v4();
        let edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "from".into(),
            new: "to".into(),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(id, Direction::Redo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        assert!(try_atomic_move(&from, &to).unwrap());
        ACTIVE.with(|a| *a.borrow_mut() = None);
        log.borrow_mut()
            .write_outcome("committed", Breakage::None, None, &edit)
            .unwrap();
        {
            let mut g = log.borrow_mut();
            restore_atomic(&mut g, 0).unwrap();
            g.append(Record::Settled {
                disposition: "rolled-back".into(),
            })
            .unwrap();
        }
        drop(log);
        assert!(
            fs::read(&from).unwrap() == b"sole copy" && !to.exists(),
            "rollback took effect"
        );
        match take_over_after_drop(id) {
            TakeOver::Resolved(o) => {
                assert_eq!(o.disposition, "rolled-back");
                assert_ne!(
                    o.breakage,
                    Breakage::None,
                    "must not report committed success"
                );
            }
            _ => panic!("a completed recovery rollback is adopted as a non-success"),
        }
    }

    #[test]
    fn undo_edited_creation_recovery_restores_current_bytes() {
        let f = Fixture::new();
        let p = f.p("file");
        fs::write(&p, b"edited after creation").unwrap();
        let mut edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(true),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        assert!(!p.exists());
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(p).unwrap(), b"edited after creation");
        assert!(!j.exists());
    }

    #[test]
    fn redo_pasted_bytes_can_be_reverted_or_kept() {
        for keep in [false, true] {
            let f = Fixture::new();
            let p = f.p("paste");
            let mut edit = FileEdit::PastedBytes {
                path: p.clone(),
                data: Arc::new(b"clipboard".to_vec()),
                created: Cell::new(true),
            };
            let j = f.abandoned(Direction::Redo, &mut edit);
            f.recover(&j, keep).unwrap();
            assert_eq!(p.exists(), keep);
        }
    }

    #[test]
    fn occupied_recovery_path_is_preserved() {
        let f = Fixture::new();
        let p = f.p("file");
        fs::write(&p, b"before").unwrap();
        let mut edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(true),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        fs::write(&p, b"external replacement").unwrap();
        assert!(f.recover(&j, false).is_err());
        assert!(f.recover(&j, true).is_err());
        assert_eq!(fs::read(p).unwrap(), b"external replacement");
        assert!(j.exists());
        assert!(j.with_extension("reversal").exists());
    }

    #[test]
    fn rename_raw_bytes_recovery_restores_both_names() {
        let f = Fixture::new();
        let old = std::ffi::OsString::from_vec(b"old\xff\n".to_vec());
        let new = std::ffi::OsString::from_vec(b"new\xfe\t".to_vec());
        fs::write(f.0.join(&new), b"renamed").unwrap();
        let mut edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: old.clone(),
            new: new.clone(),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert!(!f.0.join(&old).exists());
        assert_eq!(fs::read(f.0.join(&new)).unwrap(), b"renamed");
    }

    #[test]
    fn hardlink_undo_recovery_preserves_relationship() {
        let f = Fixture::new();
        let target = f.p("target");
        let link = f.p("link");
        fs::write(&target, b"linked bytes").unwrap();
        fs::hard_link(&target, &link).unwrap();
        let mut edit = FileEdit::Hardlink {
            target: target.clone(),
            link_path: link.clone(),
            created: Cell::new(true),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert_eq!(
            fs::metadata(target).unwrap().ino(),
            fs::metadata(link).unwrap().ino()
        );
    }

    #[test]
    fn hardlink_undo_refuses_a_directory_at_the_link_path() {
        let f = Fixture::new();
        let target = f.p("target");
        let link = f.p("link");
        fs::write(&target, b"linked bytes").unwrap();
        let edit = FileEdit::Hardlink {
            target: target.clone(),
            link_path: link.clone(),
            created: Cell::new(false),
        };
        let r = run(Uuid::new_v4(), Direction::Redo, edit, None);
        assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
        fs::remove_file(&link).unwrap();
        fs::create_dir(&link).unwrap();
        fs::write(link.join("kept"), b"user data").unwrap();
        let r = run(Uuid::new_v4(), Direction::Undo, r.edit, None);
        assert_ne!(r.breakage, Breakage::None, "{:?}", r.message);
        assert!(link.is_dir(), "the directory at the link path stays");
        assert_eq!(fs::read(link.join("kept")).unwrap(), b"user data");
        assert_eq!(fs::read(&target).unwrap(), b"linked bytes");
    }

    /// `foo` and `Foo` as two hard links of one inode on a case-sensitive
    /// filesystem are two entries, never a case alias: undoing the rename
    /// `foo` → `Foo` refuses as for any uncaptured hard link, before any
    /// mutation (no retry journal), and keeps both links and the data.
    #[test]
    fn case_only_rename_between_two_hard_links_is_no_alias() {
        let f = Fixture::new();
        let lower = f.p("foo");
        let upper = f.p("Foo");
        fs::write(&lower, b"linked bytes").unwrap();
        fs::hard_link(&lower, &upper).unwrap();
        assert_eq!(alias(&upper, &lower).unwrap(), Alias::No);
        assert_eq!(alias(&lower, &upper).unwrap(), Alias::No);
        let edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "foo".into(),
            new: "Foo".into(),
        };
        let r = run(Uuid::new_v4(), Direction::Undo, edit, None);
        assert_ne!(r.breakage, Breakage::None);
        let message = r.message.unwrap_or_default();
        assert!(message.contains("hard-link"), "{message}");
        assert_eq!(r.retry, None, "refused before any mutation");
        assert_eq!(entries(&f), ["Foo", "foo"]);
        assert_eq!(
            fs::metadata(&lower).unwrap().ino(),
            fs::metadata(&upper).unwrap().ino()
        );
        assert_eq!(fs::read(&upper).unwrap(), b"linked bytes");
    }

    /// A journal abandoned after the hops of `rename_alias` (`hops == 2`) or
    /// between them (`hops == 1`, the first hop's move to the `.case` name).
    fn abandoned_alias_hops(f: &Fixture, hops: usize) -> PathBuf {
        let edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "b".into(),
            new: "a".into(),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        let p = log.borrow().path.clone();
        let id = p.file_stem().unwrap().to_string_lossy().into_owned();
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        let result = if hops == 2 {
            rename_alias(&f.p("a"), &f.p("b"))
        } else {
            try_atomic_move_as(
                &f.p("a"),
                &f.p(&format!(".drake-{id}-0.case")),
                Some(&f.p("b")),
            )
            .map(|moved| {
                assert!(moved);
            })
        };
        ACTIVE.with(|a| *a.borrow_mut() = None);
        result.unwrap();
        drop(log);
        p
    }

    /// The two hops of a case-only rename are two journaled atomic moves:
    /// a reversal that dies after either hop rolls back to the original name
    /// alone, and is kept under the new name alone, Keep taking the second hop
    /// the reversal did not. The hops' names are distinct on any filesystem,
    /// so a case-sensitive one exercises the same records and recovery; the
    /// `case_fold` Wayland suite repeats them on a case-insensitive mount.
    #[test]
    fn case_only_rename_hops_recover_after_either_hop() {
        for (hops, keep, left) in [
            (1, false, "a"),
            (1, true, "b"),
            (2, false, "a"),
            (2, true, "b"),
        ] {
            let f = Fixture::new();
            fs::write(f.p("a"), b"entry").unwrap();
            let j = abandoned_alias_hops(&f, hops);
            assert_eq!(entries(&f).len(), 1, "one entry after {hops} hops");
            f.recover(&j, keep).unwrap();
            assert_eq!(entries(&f), [left], "{hops} hops, keep {keep}");
            assert_eq!(fs::read(f.p(left)).unwrap(), b"entry");
            assert!(!j.exists(), "the settled journal is retired");
        }
    }

    /// A retry of a reversal that died between the hops of a case-only
    /// rename finds the entry under the first hop's hidden name, not under
    /// either name of the rename, and takes the recorded second hop.
    #[test]
    fn a_retry_between_case_hops_takes_the_second_hop() {
        let f = Fixture::new();
        fs::write(f.p("a"), b"entry").unwrap();
        let j = abandoned_alias_hops(&f, 1);
        let id: Uuid = j.file_stem().unwrap().to_str().unwrap().parse().unwrap();
        let edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "b".into(),
            new: "a".into(),
        };
        let r = run(Uuid::new_v4(), Direction::Undo, edit, Some(id));
        assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
        assert_eq!(r.retry, None);
        assert_eq!(entries(&f), ["b"]);
        assert_eq!(fs::read(f.p("b")).unwrap(), b"entry");
        assert!(!j.exists(), "the committed retry retires the journal");
    }

    /// The recovery prompt names an interrupted rename by its starting path
    /// and target name in the direction the journal runs, so the entry a
    /// killed case-only rename hid can be found.
    #[test]
    fn a_rename_journal_names_its_paths_for_the_recovery_prompt() {
        let f = Fixture::new();
        for (direction, from, to) in [(Direction::Redo, "a", "B"), (Direction::Undo, "B", "a")] {
            let edit = FileEdit::Rename {
                dir: f.0.clone(),
                old: "a".into(),
                new: "B".into(),
            };
            let log = Log::begin(Uuid::new_v4(), direction, &edit, None).unwrap();
            let line = Journal::parse(&fs::read(&log.path).unwrap())
                .unwrap()
                .describe();
            assert!(
                line.contains(&format!("{} to {to}", f.p(from).display())),
                "{line}"
            );
            log.retire().unwrap();
        }
    }

    #[test]
    fn failed_log_init_removes_journal_and_staging() {
        let f = Fixture::new();
        let p = f.p("made");
        fs::create_dir(&p).unwrap();
        let edit = FileEdit::MkDir {
            path: p,
            created: Cell::new(true),
        };
        let dir = super::super::recovery::jobs_dir();
        let id = Uuid::new_v4();
        let staging = dir.join(format!("{id}.reversal"));
        let probe = durability::TestProbe::start(Some((staging.clone(), 5)));
        assert!(Log::begin(id, Direction::Undo, &edit, None).is_err());
        drop(probe);
        assert!(!dir.join(format!("{id}.journal")).exists());
        assert!(!staging.exists());
    }

    #[test]
    fn headerless_reversal_journal_is_retired_by_scan() {
        let _f = Fixture::new();
        let dir = super::super::recovery::jobs_dir_for_test();
        let id = Uuid::new_v4();
        let journal = dir.join(format!("{id}.journal"));
        let staging = dir.join(format!("{id}.reversal"));
        fs::write(&journal, PREFIX).unwrap();
        fs::create_dir(&staging).unwrap();
        let torn = Uuid::new_v4();
        let torn_journal = dir.join(format!("{torn}.journal"));
        let mut bytes = PREFIX.to_vec();
        bytes.extend_from_slice(b"{\"Header\":{\"id\"");
        fs::write(&torn_journal, bytes).unwrap();
        let scan = super::super::recovery::scan_after_drop();
        assert!(scan.jobs.is_empty(), "{:?}", scan.jobs.len());
        drop(scan);
        assert!(!journal.exists());
        assert!(!staging.exists());
        assert!(!torn_journal.exists());
    }

    #[test]
    fn oversized_paste_reversal_is_refused_before_mutation() {
        let f = Fixture::new();
        let p = f.p("paste");
        // 40 MiB of 255 serialize to 160 MiB per record: the header fits the
        // journal limit, header and outcome together do not.
        let data = std::sync::Arc::new(vec![255u8; 40 * 1024 * 1024]);
        fs::write(&p, data.as_slice()).unwrap();
        let edit = FileEdit::PastedBytes {
            path: p.clone(),
            data,
            created: Cell::new(true),
        };
        let r = run(Uuid::new_v4(), Direction::Undo, edit, None);
        assert_ne!(r.breakage, Breakage::None, "{:?}", r.message);
        assert!(r.retry.is_none(), "{:?}", r.message);
        assert!(p.exists(), "the pasted file stays");
        let journals = fs::read_dir(super::super::recovery::jobs_dir()).map_or(0, |d| {
            d.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "journal"))
                .count()
        });
        assert_eq!(journals, 0, "{:?}", r.message);
    }

    #[test]
    fn hardlink_restore_resumes_after_link_before_record() {
        let f = Fixture::new();
        let target = f.p("target");
        let link = f.p("link");
        fs::write(&target, b"linked bytes").unwrap();
        fs::hard_link(&target, &link).unwrap();
        let mut edit = FileEdit::Hardlink {
            target: target.clone(),
            link_path: link.clone(),
            created: Cell::new(true),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        let j = log.borrow().path.clone();
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        edit.undo(&mut ()).unwrap();
        ACTIVE.with(|a| *a.borrow_mut() = None);
        assert!(!link.exists());
        log.borrow_mut()
            .append(Record::RestoreIntent { step: 0, entry: 0 })
            .unwrap();
        drop(log);
        // Death after the re-link, before its `Restored` record.
        fs::hard_link(&target, &link).unwrap();
        f.recover(&j, false).unwrap();
        assert_eq!(
            fs::metadata(&target).unwrap().ino(),
            fs::metadata(&link).unwrap().ino()
        );
        assert!(!j.exists());
    }

    #[test]
    fn duplicate_trash_ref_keeps_retain_push_order() {
        let f = Fixture::new();
        let edit = FileEdit::MkDir {
            path: f.p("unused"),
            created: Cell::new(false),
        };
        let mut log = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        let record = |src: &str, ino: u64| Record::TrashRef {
            src: raw(&f.p(src)),
            info: raw(&f.p(&format!("info-{src}-{ino}"))),
            payload: raw(&f.p(&format!("payload-{src}-{ino}"))),
            dev: 1,
            ino,
        };
        for r in [
            record("a", 1),
            record("b", 2),
            record("c", 3),
            record("a", 4),
            record("b", 5),
        ] {
            log.append(r).unwrap();
        }
        let order = |refs: Vec<super::super::edit::TrashRef>| -> Vec<(PathBuf, u64)> {
            refs.into_iter().map(|r| (r.src, r.ino)).collect()
        };
        let expected = vec![(f.p("c"), 3), (f.p("a"), 4), (f.p("b"), 5)];
        assert_eq!(order(log.journal.trash_refs()), expected);
        let parsed = Journal::parse(&fs::read(&log.path).unwrap()).unwrap();
        assert_eq!(order(parsed.trash_refs()), expected);
    }

    /// Journal parse cost with many Trash records; run with --ignored --nocapture.
    #[test]
    #[ignore = "opt-in timing; not a gate"]
    fn trash_ref_parse_timing() {
        let f = Fixture::new();
        let edit = FileEdit::MkDir {
            path: f.p("unused"),
            created: Cell::new(false),
        };
        let log = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        let mut bytes = fs::read(&log.path).unwrap();
        for n in 0..100_000_u64 {
            let r = Record::TrashRef {
                src: raw(&f.p(&format!("src-{n:06}"))),
                info: raw(&f.p(&format!("info-{n:06}"))),
                payload: raw(&f.p(&format!("payload-{n:06}"))),
                dev: 1,
                ino: n,
            };
            bytes.extend_from_slice(&serde_json::to_vec(&r).unwrap());
            bytes.extend_from_slice(b"\0\0");
        }
        let started = std::time::Instant::now();
        let parsed = Journal::parse(&bytes).unwrap();
        println!(
            "Journal::parse: {} trash refs, {} bytes in {:?}",
            parsed.trash_refs().len(),
            bytes.len(),
            started.elapsed()
        );
    }

    #[test]
    fn symlink_undo_recovery_never_touches_target() {
        let f = Fixture::new();
        let target = f.p("target");
        let link = f.p("link");
        fs::write(&target, b"untouched").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut edit = FileEdit::Symlink {
            target: target.clone(),
            link_path: link.clone(),
            created: Cell::new(true),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read_link(link).unwrap(), target);
        assert_eq!(fs::read(target).unwrap(), b"untouched");
    }

    fn link_edit(f: &Fixture, old: &str, new: &str) -> FileEdit {
        FileEdit::LinkReplaced {
            dir: f.0.clone(),
            old_name: old.into(),
            old_target: "old-target".into(),
            new_name: new.into(),
            new_target: "../new-target".into(),
        }
    }

    fn entries(f: &Fixture) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&f.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "data")
            .collect();
        names.sort();
        names
    }

    #[test]
    fn link_edit_undo_and_redo_replace_the_link_both_ways() {
        for (old, new) in [("link", "link"), ("old", "new")] {
            let f = Fixture::new();
            std::os::unix::fs::symlink("../new-target", f.p(new)).unwrap();
            let r = run(
                Uuid::new_v4(),
                Direction::Undo,
                link_edit(&f, old, new),
                None,
            );
            assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
            assert_eq!(fs::read_link(f.p(old)).unwrap(), Path::new("old-target"));
            assert_eq!(entries(&f), [old], "undo of {old} → {new}");
            let r = run(
                Uuid::new_v4(),
                Direction::Redo,
                link_edit(&f, old, new),
                None,
            );
            assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
            assert_eq!(fs::read_link(f.p(new)).unwrap(), Path::new("../new-target"));
            assert_eq!(entries(&f), [new], "redo of {old} → {new}");
        }
    }

    #[test]
    fn link_edit_undo_recovery_restores_the_links_before_it() {
        for (old, new) in [("link", "link"), ("old", "new")] {
            let f = Fixture::new();
            std::os::unix::fs::symlink("../new-target", f.p(new)).unwrap();
            let mut edit = link_edit(&f, old, new);
            let j = f.abandoned(Direction::Undo, &mut edit);
            assert_eq!(fs::read_link(f.p(old)).unwrap(), Path::new("old-target"));
            f.recover(&j, false).unwrap();
            assert_eq!(
                fs::read_link(f.p(new)).unwrap(),
                Path::new("../new-target"),
                "compensation restores the link as it was before the undo"
            );
            assert_eq!(entries(&f), [new], "{old} → {new}");
        }
    }

    #[test]
    fn link_edit_undo_refuses_a_link_changed_since() {
        let f = Fixture::new();
        std::os::unix::fs::symlink("someone-else", f.p("new")).unwrap();
        let r = run(
            Uuid::new_v4(),
            Direction::Undo,
            link_edit(&f, "old", "new"),
            None,
        );
        assert_ne!(r.breakage, Breakage::None);
        assert_eq!(
            fs::read_link(f.p("new")).unwrap(),
            Path::new("someone-else")
        );
        assert_eq!(entries(&f), ["new"]);
    }

    #[test]
    fn mkdir_undo_recovery_restores_directory() {
        let f = Fixture::new();
        let p = f.p("dir");
        fs::create_dir(&p).unwrap();
        let mut edit = FileEdit::MkDir {
            path: p.clone(),
            created: Cell::new(true),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert!(p.is_dir());
    }

    fn mtime_pair(p: &Path) -> (i64, i64) {
        let m = fs::symlink_metadata(p).unwrap();
        (m.mtime(), m.mtime_nsec())
    }
    fn remove_tree_journal(dir: &Path) -> PathBuf {
        let edit = FileEdit::MkDir {
            path: dir.to_path_buf(),
            created: Cell::new(false),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        let j = log.borrow().path.clone();
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        let mut paths = Vec::new();
        tree_paths(dir, 0, &mut paths).unwrap();
        io_step(paths, || fs::remove_dir_all(dir)).unwrap();
        ACTIVE.with(|a| *a.borrow_mut() = None);
        drop(log);
        j
    }

    #[test]
    fn recovery_restores_nested_directory_timestamps() {
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/child"), b"bytes").unwrap();
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        for d in [dir.clone(), dir.join("sub")] {
            File::open(&d)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past))
                .unwrap();
        }
        let want = (1_000_000_000i64, 0i64);
        assert_eq!(mtime_pair(&dir), want);
        assert_eq!(mtime_pair(&dir.join("sub")), want);

        let j = remove_tree_journal(&dir);
        f.recover(&j, false).unwrap();

        assert_eq!(fs::read(dir.join("sub/child")).unwrap(), b"bytes");
        assert_eq!(mtime_pair(&dir), want, "parent directory mtime");
        assert_eq!(mtime_pair(&dir.join("sub")), want, "nested directory mtime");
    }

    #[test]
    fn recovery_preserves_directory_mode_and_nested_times() {
        let f = Fixture::new();
        let dir = f.p("copy");
        let inner = dir.join("inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("child"), b"bytes").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o750)).unwrap();
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        for d in [dir.clone(), inner.clone()] {
            File::open(&d)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past))
                .unwrap();
        }

        let j = remove_tree_journal(&dir);
        f.recover(&j, false).unwrap();

        assert_eq!(fs::read(inner.join("child")).unwrap(), b"bytes");
        assert_eq!(fs::symlink_metadata(&dir).unwrap().mode() & 0o777, 0o755);
        assert_eq!(fs::symlink_metadata(&inner).unwrap().mode() & 0o777, 0o750);
        assert_eq!(mtime_pair(&dir), (1_000_000_000, 0));
        assert_eq!(mtime_pair(&inner), (1_000_000_000, 0));
    }

    #[test]
    fn recovery_preserves_directory_xattrs() {
        use rustix::fs::{getxattr, setxattr, XattrFlags};
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/child"), b"bytes").unwrap();
        if let Err(e) = setxattr(&dir, "user.drake_test", b"value", XattrFlags::empty()) {
            if e == rustix::io::Errno::OPNOTSUPP || e == rustix::io::Errno::NOTSUP {
                eprintln!("SKIP: filesystem does not support user xattrs");
                return;
            }
            panic!("setxattr: {e}");
        }

        let j = remove_tree_journal(&dir);
        f.recover(&j, false).unwrap();

        let mut buf = vec![0u8; 64];
        let n = getxattr(&dir, "user.drake_test", &mut buf).expect("xattr restored");
        assert_eq!(&buf[..n], b"value");
        assert_eq!(fs::read(dir.join("sub/child")).unwrap(), b"bytes");
    }

    #[test]
    fn recovery_resumes_after_interruption_preserving_directory_metadata() {
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/child"), b"bytes").unwrap();
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        for d in [dir.clone(), dir.join("sub")] {
            File::open(&d)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past))
                .unwrap();
        }
        let j = remove_tree_journal(&dir);

        {
            let _probe = super::super::durability::TestProbe::start(Some((dir.clone(), 13)));
            f.recover(&j, false).unwrap_err();
        }
        assert!(j.exists(), "interrupted recovery retains the journal");
        assert!(
            dir.is_dir(),
            "the reconstructed directory survives the crash"
        );

        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(dir.join("sub/child")).unwrap(), b"bytes");
        assert_eq!(mtime_pair(&dir), (1_000_000_000, 0));
        assert_eq!(mtime_pair(&dir.join("sub")), (1_000_000_000, 0));
        assert!(!j.exists(), "resumed recovery settles the journal");
    }

    #[test]
    fn recovery_rejects_an_unrelated_directory_at_the_target() {
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/child"), b"bytes").unwrap();
        let j = remove_tree_journal(&dir);

        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o711)).unwrap();

        let err = f.recover(&j, false).unwrap_err();
        assert!(
            err.to_string().contains("occupied by an unexpected entry"),
            "unexpected error: {err}"
        );
        assert_eq!(
            fs::symlink_metadata(&dir).unwrap().mode() & 0o777,
            0o711,
            "the unrelated directory must be left untouched"
        );
        assert!(j.exists(), "the journal is retained for manual resolution");
    }

    #[test]
    fn recovery_recognizes_its_directory_after_its_mode_was_finalized() {
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/child"), b"bytes").unwrap();
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        for d in [dir.clone(), dir.join("sub")] {
            File::open(&d)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past))
                .unwrap();
        }
        let j = remove_tree_journal(&dir);

        {
            let _probe =
                super::super::durability::TestProbe::start(Some((dir.join("sub/child"), 13)));
            f.recover(&j, false).unwrap_err();
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();

        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(dir.join("sub/child")).unwrap(), b"bytes");
        assert_eq!(mtime_pair(&dir), (1_000_000_000, 0));
        assert_eq!(mtime_pair(&dir.join("sub")), (1_000_000_000, 0));
        assert!(!j.exists());
    }

    #[test]
    fn recovery_rejects_a_changed_directory_backup() {
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/child"), b"bytes").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
        let j = remove_tree_journal(&dir);

        let slot = j.with_extension("reversal").join("0-0");
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o777)).unwrap();

        let err = f.recover(&j, false).unwrap_err();
        assert!(
            err.to_string().contains("backup changed"),
            "unexpected error: {err}"
        );
        assert!(
            !dir.exists(),
            "invalid metadata must be rejected before reconstruction"
        );
        assert!(j.exists(), "the journal is retained for manual resolution");
    }

    #[test]
    fn no_op_creation_undo_preserves_existing_content() {
        let f = Fixture::new();
        let p = f.p("file");
        fs::write(&p, b"pre-existing").unwrap();
        let edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(false),
        };
        let r = run(Uuid::new_v4(), Direction::Undo, edit, None);
        assert_eq!(r.breakage, Breakage::None);
        assert!(r.retry.is_none());
        assert_eq!(fs::read(p).unwrap(), b"pre-existing");
    }

    #[test]
    fn redo_copy_merge_recovery_preserves_unrelated_children() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("incoming"), b"new").unwrap();
        fs::write(dst.join("unrelated"), b"keep").unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf {
                src,
                dst: dst.clone(),
                provenance: Provenance::Merged {
                    staged: vec![],
                    added: vec![dst.join("incoming")],
                },
            }],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Redo, &mut edit);
        f.recover(&j, false).unwrap();
        assert!(!dst.join("incoming").exists());
        assert_eq!(fs::read(dst.join("unrelated")).unwrap(), b"keep");
    }

    #[test]
    fn undo_move_recovery_restores_starting_locations() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        fs::write(&dst, b"moved").unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![Leaf::created(src.clone(), dst.clone())],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(dst).unwrap(), b"moved");
    }

    #[test]
    fn compensate_restores_without_settling_or_retiring() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        fs::write(&dst, b"moved").unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![Leaf::created(src.clone(), dst.clone())],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        assert_eq!(
            fs::read(&src).unwrap(),
            b"moved",
            "the undo moved the file back"
        );
        let Claim::Claimed(claim) = journal_claim::claim_after_drop(&j) else {
            panic!("claim the journal")
        };
        let file = claim.into_file();
        let mut log = Log {
            file: file.try_clone().unwrap(),
            path: j.clone(),
            staging: j.with_extension("reversal"),
            journal: Journal::read(&j).unwrap(),
            poisoned: false,
        };
        let units: usize = log
            .journal
            .order
            .iter()
            .map(|m| match m {
                Mutation::Step(step) => log.journal.steps[*step].entries.len(),
                Mutation::Atomic(_) => 1,
            })
            .sum();
        assert!(units > 0);
        let counter = Compensation::default();
        compensate(&mut log, Some(&counter)).unwrap();
        use std::sync::atomic::Ordering::Relaxed;
        assert!(counter.known.load(Relaxed));
        assert_eq!(counter.total.load(Relaxed), units as u64);
        assert_eq!(
            counter.done.load(Relaxed),
            units as u64,
            "every unit is reported once"
        );
        assert!(
            current_progress().is_none(),
            "the restore counter is uninstalled"
        );
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"moved");
        assert!(j.exists(), "compensation does not retire");
        assert!(
            !Journal::read(&j).unwrap().settled(),
            "compensation does not settle"
        );
        drop(log);
        drop(file);
        let Claim::Claimed(claim) = journal_claim::claim_after_drop(&j) else {
            panic!("claim the journal")
        };
        recover(&claim, false).unwrap();
        assert!(!j.exists(), "a following recovery settles and retires");
        assert_eq!(fs::read(&dst).unwrap(), b"moved");
    }

    #[test]
    fn unknown_records_and_trailing_data_are_retained() {
        let f = Fixture::new();
        let p = f.p("x");
        let edit = FileEdit::Touch {
            path: p,
            created: Cell::new(false),
        };
        let mut l = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        l.file.write_all(b"{\"record\":\"Unknown\"}\0\0").unwrap();
        l.file.sync_all().unwrap();
        assert!(Journal::read(&l.path).is_err());
        let p = l.path.clone();
        drop(l);
        assert!(p.exists());
    }

    #[test]
    fn active_reversal_is_not_claimed_by_scan() {
        let f = Fixture::new();
        let edit = FileEdit::Touch {
            path: f.p("x"),
            created: Cell::new(false),
        };
        let log = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        assert!(super::super::recovery::scan_incomplete().jobs.is_empty());
        drop(log);
        assert_eq!(super::super::recovery::scan_after_drop().jobs.len(), 1);
    }

    #[test]
    fn unobserved_create_intent_never_claims_an_occupant() {
        let f = Fixture::new();
        let p = f.p("x");
        let edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(false),
        };
        let mut log = Log::begin(Uuid::new_v4(), Direction::Redo, &edit, None).unwrap();
        log.append(Record::Intent {
            step: 0,
            entries: vec![Entry {
                path: raw(&p),
                before: None,
                backup: None,
                slot: None,
                hardlink: None,
            }],
        })
        .unwrap();
        fs::write(&p, b"uncertain owner").unwrap();
        let j = log.path.clone();
        drop(log);
        assert!(f.recover(&j, false).is_err());
        assert_eq!(fs::read(p).unwrap(), b"uncertain owner");
    }

    #[test]
    fn repeated_compensation_resumes_after_one_restoration() {
        let f = Fixture::new();
        let p = f.p("x");
        fs::write(&p, b"initial").unwrap();
        let edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(true),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        io_step(vec![p.clone()], || {
            fs::write(&p, b"first")?;
            Ok(())
        })
        .unwrap();
        io_step(vec![p.clone()], || {
            fs::write(&p, b"second")?;
            Ok(())
        })
        .unwrap();
        ACTIVE.with(|a| *a.borrow_mut() = None);
        restore_entry(&mut log.borrow_mut(), 1, 0).unwrap();
        let j = log.borrow().path.clone();
        drop(log);
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(p).unwrap(), b"initial");
    }

    #[test]
    fn redo_overwrite_recovery_restores_victim_and_staging_absence() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        let staging = f.p("staging");
        fs::write(&src, b"incoming").unwrap();
        fs::write(&dst, b"victim").unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf {
                src,
                dst: dst.clone(),
                provenance: Provenance::Replaced {
                    staged: super::super::staging::StagedRef {
                        slot: "000000".into(),
                        victim: dst.clone(),
                    },
                },
            }],
            staging: staging.clone(),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Redo, &mut edit);
        assert_eq!(fs::read(&dst).unwrap(), b"incoming");
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"victim");
        assert!(!staging.exists());
    }

    #[test]
    fn undo_replaced_move_recovery_restores_original_backup_slot() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        let staging = f.p("staging");
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("000000"), b"victim").unwrap();
        fs::write(&dst, b"incoming").unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![Leaf {
                src: src.clone(),
                dst: dst.clone(),
                provenance: Provenance::Replaced {
                    staged: super::super::staging::StagedRef {
                        slot: "000000".into(),
                        victim: dst.clone(),
                    },
                },
            }],
            staging: staging.clone(),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(dst).unwrap(), b"incoming");
        assert_eq!(fs::read(staging.join("000000")).unwrap(), b"victim");
    }

    #[test]
    fn redo_records_changed_source_tree_for_next_undo() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("later"), b"added since undo").unwrap();
        let edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf {
                src,
                dst: dst.clone(),
                provenance: Provenance::Merged {
                    staged: vec![],
                    added: vec![],
                },
            }],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let r = run(Uuid::new_v4(), Direction::Redo, edit, None);
        assert_eq!(r.breakage, Breakage::None);
        let FileEdit::Job { leaves, .. } = r.edit else {
            panic!("expected job");
        };
        let Provenance::Merged { added, .. } = &leaves[0].provenance else {
            panic!("expected merge");
        };
        assert!(added.contains(&dst.join("later")));
    }

    #[test]
    fn exact_trash_undo_recovery_restores_metadata_and_payload() {
        let f = Fixture::new();
        let src = f.p("original");
        let payload = f.p("payload");
        let info = f.p("entry.trashinfo");
        fs::write(&payload, b"trashed bytes").unwrap();
        fs::write(
            &info,
            b"[Trash Info]\nPath=/original\nDeletionDate=2026-10-10T12:00:00\n",
        )
        .unwrap();
        let m = fs::metadata(&payload).unwrap();
        let mut edit = FileEdit::TrashExact {
            entries: vec![super::super::edit::TrashRef {
                src: src.clone(),
                info: info.clone(),
                payload: payload.clone(),
                dev: m.dev(),
                ino: m.ino(),
            }],
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(payload).unwrap(), b"trashed bytes");
        assert!(fs::read_to_string(info)
            .unwrap()
            .contains("DeletionDate=2026-10-10T12:00:00"));
    }

    #[test]
    fn partial_move_reversal_recovery_restores_incomplete_transfer_state() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        fs::write(&dst, b"sole copy").unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![Leaf {
                src: src.clone(),
                dst: dst.clone(),
                provenance: Provenance::PartialMove {
                    staged: vec![],
                    added: vec![dst.clone()],
                    deleted: vec![src.clone()],
                },
            }],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(dst).unwrap(), b"sole copy");
    }

    #[test]
    fn cleanup_reversal_recovery_restores_removed_residual() {
        let f = Fixture::new();
        let dst = f.p("residual");
        fs::write(&dst, b"partial data").unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf {
                src: f.p("source"),
                dst: dst.clone(),
                provenance: Provenance::Cleanup {
                    staged: vec![],
                    added: vec![dst.clone()],
                },
            }],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(dst).unwrap(), b"partial data");
    }

    #[test]
    fn partial_failure_retry_reuses_journal_and_does_not_repeat_completed_move() {
        let f = Fixture::new();
        let a = f.p("a");
        let b = f.p("b");
        let da = f.p("da");
        let db = f.p("db");
        fs::write(&da, b"A").unwrap();
        fs::write(&db, b"B").unwrap();
        fs::write(&b, b"blocker").unwrap();
        let edit = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![
                Leaf::created(a.clone(), da.clone()),
                Leaf::created(b.clone(), db.clone()),
            ],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let r = run(Uuid::new_v4(), Direction::Undo, edit, None);
        assert_eq!(r.breakage, Breakage::Transient);
        let token = r.retry.unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"A");
        fs::remove_file(&b).unwrap();
        let r = run_retry_after_drop(Direction::Undo, r.edit, token);
        assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
        assert!(r.retry.is_none());
        assert_eq!(fs::read(a).unwrap(), b"A");
        assert_eq!(fs::read(b).unwrap(), b"B");
        assert!(!da.exists());
        assert!(!db.exists());
    }

    #[test]
    fn recover_after_quarantine_rename_resumes_without_orphaning_data() {
        let f = Fixture::new();
        let p = f.p("paste");
        let edit = FileEdit::PastedBytes {
            path: p.clone(),
            created: Cell::new(true),
            data: Arc::new(b"bytes".to_vec()),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Redo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        io_step(vec![p.clone()], || fs::write(&p, b"bytes")).unwrap();
        ACTIVE.with(|a| *a.borrow_mut() = None);
        log.borrow_mut()
            .append(Record::RestoreIntent { step: 0, entry: 0 })
            .unwrap();
        let q = quarantine_path(&log.borrow(), 0, 0, &p).unwrap();
        fs::rename(&p, &q).unwrap();
        let j = log.borrow().path.clone();
        drop(log);
        f.recover(&j, false).unwrap();
        assert!(!p.exists());
        assert!(!q.exists());
        assert!(!j.exists());
    }

    #[test]
    fn torn_compensation_tail_can_be_recovered_again() {
        let f = Fixture::new();
        let p = f.p("file");
        fs::write(&p, b"starting bytes").unwrap();
        let mut edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(true),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        OpenOptions::new()
            .append(true)
            .open(&j)
            .unwrap()
            .write_all(b"{\"record\":\"RestoreIntent\"")
            .unwrap();
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(p).unwrap(), b"starting bytes");
    }

    #[test]
    fn recovery_failure_after_backup_rename_can_be_retried() {
        let f = Fixture::new();
        let p = f.p("file");
        fs::write(&p, b"before").unwrap();
        let mut edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(true),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        let probe = durability::TestProbe::start_after(f.0.clone(), 5, 1);
        assert!(f.recover(&j, false).is_err());
        drop(probe);
        assert!(j.exists());
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(p).unwrap(), b"before");
    }

    #[test]
    fn committed_remnant_is_cleanup_only() {
        let f = Fixture::new();
        let p = f.p("paste");
        let mut edit = FileEdit::PastedBytes {
            path: p.clone(),
            data: Arc::new(b"keep".to_vec()),
            created: Cell::new(true),
        };
        let j = f.abandoned(Direction::Redo, &mut edit);
        let file = OpenOptions::new().append(true).open(&j).unwrap();
        let mut l = Log {
            file,
            path: j.clone(),
            staging: j.with_extension("reversal"),
            journal: Journal::read(&j).unwrap(),
            poisoned: false,
        };
        l.append(Record::Settled {
            disposition: "committed".into(),
        })
        .unwrap();
        drop(l);
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(p).unwrap(), b"keep");
    }

    #[test]
    fn changed_type_and_unknown_hardlink_relationships_refuse_destruction() {
        let f = Fixture::new();
        let p = f.p("created");
        fs::create_dir(&p).unwrap();
        fs::write(p.join("unrelated"), b"keep").unwrap();
        let r = run(
            Uuid::new_v4(),
            Direction::Undo,
            FileEdit::Touch {
                path: p.clone(),
                created: Cell::new(true),
            },
            None,
        );
        assert_ne!(r.breakage, Breakage::None);
        assert_eq!(fs::read(p.join("unrelated")).unwrap(), b"keep");
        let target = f.p("target");
        let linked = f.p("linked");
        fs::write(&target, b"bytes").unwrap();
        fs::hard_link(&target, &linked).unwrap();
        let r = run(
            Uuid::new_v4(),
            Direction::Undo,
            FileEdit::Touch {
                path: linked.clone(),
                created: Cell::new(true),
            },
            None,
        );
        assert_ne!(r.breakage, Breakage::None);
        assert_eq!(
            fs::metadata(target).unwrap().ino(),
            fs::metadata(linked).unwrap().ino()
        );
        let store = f.p("external-store");
        let alias = f.p("staging-alias");
        let dst = f.p("destination");
        fs::create_dir(&store).unwrap();
        fs::write(store.join("000000"), b"external backup").unwrap();
        std::os::unix::fs::symlink(&store, &alias).unwrap();
        fs::write(&dst, b"current destination").unwrap();
        let r = run(
            Uuid::new_v4(),
            Direction::Undo,
            FileEdit::Job {
                kind: JobKind::Copy,
                leaves: vec![Leaf {
                    src: f.p("source"),
                    dst: dst.clone(),
                    provenance: Provenance::Replaced {
                        staged: super::super::staging::StagedRef {
                            slot: "000000".into(),
                            victim: dst.clone(),
                        },
                    },
                }],
                staging: alias,
                shelf: vec![],
            },
            None,
        );
        assert_ne!(r.breakage, Breakage::None);
        assert_eq!(fs::read(dst).unwrap(), b"current destination");
        assert_eq!(fs::read(store.join("000000")).unwrap(), b"external backup");
    }

    #[test]
    fn atomic_rename_without_completion_is_recovered_from_inode_identity() {
        let f = Fixture::new();
        let from = f.p("from");
        let to = f.p("to");
        fs::write(&from, b"sole copy").unwrap();
        let edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "from".into(),
            new: "to".into(),
        };
        let mut log = Log::begin(Uuid::new_v4(), Direction::Redo, &edit, None).unwrap();
        log.append(Record::AtomicIntent {
            index: 0,
            from: raw(&from),
            to: raw(&to),
            before: identity(&from).unwrap().unwrap(),
            nodes: None,
            trash_record: None,
            case_target: None,
        })
        .unwrap();
        fs::rename(&from, &to).unwrap();
        let j = log.path.clone();
        drop(log);
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(from).unwrap(), b"sole copy");
        assert!(!to.exists());
    }

    #[test]
    fn atomic_compensation_without_completion_can_be_recovered_twice() {
        let f = Fixture::new();
        let from = f.p("from");
        let to = f.p("to");
        fs::write(&from, b"sole copy").unwrap();
        let edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "from".into(),
            new: "to".into(),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Redo, &edit, None).unwrap(),
        ));
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        assert!(try_atomic_move(&from, &to).unwrap());
        ACTIVE.with(|a| *a.borrow_mut() = None);
        log.borrow_mut()
            .append(Record::AtomicRestore { index: 0 })
            .unwrap();
        fs::rename(&to, &from).unwrap();
        let j = log.borrow().path.clone();
        drop(log);
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(from).unwrap(), b"sole copy");
    }

    fn fake_trash(f: &Fixture, names: &[&str]) -> (Vec<super::super::edit::TrashRef>, PathBuf) {
        let trash = f.p("Trash");
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::create_dir_all(trash.join("info")).unwrap();
        let home = f.p("home");
        fs::create_dir_all(&home).unwrap();
        let refs = names
            .iter()
            .map(|name| {
                let payload = trash.join("files").join(name);
                if name.starts_with('d') {
                    fs::create_dir_all(&payload).unwrap();
                    fs::write(payload.join("inner"), b"inside").unwrap();
                } else {
                    fs::write(&payload, name.as_bytes()).unwrap();
                }
                let info = trash.join("info").join(format!("{name}.trashinfo"));
                fs::write(
                    &info,
                    format!("[Trash Info]\nPath={}\n", home.join(name).display()),
                )
                .unwrap();
                let m = fs::symlink_metadata(&payload).unwrap();
                super::super::edit::TrashRef {
                    src: home.join(name),
                    info,
                    payload,
                    dev: m.dev(),
                    ino: m.ino(),
                }
            })
            .collect();
        (refs, home)
    }

    #[test]
    fn trash_undo_moves_atomically_and_deletes_records_only_when_kept() {
        let f = Fixture::new();
        let (refs, home) = fake_trash(&f, &["a", "b", "c"]);
        let edit = FileEdit::TrashExact {
            entries: refs.clone(),
        };
        let r = run(Uuid::new_v4(), Direction::Undo, edit, None);
        assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
        for (e, name) in refs.iter().zip(["a", "b", "c"]) {
            assert_eq!(fs::read(home.join(name)).unwrap(), name.as_bytes());
            assert!(!e.payload.exists());
            assert!(!e.info.exists(), "a kept undo deletes its record");
        }
        assert!(fs::read_dir(f.p("data")).map_or(0, Iterator::count) <= 1);
    }

    #[test]
    fn trash_undo_rolled_back_after_abandon_keeps_records() {
        let f = Fixture::new();
        let (refs, home) = fake_trash(&f, &["a", "b", "dfolder"]);
        let mut edit = FileEdit::TrashExact {
            entries: refs.clone(),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        assert!(
            home.join("a").exists() && home.join("dfolder/inner").exists(),
            "the undo ran"
        );
        assert!(
            refs.iter().all(|e| e.info.exists()),
            "records stay until settlement"
        );
        f.recover(&j, false).unwrap();
        for e in &refs {
            assert!(
                e.payload.exists() && e.info.exists(),
                "rolled back: payload and record in the trash"
            );
            assert!(!e.src.exists());
        }
        assert!(!j.exists());
    }

    #[test]
    fn trash_undo_intent_without_rename_or_done_rolls_back_by_observation() {
        let f = Fixture::new();
        let (refs, _home) = fake_trash(&f, &["a", "b"]);
        let edit = FileEdit::TrashExact {
            entries: refs.clone(),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        let j = log.borrow().path.clone();
        let intents = refs
            .iter()
            .enumerate()
            .map(|(n, e)| Record::AtomicIntent {
                index: n,
                from: raw(&e.payload),
                to: raw(&e.src),
                before: identity(&e.payload).unwrap().unwrap(),
                nodes: None,
                trash_record: Some((raw(&e.info), identity(&e.info).unwrap().unwrap())),
                case_target: None,
            })
            .collect();
        log.borrow_mut().append_batch(intents).unwrap();
        fs::rename(&refs[0].payload, &refs[0].src).unwrap();
        drop(log);
        assert!(f.recover(&j, true).is_err());
        f.recover(&j, false).unwrap();
        assert!(refs
            .iter()
            .all(|e| e.payload.exists() && !e.src.exists() && e.info.exists()));
    }

    #[test]
    fn trash_undo_rollback_refuses_a_changed_folder() {
        let f = Fixture::new();
        let (refs, home) = fake_trash(&f, &["dfolder"]);
        let mut edit = FileEdit::TrashExact {
            entries: refs.clone(),
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        fs::write(home.join("dfolder/added"), b"new").unwrap();
        assert!(
            f.recover(&j, false).is_err(),
            "an added node keeps the journal"
        );
        assert!(home.join("dfolder/added").exists() && home.join("dfolder/inner").exists());
        assert!(!refs[0].payload.exists(), "nothing moved back");
        assert!(j.exists(), "journal retained");
    }

    #[test]
    fn trash_record_cleanup_leaves_a_replaced_record() {
        let f = Fixture::new();
        let (refs, _home) = fake_trash(&f, &["a"]);
        let e = &refs[0];
        let edit = FileEdit::TrashExact {
            entries: refs.clone(),
        };
        let mut log = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        let before = identity(&e.payload).unwrap().unwrap();
        log.append_batch(vec![Record::AtomicIntent {
            index: 0,
            from: raw(&e.payload),
            to: raw(&e.src),
            before: before.clone(),
            nodes: None,
            trash_record: Some((raw(&e.info), identity(&e.info).unwrap().unwrap())),
            case_target: None,
        }])
        .unwrap();
        fs::rename(&e.payload, &e.src).unwrap();
        let after = identity(&e.src).unwrap().unwrap();
        log.append_batch(vec![Record::AtomicDone {
            index: 0,
            after: Some(after),
        }])
        .unwrap();
        fs::remove_file(&e.info).unwrap();
        fs::write(&e.info, b"[Trash Info]\nPath=/elsewhere\n").unwrap();
        log.journal.settled = Some("committed".into());
        log.cleanup_trash_records().unwrap();
        assert!(e.info.exists(), "a replaced record is left alone");
    }

    #[test]
    fn takeover_of_a_settled_trash_undo_deletes_its_records() {
        let f = Fixture::new();
        let (refs, home) = fake_trash(&f, &["a", "b"]);
        let id = Uuid::new_v4();
        let edit = FileEdit::TrashExact {
            entries: refs.clone(),
        };
        let (log, info) = execute(id, Direction::Undo, edit, None, None);
        assert_eq!(info.breakage, Breakage::None, "{:?}", info.message);
        drop(log);
        assert!(
            home.join("a").exists() && refs.iter().all(|e| e.info.exists()),
            "records wait for retirement"
        );
        assert!(matches!(take_over_after_drop(id), TakeOver::Resolved(_)));
        assert!(
            refs.iter().all(|e| !e.info.exists()),
            "takeover deletes the records before retiring"
        );
    }

    #[test]
    fn trash_undo_falls_back_for_a_hard_link() {
        let f = Fixture::new();
        let (refs, home) = fake_trash(&f, &["a", "b"]);
        fs::hard_link(&refs[1].payload, f.p("alias")).unwrap();
        let edit = FileEdit::TrashExact {
            entries: refs.clone(),
        };
        let r = run(Uuid::new_v4(), Direction::Undo, edit, None);
        assert!(home.join("a").exists());
        assert_ne!(r.breakage, Breakage::None);
    }

    #[test]
    fn atomic_move_recovery_preserves_hard_links() {
        let f = Fixture::new();
        let src = f.p("src");
        let dst = f.p("dst");
        let link = f.p("link");
        fs::write(&dst, b"linked").unwrap();
        fs::hard_link(&dst, &link).unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![Leaf::created(src.clone(), dst.clone())],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert!(!src.exists());
        assert_eq!(
            fs::metadata(dst).unwrap().ino(),
            fs::metadata(link).unwrap().ino()
        );
    }

    #[test]
    fn atomic_recovery_preserves_a_new_source_occupant() {
        let f = Fixture::new();
        let from = f.p("from");
        let to = f.p("to");
        fs::write(&from, b"original").unwrap();
        let mut edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "from".into(),
            new: "to".into(),
        };
        let j = f.abandoned(Direction::Redo, &mut edit);
        fs::write(&from, b"external").unwrap();
        assert!(f.recover(&j, false).is_err());
        assert_eq!(fs::read(from).unwrap(), b"external");
        assert_eq!(fs::read(to).unwrap(), b"original");
    }

    #[test]
    fn unframed_data_after_settlement_is_not_cleanup_only() {
        let f = Fixture::new();
        let edit = FileEdit::Touch {
            path: f.p("file"),
            created: Cell::new(false),
        };
        let mut log = Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap();
        log.append(Record::Settled {
            disposition: "committed".into(),
        })
        .unwrap();
        log.file.write_all(b"unframed garbage").unwrap();
        log.file.sync_all().unwrap();
        assert!(Journal::read(&log.path).is_err());
        assert!(log.path.exists());
    }

    #[test]
    fn repeated_recovery_with_the_same_claim_is_idempotent() {
        let f = Fixture::new();
        let p = f.p("file");
        fs::write(&p, b"before").unwrap();
        let mut edit = FileEdit::Touch {
            path: p.clone(),
            created: Cell::new(true),
        };
        f.abandoned(Direction::Undo, &mut edit);
        let mut jobs = super::super::recovery::scan_after_drop().jobs;
        assert_eq!(jobs.len(), 1);
        let job = jobs.pop().unwrap();
        assert!(job.describe().contains("undo"));
        job.revert().unwrap();
        job.revert().unwrap();
        assert_eq!(fs::read(p).unwrap(), b"before");
    }

    #[test]
    fn commit_without_mutation_completion_is_retained() {
        let f = Fixture::new();
        let from = f.p("from");
        let to = f.p("to");
        fs::write(&from, b"before").unwrap();
        let edit = FileEdit::Rename {
            dir: f.0.clone(),
            old: "from".into(),
            new: "to".into(),
        };
        let mut log = Log::begin(Uuid::new_v4(), Direction::Redo, &edit, None).unwrap();
        log.append(Record::AtomicIntent {
            index: 0,
            from: raw(&from),
            to: raw(&to),
            before: identity(&from).unwrap().unwrap(),
            nodes: None,
            trash_record: None,
            case_target: None,
        })
        .unwrap();
        fs::rename(&from, &to).unwrap();
        let record = serde_json::to_vec(&Record::Settled {
            disposition: "committed".into(),
        })
        .unwrap();
        log.file.write_all(&record).unwrap();
        log.file.write_all(b"\0\0").unwrap();
        log.file.sync_all().unwrap();
        assert!(Journal::read(&log.path).is_err());
        assert!(log.path.exists());
        assert_eq!(fs::read(to).unwrap(), b"before");
    }

    #[test]
    #[ignore = "opt-in release worker timing, not a main-loop latency gate"]
    fn reversal_worker_timing() {
        for journaled in [false, true] {
            let mut undo = Vec::new();
            let mut redo = Vec::new();
            for _ in 0..7 {
                let f = Fixture::new();
                let src = f.p("src");
                let dst = f.p("dst");
                fs::create_dir(&dst).unwrap();
                for n in 0..64 {
                    fs::write(dst.join(format!("{n:03}.bin")), vec![42; 4096]).unwrap();
                }
                let mut edit = FileEdit::Job {
                    kind: JobKind::Move,
                    leaves: vec![Leaf::created(src, dst)],
                    staging: f.p("staging"),
                    shelf: vec![],
                };
                let start = std::time::Instant::now();
                if journaled {
                    let r = run(Uuid::new_v4(), Direction::Undo, edit, None);
                    assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
                    edit = r.edit;
                } else {
                    edit.undo(&mut ()).unwrap();
                }
                undo.push(start.elapsed().as_secs_f64() * 1000.0);
                let start = std::time::Instant::now();
                if journaled {
                    let r = run(Uuid::new_v4(), Direction::Redo, edit, None);
                    assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
                } else {
                    edit.edit(&mut ()).unwrap();
                }
                redo.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            undo.sort_by(f64::total_cmp);
            redo.sort_by(f64::total_cmp);
            println!("reversal journaled={journaled} 64x4096B warm move directory n=7 undo_median_ms={:.3} redo_median_ms={:.3}", undo[3], redo[3]);
        }
    }

    #[test]
    #[ignore = "requires a disposable XDG_DATA_HOME for GIO Trash"]
    fn reversal_gio_trash_cycles_and_interrupted_copy_undo() {
        let f = Fixture::new();
        let src = f.p("original");
        fs::write(&src, b"trash me").unwrap();
        let r = run(
            Uuid::new_v4(),
            Direction::Redo,
            FileEdit::Trash { src: src.clone() },
            None,
        );
        if r.breakage != Breakage::None
            && r.message.as_ref().is_some_and(|m| m.contains("no trash"))
        {
            assert_eq!(fs::read(&src).unwrap(), b"trash me");
            eprintln!("GIO reports no Trash on this fixture filesystem; verified safe refusal; cycles require a usable Trash filesystem");
            return;
        }
        assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
        assert!(!src.exists());
        assert!(matches!(r.edit, FileEdit::TrashExact { .. }));
        let r = run(Uuid::new_v4(), Direction::Undo, r.edit, None);
        assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
        assert_eq!(fs::read(&src).unwrap(), b"trash me");
        let r = run(Uuid::new_v4(), Direction::Redo, r.edit, None);
        assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
        let r = run(Uuid::new_v4(), Direction::Undo, r.edit, None);
        assert_eq!(r.breakage, Breakage::None, "{:?}", r.message);
        let dst = f.p("copy");
        fs::write(&dst, b"edited copy").unwrap();
        let mut edit = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf::created(src, dst.clone())],
            staging: f.p("staging"),
            shelf: vec![],
        };
        let j = f.abandoned(Direction::Undo, &mut edit);
        f.recover(&j, false).unwrap();
        assert_eq!(fs::read(dst).unwrap(), b"edited copy");
    }
    fn open_recovery_log(j: &Path) -> Log {
        Log {
            file: OpenOptions::new().read(true).append(true).open(j).unwrap(),
            path: j.to_path_buf(),
            staging: j.with_extension("reversal"),
            journal: Journal::read(j).unwrap(),
            poisoned: false,
        }
    }
    #[test]
    fn empty_foreign_directory_after_intent_is_refused() {
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let j = remove_tree_journal(&dir);
        let mut log = open_recovery_log(&j);
        log.append(Record::RestoreIntent { step: 0, entry: 0 })
            .unwrap();
        drop(log);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let result = f.recover(&j, false);
        assert!(
            result.is_err(),
            "accepted unrelated directory; resulting mode={:o}, journal exists={}",
            fs::metadata(&dir).unwrap().mode() & 0o777,
            j.exists()
        );
    }
    #[test]
    fn directory_metadata_barrier_failure_can_retry() {
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let j = remove_tree_journal(&dir);
        {
            let _probe = super::super::durability::TestProbe::start_after(dir.clone(), 5, 2);
            let result = f.recover(&j, false);
            assert!(result.is_err(), "expected postorder barrier failure");
        }
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o755);
        f.recover(&j, false)
            .expect("retry must accept its own postorder metadata update");
    }
    #[test]
    fn directory_xattr_backup_change_is_refused() {
        let f = Fixture::new();
        let dir = f.p("copy");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let j = remove_tree_journal(&dir);
        let log = open_recovery_log(&j);
        let slot = log
            .staging
            .join(log.journal.steps[0].entries[0].slot.as_ref().unwrap());
        drop(log);
        rustix::fs::setxattr(
            &slot,
            "user.review",
            b"modified",
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        let result = f.recover(&j, false);
        assert!(result.is_err(), "accepted changed xattr backup");
        assert!(!dir.exists());
        assert!(j.exists());
    }

    #[test]
    fn restrictive_directory_recovery_restores_acl_and_removes_inherited_acl() {
        use rustix::fs::{getxattr, setxattr, XattrFlags};
        let f = Fixture::new();
        let dir = f.p("copy");
        let inner = dir.join("inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("child"), b"private bytes").unwrap();
        let mut acl = 2u32.to_le_bytes().to_vec();
        let named_uid = fs::metadata(&dir).unwrap().uid();
        for (tag, perm, uid) in [
            (1u16, 7u16, u32::MAX),
            (2, 4, named_uid),
            (4, 5, u32::MAX),
            (16, 5, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            acl.extend_from_slice(&tag.to_le_bytes());
            acl.extend_from_slice(&perm.to_le_bytes());
            acl.extend_from_slice(&uid.to_le_bytes());
        }
        if let Err(e) = setxattr(&dir, "system.posix_acl_access", &acl, XattrFlags::empty()) {
            if e == rustix::io::Errno::OPNOTSUPP {
                eprintln!("SKIP: filesystem lacks POSIX ACL support");
                return;
            }
            panic!("set ACL: {e}");
        }
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o500)).unwrap();
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        for p in [&dir, &inner] {
            File::open(p)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past))
                .unwrap();
        }
        let edit = FileEdit::MkDir {
            path: dir.clone(),
            created: Cell::new(false),
        };
        let log = Rc::new(RefCell::new(
            Log::begin(Uuid::new_v4(), Direction::Undo, &edit, None).unwrap(),
        ));
        let j = log.borrow().path.clone();
        ACTIVE.with(|a| *a.borrow_mut() = Some(log.clone()));
        let mut paths = Vec::new();
        tree_paths(&dir, 0, &mut paths).unwrap();
        io_step(paths, || {
            fs::set_permissions(&inner, fs::Permissions::from_mode(0o700))?;
            fs::remove_dir_all(&dir)
        })
        .unwrap();
        ACTIVE.with(|a| *a.borrow_mut() = None);
        drop(log);
        setxattr(&f.0, "system.posix_acl_default", &acl, XattrFlags::empty()).unwrap();
        f.recover(&j, false).unwrap();
        let mut buf = vec![0u8; 1024];
        let n = getxattr(&dir, "system.posix_acl_access", &mut buf).unwrap();
        assert_eq!(&buf[..n], acl.as_slice());
        assert_eq!(
            getxattr(&dir, "system.posix_acl_default", &mut buf),
            Err(rustix::io::Errno::NODATA)
        );
        assert_eq!(
            getxattr(&inner, "system.posix_acl_access", &mut buf),
            Err(rustix::io::Errno::NODATA)
        );
        assert_eq!(fs::metadata(&inner).unwrap().mode() & 0o777, 0o500);
        for p in [&dir, &inner] {
            assert_eq!(mtime_pair(p), (1_000_000_000, 0));
        }
        assert_eq!(fs::read(inner.join("child")).unwrap(), b"private bytes");
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
