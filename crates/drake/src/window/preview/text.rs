use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::Path;

use super::web::ThemeColors;
use super::{Preview, PreviewView, Renderer, ViewKind};

fn max_preview_lines() -> usize {
    crate::config::get().preview.max_text_lines
}
fn max_preview_bytes() -> usize {
    crate::config::get().preview.max_text_kib * 1024
}

pub struct TextRenderer;

const TEXT_VIEWS: &[PreviewView] = &[PreviewView {
    kind: ViewKind::Text,
    glyph: "Aa",
}];

impl Renderer for TextRenderer {
    fn views(&self) -> &'static [PreviewView] {
        TEXT_VIEWS
    }

    fn render(&self, path: &Path) -> Preview {
        let p = path.to_path_buf();
        Preview::HtmlStatus {
            load: Box::new(move |_cancel| {
                let (text, truncated, valid_utf8) = match read_head(&p) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Err(crate::strings::MSG_TEXT_BINARY.to_string()),
                    Err(e) => return Err(crate::strings::msg_text_cannot_read(e)),
                };
                let summary =
                    crate::strings::msg_preview_text(text.lines().count(), truncated, valid_utf8);
                let html = highlight_html(&p, &text, truncated)
                    .unwrap_or_else(|| plain_html(&text, truncated));
                Ok((html, summary))
            }),
        }
    }
}

fn line_numbers_on() -> bool {
    super::LINE_NUMBERS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "git")]
pub fn diff_page(diff: &str) -> (String, (u32, u32)) {
    (diff_html(diff), crate::git::diff_stat(diff))
}

#[cfg(feature = "git")]
fn diff_html(diff: &str) -> String {
    let numbers = super::LINE_NUMBERS.load(std::sync::atomic::Ordering::Relaxed);
    let mut body = String::new();
    let mut new_line: u32 = 0;
    let mut drawn_bytes = 0usize;
    let (max_lines, max_bytes) = (max_preview_lines(), max_preview_bytes());

    for (drawn_lines, line) in diff.split_inclusive('\n').enumerate() {
        if drawn_lines >= max_lines || drawn_bytes >= max_bytes {
            let _ = write!(
                body,
                "<span class=\"line\">{}</span>",
                html_escape(crate::strings::TEXT_TRUNCATED_MARKER.trim_start())
            );
            break;
        }
        drawn_bytes += line.len();
        let raw = line.strip_suffix('\n').unwrap_or(line);
        if raw.starts_with("diff --git")
            || raw.starts_with("index ")
            || raw.starts_with("--- ")
            || raw.starts_with("+++ ")
            || raw.starts_with("new file mode")
            || raw.starts_with("deleted file mode")
            || raw.starts_with("similarity index")
            || raw.starts_with("rename ")
        {
            continue;
        }

        let (cls, marker, content) = if raw.starts_with("@@") {
            if let Some(c) = parse_hunk_new_start(raw) {
                new_line = c;
            }
            ("hunk", ' ', raw)
        } else if let Some(rest) = raw.strip_prefix('+') {
            ("add", '+', rest)
        } else if let Some(rest) = raw.strip_prefix('-') {
            ("del", '-', rest)
        } else {
            ("ctx", ' ', raw.strip_prefix(' ').unwrap_or(raw))
        };

        let num_span = if numbers {
            let shows_number = matches!(cls, "ctx" | "add");
            let label = if shows_number {
                new_line.to_string()
            } else {
                String::new()
            };
            format!("<span class=\"lnum\">{}</span>", html_escape(&label))
        } else {
            String::new()
        };
        if numbers && matches!(cls, "ctx" | "add") {
            new_line += 1;
        }

        let _ = write!(
            body,
            "<span class=\"line diff-{cls}\" data-mark=\"{marker}\">{num_span}{}</span>",
            html_escape(content)
        );
    }
    diff_document(&body)
}

