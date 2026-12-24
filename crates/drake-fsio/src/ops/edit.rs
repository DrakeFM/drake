use std::cell::Cell;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{fs, io};

use super::staging::{self, StagedRef};
use super::transfer::{self, TransferOpts};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provenance {
    Created,
    Replaced {
        staged: StagedRef,
    },
    Merged {
        staged: Vec<StagedRef>,
        added: Vec<PathBuf>,
    },
    Cleanup {
        staged: Vec<StagedRef>,
        added: Vec<PathBuf>,
    },
    PartialMove {
        staged: Vec<StagedRef>,
        added: Vec<PathBuf>,
        deleted: Vec<PathBuf>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leaf {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub provenance: Provenance,
}

impl Leaf {
    pub fn created(src: PathBuf, dst: PathBuf) -> Self {
        Self {
            src,
            dst,
            provenance: Provenance::Created,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrashRef {
    pub src: PathBuf,
    pub info: PathBuf,
    pub payload: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

#[derive(Debug, Clone)]
pub enum FileEdit {
    Rename {
        dir: PathBuf,
        old: OsString,
        new: OsString,
    },
    Trash {
        src: PathBuf,
    },
    TrashBatch {
        srcs: Vec<PathBuf>,
    },
    TrashExact {
        entries: Vec<TrashRef>,
    },
    Job {
        kind: JobKind,
        leaves: Vec<Leaf>,
        staging: PathBuf,
        shelf: Vec<PathBuf>,
    },
    MkDir {
        path: PathBuf,
        created: Cell<bool>,
    },
    Touch {
        path: PathBuf,
        created: Cell<bool>,
    },
    Symlink {
        target: PathBuf,
        link_path: PathBuf,
        created: Cell<bool>,
    },
    Hardlink {
        target: PathBuf,
        link_path: PathBuf,
        created: Cell<bool>,
    },
    PastedBytes {
        path: PathBuf,
        data: std::sync::Arc<Vec<u8>>,
        created: Cell<bool>,
    },
    /// The symbolic link `dir/old_name` → `old_target` became
    /// `dir/new_name` → `new_target` (either may be unchanged, not both).
    LinkReplaced {
        dir: PathBuf,
        old_name: OsString,
        old_target: PathBuf,
        new_name: OsString,
        new_target: PathBuf,
    },
}

impl std::fmt::Display for FileEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Debug quoting keeps leading/trailing whitespace in renamed names visible.
            #[allow(clippy::unnecessary_debug_formatting)]
            FileEdit::Rename { dir, old, new } => {
                write!(f, "rename {:?} → {:?} in {}", old, new, dir.display())
            }
            FileEdit::Trash { src } => write!(f, "trash {}", src.display()),
            FileEdit::TrashExact { entries } => write!(f, "trash {} item(s)", entries.len()),
            FileEdit::TrashBatch { srcs } => match srcs.split_first() {
                Some((first, [])) => write!(f, "trash {}", first.display()),
                Some((first, rest)) => {
                    write!(f, "trash {} (+{} more)", first.display(), rest.len())
                }
                None => write!(f, "trash (nothing)"),
            },
            FileEdit::Job { kind, leaves, .. } => {
                let verb = match kind {
                    JobKind::Copy => "copy",
                    JobKind::Move => "move",
                };
                match leaves.split_first() {
                    Some((first, [])) => {
                        write!(
                            f,
                            "{verb} {} → {}",
                            first.src.display(),
                            first.dst.display()
                        )
                    }
                    Some((first, rest)) => write!(
                        f,
                        "{verb} {} → {} (+{} more)",
                        first.src.display(),
                        first.dst.display(),
                        rest.len()
                    ),
                    None => write!(f, "{verb} (nothing)"),
                }
            }
            FileEdit::MkDir { path, .. } => write!(f, "mkdir {}", path.display()),
            FileEdit::Touch { path, .. } => write!(f, "touch {}", path.display()),
            FileEdit::Symlink {
                target, link_path, ..
            } => {
                write!(f, "symlink {} → {}", link_path.display(), target.display())
            }
            FileEdit::Hardlink {
                target, link_path, ..
            } => {
                write!(f, "hardlink {} → {}", link_path.display(), target.display())
            }
            FileEdit::PastedBytes { path, data, .. } => {
                write!(f, "paste {} bytes → {}", data.len(), path.display())
            }
            // Debug quoting keeps leading/trailing whitespace in names visible.
            #[allow(clippy::unnecessary_debug_formatting)]
            FileEdit::LinkReplaced {
                dir,
                old_name,
                new_name,
                new_target,
                ..
            } => write!(
                f,
                "edit link {:?} → {:?} ({}) in {}",
                old_name,
                new_name,
                new_target.display(),
                dir.display()
            ),
        }
    }
}

impl crate::ops::undo::Edit for FileEdit {
    type Target = ();
    type Output = io::Result<()>;

    fn edit(&mut self, (): &mut ()) -> io::Result<()> {
        let r = self.apply();
        if let Err(e) = &r {
            tracing::warn!("{}: {e}", self);
        }
        r
    }

    fn undo(&mut self, (): &mut ()) -> io::Result<()> {
        let r = self.revert();
        if let Err(e) = &r {
            tracing::warn!("undo {}: {e}", self);
        }
        r
    }
}

impl FileEdit {
    pub fn lock_paths(&self) -> Vec<PathBuf> {
        match self {
            Self::Rename { dir, old, new } => vec![dir.join(old), dir.join(new)],
            Self::Trash { src } => vec![src.clone()],
            Self::TrashBatch { srcs } => srcs.clone(),
            Self::TrashExact { entries } => entries
                .iter()
                .flat_map(|e| [e.src.clone(), e.info.clone(), e.payload.clone()])
                .collect(),
            Self::Job {
                leaves, staging, ..
            } => leaves
                .iter()
                .flat_map(|l| [l.src.clone(), l.dst.clone()])
                .chain(std::iter::once(staging.clone()))
                .collect(),
            Self::MkDir { path, .. }
            | Self::Touch { path, .. }
            | Self::PastedBytes { path, .. } => vec![path.clone()],
            Self::Symlink { link_path, .. } => vec![link_path.clone()],
            Self::Hardlink {
                target, link_path, ..
            } => vec![target.clone(), link_path.clone()],
            Self::LinkReplaced {
                dir,
                old_name,
                new_name,
                ..
            } => {
                let mut paths = vec![dir.join(old_name)];
                if new_name != old_name {
                    paths.push(dir.join(new_name));
                }
                paths
            }
        }
    }

    /// The paths an undo or redo of this edit reads and writes. A copy's
    /// reversal only reads its sources; an undo that moves copies to the
    /// trash claims no trash path, as its trash entry's name is unique by
    /// exclusive creation.
    pub fn claims(&self) -> Vec<crate::write_lock::Claim> {
        use crate::write_lock::Claim;
        match self {
            Self::Job {
                kind: JobKind::Copy,
                leaves,
                staging,
                ..
            } => leaves
                .iter()
                .flat_map(|l| [Claim::read(&l.src), Claim::write(&l.dst)])
                .chain(std::iter::once(Claim::write(staging)))
                .collect(),
            Self::Hardlink {
                target, link_path, ..
            } => vec![Claim::write(link_path), Claim::read(target)],
            _ => self.lock_paths().into_iter().map(Claim::write).collect(),
        }
    }

    /// Replaces the link from `forward`'s old state to its new one, or back.
    fn replace_link(&self, forward: bool) -> io::Result<()> {
        let Self::LinkReplaced {
            dir,
            old_name,
            old_target,
            new_name,
            new_target,
        } = self
        else {
            return Err(io::Error::other("not a link edit"));
        };
        let swap = if forward {
            super::link_edit::LinkSwap {
                dir,
                from: old_name,
                from_target: old_target,
                to: new_name,
                to_target: new_target,
            }
        } else {
            super::link_edit::LinkSwap {
                dir,
                from: new_name,
                from_target: new_target,
                to: old_name,
                to_target: old_target,
            }
        };
        if super::reversal::active() {
            // Inside the reversal's step: the temporary link carries the
            // reversal's id and is journaled before it exists, so recovery
            // removes it.
            let tag = super::reversal::part_id()
                .ok_or_else(|| io::Error::other("link edit outside a reversal step"))?;
            super::link_edit::replace_link(&swap, &tag, super::reversal::intend_part)
        } else {
            super::link_edit::replace_link(&swap, &uuid::Uuid::new_v4().to_string(), |_| Ok(()))
        }
    }

    fn apply(&self) -> io::Result<()> {
        if super::reversal::active() {
            match self {
                Self::Job { .. }
                | Self::Trash { .. }
                | Self::TrashBatch { .. }
                | Self::TrashExact { .. } => (),
                Self::Rename { dir, old, new } => {
                    let from = dir.join(old);
                    let to = dir.join(new);
                    if !exists(&from) && exists(&to) {
                        return Ok(());
                    }
                    return super::reversal::move_step(&from, &to);
                }
                Self::Hardlink { link_path, .. } => {
                    return super::reversal::io_step(vec![link_path.clone()], || {
                        self.apply_unjournaled()
                    })
                }
                _ => {
                    return super::reversal::io_step(self.lock_paths(), || self.apply_unjournaled())
                }
            }
        }
        self.apply_unjournaled()
    }

    fn apply_unjournaled(&self) -> io::Result<()> {
        match self {
            FileEdit::Rename { dir, old, new } => {
                let from = dir.join(old);
                let to = dir.join(new);
                if !exists(&from) && exists(&to) {
                    return Ok(());
                }
                outcome_to_io(transfer::rename(&from, new))
            }
            FileEdit::Trash { src } => {
                if !exists(src) {
                    return Ok(());
                }
                outcome_to_io(transfer::trash(std::slice::from_ref(src)))
            }
            FileEdit::TrashBatch { srcs } => apply_trash_batch(srcs),
            FileEdit::TrashExact { entries } => {
                apply_trash_batch(&entries.iter().map(|e| e.src.clone()).collect::<Vec<_>>())
            }
            FileEdit::Job {
                kind,
                leaves,
                staging,
                ..
            } => apply_job(*kind, leaves, staging),
            FileEdit::MkDir { path, created } => {
                if is_dir(path) {
                    return Ok(());
                }
                let r = outcome_to_io(transfer::mkdir(path));
                if r.is_ok() {
                    created.set(true);
                }
                r
            }
            FileEdit::Touch { path, created } => {
                if exists(path) {
                    return Ok(());
                }
                let r = outcome_to_io(transfer::touch(path));
                if r.is_ok() {
                    created.set(true);
                }
                r
            }
            FileEdit::Symlink {
                target,
                link_path,
                created,
            } => {
                if exists(link_path) {
                    return Ok(());
                }
                let r = outcome_to_io(transfer::symlink(target, link_path));
                if r.is_ok() {
                    created.set(true);
                }
                r
            }
            FileEdit::Hardlink {
                target,
                link_path,
                created,
            } => {
                if exists(link_path) {
                    return Ok(());
                }
                let r = outcome_to_io(transfer::hardlink(target, link_path));
                if r.is_ok() {
                    created.set(true);
                }
                r
            }
            FileEdit::PastedBytes {
                path,
                data,
                created,
            } => {
                if exists(path) {
                    return Ok(());
                }
                let r = transfer::write_bytes(path, data.as_ref());
                if r.is_ok() {
                    created.set(true);
                }
                r
            }
            FileEdit::LinkReplaced { .. } => self.replace_link(true),
        }
    }

    fn revert(&self) -> io::Result<()> {
        if super::reversal::active() {
            match self {
                Self::MkDir { created, .. }
                | Self::Touch { created, .. }
                | Self::PastedBytes { created, .. }
                | Self::Symlink { created, .. }
                | Self::Hardlink { created, .. }
                    if !created.get() =>
                {
                    return Ok(())
                }
                _ => (),
            }
            match self {
                Self::Job { .. }
                | Self::Trash { .. }
                | Self::TrashBatch { .. }
                | Self::TrashExact { .. } => (),
                Self::Rename { dir, old, new } => {
                    let from = dir.join(new);
                    let to = dir.join(old);
                    if !exists(&from) && exists(&to) {
                        return Ok(());
                    }
                    return super::reversal::move_step(&from, &to);
                }
                Self::Hardlink {
                    target, link_path, ..
                } => {
                    match fs::symlink_metadata(link_path) {
                        Ok(m) if m.is_dir() => {
                            return Err(io::Error::other(
                                "created link changed type; reversal refused",
                            ))
                        }
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                        _ => (),
                    }
                    return super::reversal::io_step_link(
                        vec![link_path.clone()],
                        Some(&(link_path.clone(), target.clone())),
                        || self.revert_unjournaled(),
                    );
                }
                Self::Touch { path, .. } | Self::PastedBytes { path, .. } => {
                    match fs::symlink_metadata(path) {
                        Ok(m) if !m.is_file() => {
                            return Err(io::Error::other(
                                "created file changed type; reversal refused",
                            ))
                        }
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                        _ => (),
                    }
                    return super::reversal::io_step(self.lock_paths(), || {
                        self.revert_unjournaled()
                    });
                }
                Self::Symlink { link_path, .. } => {
                    match fs::symlink_metadata(link_path) {
                        Ok(m) if !m.file_type().is_symlink() => {
                            return Err(io::Error::other(
                                "created link changed type; reversal refused",
                            ))
                        }
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                        _ => (),
                    }
                    return super::reversal::io_step(self.lock_paths(), || {
                        self.revert_unjournaled()
                    });
                }
                Self::MkDir { .. } | Self::LinkReplaced { .. } => {
                    return super::reversal::io_step(self.lock_paths(), || {
                        self.revert_unjournaled()
                    })
                }
            }
        }
        self.revert_unjournaled()
    }

    fn revert_unjournaled(&self) -> io::Result<()> {
        match self {
            FileEdit::Rename { dir, old, new } => {
                let from = dir.join(new);
                let to = dir.join(old);
                if !exists(&from) && exists(&to) {
                    return Ok(());
                }
                outcome_to_io(transfer::rename(&from, old))
            }
            FileEdit::Trash { src } => {
                if exists(src) {
                    return Ok(());
                }
                restore_from_trash(src)
            }
            FileEdit::TrashBatch { srcs } => revert_trash_batch(srcs),
            FileEdit::TrashExact { entries } if super::reversal::active() => {
                revert_trash_grouped(&entries.iter().map(TrashOp::Exact).collect::<Vec<_>>())
            }
            FileEdit::TrashExact { entries } => {
                let mut first = None;
                for e in ancestors_first(entries, |e| &e.src) {
                    if let Err(e) = super::reversal::checkpoint() {
                        first.get_or_insert(e);
                        break;
                    }
                    if !exists(&e.src) {
                        if let Err(error) = restore_exact_trash(e) {
                            super::reversal::note_failure();
                            first.get_or_insert(error);
                        }
                    }
                }
                finish(first)
            }
            FileEdit::Job {
                kind,
                leaves,
                staging,
                ..
            } => revert_job(*kind, leaves, staging),
            FileEdit::MkDir { path, created } => {
                if !created.get() || !exists(path) {
                    return Ok(());
                }
                outcome_to_io(transfer::rmdir(path))
            }
            FileEdit::Touch { path, created } | FileEdit::PastedBytes { path, created, .. } => {
                if !created.get() || !exists(path) {
                    return Ok(());
                }
                remove_created_entry(path)
            }
            FileEdit::Symlink {
                link_path, created, ..
            }
            | FileEdit::Hardlink {
                link_path, created, ..
            } => {
                if !created.get() || !exists(link_path) {
                    return Ok(());
                }
                remove_created_entry(link_path)
            }
            FileEdit::LinkReplaced { .. } => self.replace_link(false),
        }
    }
}

/// Removes the one non-directory entry an edit created. `remove_file` fails with
/// `EISDIR` on a directory, so a tree that took the entry's place is never deleted,
/// whatever changed between a caller's type check and this call.
fn remove_created_entry(path: &Path) -> io::Result<()> {
    fs::remove_file(path)?;
    super::durability::sync_parent(path)
}

fn apply_job(kind: JobKind, leaves: &[Leaf], staging: &Path) -> io::Result<()> {
    let opts = TransferOpts {
        allow_overwrite: true,
        ..TransferOpts::default()
    };
    let mut first_err: Option<io::Error> = None;
    for leaf in leaves {
        if let Err(e) = super::reversal::checkpoint() {
            first_err.get_or_insert(e);
            break;
        }
        if let Err(e) = fs::symlink_metadata(&leaf.src) {
            if kind == JobKind::Move && exists(&leaf.dst) {
                continue;
            }
            super::reversal::note_failure();
            first_err.get_or_insert(e);
            continue;
        }
        let restaged = match restage_for_redo(staging, &leaf.provenance) {
            Ok(restaged) => restaged,
            Err(e) => {
                super::reversal::note_failure();
                first_err.get_or_insert_with(|| io::Error::other(e));
                continue;
            }
        };
        let created = matches!(leaf.provenance, Provenance::Created);
        let res = match kind {
            JobKind::Copy => {
                if created && exists(&leaf.dst) {
                    Ok(())
                } else {
                    copy_one(&leaf.src, &leaf.dst, opts)
                }
            }
            JobKind::Move => {
                if created && !exists(&leaf.src) && exists(&leaf.dst) {
                    Ok(())
                } else {
                    move_one(&leaf.src, &leaf.dst, opts)
                }
            }
        };
        if let Err(msg) = res {
            let mut message = msg;
            for s in &restaged {
                if let Err(e) = staging::restore_victim(staging, s, &s.victim) {
                    let _ = write!(message, "; backup retained: {e}");
                }
            }
            first_err.get_or_insert_with(|| classify_leaf_err(message, &leaf.src));
        }
    }
    finish(first_err)
}

fn restage_for_redo(staging: &Path, prov: &Provenance) -> Result<Vec<StagedRef>, String> {
    let victims = match prov {
        Provenance::Created => &[][..],
        Provenance::Replaced { staged } => std::slice::from_ref(staged),
        Provenance::Merged { staged, .. } => staged.as_slice(),
        Provenance::Cleanup { .. } | Provenance::PartialMove { .. } => {
            return Err("an unfinished transfer cannot be redone".into())
        }
    };
    let mut parked: Vec<StagedRef> = Vec::new();
    for s in victims {
        if staging::staged_blob_present_checked(staging, s)? {
            continue;
        }
        if let Err(failure) = staging::stage_victim(staging, &s.victim, s.slot.clone()) {
            let mut error = failure.message;
            if let Some(retained) = failure.retained {
                parked.push(retained);
            }
            for previous in parked.iter().rev() {
                if let Err(e) = staging::restore_victim(staging, previous, &previous.victim) {
                    let _ = write!(error, "; rollback: {e}");
                }
            }
            return Err(error);
        }
        parked.push(s.clone());
    }
    Ok(parked)
}

fn revert_job(kind: JobKind, leaves: &[Leaf], staging: &Path) -> io::Result<()> {
    let mut first_err: Option<io::Error> = None;
    for leaf in leaves {
        if let Err(e) = super::reversal::checkpoint() {
            first_err.get_or_insert(e);
            break;
        }
        let res: Result<(), String> = match &leaf.provenance {
            Provenance::Created => revert_created(kind, leaf),
            Provenance::Replaced { staged } => revert_replaced(staging, kind, leaf, staged),
            Provenance::Merged { staged, added } => {
                revert_merged(staging, kind, leaf, staged, added)
            }
            Provenance::Cleanup { staged, added } => {
                transfer::cleanup_recorded(staged, added, staging)
            }
            Provenance::PartialMove {
                staged,
                added,
                deleted,
            } => revert_partial_move(leaf, staged, added, deleted, staging),
        };
        if let Err(msg) = res {
            first_err.get_or_insert_with(|| classify_leaf_err(msg, &leaf.dst));
        }
    }
    finish(first_err)
}

fn revert_created(kind: JobKind, leaf: &Leaf) -> Result<(), String> {
    let opts = TransferOpts::default();
    match kind {
        JobKind::Copy => {
            if exists(&leaf.dst) {
                trash_or_delete(&leaf.src, &leaf.dst)
            } else {
                crate::ops::durability::sync_existing_parent(&leaf.dst).map_err(|e| e.to_string())
            }
        }
        JobKind::Move => {
            if exists(&leaf.src) && !exists(&leaf.dst) {
                crate::ops::durability::sync_tree(&leaf.src).map_err(|e| e.to_string())?;
                crate::ops::durability::sync_existing_parent(&leaf.dst).map_err(|e| e.to_string())
            } else {
                move_one(&leaf.dst, &leaf.src, opts)
            }
        }
    }
}

fn revert_replaced(
    staging: &Path,
    kind: JobKind,
    leaf: &Leaf,
    staged: &StagedRef,
) -> Result<(), String> {
    if !staging::staged_blob_present_checked(staging, staged)? {
        if exists(&leaf.dst) {
            crate::ops::durability::sync_tree(&leaf.dst).map_err(|e| e.to_string())?;
        }
        crate::ops::durability::sync_existing_parent(&staged.blob_path(staging))
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    clear_dst(kind, leaf)?;
    staging::restore_victim(staging, staged, &leaf.dst)
}

fn clear_dst(kind: JobKind, leaf: &Leaf) -> Result<(), String> {
    let opts = TransferOpts::default();
    match kind {
        JobKind::Copy => {
            if exists(&leaf.dst) {
                trash_or_delete(&leaf.src, &leaf.dst)
            } else {
                crate::ops::durability::sync_existing_parent(&leaf.dst).map_err(|e| e.to_string())
            }
        }
        JobKind::Move => {
            if exists(&leaf.dst) {
                move_one(&leaf.dst, &leaf.src, opts)
            } else {
                if exists(&leaf.src) {
                    crate::ops::durability::sync_tree(&leaf.src).map_err(|e| e.to_string())?;
                }
                crate::ops::durability::sync_existing_parent(&leaf.dst).map_err(|e| e.to_string())
            }
        }
    }
}

fn revert_merged(
    staging: &Path,
    kind: JobKind,
    leaf: &Leaf,
    staged: &[StagedRef],
    added: &[PathBuf],
) -> Result<(), String> {
    for s in staged {
        if !staging::staged_blob_present_checked(staging, s)? {
            if exists(&s.victim) {
                crate::ops::durability::sync_tree(&s.victim).map_err(|e| e.to_string())?;
            }
            crate::ops::durability::sync_existing_parent(&s.blob_path(staging))
                .map_err(|e| e.to_string())?;
            continue;
        }
        if exists(&s.victim) {
            match kind {
                JobKind::Copy => trash_or_delete(&source_child(leaf, &s.victim)?, &s.victim)?,
                JobKind::Move => move_child_back(leaf, &s.victim)?,
            }
        }
        staging::restore_victim(staging, s, &s.victim)?;
    }

    // Child-first: move files back, recreate directories, then remove only the
    // emptied destination directories. Renaming the parent after its children
    // would collide with the parent we just recreated.
    for path in added.iter().rev() {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            Err(e) => return Err(e.to_string()),
        };
        if meta.is_dir() {
            if kind == JobKind::Move {
                ensure_source_dir(&source_child(leaf, path)?)?;
            }
            transfer::remove_owned_entry(path)?;
        } else {
            match kind {
                JobKind::Copy => trash_or_delete(&source_child(leaf, path)?, path)?,
                JobKind::Move => move_child_back(leaf, path)?,
            }
        }
    }
    if kind == JobKind::Move {
        ensure_source_dir(&leaf.src)?;
    }
    Ok(())
}

fn revert_partial_move(
    leaf: &Leaf,
    staged: &[StagedRef],
    added: &[PathBuf],
    deleted: &[PathBuf],
    staging: &Path,
) -> Result<(), String> {
    for src in deleted.iter().rev() {
        let rel = src
            .strip_prefix(&leaf.src)
            .map_err(|_| format!("invalid deleted source path: {}", src.display()))?;
        let dst = if rel.as_os_str().is_empty() {
            leaf.dst.clone()
        } else {
            leaf.dst.join(rel)
        };
        let src_meta = fs::symlink_metadata(src);
        let dst_meta = fs::symlink_metadata(&dst);
        if dst_meta.as_ref().is_ok_and(std::fs::Metadata::is_dir) {
            if src_meta.as_ref().is_ok_and(std::fs::Metadata::is_dir) {
                ensure_source_dir(src)?;
                continue;
            }
            if src_meta.is_ok() {
                return Err(format!("source conflict: {}", src.display()));
            }
            ensure_source_dir(src)?;
        } else if dst_meta.is_ok() {
            if src_meta.is_ok() {
                return Err(format!("source conflict: {}", src.display()));
            }
            if let Some(parent) = src.parent() {
                ensure_source_dir(parent)?;
            }
            move_one(&dst, src, TransferOpts::default())?;
        } else {
            if let Err(e) = dst_meta {
                if e.kind() != io::ErrorKind::NotFound {
                    return Err(format!(
                        "inspect recovery destination {}: {e}",
                        dst.display()
                    ));
                }
            }
            match src_meta {
                Ok(_) => {
                    crate::ops::durability::sync_tree(src).map_err(|e| e.to_string())?;
                    crate::ops::durability::sync_existing_parent(&dst)
                        .map_err(|e| e.to_string())?;
                }
                Err(e) => return Err(format!("cannot recover source {}: {e}", src.display())),
            }
        }
    }
    transfer::cleanup_recorded(staged, added, staging)
}

fn source_child(leaf: &Leaf, path: &Path) -> Result<PathBuf, String> {
    let rel = path.strip_prefix(&leaf.dst).map_err(|_| {
        format!(
            "invalid move provenance: {} is outside {}",
            path.display(),
            leaf.dst.display()
        )
    })?;
    Ok(leaf.src.join(rel))
}

fn move_child_back(leaf: &Leaf, path: &Path) -> Result<(), String> {
    let src = source_child(leaf, path)?;
    if let Some(parent) = src.parent() {
        ensure_source_dir(parent)?;
    }
    move_one(path, &src, TransferOpts::default())
}

fn ensure_source_dir(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            crate::ops::durability::sync_node(path).map_err(|e| e.to_string())
        }
        Ok(_) => Err(format!("source directory conflict: {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                ensure_source_dir(parent)?;
            }
            super::reversal::string_step(vec![path.into()], || {
                fs::create_dir(path).map_err(|e| format!("create {}: {e}", path.display()))?;
                crate::ops::durability::sync_node(path).map_err(|e| e.to_string())
            })
        }
        Err(e) => Err(format!("inspect {}: {e}", path.display())),
    }
}

fn trash_or_delete(src: &Path, path: &Path) -> Result<(), String> {
    let t = transfer::trash(std::slice::from_ref(&path.to_path_buf()));
    match t.error {
        None => crate::ops::durability::sync_parent(path).map_err(|e| e.to_string()),
        Some(_) if t.no_trash => {
            tracing::debug!(path = %path.display(), "undo: no trash on this drive; deleting the copy permanently if unchanged");
            transfer::delete_unchanged_copy(src, path).inspect_err(|e| {
                tracing::info!(path = %path.display(), src = %src.display(), "undo: copy kept: {e}");
            })
        }
        Some(message) => Err(message),
    }
}

fn apply_trash_batch(srcs: &[PathBuf]) -> io::Result<()> {
    let mut first_err: Option<io::Error> = None;
    for src in srcs {
        if let Err(e) = super::reversal::checkpoint() {
            first_err.get_or_insert(e);
            break;
        }
        if !exists(src) {
            continue;
        }
        let out = transfer::trash(std::slice::from_ref(src));
        if let Some(msg) = out.error {
            first_err.get_or_insert_with(|| classify_leaf_err(msg, src));
        }
    }
    finish(first_err)
}

fn ancestors_first<T>(items: &[T], path: impl Fn(&T) -> &PathBuf) -> Vec<&T> {
    let mut sorted: Vec<&T> = items.iter().collect();
    sorted.sort_by_key(|item| path(item).components().count());
    sorted
}

fn revert_trash_batch(srcs: &[PathBuf]) -> io::Result<()> {
    if super::reversal::active() {
        return revert_trash_grouped(&srcs.iter().map(TrashOp::Search).collect::<Vec<_>>());
    }
    let mut first_err: Option<io::Error> = None;
    for src in ancestors_first(srcs, |p| p) {
        if let Err(e) = super::reversal::checkpoint() {
            first_err.get_or_insert(e);
            break;
        }
        if exists(src) {
            continue;
        }
        if let Err(e) = restore_from_trash(src) {
            super::reversal::note_failure();
            first_err.get_or_insert(e);
        }
    }
    finish(first_err)
}

const TRASH_GROUP: usize = 256;
const TRASH_GROUP_TIME: std::time::Duration = std::time::Duration::from_millis(200);

enum TrashOp<'a> {
    Exact(&'a TrashRef),
    Search(&'a PathBuf),
}

impl TrashOp<'_> {
    fn src(&self) -> &PathBuf {
        match self {
            TrashOp::Exact(e) => &e.src,
            TrashOp::Search(p) => p,
        }
    }
}

fn revert_trash_grouped(ops: &[TrashOp]) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mut sorted: Vec<&TrashOp> = ops.iter().collect();
    sorted.sort_by_key(|op| op.src().components().count());
    let progress = super::reversal::current_progress();
    if let Some(p) = &progress {
        p.set_total_items(sorted.len());
        p.set_items(0);
    }
    let mut done = 0usize;
    let mut index: Option<TrashIndex> = None;
    let mut group: Vec<(super::reversal::TrashUndo, TrashRef)> = Vec::new();
    let mut group_dev = None;
    let mut started = std::time::Instant::now();
    let mut first_err: Option<io::Error> = None;

    let flush = |group: &mut Vec<(super::reversal::TrashUndo, TrashRef)>,
                 done: &mut usize|
     -> io::Result<()> {
        if group.is_empty() {
            return Ok(());
        }
        let items: Vec<super::reversal::TrashUndo> = group
            .iter()
            .map(|(u, _)| super::reversal::TrashUndo {
                payload: u.payload.clone(),
                target: u.target.clone(),
                info: u.info.clone(),
            })
            .collect();
        let results = super::reversal::restore_trash_group(&items);
        let mut first = None;
        match results {
            Ok(results) => {
                for ((_, r), result) in group.iter().zip(results) {
                    match result {
                        super::reversal::TrashUndone::Moved => *done += 1,
                        super::reversal::TrashUndone::Refused => match restore_exact_trash(r) {
                            Ok(()) => *done += 1,
                            Err(e) => {
                                super::reversal::note_failure();
                                first.get_or_insert(e);
                            }
                        },
                        super::reversal::TrashUndone::NotAttempted => break,
                    }
                }
            }
            Err(e) => {
                first = Some(e);
            }
        }
        group.clear();
        if let Some(p) = &progress {
            p.set_items(*done);
        }
        match first {
            Some(e) => Err(e),
            None => Ok(()),
        }
    };

    for op in sorted {
        if let Err(e) = super::reversal::checkpoint() {
            first_err.get_or_insert(e);
            break;
        }
        let src = op.src();
        if exists(src) {
            done += 1;
            continue;
        }
        let found = match op {
            TrashOp::Exact(e) => match fs::symlink_metadata(&e.payload) {
                Ok(m) if m.dev() == e.dev && m.ino() == e.ino => Some((*e).clone()),
                Ok(_) => {
                    super::reversal::note_failure();
                    first_err.get_or_insert(io::Error::other("recorded Trash payload changed"));
                    break;
                }
                Err(err) => {
                    super::reversal::note_failure();
                    first_err.get_or_insert(err);
                    break;
                }
            },
            TrashOp::Search(p) => {
                let idx = index.get_or_insert_with(|| TrashIndex::scan(ops));
                idx.select(p)
            }
        };
        let Some(r) = found else {
            if let Err(e) = flush(&mut group, &mut done).and_then(|()| restore_from_trash(src)) {
                super::reversal::note_failure();
                first_err.get_or_insert(e);
                break;
            }
            done += 1;
            continue;
        };
        let dev = fs::symlink_metadata(&r.payload).map(|m| m.dev()).ok();
        let depends = group
            .iter()
            .any(|(u, _)| src.starts_with(&u.target) || u.target.starts_with(src));
        if !group.is_empty()
            && (depends
                || dev != group_dev
                || group.len() >= TRASH_GROUP
                || started.elapsed() >= TRASH_GROUP_TIME)
        {
            if let Err(e) = flush(&mut group, &mut done) {
                first_err.get_or_insert(e);
                break;
            }
        }
        if group.is_empty() {
            group_dev = dev;
            started = std::time::Instant::now();
        }
        group.push((
            super::reversal::TrashUndo {
                payload: r.payload.clone(),
                target: r.src.clone(),
                info: r.info.clone(),
            },
            r,
        ));
    }
    if first_err.is_none() {
        if let Err(e) = flush(&mut group, &mut done) {
            first_err = Some(e);
        }
    }
    finish(first_err)
}

