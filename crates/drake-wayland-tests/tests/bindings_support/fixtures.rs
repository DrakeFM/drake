//! Files the bindings scenarios start from: the start config, the fake
//! terminal, the bookmarks, generated PDFs and the Markdown notes.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use harness::{array, wait_until, Error, Result, Run};

use super::{tap, Bindings};

/// Writes the config a window starts with, before launch: `mode` only.
pub(crate) fn prepare_config(run: &Run, mode: &str) -> Result<()> {
    let config = run.root.join("config/drake/drake.toml");
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(config, format!("[drake]\nmode = \"{mode}\"\n"))?;
    Ok(())
}

/// Installs the stand-in terminal emulator for `$TERMINAL` as
/// `<root>/fake-terminal/alacritty`, so Drake passes it alacritty's
/// working-directory flag: each start appends `<cwd>|<arguments>` to
/// `terminal-cwd.log` beside it and exits. Returns its path.
pub(crate) fn fake_terminal(root: &Path) -> Result<PathBuf> {
    let dir = root.join("fake-terminal");
    fs::create_dir_all(&dir)?;
    let script = dir.join("alacritty");
    fs::copy(env!("CARGO_BIN_EXE_bindings_terminal"), &script)?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

/// `path` as a `file://` URI, percent-encoded like Python's `Path.as_uri`.
pub(crate) fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/_.-~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

/// Writes `config/drake/bookmarks` (under `XDG_CONFIG_HOME`) with the fixture folders `A` and `B`.
pub(crate) fn bookmarks(run: &Run) -> Result<()> {
    let bookmarks = run.root.join("config/drake/bookmarks");
    if let Some(parent) = bookmarks.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        bookmarks,
        format!(
            "{} A fixture\n{} B fixture\n",
            file_uri(&run.a),
            file_uri(&run.b)
        ),
    )?;
    Ok(())
}

/// One page of [`write_pdf`].
pub(crate) enum PdfPage<'a> {
    /// Text lines: (y from the top, text) in 14 pt Helvetica.
    Lines(&'a [(u32, &'a str)]),
    /// Only a painted rectangle: no text layer, like a scan.
    Rect,
}

/// Writes a minimal A4 PDF of `pages`, no tools needed.
pub(crate) fn write_pdf(path: &Path, pages: &[PdfPage<'_>]) -> Result<()> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut kids = Vec::new();
    for page in pages {
        let stream = match page {
            PdfPage::Rect => "0 0 1 rg 100 100 200 200 re f".to_owned(),
            PdfPage::Lines(lines) => lines
                .iter()
                .map(|(y, text)| format!("BT /F1 14 Tf 72 {} Td ({text}) Tj ET", 842 - y))
                .collect::<Vec<_>>()
                .join(" "),
        };
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            objects.len()
        ));
        kids.push(objects.len());
    }
    let kids_text: Vec<String> = kids.iter().map(|k| format!("{k} 0 R")).collect();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids_text.join(" "),
        kids.len()
    );
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        let _ = write!(out, "{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    let xref = out.len();
    let _ = write!(out, "xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }
    let _ = write!(
        out,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    fs::write(path, out)?;
    Ok(())
}

/// Whether the window's last listing holds `path`.
pub(crate) fn listed(run: &mut Run, path: &Path) -> Result<bool> {
    let wanted = path.to_string_lossy();
    Ok(array(&run.inspect()?["paths"], "paths")?
        .iter()
        .any(|p| p.as_str() == Some(&*wanted)))
}

/// A Markdown document `A/notes.md` long enough to scroll and to find 80
/// matches in; written (and listed with F5) by whichever scenario needs it
/// first. Returns its path.
pub(crate) fn notes_fixture(b: &mut Bindings) -> Result<PathBuf> {
    let doc = b.run.a.join("notes.md");
    if !doc.exists() {
        let paragraphs: Vec<String> = (0..80)
            .map(|i| format!("Paragraph {i}: some text to scroll."))
            .collect();
        fs::write(&doc, format!("# Notes\n\n{}\n", paragraphs.join("\n\n")))?;
    }
    if !listed(&mut b.run, &doc)? {
        tap("F5")?;
        let shown = wait_until("notes.md listed", Duration::from_secs(5), || {
            listed(&mut b.run, &doc)
        });
        if let Err(Error::Timeout(_)) = shown {
            return Err(Error::Assertion(format!(
                "notes.md not listed: {} in {}",
                b.run.last["paths"], b.run.last["model_path"]
            )));
        }
        shown?;
    }
    Ok(doc)
}
