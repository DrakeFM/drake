use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use gio::prelude::*;
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};

use crate::ops::messages::OpVerb;

/// What a job's progress shows, carried along when its helper is handed over.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProgressSnapshot {
    pub bytes: u64,
    pub items: u64,
    pub total_bytes: u64,
    pub total_items: u64,
    pub scan_done: bool,
    pub preparing: bool,
    pub compensation: Option<(u64, Option<u64>)>,
    pub cancelled: bool,
}

#[derive(Debug, Default)]
pub struct Progress {
    cancel: std::sync::Arc<AtomicBool>,
    bytes: AtomicU64,
    items: AtomicUsize,
    total_bytes: AtomicU64,
    total_items: AtomicUsize,
    scan_done: AtomicBool,
    preparing: AtomicBool,
    compensating: AtomicBool,
    comp_done: AtomicU64,
    comp_total: AtomicU64,
    comp_known: AtomicBool,
    next_slot: AtomicU64,
    stop_diagnostic: std::sync::RwLock<Option<String>>,
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }
    pub(crate) fn sharing_cancel(other: &Progress) -> Self {
        Self {
            cancel: other.cancel.clone(),
            ..Self::default()
        }
    }
    pub(crate) fn set_stop_diagnostic(&self, message: String) {
        if let Ok(mut status) = self.stop_diagnostic.write() {
            *status = Some(message);
        } else {
            tracing::error!("transfer status lock poisoned; mutation ownership retained");
        }
    }
    pub fn stop_diagnostic(&self) -> Option<String> {
        match self.stop_diagnostic.read() {
            Ok(status) => status.clone(),
            Err(_) => Some("Worker status unavailable; exit still must be confirmed".into()),
        }
    }
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    pub fn items(&self) -> usize {
        self.items.load(Ordering::Relaxed)
    }
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes.load(Ordering::Relaxed)
    }
    pub fn total_items(&self) -> usize {
        self.total_items.load(Ordering::Relaxed)
    }
    pub fn set_bytes(&self, bytes: u64) {
        self.bytes.store(bytes, Ordering::Relaxed);
    }
    pub fn set_items(&self, items: usize) {
        self.items.store(items, Ordering::Relaxed);
    }
    pub fn set_total_bytes(&self, bytes: u64) {
        self.total_bytes.store(bytes, Ordering::Relaxed);
    }
    pub fn set_total_items(&self, items: usize) {
        self.total_items.store(items, Ordering::Relaxed);
    }
    pub fn set_scan_done(&self, done: bool) {
        self.scan_done.store(done, Ordering::Relaxed);
    }
    pub fn scan_done(&self) -> bool {
        self.scan_done.load(Ordering::Relaxed)
    }
    pub fn preparing(&self) -> bool {
        self.preparing.load(Ordering::Relaxed)
    }
    pub(crate) fn set_preparing(&self, preparing: bool) {
        self.preparing.store(preparing, Ordering::Relaxed);
    }
    pub(crate) fn set_compensating(&self) {
        self.compensating.store(true, Ordering::Relaxed);
    }
    pub(crate) fn set_compensation(&self, done: u64, total: Option<u64>) {
        if let Some(t) = total {
            self.comp_total.store(t, Ordering::Relaxed);
            self.comp_known.store(true, Ordering::Release);
        }
        self.comp_done.store(done, Ordering::Relaxed);
    }
    pub fn compensation(&self) -> Option<(u64, Option<u64>)> {
        if !self.compensating.load(Ordering::Relaxed) {
            return None;
        }
        let total = self
            .comp_known
            .load(Ordering::Acquire)
            .then(|| self.comp_total.load(Ordering::Relaxed));
        Some((self.comp_done.load(Ordering::Relaxed), total))
    }
    fn note_leaf(&self, bytes: u64) {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.items.fetch_add(1, Ordering::Relaxed);
    }
    fn note_bytes(&self, bytes: u64) {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }
    fn note_item(&self) {
        self.items.fetch_add(1, Ordering::Relaxed);
    }
    pub fn snapshot(&self) -> ProgressSnapshot {
        ProgressSnapshot {
            bytes: self.bytes(),
            items: self.items() as u64,
            total_bytes: self.total_bytes(),
            total_items: self.total_items() as u64,
            scan_done: self.scan_done(),
            preparing: self.preparing(),
            compensation: self.compensation(),
            cancelled: self.is_cancelled(),
        }
    }
    pub fn restore(&self, s: &ProgressSnapshot) {
        let items = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
        self.set_bytes(s.bytes);
        self.set_items(items(s.items));
        self.set_total_bytes(s.total_bytes);
        self.set_total_items(items(s.total_items));
        self.set_scan_done(s.scan_done);
        self.set_preparing(s.preparing);
        if let Some((done, total)) = s.compensation {
            self.set_compensating();
            self.set_compensation(done, total);
        }
        if s.cancelled {
            self.request_cancel();
        }
    }
    pub(crate) fn take_slot(&self) -> String {
        let n = self.next_slot.fetch_add(1, Ordering::Relaxed);
        crate::ops::staging::slot_name(n)
    }
}

pub fn find_conflicts(sources: &[PathBuf], dest_dir: &Path) -> Vec<PathBuf> {
    sources
        .iter()
        .filter(|src| {
            src.file_name()
                .is_some_and(|name| std::fs::symlink_metadata(dest_dir.join(name)).is_ok())
        })
        .cloned()
        .collect()
}