struct TrashCandidate {
    info: PathBuf,
    payload: PathBuf,
    key: String,
    ordinal: usize,
    record: (u64, u64),
    payload_id: (u64, u64),
}

struct TrashIndex {
    by_origin: std::collections::HashMap<(PathBuf, PathBuf), Vec<TrashCandidate>>,
    used: std::collections::HashSet<TrashIdentityPair>,
}

const MAX_RECORD: u64 = 64 * 1024;

/// Reads a `.trashinfo` record that is a regular file of at most `MAX_RECORD`
/// bytes, with the metadata that identifies it. A symlinked or oversized record is not one this Trash wrote, and reading
/// it unbounded would let a foreign file steer a restore or exhaust memory.
fn read_trash_record(info: &Path) -> Option<(String, fs::Metadata)> {
    use std::io::Read;
    let meta = fs::symlink_metadata(info).ok()?;
    if !meta.is_file() || meta.len() > MAX_RECORD {
        return None;
    }
    let mut content = String::new();
    fs::File::open(info)
        .ok()?
        .take(MAX_RECORD + 1)
        .read_to_string(&mut content)
        .ok()?;
    (content.len() as u64 <= MAX_RECORD).then_some((content, meta))
}

impl TrashIndex {
    fn scan(ops: &[TrashOp]) -> Self {
        use std::os::unix::fs::MetadataExt;
        let mut dirs: Vec<PathBuf> = Vec::new();
        for op in ops {
            if let TrashOp::Search(p) = op {
                for d in restore_search_dirs(p) {
                    if !dirs.contains(&d) {
                        dirs.push(d);
                    }
                }
            }
        }
        let mut by_origin: std::collections::HashMap<(PathBuf, PathBuf), Vec<TrashCandidate>> =
            std::collections::HashMap::default();
        let mut parents: std::collections::HashMap<PathBuf, PathBuf> =
            std::collections::HashMap::default();
        for dir in dirs {
            let Ok(entries) = fs::read_dir(dir.join("info")) else {
                continue;
            };
            for (ordinal, entry) in entries.enumerate() {
                if ordinal >= super::reversal::max_entries()
                    || super::reversal::checkpoint().is_err()
                {
                    break;
                }
                let Ok(entry) = entry else { continue };
                let info = entry.path();
                if info.extension().and_then(|e| e.to_str()) != Some("trashinfo") {
                    continue;
                }
                let Some((content, meta)) = read_trash_record(&info) else {
                    continue;
                };
                let Some(recorded) = content
                    .lines()
                    .find_map(|l| l.strip_prefix("Path="))
                    .and_then(|p| recorded_original(&info, PathBuf::from(percent_decode(p))))
                else {
                    continue;
                };
                let Some(stem) = info.file_stem() else {
                    continue;
                };
                let payload = dir.join("files").join(stem);
                let Ok(pm) = fs::symlink_metadata(&payload) else {
                    continue;
                };
                let key = content
                    .lines()
                    .find_map(|l| l.strip_prefix("DeletionDate="))
                    .map_or_else(|| info_mtime_key(&info), str::to_string);
                let origin = real_location_cached(&recorded, &mut parents);
                by_origin
                    .entry((dir.clone(), origin))
                    .or_default()
                    .push(TrashCandidate {
                        info,
                        payload,
                        key,
                        ordinal,
                        record: (meta.dev(), meta.ino()),
                        payload_id: (pm.dev(), pm.ino()),
                    });
            }
        }
        Self {
            by_origin,
            used: std::collections::HashSet::default(),
        }
    }

