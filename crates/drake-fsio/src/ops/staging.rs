use std::fs;
use std::path::Path;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedRef {
    pub slot: String,
    pub victim: PathBuf,
}

#[derive(Debug)]
pub struct StageError {
    pub message: String,
    pub retained: Option<StagedRef>,
}

impl std::fmt::Display for StageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for StageError {
    fn from(message: String) -> Self {
        Self {
            message,
            retained: None,
        }
    }
}

impl StagedRef {
    pub fn blob_path(&self, staging_dir: &Path) -> PathBuf {
        staging_dir.join(&self.slot)
    }
}

pub fn slot_name(counter: u64) -> String {
    format!("{counter:06}")
}

pub fn stage_victim(
    staging_dir: &Path,
    victim: &Path,
    slot: String,
) -> Result<StagedRef, StageError> {
    if super::reversal::active() {
        let blob = staging_dir.join(&slot);
        let mut paths = super::reversal::transfer_paths(victim, &blob, true)
            .map_err(|e| StageError::from(e.to_string()))?;
        paths.push(staging_dir.into());
        super::reversal::enroll_staging(&paths).map_err(|e| StageError::from(e.to_string()))?;
        return match super::reversal::io_step(paths, || {
            Ok(stage_victim_unjournaled(staging_dir, victim, slot.clone()))
        }) {
            Ok(result) => result,
            Err(e) => Err(StageError {
                message: e.to_string(),
                retained: fs::symlink_metadata(&blob).ok().map(|_| StagedRef {
                    slot,
                    victim: victim.into(),
                }),
            }),
        };
    }
    stage_victim_unjournaled(staging_dir, victim, slot)
}

fn stage_victim_unjournaled(
    staging_dir: &Path,
    victim: &Path,
    slot: String,
) -> Result<StagedRef, StageError> {
    super::durability::create_dir_all(staging_dir)
        .map_err(|e| format!("create staging dir {}: {e}", staging_dir.display()))?;
    let blob = staging_dir.join(&slot);

    super::durability::sync_tree(victim).map_err(|e| e.to_string())?;
    // Verify barriers before moving the only copy on unsupported mounts.
    super::durability::sync_rename(victim, &blob).map_err(|e| e.to_string())?;
    match rename_exclusive(victim, &blob) {
        Ok(()) => {
            #[cfg(feature = "test-hooks")]
            super::crash_test::hit("victim-staged", victim);
            let staged = StagedRef {
                slot,
                victim: victim.to_path_buf(),
            };
            super::durability::sync_rename(victim, &blob).map_err(|e| StageError {
                message: e.to_string(),
                retained: Some(staged.clone()),
            })?;
            Ok(staged)
        }
        Err(e) if e.raw_os_error() == Some(libc_exdev()) => {
            let preparing = super::reversal::preparation();
            transfer::copy_replay(victim, &blob, transfer::TransferOpts::default())
                .map_err(|e| format!("stage-copy {}: {e}", victim.display()))?;
            drop(preparing);
            let staged = StagedRef {
                slot,
                victim: victim.to_path_buf(),
            };
            transfer::delete_tree(victim, None).map_err(|e| StageError {
                message: format!("stage-cleanup {}: {e}", victim.display()),
                retained: Some(staged.clone()),
            })?;
            Ok(staged)
        }
        Err(e) => Err(format!("stage {} → {}: {e}", victim.display(), blob.display()).into()),
    }
}

pub fn restore_victim(staging_dir: &Path, staged: &StagedRef, dst: &Path) -> Result<(), String> {
    if super::reversal::active() && staged_blob_present_checked(staging_dir, staged)? {
        let paths = super::reversal::transfer_paths(&staged.blob_path(staging_dir), dst, true)
            .map_err(|e| e.to_string())?;
        return super::reversal::string_step(paths, || {
            restore_victim_unjournaled(staging_dir, staged, dst)
        });
    }
    restore_victim_unjournaled(staging_dir, staged, dst)
}

