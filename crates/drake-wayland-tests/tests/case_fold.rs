//! Undo and redo of a case-only rename (`photo.jpg` and `Photo.JPG`) on a
//! case-insensitive filesystem: a private hangfs mount in `--casefold` mode,
//! whose names resolve the way vfat's do. The reversal runs in a real
//! `--reversal-job` child through the same client the window's undo history
//! uses. Each direction must succeed and leave exactly one entry, under the
//! case that direction restores, with its contents; a redo whose entry
//! already has the new name succeeds without a change.
//!
//! The window's own rename, through the mutate helper, must give the entry
//! the new case and only then reply with the edit undo history records. A
//! helper killed between its two hops leaves a journal that recovery offers
//! to keep or revert.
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
use std::io::{BufRead, BufReader, Read};
use std::os::unix::net::UnixListener;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use drake_core::effect::MutationCommit;
use drake_fsio::ops::edit::FileEdit;
use drake_fsio::ops::mutate_helper::{self, MutationDone, MutationReq};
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
    reverse_retrying(binaries, data, direction, edit, None)
}

/// `reverse`, retrying the pending reversal journal `retry`.
fn reverse_retrying(
    binaries: &Binaries,
    data: &Path,
    direction: Direction,
    edit: FileEdit,
    retry: Option<uuid::Uuid>,
) -> Result<ReversalResult> {
    let env: Vec<(OsString, OsString)> =
        vec![("XDG_DATA_HOME".into(), data.as_os_str().to_owned())];
    let request = ReversalRequest {
        id: uuid::Uuid::new_v4(),
        direction,
        edit,
        retry,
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

/// The window's rename of `photo.jpg` to `Photo.JPG` in a real mutate helper.
/// The helper's reply is what undo history records, so a reply carrying the
/// edit must come with the entry renamed; a rename to the name the entry
/// already has is refused and records nothing.
fn forward_rename(binaries: &Binaries, dir: &Path) -> Result<()> {
    fs::write(dir.join(OLD), CONTENT)?;
    let rename = |old: &str, new: &str| {
        let req = MutationReq::Rename {
            src: dir.join(old),
            new_name: new.into(),
        };
        let exe = binaries.fsio.clone();
        drake_core::TOKIO.block_on(async {
            tokio::time::timeout(
                DEADLINE,
                mutate_helper::mutate_one_with_exe(exe, uuid::Uuid::new_v4(), req),
            )
            .await
        })
    };
    let done = rename(OLD, NEW).map_err(|_| Error::Timeout("the mutate helper".into()))?;
    let names = listing(dir)?;
    println!("rename: listing {names:?}");
    match done {
        MutationDone::Ok {
            commit: MutationCommit::Rename { dir: d, old, new },
            error: None,
            ..
        } if d == dir && old == OLD && new == NEW => require(
            names == [NEW],
            format!("the rename to {NEW} is recorded, but the folder holds {names:?}"),
        )?,
        MutationDone::Ok { commit, error, .. } => {
            return Err(Error::Assertion(format!(
                "unexpected rename reply: {commit:?}, {error:?}"
            )))
        }
        MutationDone::Err { message, .. } => {
            return Err(Error::Assertion(format!("rename failed: {message}")))
        }
    }
    only(dir, NEW)?;
    // `photo.jpg` still finds the entry, which already is `Photo.JPG`.
    let done = rename(OLD, NEW).map_err(|_| Error::Timeout("the mutate helper".into()))?;
    if let MutationDone::Ok { commit, .. } = done {
        return Err(Error::Assertion(format!(
            "a rename that changes nothing was recorded: {commit:?}"
        )));
    }
    only(dir, NEW)
}

/// `drake --test-reversal <action> <dir> <id>`, the crash-test driver of the
/// test-hooks build, killed with SIGKILL where it reaches `checkpoint`. Its
/// journals go under `data`.
fn kill_at(
    binaries: &Binaries,
    data: &Path,
    dir: &Path,
    action: &str,
    id: uuid::Uuid,
    checkpoint: &str,
) -> Result<()> {
    kill_at_occurrence(
        binaries,
        data,
        dir,
        ("--test-reversal", action),
        id,
        (checkpoint, 1),
    )
}

/// `drake <mode> <action> <dir> <id>` killed with SIGKILL where it reaches
/// `checkpoint` for the `occurrence`th time.
fn kill_at_occurrence(
    binaries: &Binaries,
    data: &Path,
    dir: &Path,
    (mode, action): (&str, &str),
    id: uuid::Uuid,
    (checkpoint, occurrence): (&str, usize),
) -> Result<()> {
    // Socket paths are short: `sockaddr_un` limits them.
    let socket = PathBuf::from(format!(
        "/tmp/drake-case-fold-{}.sock",
        uuid::Uuid::new_v4()
    ));
    let listener = UnixListener::bind(&socket)?;
    let result = (|| {
        listener.set_nonblocking(true)?;
        let mut child = Command::new(&binaries.drake)
            .args([mode, action])
            .arg(dir)
            .arg(id.to_string())
            .env("XDG_DATA_HOME", data)
            .env("DRAKE_TEST_SOCKET", &socket)
            .env("DRAKE_TEST_CHECKPOINT", checkpoint)
            .env("DRAKE_TEST_OCCURRENCE", occurrence.to_string())
            .env("DRAKE_TEST_JOB_ID", id.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let end = Instant::now() + DEADLINE;
        let reached = loop {
            match listener.accept() {
                Ok((stream, _)) => break Ok(stream),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => break Err(Error::from(e)),
            }
            if child.try_wait()?.is_some() || Instant::now() >= end {
                let _ = child.kill();
                let _ = child.wait();
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    pipe.read_to_string(&mut stderr)?;
                }
                break Err(Error::Assertion(format!(
                    "{action} never reached {checkpoint}: {}",
                    stderr.trim()
                )));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let reached = reached.and_then(|stream| {
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(DEADLINE))?;
            let mut line = String::new();
            BufReader::new(&stream).take(8192).read_line(&mut line)?;
            require(
                line.contains(&format!("\"checkpoint\":\"{checkpoint}\"")),
                format!("checkpoint event {line:?}"),
            )?;
            Ok(stream)
        });
        // Killed while the checkpoint holds it: nothing after it runs.
        let _ = child.kill();
        let status = child.wait()?;
        let _stream = reached?;
        require(
            status.signal() == Some(9),
            format!("{action} killed at {checkpoint}: {status:?}"),
        )
    })();
    let removed = fs::remove_file(&socket);
    result.and(removed.map_err(Error::from))
}

/// The window's rename killed between its hops: the entry waits under a
/// hidden name, and the rename's journal is an interrupted reversal that the
/// recovery scan finds. Keep finishes the rename (`Photo.JPG`); Revert
/// restores `photo.jpg`. Either retires the journal.
fn forward_rename_killed_between_hops(binaries: &Binaries, data: &Path, dir: &Path) -> Result<()> {
    let mut failed = Vec::new();
    for (index, (action, left)) in [("keep", NEW), ("revert", OLD)].into_iter().enumerate() {
        let case = dir.join(format!("case-{index}"));
        let run = || -> Result<()> {
            fs::create_dir(&case)?;
            fs::write(case.join(OLD), CONTENT)?;
            let id = uuid::Uuid::new_v4();
            kill_at(
                binaries,
                data,
                &case,
                "case-rename-forward",
                id,
                FORWARD_HIDDEN,
            )?;
            let names = listing(&case)?;
            println!("killed between the hops: listing {names:?}");
            require(
                names.len() == 1 && names.iter().all(|n| n.starts_with('.')),
                format!("the entry waits under one hidden name, found {names:?}"),
            )?;
            recover(binaries, data, &case, id, action)?;
            println!("then {action}: listing {:?}", listing(&case)?);
            only(&case, left)
        };
        if let Err(e) = run() {
            failed.push(format!("{action}: {e}"));
        }
    }
    require(failed.is_empty(), failed.join("; "))
}

/// Where the window's case-only rename waits under its hidden name.
const FORWARD_HIDDEN: &str = "reversal-case-hidden";

/// `drake --test-recovery <action> <dir> <id>`: Keep or Revert of the
/// abandoned reversal journal `id` under `data`, which must retire it.
fn recover(
    binaries: &Binaries,
    data: &Path,
    dir: &Path,
    id: uuid::Uuid,
    action: &str,
) -> Result<()> {
    let output = harness::output_with_timeout(
        Command::new(&binaries.drake)
            .args(["--test-recovery", action])
            .arg(dir)
            .arg(id.to_string())
            .env("XDG_DATA_HOME", data),
        DEADLINE,
    )?;
    require(
        output.status.success(),
        format!(
            "{action}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    )?;
    let journal = data.join(format!("drake/jobs/{id}.journal"));
    require(!journal.exists(), format!("{action} retires the journal"))
}

/// The undo of `photo.jpg` → `Photo.JPG` killed between its hops (the entry
/// under the hidden `.drake-<job>-0.case`, both hops' records durable) or
/// after both (the entry `photo.jpg`, the reversal not yet committed), then
/// settled the way the window offers. Keep keeps the undo: the entry ends as
/// `photo.jpg`, Keep taking the second hop where the kill came first. Revert
/// restores `Photo.JPG`. A retry between the hops takes the second; after
/// both it finds the undo done.
fn undo_killed(binaries: &Binaries, data: &Path, dir: &Path) -> Result<()> {
    let mut failed = Vec::new();
    for (index, (checkpoint, action, left)) in [
        ("reversal-case-hidden", "keep", OLD),
        ("reversal-case-hidden", "revert", NEW),
        ("reversal-case-hidden", "retry", OLD),
        ("reversal-applied", "keep", OLD),
        ("reversal-applied", "revert", NEW),
        ("reversal-applied", "retry", OLD),
    ]
    .into_iter()
    .enumerate()
    {
        let case = dir.join(format!("case-{index}"));
        let run = || -> Result<()> {
            fs::create_dir(&case)?;
            fs::write(case.join(NEW), CONTENT)?;
            let id = uuid::Uuid::new_v4();
            kill_at(binaries, data, &case, "case-rename-undo", id, checkpoint)?;
            println!("undo killed at {checkpoint}: listing {:?}", listing(&case)?);
            if action == "retry" {
                let edit = FileEdit::Rename {
                    dir: case.clone(),
                    old: OLD.into(),
                    new: NEW.into(),
                };
                let result = reverse_retrying(binaries, data, Direction::Undo, edit, Some(id))?;
                succeeded("retry of the killed undo", &result)?;
            } else {
                recover(binaries, data, &case, id, action)?;
            }
            println!("then {action}: listing {:?}", listing(&case)?);
            only(&case, left)
        };
        if let Err(e) = run() {
            failed.push(format!("killed at {checkpoint}, {action}: {e}"));
        }
    }
    require(failed.is_empty(), failed.join("; "))
}

/// An undo killed after both hops, then a Revert killed after it restored
/// both hops (`Photo.JPG` back, the journal not settled): the old name
/// `photo.jpg`, recorded absent, finds the restored entry on a
/// case-insensitive filesystem. A second Revert must accept that and settle.
fn revert_killed_after_restoring(binaries: &Binaries, data: &Path, dir: &Path) -> Result<()> {
    fs::write(dir.join(NEW), CONTENT)?;
    let id = uuid::Uuid::new_v4();
    kill_at(
        binaries,
        data,
        dir,
        "case-rename-undo",
        id,
        "reversal-applied",
    )?;
    only(dir, OLD)?;
    kill_at_occurrence(
        binaries,
        data,
        dir,
        ("--test-recovery", "revert"),
        id,
        ("reversal-atomic-restored", 2),
    )?;
    println!(
        "revert killed after both restores: listing {:?}",
        listing(dir)?
    );
    only(dir, NEW)?;
    recover(binaries, data, dir, id, "revert")?;
    only(dir, NEW)
}

/// Runs every scenario in its own folder under `parent`.
fn scenarios(binaries: &Binaries, data: &Path, parent: &Path) -> Result<()> {
    let results = [
        (
            "undo and redo",
            in_folder(parent, |dir| case_only_rename(binaries, data, dir)),
        ),
        (
            "forward rename",
            in_folder(parent, |dir| forward_rename(binaries, dir)),
        ),
        (
            "undo killed and recovered",
            in_folder(parent, |dir| undo_killed(binaries, data, dir)),
        ),
        (
            "revert killed after restoring",
            in_folder(parent, |dir| {
                revert_killed_after_restoring(binaries, data, dir)
            }),
        ),
        (
            "forward rename killed between the hops",
            in_folder(parent, |dir| {
                forward_rename_killed_between_hops(binaries, data, dir)
            }),
        ),
    ];
    let failed: Vec<String> = results
        .into_iter()
        .filter_map(|(name, result)| result.err().map(|e| format!("{name}: {e}")))
        .collect();
    require(failed.is_empty(), failed.join("\n"))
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
    let fuse = scenarios(&binaries, &data, &mount.mount);
    let stopped = mount.stop();
    let real = match std::env::var_os("DRAKE_CASEFOLD_DIR").map(PathBuf::from) {
        Some(real) => {
            println!("also on {}", real.display());
            scenarios(&binaries, &data, &real)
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