    fn select(&mut self, original: &Path) -> Option<TrashRef> {
        use std::os::unix::fs::MetadataExt;
        let origin = real_location(original);
        for dir in restore_search_dirs(original) {
            let Some(cands) = self.by_origin.get(&(dir, origin.clone())) else {
                continue;
            };
            let best = pick(cands, &self.used)?;
            let record_now = fs::symlink_metadata(&best.info)
                .ok()
                .map(|m| (m.dev(), m.ino()));
            let payload_now = fs::symlink_metadata(&best.payload)
                .ok()
                .map(|m| (m.dev(), m.ino()));
            if record_now != Some(best.record) || payload_now != Some(best.payload_id) {
                return None;
            }
            self.used.insert((best.record, best.payload_id));
            return Some(TrashRef {
                src: original.to_path_buf(),
                info: best.info.clone(),
                payload: best.payload.clone(),
                dev: best.payload_id.0,
                ino: best.payload_id.1,
            });
        }
        None
    }
}

/// (record dev/ino, payload dev/ino) of one trash entry.
type TrashIdentityPair = ((u64, u64), (u64, u64));

fn pick<'a>(
    cands: &'a [TrashCandidate],
    used: &std::collections::HashSet<TrashIdentityPair>,
) -> Option<&'a TrashCandidate> {
    cands
        .iter()
        .filter(|c| !used.contains(&(c.record, c.payload_id)))
        .max_by(|a, b| a.key.cmp(&b.key).then(b.ordinal.cmp(&a.ordinal)))
}

