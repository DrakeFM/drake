use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_term_bytes: usize,
    pub max_alternatives: usize,
    pub max_segments: usize,
}

impl Limits {
    pub fn tuned() -> Self {
        Self {
            max_term_bytes: crate::tuning::recursive::MAX_TERM_BYTES,
            max_alternatives: crate::tuning::recursive::MAX_ALTERNATIVES,
            max_segments: crate::tuning::recursive::MAX_SEGMENTS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseRule {
    Smart,
    Insensitive,
    Sensitive,
}

impl CaseRule {
    pub fn from_config(value: &str) -> Option<Self> {
        match value {
            "smart" => Some(Self::Smart),
            "insensitive" => Some(Self::Insensitive),
            "sensitive" => Some(Self::Sensitive),
            _ => None,
        }
    }

    pub fn sensitive_for(self, term: &str) -> bool {
        match self {
            Self::Smart => term.chars().any(char::is_uppercase),
            Self::Insensitive => false,
            Self::Sensitive => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermError {
    TooLong { max: usize },
    TooManyAlternatives { max: usize },
    TooManySegments { max: usize },
    EmptyAlternative,
    UnknownEscape(char),
    TrailingBackslash,
    TooManySlashes,
    LeadingDoubleSlash,
    TrailingDoubleSlash,
    OnlySlashes,
}

impl fmt::Display for TermError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::strings::msg_term_error(self))
    }
}

pub fn split_alternatives(term: &str, limits: Limits) -> Result<Vec<String>, TermError> {
    if term.len() > limits.max_term_bytes {
        return Err(TermError::TooLong {
            max: limits.max_term_bytes,
        });
    }
    let mut alternatives = Vec::new();
    let mut current = String::new();
    let mut chars = term.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(e @ ('|' | '\\')) => current.push(e),
                Some(other) => return Err(TermError::UnknownEscape(other)),
                None => return Err(TermError::TrailingBackslash),
            },
            '|' => {
                if current.is_empty() {
                    return Err(TermError::EmptyAlternative);
                }
                alternatives.push(std::mem::take(&mut current));
                if alternatives.len() >= limits.max_alternatives {
                    // The bar guarantees another alternative, even if empty.
                    return Err(TermError::TooManyAlternatives {
                        max: limits.max_alternatives,
                    });
                }
            }
            other => current.push(other),
        }
    }
    if current.is_empty() {
        return Err(TermError::EmptyAlternative);
    }
    alternatives.push(current);
    Ok(alternatives)
}

pub struct SearchTerm {
    text: String,
    alternatives: Vec<crate::core::fuzzy::Pattern>,
}

impl std::fmt::Debug for SearchTerm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SearchTerm").field(&self.text).finish()
    }
}

