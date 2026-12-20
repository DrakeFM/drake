use std::path::Path;

use super::{Preview, PreviewView, Renderer, ViewKind};

pub struct WebRenderer;

const WEB_VIEWS: &[PreviewView] = &[
    PreviewView {
        kind: ViewKind::Reader,
        glyph: "¶",
    },
    PreviewView {
        kind: ViewKind::Text,
        glyph: "Aa",
    },
];

impl Renderer for WebRenderer {
    fn views(&self) -> &'static [PreviewView] {
        WEB_VIEWS
    }

    fn render(&self, path: &Path) -> Preview {
        let is_markdown = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown"));

        if is_markdown {
            // `ThemeColors::current()` reads the applied-theme snapshot without GTK, so it is safe on the worker.
            let p = path.to_path_buf();
            let base = path.parent().map(std::path::Path::to_path_buf);
            Preview::Html {
                load: Box::new(move |_cancel| match std::fs::read_to_string(&p) {
                    Ok(text) => Ok(markdown_to_html(&text, &ThemeColors::current())),
                    Err(e) => Err(crate::strings::msg_md_cannot_read(e)),
                }),
                base,
            }
        } else {
            match gtk4::glib::filename_to_uri(path, None) {
                Ok(uri) => Preview::Uri(uri.to_string()),
                Err(e) => Preview::Sync(super::error_widget(&crate::strings::msg_html_bad_path(e))),
            }
        }
    }
}

pub(super) struct ThemeColors {
    pub(super) bg: String,
    pub(super) bg_raised: String,
    pub(super) fg: String,
    pub(super) fg_dim: String,
    pub(super) accent: String,
    pub(super) fg_on_accent: String,
    pub(super) border: String,
}

impl ThemeColors {
    pub(super) fn current() -> Self {
        let vars = crate::config::active_theme_vars();
        let get = |k: &str| vars.get(k).cloned().unwrap_or_default();
        Self {
            bg: get("bg"),
            bg_raised: get("bg-raised"),
            fg: get("fg"),
            fg_dim: get("fg-dim"),
            accent: get("accent"),
            fg_on_accent: get("fg-on-accent"),
            border: get("border"),
        }
    }

    pub(super) fn selection_css(&self) -> String {
        format!(
            "::selection {{ background: {}; color: {}; }}",
            self.accent, self.fg_on_accent
        )
    }
}

fn markdown_to_html(text: &str, t: &ThemeColors) -> String {
    use pulldown_cmark::{html, Options, Parser};
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_FOOTNOTES);
    let parser = Parser::new_ext(text, opts);
    let mut body = String::with_capacity(text.len() * 2);
    html::push_html(&mut body, parser);
    themed_document(&body, t)
}

pub(super) fn themed_document(body: &str, t: &ThemeColors) -> String {
    let ThemeColors {
        bg,
        bg_raised,
        fg,
        fg_dim,
        accent,
        border,
        ..
    } = t;
    let selection = t.selection_css();
    let css = format!(
        "body {{ font-family: sans-serif; max-width: 46em; margin: 0 auto; padding: 1em; \
                 line-height: 1.55; color: {fg}; background: {bg}; }} \
         a {{ color: {accent}; }} \
         h1, h2 {{ border-bottom: 1px solid {border}; padding-bottom: 0.2em; }} \
         pre {{ background: {bg_raised}; padding: 0.7em; overflow-x: auto; border-radius: 4px; }} \
         code {{ background: {bg_raised}; padding: 0.1em 0.3em; border-radius: 3px; }} \
         pre code {{ padding: 0; }} \
         img {{ max-width: 100%; }} \
         table {{ border-collapse: collapse; }} \
         th, td {{ border: 1px solid {border}; padding: 0.3em 0.6em; }} \
         blockquote {{ border-left: 3px solid {border}; margin-left: 0; \
                       padding-left: 1em; color: {fg_dim}; }} \
         {selection}"
    );

    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>{css}</style></head>\
         <body>{body}</body></html>"
    )
}