fn real_location_cached(
    path: &std::path::Path,
    cache: &mut std::collections::HashMap<PathBuf, PathBuf>,
) -> PathBuf {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return real_location(path);
    };
    if let Some(real) = cache.get(parent) {
        return real.join(name);
    }
    let resolved = real_location(path);
    if let Some(real_parent) = resolved.parent() {
        cache.insert(parent.to_path_buf(), real_parent.to_path_buf());
    }
    resolved
}

fn classify_leaf_err(msg: String, precondition: &std::path::Path) -> io::Error {
    super::reversal::note_failure();
    if exists(precondition) {
        io::Error::other(msg)
    } else {
        io::Error::new(io::ErrorKind::NotFound, msg)
    }
}

fn copy_one(src: &Path, dst: &Path, opts: TransferOpts) -> Result<(), String> {
    let paths = if super::reversal::active() {
        super::reversal::transfer_paths(src, dst, false).map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    super::reversal::string_step(paths, || {
        transfer::copy_replay(src, dst, opts).map_err(|e| e.to_string())
    })
}

fn move_one(src: &Path, dst: &Path, opts: TransferOpts) -> Result<(), String> {
    if super::reversal::active()
        && super::reversal::try_atomic_move(src, dst).map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    let paths = if super::reversal::active() {
        super::reversal::transfer_paths(src, dst, true).map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    super::reversal::string_step(paths, || {
        transfer::move_exact(src, dst, opts).map_err(|e| e.to_string())
    })
}

fn finish(first_err: Option<io::Error>) -> io::Result<()> {
    match first_err {
        None => Ok(()),
        Some(e) => Err(e),
    }
}

fn exists(p: &std::path::Path) -> bool {
    // symlink_metadata so a broken symlink still counts as "present" — we
    // must not treat a dangling link as absent and re-create over it.
    fs::symlink_metadata(p).is_ok()
}

fn is_dir(p: &std::path::Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

pub fn job_edit(
    kind: JobKind,
    leaves: Vec<Leaf>,
    staging: PathBuf,
    shelf: Vec<PathBuf>,
) -> FileEdit {
    FileEdit::Job {
        kind,
        leaves,
        staging,
        shelf,
    }
}

pub fn rollback_job(kind: JobKind, leaves: &[Leaf], staging: &std::path::Path) -> io::Result<()> {
    revert_job(kind, leaves, staging)
}

pub fn replay_job(kind: JobKind, leaves: &[Leaf], staging: &std::path::Path) -> io::Result<()> {
    apply_job(kind, leaves, staging)
}

pub fn mkdir_edit(path: PathBuf) -> FileEdit {
    FileEdit::MkDir {
        path,
        created: Cell::new(false),
    }
}

pub fn touch_edit(path: PathBuf) -> FileEdit {
    FileEdit::Touch {
        path,
        created: Cell::new(false),
    }
}

pub fn pasted_bytes_edit(path: PathBuf, data: std::sync::Arc<Vec<u8>>) -> FileEdit {
    FileEdit::PastedBytes {
        path,
        data,
        created: Cell::new(false),
    }
}

pub fn committed_mutation_edit(commit: drake_core::effect::MutationCommit) -> FileEdit {
    use drake_core::effect::MutationCommit as MC;
    match commit {
        MC::Rename { dir, old, new } => FileEdit::Rename { dir, old, new },
        MC::Trash { srcs } => FileEdit::TrashBatch { srcs },
        MC::Mkdir { path } => FileEdit::MkDir {
            path,
            created: Cell::new(true),
        },
        MC::Touch { path } => FileEdit::Touch {
            path,
            created: Cell::new(true),
        },
        MC::Symlink { target, link_path } => FileEdit::Symlink {
            target,
            link_path,
            created: Cell::new(true),
        },
        MC::Hardlink { target, link_path } => FileEdit::Hardlink {
            target,
            link_path,
            created: Cell::new(true),
        },
        MC::LinkReplaced {
            dir,
            old_name,
            old_target,
            new_name,
            new_target,
        } => FileEdit::LinkReplaced {
            dir,
            old_name,
            old_target,
            new_name,
            new_target,
        },
    }
}

fn outcome_to_io(out: transfer::Outcome) -> io::Result<()> {
    if let Some(msg) = out.error {
        Err(io::Error::other(msg))
    } else {
        Ok(())
    }
}

fn restore_from_trash(original: &PathBuf) -> io::Result<()> {
    restore_from_trash_dirs(&restore_search_dirs(original), original)
}

fn restore_from_trash_dirs(dirs: &[PathBuf], original: &PathBuf) -> io::Result<()> {
    let mut last_err: Option<io::Error> = None;
    for dir in dirs {
        match restore_from_trash_dir(dir, original) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found in trash")))
}

pub(crate) fn restore_search_dirs(original: &std::path::Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let (Some(top), Some(uid)) = (topdir_of(original), current_uid()) {
        dirs.push(top.join(".Trash").join(uid.to_string()));
        dirs.push(top.join(format!(".Trash-{uid}")));
    }
    if let Ok(home) = home_trash_dir() {
        dirs.push(home);
    }
    dirs
}

pub(crate) fn real_location(path: &std::path::Path) -> PathBuf {
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    let mut probe = path;
    loop {
        let (Some(parent), Some(name)) = (probe.parent(), probe.file_name()) else {
            return path.to_path_buf();
        };
        rest.push(name);
        if let Ok(real) = fs::canonicalize(parent) {
            return rest.iter().rev().fold(real, |p, name| p.join(name));
        }
        probe = parent;
    }
}

pub(crate) fn same_location(recorded: &std::path::Path, original: &std::path::Path) -> bool {
    recorded == original
        || (recorded.file_name() == original.file_name()
            && real_location(recorded) == real_location(original))
}

pub(crate) fn recorded_original(info: &std::path::Path, stored: PathBuf) -> Option<PathBuf> {
    if stored.is_absolute() {
        return Some(stored);
    }
    if stored
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    let trash = info.parent()?.parent()?;
    let above = trash.parent()?;
    let topdir = if above.file_name().is_some_and(|n| n == ".Trash") {
        above.parent()?
    } else {
        above
    };
    Some(topdir.join(stored))
}

fn topdir_of(path: &std::path::Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let real = real_location(path);
    let mut probe = real.parent()?;
    let (mut cur, dev) = loop {
        if let Ok(m) = fs::symlink_metadata(probe) {
            break (probe.to_path_buf(), m.dev());
        }
        probe = probe.parent()?;
    };
    while let Some(parent) = cur.parent() {
        match fs::symlink_metadata(parent) {
            Ok(m) if m.dev() == dev => cur = parent.to_path_buf(),
            _ => break,
        }
    }
    Some(cur)
}

fn current_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(home) = std::env::var("HOME") {
        if let Ok(m) = fs::metadata(&home) {
            return Some(m.uid());
        }
    }
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

fn restore_from_trash_dir(trash_dir: &std::path::Path, original: &PathBuf) -> io::Result<()> {
    let files_dir = trash_dir.join("files");
    let info_dir = trash_dir.join("info");

    let mut best: Option<(String, PathBuf, PathBuf)> = None;
    let mut orphans: Vec<PathBuf> = Vec::new();

    for (ordinal, entry) in fs::read_dir(&info_dir)?.enumerate() {
        if ordinal >= super::reversal::max_entries() {
            return Err(io::Error::other("Trash folder too large to search"));
        }
        super::reversal::checkpoint()?;
        let entry = entry?;
        let info_path = entry.path();
        if info_path.extension().and_then(|e| e.to_str()) != Some("trashinfo") {
            continue;
        }
        let Some((content, _)) = read_trash_record(&info_path) else {
            tracing::debug!(record = %info_path.display(), "trash restore: unreadable, linked or oversized record skipped");
            continue;
        };
        let Some(recorded) = content
            .lines()
            .find_map(|l| l.strip_prefix("Path="))
            .and_then(|p| recorded_original(&info_path, PathBuf::from(percent_decode(p))))
        else {
            continue;
        };
        if !same_location(&recorded, original) {
            continue;
        }

        let Some(stem) = info_path.file_stem() else {
            continue;
        };
        let trashed = files_dir.join(stem);
        if fs::symlink_metadata(&trashed).is_err() {
            orphans.push(info_path);
            continue;
        }

        let key = content
            .lines()
            .find_map(|l| l.strip_prefix("DeletionDate="))
            .map_or_else(
                || info_mtime_key(&info_path),
                std::string::ToString::to_string,
            );

        if best.as_ref().is_none_or(|(k, _, _)| key > *k) {
            best = Some((key, info_path, trashed));
        }
    }

    if let Some((_, info_path, trashed)) = best {
        if super::reversal::active() {
            use std::os::unix::fs::MetadataExt;
            let m = fs::symlink_metadata(&trashed)?;
            return restore_exact_trash(&TrashRef {
                src: original.clone(),
                info: info_path,
                payload: trashed,
                dev: m.dev(),
                ino: m.ino(),
            });
        }
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            &trashed,
            rustix::fs::CWD,
            original,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(|e| {
            if e == rustix::io::Errno::EXIST {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is occupied; restore refused", original.display()),
                )
            } else {
                io::Error::from(e)
            }
        })?;
        super::durability::sync_rename(&trashed, original)?;
        match fs::remove_file(&info_path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => (),
        }
        for o in orphans {
            fs::remove_file(o).ok();
        }
        return super::durability::sync_parent(&info_path);
    }

    let had_orphans = !orphans.is_empty();
    for o in orphans {
        if !super::reversal::active() {
            fs::remove_file(o).ok();
        }
    }
    let msg = if had_orphans {
        "trashed file is missing (stale trash entry swept)"
    } else {
        "not found in trash"
    };
    Err(io::Error::new(io::ErrorKind::NotFound, msg))
}

fn restore_exact_trash(e: &TrashRef) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(&e.payload)?;
    if m.dev() != e.dev || m.ino() != e.ino {
        return Err(io::Error::other("recorded Trash payload changed"));
    }
    let mut paths = super::reversal::transfer_paths(&e.payload, &e.src, true)?;
    paths.push(e.info.clone());
    super::reversal::io_step(paths, || {
        transfer::move_exact(&e.payload, &e.src, TransferOpts::default())
            .map_err(|e| io::Error::other(e.to_string()))?;
        fs::remove_file(&e.info)?;
        crate::ops::durability::sync_parent(&e.info)
    })?;
    super::reversal::remember_trash(e)?;
    Ok(())
}

fn info_mtime_key(info_path: &std::path::Path) -> String {
    let secs = fs::metadata(info_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    format!(" {secs:020}")
}

pub fn home_trash_dir() -> io::Result<PathBuf> {
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        let data = PathBuf::from(data);
        if data.is_absolute() {
            return Ok(data.join("Trash"));
        }
    }
    let home = std::env::var("HOME")
        .map(PathBuf::from)
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "HOME not set"))?;
    Ok(home.join(".local/share/Trash"))
}