pub async fn find_conflicts_via_helper(
    sources: &[PathBuf],
    dest_dir: &Path,
) -> Vec<(PathBuf, ConflictKind)> {
    let pairs: Vec<(PathBuf, PathBuf)> = sources
        .iter()
        .filter_map(|src| {
            src.file_name()
                .map(|name| (src.clone(), dest_dir.join(name)))
        })
        .collect();
    let paths: Vec<PathBuf> = pairs
        .iter()
        .flat_map(|(src, dst)| [src.clone(), dst.clone()])
        .collect();
    let is_dir: std::collections::HashMap<PathBuf, bool> =
        crate::headless::stat_helper::stat_paths_detailed(&paths)
            .await
            .into_iter()
            .map(|s| (s.path, s.is_dir))
            .collect();
    pairs
        .into_iter()
        .filter_map(|(src, dst)| {
            let dst_dir = *is_dir.get(&dst)?;
            let kind = match (is_dir.get(&src).copied().unwrap_or(false), dst_dir) {
                (true, true) => ConflictKind::DirOnDir,
                (false, false) => ConflictKind::FileOnFile,
                _ => ConflictKind::Mixed,
            };
            Some((src, kind))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    FileOnFile,
    DirOnDir,
    Mixed,
}

pub fn scan(sources: &[PathBuf], progress: &Progress) {
    for src in sources {
        if progress.is_cancelled() {
            break;
        }
        scan_one(src, progress);
    }
    progress.scan_done.store(true, Ordering::Relaxed);
}

fn scan_one(path: &Path, progress: &Progress) {
    if progress.is_cancelled() {
        return;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
        let Ok(rd) = std::fs::read_dir(path) else {
            return;
        };
        for entry in rd.flatten() {
            scan_one(&entry.path(), progress);
        }
    } else {
        progress
            .total_bytes
            .fetch_add(meta.len(), Ordering::Relaxed);
        progress.total_items.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("scan-entry-counted", path);
    }
}

pub(crate) enum OpErr {
    Cancelled,
    Failed(String),
}

impl From<String> for OpErr {
    fn from(s: String) -> Self {
        OpErr::Failed(s)
    }
}

impl From<OpErr> for (OpErr, Vec<crate::ops::edit::Leaf>) {
    fn from(e: OpErr) -> Self {
        (e, Vec::new())
    }
}

struct MoveErr {
    err: OpErr,
    renamed: bool,
    dst_is_sole_copy: bool,
    deleted: Vec<PathBuf>,
}

impl From<OpErr> for MoveErr {
    fn from(err: OpErr) -> Self {
        MoveErr {
            err,
            renamed: false,
            dst_is_sole_copy: false,
            deleted: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub enum LeafResult {
    Done {
        dst: PathBuf,
        provenance: crate::ops::edit::Provenance,
    },
    Cancelled {
        residual: Vec<crate::ops::edit::Leaf>,
    },
    Failed {
        message: String,
        residual: Vec<crate::ops::edit::Leaf>,
    },
}

impl LeafResult {
    fn done_created(dst: PathBuf) -> Self {
        LeafResult::Done {
            dst,
            provenance: crate::ops::edit::Provenance::Created,
        }
    }
}

struct ProvWalk<'a> {
    staging: Option<&'a StagingCtx<'a>>,
    created: Vec<PathBuf>,
    overwritten: Vec<crate::ops::staging::StagedRef>,
    top_level_merged: bool,
}

struct StagingCtx<'a> {
    dir: &'a Path,
    progress: &'a Progress,
    journal: Option<&'a std::cell::RefCell<crate::ops::recovery::RecoveryLog>>,
}

impl<'a> StagingCtx<'a> {
    fn new(dir: &'a Path, progress: &'a Progress) -> Self {
        Self {
            dir,
            progress,
            journal: None,
        }
    }
    fn journaled(
        dir: &'a Path,
        progress: &'a Progress,
        journal: &'a std::cell::RefCell<crate::ops::recovery::RecoveryLog>,
    ) -> Self {
        Self {
            dir,
            progress,
            journal: Some(journal),
        }
    }
    fn take_slot(&self) -> Result<String, OpErr> {
        for _ in 0..1_000_000 {
            let slot = self.progress.take_slot();
            if !super::reversal::active() {
                return Ok(slot);
            }
            match std::fs::symlink_metadata(self.dir.join(&slot)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(slot),
                Ok(_) => (),
                Err(e) => return Err(OpErr::Failed(e.to_string())),
            }
        }
        Err(OpErr::Failed("staging slot limit exceeded".into()))
    }
}

impl<'a> ProvWalk<'a> {
    fn new(staging: Option<&'a StagingCtx<'a>>) -> Self {
        Self {
            staging,
            created: Vec::new(),
            overwritten: Vec::new(),
            top_level_merged: false,
        }
    }

    fn stage(&mut self, dst: &Path) -> Result<(), OpErr> {
        let Some(ctx) = self.staging else {
            return Ok(());
        };
        let staged = crate::ops::staging::StagedRef {
            slot: ctx.take_slot()?,
            victim: dst.to_path_buf(),
        };
        if let Some(journal) = ctx.journal {
            journal
                .borrow_mut()
                .record_stage_intent(&staged)
                .map_err(|e| {
                    OpErr::Failed(format!("journal backup intent for {}: {e}", dst.display()))
                })?;
        }
        match crate::ops::staging::stage_victim(ctx.dir, dst, staged.slot) {
            Ok(staged) => {
                self.overwritten.push(staged);
                Ok(())
            }
            Err(error) => {
                if let Some(staged) = error.retained {
                    self.overwritten.push(staged);
                }
                Err(OpErr::Failed(error.message))
            }
        }
    }

    fn intend_create(&self, dst: &Path) -> Result<(), OpErr> {
        if let Some(journal) = self.staging.and_then(|ctx| ctx.journal) {
            journal
                .borrow_mut()
                .record_create_intent(dst)
                .map_err(|e| {
                    OpErr::Failed(format!("journal create intent for {}: {e}", dst.display()))
                })?;
        }
        Ok(())
    }

    fn existing_directory(&self, dst: &Path) -> Result<(), OpErr> {
        if let Some(journal) = self.staging.and_then(|ctx| ctx.journal) {
            journal
                .borrow_mut()
                .record_existing_directory(dst)
                .map_err(|e| {
                    OpErr::Failed(format!("journal existing directory {}: {e}", dst.display()))
                })?;
        }
        Ok(())
    }

    fn intend_source_delete(&self, src: &Path, dst: &Path) -> Result<(), OpErr> {
        if let Some(journal) = self.staging.and_then(|ctx| ctx.journal) {
            let plan = crate::ops::edit::Leaf {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
                provenance: crate::ops::edit::Provenance::PartialMove {
                    staged: self.overwritten.clone(),
                    added: self.created.clone(),
                    deleted: Vec::new(),
                },
            };
            journal
                .borrow_mut()
                .record_delete_plan(&plan)
                .map_err(|e| {
                    OpErr::Failed(format!(
                        "journal source deletion for {}: {e}",
                        src.display()
                    ))
                })?;
        }
        Ok(())
    }

    fn into_provenance(mut self, dst: &Path) -> crate::ops::edit::Provenance {
        use crate::ops::edit::Provenance;
        self.created
            .retain(|p| !self.overwritten.iter().any(|s| s.victim == *p));
        if let Some(staged) = self.overwritten.iter().find(|s| s.victim == dst) {
            Provenance::Replaced {
                staged: staged.clone(),
            }
        } else if self.top_level_merged {
            Provenance::Merged {
                staged: self.overwritten,
                added: self.created,
            }
        } else if self.overwritten.is_empty() {
            Provenance::Created
        } else if self.created.is_empty() && self.overwritten.len() == 1 {
            Provenance::Replaced {
                staged: self.overwritten.into_iter().next().unwrap(),
            }
        } else {
            Provenance::Merged {
                staged: self.overwritten,
                added: self.created,
            }
        }
    }
}

fn check_cancel(progress: Option<&Progress>) -> Result<(), OpErr> {
    match progress {
        Some(p) if p.is_cancelled() => {
            super::reversal::note_cancel();
            Err(OpErr::Cancelled)
        }
        _ => Ok(()),
    }
}

// Four independent user options, each mapping to one transfer flag.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy)]
pub struct TransferOpts {
    pub follow_symlinks: bool,
    pub preserve_attrs: bool,
    pub allow_overwrite: bool,
    pub rename_on_conflict: bool,
}

impl Default for TransferOpts {
    fn default() -> Self {
        Self {
            follow_symlinks: false,
            preserve_attrs: true,
            allow_overwrite: false,
            rename_on_conflict: false,
        }
    }
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub committed: Vec<PathBuf>,
    pub error: Option<String>,
    pub no_trash: bool,
}

impl Outcome {
    fn fail(error: impl Into<String>) -> Self {
        Self {
            committed: Vec::new(),
            error: Some(error.into()),
            no_trash: false,
        }
    }
    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

pub fn copy(sources: &[PathBuf], dest_dir: &Path, opts: TransferOpts) -> Outcome {
    let mut out = Outcome::default();
    for src in sources {
        match copy_one_src(src, dest_dir, opts, None, None) {
            Ok((dst, _prov)) => out.committed.push(dst),
            Err((e, _residual)) => {
                out.error = Some(op_err_to_string(e));
                return out;
            }
        }
    }
    out
}

fn copy_one_src(
    src: &Path,
    dest_dir: &Path,
    opts: TransferOpts,
    staging: Option<&StagingCtx>,
    progress: Option<&Progress>,
) -> Result<(PathBuf, crate::ops::edit::Provenance), (OpErr, Vec<crate::ops::edit::Leaf>)> {
    check_cancel(progress)?;
    let Some(name) = src.file_name() else {
        return Err((
            OpErr::Failed(crate::ops::messages::msg_op_no_file_name(src)),
            Vec::new(),
        ));
    };
    let mut dst = dest_dir.join(name);
    if opts.rename_on_conflict || (opts.allow_overwrite && is_same_entry(src, &dst)) {
        dst = unique_dest(&dst);
    }
    let mut prov = ProvWalk::new(staging);
    if let Err(e) = copy_tree_prov(src, &dst, opts, &mut prov, progress) {
        return Err(cleanup_failed_source(e, prov, src, &dst));
    }
    let provenance = prov.into_provenance(&dst);
    Ok((dst, provenance))
}

pub fn copy_source(
    src: &Path,
    dest_dir: &Path,
    opts: TransferOpts,
    staging: &Path,
    progress: &Progress,
) -> LeafResult {
    let ctx = StagingCtx::new(staging, progress);
    leaf_result(copy_one_src(
        src,
        dest_dir,
        opts,
        Some(&ctx),
        Some(progress),
    ))
}

pub(crate) fn copy_source_journaled(
    src: &Path,
    dest_dir: &Path,
    opts: TransferOpts,
    staging: &Path,
    progress: &Progress,
    journal: &std::cell::RefCell<crate::ops::recovery::RecoveryLog>,
) -> LeafResult {
    let ctx = StagingCtx::journaled(staging, progress, journal);
    leaf_result(copy_one_src(
        src,
        dest_dir,
        opts,
        Some(&ctx),
        Some(progress),
    ))
}

fn cleanup_provenance(prov: &ProvWalk) -> Result<(), String> {
    cleanup_recorded(
        &prov.overwritten,
        &prov.created,
        prov.staging.map_or_else(|| Path::new(""), |s| s.dir),
    )
}

pub(crate) fn cleanup_recorded(
    staged: &[crate::ops::staging::StagedRef],
    added: &[PathBuf],
    staging: &Path,
) -> Result<(), String> {
    let mut errors = Vec::new();
    for path in added.iter().rev() {
        let mut restored = false;
        for s in staged {
            if (s.victim.starts_with(path) || path.starts_with(&s.victim))
                && !crate::ops::staging::staged_blob_present_checked(staging, s)?
            {
                restored = true;
                break;
            }
        }
        if restored {
            continue;
        }
        if let Err(e) = remove_owned_entry(path) {
            errors.push(e);
        }
    }
    for s in staged {
        if let Err(e) = crate::ops::staging::restore_victim(staging, s, &s.victim) {
            errors.push(e);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

pub(crate) fn remove_owned_entry(path: &Path) -> Result<(), String> {
    super::reversal::string_step(vec![path.into()], || remove_owned_entry_unjournaled(path))
}

fn remove_owned_entry_unjournaled(path: &Path) -> Result<(), String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return crate::ops::durability::sync_existing_parent(path).map_err(|e| e.to_string())
        }
        Err(e) => return Err(format!("inspect {}: {e}", path.display())),
    };
    let result = if meta.is_dir() {
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    };
    result.map_err(|e| format!("remove {}: {e}", path.display()))?;
    crate::ops::durability::sync_parent(path).map_err(|e| e.to_string())
}

fn cleanup_failed_source(
    original: OpErr,
    prov: ProvWalk,
    src: &Path,
    dst: &Path,
) -> (OpErr, Vec<crate::ops::edit::Leaf>) {
    match cleanup_provenance(&prov) {
        Ok(()) => (original, Vec::new()),
        Err(cleanup) => (
            OpErr::Failed(format!("{original}; rollback incomplete: {cleanup}")),
            vec![crate::ops::edit::Leaf {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
                provenance: crate::ops::edit::Provenance::Cleanup {
                    staged: prov.overwritten,
                    added: prov.created,
                },
            }],
        ),
    }
}

pub fn r#move(sources: &[PathBuf], dest_dir: &Path, opts: TransferOpts) -> Outcome {
    let mut out = Outcome::default();
    for src in sources {
        match move_one_src(src, dest_dir, opts, None, None) {
            Ok((dst, _prov)) => out.committed.push(dst),
            Err((e, _residual)) => {
                out.error = Some(op_err_to_string(e));
                return out;
            }
        }
    }
    out
}

fn move_one_src(
    src: &Path,
    dest_dir: &Path,
    opts: TransferOpts,
    staging: Option<&StagingCtx>,
    progress: Option<&Progress>,
) -> Result<(PathBuf, crate::ops::edit::Provenance), (OpErr, Vec<crate::ops::edit::Leaf>)> {
    check_cancel(progress)?;
    let Some(name) = src.file_name() else {
        return Err((
            OpErr::Failed(crate::ops::messages::msg_op_no_file_name(src)),
            Vec::new(),
        ));
    };
    let mut dst = dest_dir.join(name);
    if opts.allow_overwrite && is_same_entry(src, &dst) {
        return Err((
            OpErr::Failed(crate::ops::messages::msg_op_already_there(src)),
            Vec::new(),
        ));
    }
    if opts.rename_on_conflict {
        dst = unique_dest(&dst);
    }
    let mut prov = ProvWalk::new(staging);
    if let Err(MoveErr {
        err,
        renamed,
        dst_is_sole_copy,
        deleted,
    }) = move_tree(src, &dst, opts, &mut prov, progress)
    {
        if renamed {
            let provenance = prov.into_provenance(&dst);
            return Err((
                OpErr::Failed(format!("{err}; moved destination retained for recovery")),
                vec![crate::ops::edit::Leaf {
                    src: src.to_path_buf(),
                    dst,
                    provenance,
                }],
            ));
        }
        if dst_is_sole_copy {
            let provenance = crate::ops::edit::Provenance::PartialMove {
                staged: prov.overwritten,
                added: prov.created,
                deleted,
            };
            return Err((
                OpErr::Failed(format!(
                    "{err}; source deletion incomplete; destination retained for recovery"
                )),
                vec![crate::ops::edit::Leaf {
                    src: src.to_path_buf(),
                    dst,
                    provenance,
                }],
            ));
        }
        return Err(cleanup_failed_source(err, prov, src, &dst));
    }
    let provenance = prov.into_provenance(&dst);
    Ok((dst, provenance))
}

pub fn move_source(
    src: &Path,
    dest_dir: &Path,
    opts: TransferOpts,
    staging: &Path,
    progress: &Progress,
) -> LeafResult {
    let ctx = StagingCtx::new(staging, progress);
    leaf_result(move_one_src(
        src,
        dest_dir,
        opts,
        Some(&ctx),
        Some(progress),
    ))
}

pub(crate) fn move_source_journaled(
    src: &Path,
    dest_dir: &Path,
    opts: TransferOpts,
    staging: &Path,
    progress: &Progress,
    journal: &std::cell::RefCell<crate::ops::recovery::RecoveryLog>,
) -> LeafResult {
    let ctx = StagingCtx::journaled(staging, progress, journal);
    leaf_result(move_one_src(
        src,
        dest_dir,
        opts,
        Some(&ctx),
        Some(progress),
    ))
}

pub fn rename(src: &Path, new_name: impl AsRef<OsStr>) -> Outcome {
    rename_tagged(src, new_name, uuid::Uuid::new_v4())
}

/// `rename`, with `id` naming the journal of a case-only rename.
pub(crate) fn rename_tagged(src: &Path, new_name: impl AsRef<OsStr>, id: uuid::Uuid) -> Outcome {
    use super::reversal::Alias;
    let new_name = new_name.as_ref();
    let mut out = Outcome::default();
    let Some(dir) = src.parent() else {
        return Outcome::fail(crate::ops::messages::msg_op_no_parent_dir(src));
    };
    if !is_plain_name(new_name) {
        return Outcome::fail(crate::ops::messages::msg_op_invalid_new_name(new_name));
    }
    let dst = dir.join(new_name);
    // A rename between two names of one entry succeeds and changes nothing.
    match super::reversal::alias(src, &dst) {
        Ok(Alias::No) => {}
        Ok(Alias::Unnamed) => return rename_case_only(src, &dst, id),
        Ok(Alias::Named) => {
            return Outcome::fail(format!(
                "{} already has this name; nothing changed",
                dst.display()
            ))
        }
        Err(e) => {
            return Outcome::fail(crate::ops::messages::msg_op_two_path_failed(
                OpVerb::Rename,
                src,
                &dst,
                e,
            ))
        }
    }
    let src_g = gio::File::for_path(src);
    let dst_g = gio::File::for_path(&dst);
    let flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS;
    match src_g.move_(&dst_g, flags, gio::Cancellable::NONE, None) {
        Ok(()) => {
            out.committed.push(dst);
            out
        }
        Err(e) => Outcome::fail(crate::ops::messages::msg_op_two_path_failed(
            OpVerb::Rename,
            src,
            &dst,
            e,
        )),
    }
}

/// Gives the entry `src` names the exact name `dst`, which its directory
/// already resolves to that entry: a case-only rename on a case-insensitive
/// filesystem. It runs as a journaled redo of the rename, whose two hops go
/// through a hidden name (`reversal::move_step`). The journal `id` is what
/// makes a helper killed between the hops recoverable: the recovery scan
/// offers it like any interrupted reversal, Keep taking the second hop and
/// Revert restoring `src`. A hop that fails is reverted at once.
fn rename_case_only(src: &Path, dst: &Path, id: uuid::Uuid) -> Outcome {
    use super::reversal;
    let (Some(dir), Some(old), Some(new)) = (src.parent(), src.file_name(), dst.file_name()) else {
        return Outcome::fail(crate::ops::messages::msg_op_no_parent_dir(src));
    };
    if reversal::active() {
        // Inside a running reversal the hops join its journal.
        return match reversal::move_step(src, dst) {
            Ok(()) => Outcome {
                committed: vec![dst.to_path_buf()],
                ..Outcome::default()
            },
            Err(e) => Outcome::fail(crate::ops::messages::msg_op_two_path_failed(
                OpVerb::Rename,
                src,
                dst,
                e,
            )),
        };
    }
    let edit = super::edit::FileEdit::Rename {
        dir: dir.to_path_buf(),
        old: old.to_os_string(),
        new: new.to_os_string(),
    };
    let info = reversal::run(id, super::undo::Direction::Redo, edit, None);
    if info.breakage == super::undo::Breakage::None && info.retry.is_none() && !info.cancelled {
        return Outcome {
            committed: vec![dst.to_path_buf()],
            ..Outcome::default()
        };
    }
    let message = info
        .message
        .unwrap_or_else(|| format!("the case-only rename of {} stopped", src.display()));
    match info.retry {
        None => Outcome::fail(message),
        Some(journal) => match reversal::revert_retained(journal) {
            Ok(()) => Outcome::fail(format!("{message}; reverted, nothing changed")),
            Err(e) => Outcome::fail(format!(
                "{message}; revert failed ({e}); Drake offers the recovery at its next start"
            )),
        },
    }
}

pub fn trash(paths: &[PathBuf]) -> Outcome {
    if super::reversal::active() {
        return super::reversal::trash(paths);
    }
    trash_unjournaled(paths)
}

pub(crate) fn trash_unjournaled(paths: &[PathBuf]) -> Outcome {
    let mut out = Outcome::default();
    let mut every_failure_no_trash = true;
    for p in paths {
        let gfile = gio::File::for_path(p);
        match gfile.trash(gio::Cancellable::NONE) {
            Ok(()) => out.committed.push(p.clone()),
            Err(e) => {
                every_failure_no_trash &= e.matches(gio::IOErrorEnum::NotSupported);
                if out.error.is_none() {
                    out.error = Some(crate::ops::messages::msg_op_path_failed(
                        OpVerb::Trash,
                        p,
                        e,
                    ));
                }
            }
        }
    }
    out.no_trash = out.error.is_some() && every_failure_no_trash;
    out
}

pub fn delete_path(path: &Path, progress: &Progress) -> LeafResult {
    match delete_tree(path, Some(progress)) {
        Ok(()) => LeafResult::done_created(path.to_path_buf()),
        Err(e) => leaf_result_err(e, Vec::new()),
    }
}

pub fn touch(path: &Path) -> Outcome {
    let gfile = gio::File::for_path(path);
    match gfile.create(gio::FileCreateFlags::NONE, gio::Cancellable::NONE) {
        Ok(stream) => {
            let _ = stream.close(gio::Cancellable::NONE);
            Outcome {
                committed: vec![path.to_path_buf()],
                ..Outcome::default()
            }
        }
        Err(e) => Outcome::fail(crate::ops::messages::msg_op_path_failed(
            OpVerb::Create,
            path,
            e,
        )),
    }
}

pub fn write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, Mode::from_bits_truncate(0o644)).map_err(|e| {
        std::io::Error::new(
            std::io::Error::from(e).kind(),
            crate::ops::messages::msg_op_path_failed(OpVerb::Create, path, e),
        )
    })?;
    let mut file = std::fs::File::from(fd);
    // The data passes `fsync` before any caller can publish the name.
    let written = file
        .write_all(bytes)
        .and_then(|()| crate::ops::durability::sync_file(&file, path));
    if let Err(error) = written {
        drop(file);
        return match std::fs::remove_file(path) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(std::io::Error::other(format!(
                "{error}; partial file retained at {}: {cleanup}",
                path.display()
            ))),
        };
    }
    Ok(())
}