fn restore_victim_unjournaled(
    staging_dir: &Path,
    staged: &StagedRef,
    dst: &Path,
) -> Result<(), String> {
    let blob = staged.blob_path(staging_dir);
    if !staged_blob_present_checked(staging_dir, staged)? {
        if exists(dst) {
            super::durability::sync_tree(dst).map_err(|e| e.to_string())?;
        }
        super::durability::sync_existing_parent(&blob).map_err(|e| e.to_string())?;
        return Ok(());
    }
    super::durability::sync_tree(&blob).map_err(|e| e.to_string())?;
    super::durability::sync_rename(&blob, dst).map_err(|e| e.to_string())?;
    match rename_exclusive(&blob, dst) {
        Ok(()) => super::durability::sync_rename(&blob, dst).map_err(|e| e.to_string()),
        Err(e) if e.raw_os_error() == Some(libc_exdev()) => copy_then_delete(&blob, dst),
        Err(e) => Err(format!(
            "restore {} → {}: {e}",
            blob.display(),
            dst.display()
        )),
    }
}

pub fn staged_blob_present(staging_dir: &Path, staged: &StagedRef) -> bool {
    staged_blob_present_checked(staging_dir, staged).unwrap_or(false)
}

pub(crate) fn staged_blob_present_checked(
    staging_dir: &Path,
    staged: &StagedRef,
) -> Result<bool, String> {
    let blob = staged.blob_path(staging_dir);
    match fs::symlink_metadata(&blob) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("inspect backup {}: {e}", blob.display())),
    }
}

pub fn discard_staging(staging_dir: &Path) {
    if let Err(e) = discard_staging_durable(staging_dir) {
        tracing::warn!("{e}");
    }
}

