//! A file whose name is not UTF-8 (`bad-\xff\xfe.txt`) through the window's
//! file operations with real keys and a real pointer: dropped onto a folder,
//! pasted next to itself, cut and pasted onto a clash with Keep both, renamed
//! and every step undone. The name must keep its bytes on disk at every
//! step, and the window's state must report it losslessly. Run it with
//! `cargo xtask test-wayland raw_names`. Evidence is kept at the printed path.

mod bindings_support;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bindings_support::{
    chord, drag_window, keys, path_request, pause, reported_path, session, tap, Bindings,
    HeldPointer,
};
use harness::{array, json, require, truthy, Error, Result};

const RAW: &[u8] = b"bad-\xff\xfe.txt";

fn raw(dir: &Path) -> PathBuf {
    dir.join(OsStr::from_bytes(RAW))
}

/// The entries of `dir` on disk, as raw names.
fn on_disk(dir: &Path) -> Result<Vec<Vec<u8>>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        names.push(entry?.file_name().as_bytes().to_vec());
    }
    names.sort();
    Ok(names)
}

fn only(dir: &Path, names: &[&[u8]]) -> Result<bool> {
    let mut want: Vec<Vec<u8>> = names.iter().map(|n| n.to_vec()).collect();
    want.sort();
    Ok(on_disk(dir)? == want)
}

/// Whether the window lists `path`, compared byte for byte.
fn listed(b: &mut Bindings, path: &Path) -> Result<bool> {
    Ok(array(&b.run.inspect()?["paths"], "paths")?
        .iter()
        .any(|p| reported_path(p).as_deref() == Some(path)))
}

/// Puts the cursor on `path` with the test hook's click and waits for it.
fn cursor_to(b: &mut Bindings, path: &Path) -> Result<()> {
    b.run
        .control("click", json!({"path": path_request(path)}))?;
    b.settle(&format!("cursor on {}", path.display()), |b| {
        Ok(reported_path(&b.key("cursor")?).as_deref() == Some(path))
    })
}

fn undo(
    b: &mut Bindings,
    what: &str,
    done: impl FnMut(&mut Bindings) -> Result<bool>,
) -> Result<()> {
    b.focus_file_view()?;
    chord(&["ctrl"], "z")?;
    b.settle_for(what, Duration::from_secs(10), done)
}