pub fn write_bytes_via_part(path: &Path, bytes: &[u8], job: &str) -> std::io::Result<()> {
    let part = part_path(path, job);
    write_bytes(&part, bytes)?;
    if let Err(error) = commit_part(&part, path) {
        let error = std::io::Error::new(
            error.kind(),
            crate::ops::messages::msg_op_path_failed(OpVerb::Create, path, error),
        );
        return match std::fs::remove_file(&part) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(std::io::Error::other(format!(
                "{error}; part file retained at {}: {cleanup}",
                part.display()
            ))),
        };
    }
    // The file exists under its name now, so undo history must learn of it: a
    // failed directory barrier is a warning, not a failed paste.
    if let Err(e) = crate::ops::durability::sync_parent(path) {
        tracing::warn!(path = %path.display(), "pasted file published without a directory barrier: {e}");
    }
    Ok(())
}

pub fn write_bytes_unique(
    dir: &Path,
    stem: impl AsRef<OsStr>,
    bytes: &[u8],
    job: &str,
) -> std::io::Result<PathBuf> {
    let stem = stem.as_ref();
    for _ in 0..32 {
        let path = unique_by(dir, stem, |p| std::fs::symlink_metadata(p).is_ok());
        match write_bytes_via_part(&path, bytes, job) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "name changed too often",
    ))
}

pub fn create_unique(
    dir: &Path,
    stem: impl AsRef<OsStr>,
    kind: &drake_core::command::UniqueCreateKind,
) -> Outcome {
    use drake_core::command::UniqueCreateKind;
    let stem = stem.as_ref();
    if !is_plain_name(stem) {
        return Outcome::fail("invalid new item name");
    }
    for _ in 0..32 {
        let path = unique_by(dir, stem, |p| std::fs::symlink_metadata(p).is_ok());
        let result = match kind {
            UniqueCreateKind::Folder => std::fs::create_dir(&path),
            UniqueCreateKind::File => std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map(|_| ()),
            UniqueCreateKind::Symlink { target } => std::os::unix::fs::symlink(target, &path),
            UniqueCreateKind::Hardlink { target } => std::fs::hard_link(target, &path),
            UniqueCreateKind::Bytes { .. } => {
                return Outcome::fail("byte paste must use the job worker")
            }
        };
        match result {
            Ok(()) => {
                return Outcome {
                    committed: vec![path],
                    ..Outcome::default()
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                let verb = match kind {
                    UniqueCreateKind::Folder => OpVerb::Mkdir,
                    UniqueCreateKind::Symlink { .. } => OpVerb::Symlink,
                    UniqueCreateKind::Hardlink { .. } => OpVerb::Hardlink,
                    _ => OpVerb::Create,
                };
                return Outcome::fail(match kind {
                    UniqueCreateKind::Hardlink { target } => {
                        crate::ops::messages::msg_op_two_path_failed(
                            verb,
                            &path,
                            target,
                            hardlink_cause(target, e),
                        )
                    }
                    UniqueCreateKind::Symlink { target } => {
                        crate::ops::messages::msg_op_two_path_failed(verb, &path, target, e)
                    }
                    _ => crate::ops::messages::msg_op_path_failed(verb, &path, e),
                });
            }
        }
    }
    Outcome::fail("name changed too often")
}

pub fn symlink(target: &Path, link_path: &Path) -> Outcome {
    match std::os::unix::fs::symlink(target, link_path) {
        Ok(()) => Outcome {
            committed: vec![link_path.to_path_buf()],
            ..Outcome::default()
        },
        Err(e) => Outcome::fail(crate::ops::messages::msg_op_two_path_failed(
            OpVerb::Symlink,
            link_path,
            target,
            e,
        )),
    }
}

pub fn hardlink(target: &Path, link_path: &Path) -> Outcome {
    match std::fs::hard_link(target, link_path) {
        Ok(()) => Outcome {
            committed: vec![link_path.to_path_buf()],
            ..Outcome::default()
        },
        Err(e) => Outcome::fail(crate::ops::messages::msg_op_two_path_failed(
            OpVerb::Hardlink,
            link_path,
            target,
            hardlink_cause(target, e),
        )),
    }
}

fn hardlink_cause(target: &Path, e: std::io::Error) -> crate::ops::messages::OpCause {
    if e.kind() == std::io::ErrorKind::PermissionDenied
        && std::fs::symlink_metadata(target).is_ok_and(|m| m.is_dir())
    {
        crate::ops::messages::OpCause::Reason("folders can't be hard-linked")
    } else if e.kind() == std::io::ErrorKind::NotFound && std::fs::symlink_metadata(target).is_err()
    {
        crate::ops::messages::OpCause::Reason("the target doesn't exist")
    } else {
        e.into()
    }
}

pub fn mkdir(path: &Path) -> Outcome {
    let gfile = gio::File::for_path(path);
    match gfile.make_directory(gio::Cancellable::NONE) {
        Ok(()) => Outcome {
            committed: vec![path.to_path_buf()],
            ..Outcome::default()
        },
        Err(e) => Outcome::fail(crate::ops::messages::msg_op_path_failed(
            OpVerb::Mkdir,
            path,
            e,
        )),
    }
}

pub fn rmdir(path: &Path) -> Outcome {
    match std::fs::remove_dir(path) {
        Ok(()) => Outcome {
            committed: vec![path.to_path_buf()],
            ..Outcome::default()
        },
        Err(e) => Outcome::fail(crate::ops::messages::msg_op_path_failed(
            OpVerb::Rmdir,
            path,
            e,
        )),
    }
}

pub fn delete(paths: &[PathBuf]) -> Outcome {
    let mut out = Outcome::default();
    for p in paths {
        if let Err(e) = delete_tree(p, None) {
            out.error = Some(op_err_to_string(e));
            return out;
        }
        out.committed.push(p.clone());
    }
    out
}

fn op_err_to_string(e: OpErr) -> String {
    match e {
        OpErr::Failed(s) => s,
        OpErr::Cancelled => "cancelled".into(),
    }
}

impl std::fmt::Display for OpErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpErr::Failed(s) => f.write_str(s),
            OpErr::Cancelled => f.write_str("cancelled"),
        }
    }
}

fn leaf_result(
    r: Result<(PathBuf, crate::ops::edit::Provenance), (OpErr, Vec<crate::ops::edit::Leaf>)>,
) -> LeafResult {
    match r {
        Ok((dst, provenance)) => LeafResult::Done { dst, provenance },
        Err((e, residual)) => leaf_result_err(e, residual),
    }
}

fn leaf_result_err(e: OpErr, residual: Vec<crate::ops::edit::Leaf>) -> LeafResult {
    match e {
        OpErr::Cancelled => LeafResult::Cancelled { residual },
        OpErr::Failed(s) => LeafResult::Failed {
            message: s,
            residual,
        },
    }
}

fn copy_flags(opts: TransferOpts, allow_overwrite: bool) -> gio::FileCopyFlags {
    let mut flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS;
    if opts.preserve_attrs {
        flags |= gio::FileCopyFlags::ALL_METADATA;
    }
    if allow_overwrite || opts.allow_overwrite {
        flags |= gio::FileCopyFlags::OVERWRITE;
    }
    flags
}

fn dir_oflags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn is_dot(name: &CStr) -> bool {
    matches!(name.to_bytes(), b"." | b"..")
}

fn join_cstr(base: &Path, name: &CStr) -> PathBuf {
    base.join(std::ffi::OsStr::from_bytes(name.to_bytes()))
}

fn read_dir_names(dirfd: impl AsFd, ctx: &Path) -> Result<Vec<CString>, String> {
    let dir = Dir::read_from(dirfd)
        .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Read, ctx, e))?;
    let mut names = Vec::new();
    for entry in dir {
        let entry =
            entry.map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Read, ctx, e))?;
        let name = entry.file_name();
        if is_dot(name) {
            continue;
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn statat_nofollow(dirfd: impl AsFd, name: &CStr, ctx: &Path) -> Result<rustix::fs::Stat, String> {
    rustix::fs::statat(dirfd, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| {
        crate::ops::messages::msg_op_path_failed(OpVerb::Read, &join_cstr(ctx, name), e)
    })
}

pub(crate) fn copy_replay(src: &Path, dst: &Path, opts: TransferOpts) -> Result<(), OpErr> {
    let progress = replay_progress();
    let mut prov = ProvWalk::new(None);
    match copy_tree_prov(src, dst, opts, &mut prov, Some(&progress)) {
        Ok(()) => Ok(()),
        Err(original) => match cleanup_provenance(&prov) {
            Ok(()) => Err(original),
            Err(cleanup) => Err(OpErr::Failed(format!(
                "{original}; replay cleanup incomplete: {cleanup}"
            ))),
        },
    }
}

fn replay_progress() -> std::sync::Arc<Progress> {
    super::reversal::current_progress().unwrap_or_default()
}

pub(crate) fn redo_exact(
    src: &Path,
    dst: &Path,
    moving: bool,
    staging: &Path,
) -> Result<crate::ops::edit::Provenance, OpErr> {
    let progress = replay_progress();
    let ctx = StagingCtx::new(staging, &progress);
    let mut prov = ProvWalk::new(Some(&ctx));
    let opts = TransferOpts {
        allow_overwrite: true,
        ..TransferOpts::default()
    };
    if moving {
        move_tree(src, dst, opts, &mut prov, Some(&progress)).map_err(|e| e.err)?;
    } else {
        copy_tree_prov(src, dst, opts, &mut prov, Some(&progress))?;
    }
    Ok(prov.into_provenance(dst))
}

pub(crate) fn move_exact(src: &Path, dst: &Path, opts: TransferOpts) -> Result<(), OpErr> {
    let mut prov = ProvWalk::new(None);
    let progress = replay_progress();
    match move_tree(src, dst, opts, &mut prov, Some(&progress)) {
        Ok(()) => Ok(()),
        Err(MoveErr {
            err,
            dst_is_sole_copy: true,
            ..
        }) => Err(OpErr::Failed(format!(
            "{err}; source deletion incomplete; destination retained at {}",
            dst.display(),
        ))),
        Err(MoveErr {
            err,
            dst_is_sole_copy: false,
            ..
        }) => match cleanup_provenance(&prov) {
            Ok(()) => Err(err),
            Err(cleanup) => Err(OpErr::Failed(format!(
                "{err}; replay cleanup incomplete: {cleanup}"
            ))),
        },
    }
}

fn copy_tree_prov(
    src: &Path,
    dst: &Path,
    opts: TransferOpts,
    prov: &mut ProvWalk,
    progress: Option<&Progress>,
) -> Result<(), OpErr> {
    if dest_would_nest(src, dst) {
        return Err(OpErr::Failed(crate::ops::messages::msg_op_into_self(src)));
    }
    let mut seen = HashSet::new();
    copy_node(src, dst, opts, &mut seen, prov, progress)
}

/// `dir/name`, or the first free `dir/<base>-<n><ext>` from n = 2, where
/// `ext` starts at the last dot that is not the name's first byte. The name
/// is split as bytes, so a name that is not UTF-8 keeps every byte.
pub fn unique_by(dir: &Path, name: impl AsRef<OsStr>, is_taken: impl Fn(&Path) -> bool) -> PathBuf {
    let name = name.as_ref();
    let candidate = dir.join(name);
    if !is_taken(&candidate) {
        return candidate;
    }
    let bytes = name.as_bytes();
    let (base, ext) = match bytes.iter().rposition(|&b| b == b'.') {
        Some(i) if i > 0 => bytes.split_at(i),
        _ => (bytes, &b""[..]),
    };
    for i in 2u32.. {
        let mut numbered = Vec::with_capacity(bytes.len() + 11);
        numbered.extend_from_slice(base);
        numbered.extend_from_slice(format!("-{i}").as_bytes());
        numbered.extend_from_slice(ext);
        let c = dir.join(OsStr::from_bytes(&numbered));
        if !is_taken(&c) {
            return c;
        }
    }
    unreachable!()
}

/// A name that names one entry inside a folder: not empty, not `.` or `..`,
/// and free of `/` and NUL.
pub(crate) fn is_plain_name(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes != b"."
        && bytes != b".."
        && !bytes.contains(&b'/')
        && !bytes.contains(&0)
}

fn unique_dest(dst: &Path) -> PathBuf {
    let taken = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let dir = dst.parent().unwrap_or_else(|| Path::new("."));
    // `dst` is always a folder joined with a source's file name.
    let Some(name) = dst.file_name() else {
        return dst.to_path_buf();
    };
    unique_by(dir, name, taken)
}

fn dest_would_nest(src: &Path, dst: &Path) -> bool {
    let Ok(src_meta) = std::fs::metadata(src) else {
        return false;
    };
    if !src_meta.is_dir() {
        return false;
    }
    let src_key = dev_ino(&src_meta);
    let mut cur = dst.parent();
    while let Some(dir) = cur {
        if let Ok(m) = std::fs::metadata(dir) {
            if dev_ino(&m) == src_key {
                return true;
            }
        }
        cur = dir.parent();
    }
    false
}

fn copy_node(
    src: &Path,
    dst: &Path,
    opts: TransferOpts,
    seen: &mut HashSet<(u64, u64)>,
    prov: &mut ProvWalk,
    progress: Option<&Progress>,
) -> Result<(), OpErr> {
    check_cancel(progress)?;
    let meta = symlink_metadata(src)?;

    if (meta.file_type().is_symlink() && !opts.follow_symlinks) || !meta.file_type().is_dir() {
        gio_copy_leaf(src, dst, opts, prov, progress, meta.len(), false)?;
        if let Some(p) = progress {
            p.note_item();
        }
        return Ok(());
    }

    seen.insert(dev_ino(&meta));
    if create_dir_maybe_merge(dst, opts, prov)? {
        prov.top_level_merged = true;
    }

    let src_fd = rustix::fs::open(src, dir_oflags(), Mode::empty())
        .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Open, src, e))?;
    let dst_fd = rustix::fs::open(dst, dir_oflags(), Mode::empty())
        .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Open, dst, e))?;
    copy_dir_contents(&src_fd, src, &dst_fd, dst, opts, seen, prov, progress)?;
    drop(src_fd);

    if opts.preserve_attrs {
        let _ = copy_dir_attrs(src, dst);
    }
    crate::ops::durability::sync_dir_fd(&dst_fd, dst).map_err(|e| OpErr::Failed(e.to_string()))?;
    Ok(())
}

