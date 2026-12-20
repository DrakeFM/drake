use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use super::web::{themed_document, ThemeColors};
use super::{Preview, PreviewView, Renderer, ViewKind};

pub fn pandoc_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        Command::new("pandoc")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

pub struct PandocRenderer {
    source_viewable: bool,
}

const READER: PreviewView = PreviewView {
    kind: ViewKind::Reader,
    glyph: "◫",
};
const TEXT: PreviewView = PreviewView {
    kind: ViewKind::Text,
    glyph: "Aa",
};

const VIEWS_READER_ONLY: &[PreviewView] = &[READER];
const VIEWS_DUAL: &[PreviewView] = &[READER, TEXT];

impl PandocRenderer {
    pub fn binary() -> Self {
        Self {
            source_viewable: false,
        }
    }
    pub fn text() -> Self {
        Self {
            source_viewable: true,
        }
    }
}

impl Renderer for PandocRenderer {
    fn views(&self) -> &'static [PreviewView] {
        if self.source_viewable {
            VIEWS_DUAL
        } else {
            VIEWS_READER_ONLY
        }
    }

    fn render(&self, path: &Path) -> Preview {
        let p = path.to_path_buf();
        // Explicit format avoids ambiguity in extensions such as `.wiki` and `.t`.
        let from = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(pandoc_input_format);
        // Snapshot theme colors off-loop; the base resolves adjacent images and extracted media.
        let base = path.parent().map(Path::to_path_buf);
        let extract_media = !self.source_viewable;
        Preview::Html {
            load: Box::new(move |cancel| convert(&p, from, extract_media, cancel)),
            base,
        }
    }
}

fn convert(
    path: &Path,
    from: Option<&'static str>,
    extract_media: bool,
    cancel: &super::Cancel,
) -> Result<String, String> {
    if !pandoc_available() {
        return Err(crate::strings::MSG_PANDOC_NOT_INSTALLED.to_string());
    }
    let mut cmd = Command::new("pandoc");
    if let Some(f) = from {
        cmd.arg("--from").arg(f);
    }
    // Without a cache directory, preserve document rendering and omit embedded images.
    if let Some(media) = extract_media
        .then(|| super::cache::cache_path(path, ".media"))
        .flatten()
    {
        let mut arg = std::ffi::OsString::from("--extract-media=");
        arg.push(media);
        cmd.arg(arg);
    }
    // Use an HTML fragment so Drake can apply its theme and document chrome.
    cmd.arg("--to").arg("html5").arg(path);

    let out = crate::core::process::output_unless(&mut cmd, &|| cancel.is_cancelled())
        .map_err(crate::strings::msg_pandoc_cannot_run)?
        .ok_or_else(|| crate::strings::MSG_PREVIEW_TASK_FAILED.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        return Err(crate::strings::msg_pandoc_failed(first));
    }
    let body = String::from_utf8_lossy(&out.stdout);
    Ok(themed_document(&body, &ThemeColors::current()))
}

fn pandoc_input_format(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "docx" => "docx",
        "odt" => "odt",
        "epub" => "epub",
        "rtf" => "rtf",
        "rst" => "rst",
        "org" => "org",
        "tex" | "latex" | "ltx" => "latex",
        "textile" => "textile",
        "wiki" | "mediawiki" => "mediawiki",
        "man" => "man",
        "docbook" | "dbk" => "docbook",
        "ipynb" => "ipynb",
        "fb2" => "fb2",
        "opml" => "opml",
        "typ" => "typst",
        _ => return None,
    })
}