pub(crate) fn discard_staging_durable(staging_dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(staging_dir) {
        Ok(meta) if meta.is_dir() => (),
        Ok(_) => {
            return Err(format!(
                "unexpected non-directory staging store {}; journal retained",
                staging_dir.display()
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return super::durability::sync_existing_parent(staging_dir).map_err(|e| e.to_string())
        }
        Err(e) => {
            return Err(format!(
                "inspect staging store {}: {e}",
                staging_dir.display()
            ))
        }
    }
    match transfer::delete_tree(staging_dir, None) {
        Ok(()) => Ok(()),
        Err(e) => match fs::symlink_metadata(staging_dir) {
            // Only a missing root proves deletion finished; permission errors are not absence.
            Err(meta) if meta.kind() == std::io::ErrorKind::NotFound => {
                super::durability::sync_existing_parent(staging_dir)
                    .map_err(|barrier| format!("{e}; {barrier}"))
            }
            _ => Err(e.to_string()),
        },
    }
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn libc_exdev() -> i32 {
    18
}

fn rename_exclusive(src: &Path, dst: &Path) -> std::io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        src,
        rustix::fs::CWD,
        dst,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(Into::into)
}

fn copy_then_delete(src: &Path, dst: &Path) -> Result<(), String> {
    let opts = transfer::TransferOpts::default();
    // Restoring a backup is not reversal transfer work.
    let preparing = super::reversal::preparation();
    transfer::copy_replay(src, dst, opts)
        .map_err(|e| format!("stage-copy {} → {}: {e}", src.display(), dst.display()))?;
    drop(preparing);
    transfer::delete_tree(src, None)
        .map_err(|e| format!("stage-cleanup delete {}: {e}", src.display()))
}

use super::transfer;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp() -> PathBuf {
        let base = std::env::var("CARGO_TARGET_TMPDIR")
            .map_or_else(|_| std::env::temp_dir(), PathBuf::from);
        base.join("drake-staging-test")
    }

    fn write(p: &Path, bytes: &[u8]) {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = fs::File::create(p).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn victim_with_a_fifo_can_be_staged() {
        let root = std::env::temp_dir().join(format!("drake-fifo-victim-{}", uuid::Uuid::new_v4()));
        let victim = root.join("victim");
        fs::create_dir_all(&victim).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            victim.join("pipe"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_bits_truncate(0o600),
            0,
        )
        .unwrap();
        let store = root.join("store");
        let staged = match stage_victim(&store, &victim, slot_name(0)) {
            Ok(staged) => staged,
            Err(e) => panic!("{}", e.message),
        };
        assert!(!victim.exists());
        assert!(fs::symlink_metadata(staged.blob_path(&store).join("pipe")).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupt_backup_store_is_not_a_consumed_backup() {
        let root =
            std::env::temp_dir().join(format!("drake-corrupt-store-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let store = root.join("store");
        fs::write(&store, b"unexpected store contents").unwrap();
        let dst = root.join("victim");
        fs::write(&dst, b"unrelated").unwrap();
        let staged = StagedRef {
            slot: slot_name(0),
            victim: dst.clone(),
        };
        assert!(staged_blob_present_checked(&store, &staged).is_err());
        assert!(restore_victim(&store, &staged, &dst).is_err());
        assert!(discard_staging_durable(&store).is_err());
        assert_eq!(fs::read(dst).unwrap(), b"unrelated");
        assert_eq!(fs::read(store).unwrap(), b"unexpected store contents");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn post_rename_barrier_failure_retains_backup_mapping() {
        use crate::ops::durability::TestProbe;
        let root =
            std::env::temp_dir().join(format!("drake-stage-barrier-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let staging = root.join("store");
        let victim = root.join("victim");
        fs::write(&victim, b"original").unwrap();
        let probe = TestProbe::start_after(staging.clone(), 5, 2);
        let error = stage_victim(&staging, &victim, slot_name(0)).unwrap_err();
        let staged = error.retained.unwrap();
        assert!(!victim.exists());
        assert_eq!(fs::read(staged.blob_path(&staging)).unwrap(), b"original");
        drop(probe);
        restore_victim(&staging, &staged, &victim).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"original");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unsupported_destination_barrier_keeps_restore_backup() {
        use crate::ops::durability::TestProbe;
        let root =
            std::env::temp_dir().join(format!("drake-restore-barrier-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let staging = root.join("store");
        let dest = root.join("dest");
        fs::create_dir(&dest).unwrap();
        let victim = dest.join("victim");
        fs::write(&victim, b"original").unwrap();
        let staged = stage_victim(&staging, &victim, slot_name(0)).unwrap();
        let probe = TestProbe::start(Some((dest.clone(), 95)));
        assert!(restore_victim(&staging, &staged, &victim)
            .unwrap_err()
            .contains("does not support"));
        assert_eq!(fs::read(staged.blob_path(&staging)).unwrap(), b"original");
        assert!(!victim.exists());
        drop(probe);
        restore_victim(&staging, &staged, &victim).unwrap();
        assert_eq!(fs::read(victim).unwrap(), b"original");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stage_then_restore_roundtrips_bytes() {
        let root = tmp().join("roundtrip");
        let _ = fs::remove_dir_all(&root);
        let staging = root.join("job.staging");
        let victim = root.join("report.txt");
        write(&victim, b"ORIGINAL");

        let staged = stage_victim(&staging, &victim, slot_name(0)).unwrap();
        assert!(!exists(&victim), "victim moved aside");
        assert_eq!(staged.slot, "000000");

        write(&victim, b"OVERWRITTEN");
        assert!(
            restore_victim(&staging, &staged, &victim).is_err(),
            "restore must not clobber an occupant"
        );
        fs::remove_file(&victim).unwrap();
        restore_victim(&staging, &staged, &victim).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"ORIGINAL");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_missing_blob_is_noop() {
        let root = tmp().join("noop");
        let _ = fs::remove_dir_all(&root);
        let staging = root.join("job.staging");
        let staged = StagedRef {
            slot: slot_name(3),
            victim: root.join("gone.txt"),
        };
        restore_victim(&staging, &staged, &staged.victim).unwrap();
        let _ = fs::remove_dir_all(&root);
    }
}