#[test]
#[ignore = "needs the private compositor of cargo xtask test-wayland"]
fn a_name_that_is_not_utf8_keeps_its_bytes() {
    session("raw_names", "shallow", |b| {
        let folder = b.run.root.join("raw");
        let target = folder.join("target");
        let clash = b.run.root.join("clash");
        fs::create_dir_all(&target)?;
        fs::create_dir_all(&clash)?;
        fs::write(raw(&folder), b"RAW")?;
        fs::write(raw(&clash), b"OLD")?;
        let numbered = folder.join(OsStr::from_bytes(b"bad-\xff\xfe-2.txt"));
        let clash_numbered = clash.join(OsStr::from_bytes(b"bad-\xff\xfe-2.txt"));

        b.run.goto(&folder)?;
        if b.key("view")? != "Detail" {
            tap("F4")?;
            b.settle("detail view", |b| Ok(b.key("view")? == "Detail"))?;
        }
        b.focus_file_view()?;
        b.settle("the window lists the raw name with its bytes", |b| {
            listed(b, &raw(&folder))
        })?;
        cursor_to(b, &raw(&folder))?;
        let paths = b.run.inspect()?["paths"].clone();
        b.run.record("listed", json!({"paths": paths}))?;

        // A drop onto a folder moves the file with its name.
        let from = b
            .run
            .control("row-in-view", json!({"path": path_request(&raw(&folder))}))?;
        let to = b
            .run
            .control("row-in-view", json!({"path": path_request(&target)}))?;
        require(
            truthy(&from["in_view"]) && truthy(&to["in_view"]),
            format!("both rows in view: {from} {to}"),
        )?;
        let point = |v: &serde_json::Value| {
            (
                v["window_x"].as_f64().unwrap_or(0.0),
                v["window_y"].as_f64().unwrap_or(0.0),
            )
        };
        {
            let _pointer = HeldPointer::hold()?;
            drag_window(&mut b.run, point(&from), point(&to))?;
        }
        b.settle_for(
            "the drop moved the file into target",
            Duration::from_secs(10),
            |_| Ok(only(&target, &[RAW])? && !raw(&folder).exists()),
        )?;
        require(
            fs::read(raw(&target))? == b"RAW",
            "the moved file keeps its bytes",
        )?;
        b.run.screenshot("raw-after-drop")?;
        b.run
            .record("dropped", json!({"target": on_disk(&target)?}))?;
        undo(b, "undo puts the dropped file back", |_| {
            Ok(raw(&folder).exists() && only(&target, &[])?)
        })?;

        // Ctrl+C, Ctrl+V in the same folder keeps both, numbered bytewise.
        b.settle("listed again", |b| listed(b, &raw(&folder)))?;
        cursor_to(b, &raw(&folder))?;
        chord(&["ctrl"], "c")?;
        pause(0.3);
        chord(&["ctrl"], "v")?;
        b.settle_for("the paste kept both", Duration::from_secs(10), |_| {
            Ok(numbered.exists())
        })?;
        require(
            fs::read(&numbered)? == b"RAW",
            "the pasted copy keeps its bytes",
        )?;
        require(
            only(&folder, &[RAW, b"bad-\xff\xfe-2.txt", b"target"])?,
            format!("no other entry: {:?}", on_disk(&folder)?),
        )?;
        b.settle("the copy is listed with its bytes", |b| {
            listed(b, &numbered)
        })?;
        b.run
            .record("pasted", json!({"folder": on_disk(&folder)?}))?;
        undo(
            b,
            "undo removes the pasted copy",
            |_| Ok(!numbered.exists()),
        )?;

        // Ctrl+X, then Ctrl+V onto a clash: Keep both numbers the moved file.
        b.settle("listed after the undo", |b| listed(b, &raw(&folder)))?;
        cursor_to(b, &raw(&folder))?;
        chord(&["ctrl"], "x")?;
        pause(0.3);
        b.run.goto(&clash)?;
        b.focus_file_view()?;
        chord(&["ctrl"], "v")?;
        b.settle("the conflict dialog asks", |b| {
            Ok(truthy(&b.key("popup_open")?))
        })?;
        pause(0.3);
        tap("Return")?; // Keep both, the primary action
        b.settle_for("Keep both moved the file", Duration::from_secs(10), |_| {
            Ok(clash_numbered.exists() && !raw(&folder).exists())
        })?;
        require(
            fs::read(&clash_numbered)? == b"RAW",
            "the moved file keeps its bytes",
        )?;
        require(fs::read(raw(&clash))? == b"OLD", "the clash is untouched")?;
        require(
            only(&clash, &[RAW, b"bad-\xff\xfe-2.txt"])?,
            format!("no other entry: {:?}", on_disk(&clash)?),
        )?;
        b.run
            .record("kept-both", json!({"clash": on_disk(&clash)?}))?;
        undo(b, "undo moves it back", |_| {
            Ok(raw(&folder).exists() && only(&clash, &[RAW])?)
        })?;
        require(
            fs::read(raw(&folder))? == b"RAW",
            "moved back with its bytes",
        )?;

        // Rename: an unchanged field renames nothing in either view, a typed
        // name renames, and undo gives the raw name back.
        b.run.goto(&folder)?;
        b.focus_file_view()?;
        b.settle("listed in the folder", |b| listed(b, &raw(&folder)))?;
        for view in ["Detail", "Thumb", "Detail"] {
            if b.key("view")? != view {
                tap("F4")?;
                b.settle(&format!("{view} view"), |b| Ok(b.key("view")? == view))?;
            }
            cursor_to(b, &raw(&folder))?;
            tap("F2")?;
            b.settle(&format!("rename open in {view}"), |b| {
                Ok(!b.key("renaming")?.is_null())
            })?;
            pause(0.3);
            tap("Return")?;
            b.settle("rename closed", |b| Ok(b.key("renaming")?.is_null()))?;
            pause(0.5);
            require(
                only(&folder, &[RAW, b"target"])?,
                format!(
                    "an unchanged field in {view} renamed nothing: {:?}",
                    on_disk(&folder)?
                ),
            )?;
        }
        cursor_to(b, &raw(&folder))?;
        tap("F2")?;
        b.settle("rename open again", |b| Ok(!b.key("renaming")?.is_null()))?;
        pause(0.3); // the stem selection lands on idle
        keys(&["good"])?;
        tap("Return")?;
        b.settle_for("renamed to good.txt", Duration::from_secs(10), |_| {
            only(&folder, &[b"good.txt", b"target"])
        })?;
        undo(b, "undo gives the raw name back", |_| {
            only(&folder, &[RAW, b"target"])
        })?;
        require(
            fs::read(raw(&folder))? == b"RAW",
            "renamed back with its bytes",
        )?;
        b.settle("the raw name is listed again", |b| listed(b, &raw(&folder)))?;
        b.run
            .record("renamed", json!({"folder": on_disk(&folder)?}))?;
        if on_disk(&folder)?.iter().any(|n| n == b"file") {
            return Err(Error::Assertion("a name was lost to \"file\"".into()));
        }
        Ok(())
    });
}
