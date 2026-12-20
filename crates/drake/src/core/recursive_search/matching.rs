use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use super::term::{parse_recursive, CaseRule, Limits, PathAlt, TermError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    Substring,
    Fuzzy,
    Mixed,
}

impl MatchMode {
    pub fn from_config(value: &str) -> Option<Self> {
        match value {
            "substring" => Some(Self::Substring),
            "fuzzy" => Some(Self::Fuzzy),
            "mixed" => Some(Self::Mixed),
            _ => None,
        }
    }

    fn kind_for(self, alt: &PathAlt) -> AtomKind {
        match self {
            Self::Substring => AtomKind::Substring,
            Self::Mixed if alt.has_slash => AtomKind::Substring,
            Self::Fuzzy | Self::Mixed => AtomKind::Fuzzy,
        }
    }
}

struct CompiledSeg {
    atom: Atom,
    direct: bool,
}

struct CompiledAlt {
    anchored: bool,
    folders_only: bool,
    segs: Vec<CompiledSeg>,
}

pub struct RecursiveQuery {
    alts: Vec<CompiledAlt>,
}

impl RecursiveQuery {
    pub fn compile(
        term: &str,
        mode: MatchMode,
        case: CaseRule,
        limits: Limits,
    ) -> Result<Self, TermError> {
        let case = if case.sensitive_for(term) {
            CaseMatching::Respect
        } else {
            CaseMatching::Ignore
        };
        let alts = parse_recursive(term, limits)?
            .into_iter()
            .map(|alt| {
                let kind = mode.kind_for(&alt);
                CompiledAlt {
                    anchored: alt.anchored,
                    folders_only: alt.folders_only,
                    segs: alt
                        .segments
                        .into_iter()
                        .map(|s| CompiledSeg {
                            atom: Atom::new(&s.text, case, Normalization::Smart, kind, false),
                            direct: s.direct,
                        })
                        .collect(),
                }
            })
            .collect();
        Ok(Self { alts })
    }
}

pub struct CandView<'a> {
    pub components: &'a [String],
    pub is_dir: bool,
}

pub struct Scratch {
    matcher: Matcher,
    utf32: Vec<char>,
    prev: Vec<bool>,
    cur: Vec<bool>,
}

impl Default for Scratch {
    fn default() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT),
            utf32: Vec::new(),
            prev: Vec::new(),
            cur: Vec::new(),
        }
    }
}

impl Scratch {
    fn compare(&mut self, atom: &Atom, text: &str) -> bool {
        let haystack = Utf32Str::new(text, &mut self.utf32);
        atom.score(haystack, &mut self.matcher).is_some()
    }
}

#[derive(Debug, Default)]
pub struct MatchCursor {
    alt: usize,
    seg: usize,
    comp: usize,
    seen: bool,
    seg_started: bool,
    pub work: u64,
}

impl MatchCursor {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn next_alt(&mut self) {
        self.alt += 1;
        self.seg = 0;
        self.comp = 0;
        self.seen = false;
        self.seg_started = false;
    }

    pub fn advance(
        &mut self,
        q: &RecursiveQuery,
        cand: &CandView<'_>,
        scratch: &mut Scratch,
        budget: &mut u32,
    ) -> Option<bool> {
        let comps = cand.components;
        'alts: while let Some(alt) = q.alts.get(self.alt) {
            let Some(name_at) = comps.len().checked_sub(1) else {
                self.next_alt();
                continue;
            };
            if alt.folders_only && !cand.is_dir {
                self.next_alt();
                continue;
            }
            let Some(last) = alt.segs.len().checked_sub(1) else {
                self.next_alt();
                continue;
            };
            // Preserve later reachable positions; a greedy match can miss valid paths.
            while self.seg < last {
                let Some(seg) = alt.segs.get(self.seg) else {
                    break;
                };
                if !self.seg_started {
                    scratch.cur.clear();
                    scratch.cur.resize(name_at, false);
                    self.comp = 0;
                    self.seen = false;
                    self.seg_started = true;
                }
                while self.comp < name_at {
                    let p = self.comp;
                    let allowed = if self.seg == 0 {
                        !alt.anchored || p == 0
                    } else if seg.direct {
                        p.checked_sub(1)
                            .is_some_and(|q| scratch.prev.get(q).copied().unwrap_or(false))
                    } else {
                        self.seen
                    };
                    if allowed {
                        if *budget == 0 {
                            return None;
                        }
                        *budget -= 1;
                        self.work = self.work.saturating_add(1);
                        let hit = comps.get(p).is_some_and(|c| scratch.compare(&seg.atom, c));
                        if let Some(slot) = scratch.cur.get_mut(p) {
                            *slot = hit;
                        }
                    }
                    if self.seg > 0 && scratch.prev.get(p).copied().unwrap_or(false) {
                        self.seen = true;
                    }
                    self.comp += 1;
                }
                std::mem::swap(&mut scratch.prev, &mut scratch.cur);
                self.seg += 1;
                self.seg_started = false;
                if !scratch.prev.iter().any(|&r| r) {
                    self.next_alt();
                    continue 'alts;
                }
            }
            let Some(seg) = alt.segs.get(last) else {
                self.next_alt();
                continue;
            };
            let allowed = if last == 0 {
                !alt.anchored || name_at == 0
            } else if seg.direct {
                name_at
                    .checked_sub(1)
                    .is_some_and(|q| scratch.prev.get(q).copied().unwrap_or(false))
            } else {
                scratch.prev.iter().take(name_at).any(|&r| r)
            };
            if allowed {
                if *budget == 0 {
                    return None;
                }
                *budget -= 1;
                self.work = self.work.saturating_add(1);
                if comps
                    .get(name_at)
                    .is_some_and(|c| scratch.compare(&seg.atom, c))
                {
                    return Some(true);
                }
            }
            self.next_alt();
        }
        Some(false)
    }
}