impl SearchTerm {
    pub fn compile(text: &str, limits: Limits, case: CaseRule) -> Result<Self, TermError> {
        let sensitive = case.sensitive_for(text);
        let alternatives = split_alternatives(text, limits)?
            .iter()
            .map(|a| crate::core::fuzzy::compile_case(a, sensitive))
            .collect();
        Ok(Self {
            text: text.to_string(),
            alternatives,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn score(&self, name: &str) -> Option<u32> {
        self.alternatives
            .iter()
            .filter_map(|p| crate::core::fuzzy::score_compiled(p, name))
            .max()
    }

    pub fn matches(&self, name: &str) -> bool {
        self.alternatives
            .iter()
            .any(|p| crate::core::fuzzy::score_compiled(p, name).is_some())
    }

    pub fn byte_ranges(&self, name: &str) -> Vec<(u32, u32)> {
        let best = self
            .alternatives
            .iter()
            .filter_map(|p| crate::core::fuzzy::score_compiled(p, name).map(|s| (s, p)))
            .fold(
                None::<(u32, &crate::core::fuzzy::Pattern)>,
                |acc, (s, p)| match acc {
                    Some((bs, _)) if bs >= s => acc,
                    _ => Some((s, p)),
                },
            );
        best.map_or_default(|(_, p)| crate::core::fuzzy::byte_ranges_compiled(p, name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub text: String,
    pub direct: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathAlt {
    pub anchored: bool,
    pub folders_only: bool,
    pub has_slash: bool,
    pub segments: Vec<Segment>,
}

pub fn parse_recursive(term: &str, limits: Limits) -> Result<Vec<PathAlt>, TermError> {
    split_alternatives(term, limits)?
        .iter()
        .map(|alt| parse_path_alt(alt, limits))
        .collect()
}

fn parse_path_alt(alt: &str, limits: Limits) -> Result<PathAlt, TermError> {
    let mut pieces: Vec<(usize, String)> = Vec::new();
    let mut run = 0usize;
    let mut text = String::new();
    let mut has_slash = false;
    for c in alt.chars() {
        if c == '/' {
            has_slash = true;
            if !text.is_empty() {
                pieces.push((run, std::mem::take(&mut text)));
                run = 0;
            }
            run = run.saturating_add(1); // The term byte limit bounds this run.
            if run >= 3 {
                return Err(TermError::TooManySlashes);
            }
        } else {
            text.push(c);
        }
    }
    if !text.is_empty() {
        pieces.push((run, text));
        run = 0;
    }
    let trailing = run;
    let Some(&(first_run, _)) = pieces.first() else {
        return Err(TermError::OnlySlashes);
    };
    let anchored = match first_run {
        0 => false,
        1 => true,
        _ => return Err(TermError::LeadingDoubleSlash),
    };
    let folders_only = match trailing {
        0 => false,
        1 => true,
        _ => return Err(TermError::TrailingDoubleSlash),
    };
    if pieces.len() > limits.max_segments {
        return Err(TermError::TooManySegments {
            max: limits.max_segments,
        });
    }
    let segments = pieces
        .into_iter()
        .enumerate()
        .map(|(i, (run, text))| Segment {
            text,
            direct: i > 0 && run == 2,
        })
        .collect();
    Ok(PathAlt {
        anchored,
        folders_only,
        has_slash,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Limits = Limits {
        max_term_bytes: 1024,
        max_alternatives: 16,
        max_segments: 32,
    };

    fn seg(text: &str, direct: bool) -> Segment {
        Segment {
            text: text.into(),
            direct,
        }
    }

    fn one(term: &str) -> PathAlt {
        let mut alts = parse_recursive(term, L).unwrap();
        assert_eq!(alts.len(), 1, "{term}");
        alts.remove(0)
    }

    #[test]
    fn alternatives_split_on_unescaped_bars() {
        assert_eq!(split_alternatives("sea", L).unwrap(), ["sea"]);
        assert_eq!(
            split_alternatives("src/sea|docs//readme", L).unwrap(),
            ["src/sea", "docs//readme"]
        );
        assert_eq!(split_alternatives(r"a\|b", L).unwrap(), ["a|b"]);
        assert_eq!(split_alternatives(r"a\\|b", L).unwrap(), [r"a\", "b"]);
        assert_eq!(split_alternatives(r"a\\\|b", L).unwrap(), [r"a\|b"]);
        assert_eq!(
            split_alternatives("my file|ä ö", L).unwrap(),
            ["my file", "ä ö"]
        );
    }

    #[test]
    fn every_malformed_alternative_is_rejected() {
        for (term, err) in [
            ("", TermError::EmptyAlternative),
            ("a||b", TermError::EmptyAlternative),
            ("|a", TermError::EmptyAlternative),
            ("a|", TermError::EmptyAlternative),
            (r"a\x", TermError::UnknownEscape('x')),
            (r"a\/b", TermError::UnknownEscape('/')),
            (r"a\ b", TermError::UnknownEscape(' ')),
            (r"a\", TermError::TrailingBackslash),
        ] {
            assert_eq!(split_alternatives(term, L), Err(err), "{term:?}");
        }
    }

    #[test]
    fn the_bounds_are_exact() {
        let at = "a".repeat(1024);
        assert!(split_alternatives(&at, L).is_ok());
        assert_eq!(
            split_alternatives(&format!("{at}a"), L),
            Err(TermError::TooLong { max: 1024 })
        );
        let sixteen = vec!["a"; 16].join("|");
        assert_eq!(split_alternatives(&sixteen, L).unwrap().len(), 16);
        assert_eq!(
            split_alternatives(&format!("{sixteen}|a"), L),
            Err(TermError::TooManyAlternatives { max: 16 })
        );
        let thirty_two = vec!["s"; 32].join("/");
        assert_eq!(one(&thirty_two).segments.len(), 32);
        assert_eq!(
            parse_recursive(&format!("{thirty_two}/s"), L),
            Err(TermError::TooManySegments { max: 32 })
        );
    }

    #[test]
    fn a_search_term_matches_any_alternative_and_highlights_the_best() {
        let compile = |t: &str, l| SearchTerm::compile(t, l, CaseRule::Smart);
        let t = compile("al|vi", L).unwrap();
        assert!(t.matches("alpha.txt") && t.matches("victim.txt") && !t.matches("zeta.txt"));
        assert_eq!(t.byte_ranges("victim.txt"), [(0, 2)]);
        let literal = compile(r"a\|b", L).unwrap();
        assert!(literal.matches("a|b.txt"));
        assert!(
            !literal.matches("abc"),
            "the escaped bar is part of the name"
        );
        assert_eq!(
            compile("al||vi", L).err(),
            Some(TermError::EmptyAlternative)
        );
        assert!(compile("^vi", L).unwrap().matches("victim.txt"));
        assert!(!compile("^ic", L).unwrap().matches("victim.txt"));
    }

    #[test]
    fn smartcase_decides_for_the_whole_term() {
        let t = |text: &str, case| SearchTerm::compile(text, L, case).unwrap();
        assert!(t("vic", CaseRule::Smart).matches("Victim.txt"));
        assert!(t("Vic", CaseRule::Smart).matches("Victim.txt"));
        assert!(!t("Vic", CaseRule::Smart).matches("victim.txt"));
        assert!(
            !t("al|Vic", CaseRule::Smart).matches("Alpha.txt"),
            "al respects case once the term has an uppercase letter"
        );
        assert!(t("Vic", CaseRule::Insensitive).matches("victim.txt"));
        assert!(!t("vic", CaseRule::Sensitive).matches("Victim.txt"));
        assert_eq!(CaseRule::from_config("smart"), Some(CaseRule::Smart));
        assert_eq!(CaseRule::from_config("Smart"), None);
    }

    #[test]
    fn the_protocol_table_parses() {
        assert_eq!(
            one("sea"),
            PathAlt {
                anchored: false,
                folders_only: false,
                has_slash: false,
                segments: vec![seg("sea", false)]
            }
        );
        assert_eq!(
            one("src/sea").segments,
            [seg("src", false), seg("sea", false)]
        );
        assert_eq!(
            one("src//sea").segments,
            [seg("src", false), seg("sea", true)]
        );
        assert_eq!(
            one("src//window/sea").segments,
            [seg("src", false), seg("window", true), seg("sea", false)]
        );
        let folders = one("sea/");
        assert!(folders.folders_only && folders.has_slash && !folders.anchored);
        let root = one("/sea");
        assert!(root.anchored && !root.folders_only);
        let both = one("/sea/");
        assert!(both.anchored && both.folders_only);
        let direct_folders = one("src//sea/");
        assert!(direct_folders.folders_only);
        assert_eq!(
            direct_folders.segments,
            [seg("src", false), seg("sea", true)]
        );
        assert_eq!(one("my file").segments, [seg("my file", false)]);
        assert_eq!(parse_recursive("src/sea|docs//readme", L).unwrap().len(), 2);
    }

    #[test]
    fn every_malformed_path_is_rejected() {
        for (term, err) in [
            ("src///sea", TermError::TooManySlashes),
            ("///sea", TermError::TooManySlashes),
            ("//src", TermError::LeadingDoubleSlash),
            ("src//", TermError::TrailingDoubleSlash),
            ("src///", TermError::TooManySlashes),
            ("/", TermError::OnlySlashes),
            ("//", TermError::OnlySlashes),
            ("a|/", TermError::OnlySlashes),
        ] {
            assert_eq!(parse_recursive(term, L), Err(err), "{term:?}");
        }
    }
}
