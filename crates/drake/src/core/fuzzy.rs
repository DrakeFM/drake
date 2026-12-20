use std::cell::RefCell;

pub use nucleo_matcher::pattern::Pattern;
use nucleo_matcher::pattern::{CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};

thread_local! {
    /// Reuse the matcher because constructing it allocates scratch buffers.
    static MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(Config::DEFAULT));
}

pub fn score(query: &str, candidate: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    score_compiled(&compile(query), candidate)
}

pub fn compile(query: &str) -> Pattern {
    compile_case(query, false)
}

pub fn compile_case(query: &str, sensitive: bool) -> Pattern {
    let case = if sensitive {
        CaseMatching::Respect
    } else {
        CaseMatching::Ignore
    };
    Pattern::parse(query, case, Normalization::Smart)
}

pub fn score_compiled(pattern: &Pattern, candidate: &str) -> Option<u32> {
    MATCHER.with(|m| {
        let mut m = m.borrow_mut();
        let mut buf = Vec::new();
        let haystack = Utf32Str::new(candidate, &mut buf);
        pattern.score(haystack, &mut m)
    })
}

pub fn byte_ranges(query: &str, candidate: &str) -> Vec<(u32, u32)> {
    if query.is_empty() {
        return Vec::new();
    }
    byte_ranges_compiled(&compile(query), candidate)
}

pub fn byte_ranges_compiled(pattern: &Pattern, candidate: &str) -> Vec<(u32, u32)> {
    let mut chars = MATCHER
        .with(|m| {
            let mut m = m.borrow_mut();
            let mut buf = Vec::new();
            let mut indices = Vec::new();
            let haystack = Utf32Str::new(candidate, &mut buf);
            pattern
                .indices(haystack, &mut m, &mut indices)
                .map(|_| indices)
        })
        .unwrap_or_default();
    chars.sort_unstable();
    chars.dedup();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut want = chars.into_iter().peekable();
    for (i, (byte, ch)) in candidate.char_indices().enumerate() {
        // Match indices and byte offsets are `u32`; nothing past that range can be highlighted.
        let (Ok(i), Ok(start), Ok(end)) = (
            u32::try_from(i),
            u32::try_from(byte),
            u32::try_from(byte + ch.len_utf8()),
        ) else {
            break;
        };
        if want.peek() != Some(&i) {
            continue;
        }
        want.next();
        match ranges.last_mut() {
            Some(last) if last.1 == start => last.1 = end,
            _ => ranges.push((start, end)),
        }
    }
    ranges
}

pub fn matches(query: &str, candidate: &str) -> bool {
    score(query, candidate).is_some()
}

pub fn rank<'a>(query: &str, candidates: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut scored: Vec<(&str, u32)> = candidates
        .into_iter()
        .filter_map(|c| score(query, c).map(|s| (c, s)))
        .collect();
    scored.sort_by_key(|&(_, s)| std::cmp::Reverse(s));
    scored.into_iter().map(|(c, _)| c).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_beats_scattered_subsequence() {
        let drake = score("dra", "drake").unwrap();
        let dirty = score("dra", "dirtyfrag").unwrap();
        assert!(
            drake > dirty,
            "prefix {drake} should beat subsequence {dirty}"
        );
    }

    #[test]
    fn byte_ranges_cover_the_matched_characters() {
        assert_eq!(byte_ranges("dra", "drake.txt"), vec![(0, 3)]);
        assert_eq!(byte_ranges("", "drake"), vec![]);
        assert_eq!(byte_ranges("xyz", "drake"), vec![]);
        let r = byte_ranges("café", "my café.txt");
        assert_eq!(r, vec![(3, 8)]);
        assert_eq!(&"my café.txt"[3..8], "café");
        let r = byte_ranges("dk", "drake");
        assert_eq!(r.len(), 2);
        assert!(score("dk", "drake").is_some());
    }

    #[test]
    fn rank_orders_prefix_first() {
        let out = rank("dra", ["dirtyfrag", "drake", "drawing"]);
        assert_eq!(out[0], "drake");
        assert_eq!(*out.last().unwrap(), "dirtyfrag");
    }

    #[test]
    fn case_insensitive() {
        assert!(matches("DRA", "drake"));
        assert!(matches("dra", "DRAKE"));
    }

    #[test]
    fn empty_query_matches_all_in_order() {
        assert_eq!(rank("", ["b", "a", "c"]), vec!["b", "a", "c"]);
        assert!(matches("", "anything"));
    }

    #[test]
    fn non_match_is_none() {
        assert!(score("xyz", "drake").is_none());
        assert!(!matches("xyz", "drake"));
    }
}