pub fn components(rel: &std::path::Path) -> Vec<String> {
    rel.iter()
        .map(|c| c.to_string_lossy().into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Limits = Limits {
        max_term_bytes: 1024,
        max_alternatives: 16,
        max_segments: 32,
    };

    fn q(term: &str, mode: MatchMode) -> RecursiveQuery {
        RecursiveQuery::compile(term, mode, CaseRule::Smart, L).unwrap()
    }

    fn run(query: &RecursiveQuery, rel: &str, is_dir: bool) -> (bool, u64) {
        let comps = components(std::path::Path::new(rel));
        let cand = CandView {
            components: &comps,
            is_dir,
        };
        let mut cursor = MatchCursor::default();
        let mut scratch = Scratch::default();
        let mut budget = u32::MAX;
        let hit = cursor
            .advance(query, &cand, &mut scratch, &mut budget)
            .expect("decided");
        (hit, cursor.work)
    }

    fn hits(term: &str, mode: MatchMode, paths: &[(&str, bool)]) -> Vec<String> {
        let query = q(term, mode);
        paths
            .iter()
            .filter(|(p, d)| run(&query, p, *d).0)
            .map(|(p, _)| p.to_string())
            .collect()
    }

    const TREE: &[(&str, bool)] = &[
        ("src", true),
        ("src/window", true),
        ("src/window/search.rs", false),
        ("src/window/views", true),
        ("src/window/views/seat.rs", false),
        ("src/exploit", true),
        ("src/exploit/suneagle.exe", false),
        ("src/core", true),
        ("src/core/research_notes.md", false),
        ("docs", true),
        ("docs/search.md", false),
        ("old-src", true),
        ("old-src/sea.txt", false),
        ("sea", true),
        ("search", true),
        ("search/inner.txt", false),
    ];

    #[test]
    fn the_protocol_table_in_substring() {
        let s = MatchMode::Substring;
        assert_eq!(
            hits("src/sea", s, TREE),
            [
                "src/window/search.rs",
                "src/window/views/seat.rs",
                "src/core/research_notes.md",
                "old-src/sea.txt"
            ],
            "suneagle needs fuzzy; old-src matches src by design"
        );
        assert_eq!(
            hits("src//sea", s, TREE),
            ["old-src/sea.txt"],
            "directly inside a src folder"
        );
        assert_eq!(
            hits("src//window/sea", s, TREE),
            ["src/window/search.rs", "src/window/views/seat.rs"]
        );
        assert_eq!(hits("sea/", s, TREE), ["sea", "search"], "folders only");
        assert_eq!(
            hits("/sea", s, TREE),
            ["sea", "search"],
            "directly below the root"
        );
        assert_eq!(hits("/sea/", s, TREE), ["sea", "search"]);
        assert_eq!(hits("src//sea/", s, TREE), Vec::<String>::new());
        assert_eq!(hits("src/sea|docs//search", s, TREE).len(), 5);
    }

    #[test]
    fn suneagle_by_setting() {
        let tree: &[(&str, bool)] = &[
            ("src/exploit/suneagle.exe", false),
            ("src/window/search.rs", false),
        ];
        assert_eq!(
            hits("src/sea", MatchMode::Substring, tree),
            ["src/window/search.rs"]
        );
        assert_eq!(hits("src/sea", MatchMode::Fuzzy, tree).len(), 2);
        assert_eq!(
            hits("src/sea", MatchMode::Mixed, tree),
            ["src/window/search.rs"],
            "with / mixed is substring"
        );
        assert_eq!(
            hits("sea", MatchMode::Mixed, tree).len(),
            2,
            "without / mixed is fuzzy"
        );
        assert_eq!(
            hits("sea", MatchMode::Substring, tree),
            ["src/window/search.rs"]
        );
    }

    #[test]
    fn a_trailing_slash_switches_mixed_to_substring_and_to_folders() {
        let tree: &[(&str, bool)] = &[("suneagle", true), ("search", true), ("seafile", false)];
        assert_eq!(
            hits("sea", MatchMode::Mixed, tree),
            ["suneagle", "search", "seafile"]
        );
        assert_eq!(hits("sea/", MatchMode::Mixed, tree), ["search"]);
    }

    #[test]
    fn special_characters_and_spaces_are_literal() {
        let tree: &[(&str, bool)] = &[
            ("my file.txt", false),
            ("myfile.txt", false),
            ("'quoted'", false),
            ("^caret", false),
            ("!bang", false),
        ];
        assert_eq!(hits("my file", MatchMode::Substring, tree), ["my file.txt"]);
        assert_eq!(
            hits("my file", MatchMode::Fuzzy, tree),
            ["my file.txt"],
            "a space is a character, not AND"
        );
        assert_eq!(hits("'quo", MatchMode::Substring, tree), ["'quoted'"]);
        assert_eq!(hits("^car", MatchMode::Substring, tree), ["^caret"]);
        assert_eq!(hits("!ba", MatchMode::Fuzzy, tree), ["!bang"]);
        assert!(
            hits("MY FILE", MatchMode::Substring, tree).is_empty(),
            "smartcase: uppercase respects case"
        );
        let insensitive =
            RecursiveQuery::compile("MY FILE", MatchMode::Substring, CaseRule::Insensitive, L)
                .unwrap();
        assert!(
            run(&insensitive, "my file.txt", false).0,
            "insensitive ignores case"
        );
        let upper: &[(&str, bool)] = &[
            ("src/Search.rs", false),
            ("src/search.rs", false),
            ("SRC/search.rs", false),
        ];
        assert_eq!(
            hits("src/sea", MatchMode::Substring, upper).len(),
            3,
            "all lowercase: case ignored"
        );
        assert_eq!(
            hits("src/Sea", MatchMode::Substring, upper),
            ["src/Search.rs"],
            "one uppercase: the whole term respects case"
        );
    }

    #[test]
    fn a_name_that_is_not_utf8_is_compared_lossily() {
        use std::os::unix::ffi::OsStrExt;
        let rel = std::path::Path::new(std::ffi::OsStr::from_bytes(b"dir/bad-\xff-sea.bin"));
        let comps = components(rel);
        let cand = CandView {
            components: &comps,
            is_dir: false,
        };
        let query = q("dir/sea", MatchMode::Substring);
        let mut budget = u32::MAX;
        let hit =
            MatchCursor::default().advance(&query, &cand, &mut Scratch::default(), &mut budget);
        assert_eq!(hit, Some(true));
    }

    #[test]
    fn direct_chains_find_a_later_occurrence_where_a_greedy_match_fails() {
        let tree: &[(&str, bool)] = &[("a/x/a/b/c.txt", false)];
        assert_eq!(hits("a//b/c", MatchMode::Substring, tree).len(), 1);
        assert_eq!(hits("a//b//c", MatchMode::Substring, tree).len(), 1);
        assert_eq!(hits("a//x//b", MatchMode::Substring, tree).len(), 0);
        assert_eq!(hits("/x/c", MatchMode::Substring, tree).len(), 0);
        assert_eq!(hits("/a//x/c", MatchMode::Substring, tree).len(), 1);
    }

    #[test]
    fn the_work_stays_within_segments_times_depth() {
        let query = q("a/b/c/d", MatchMode::Fuzzy);
        let rel = vec!["a"; 40].join("/") + "/d";
        let (hit, work) = run(&query, &rel, false);
        assert!(!hit);
        assert!(work <= 4 * 41, "{work}");
        let query = q("a/a/a/d", MatchMode::Fuzzy);
        let (hit, work) = run(&query, &rel, false);
        assert!(hit);
        assert!(work <= 4 * 41, "{work}");
    }

    #[test]
    fn a_hard_candidate_yields_inside_and_ends_the_same() {
        let alt = vec!["z"; 31].join("/") + "/q";
        let term = vec![alt.as_str(); 16].join("|");
        assert_eq!(term.len(), 1023, "within the 1,024-byte bound");
        let query = q(&term, MatchMode::Fuzzy);
        let rel = vec!["zaz"; 200].join("/");
        let comps = components(std::path::Path::new(&rel));
        let cand = CandView {
            components: &comps,
            is_dir: false,
        };
        let (whole, whole_work) = run(&query, &rel, false);
        let mut cursor = MatchCursor::default();
        let mut scratch = Scratch::default();
        let mut pendings = 0u32;
        let result = loop {
            let mut budget = 7u32;
            if let Some(hit) = cursor.advance(&query, &cand, &mut scratch, &mut budget) {
                break hit;
            }
            assert_eq!(budget, 0, "pending only with the budget spent");
            pendings += 1;
        };
        assert_eq!(result, whole);
        assert_eq!(
            cursor.work, whole_work,
            "the counter sums every alternative's comparisons"
        );
        assert!(pendings > 100, "{pendings}");
    }
}
