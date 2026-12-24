//! Trash and its undo on a filesystem other than the home one. A private
//! hangfs mount is that second filesystem: a file trashed there goes to the
//! mount's own `.Trash-<uid>`, whose records name it relative to the mount's
//! top folder. Undo puts it back, redo trashes it again and a second undo
//! restores it once more, content intact; the same holds for a file reached
//! through a symbolic link on the home filesystem that points into the mount.
//! Nothing lands in the home trash.
//!
//! Run it with `cargo xtask test-wayland trash_mounts`. Evidence (records and
//! logs) is kept at the printed path.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use harness::{
    binaries, evidence_root, finish_evidence, json, require, require_wayland, Hangfs, Result, Run,
};
use serde_json::Value;

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The names in a trash's `files` folder, sorted; empty when it has none.
fn trashed(trash: &Path) -> Result<Vec<String>> {
    let files = trash.join("files");
    if !files.exists() {
        return Ok(Vec::new());
    }
    let mut names: Vec<String> = fs::read_dir(files)?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    names.sort();
    Ok(names)
}

/// The trashes a step can reach: the mount's and the home one.
struct Trashes {
    mount: PathBuf,
    home: PathBuf,
}

impl Trashes {
    /// Fails unless the mount's trash holds exactly `mount` and the home
    /// trash nothing.
    fn hold(&self, mount: &[&str], step: &str) -> Result<()> {
        let (in_mount, in_home) = (trashed(&self.mount)?, trashed(&self.home)?);
        require(
            in_mount == mount && in_home.is_empty(),
            format!("{step}: mount trash {in_mount:?}, home trash {in_home:?}, want {mount:?}"),
        )
    }
}

/// Trash, undo, redo, undo of `path` (as the window is given it), whose file
/// really is `real` on the mount with `content`; `name` is the trashed name.
fn cycle(
    run: &mut Run,
    trashes: &Trashes,
    path: &Path,
    real: &Path,
    name: &str,
    content: &str,
) -> Result<()> {
    let back = |step: &str| -> Result<()> {
        require(
            fs::read_to_string(real).ok().as_deref() == Some(content),
            format!("{step}: {} is not back with its content", real.display()),
        )
    };
    let id = run.job("trash", json!({"paths": [path_text(path)]}))?;
    run.terminal(&id, "ok")?;
    require(!real.exists(), format!("trash left {}", real.display()))?;
    trashes.hold(&[name], "trash")?;
    let record = fs::read_to_string(trashes.mount.join(format!("info/{name}.trashinfo")))?;
    run.record("trash-info", json!({"file": name, "record": record}))?;
    let id = run.window_job("undo", Value::Null)?;
    run.terminal(&id, "ok")?;
    back("undo")?;
    trashes.hold(&[], "undo")?;
    let id = run.window_job("redo", Value::Null)?;
    run.terminal(&id, "ok")?;
    require(!real.exists(), format!("redo left {}", real.display()))?;
    trashes.hold(&[name], "redo")?;
    let id = run.window_job("undo", Value::Null)?;
    run.terminal(&id, "ok")?;
    back("second undo")?;
    trashes.hold(&[], "second undo")?;
    run.record(
        "trash-cycle",
        json!({"path": path_text(path), "real": path_text(real), "trash": path_text(&trashes.mount)}),
    )
}

fn scenario(run: &mut Run, mount: &Path) -> Result<()> {
    let uid = rustix::process::getuid().as_raw();
    let trashes = Trashes {
        mount: mount.join(format!(".Trash-{uid}")),
        home: run.root.join("home/.local/share/Trash"),
    };
    let probe = mount.join("probe");
    fs::create_dir(&probe)?;
    let direct = probe.join("direct.txt");
    fs::write(&direct, "trashed by its own path\n")?;
    cycle(
        run,
        &trashes,
        &direct,
        &direct,
        "direct.txt",
        "trashed by its own path\n",
    )?;
    // A link on the home filesystem onto the mount's folder: the file is
    // trashed where it really is, and undo finds it there.
    let link = run.a.join("onto-mount");
    symlink(&probe, &link)?;
    let linked = probe.join("linked.txt");
    fs::write(&linked, "trashed through a link\n")?;
    cycle(
        run,
        &trashes,
        &link.join("linked.txt"),
        &linked,
        "linked.txt",
        "trashed through a link\n",
    )?;
    let left = trashed(&trashes.mount)?;
    run.record("trash-mounts", json!({"mount_trash_left": left}))
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn trash_undo_and_redo_on_another_filesystem() {
    let outcome = (|| -> Result<()> {
        require_wayland()?;
        let binaries = binaries!()?;
        let root = evidence_root("drake-trash-mounts-")?;
        let mut run = Run::new(&root, &binaries)?;
        let fsroot = root.join("fuse");
        let mounted = fs::create_dir(&fsroot)
            .map_err(harness::Error::from)
            .and_then(|()| Hangfs::new(&fsroot, &binaries));
        let mut mounted = match mounted {
            Ok(mounted) => mounted,
            Err(error) => return finish_evidence(&root, Err(error)),
        };
        let mount = mounted.mount.clone();
        let outcome = run.start().and_then(|()| scenario(&mut run, &mount));
        run.stop();
        let unmounted = mounted.stop();
        finish_evidence(&root, outcome.and(unmounted))
    })();
    if let Err(error) = outcome {
        panic!("{error}");
    }
}