pub(crate) use drake_core::file_uri::percent_decode;

pub fn secs_to_ymd_hms(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
    let s = secs % 60;
    let mi = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    let days = secs / 86_400 + 719_468;
    let era = days / 146_097;
    let doe = days % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    (y, mo, d, h, mi, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn committed_mutation_edit_marks_created() {
        let e = committed_mutation_edit(drake_core::effect::MutationCommit::Mkdir {
            path: PathBuf::from("/tmp/x"),
        });
        match e {
            FileEdit::MkDir { created, .. } => assert!(created.get()),
            other => panic!("expected MkDir, got {other:?}"),
        }
    }

    #[test]
    fn reversal_claims_follow_the_claims_table() {
        use crate::write_lock::Claim;
        let p = PathBuf::from;
        let rename = FileEdit::Rename {
            dir: p("/d"),
            old: "a".into(),
            new: "b".into(),
        };
        assert_eq!(
            rename.claims(),
            [Claim::write("/d/a"), Claim::write("/d/b")]
        );
        let copy = FileEdit::Job {
            kind: JobKind::Copy,
            leaves: vec![Leaf::created(p("/s/x"), p("/t/x"))],
            staging: p("/j/1.staging"),
            shelf: Vec::new(),
        };
        assert_eq!(
            copy.claims(),
            [
                Claim::read("/s/x"),
                Claim::write("/t/x"),
                Claim::write("/j/1.staging")
            ],
            "a copy's reversal only reads its sources"
        );
        let moved = FileEdit::Job {
            kind: JobKind::Move,
            leaves: vec![Leaf::created(p("/s/x"), p("/t/x"))],
            staging: p("/j/1.staging"),
            shelf: Vec::new(),
        };
        assert_eq!(
            moved.claims(),
            [
                Claim::write("/s/x"),
                Claim::write("/t/x"),
                Claim::write("/j/1.staging")
            ]
        );
        let exact = FileEdit::TrashExact {
            entries: vec![TrashRef {
                src: p("/h/f"),
                info: p("/T/info/f.trashinfo"),
                payload: p("/T/files/f"),
                dev: 1,
                ino: 2,
            }],
        };
        assert_eq!(
            exact.claims(),
            [
                Claim::write("/h/f"),
                Claim::write("/T/info/f.trashinfo"),
                Claim::write("/T/files/f")
            ]
        );
        let hardlink = FileEdit::Hardlink {
            target: p("/h/t"),
            link_path: p("/h/l"),
            created: Cell::new(true),
        };
        assert_eq!(
            hardlink.claims(),
            [Claim::write("/h/l"), Claim::read("/h/t")]
        );
        let mkdir = mkdir_edit(p("/h/new"));
        assert_eq!(mkdir.claims(), [Claim::write("/h/new")]);
    }

    #[test]
    fn index_pick_keeps_todays_choice_and_skips_used_pairs() {
        let cand = |key: &str, ordinal: usize, ino: u64| TrashCandidate {
            info: PathBuf::from(format!("/t/info/{ino}.trashinfo")),
            payload: PathBuf::from(format!("/t/files/{ino}")),
            key: key.into(),
            ordinal,
            record: (1, ino + 100),
            payload_id: (1, ino),
        };
        let cands = vec![
            cand("2026-12-01T10:00:00", 0, 1),
            cand("2026-12-02T10:00:00", 1, 2),
            cand("2026-12-02T10:00:00", 2, 3),
            cand("1700000000", 3, 4),
        ];
        let mut used = std::collections::HashSet::new();
        assert_eq!(pick(&cands, &used).unwrap().payload_id.1, 2);
        used.insert((cands[1].record, cands[1].payload_id));
        assert_eq!(pick(&cands, &used).unwrap().payload_id.1, 3);
        used.insert((cands[2].record, cands[2].payload_id));
        assert_eq!(pick(&cands, &used).unwrap().payload_id.1, 1);
        used.insert((cands[0].record, cands[0].payload_id));
        used.insert((cands[3].record, cands[3].payload_id));
        assert!(
            pick(&cands, &used).is_none(),
            "a used pair never serves twice"
        );
    }

    fn scratch(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "drake-edit-test-{}-{}-{}",
            tag,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(p: &PathBuf, body: &str) {
        fs::write(p, body).unwrap();
    }

    #[test]
    fn unjournaled_link_revert_never_removes_a_directory() {
        let base = scratch("link-dir");
        let target = base.join("target");
        let link = base.join("link");
        write(&target, "target bytes");
        fs::create_dir(&link).unwrap();
        write(&link.join("kept"), "user data");
        let edit = FileEdit::Symlink {
            target: target.clone(),
            link_path: link.clone(),
            created: std::cell::Cell::new(true),
        };
        assert!(!super::super::reversal::active());
        assert!(edit.revert().is_err());
        assert_eq!(fs::read_to_string(link.join("kept")).unwrap(), "user data");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rename_undo_and_redo_keep_a_name_that_is_not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let base = scratch("rename-bytes");
        let old = std::ffi::OsString::from_vec(b"bad-\xff\xfe.txt".to_vec());
        let new = std::ffi::OsString::from("good.txt");
        write(&base.join(&new), "payload");
        let edit = FileEdit::Rename {
            dir: base.clone(),
            old: old.clone(),
            new: new.clone(),
        };
        assert!(!super::super::reversal::active());
        edit.revert().unwrap();
        assert_eq!(fs::read_to_string(base.join(&old)).unwrap(), "payload");
        assert!(!base.join(&new).exists());
        edit.apply().unwrap();
        assert_eq!(fs::read_to_string(base.join(&new)).unwrap(), "payload");
        let back = FileEdit::Rename {
            dir: base.clone(),
            old: new.clone(),
            new: old.clone(),
        };
        back.apply().unwrap();
        assert_eq!(fs::read_to_string(base.join(&old)).unwrap(), "payload");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn symlink_redo_keeps_a_target_that_is_not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let base = scratch("symlink-bytes");
        let target = PathBuf::from(std::ffi::OsString::from_vec(b"t-\xff".to_vec()));
        let link = base.join("link");
        let edit = FileEdit::Symlink {
            target: target.clone(),
            link_path: link.clone(),
            created: std::cell::Cell::new(false),
        };
        edit.apply().unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), target);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn replaced_copy_undo_restores_prior_bytes() {
        let base = scratch("replaced");
        let staging = base.join("staging");
        let src = base.join("src.txt");
        let dst = base.join("report.txt");
        write(&src, "NEW");
        write(&dst, "ORIGINAL");
        let staged =
            crate::ops::staging::stage_victim(&staging, &dst, crate::ops::staging::slot_name(0))
                .unwrap();
        write(&dst, "NEW");

        let leaf = Leaf {
            src,
            dst: dst.clone(),
            provenance: Provenance::Replaced { staged },
        };
        revert_job(JobKind::Copy, std::slice::from_ref(&leaf), &staging).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "ORIGINAL");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn replaced_undo_is_idempotent_under_double_execution() {
        let base = scratch("replaced-2x");
        let staging = base.join("staging");
        let src = base.join("src.txt");
        let dst = base.join("report.txt");
        write(&src, "NEW");
        write(&dst, "ORIGINAL");
        let staged =
            crate::ops::staging::stage_victim(&staging, &dst, crate::ops::staging::slot_name(0))
                .unwrap();
        write(&dst, "NEW");

        let leaf = Leaf {
            src,
            dst: dst.clone(),
            provenance: Provenance::Replaced { staged },
        };
        revert_job(JobKind::Copy, std::slice::from_ref(&leaf), &staging).unwrap();
        assert_eq!(
            fs::read_to_string(&dst).unwrap(),
            "ORIGINAL",
            "first pass restores"
        );
        revert_job(JobKind::Copy, std::slice::from_ref(&leaf), &staging).unwrap();
        assert!(
            dst.exists(),
            "second pass must not remove the restored victim"
        );
        assert_eq!(
            fs::read_to_string(&dst).unwrap(),
            "ORIGINAL",
            "second pass leaves ORIGINAL intact"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn merged_undo_restores_victims_and_removes_additions() {
        let base = scratch("merged");
        let staging = base.join("staging");
        let merge_dir = base.join("folder");
        fs::create_dir_all(&merge_dir).unwrap();
        let sibling = merge_dir.join("keep.txt");
        write(&sibling, "KEEP");
        let victim = merge_dir.join("over.txt");
        write(&victim, "OLD");
        let staged =
            crate::ops::staging::stage_victim(&staging, &victim, crate::ops::staging::slot_name(0))
                .unwrap();
        write(&victim, "OVERWRITTEN");
        let added = merge_dir.join("added.txt");
        write(&added, "ADDED");
        let src_dir = base.join("srcfolder");
        fs::create_dir_all(&src_dir).unwrap();
        write(&src_dir.join("over.txt"), "OVERWRITTEN");
        write(&src_dir.join("added.txt"), "ADDED");

        let leaf = Leaf {
            src: src_dir,
            dst: merge_dir.clone(),
            provenance: Provenance::Merged {
                staged: vec![staged],
                added: vec![added.clone()],
            },
        };
        revert_job(JobKind::Copy, std::slice::from_ref(&leaf), &staging).unwrap();

        assert_eq!(
            fs::read_to_string(&victim).unwrap(),
            "OLD",
            "victim restored"
        );
        assert!(!added.exists(), "added entry removed");
        assert_eq!(
            fs::read_to_string(&sibling).unwrap(),
            "KEEP",
            "pre-existing sibling untouched"
        );
        assert!(merge_dir.exists(), "merge-target dir itself never removed");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn move_merge_undo_moves_added_back_to_source() {
        let base = scratch("move-merge");
        let staging = base.join("staging");
        let src = base.join("srcfolder");
        let dst = base.join("folder");
        fs::create_dir_all(&dst).unwrap();
        write(&dst.join("keep.txt"), "KEEP");
        let victim = dst.join("over.txt");
        write(&victim, "OLD");
        let staged =
            crate::ops::staging::stage_victim(&staging, &victim, crate::ops::staging::slot_name(0))
                .unwrap();
        write(&victim, "OVERWRITTEN");
        let added = dst.join("sub/added.txt");
        fs::create_dir_all(added.parent().unwrap()).unwrap();
        write(&added, "MOVED");

        let leaf = Leaf {
            src: src.clone(),
            dst: dst.clone(),
            provenance: Provenance::Merged {
                staged: vec![staged],
                added: vec![added.clone()],
            },
        };
        revert_job(JobKind::Move, std::slice::from_ref(&leaf), &staging).unwrap();

        let src_added = src.join("sub/added.txt");
        assert!(
            src_added.exists(),
            "added entry moved back under the source"
        );
        assert_eq!(fs::read_to_string(&src_added).unwrap(), "MOVED");
        assert!(!added.exists(), "added entry no longer at the destination");
        assert_eq!(
            fs::read_to_string(&victim).unwrap(),
            "OLD",
            "victim restored"
        );
        assert_eq!(
            fs::read_to_string(dst.join("keep.txt")).unwrap(),
            "KEEP",
            "sibling untouched"
        );
        assert!(dst.exists(), "merge-target dir itself never removed");

        revert_job(JobKind::Move, std::slice::from_ref(&leaf), &staging).unwrap();
        assert!(
            src_added.exists(),
            "second undo leaves the moved-back entry in place"
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "OLD");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn copy_job_undo_redo_idempotent() {
        let base = scratch("copy");
        let src = base.join("a.txt");
        let dst = base.join("dst").join("a.txt");
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        write(&src, "hello");
        fs::copy(&src, &dst).unwrap();

        let leaves = vec![Leaf::created(src.clone(), dst.clone())];
        let job = FileEdit::Job {
            kind: JobKind::Copy,
            leaves,
            staging: base.join("staging"),
            shelf: Vec::new(),
        };

        assert!(job.apply().is_ok());
        assert!(dst.exists());

        assert!(job.revert().is_ok());
        assert!(!dst.exists());
        assert!(src.exists());

        assert!(job.revert().is_ok());
        assert!(!dst.exists());

        assert!(job.apply().is_ok());
        assert!(dst.exists());
        assert_eq!(fs::read_to_string(&dst).unwrap(), "hello");

        assert!(job.apply().is_ok());
        assert!(dst.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn move_job_undo_redo_idempotent() {
        let base = scratch("move");
        let src = base.join("a.txt");
        let dst = base.join("dst").join("a.txt");
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        write(&src, "hello");
        fs::rename(&src, &dst).unwrap();

        let leaves = vec![Leaf::created(src.clone(), dst.clone())];
        let job = FileEdit::Job {
            kind: JobKind::Move,
            leaves,
            staging: base.join("staging"),
            shelf: Vec::new(),
        };

        assert!(job.apply().is_ok());
        assert!(dst.exists() && !src.exists());

        assert!(job.revert().is_ok());
        assert!(src.exists() && !dst.exists());

        assert!(job.revert().is_ok());
        assert!(src.exists() && !dst.exists());

        assert!(job.apply().is_ok());
        assert!(dst.exists() && !src.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn trash_revert_is_idempotent_when_already_present() {
        let base = scratch("trash");
        let f = base.join("present.txt");
        write(&f, "x");
        let edit = FileEdit::Trash { src: f.clone() };
        assert!(edit.revert().is_ok());
        assert!(f.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn trash_batch_revert_all_present_is_noop() {
        let base = scratch("trash-batch-present");
        let a = base.join("a.txt");
        let b = base.join("b.txt");
        write(&a, "a");
        write(&b, "b");
        let edit = FileEdit::TrashBatch {
            srcs: vec![a.clone(), b.clone()],
        };
        assert!(edit.revert().is_ok());
        assert!(a.exists() && b.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn trash_batch_revert_missing_entry_seals() {
        let base = scratch("trash-batch-missing");
        let present = base.join("present.txt");
        write(&present, "here");
        let missing = base.join("gone.txt");
        let edit = FileEdit::TrashBatch {
            srcs: vec![present.clone(), missing.clone()],
        };
        let err = edit.revert().expect_err("a missing trash entry must error");
        assert_eq!(
            err.kind(),
            io::ErrorKind::NotFound,
            "must seal (NotFound), got {err:?}"
        );
        assert!(present.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn restore_matches_non_utf8_name() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let base = scratch("trash-nonutf8");
        let trash = base.join("Trash");
        let files = trash.join("files");
        let info = trash.join("info");
        fs::create_dir_all(&files).unwrap();
        fs::create_dir_all(&info).unwrap();

        let mut bytes = base.as_os_str().as_bytes().to_vec();
        bytes.extend_from_slice(b"/x\xff.txt");
        let original = PathBuf::from(std::ffi::OsString::from_vec(bytes));

        fs::write(files.join("entry"), "recovered").unwrap();
        fs::write(
            info.join("entry.trashinfo"),
            format!(
                "[Trash Info]\nPath={}/x%FF.txt\nDeletionDate=2026-06-19T10:00:00\n",
                base.display()
            ),
        )
        .unwrap();

        restore_from_trash_dir(&trash, &original).unwrap();
        assert!(fs::symlink_metadata(&original).is_ok());
        assert_eq!(fs::read_to_string(&original).unwrap(), "recovered");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn restore_skips_orphan_info_and_restores_real_entry() {
        let base = scratch("trash-orphan");
        let trash = base.join("Trash");
        let files = trash.join("files");
        let info = trash.join("info");
        fs::create_dir_all(&files).unwrap();
        fs::create_dir_all(&info).unwrap();

        let original = base.join("123.txt");

        fs::write(
            info.join("123.txt.trashinfo"),
            format!(
                "[Trash Info]\nPath={}\nDeletionDate=2026-06-19T09:58:55\n",
                original.display()
            ),
        )
        .unwrap();

        fs::write(files.join("123.txt.2"), "the real contents").unwrap();
        fs::write(
            info.join("123.txt.2.trashinfo"),
            format!(
                "[Trash Info]\nPath={}\nDeletionDate=2026-06-19T10:00:00\n",
                original.display()
            ),
        )
        .unwrap();

        restore_from_trash_dir(&trash, &original).unwrap();
        assert_eq!(fs::read_to_string(&original).unwrap(), "the real contents");
        assert!(!info.join("123.txt.trashinfo").exists());
        assert!(!info.join("123.txt.2.trashinfo").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn restore_scans_multiple_dirs() {
        let base = scratch("trash-multi");
        let missing = base.join("nonexistent-trash");
        let present = base.join("Trash");
        let files = present.join("files");
        let info = present.join("info");
        fs::create_dir_all(&files).unwrap();
        fs::create_dir_all(&info).unwrap();

        let original = base.join("doc.txt");
        fs::write(files.join("doc.txt"), "recovered").unwrap();
        fs::write(
            info.join("doc.txt.trashinfo"),
            format!(
                "[Trash Info]\nPath={}\nDeletionDate=2026-06-19T10:00:00\n",
                original.display()
            ),
        )
        .unwrap();

        restore_from_trash_dirs(&[missing, present], &original).unwrap();
        assert_eq!(fs::read_to_string(&original).unwrap(), "recovered");

        let _ = fs::remove_dir_all(&base);
    }

    fn topdir_trash(top: &Path, trash: &str, payload: &str, path: &str, date: &str) -> PathBuf {
        let trash = top.join(trash);
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::create_dir_all(trash.join("info")).unwrap();
        fs::write(
            trash.join("files").join(payload),
            format!("contents of {path}"),
        )
        .unwrap();
        fs::write(
            trash.join("info").join(format!("{payload}.trashinfo")),
            format!("[Trash Info]\nPath={path}\nDeletionDate={date}\n"),
        )
        .unwrap();
        trash
    }

    #[test]
    fn restore_reads_a_top_directory_record_relative_to_its_top() {
        for layout in [".Trash-1000", ".Trash/1000"] {
            let top = scratch("trash-topdir");
            fs::create_dir_all(top.join("sub")).unwrap();
            let trash = topdir_trash(&top, layout, "a.txt", "sub/a.txt", "2026-11-10T10:00:00");
            let original = top.join("sub/a.txt");
            restore_from_trash_dir(&trash, &original).unwrap_or_else(|e| panic!("{layout}: {e}"));
            assert_eq!(
                fs::read_to_string(&original).unwrap(),
                "contents of sub/a.txt",
                "{layout}"
            );
            assert!(!trash.join("info/a.txt.trashinfo").exists(), "{layout}");
            let _ = fs::remove_dir_all(&top);
        }
    }

    #[test]
    fn restore_never_takes_another_folders_file() {
        let top = scratch("trash-topdir-other");
        fs::create_dir_all(top.join("sub")).unwrap();
        fs::create_dir_all(top.join("other")).unwrap();
        let trash = topdir_trash(
            &top,
            ".Trash-1000",
            "a.txt",
            "other/a.txt",
            "2026-11-10T10:00:00",
        );
        topdir_trash(
            &top,
            ".Trash-1000",
            "a.txt.2",
            "../sub/a.txt",
            "2026-11-10T11:00:00",
        );
        let original = top.join("sub/a.txt");
        let err = restore_from_trash_dir(&trash, &original).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!original.exists());
        assert!(
            trash.join("files/a.txt").exists() && trash.join("files/a.txt.2").exists(),
            "both stay in the trash"
        );
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn restore_matches_a_path_through_a_link() {
        let top = scratch("trash-link");
        fs::create_dir_all(top.join("real")).unwrap();
        std::os::unix::fs::symlink(top.join("real"), top.join("link")).unwrap();
        let trash = topdir_trash(
            &top,
            ".Trash-1000",
            "a.txt",
            "real/a.txt",
            "2026-11-10T10:00:00",
        );
        let original = top.join("link/a.txt");
        restore_from_trash_dir(&trash, &original).unwrap();
        assert_eq!(
            fs::read_to_string(top.join("real/a.txt")).unwrap(),
            "contents of real/a.txt"
        );
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn restore_takes_the_latest_of_a_top_directory_trash() {
        let top = scratch("trash-topdir-latest");
        fs::create_dir_all(top.join("sub")).unwrap();
        let trash = topdir_trash(
            &top,
            ".Trash-1000",
            "a.txt",
            "sub/a.txt",
            "2026-11-10T10:00:00",
        );
        topdir_trash(
            &top,
            ".Trash-1000",
            "a.txt.2",
            "sub/a.txt",
            "2026-11-10T11:00:00",
        );
        fs::write(trash.join("files/a.txt.2"), "the later one").unwrap();
        let original = top.join("sub/a.txt");
        restore_from_trash_dir(&trash, &original).unwrap();
        assert_eq!(fs::read_to_string(&original).unwrap(), "the later one");
        assert!(
            trash.join("files/a.txt").exists(),
            "the earlier one stays in the trash"
        );
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn restore_skips_a_record_it_cannot_read() {
        let top = scratch("trash-unreadable");
        fs::create_dir_all(top.join("sub")).unwrap();
        let trash = topdir_trash(
            &top,
            ".Trash-1000",
            "a.txt",
            "sub/a.txt",
            "2026-11-10T10:00:00",
        );
        fs::write(
            trash.join("info/0-broken.trashinfo"),
            b"[Trash Info]\nPath=\xff\xfe\n",
        )
        .unwrap();
        let original = top.join("sub/a.txt");
        restore_from_trash_dir(&trash, &original).unwrap();
        assert!(original.exists());
        assert!(
            trash.join("info/0-broken.trashinfo").exists(),
            "the foreign record is left alone"
        );
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn real_location_resolves_folders_only() {
        let top = fs::canonicalize(scratch("real-location")).unwrap();
        fs::create_dir_all(top.join("real")).unwrap();
        fs::write(top.join("real/f.txt"), "x").unwrap();
        std::os::unix::fs::symlink(top.join("real"), top.join("link")).unwrap();
        std::os::unix::fs::symlink(top.join("real/f.txt"), top.join("real/to-f")).unwrap();
        assert_eq!(
            real_location(&top.join("link/f.txt")),
            top.join("real/f.txt")
        );
        assert_eq!(
            real_location(&top.join("link/gone.txt")),
            top.join("real/gone.txt"),
            "the file need not exist"
        );
        assert_eq!(
            real_location(&top.join("link/to-f")),
            top.join("real/to-f"),
            "a link itself is not followed"
        );
        assert_eq!(
            real_location(&top.join("link/no/such/x")),
            top.join("real/no/such/x"),
            "missing folders stay as written"
        );
        assert!(same_location(
            &top.join("real/f.txt"),
            &top.join("link/f.txt")
        ));
        assert!(
            !same_location(&top.join("real/f.txt"), &top.join("real/to-f")),
            "another name is another file"
        );
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn restore_all_dirs_miss_is_clean_not_found() {
        let base = scratch("trash-allmiss");
        let a = base.join("no-such-a");
        let b = base.join("no-such-b");
        let original = base.join("ghost.txt");
        let err = restore_from_trash_dirs(&[a, b], &original).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn undo_trash_restores_a_dangling_symlink() {
        let base = scratch("trash-dangling");
        let trash = base.join("Trash");
        let info = trash.join("info");
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::create_dir_all(&info).unwrap();
        std::os::unix::fs::symlink("missing-target", trash.join("files/link")).unwrap();
        let original = base.join("link");
        fs::write(
            info.join("link.trashinfo"),
            format!(
                "[Trash Info]\nPath={}\nDeletionDate=2026-06-19T10:00:00\n",
                original.display()
            ),
        )
        .unwrap();
        restore_from_trash_dirs(std::slice::from_ref(&trash), &original).unwrap();
        assert_eq!(
            fs::read_link(&original).unwrap(),
            PathBuf::from("missing-target")
        );
        assert!(!info.join("link.trashinfo").exists());
        assert!(fs::symlink_metadata(trash.join("files/link")).is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn oversized_or_linked_trash_record_is_ignored() {
        let base = scratch("trash-bounds");
        let trash = base.join("Trash");
        let info = trash.join("info");
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::create_dir_all(&info).unwrap();
        let original = base.join("doc.txt");
        let record = format!(
            "[Trash Info]\nPath={}\nDeletionDate=2026-06-19T10:00:00\n",
            original.display()
        );
        fs::write(trash.join("files/big"), "big payload").unwrap();
        let padded = format!("{record}#{}\n", "x".repeat(70 * 1024));
        fs::write(info.join("big.trashinfo"), padded).unwrap();
        fs::write(trash.join("files/linked"), "linked payload").unwrap();
        let elsewhere = base.join("elsewhere.trashinfo");
        fs::write(&elsewhere, &record).unwrap();
        std::os::unix::fs::symlink(&elsewhere, info.join("linked.trashinfo")).unwrap();

        let err = restore_from_trash_dir(&trash, &original).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(fs::symlink_metadata(&original).is_err());
        assert_eq!(
            fs::read_to_string(trash.join("files/big")).unwrap(),
            "big payload"
        );
        assert_eq!(
            fs::read_to_string(trash.join("files/linked")).unwrap(),
            "linked payload"
        );
        assert!(info.join("big.trashinfo").exists());
        assert!(fs::symlink_metadata(info.join("linked.trashinfo")).is_ok());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unjournaled_trash_restore_never_replaces_an_occupant() {
        let top = scratch("trash-occupant");
        fs::create_dir_all(top.join("sub")).unwrap();
        let trash = topdir_trash(
            &top,
            ".Trash-1000",
            "a.txt",
            "sub/a.txt",
            "2026-11-10T10:00:00",
        );
        let original = top.join("sub/a.txt");
        fs::write(&original, "occupant").unwrap();
        assert!(!super::super::reversal::active());
        assert!(restore_from_trash_dir(&trash, &original).is_err());
        assert_eq!(fs::read_to_string(&original).unwrap(), "occupant");
        assert_eq!(
            fs::read_to_string(trash.join("files/a.txt")).unwrap(),
            "contents of sub/a.txt"
        );
        assert!(trash.join("info/a.txt.trashinfo").exists());
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn restore_all_orphans_fails_and_sweeps() {
        let base = scratch("trash-allorphan");
        let trash = base.join("Trash");
        let info = trash.join("info");
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::create_dir_all(&info).unwrap();

        let original = base.join("gone.txt");
        fs::write(
            info.join("gone.txt.trashinfo"),
            format!(
                "[Trash Info]\nPath={}\nDeletionDate=2026-06-19T09:58:55\n",
                original.display()
            ),
        )
        .unwrap();

        assert!(restore_from_trash_dir(&trash, &original).is_err());
        assert!(!original.exists());
        assert!(!info.join("gone.txt.trashinfo").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mkdir_apply_revert_idempotent() {
        let base = scratch("mkdir");
        let d = base.join("newdir");
        let edit = mkdir_edit(d.clone());

        assert!(edit.apply().is_ok());
        assert!(d.is_dir());
        assert!(edit.apply().is_ok());

        assert!(edit.revert().is_ok());
        assert!(!d.exists());
        assert!(edit.revert().is_ok());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn create_edit_never_deletes_preexisting_target() {
        let base = scratch("preexisting");

        let d = base.join("keep-dir");
        fs::create_dir_all(&d).unwrap();
        let mk = mkdir_edit(d.clone());
        assert!(mk.apply().is_ok());
        assert!(mk.revert().is_ok());
        assert!(d.is_dir(), "undo must not remove a pre-existing directory");

        let f = base.join("keep.txt");
        fs::write(&f, b"precious").unwrap();
        let tch = touch_edit(f.clone());
        assert!(tch.apply().is_ok());
        assert!(tch.revert().is_ok());
        assert_eq!(
            fs::read(&f).unwrap(),
            b"precious",
            "undo must not delete a pre-existing file"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn job_leaf_missing_precondition_is_notfound() {
        use crate::ops::undo::{Breakage, MaybeErr};
        let base = scratch("job-notfound");
        let leaves = vec![Leaf::created(base.join("gone-src"), base.join("dst"))];
        let res = apply_job(JobKind::Copy, &leaves, &base.join("staging"));
        assert!(res.is_err());
        assert_eq!(res.as_ref().err().unwrap().kind(), io::ErrorKind::NotFound);
        assert!(matches!(res.breakage(), Breakage::Permanent));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn keep_both_copy_undo_redo_lands_at_recorded_dst() {
        let base = scratch("kb-copy");
        let staging = base.join("staging");
        let src = base.join("a");
        let orig = base.join("a-2");
        write(&src, "SRC");
        write(&orig, "ORIGINAL_A2");
        let staged =
            crate::ops::staging::stage_victim(&staging, &orig, crate::ops::staging::slot_name(0))
                .unwrap();
        write(&orig, "SRC");
        let leaf = Leaf {
            src: src.clone(),
            dst: orig.clone(),
            provenance: Provenance::Replaced { staged },
        };

        revert_job(JobKind::Copy, std::slice::from_ref(&leaf), &staging).unwrap();
        assert_eq!(
            fs::read_to_string(&orig).unwrap(),
            "ORIGINAL_A2",
            "a-2 restored"
        );
        assert_eq!(
            fs::read_to_string(&src).unwrap(),
            "SRC",
            "source a untouched"
        );

        apply_job(JobKind::Copy, std::slice::from_ref(&leaf), &staging).unwrap();
        assert_eq!(
            fs::read_to_string(&orig).unwrap(),
            "SRC",
            "redo landed at a-2"
        );
        assert_eq!(
            fs::read_to_string(&src).unwrap(),
            "SRC",
            "source a still untouched by redo"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn keep_both_move_undo_redo_lands_at_recorded_dst() {
        let base = scratch("kb-move");
        let staging = base.join("staging");
        let src = base.join("a");
        let dst = base.join("a-2");
        write(&src, "SRC");
        fs::rename(&src, &dst).unwrap();
        let leaf = Leaf {
            src: src.clone(),
            dst: dst.clone(),
            provenance: Provenance::Created,
        };

        revert_job(JobKind::Move, std::slice::from_ref(&leaf), &staging).unwrap();
        assert_eq!(fs::read_to_string(&src).unwrap(), "SRC", "moved back to a");
        assert!(!dst.exists(), "a-2 gone after undo");

        apply_job(JobKind::Move, std::slice::from_ref(&leaf), &staging).unwrap();
        assert_eq!(
            fs::read_to_string(&dst).unwrap(),
            "SRC",
            "redo landed at a-2"
        );
        assert!(!src.exists(), "a gone after redo");

        let _ = fs::remove_dir_all(&base);
    }

    fn copied_folder(tag: &str) -> (PathBuf, PathBuf, Leaf) {
        let base = no_trash_scratch(tag);
        let src = base.join("A");
        fs::create_dir_all(src.join("sub")).unwrap();
        write(&src.join("one.txt"), "ONE");
        write(&src.join("sub").join("two.txt"), "TWO");
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        for f in [src.join("one.txt"), src.join("sub").join("two.txt")] {
            fs::File::options()
                .write(true)
                .open(f)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        std::os::unix::fs::symlink("one.txt", src.join("link")).unwrap();
        fs::create_dir_all(base.join("B")).unwrap();
        let progress = transfer::Progress::new();
        let transfer::LeafResult::Done { dst, provenance } = transfer::copy_source(
            &src,
            &base.join("B"),
            TransferOpts::default(),
            &base.join("staging"),
            &progress,
        ) else {
            panic!("copy did not commit")
        };
        assert!(
            matches!(provenance, Provenance::Created),
            "a fresh folder copy records Created"
        );
        assert_eq!(dst, base.join("B").join("A"));
        let leaf = Leaf {
            src,
            dst: dst.clone(),
            provenance,
        };
        (base, dst, leaf)
    }

    fn no_trash_scratch(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = Path::new("/dev/shm").join(format!(
            "drake-edit-test-{}-{}-{}",
            tag,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("these tests need a writable /dev/shm");
        dir
    }

    fn assert_no_trash(base: &Path) {
        let probe = base.join("trash-probe");
        write(&probe, "");
        assert!(
            transfer::trash(std::slice::from_ref(&probe)).no_trash,
            "test drive has a trash: {}",
            base.display()
        );
        let _ = fs::remove_file(&probe);
    }

    #[test]
    fn folder_copy_undo_never_removes_content_added_after_it() {
        let (base, dst, leaf) = copied_folder("copy-added-after");
        assert_no_trash(&base);
        write(&dst.join("sub").join("new.txt"), "NEW");

        let res = revert_job(
            JobKind::Copy,
            std::slice::from_ref(&leaf),
            &base.join("staging"),
        );
        let err = res.expect_err("undo must refuse while the copy holds a file it did not make");
        assert_ne!(
            err.kind(),
            io::ErrorKind::NotFound,
            "a refusal is retryable, not a permanent seal"
        );
        assert!(
            err.to_string().contains("new.txt"),
            "the message names the file: {err}"
        );
        assert_eq!(
            fs::read_to_string(dst.join("sub").join("new.txt")).unwrap(),
            "NEW",
            "added file kept"
        );
        assert_eq!(
            fs::read_to_string(dst.join("one.txt")).unwrap(),
            "ONE",
            "nothing deleted before the refusal"
        );
        assert_eq!(
            fs::read_to_string(dst.join("sub").join("two.txt")).unwrap(),
            "TWO",
            "nothing deleted before the refusal"
        );
        assert_eq!(
            fs::read_to_string(leaf.src.join("sub").join("two.txt")).unwrap(),
            "TWO",
            "source untouched"
        );

        fs::rename(dst.join("sub").join("new.txt"), base.join("new.txt")).unwrap();
        revert_job(
            JobKind::Copy,
            std::slice::from_ref(&leaf),
            &base.join("staging"),
        )
        .unwrap();
        assert!(!dst.exists(), "retry removes the copy");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unchanged_folder_copy_undo_without_trash_removes_it() {
        let (base, dst, leaf) = copied_folder("copy-unchanged");
        assert_no_trash(&base);
        revert_job(
            JobKind::Copy,
            std::slice::from_ref(&leaf),
            &base.join("staging"),
        )
        .unwrap();
        assert!(!dst.exists(), "copy removed");
        assert!(base.join("B").is_dir(), "the folder copied into stays");
        assert_eq!(
            fs::read_to_string(leaf.src.join("one.txt")).unwrap(),
            "ONE",
            "source untouched"
        );
        assert_eq!(
            fs::read_link(leaf.src.join("link")).unwrap(),
            Path::new("one.txt"),
            "source link untouched"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn folder_copy_undo_without_trash_keeps_an_edited_or_orphaned_copy() {
        type Change = fn(&Path, &Path);
        let cases: [(&str, Change); 4] = [
            ("edited", |_, dst| {
                write(&dst.join("sub").join("two.txt"), "TWO, edited");
            }),
            ("same-size-edit", |_, dst| {
                write(&dst.join("one.txt"), "OWN");
                let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
                fs::File::options()
                    .write(true)
                    .open(dst.join("one.txt"))
                    .unwrap()
                    .set_modified(later)
                    .unwrap();
            }),
            ("relinked", |_, dst| {
                fs::remove_file(dst.join("link")).unwrap();
                std::os::unix::fs::symlink("sub", dst.join("link")).unwrap();
            }),
            ("source-gone", |src, _| fs::remove_dir_all(src).unwrap()),
        ];
        for (tag, change) in cases {
            let (base, dst, leaf) = copied_folder(tag);
            assert_no_trash(&base);
            change(&leaf.src, &dst);
            let res = revert_job(
                JobKind::Copy,
                std::slice::from_ref(&leaf),
                &base.join("staging"),
            );
            assert!(res.is_err(), "{tag}: undo must refuse");
            assert!(
                dst.join("one.txt").exists() && dst.join("sub").join("two.txt").exists(),
                "{tag}: copy kept whole"
            );
            let _ = fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn move_undo_onto_recreated_source_conflicts_not_clobbers() {
        let base = scratch("recreated-src");
        let staging = base.join("staging");
        let src = base.join("a");
        let dst = base.join("moved").join("a");
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        write(&src, "MOVED");
        fs::rename(&src, &dst).unwrap();
        write(&src, "RECREATED");
        let leaf = Leaf {
            src: src.clone(),
            dst: dst.clone(),
            provenance: Provenance::Created,
        };

        let res = revert_job(JobKind::Move, std::slice::from_ref(&leaf), &staging);
        assert!(
            res.is_err(),
            "undo onto an occupied source must fail, not clobber"
        );
        assert_ne!(
            res.as_ref().err().unwrap().kind(),
            io::ErrorKind::NotFound,
            "an occupied-source conflict is retryable (Transient), not a permanent seal"
        );
        assert_eq!(
            fs::read_to_string(&src).unwrap(),
            "RECREATED",
            "recreated source preserved"
        );
        assert_eq!(
            fs::read_to_string(&dst).unwrap(),
            "MOVED",
            "moved file left in place for retry"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn redo_undo_redo_undo_converges() {
        let base = scratch("cycle");
        let staging = base.join("staging");
        let src = base.join("src");
        let dst = base.join("dst");
        write(&src, "NEW");
        write(&dst, "OLD");
        let staged =
            crate::ops::staging::stage_victim(&staging, &dst, crate::ops::staging::slot_name(0))
                .unwrap();
        write(&dst, "NEW");
        let leaf = Leaf {
            src,
            dst: dst.clone(),
            provenance: Provenance::Replaced {
                staged: staged.clone(),
            },
        };
        let leaves = std::slice::from_ref(&leaf);

        let blob_present = || crate::ops::staging::staged_blob_present(&staging, &staged);

        revert_job(JobKind::Copy, leaves, &staging).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "OLD");
        assert!(!blob_present(), "undo consumed the blob");

        apply_job(JobKind::Copy, leaves, &staging).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "NEW");
        assert!(blob_present(), "redo re-parked the backup");

        revert_job(JobKind::Copy, leaves, &staging).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "OLD");

        apply_job(JobKind::Copy, leaves, &staging).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "NEW");
        assert!(blob_present());

        revert_job(JobKind::Copy, leaves, &staging).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "OLD");

        let _ = fs::remove_dir_all(&base);
    }
}