#[cfg(feature = "git")]
fn parse_hunk_new_start(header: &str) -> Option<u32> {
    let plus = header.split('+').nth(1)?;
    let num = plus.split([',', ' ']).next()?;
    num.parse().ok()
}

fn read_head(path: &Path) -> std::io::Result<Option<(String, bool, bool)>> {
    let mut reader = BufReader::new(std::fs::File::open(path)?);
    let mut out = String::new();
    let mut lines = 0usize;
    let mut valid_utf8 = true;
    let mut buf = Vec::new();
    let (max_lines, max_bytes) = (max_preview_lines(), max_preview_bytes());

    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(Some((out, false, valid_utf8)));
        }
        if buf.contains(&0) {
            return Ok(None);
        }
        valid_utf8 &= std::str::from_utf8(&buf).is_ok();
        out.push_str(&String::from_utf8_lossy(&buf));
        lines += 1;

        if lines >= max_lines || out.len() >= max_bytes {
            let more = reader.read_until(b'\n', &mut { Vec::new() })? > 0;
            return Ok(Some((out, more, valid_utf8)));
        }
    }
}

fn highlight_html(path: &Path, text: &str, truncated: bool) -> Option<String> {
    use syntect::util::LinesWithEndings;

    // Thread-local caches avoid repeated syntax loading; SyntaxSet is not Sync.
    thread_local! {
        static SYNTAXES: syntect::parsing::SyntaxSet =
            syntect::parsing::SyntaxSet::load_defaults_nonewlines();
        static THEMES: syntect::highlighting::ThemeSet =
            syntect::highlighting::ThemeSet::load_defaults();
    }

    SYNTAXES.with(|ss| {
        THEMES.with(|ts| {
            let syntax = path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(|ext| ss.find_syntax_by_extension(ext))
                .or_else(|| ss.find_syntax_by_first_line(text.lines().next().unwrap_or("")))?;

            let theme = &ts.themes[if theme_is_dark() {
                "base16-ocean.dark"
            } else {
                "base16-ocean.light"
            }];

            let mut hl = syntect::easy::HighlightLines::new(syntax, theme);
            let mut body = String::new();
            for line in LinesWithEndings::from(text) {
                let ranges = hl.highlight_line(line, ss).ok()?;
                let line_html = syntect::html::styled_line_to_highlighted_html(
                    &ranges[..],
                    syntect::html::IncludeBackground::No,
                )
                .ok()?;
                body.push_str("<span class=\"line\">");
                body.push_str(&line_html);
                body.push_str("</span>");
            }
            if truncated {
                let _ = write!(
                    body,
                    "<span class=\"line\">{}</span>",
                    html_escape(crate::strings::TEXT_TRUNCATED_MARKER.trim_start())
                );
            }

            Some(code_document(&body, theme))
        })
    })
}

fn plain_html(text: &str, truncated: bool) -> String {
    let mut body = String::new();
    for line in text.split_inclusive('\n') {
        body.push_str("<span class=\"line\">");
        body.push_str(&html_escape(line));
        body.push_str("</span>");
    }
    if truncated {
        let _ = write!(
            body,
            "<span class=\"line\">{}</span>",
            html_escape(crate::strings::TEXT_TRUNCATED_MARKER.trim_start())
        );
    }
    let t = ThemeColors::current();
    plain_document(&body, &t.bg, &t.fg)
}

fn theme_is_dark() -> bool {
    hex_luminance(&ThemeColors::current().bg).is_none_or(|l| l < 0.5)
}

fn hex_luminance(s: &str) -> Option<f32> {
    let h = s.trim().strip_prefix('#')?;
    let (r, g, b) = match h.len() {
        6 => (
            u8::from_str_radix(&h[0..2], 16).ok()?,
            u8::from_str_radix(&h[2..4], 16).ok()?,
            u8::from_str_radix(&h[4..6], 16).ok()?,
        ),
        3 => {
            let d = |c: &str| u8::from_str_radix(c, 16).ok().map(|v| v * 17);
            (d(&h[0..1])?, d(&h[1..2])?, d(&h[2..3])?)
        }
        _ => return None,
    };
    Some((0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) / 255.0)
}