// The recursion threads both fds, both paths and the walk state through every level.
#[allow(clippy::too_many_arguments)]
fn copy_dir_contents(
    src_fd: &OwnedFd,
    src_path: &Path,
    dst_fd: &OwnedFd,
    dst_path: &Path,
    opts: TransferOpts,
    seen: &mut HashSet<(u64, u64)>,
    prov: &mut ProvWalk,
    progress: Option<&Progress>,
) -> Result<(), OpErr> {
    let names = read_dir_names(src_fd, src_path)?;
    for name in &names {
        check_cancel(progress)?;
        let st = statat_nofollow(src_fd, name, src_path)?;
        let child_src = join_cstr(src_path, name);
        let child_dst = join_cstr(dst_path, name);
        let ftype = FileType::from_raw_mode(st.st_mode as _);

        if ftype == FileType::Symlink && !opts.follow_symlinks {
            gio_copy_leaf(
                &child_src,
                &child_dst,
                opts,
                prov,
                progress,
                st.st_size.cast_unsigned(),
                true,
            )?;
            if let Some(p) = progress {
                p.note_item();
            }
        } else if ftype == FileType::Directory {
            let key = (st.st_dev, st.st_ino);
            if !seen.insert(key) {
                return Err(OpErr::Failed(format!(
                    "symlink/directory loop at {}",
                    child_src.display()
                )));
            }
            let _ = create_dir_maybe_merge(&child_dst, opts, prov)?;
            let cs = rustix::fs::openat(src_fd, name.as_c_str(), dir_oflags(), Mode::empty())
                .map_err(|e| {
                    crate::ops::messages::msg_op_path_failed(OpVerb::Open, &child_src, e)
                })?;
            let cd = rustix::fs::openat(dst_fd, name.as_c_str(), dir_oflags(), Mode::empty())
                .map_err(|e| {
                    crate::ops::messages::msg_op_path_failed(OpVerb::Open, &child_dst, e)
                })?;
            copy_dir_contents(&cs, &child_src, &cd, &child_dst, opts, seen, prov, progress)?;
            drop(cs);
            if opts.preserve_attrs {
                let _ = copy_dir_attrs(&child_src, &child_dst);
            }
            crate::ops::durability::sync_dir_fd(&cd, &child_dst)
                .map_err(|e| OpErr::Failed(e.to_string()))?;
        } else {
            gio_copy_leaf(
                &child_src,
                &child_dst,
                opts,
                prov,
                progress,
                st.st_size.cast_unsigned(),
                true,
            )?;
            if let Some(p) = progress {
                p.note_item();
            }
        }
    }
    Ok(())
}

fn create_dir_maybe_merge(
    dst: &Path,
    opts: TransferOpts,
    prov: &mut ProvWalk,
) -> Result<bool, OpErr> {
    if opts.allow_overwrite
        && prov.staging.is_some()
        && std::fs::symlink_metadata(dst).is_ok_and(|m| !m.is_dir())
    {
        tracing::debug!(dst = %dst.display(), "copy: a folder replaces a non-folder; staging it");
        prov.stage(dst)?;
    }
    prov.intend_create(dst)?;
    // With attribute copying, `copy_dir_attrs` sets the final mode after the
    // contents; until then the folder's names are visible to the owner only.
    let mut builder = std::fs::DirBuilder::new();
    if opts.preserve_attrs {
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    }
    match builder.create(dst) {
        Ok(()) => {
            prov.created.push(dst.to_path_buf());
            crate::ops::durability::sync_node(dst).map_err(|e| OpErr::Failed(e.to_string()))?;
            Ok(false)
        }
        Err(e) => {
            let merge_ok =
                opts.allow_overwrite && std::fs::symlink_metadata(dst).is_ok_and(|m| m.is_dir());
            if merge_ok {
                prov.existing_directory(dst)?;
                Ok(true)
            } else {
                Err(OpErr::Failed(crate::ops::messages::msg_op_path_failed(
                    OpVerb::Mkdir,
                    dst,
                    e,
                )))
            }
        }
    }
}

/// Chunk size of the progress-aware stream copy (`jobs.copy_chunk_kib`): larger chunks
/// cost fewer syscalls, smaller ones let a cancel land sooner. A blocked write can still
/// delay the next cancel check; `note_bytes` counts completed destination writes.
const COPY_CHUNK: usize = crate::tuning::jobs::COPY_CHUNK_KIB * 1024;

/// Copies `src` to `dst` as a GIO stream loop that counts bytes written to the
/// destination and checks for cancellation between chunks. `g_file_copy` reports bytes
/// read from the source and checks its cancellable only between source reads, so on a
/// slow destination its progress sits at 100% and a cancel never lands.
///
/// A slow mount buffers writes into the page cache, so a plain `write` returns long
/// before the data is on the mount, and a cancel cannot abort writeback the kernel
/// already owns. `fdatasync` every `jobs.sync_every_mib` bounds the unflushed data to one
/// window; it bounds buffered bytes, not the latency of a blocked syscall.
///
/// Attributes are copied afterwards with `copy_attributes`, using the flags
/// `g_file_copy` would apply. The loop gives up the local reflink and sparse fast path;
/// a same-filesystem move is a rename and never comes here.
fn stream_copy_with_progress(
    src: &Path,
    dst: &Path,
    part: Option<&Path>,
    src_g: &gio::File,
    flags: gio::FileCopyFlags,
    p: &Progress,
    created: &mut Option<PathBuf>,
) -> Result<(), (Side, gio::glib::Error)> {
    let source = |e: std::io::Error| (Side::Source, io_to_glib(&e));
    let dest = |e: std::io::Error| (Side::Dest, io_to_glib(&e));
    let cancelled = |what: &str| {
        super::reversal::note_cancel();
        (
            Side::Dest,
            gio::glib::Error::new(gio::IOErrorEnum::Cancelled, what),
        )
    };
    let is_regular = std::fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_file());
    if !is_regular {
        if std::fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_symlink()) {
            let target = std::fs::read_link(src).map_err(source)?;
            std::os::unix::fs::symlink(target, dst).map_err(dest)?;
            *created = Some(dst.to_path_buf());
            return Ok(());
        }
        return Err((
            Side::Source,
            gio::glib::Error::new(
                gio::IOErrorEnum::NotSupported,
                "unsupported source file type",
            ),
        ));
    }

    use std::io::{Read, Write};
    use std::os::fd::AsFd;

    let input = std::fs::File::open(src).map_err(source)?;
    let mut reader = std::io::BufReader::with_capacity(COPY_CHUNK, input);
    let target = part.unwrap_or(dst);
    let oflags =
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    // Owner-only until `copy_attributes` applies the source mode: the data is not
    // readable by others while it is being written.
    let fd = rustix::fs::open(target, oflags, Mode::from_bits_truncate(0o600)).map_err(|e| {
        if e == rustix::io::Errno::EXIST {
            (
                Side::Dest,
                gio::glib::Error::new(
                    gio::IOErrorEnum::Exists,
                    &std::io::Error::from(e).to_string(),
                ),
            )
        } else {
            dest(e.into())
        }
    })?;
    let out = std::fs::File::from(fd);
    *created = Some(target.to_path_buf());

    let mut buf = vec![0u8; COPY_CHUNK];
    let mut since_sync: u64 = 0;
    loop {
        if p.is_cancelled() {
            tracing::debug!("transfer: stream copy cancelled mid-leaf");
            return Err(cancelled("cancelled"));
        }
        let n = reader.read(&mut buf).map_err(source)?;
        if n == 0 {
            break;
        }
        (&out).write_all(&buf[..n]).map_err(dest)?;
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("part-progress", target);
        p.note_bytes(n as u64);
        since_sync += n as u64;
        if since_sync >= SYNC_EVERY {
            rustix::fs::fdatasync(out.as_fd()).map_err(|e| dest(e.into()))?;
            since_sync = 0;
            if p.is_cancelled() {
                return Err(cancelled("cancelled after flush"));
            }
        }
    }
    if p.is_cancelled() {
        return Err(cancelled("cancelled before final flush"));
    }
    if let Err(e) =
        src_g.copy_attributes(&gio::File::for_path(target), flags, gio::Cancellable::NONE)
    {
        tracing::warn!(
            src = %src.display(),
            dst = %target.display(),
            "copy keeps owner-only permissions: attributes not copied: {e}"
        );
    }
    out.sync_all().map_err(dest)?;
    if p.is_cancelled() {
        return Err(cancelled("cancelled after final flush"));
    }
    drop(out);
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit("part-written", target);
    if let Some(part) = part {
        commit_part(part, dst).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                (
                    Side::Dest,
                    gio::glib::Error::new(gio::IOErrorEnum::Exists, &e.to_string()),
                )
            } else {
                dest(e)
            }
        })?;
        *created = Some(dst.to_path_buf());
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("part-published", dst);
    }
    Ok(())
}

/// `.<name>.drake-<job>.part` beside `dst`, hidden and tagged with its job;
/// a name too long for that is replaced by its hash.
pub(crate) fn part_path(dst: &Path, job: &str) -> PathBuf {
    const NAME_MAX: usize = 255;
    let dir = dst.parent().unwrap_or_else(|| Path::new("."));
    let name = dst
        .file_name()
        .map_or_default(std::os::unix::ffi::OsStrExt::as_bytes);
    let suffix = format!(".drake-{job}.part");
    let mut part = Vec::with_capacity(NAME_MAX);
    if 1 + name.len() + suffix.len() <= NAME_MAX {
        part.push(b'.');
        part.extend_from_slice(name);
    } else {
        let hash = name.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        part.extend_from_slice(format!(".{hash:016x}").as_bytes());
    }
    part.extend_from_slice(suffix.as_bytes());
    dir.join(std::ffi::OsStr::from_bytes(&part))
}

fn commit_part(part: &Path, dst: &Path) -> std::io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    use rustix::io::Errno;
    match renameat_with(CWD, part, CWD, dst, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(e) if e == Errno::INVAL || e == Errno::NOSYS || e == Errno::OPNOTSUPP => {
            if super::reversal::active() {
                return Err(e.into());
            }
            if std::fs::symlink_metadata(dst).is_ok() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("{} already exists", dst.display()),
                ));
            }
            std::fs::rename(part, dst)
        }
        Err(e) => Err(e.into()),
    }
}

const SYNC_EVERY: u64 = crate::tuning::jobs::SYNC_EVERY_MIB * 1024 * 1024;

fn io_to_glib(e: &std::io::Error) -> gio::glib::Error {
    use gio::IOErrorEnum as G;
    use rustix::io::Errno as E;
    let kind = match E::from_io_error(e) {
        Some(E::ACCESS | E::PERM) => G::PermissionDenied,
        Some(E::ROFS) => G::ReadOnly,
        Some(E::NOSPC | E::DQUOT) => G::NoSpace,
        Some(E::EXIST) => G::Exists,
        Some(E::NAMETOOLONG) => G::FilenameTooLong,
        Some(E::NOENT) => G::NotFound,
        Some(E::BUSY | E::TXTBSY) => G::Busy,
        Some(E::LOOP) => G::TooManyLinks,
        Some(E::TIMEDOUT) => G::TimedOut,
        Some(E::HOSTUNREACH | E::HOSTDOWN) => G::HostUnreachable,
        Some(E::NETUNREACH) => G::NetworkUnreachable,
        Some(E::ISDIR) => G::IsDirectory,
        Some(E::NOTDIR) => G::NotDirectory,
        _ => G::Failed,
    };
    gio::glib::Error::new(kind, &e.to_string())
}

