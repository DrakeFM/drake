pub struct CompletionSplit {
    pub tilde: bool,
    pub dir_str: String,
    pub fragment: String,
}

pub fn split_completion_text(text: &str) -> Option<CompletionSplit> {
    let home = std::env::var("HOME").ok();
    let (read_text, tilde) = match tilde_expansion(text, home.as_deref()) {
        Some(expanded) => (expanded, true),
        None => (text.to_string(), false),
    };
    let slash_pos = read_text.rfind('/')?;
    let dir_str = read_text[..=slash_pos].to_string();
    let fragment = read_text[slash_pos + 1..].to_string();
    Some(CompletionSplit {
        tilde,
        dir_str,
        fragment,
    })
}

pub fn rank_completions(
    entries: &[(std::ffi::OsString, crate::core::effect::DType)],
    split: &CompletionSplit,
    include_files: bool,
) -> Vec<String> {
    let home = std::env::var("HOME").ok();
    let show_hidden = split.fragment.starts_with('.');
    let to_display = |full: String| -> String {
        match (split.tilde, &home) {
            (true, Some(h)) => full
                .strip_prefix(h.trim_end_matches('/'))
                .map(|r| format!("~{r}"))
                .unwrap_or(full),
            _ => full,
        }
    };
    let mut names: Vec<String> = entries
        .iter()
        .filter(|(_, dt)| include_files || *dt == crate::core::effect::DType::Dir)
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .filter(|name| show_hidden || !name.starts_with('.'))
        .collect();
    // Equal fuzzy scores tie-break alphabetically through the ranker's stable sort.
    names.sort_by_key(|a| a.to_lowercase());
    // Prefix/exact matches outrank scattered subsequences; empty fragments retain alphabetical order.
    let ranked = crate::core::fuzzy::rank(&split.fragment, names.iter().map(String::as_str));
    ranked
        .into_iter()
        .take(crate::tuning::layout::PATH_COMPLETIONS)
        .map(|name| to_display(format!("{}{}", split.dir_str, name)))
        .collect()
}

pub fn completion_query(typed: &str) -> std::borrow::Cow<'_, str> {
    if typed.contains('/') || typed.starts_with('~') {
        std::borrow::Cow::Borrowed(typed)
    } else {
        std::borrow::Cow::Owned(format!("/{typed}"))
    }
}

pub fn completion_segment_start(typed: &str) -> usize {
    completion_query(typed).rfind('/').map_or(0, |i| i + 1)
}

pub fn pop_segment(typed: &str) -> String {
    let base = typed.strip_suffix('/').unwrap_or(typed);
    match base.rfind('/') {
        Some(i) => base[..=i].to_string(),
        None => String::new(),
    }
}

pub fn display_tilde(path: &std::path::Path) -> String {
    display_tilde_with(path, std::env::var("HOME").ok().as_deref())
}

fn display_tilde_with(path: &std::path::Path, home: Option<&str>) -> String {
    let Some(home) = home
        .map(|h| h.trim_end_matches('/'))
        .filter(|h| !h.is_empty())
    else {
        return path.display().to_string();
    };
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

pub fn expand_tilde(text: &str) -> String {
    expand_tilde_with(text, std::env::var("HOME").ok().as_deref())
}

fn expand_tilde_with(text: &str, home: Option<&str>) -> String {
    tilde_expansion(text, home).unwrap_or_else(|| text.to_string())
}

/// `~` and `~/…` name the home folder; `~name` is another user's and is left alone.
fn tilde_expansion(text: &str, home: Option<&str>) -> Option<String> {
    let rest = text.strip_prefix('~')?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let home = home?.trim_end_matches('/');
    Some(if home.is_empty() && rest.is_empty() {
        "/".to_string()
    } else {
        format!("{home}{rest}")
    })
}

pub fn delete_char_range(s: &str, start: usize, end: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let end = end.min(chars.len());
    let start = start.min(end);
    chars[..start].iter().chain(chars[end..].iter()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilde_display_compares_components_and_never_panics() {
        let p = std::path::Path::new;
        assert_eq!(display_tilde_with(p("/home/u/x"), Some("/home/u")), "~/x");
        assert_eq!(display_tilde_with(p("/home/u"), Some("/home/u")), "~");
        assert_eq!(
            display_tilde_with(p("/home/u/\u{e4}"), Some("/home/u//")),
            "~/\u{e4}"
        );
        assert_eq!(
            display_tilde_with(p("/etc"), Some("/")),
            "/etc",
            "a root home shows no tilde"
        );
        assert_eq!(
            display_tilde_with(p("/home/user2"), Some("/home/u")),
            "/home/user2"
        );
    }

    #[test]
    fn only_a_bare_tilde_or_tilde_slash_expands() {
        assert_eq!(expand_tilde_with("~", Some("/home/u")), "/home/u");
        assert_eq!(expand_tilde_with("~/x", Some("/home/u")), "/home/u/x");
        assert_eq!(expand_tilde_with("~/x", Some("/home/u/")), "/home/u/x");
        assert_eq!(
            expand_tilde_with("~foo/x", Some("/home/u")),
            "~foo/x",
            "another user's home"
        );
        assert_eq!(expand_tilde_with("~/x", None), "~/x");
    }

    #[test]
    fn slashless_text_completes_under_root() {
        assert_eq!(completion_query(""), "/");
        assert_eq!(completion_query("oo"), "/oo");
        assert_eq!(completion_query("/oo"), "/oo");
        assert_eq!(completion_query("/home/x"), "/home/x");
        assert_eq!(completion_query("~/do"), "~/do");
    }

    #[test]
    fn pop_segment_takes_the_fragment_then_the_folder() {
        assert_eq!(pop_segment("/a/b/cd"), "/a/b/");
        assert_eq!(pop_segment("/a/b/"), "/a/");
        assert_eq!(pop_segment("/a/"), "/");
        assert_eq!(pop_segment("/"), "");
        assert_eq!(pop_segment("~/"), "");
        assert_eq!(pop_segment("~/do"), "~/");
        assert_eq!(pop_segment("oo"), "");
        assert_eq!(pop_segment(""), "");
    }

    #[test]
    fn segment_start_matches_the_query_prefix() {
        assert_eq!(completion_segment_start(""), 1);
        assert_eq!(completion_segment_start("oo"), 1);
        assert_eq!(completion_segment_start("/oo"), 1);
        assert_eq!(completion_segment_start("/home/x"), 6);
        assert_eq!(completion_segment_start("~/do"), 2);
    }
}