fn code_document(body: &str, theme: &syntect::highlighting::Theme) -> String {
    let hex = |c: syntect::highlighting::Color| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
    let bg = theme
        .settings
        .background
        .map_or_else(|| "#2b303b".into(), hex);
    let fg = theme
        .settings
        .foreground
        .map_or_else(|| "#c0c5ce".into(), hex);
    document(body, &bg, &fg)
}

fn plain_document(body: &str, bg: &str, fg: &str) -> String {
    document(body, bg, fg)
}

fn document(body: &str, bg: &str, fg: &str) -> String {
    let numbers = line_numbers_on();
    let gutter_css = if numbers {
        "pre { counter-reset: line; } \
         .line::before { counter-increment: line; content: counter(line); \
             display: inline-block; width: 3.5em; margin-right: 1em; \
             text-align: right; opacity: 0.4; \
             -webkit-user-select: none; user-select: none; }"
    } else {
        ""
    };
    let selection = ThemeColors::current().selection_css();
    let css = format!(
        "html, body {{ margin: 0; background: {bg}; }} \
         pre {{ margin: 0; padding: 12px; font-family: monospace; font-size: 0.95em; \
                line-height: 1.4; color: {fg}; white-space: pre; \
                tab-size: 4; -moz-tab-size: 4; }} \
         .line {{ display: block; }} \
         {gutter_css} \
         {selection}"
    );
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>{css}</style></head>\
         <body><pre>{body}</pre></body></html>"
    )
}

#[cfg(feature = "git")]
fn diff_document(body: &str) -> String {
    let t = ThemeColors::current();
    let (bg, fg, dim) = (&t.bg, &t.fg, &t.fg_dim);
    let dark = theme_is_dark();
    let (add_bg, add_fg, del_bg, del_fg) = if dark {
        (
            "rgba(46,160,67,0.15)",
            "#3fb950",
            "rgba(248,81,73,0.15)",
            "#f85149",
        )
    } else {
        (
            "rgba(46,160,67,0.15)",
            "#1a7f37",
            "rgba(248,81,73,0.15)",
            "#cf222e",
        )
    };
    let css = format!(
        "html, body {{ margin: 0; background: {bg}; }} \
         pre {{ margin: 0; padding: 12px 0; font-family: monospace; font-size: 0.95em; \
                line-height: 1.4; color: {fg}; white-space: pre; \
                tab-size: 4; -moz-tab-size: 4; }} \
         .line {{ display: block; padding: 0 12px; }} \
         .line::before {{ content: attr(data-mark) \" \"; \
             display: inline-block; width: 1em; opacity: 0.7; \
             -webkit-user-select: none; user-select: none; }} \
         .lnum {{ display: inline-block; width: 3.5em; margin-right: 1em; \
             text-align: right; opacity: 0.4; \
             -webkit-user-select: none; user-select: none; }} \
         .diff-add {{ background: {add_bg}; color: {add_fg}; }} \
         .diff-del {{ background: {del_bg}; color: {del_fg}; }} \
         .diff-hunk {{ color: {dim}; }} \
         .diff-ctx {{ }} \
         {selection}",
        selection = t.selection_css()
    );
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>{css}</style></head>\
         <body><pre>{body}</pre></body></html>"
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn encoding_status_distinguishes_replacement_glyph_from_decode_loss() {
        let dir = std::path::PathBuf::from("target/tmp")
            .join(format!("text-status-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("text.txt");
        std::fs::write(&path, "one\ntwo �\n").unwrap();
        let (text, truncated, valid) = read_head(&path).unwrap().unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(!truncated);
        assert!(valid);
        std::fs::write(&path, b"one\ntwo \xff\n").unwrap();
        let (_, _, valid) = read_head(&path).unwrap().unwrap();
        assert!(!valid);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