fn gio_copy_leaf(
    src: &Path,
    dst: &Path,
    opts: TransferOpts,
    prov: &mut ProvWalk,
    progress: Option<&Progress>,
    expected_size: u64,
    defer_parent: bool,
) -> Result<(), OpErr> {
    if opts.allow_overwrite && prov.staging.is_some() && std::fs::symlink_metadata(dst).is_ok() {
        // Register the backup before any later fallible operation.
        prov.stage(dst)?;
    }
    prov.intend_create(dst)?;

    let src_g = gio::File::for_path(src);
    let dst_g = gio::File::for_path(dst);
    let flags = copy_flags(opts, false);
    let part = prov
        .staging
        .and_then(|ctx| ctx.dir.file_stem())
        .and_then(|id| id.to_str())
        .map(|id| part_path(dst, id));
    let part = super::reversal::part_id()
        .map(|id| part_path(dst, &id))
        .or(part);
    if super::reversal::active() {
        if let Some(part) = &part {
            super::reversal::intend_part(part).map_err(|e| OpErr::Failed(e.to_string()))?;
        }
    }
    let mut created = None;
    let result = if let Some(p) = progress {
        stream_copy_with_progress(src, dst, part.as_deref(), &src_g, flags, p, &mut created)
            .map_err(|(side, e)| (Some(side), e))
    } else {
        let result = src_g.copy(&dst_g, flags, gio::Cancellable::NONE, None);
        if result.is_ok() {
            created = Some(dst.to_path_buf());
        }
        result.map_err(|e| (None, e))
    };
    let _ = expected_size;
    if let Some(path) = created {
        prov.created.push(path);
    }
    match result {
        Ok(()) => {
            if progress.is_none() {
                crate::ops::durability::sync_contents(dst)
                    .map_err(|e| OpErr::Failed(e.to_string()))?;
            }
            if !defer_parent {
                crate::ops::durability::sync_parent(dst)
                    .map_err(|e| OpErr::Failed(e.to_string()))?;
            }
            Ok(())
        }
        Err((_, e)) if e.matches(gio::IOErrorEnum::Cancelled) => Err(OpErr::Cancelled),
        Err((Some(Side::Source), e)) if e.matches(gio::IOErrorEnum::PermissionDenied) => {
            Err(OpErr::Failed(crate::ops::messages::msg_op_path_failed(
                OpVerb::Read,
                src,
                e,
            )))
        }
        Err((Some(Side::Dest), e)) if e.matches(gio::IOErrorEnum::PermissionDenied) => {
            let dir = dst.parent().unwrap_or(dst);
            Err(OpErr::Failed(crate::ops::messages::msg_op_path_failed(
                OpVerb::WriteInto,
                dir,
                e,
            )))
        }
        Err((_, e)) => Err(OpErr::Failed(crate::ops::messages::msg_op_two_path_failed(
            OpVerb::Copy,
            src,
            dst,
            e,
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Source,
    Dest,
}

fn copy_dir_attrs(src: &Path, dst: &Path) -> Result<(), String> {
    let src_g = gio::File::for_path(src);
    let dst_g = gio::File::for_path(dst);
    src_g
        .copy_attributes(
            &dst_g,
            gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA,
            gio::Cancellable::NONE,
        )
        .map_err(|e| {
            format!(
                "copy_attrs {} → {}: {}",
                src.display(),
                dst.display(),
                e.message()
            )
        })
}

fn move_tree(
    src: &Path,
    dst: &Path,
    opts: TransferOpts,
    prov: &mut ProvWalk,
    progress: Option<&Progress>,
) -> Result<(), MoveErr> {
    check_cancel(progress)?;
    let size = std::fs::symlink_metadata(src).map_or(0, |m| m.len());
    // `g_file_move` with OVERWRITE would replace an existing destination without
    // passing through `gio_copy_leaf`, losing its bytes unstaged. Park the victim first
    // so the overwrite stays reversible.
    let merge = opts.allow_overwrite
        && std::fs::symlink_metadata(src).is_ok_and(|m| m.is_dir())
        && std::fs::symlink_metadata(dst).is_ok_and(|m| m.is_dir());
    if opts.allow_overwrite && !merge && std::fs::symlink_metadata(dst).is_ok() {
        prov.stage(dst)?;
    }
    if !merge {
        prov.intend_create(dst)?;
    }
    let src_g = gio::File::for_path(src);
    let dst_g = gio::File::for_path(dst);
    let mut flags = copy_flags(opts, false);
    flags.remove(gio::FileCopyFlags::OVERWRITE);
    // `NO_FALLBACK_FOR_MOVE` keeps GIO from running its own uncancellable copy and
    // delete: a same-filesystem move is an atomic rename, and a move GIO cannot rename
    // fails fast and is diverted to the cancellable `copy_tree_prov` plus `delete_tree`.
    if !merge {
        if !is_cross_device(src, dst) {
            crate::ops::durability::sync_node(src)
                .map_err(|e| MoveErr::from(OpErr::Failed(e.to_string())))?;
        }
        crate::ops::durability::sync_rename(src, dst)
            .map_err(|e| MoveErr::from(OpErr::Failed(e.to_string())))?;
    }
    let move_flags = flags | gio::FileCopyFlags::NO_FALLBACK_FOR_MOVE;
    #[cfg(feature = "test-hooks")]
    let merge = merge || super::crash_test::force_copy_delete();
    let result = if merge {
        Err(gio::glib::Error::new(
            gio::IOErrorEnum::WouldRecurse,
            "directory merge",
        ))
    } else {
        match progress {
            Some(p) => match src_g.move_(&dst_g, move_flags, gio::Cancellable::NONE, None) {
                Ok(()) => {
                    p.note_bytes(size);
                    p.note_item();
                    Ok(())
                }
                Err(e) if e.matches(gio::IOErrorEnum::WouldRecurse) => Err(e),
                Err(e) if is_cross_device(src, dst) => {
                    let _ = e;
                    Err(gio::glib::Error::new(
                        gio::IOErrorEnum::WouldRecurse,
                        "cross-device move",
                    ))
                }
                Err(e) => Err(e),
            },
            None => src_g.move_(&dst_g, move_flags, gio::Cancellable::NONE, None),
        }
    };
    match result {
        Ok(()) => {
            prov.created.push(dst.to_path_buf());
            crate::ops::durability::sync_rename(src, dst).map_err(|e| MoveErr {
                err: OpErr::Failed(e.to_string()),
                renamed: true,
                dst_is_sole_copy: true,
                deleted: vec![src.to_path_buf()],
            })?;
            Ok(())
        }
        Err(e) if e.matches(gio::IOErrorEnum::Cancelled) => Err(OpErr::Cancelled.into()),
        Err(e) if e.matches(gio::IOErrorEnum::WouldRecurse) || is_cross_device(src, dst) => {
            let _ = e;

            if let Err(err) = copy_tree_prov(src, dst, opts, prov, progress) {
                return Err(err.into());
            }
            prov.intend_source_delete(src, dst)?;
            #[cfg(feature = "test-hooks")]
            super::crash_test::hit("delete-plan", src);
            let mut deleted = Vec::new();
            let journal = prov.staging.and_then(|ctx| ctx.journal);
            let mut journal_delete = |path: &Path, done: bool| -> Result<(), OpErr> {
                if let Some(journal) = journal {
                    let result = if done {
                        journal.borrow_mut().record_delete_entry_done(path)
                    } else {
                        journal.borrow_mut().record_delete_entry_intent(path)
                    };
                    result.map_err(|e| {
                        OpErr::Failed(format!("journal source unlink for {}: {e}", path.display()))
                    })?;
                }
                Ok(())
            };
            match delete_tree_tracked(src, None, &mut deleted, &mut journal_delete) {
                Ok(()) => Ok(()),
                Err(err) => Err(MoveErr {
                    err,
                    renamed: false,
                    dst_is_sole_copy: true,
                    deleted,
                }),
            }
        }
        Err(e) => Err(OpErr::Failed(crate::ops::messages::msg_op_two_path_failed(
            OpVerb::Move,
            src,
            dst,
            e,
        ))
        .into()),
    }
}

pub(crate) fn delete_tree(path: &Path, progress: Option<&Progress>) -> Result<(), OpErr> {
    if super::reversal::active() {
        let mut paths = Vec::new();
        super::reversal::tree_paths(path, 0, &mut paths)
            .map_err(|e| OpErr::Failed(e.to_string()))?;
        return super::reversal::io_step(paths, || Ok(delete_tree_unjournaled(path, progress)))
            .map_err(|e| OpErr::Failed(e.to_string()))?;
    }
    delete_tree_unjournaled(path, progress)
}

fn delete_tree_unjournaled(path: &Path, progress: Option<&Progress>) -> Result<(), OpErr> {
    delete_tree_tracked(path, progress, &mut Vec::new(), &mut |_, _| Ok(()))
}

fn delete_tree_tracked(
    path: &Path,
    progress: Option<&Progress>,
    deleted: &mut Vec<PathBuf>,
    journal_delete: &mut impl FnMut(&Path, bool) -> Result<(), OpErr>,
) -> Result<(), OpErr> {
    check_cancel(progress)?;
    let meta = symlink_metadata(path)?;
    if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
        let dirfd = rustix::fs::open(path, dir_oflags(), Mode::empty())
            .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Open, path, e))?;
        delete_dir_contents(&dirfd, path, progress, deleted, journal_delete)?;
        drop(dirfd);
        journal_delete(path, false)?;
        std::fs::remove_dir(path)
            .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Rmdir, path, e))?;
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("source-unlinked", path);
        deleted.push(path.to_path_buf());
        crate::ops::durability::sync_parent(path).map_err(|e| OpErr::Failed(e.to_string()))?;
        journal_delete(path, true)?;
        fail_after_delete_for_test()?;
    } else {
        journal_delete(path, false)?;
        std::fs::remove_file(path)
            .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Delete, path, e))?;
        #[cfg(feature = "test-hooks")]
        super::crash_test::hit("source-unlinked", path);
        deleted.push(path.to_path_buf());
        crate::ops::durability::sync_parent(path).map_err(|e| OpErr::Failed(e.to_string()))?;
        journal_delete(path, true)?;
        fail_after_delete_for_test()?;
    }
    if let Some(p) = progress {
        p.note_leaf(meta.len());
    }
    Ok(())
}

fn delete_dir_contents(
    dirfd: &OwnedFd,
    dir_path: &Path,
    progress: Option<&Progress>,
    deleted: &mut Vec<PathBuf>,
    journal_delete: &mut impl FnMut(&Path, bool) -> Result<(), OpErr>,
) -> Result<(), OpErr> {
    let names = read_dir_names(dirfd, dir_path)?;
    for name in &names {
        check_cancel(progress)?;
        let st = statat_nofollow(dirfd, name, dir_path)?;
        let child = join_cstr(dir_path, name);
        if FileType::from_raw_mode(st.st_mode as _) == FileType::Directory {
            let child_fd = rustix::fs::openat(dirfd, name.as_c_str(), dir_oflags(), Mode::empty())
                .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Open, &child, e))?;
            delete_dir_contents(&child_fd, &child, progress, deleted, journal_delete)?;
            drop(child_fd);
            journal_delete(&child, false)?;
            rustix::fs::unlinkat(dirfd, name.as_c_str(), AtFlags::REMOVEDIR)
                .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Rmdir, &child, e))?;
            #[cfg(feature = "test-hooks")]
            super::crash_test::hit("source-unlinked", &child);
            deleted.push(child.clone());
            crate::ops::durability::sync_dir_fd(dirfd, dir_path)
                .map_err(|e| OpErr::Failed(e.to_string()))?;
            journal_delete(&child, true)?;
            fail_after_delete_for_test()?;
            if let Some(p) = progress {
                p.note_leaf(0);
            }
        } else {
            journal_delete(&child, false)?;
            rustix::fs::unlinkat(dirfd, name.as_c_str(), AtFlags::empty())
                .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Delete, &child, e))?;
            #[cfg(feature = "test-hooks")]
            super::crash_test::hit("source-unlinked", &child);
            deleted.push(child.clone());
            crate::ops::durability::sync_dir_fd(dirfd, dir_path)
                .map_err(|e| OpErr::Failed(e.to_string()))?;
            journal_delete(&child, true)?;
            fail_after_delete_for_test()?;
            if let Some(p) = progress {
                p.note_leaf(st.st_size.cast_unsigned());
            }
        }
    }
    Ok(())
}

const UNCHANGED_COPY_MAX_DEPTH: usize = 256;

pub(crate) fn delete_unchanged_copy(src: &Path, dst: &Path) -> Result<(), String> {
    unchanged_copy_tree(src, dst, false)?;
    if super::reversal::active() {
        let mut paths = Vec::new();
        super::reversal::tree_paths(dst, 0, &mut paths).map_err(|e| e.to_string())?;
        return super::reversal::string_step(paths, || unchanged_copy_tree(src, dst, true));
    }
    unchanged_copy_tree(src, dst, true)
}

