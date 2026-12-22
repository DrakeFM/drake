//! Undo and redo of a case-only rename (`photo.jpg` and `Photo.JPG`) on a
//! case-insensitive filesystem: a private hangfs mount in `--casefold` mode,
//! whose names resolve the way vfat's do. The reversal runs in a real
//! `--reversal-job` child through the same client the window's undo history
//! uses. Each direction must succeed and leave exactly one entry, under the
//! case that direction restores, with its contents; a redo whose entry
//! already has the new name succeeds without a change.
//!
//! The suite needs FUSE but no compositor; it is an ignored suite so that
//! `cargo xtask test-wayland case_fold` runs it with the FUSE prerequisites
//! checked, and `cargo xtask test` stays free of FUSE.
//!
//! `DRAKE_CASEFOLD_DIR` names an existing, writable directory on a real
//! case-insensitive filesystem (for example a vfat stick) to run the same
//! steps there as well; a fixture folder is created in it and removed.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use drake_fsio::ops::edit::FileEdit;
use drake_fsio::ops::reversal_helper::client::{self, ReversalRequest, ReversalResult};
use drake_fsio::ops::transfer::Progress;
use drake_fsio::ops::undo::{Breakage, Direction};
use harness::{binaries, evidence_root, require, Binaries, Error, Hangfs, Result};

const OLD: &str = "photo.jpg";
const NEW: &str = "Photo.JPG";
const CONTENT: &[u8] = b"case-only rename fixture\n";
const DEADLINE: Duration = Duration::from_secs(30);

/// The entries of `dir` as the filesystem lists them.
fn listing(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    names.sort();
    Ok(names)
}

/// One reversal of `edit` in a real `--reversal-job` child; its journal goes
/// under `data`.
fn reverse(
    binaries: &Binaries,
    data: &Path,
    direction: Direction,
    edit: FileEdit,
) -> Result<ReversalResult> {
    let env: Vec<(OsString, OsString)> =
        vec![("XDG_DATA_HOME".into(), data.as_os_str().to_owned())];
    let request = ReversalRequest {
        id: uuid::Uuid::new_v4(),
        direction,
        edit,
        retry: None,
        cohort: client::current_cohort(),
    };
    let (_cancel, cancel_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let exe = binaries.fsio.clone();
    let task = drake_core::TOKIO.spawn(async move {
        client::run_with_exe(exe, env, request, Arc::new(Progress::new()), cancel_rx).await
    });
    let (result, child) = drake_core::TOKIO
        .block_on(async { tokio::time::timeout(DEADLINE, task).await })
        .map_err(|_| Error::Timeout("the reversal child".into()))?
        .map_err(|e| Error::Assertion(format!("reversal task failed: {e}")))?;
    child.ack();
    Ok(result)
}

/// Requires `result` to be a clean success, naming `what` otherwise.
fn succeeded(what: &str, result: &ReversalResult) -> Result<()> {
    match result {
        ReversalResult::Done {
            breakage: Breakage::None,
            retry: None,
            ..
        } => Ok(()),
        other => Err(Error::Assertion(format!("{what}: {other:?}"))),
    }
}

/// Requires `dir` to hold exactly `name` with the fixture's contents.
fn only(dir: &Path, name: &str) -> Result<()> {
    let names = listing(dir)?;
    require(
        names == [name],
        format!("expected only {name}, found {names:?}"),
    )?;
    require(
        fs::read(dir.join(name))? == CONTENT,
        format!("{name} keeps its contents"),
    )
}

/// The scenario in `dir`, an empty folder on a case-insensitive filesystem:
/// `photo.jpg` was renamed to `Photo.JPG`; undo it, then redo it.
fn case_only_rename(binaries: &Binaries, data: &Path, dir: &Path) -> Result<()> {
    fs::write(dir.join(NEW), CONTENT)?;
    require(
        fs::symlink_metadata(dir.join(OLD)).is_ok(),
        "both cases name the entry: the filesystem is case-insensitive",
    )?;
    only(dir, NEW)?;
    let edit = || FileEdit::Rename {
        dir: dir.to_path_buf(),
        old: OLD.into(),
        new: NEW.into(),
    };
    let undo = reverse(binaries, data, Direction::Undo, edit())?;
    println!("undo: {undo:?}; listing {:?}", listing(dir)?);
    succeeded("undo of the case-only rename", &undo)?;
    only(dir, OLD)?;
    let redo = reverse(binaries, data, Direction::Redo, edit())?;
    println!("redo: {redo:?}; listing {:?}", listing(dir)?);
    succeeded("redo of the case-only rename", &redo)?;
    only(dir, NEW)?;
    // A rename without flags between two names of one entry succeeds and
    // changes nothing, so the window's own rename can record an edit the
    // filesystem never made; its undo finds the entry already named.
    rustix::fs::rename(dir.join(NEW), dir.join(OLD)).map_err(std::io::Error::from)?;
    only(dir, NEW)?;
    let redo = reverse(binaries, data, Direction::Redo, edit())?;
    println!(
        "redo of a done rename: {redo:?}; listing {:?}",
        listing(dir)?
    );
    succeeded("redo of a rename the entry already has", &redo)?;
    only(dir, NEW)
}

/// Runs `scenario` in a new folder `case-fold` under `parent` and removes the
/// folder whatever it returned.
fn in_folder(parent: &Path, scenario: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let dir = parent.join("case-fold");
    fs::create_dir(&dir)?;
    let result = scenario(&dir);
    let removed = fs::remove_dir_all(&dir);
    result.and(removed.map_err(Error::from))
}

fn run_suite() -> Result<()> {
    let binaries = binaries!()?;
    let root = evidence_root("drake-case-fold-")?;
    let data = root.join("data");
    fs::create_dir(&data)?;
    let fsroot = root.join("fuse");
    fs::create_dir(&fsroot)?;
    let mut mount = Hangfs::with_options(&fsroot, &binaries, None, true)?;
    let fuse = in_folder(&mount.mount, |dir| case_only_rename(&binaries, &data, dir));
    let stopped = mount.stop();
    let real = match std::env::var_os("DRAKE_CASEFOLD_DIR").map(PathBuf::from) {
        Some(real) => {
            println!("also on {}", real.display());
            in_folder(&real, |dir| case_only_rename(&binaries, &data, dir))
        }
        None => Ok(()),
    };
    if let Err(error) = &fuse {
        println!("hangfs --casefold: {error}");
    }
    fuse.and(real).and(stopped)?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
#[ignore = "needs FUSE: cargo xtask test-wayland case_fold"]
fn case_only_rename_undo_and_redo_on_a_case_insensitive_filesystem() {
    if let Err(error) = run_suite() {
        panic!("{error}");
    }
}
