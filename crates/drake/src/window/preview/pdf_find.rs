use super::pdf_session::wire::PtRect;

pub(super) const MAX_MATCHES: usize = 100_000;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Match {
    pub page: u32,
    pub rects: Vec<PtRect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FindStatus {
    pub matches: usize,
    pub current: Option<usize>,
    pub done: bool,
    pub capped: bool,
    pub no_text: bool,
}

#[derive(Debug)]
pub(super) struct FindRun {
    seq: u32,
    query: String,
    pages: u32,
    start_page: u32,
    in_flight: Option<u32>,
    next_page: u32,
    matches: Vec<Match>,
    current: Option<usize>,
    any_text: bool,
    capped: bool,
}

impl FindRun {
    pub(super) fn new(seq: u32, query: String, pages: u32, start_page: u32) -> Self {
        FindRun {
            seq,
            query,
            pages,
            start_page: start_page.min(pages.saturating_sub(1)),
            in_flight: None,
            next_page: 0,
            matches: Vec::new(),
            current: None,
            any_text: false,
            capped: false,
        }
    }

    pub(super) fn query(&self) -> &str {
        &self.query
    }

    pub(super) fn done(&self) -> bool {
        self.capped || (self.in_flight.is_none() && self.next_page >= self.pages)
    }

    pub(super) fn next_request(&mut self) -> Option<(u32, u32)> {
        if self.in_flight.is_some() || self.done() {
            return None;
        }
        let page = self.next_page;
        self.next_page += 1;
        self.in_flight = Some(page);
        Some((self.seq, page))
    }

    pub(super) fn on_found(
        &mut self,
        seq: u32,
        page: u32,
        has_text: bool,
        found: Vec<Vec<PtRect>>,
    ) -> (bool, bool) {
        if seq != self.seq || self.in_flight != Some(page) {
            return (false, false);
        }
        self.in_flight = None;
        self.any_text |= has_text;
        let first_here = self.matches.len();
        for rects in found {
            if self.matches.len() >= MAX_MATCHES {
                self.capped = true;
                break;
            }
            self.matches.push(Match { page, rects });
        }
        let before = self.current;
        if self.current.is_none() && page >= self.start_page && self.matches.len() > first_here {
            self.current = Some(first_here);
        }
        if self.current.is_none() && self.done() && !self.matches.is_empty() {
            self.current = Some(0);
        }
        (true, self.current != before)
    }

    pub(super) fn step(&mut self, forward: bool) -> bool {
        let (Some(cur), n) = (self.current, self.matches.len()) else {
            return false;
        };
        if n < 2 {
            return false;
        }
        self.current = Some(if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        });
        true
    }

    pub(super) fn current(&self) -> Option<&Match> {
        self.matches.get(self.current?)
    }

    pub(super) fn on_page(&self, page: u32) -> &[Match] {
        let start = self.matches.partition_point(|m| m.page < page);
        let end = self.matches.partition_point(|m| m.page <= page);
        &self.matches[start..end]
    }

    pub(super) fn matched_pages(&self) -> impl Iterator<Item = u32> + '_ {
        let mut last = None;
        self.matches
            .iter()
            .map(|m| m.page)
            .filter(move |p| last.replace(*p) != Some(*p))
    }

    pub(super) fn is_current(&self, m: &Match) -> bool {
        self.current().is_some_and(|c| std::ptr::eq(c, m))
    }

    pub(super) fn status(&self) -> FindStatus {
        let done = self.done();
        FindStatus {
            matches: self.matches.len(),
            current: self.current.map(|c| c + 1),
            done,
            capped: self.capped,
            no_text: done && !self.capped && !self.any_text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(n: usize) -> Vec<Vec<PtRect>> {
        (0..n)
            .map(|i| {
                let y = f64::from(u32::try_from(i).unwrap());
                vec![(0.0, y, 1.0, y + 1.0)]
            })
            .collect()
    }

    fn run_all(run: &mut FindRun, per_page: &[usize]) {
        while let Some((seq, page)) = run.next_request() {
            run.on_found(seq, page, true, hits(per_page[page as usize]));
        }
    }

    #[test]
    fn pages_are_asked_one_at_a_time_in_order() {
        let mut run = FindRun::new(1, "a".into(), 3, 0);
        assert_eq!(run.next_request(), Some((1, 0)));
        assert_eq!(run.next_request(), None, "one in flight");
        run.on_found(1, 0, true, Vec::new());
        assert_eq!(run.next_request(), Some((1, 1)));
        run.on_found(1, 1, true, Vec::new());
        assert_eq!(run.next_request(), Some((1, 2)));
        run.on_found(1, 2, true, Vec::new());
        assert_eq!(run.next_request(), None);
        assert!(run.done());
    }

    #[test]
    fn the_first_match_shown_is_the_first_from_the_page_in_view() {
        let mut run = FindRun::new(1, "a".into(), 8, 5);
        run_all(&mut run, &[10, 11, 20, 0, 0, 0, 3, 2]);
        let st = run.status();
        assert_eq!((st.current, st.matches), (Some(42), 46));
        assert_eq!(
            run.current().map(|m| m.page),
            Some(6),
            "page 5 has none: the next page's first"
        );
    }

    #[test]
    fn with_no_match_from_the_page_in_view_the_first_of_the_document_is_shown_at_the_end() {
        let mut run = FindRun::new(1, "a".into(), 4, 2);
        assert_eq!(run.next_request(), Some((1, 0)));
        run.on_found(1, 0, true, hits(2));
        assert_eq!(
            run.status().current,
            None,
            "page 0 is before the page in view"
        );
        run_all(&mut run, &[2, 0, 0, 0]);
        assert_eq!(run.status().current, Some(1), "wrapped to the first");
    }

    #[test]
    fn steps_wrap_over_the_matches() {
        let mut run = FindRun::new(1, "a".into(), 2, 0);
        run_all(&mut run, &[2, 1]);
        assert_eq!(run.status().current, Some(1));
        assert!(run.step(false));
        assert_eq!(
            run.status().current,
            Some(3),
            "back from the first is the last"
        );
        assert!(run.step(true));
        assert_eq!(run.status().current, Some(1));
        assert_eq!(run.on_page(1).len(), 1);
        assert_eq!(run.on_page(0).len(), 2);
        assert_eq!(run.on_page(7), []);
    }

    #[test]
    fn before_a_match_is_chosen_a_step_moves_nothing() {
        let mut run = FindRun::new(1, "a".into(), 3, 2);
        let (seq, page) = run.next_request().unwrap();
        run.on_found(seq, page, true, hits(3));
        assert!(!run.step(true));
        assert_eq!(run.status().current, None);
    }

    #[test]
    fn a_stale_answer_changes_nothing() {
        let mut run = FindRun::new(2, "a".into(), 3, 0);
        let (_, page) = run.next_request().unwrap();
        assert_eq!(
            run.on_found(1, page, true, hits(4)),
            (false, false),
            "an older query's"
        );
        assert_eq!(
            run.on_found(2, page + 1, true, hits(4)),
            (false, false),
            "a page not asked"
        );
        assert_eq!(run.status().matches, 0);
        assert_eq!(run.on_found(2, page, true, hits(1)), (true, true));
    }

    #[test]
    fn no_text_on_any_page_is_said_once_every_page_answered() {
        let mut run = FindRun::new(1, "a".into(), 2, 0);
        let (seq, page) = run.next_request().unwrap();
        run.on_found(seq, page, false, Vec::new());
        assert!(!run.status().no_text, "not every page answered");
        let (seq, page) = run.next_request().unwrap();
        run.on_found(seq, page, false, Vec::new());
        assert!(run.status().no_text);
        let mut run = FindRun::new(1, "a".into(), 2, 0);
        run_all(&mut run, &[0, 0]);
        assert!(!run.status().no_text, "text, just no match");
    }

    #[test]
    fn the_cap_ends_the_search() {
        let mut run = FindRun::new(1, "a".into(), 3, 0);
        let (seq, page) = run.next_request().unwrap();
        run.on_found(seq, page, true, hits(MAX_MATCHES + 5));
        let st = run.status();
        assert!(st.capped && st.done);
        assert_eq!(st.matches, MAX_MATCHES);
        assert_eq!(run.next_request(), None);
    }

    #[test]
    fn a_document_without_pages_is_done_at_once() {
        let mut run = FindRun::new(1, "a".into(), 0, 0);
        assert_eq!(run.next_request(), None);
        assert!(run.status().done);
    }
}