fn unchanged_copy_tree(src: &Path, dst: &Path, delete: bool) -> Result<(), String> {
    let st = rustix::fs::statat(rustix::fs::CWD, dst, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Read, dst, e))?;
    unchanged_copy_entry(&st, dst, src, || {
        rustix::fs::readlinkat(rustix::fs::CWD, dst, Vec::new())
    })?;
    if FileType::from_raw_mode(st.st_mode as _) == FileType::Directory {
        let dirfd = rustix::fs::open(dst, dir_oflags(), Mode::empty())
            .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Open, dst, e))?;
        unchanged_copy_dir(&dirfd, src, dst, delete, 1)?;
        drop(dirfd);
        if delete {
            std::fs::remove_dir(dst)
                .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Rmdir, dst, e))?;
        }
    } else if delete {
        std::fs::remove_file(dst)
            .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Delete, dst, e))?;
    }
    if delete {
        crate::ops::durability::sync_parent(dst).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn unchanged_copy_dir(
    dirfd: &OwnedFd,
    src: &Path,
    dst: &Path,
    delete: bool,
    depth: usize,
) -> Result<(), String> {
    if depth > UNCHANGED_COPY_MAX_DEPTH {
        return Err(format!(
            "{} is nested deeper than {UNCHANGED_COPY_MAX_DEPTH} folders",
            dst.display()
        ));
    }
    let names = read_dir_names(dirfd, dst)?;
    for name in &names {
        let st = statat_nofollow(dirfd, name, dst)?;
        let child = join_cstr(dst, name);
        let child_src = join_cstr(src, name);
        unchanged_copy_entry(&st, &child, &child_src, || {
            rustix::fs::readlinkat(dirfd, name.as_c_str(), Vec::new())
        })?;
        if FileType::from_raw_mode(st.st_mode as _) == FileType::Directory {
            let child_fd = rustix::fs::openat(dirfd, name.as_c_str(), dir_oflags(), Mode::empty())
                .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Open, &child, e))?;
            unchanged_copy_dir(&child_fd, &child_src, &child, delete, depth + 1)?;
            drop(child_fd);
            if delete {
                rustix::fs::unlinkat(dirfd, name.as_c_str(), AtFlags::REMOVEDIR).map_err(|e| {
                    crate::ops::messages::msg_op_path_failed(OpVerb::Rmdir, &child, e)
                })?;
            }
        } else if delete {
            rustix::fs::unlinkat(dirfd, name.as_c_str(), AtFlags::empty())
                .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Delete, &child, e))?;
        }
    }
    if delete && !names.is_empty() {
        crate::ops::durability::sync_dir_fd(dirfd, dst).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn unchanged_copy_entry(
    st: &rustix::fs::Stat,
    dst: &Path,
    src: &Path,
    read_link: impl FnOnce() -> rustix::io::Result<CString>,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let not_ours = || crate::ops::messages::msg_undo_copy_not_ours(dst);
    let Ok(sm) = std::fs::symlink_metadata(src) else {
        return Err(not_ours());
    };
    let kind = FileType::from_raw_mode(st.st_mode as _);
    if kind != FileType::from_raw_mode(sm.mode() as _) {
        return Err(not_ours());
    }
    let same = match kind {
        FileType::RegularFile => {
            u64::try_from(st.st_size).ok() == Some(sm.size())
                && st.st_mtime.abs_diff(sm.mtime()) <= 2
        }
        FileType::Symlink => match (read_link(), std::fs::read_link(src)) {
            (Ok(a), Ok(b)) => a.as_bytes() == b.as_os_str().as_bytes(),
            _ => false,
        },
        _ => true,
    };
    if same {
        Ok(())
    } else {
        Err(not_ours())
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_AFTER_DELETES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Outside tests this is the no-op seam where tests inject a source deletion failure.
#[cfg_attr(not(test), allow(clippy::unnecessary_wraps))]
fn fail_after_delete_for_test() -> Result<(), OpErr> {
    #[cfg(test)]
    if FAIL_AFTER_DELETES.with(|n| {
        let remaining = n.get();
        if remaining == 0 {
            return false;
        }
        n.set(remaining - 1);
        remaining == 1
    }) {
        return Err(OpErr::Failed("injected source deletion failure".into()));
    }
    Ok(())
}

fn symlink_metadata(path: &Path) -> Result<std::fs::Metadata, String> {
    std::fs::symlink_metadata(path)
        .map_err(|e| crate::ops::messages::msg_op_path_failed(OpVerb::Read, path, e))
}

fn dev_ino(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

fn is_same_entry(src: &Path, dst: &Path) -> bool {
    match (
        std::fs::symlink_metadata(src),
        std::fs::symlink_metadata(dst),
    ) {
        (Ok(a), Ok(b)) => dev_ino(&a) == dev_ino(&b),
        _ => false,
    }
}

fn is_cross_device(src: &Path, dst: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(src_meta) = std::fs::symlink_metadata(src) else {
        return false;
    };
    let dst_dir = dst.parent().unwrap_or_else(|| Path::new("."));
    let Ok(dst_meta) = std::fs::metadata(dst_dir) else {
        return false;
    };
    src_meta.dev() != dst_meta.dev()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn stream_copy_target_is_private_until_finished() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmpdir();
        let src = root.join("source");
        let dst = root.join("dest");
        std::fs::write(&src, b"secret").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).unwrap();
        let progress = Progress::new();
        progress.request_cancel();
        let mut created = None;
        let result = stream_copy_with_progress(
            &src,
            &dst,
            None,
            &gio::File::for_path(&src),
            gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
            &progress,
            &mut created,
        );
        assert!(result.is_err());
        let created = created.expect("the target was created");
        let mode = std::fs::metadata(&created).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_replay_backs_up_a_symlink_as_the_link_itself() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let root = tmpdir();
        std::fs::write(root.join("file"), b"payload").unwrap();
        let targets: [&OsStr; 4] = [
            OsStr::new("file"),
            OsStr::new("../elsewhere/missing"),
            OsStr::from_bytes(b"caf\xe9-\xff"),
            OsStr::new("/absolute/target"),
        ];
        for (n, target) in targets.into_iter().enumerate() {
            let link = root.join(format!("link{n}"));
            let backup = root.join(format!("backup{n}"));
            std::os::unix::fs::symlink(target, &link).unwrap();
            copy_replay(&link, &backup, TransferOpts::default())
                .unwrap_or_else(|e| panic!("{target:?}: {e}"));
            let meta = std::fs::symlink_metadata(&backup).unwrap();
            assert!(
                meta.file_type().is_symlink(),
                "{target:?} copied as its target"
            );
            assert_eq!(std::fs::read_link(&backup).unwrap().as_os_str(), target);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copied_folder_and_file_end_with_the_source_modes() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmpdir();
        let src = root.join("tree");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/f"), b"x").unwrap();
        std::fs::set_permissions(src.join("sub/f"), std::fs::Permissions::from_mode(0o664))
            .unwrap();
        std::fs::set_permissions(src.join("sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let dst = root.join("copy");
        assert!(copy_replay(&src, &dst, TransferOpts::default()).is_ok());
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dst.join("sub")), 0o755);
        assert_eq!(mode(&dst.join("sub/f")), 0o664);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn byte_paste_syncs_data_before_publish_and_parent_after() {
        use crate::ops::durability::{TestEvent, TestProbe};
        let root = tmpdir();
        let target = root.join("pasted.txt");
        let probe = TestProbe::start(None);
        write_bytes_via_part(&target, b"payload", "test-job").unwrap();
        let trace = probe.trace();
        drop(probe);
        assert_eq!(
            trace,
            vec![
                TestEvent::Barrier(part_path(&target, "test-job")),
                TestEvent::Barrier(root.to_path_buf()),
            ]
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"payload");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn published_name_barrier_precedes_committed_leaf_record() {
        use crate::ops::durability::{TestEvent, TestProbe};
        use crate::ops::recovery::RecoveryLog;
        let scratch = tmpdir();
        let root = scratch.join("root");
        std::fs::create_dir(&root).unwrap();
        let src = root.join("source");
        let dest = root.join("dest");
        std::fs::write(&src, b"data").unwrap();
        std::fs::create_dir(&dest).unwrap();
        crate::ops::recovery::set_jobs_base_for_test(root.join("data"));
        let log = std::cell::RefCell::new(RecoveryLog::begin(
            uuid::Uuid::new_v4(),
            drake_core::command::JobKind::Copy,
        ));
        log.borrow().ensure_ready().unwrap();
        let probe = TestProbe::start(None);
        let staging = log.borrow().staging_dir();
        let result = copy_source_journaled(
            &src,
            &dest,
            TransferOpts::default(),
            &staging,
            &Progress::new(),
            &log,
        );
        let LeafResult::Done { dst, provenance } = result else {
            panic!("copy failed: {result:?}");
        };
        log.borrow_mut()
            .record_leaf(&crate::ops::edit::Leaf {
                src,
                dst,
                provenance,
            })
            .unwrap();
        let trace = probe.trace();
        let intent = trace
            .iter()
            .position(|e| *e == TestEvent::Record(b"create-intent".to_vec()))
            .unwrap();
        let parent = trace
            .iter()
            .rposition(|e| *e == TestEvent::Barrier(dest.clone()))
            .unwrap();
        let leaf = trace
            .iter()
            .position(|e| *e == TestEvent::Record(b"leaf".to_vec()))
            .unwrap();
        assert!(intent < parent && parent < leaf, "{trace:?}");
        log.into_inner().finish().unwrap();
    }

    #[test]
    fn merge_batches_names_before_delete_plan_and_orders_each_unlink() {
        use crate::ops::durability::{TestEvent, TestProbe};
        use crate::ops::recovery::RecoveryLog;
        let scratch = tmpdir();
        let root = scratch.join("root");
        std::fs::create_dir(&root).unwrap();
        let src = root.join("tree");
        let dest = root.join("dest");
        let target = dest.join("tree");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(src.join("a"), b"a").unwrap();
        std::fs::write(src.join("b"), b"b").unwrap();
        std::os::unix::fs::symlink("a", src.join("link")).unwrap();
        std::fs::write(target.join("unrelated"), b"keep").unwrap();
        crate::ops::recovery::set_jobs_base_for_test(root.join("data"));
        let log = std::cell::RefCell::new(RecoveryLog::begin(
            uuid::Uuid::new_v4(),
            drake_core::command::JobKind::Move,
        ));
        log.borrow().ensure_ready().unwrap();
        let staging = log.borrow().staging_dir();
        let probe = TestProbe::start(None);
        let result = move_source_journaled(
            &src,
            &dest,
            TransferOpts {
                allow_overwrite: true,
                ..TransferOpts::default()
            },
            &staging,
            &Progress::new(),
            &log,
        );
        assert!(matches!(result, LeafResult::Done { .. }), "{result:?}");
        let trace = probe.trace();
        let plan = trace
            .iter()
            .position(|e| *e == TestEvent::Record(b"delete-plan".to_vec()))
            .unwrap();
        assert_eq!(
            trace[..plan]
                .iter()
                .filter(|e| **e == TestEvent::Barrier(target.clone()))
                .count(),
            1,
            "{trace:?}"
        );
        for (i, event) in trace.iter().enumerate() {
            if *event == TestEvent::Record(b"delete-entry-intent".to_vec()) {
                assert!(matches!(trace[i + 1], TestEvent::Barrier(_)));
                assert_eq!(
                    trace[i + 2],
                    TestEvent::Record(b"delete-entry-done".to_vec())
                );
            }
        }
        assert_eq!(std::fs::read(target.join("unrelated")).unwrap(), b"keep");
        assert_eq!(
            std::fs::read_link(target.join("link")).unwrap(),
            PathBuf::from("a")
        );
        drop(probe);
        drop(log);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_post_rename_barrier_failure_retains_sole_copy() {
        use crate::ops::durability::TestProbe;
        let scratch = tmpdir();
        let root = scratch.join("root");
        std::fs::create_dir(&root).unwrap();
        let src = root.join("source");
        let dest = root.join("dest");
        std::fs::write(&src, b"only copy").unwrap();
        std::fs::create_dir(&dest).unwrap();
        let probe = TestProbe::start_after(dest.clone(), 5, 1);
        let result = move_source(
            &src,
            &dest,
            TransferOpts::default(),
            &root.join("store"),
            &Progress::new(),
        );
        let LeafResult::Failed { residual, .. } = result else {
            panic!("expected failure: {result:?}");
        };
        assert!(!src.exists());
        assert_eq!(std::fs::read(dest.join("source")).unwrap(), b"only copy");
        assert_eq!(residual.len(), 1);
        assert_eq!(
            residual[0].provenance,
            crate::ops::edit::Provenance::Created
        );
        drop(probe);
        crate::ops::edit::rollback_job(
            crate::ops::edit::JobKind::Move,
            &residual,
            &root.join("store"),
        )
        .unwrap();
        assert_eq!(std::fs::read(src).unwrap(), b"only copy");
    }

    #[test]
    fn moved_directory_barrier_failure_recovers_all_children() {
        use crate::ops::durability::TestProbe;
        let scratch = tmpdir();
        let root = scratch.join("root");
        std::fs::create_dir(&root).unwrap();
        let src = root.join("tree");
        let dest = root.join("dest");
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(src.join("first"), b"first").unwrap();
        std::fs::write(src.join("nested/second"), b"second").unwrap();
        let probe = TestProbe::start_after(dest.clone(), 5, 1);
        let result = move_source(
            &src,
            &dest,
            TransferOpts::default(),
            &root.join("store"),
            &Progress::new(),
        );
        let LeafResult::Failed { residual, .. } = result else {
            panic!("expected failure: {result:?}");
        };
        assert!(!src.exists());
        assert_eq!(residual.len(), 1);
        assert_eq!(
            residual[0].provenance,
            crate::ops::edit::Provenance::Created
        );
        drop(probe);
        crate::ops::edit::rollback_job(
            crate::ops::edit::JobKind::Move,
            &residual,
            &root.join("store"),
        )
        .unwrap();
        assert_eq!(std::fs::read(src.join("first")).unwrap(), b"first");
        assert_eq!(std::fs::read(src.join("nested/second")).unwrap(), b"second");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unlink_barrier_failure_keeps_live_deletion_without_done_record() {
        use crate::ops::durability::TestProbe;
        let scratch = tmpdir();
        let root = scratch.join("root");
        std::fs::create_dir(&root).unwrap();
        let src = root.join("source");
        std::fs::write(&src, b"data").unwrap();
        let _probe = TestProbe::start(Some((root, 5)));
        let mut deleted = Vec::new();
        let mut records = Vec::new();
        assert!(
            delete_tree_tracked(&src, None, &mut deleted, &mut |path, done| {
                records.push((path.to_path_buf(), done));
                Ok(())
            })
            .is_err()
        );
        assert_eq!(deleted, vec![src.clone()]);
        assert_eq!(records, vec![(src.clone(), false)]);
        assert!(!src.exists());
    }

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    #[test]
    fn unique_worker_reserves_actual_path_and_skips_dangling_symlink() {
        let root = tmpdir();
        let occupied = root.join("new-file.txt");
        std::os::unix::fs::symlink(root.join("missing"), &occupied).unwrap();
        let created = create_unique(
            &root,
            "new-file.txt",
            &drake_core::command::UniqueCreateKind::File,
        );
        assert_eq!(created.committed, vec![root.join("new-file-2.txt")]);
        assert!(created.error.is_none());
        assert!(root.join("new-file-2.txt").is_file());
        let bytes = write_bytes_unique(&root, "new-file.txt", b"payload", "test-job").unwrap();
        assert_eq!(bytes, root.join("new-file-3.txt"));
        assert_eq!(std::fs::read(bytes).unwrap(), b"payload");
        assert!(std::fs::symlink_metadata(occupied)
            .unwrap()
            .file_type()
            .is_symlink());
        let names: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 3, "a part file was left behind: {names:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_byte_paste_never_replaces_an_occupant_and_leaves_no_part() {
        let root = tmpdir();
        let target = root.join("pasted.bin");
        std::fs::write(&target, b"occupant").unwrap();
        let error = write_bytes_via_part(&target, b"payload", "test-job").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists, "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"occupant");
        assert!(
            !part_path(&target, "test-job").exists(),
            "part file left behind"
        );
        let fresh = root.join("fresh.bin");
        write_bytes_via_part(&fresh, b"payload", "test-job").unwrap();
        assert_eq!(std::fs::read(&fresh).unwrap(), b"payload");
        assert!(!part_path(&fresh, "test-job").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn journaled_copy_crash_before_commit_retains_backup_and_destination() {
        let root = tmpdir();
        crate::ops::recovery::set_jobs_base_for_test(root.join("data"));
        let src = root.join("source/item");
        let dest = root.join("destination");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&src, b"NEW").unwrap();
        std::fs::write(dest.join("item"), b"OLD").unwrap();
        let id = uuid::Uuid::new_v4();
        let log = crate::ops::recovery::RecoveryLog::begin(id, drake_core::command::JobKind::Copy);
        log.ensure_ready().unwrap();
        let staging = log.staging_dir();
        let log = std::cell::RefCell::new(log);
        let result = copy_source_journaled(
            &src,
            &dest,
            TransferOpts {
                allow_overwrite: true,
                ..Default::default()
            },
            &staging,
            &Progress::new(),
            &log,
        );
        assert!(matches!(result, LeafResult::Done { .. }));
        drop(log);
        let found = crate::ops::recovery::scan_after_drop()
            .jobs
            .into_iter()
            .find(|job| job.journal.ends_with(format!("{id}.journal")))
            .unwrap();
        assert_eq!(found.pending_creates, vec![dest.join("item")]);
        assert!(found.revert().is_err());
        assert_eq!(std::fs::read(dest.join("item")).unwrap(), b"NEW");
        assert_eq!(std::fs::read(staging.join("000000")).unwrap(), b"OLD");
        drop(found);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn partial_move_restores_only_recorded_deletions_and_retries_safely() {
        use crate::ops::edit::{self, JobKind, Provenance};
        let root = tmpdir();
        let src = root.join("source/tree");
        let dest = root.join("destination");
        let store = root.join("staging");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dest.join("tree")).unwrap();
        std::fs::write(src.join("a"), b"A").unwrap();
        std::fs::write(src.join("b"), b"B").unwrap();
        std::fs::write(dest.join("tree/keep"), b"KEEP").unwrap();
        FAIL_AFTER_DELETES.with(|n| n.set(1));
        let residual = match move_source(
            &src,
            &dest,
            TransferOpts {
                allow_overwrite: true,
                ..Default::default()
            },
            &store,
            &Progress::new(),
        ) {
            LeafResult::Failed { residual, .. } => residual,
            other => panic!("expected injected deletion failure: {other:?}"),
        };
        let [leaf] = residual.as_slice() else {
            panic!("one partial leaf expected")
        };
        let Provenance::PartialMove { deleted, .. } = &leaf.provenance else {
            panic!("deletion list missing")
        };
        assert_eq!(deleted.len(), 1);
        let missing = deleted[0].clone();
        assert!(!missing.exists());
        std::fs::write(&missing, b"UNRELATED").unwrap();
        assert!(edit::rollback_job(JobKind::Move, std::slice::from_ref(leaf), &store).is_err());
        assert_eq!(std::fs::read(&missing).unwrap(), b"UNRELATED");
        std::fs::remove_file(&missing).unwrap();
        edit::rollback_job(JobKind::Move, std::slice::from_ref(leaf), &store).unwrap();
        edit::rollback_job(JobKind::Move, std::slice::from_ref(leaf), &store).unwrap();
        assert_eq!(std::fs::read(src.join("a")).unwrap(), b"A");
        assert_eq!(std::fs::read(src.join("b")).unwrap(), b"B");
        assert_eq!(std::fs::read(dest.join("tree/keep")).unwrap(), b"KEEP");
        assert!(!dest.join("tree/a").exists());
        assert!(!dest.join("tree/b").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn journaled_move_crash_after_partial_delete_reverts_from_plan() {
        let root = tmpdir();
        crate::ops::recovery::set_jobs_base_for_test(root.join("data"));
        let src = root.join("source/tree");
        let dest = root.join("destination");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("a"), b"A").unwrap();
        std::fs::write(src.join("b"), b"B").unwrap();
        std::fs::create_dir_all(dest.join("tree")).unwrap();
        std::fs::write(dest.join("tree/keep"), b"KEEP").unwrap();
        let id = uuid::Uuid::new_v4();
        let log = crate::ops::recovery::RecoveryLog::begin(id, drake_core::command::JobKind::Move);
        log.ensure_ready().unwrap();
        let staging = log.staging_dir();
        let log = std::cell::RefCell::new(log);
        FAIL_AFTER_DELETES.with(|n| n.set(1));
        let outcome = move_source_journaled(
            &src,
            &dest,
            TransferOpts {
                allow_overwrite: true,
                ..Default::default()
            },
            &staging,
            &Progress::new(),
            &log,
        );
        assert!(matches!(outcome, LeafResult::Failed { .. }));
        drop(log);
        let found = crate::ops::recovery::scan_after_drop()
            .jobs
            .into_iter()
            .find(|job| job.journal.ends_with(format!("{id}.journal")))
            .unwrap();
        assert_eq!(found.pending_deletes, Vec::<(PathBuf, PathBuf)>::new());
        found.revert().unwrap();
        assert_eq!(std::fs::read(src.join("a")).unwrap(), b"A");
        assert_eq!(std::fs::read(src.join("b")).unwrap(), b"B");
        assert_eq!(std::fs::read(dest.join("tree/keep")).unwrap(), b"KEEP");
        assert!(!dest.join("tree/a").exists());
        assert!(!dest.join("tree/b").exists());
        drop(found);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn partial_move_restores_replaced_destination_victim() {
        use crate::ops::edit::{self, JobKind};
        let root = tmpdir();
        let src = root.join("source/tree");
        let dest = root.join("destination");
        let store = root.join("staging");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dest.join("tree")).unwrap();
        std::fs::write(src.join("replaced"), b"NEW").unwrap();
        std::fs::write(dest.join("tree/replaced"), b"OLD").unwrap();
        FAIL_AFTER_DELETES.with(|n| n.set(1));
        let residual = match move_source(
            &src,
            &dest,
            TransferOpts {
                allow_overwrite: true,
                ..Default::default()
            },
            &store,
            &Progress::new(),
        ) {
            LeafResult::Failed { residual, .. } => residual,
            other => panic!("expected injected deletion failure: {other:?}"),
        };
        edit::rollback_job(JobKind::Move, &residual, &store).unwrap();
        assert_eq!(std::fs::read(src.join("replaced")).unwrap(), b"NEW");
        assert_eq!(std::fs::read(dest.join("tree/replaced")).unwrap(), b"OLD");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn tmpdir() -> crate::scratch::Scratch {
        crate::scratch::Scratch::new("drake-transfer-test")
    }

    #[test]
    fn copy_nested_tree_is_complete() {
        let root = tmpdir();
        let src = root.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"bb").unwrap();

        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let out = copy(std::slice::from_ref(&src), &dest, TransferOpts::default());
        assert!(out.ok(), "copy failed: {:?}", out.error);

        let dst = dest.join("src");
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"a");
        assert_eq!(std::fs::read(dst.join("sub/b.txt")).unwrap(), b"bb");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_nested_tree_removes_everything() {
        let root = tmpdir();
        let tree = root.join("tree");
        std::fs::create_dir_all(tree.join("sub/deep")).unwrap();
        std::fs::write(tree.join("f1"), b"x").unwrap();
        std::fs::write(tree.join("sub/f2"), b"y").unwrap();
        std::fs::write(tree.join("sub/deep/f3"), b"z").unwrap();

        let out = delete(std::slice::from_ref(&tree));
        assert!(out.ok(), "delete failed: {:?}", out.error);
        assert!(!tree.exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_preserves_symlink_and_never_follows_it() {
        let root = tmpdir();
        let outside = root.join("outside.txt");
        std::fs::write(&outside, b"secret").unwrap();

        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::os::unix::fs::symlink(&outside, src.join("link")).unwrap();

        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let out = copy(std::slice::from_ref(&src), &dest, TransferOpts::default());
        assert!(out.ok(), "copy failed: {:?}", out.error);

        let copied_link = dest.join("src").join("link");
        let meta = std::fs::symlink_metadata(&copied_link).unwrap();
        assert!(
            meta.file_type().is_symlink(),
            "link was materialised as a file — symlink was followed"
        );
        assert_eq!(std::fs::read_link(&copied_link).unwrap(), outside);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_does_not_follow_symlink_out_of_tree() {
        let root = tmpdir();
        let outside_dir = root.join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::write(outside_dir.join("keep.txt"), b"keep").unwrap();

        let tree = root.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::os::unix::fs::symlink(&outside_dir, tree.join("link-to-outside")).unwrap();

        let out = delete(std::slice::from_ref(&tree));
        assert!(out.ok(), "delete failed: {:?}", out.error);
        assert!(!tree.exists());
        assert!(
            outside_dir.join("keep.txt").exists(),
            "delete followed a symlink out of the tree"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rename_rejects_empty_and_slash() {
        let root = tmpdir();
        let f = root.join("f.txt");
        std::fs::write(&f, b"x").unwrap();
        assert!(!rename(&f, "").ok());
        assert!(!rename(&f, "a/b").ok());
        let out = rename(&f, "g.txt");
        assert!(out.ok(), "valid rename failed: {:?}", out.error);
        assert!(root.join("g.txt").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_into_self_is_refused() {
        let root = tmpdir();
        let x = root.join("x");
        std::fs::create_dir_all(x.join("sub")).unwrap();
        std::fs::write(x.join("f.txt"), b"hi").unwrap();

        let out_self = copy(std::slice::from_ref(&x), &x, TransferOpts::default());
        assert!(!out_self.ok(), "copy into self should be refused");
        let out_desc = copy(
            std::slice::from_ref(&x),
            &x.join("sub"),
            TransferOpts::default(),
        );
        assert!(!out_desc.ok(), "copy into a descendant should be refused");

        assert!(!x.join("x").exists());
        assert!(!x.join("sub/x").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn running_as_root() -> bool {
        rustix::process::geteuid().is_root()
    }

    #[test]
    fn unreadable_source_says_read() {
        if running_as_root() {
            return;
        }
        let root = tmpdir();
        let src = root.join("secret.txt");
        std::fs::write(&src, b"x").unwrap();
        set_mode(&src, 0o000);
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let r = copy_source(
            &src,
            &dest,
            TransferOpts::default(),
            &root.join("staging"),
            &Progress::new(),
        );
        set_mode(&src, 0o644);
        match r {
            LeafResult::Failed { message, .. } => {
                assert!(message.starts_with("Couldn't read "), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_only_destination_says_write_into() {
        if running_as_root() {
            return;
        }
        let root = tmpdir();
        let src = root.join("a.txt");
        std::fs::write(&src, b"x").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        set_mode(&dest, 0o555);
        let r = copy_source(
            &src,
            &dest,
            TransferOpts::default(),
            &root.join("staging"),
            &Progress::new(),
        );
        set_mode(&dest, 0o755);
        match r {
            LeafResult::Failed { message, .. } => {
                assert!(message.starts_with("Couldn't write into "), "{message}");
                assert!(message.contains(&dest.display().to_string()), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn failed_copy_leaves_no_partial_destination() {
        let root = tmpdir();
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("ok.txt"), b"ok").unwrap();
        let locked = src.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("inner"), b"x").unwrap();
        let mut perm = std::fs::metadata(&locked).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        perm.set_mode(0o000);
        std::fs::set_permissions(&locked, perm).unwrap();

        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let out = copy(std::slice::from_ref(&src), &dest, TransferOpts::default());
        let mut back = std::fs::metadata(&locked).unwrap().permissions();
        back.set_mode(0o755);
        std::fs::set_permissions(&locked, back).ok();

        assert!(!out.ok(), "copy of an unreadable subtree should fail");
        assert!(
            !dest.join("src").exists(),
            "partial destination must be cleaned up"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    fn raw_name(bytes: &[u8]) -> &OsStr {
        OsStr::from_bytes(bytes)
    }

    #[test]
    fn a_name_that_is_not_utf8_keeps_its_bytes_through_a_keep_both_copy() {
        let root = tmpdir();
        let src = root.join(raw_name(b"bad-\xff\xfe.txt"));
        std::fs::write(&src, b"new").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join(raw_name(b"bad-\xff\xfe.txt")), b"existing").unwrap();

        let opts = TransferOpts {
            rename_on_conflict: true,
            ..TransferOpts::default()
        };
        let out = copy(std::slice::from_ref(&src), &dest, opts);
        assert!(out.ok(), "copy failed: {:?}", out.error);
        let kept = dest.join(raw_name(b"bad-\xff\xfe-2.txt"));
        assert_eq!(out.committed, vec![kept.clone()]);
        assert_eq!(std::fs::read(&kept).unwrap(), b"new");
        assert_eq!(
            std::fs::read(dest.join(raw_name(b"bad-\xff\xfe.txt"))).unwrap(),
            b"existing"
        );
        assert!(!dest.join("file").exists());
    }

    #[test]
    fn a_name_that_is_not_utf8_keeps_its_bytes_through_a_keep_both_move() {
        let root = tmpdir();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let opts = TransferOpts {
            rename_on_conflict: true,
            ..TransferOpts::default()
        };
        // Without a clash, as a drop sends it.
        let free = root.join(raw_name(b"free-\xff.bin"));
        std::fs::write(&free, b"free").unwrap();
        let out = r#move(std::slice::from_ref(&free), &dest, opts);
        assert!(out.ok(), "move failed: {:?}", out.error);
        assert_eq!(out.committed, vec![dest.join(raw_name(b"free-\xff.bin"))]);
        assert!(!dest.join("file").exists());
        // With a clash, and a name without an extension.
        let clash = root.join(raw_name(b"\xc3\x28"));
        std::fs::write(&clash, b"moved").unwrap();
        std::fs::write(dest.join(raw_name(b"\xc3\x28")), b"there").unwrap();
        let out = r#move(std::slice::from_ref(&clash), &dest, opts);
        assert!(out.ok(), "move failed: {:?}", out.error);
        let kept = dest.join(raw_name(b"\xc3\x28-2"));
        assert_eq!(out.committed, vec![kept.clone()]);
        assert_eq!(std::fs::read(&kept).unwrap(), b"moved");
        assert!(!clash.exists());
    }

    #[test]
    fn a_folder_that_is_not_utf8_keeps_its_bytes_when_copied_onto_itself() {
        let root = tmpdir();
        let folder = root.join(raw_name(b"dir-\xfe"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(raw_name(b"in-\xff")), b"x").unwrap();
        let opts = TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        };
        let out = copy(std::slice::from_ref(&folder), &root, opts);
        assert!(out.ok(), "copy failed: {:?}", out.error);
        let copy_dir = root.join(raw_name(b"dir-\xfe-2"));
        assert_eq!(out.committed, vec![copy_dir.clone()]);
        assert_eq!(
            std::fs::read(copy_dir.join(raw_name(b"in-\xff"))).unwrap(),
            b"x"
        );
    }

    #[test]
    fn unique_by_numbers_a_name_that_is_not_utf8_bytewise() {
        let dir = Path::new("/d");
        let taken = |p: &Path| p != Path::new(OsStr::from_bytes(b"/d/a\xff-3.t\xfe"));
        assert_eq!(
            unique_by(dir, raw_name(b"a\xff.t\xfe"), taken),
            Path::new(OsStr::from_bytes(b"/d/a\xff-3.t\xfe"))
        );
        let free = |_: &Path| false;
        assert_eq!(
            unique_by(dir, raw_name(b".\xff"), free),
            Path::new(OsStr::from_bytes(b"/d/.\xff"))
        );
        let dotfile = |p: &Path| p == Path::new(OsStr::from_bytes(b"/d/.\xff"));
        assert_eq!(
            unique_by(dir, raw_name(b".\xff"), dotfile),
            Path::new(OsStr::from_bytes(b"/d/.\xff-2"))
        );
    }

    #[test]
    fn rename_to_and_from_a_name_that_is_not_utf8_keeps_its_bytes() {
        let root = tmpdir();
        let bad = root.join(raw_name(b"bad-\xff.txt"));
        std::fs::write(&bad, b"payload").unwrap();
        let out = rename(&bad, "good.txt");
        assert!(out.ok(), "rename failed: {:?}", out.error);
        let out = rename(&root.join("good.txt"), raw_name(b"bad-\xff.txt"));
        assert!(out.ok(), "rename back failed: {:?}", out.error);
        assert_eq!(out.committed, vec![bad.clone()]);
        assert_eq!(std::fs::read(&bad).unwrap(), b"payload");
        for refused in [&b""[..], b".", b"..", b"a/\xff", b"\xff\0"] {
            let out = rename(&bad, raw_name(refused));
            assert!(!out.ok(), "{refused:?} must be refused");
            assert!(bad.exists());
        }
    }

    #[test]
    fn create_unique_numbers_a_stem_that_is_not_utf8_bytewise() {
        let root = tmpdir();
        std::fs::write(root.join(raw_name(b"n\xff.txt")), b"").unwrap();
        let out = create_unique(
            &root,
            raw_name(b"n\xff.txt"),
            &drake_core::command::UniqueCreateKind::File,
        );
        assert!(out.ok(), "create failed: {:?}", out.error);
        assert_eq!(out.committed, vec![root.join(raw_name(b"n\xff-2.txt"))]);
        let path = write_bytes_unique(&root, raw_name(b"n\xff.txt"), b"x", "test-job").unwrap();
        assert_eq!(path, root.join(raw_name(b"n\xff-3.txt")));
    }

    #[test]
    fn a_symlink_target_that_is_not_utf8_keeps_its_bytes() {
        let root = tmpdir();
        let target = PathBuf::from(raw_name(b"../t\xfe\xff"));
        let link = root.join("link");
        let out = symlink(&target, &link);
        assert!(out.ok(), "symlink failed: {:?}", out.error);
        assert_eq!(std::fs::read_link(&link).unwrap(), target);
    }

    #[test]
    fn copy_with_rename_on_conflict_keeps_both() {
        let root = tmpdir();
        let src = root.join("a.txt");
        std::fs::write(&src, b"new").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("a.txt"), b"existing").unwrap();

        let opts = TransferOpts {
            rename_on_conflict: true,
            ..TransferOpts::default()
        };
        let out = copy(std::slice::from_ref(&src), &dest, opts);
        assert!(out.ok(), "copy failed: {:?}", out.error);

        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"existing");
        assert_eq!(std::fs::read(dest.join("a-2.txt")).unwrap(), b"new");
        assert_eq!(out.committed, vec![dest.join("a-2.txt")]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_source_reports_progress_and_commits() {
        let root = tmpdir();
        let src = root.join("tree");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"aaaa").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"bb").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let progress = Progress::new();
        let staging = root.join("staging");
        let r = copy_source(&src, &dest, TransferOpts::default(), &staging, &progress);
        assert!(matches!(r, LeafResult::Done { .. }), "unexpected: {r:?}");
        assert_eq!(progress.items(), 2);
        assert_eq!(progress.bytes(), 6);
        assert!(dest.join("tree/sub/b.txt").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    fn home_scratch() -> Option<PathBuf> {
        let base = std::env::var("HOME")
            .ok()
            .map(PathBuf::from)?
            .join(".cache/drake-optest");
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = base.join(format!("{}-{}", std::process::id(), n));
        std::fs::create_dir_all(&p).ok()?;
        Some(p)
    }

    #[test]
    fn overwrite_copy_reflink_undo_restores_it() {
        let Some(root) = home_scratch() else { return };
        let src = root.join("src.txt");
        std::fs::write(&src, b"NEW").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let victim = dest.join("src.txt");
        std::fs::write(&victim, b"ORIGINAL").unwrap();
        let staging = root.join("staging");

        let opts = TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        };
        let progress = Progress::new();
        let r = copy_source(&src, &dest, opts, &staging, &progress);
        let provenance = match r {
            LeafResult::Done { provenance, .. } => provenance,
            other => panic!("expected Done, got {other:?}"),
        };
        assert!(
            matches!(provenance, crate::ops::edit::Provenance::Replaced { .. }),
            "reflink overwrite must record Replaced, got {provenance:?}"
        );
        let leaf = crate::ops::edit::Leaf {
            src,
            dst: victim.clone(),
            provenance,
        };
        crate::ops::edit::rollback_job(
            crate::ops::edit::JobKind::Copy,
            std::slice::from_ref(&leaf),
            &staging,
        )
        .unwrap();
        assert!(victim.exists(), "victim path must exist after undo");
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"ORIGINAL",
            "undo restored prior bytes"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn overwrite_copy_onto_itself_keeps_both_and_source() {
        let root = tmpdir();
        let src = root.join("self.txt");
        std::fs::write(&src, b"ONLY").unwrap();
        let staging = root.join("staging");
        let opts = TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        };
        let progress = Progress::new();
        match copy_source(&src, &root, opts, &staging, &progress) {
            LeafResult::Done { dst, .. } => {
                assert_ne!(dst, src, "a copy onto itself lands beside it");
                assert_eq!(std::fs::read(&dst).unwrap(), b"ONLY");
            }
            other => panic!("expected Done, got {other:?}"),
        }
        assert_eq!(std::fs::read(&src).unwrap(), b"ONLY", "source untouched");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn overwrite_copy_folder_onto_file_replaces_and_undo_restores() {
        let root = tmpdir();
        let src = root.join("thing");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/inner.txt"), b"IN").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let victim = dest.join("thing");
        std::fs::write(&victim, b"A FILE").unwrap();
        let staging = root.join("staging");
        let opts = TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        };
        let progress = Progress::new();
        let leaf = match copy_source(&src, &dest, opts, &staging, &progress) {
            LeafResult::Done { dst, provenance } => {
                assert_eq!(dst, victim);
                assert_eq!(std::fs::read(victim.join("sub/inner.txt")).unwrap(), b"IN");
                assert!(
                    matches!(provenance, crate::ops::edit::Provenance::Replaced { .. }),
                    "{provenance:?}"
                );
                crate::ops::edit::Leaf {
                    src: src.clone(),
                    dst,
                    provenance,
                }
            }
            other => panic!("expected Done, got {other:?}"),
        };
        crate::ops::edit::rollback_job(
            crate::ops::edit::JobKind::Copy,
            std::slice::from_ref(&leaf),
            &staging,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"A FILE",
            "undo put the file back"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn overwrite_merge_replaces_a_nested_file_with_a_folder_and_undo_restores() {
        let root = tmpdir();
        let src = root.join("tree");
        std::fs::create_dir_all(src.join("x")).unwrap();
        std::fs::write(src.join("x/f.txt"), b"F").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(dest.join("tree")).unwrap();
        std::fs::write(dest.join("tree/x"), b"WAS A FILE").unwrap();
        let staging = root.join("staging");
        let opts = TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        };
        let progress = Progress::new();
        let leaf = match copy_source(&src, &dest, opts, &staging, &progress) {
            LeafResult::Done { dst, provenance } => {
                assert_eq!(std::fs::read(dest.join("tree/x/f.txt")).unwrap(), b"F");
                crate::ops::edit::Leaf {
                    src: src.clone(),
                    dst,
                    provenance,
                }
            }
            other => panic!("expected Done, got {other:?}"),
        };
        crate::ops::edit::rollback_job(
            crate::ops::edit::JobKind::Copy,
            std::slice::from_ref(&leaf),
            &staging,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(dest.join("tree/x")).unwrap(),
            b"WAS A FILE",
            "undo put the nested file back"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn overwrite_move_onto_itself_fails_and_keeps_source() {
        let root = tmpdir();
        let src = root.join("self.txt");
        std::fs::write(&src, b"ONLY").unwrap();
        let staging = root.join("staging");
        let opts = TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        };
        let progress = Progress::new();
        match move_source(&src, &root, opts, &staging, &progress) {
            LeafResult::Failed { message, .. } => {
                assert!(message.contains("already in that folder"), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(std::fs::read(&src).unwrap(), b"ONLY", "source untouched");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn overwrite_copy_stages_victim_and_undo_restores_it() {
        let root = tmpdir();
        let src = root.join("src.txt");
        std::fs::write(&src, b"NEW").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let victim = dest.join("src.txt");
        std::fs::write(&victim, b"ORIGINAL").unwrap();
        let staging = root.join("staging");

        let opts = TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        };
        let progress = Progress::new();
        let r = copy_source(&src, &dest, opts, &staging, &progress);

        let provenance = match r {
            LeafResult::Done { dst, provenance } => {
                assert_eq!(dst, victim);
                assert_eq!(
                    std::fs::read(&victim).unwrap(),
                    b"NEW",
                    "copy overwrote victim"
                );
                provenance
            }
            other => panic!("expected Done, got {other:?}"),
        };
        let leaf = match &provenance {
            crate::ops::edit::Provenance::Replaced { .. } => crate::ops::edit::Leaf {
                src: src.clone(),
                dst: victim.clone(),
                provenance: provenance.clone(),
            },
            other => panic!("expected Replaced provenance, got {other:?}"),
        };

        crate::ops::edit::rollback_job(
            crate::ops::edit::JobKind::Copy,
            std::slice::from_ref(&leaf),
            &staging,
        )
        .unwrap();
        assert!(victim.exists(), "victim path must exist after undo");
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"ORIGINAL",
            "undo restored prior bytes"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_source_cancelled_leaves_no_partial_dest() {
        let root = tmpdir();
        let src = root.join("tree");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let progress = Progress::new();
        progress.request_cancel();
        let staging = root.join("staging");
        let r = copy_source(&src, &dest, TransferOpts::default(), &staging, &progress);
        assert!(
            matches!(r, LeafResult::Cancelled { .. }),
            "unexpected: {r:?}"
        );
        assert!(
            !dest.join("tree").exists(),
            "cancelled copy must leave no partial tree"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn journaled_copy_lands_under_real_names_without_part_files() {
        let root = tmpdir();
        crate::ops::recovery::set_jobs_base_for_test(root.join("data"));
        let src = root.join("tree");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"A").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"B").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let log = crate::ops::recovery::RecoveryLog::begin(
            uuid::Uuid::new_v4(),
            drake_core::command::JobKind::Copy,
        );
        log.ensure_ready().unwrap();
        let staging = log.staging_dir();
        let log = std::cell::RefCell::new(log);
        let r = copy_source_journaled(
            &src,
            &dest,
            TransferOpts::default(),
            &staging,
            &Progress::new(),
            &log,
        );
        assert!(matches!(r, LeafResult::Done { .. }), "unexpected: {r:?}");
        assert_eq!(std::fs::read(dest.join("tree/a.txt")).unwrap(), b"A");
        assert_eq!(std::fs::read(dest.join("tree/sub/b.txt")).unwrap(), b"B");
        for dir in [dest.join("tree"), dest.join("tree/sub")] {
            let names: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();
            assert!(
                names
                    .iter()
                    .all(|n| !n.to_string_lossy().ends_with(".part")),
                "{names:?}"
            );
        }
        drop(log);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn part_path_is_hidden_job_tagged_and_within_name_max() {
        let id = "0b7f6c1e-8d6a-4a7e-9a39-2f1f0c1d2e3f";
        let short = part_path(Path::new("/d/big.bin"), id);
        assert_eq!(
            short,
            Path::new("/d/.big.bin.drake-0b7f6c1e-8d6a-4a7e-9a39-2f1f0c1d2e3f.part")
        );
        let long = part_path(&Path::new("/d").join("x".repeat(250)), id);
        let name = long.file_name().unwrap().len();
        assert!(name <= 255, "{name}");
        assert_eq!(long, part_path(&Path::new("/d").join("x".repeat(250)), id));
    }

    #[test]
    fn overwrite_merges_directory_and_replaces_files() {
        let root = tmpdir();
        let src = root.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("keep.txt"), b"new").unwrap();
        std::fs::write(src.join("sub/x"), b"srcx").unwrap();

        let dest = root.join("dest");
        std::fs::create_dir_all(dest.join("src/sub")).unwrap();
        std::fs::write(dest.join("src/keep.txt"), b"old").unwrap();
        std::fs::write(dest.join("src/other.txt"), b"keepme").unwrap();

        let opts = TransferOpts {
            allow_overwrite: true,
            ..TransferOpts::default()
        };
        let out = copy(std::slice::from_ref(&src), &dest, opts);
        assert!(out.ok(), "overwrite copy failed: {:?}", out.error);

        assert_eq!(std::fs::read(dest.join("src/keep.txt")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(dest.join("src/other.txt")).unwrap(),
            b"keepme"
        );
        assert_eq!(std::fs::read(dest.join("src/sub/x")).unwrap(), b"srcx");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cleanup_of_failed_merge_deletes_only_created_and_restores_victims() {
        let root = tmpdir();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let victim = dest.join("keep.txt");
        let sibling = dest.join("other.txt");
        std::fs::write(&victim, b"old").unwrap();
        std::fs::write(&sibling, b"keepme").unwrap();

        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let staged =
            crate::ops::staging::stage_victim(&staging, &victim, crate::ops::staging::slot_name(0))
                .expect("stage victim");
        std::fs::write(&victim, b"new").unwrap();
        let created = dest.join("added.txt");
        std::fs::write(&created, b"fresh").unwrap();

        let progress = Progress::new();
        let ctx = StagingCtx::new(&staging, &progress);
        let prov = ProvWalk {
            staging: Some(&ctx),
            created: vec![created.clone(), victim.clone()],
            overwritten: vec![staged],
            top_level_merged: false,
        };
        cleanup_provenance(&prov).unwrap();

        assert!(
            !created.exists(),
            "cleanup must delete only what the op created"
        );
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"old",
            "displaced victim's prior bytes must be restored"
        );
        assert_eq!(
            std::fs::read(&sibling).unwrap(),
            b"keepme",
            "an untouched merge-target sibling must survive cleanup"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn find_conflicts_reports_only_existing_dsts() {
        let root = tmpdir();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let dest = root.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("a.txt"), b"existing").unwrap();

        let clashes = find_conflicts(&[a.clone(), b.clone()], &dest);
        assert_eq!(clashes, vec![a]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn scan_counts_bytes_and_items() {
        let root = tmpdir();
        let tree = root.join("t");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join("a"), b"aaaa").unwrap();
        std::fs::write(tree.join("sub/b"), b"bb").unwrap();
        let p = Progress::new();
        scan(&[tree], &p);
        assert!(p.scan_done());
        assert_eq!(p.total_items(), 2);
        assert_eq!(p.total_bytes(), 6);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rmdir_refuses_nonempty() {
        let root = tmpdir();
        let d = root.join("d");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("child"), b"x").unwrap();
        assert!(!rmdir(&d).ok(), "rmdir removed a non-empty directory");
        assert!(d.exists());
        std::fs::remove_dir_all(&root).ok();
    }
}
