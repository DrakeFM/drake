use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Bulk {
    pub base: gtk4::Bitset,
    /// Rows inside `lo..=hi` the user unmarked: the range is split around
    /// them and stays open, so growing it never marks them again.
    pub holes: gtk4::Bitset,
    pub lo: u32,
    pub hi: u32,
    pub lo_path: PathBuf,
    pub hi_path: PathBuf,
    pub n_items: u32,
    pub cursor_gen: u64,
}

impl Bulk {
    pub fn absorb(&mut self, old_lo: u32, old_hi: u32, n: u32) {
        if self.hi > old_hi {
            while self.base.contains(self.hi) && self.hi + 1 < n && self.base.contains(self.hi + 1)
            {
                self.hi += 1;
            }
            self.base.remove_range_closed(old_hi + 1, self.hi);
        }
        if self.lo < old_lo {
            while self.base.contains(self.lo) && self.lo > 0 && self.base.contains(self.lo - 1) {
                self.lo -= 1;
            }
            self.base.remove_range_closed(self.lo, old_lo - 1);
        }
    }

    pub fn marks(&self) -> gtk4::Bitset {
        let marks = self.base.copy();
        marks.add_range_closed(self.lo, self.hi);
        marks.subtract(&self.holes);
        marks
    }

    /// The range split around rows unmarked inside it since its last step,
    /// when that is the only change: the same list and edge rows, no row
    /// newly marked, every unmarked row strictly between the edges, and the
    /// cursor on one of them (where the user unmarked it). An edge row
    /// unmarked, or any other change, gives `None`: the range is closed.
    pub fn split(
        &self,
        n_items: u32,
        path_at: impl Fn(u32) -> Option<PathBuf>,
        live_marks: &gtk4::Bitset,
        cursor: Option<u32>,
    ) -> Option<Bulk> {
        if self.n_items != n_items
            || path_at(self.lo).as_ref() != Some(&self.lo_path)
            || path_at(self.hi).as_ref() != Some(&self.hi_path)
        {
            return None;
        }
        let expected = self.marks();
        let gained = live_marks.copy();
        gained.subtract(&expected);
        let lost = expected;
        lost.subtract(live_marks);
        if !gained.is_empty()
            || lost.is_empty()
            || lost.minimum() <= self.lo
            || lost.maximum() >= self.hi
            || !cursor.is_some_and(|c| lost.contains(c))
        {
            return None;
        }
        let base = self.base.copy();
        base.subtract(&lost);
        let holes = self.holes.copy();
        holes.union(&lost);
        Some(Bulk {
            base,
            holes,
            ..self.clone()
        })
    }

    pub fn still_open(
        &self,
        n_items: u32,
        path_at: impl Fn(u32) -> Option<PathBuf>,
        live_marks: &gtk4::Bitset,
        cursor_gen: u64,
    ) -> bool {
        if self.n_items != n_items || self.cursor_gen != cursor_gen {
            return false;
        }
        if path_at(self.lo).as_ref() != Some(&self.lo_path)
            || path_at(self.hi).as_ref() != Some(&self.hi_path)
        {
            return false;
        }
        let expected = self.marks();
        let extra = live_marks.copy();
        extra.difference(&expected);
        expected.difference(live_marks);
        extra.is_empty() && expected.is_empty()
    }
}

pub(crate) fn step(
    lo: u32,
    hi: u32,
    n: u32,
    grow: bool,
    downward: bool,
    step: u32,
) -> Option<(u32, u32, u32)> {
    if n == 0 || lo > hi || hi >= n {
        return None;
    }
    let step = step.max(1);
    match (grow, downward) {
        (true, true) => {
            let k = step.min(n - 1 - hi);
            (k > 0).then(|| (lo, hi + k, hi + k))
        }
        (true, false) => {
            let k = step.min(lo);
            (k > 0).then(|| (lo - k, hi, lo - k))
        }
        // A shrink pulls the edge opposite the arrow inward.
        (false, true) => {
            let k = step.min(hi - lo);
            (k > 0).then(|| (lo + k, hi, lo + k))
        }
        (false, false) => {
            let k = step.min(hi - lo);
            (k > 0).then(|| (lo, hi - k, hi - k))
        }
    }
}

/// The holes of a range that now spans `lo..=hi`: rows outside it are no
/// longer part of the split.
pub(crate) fn holes_within(holes: &gtk4::Bitset, lo: u32, hi: u32) -> gtk4::Bitset {
    let within = gtk4::Bitset::new_empty();
    if lo <= hi {
        within.add_range_closed(lo, hi);
        within.intersect(holes);
    }
    within
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grow_moves_the_edge_in_the_arrow_direction() {
        assert_eq!(step(3, 3, 8, true, true, 1), Some((3, 4, 4)));
        assert_eq!(step(3, 3, 8, true, false, 1), Some((2, 3, 2)));
        assert_eq!(step(4, 4, 20, true, true, 5), Some((4, 9, 9)));
    }

    #[test]
    fn grow_stops_at_the_list_ends() {
        assert_eq!(step(3, 7, 8, true, true, 1), None);
        assert_eq!(step(0, 2, 8, true, false, 1), None);
        assert_eq!(step(3, 4, 8, true, true, 8), Some((3, 7, 7)));
        assert_eq!(step(3, 4, 8, true, false, 8), Some((0, 4, 0)));
    }

    #[test]
    fn shrink_pulls_the_opposite_edge_and_keeps_one_row() {
        assert_eq!(step(3, 6, 8, false, true, 1), Some((4, 6, 4)));
        assert_eq!(step(3, 6, 8, false, false, 1), Some((3, 5, 5)));
        assert_eq!(step(3, 6, 8, false, false, 10), Some((3, 3, 3)));
        assert_eq!(step(3, 3, 8, false, true, 1), None);
        assert_eq!(step(3, 3, 8, false, false, 1), None);
    }

    #[test]
    fn invalid_ranges_do_not_move() {
        assert_eq!(step(0, 0, 0, true, true, 1), None);
        assert_eq!(step(5, 4, 8, true, true, 1), None);
        assert_eq!(step(2, 8, 8, true, false, 1), None);
    }

    fn bulk(base: &[u32], lo: u32, hi: u32) -> Bulk {
        let b = gtk4::Bitset::new_empty();
        for &i in base {
            b.add(i);
        }
        Bulk {
            base: b,
            holes: gtk4::Bitset::new_empty(),
            lo,
            hi,
            lo_path: PathBuf::from(format!("/r{lo}")),
            hi_path: PathBuf::from(format!("/r{hi}")),
            n_items: 8,
            cursor_gen: 7,
        }
    }

    fn set(rows: &[u32]) -> gtk4::Bitset {
        let b = gtk4::Bitset::new_empty();
        for &i in rows {
            b.add(i);
        }
        b
    }

    fn rows(b: &gtk4::Bitset) -> Vec<u32> {
        (0..crate::window::saturating_u32(b.size()))
            .map(|i| b.nth(i))
            .collect()
    }

    #[test]
    #[ignore = "requires GTK display; run with --ignored --test-threads=1"]
    fn marks_and_closing() {
        gtk4::init().expect("GTK display");
        shrinking_keeps_earlier_marks();
        a_range_closes_when_the_list_marks_or_cursor_moved_on();
        stepping_into_a_block_merges_it();
        unmarking_inside_a_range_splits_it();
        only_an_unmarked_inner_row_at_the_cursor_splits();
    }

    fn grown(b: &Bulk, grow: bool, downward: bool) -> Bulk {
        let (lo, hi, _) = step(b.lo, b.hi, 8, grow, downward, 1).expect("a step");
        let mut next = Bulk {
            base: b.base.copy(),
            holes: holes_within(&b.holes, lo, hi),
            lo,
            hi,
            ..b.clone()
        };
        next.absorb(b.lo, b.hi, 8);
        next.lo_path = PathBuf::from(format!("/r{}", next.lo));
        next.hi_path = PathBuf::from(format!("/r{}", next.hi));
        next
    }

    fn unmarking_inside_a_range_splits_it() {
        let at = |i: u32| Some(PathBuf::from(format!("/r{i}")));
        let b = bulk(&[], 3, 6);
        let s = b
            .split(8, at, &set(&[3, 5, 6]), Some(4))
            .expect("unmarking 4 splits 3–6");
        assert_eq!(rows(&s.marks()), [3, 5, 6]);
        let down = grown(&s, true, true);
        assert_eq!(
            rows(&down.marks()),
            [3, 5, 6, 7],
            "growing down leaves 4 unmarked"
        );
        let up = grown(&s, true, false);
        assert_eq!(
            rows(&up.marks()),
            [2, 3, 5, 6],
            "growing up leaves 4 unmarked"
        );
        let mut shrunk = s.clone();
        for _ in 0..3 {
            shrunk = grown(&shrunk, false, false);
        }
        assert_eq!((shrunk.lo, shrunk.hi), (3, 3));
        assert_eq!(rows(&shrunk.marks()), [3]);
        assert!(
            shrunk.holes.is_empty(),
            "a hole outside the range is dropped"
        );
        let again = down
            .split(8, at, &set(&[3, 6, 7]), Some(5))
            .expect("a second row splits again");
        assert_eq!(rows(&again.marks()), [3, 6, 7]);
        let earlier = bulk(&[1, 5], 3, 6);
        let s = earlier
            .split(8, at, &set(&[1, 3, 4, 6]), Some(5))
            .expect("an earlier mark inside the range unmarked");
        assert_eq!(
            rows(&s.marks()),
            [1, 3, 4, 6],
            "the earlier mark goes with the split"
        );
    }

    fn only_an_unmarked_inner_row_at_the_cursor_splits() {
        let at = |i: u32| Some(PathBuf::from(format!("/r{i}")));
        let b = bulk(&[], 3, 6);
        assert!(
            b.split(8, at, &set(&[3, 4, 5]), Some(6)).is_none(),
            "an edge row"
        );
        assert!(
            b.split(8, at, &set(&[4, 5, 6]), Some(3)).is_none(),
            "an edge row"
        );
        assert!(
            b.split(8, at, &set(&[3, 5, 6]), Some(5)).is_none(),
            "the cursor elsewhere"
        );
        assert!(
            b.split(8, at, &set(&[1, 3, 5, 6]), Some(4)).is_none(),
            "another row marked too"
        );
        assert!(
            b.split(8, at, &set(&[3, 4, 5, 6]), Some(4)).is_none(),
            "nothing unmarked"
        );
        assert!(
            b.split(9, at, &set(&[3, 5, 6]), Some(4)).is_none(),
            "the list changed"
        );
    }

    fn stepping_into_a_block_merges_it() {
        let mut b = bulk(&[3, 5, 6, 7], 3, 3);
        b.hi = 4;
        b.absorb(3, 3, 10);
        assert_eq!((b.lo, b.hi), (3, 4), "touching merges nothing");
        assert_eq!(
            rows(&b.base),
            [3, 5, 6, 7],
            "the start row stays an earlier mark"
        );
        b.hi = 5;
        b.absorb(3, 4, 10);
        assert_eq!((b.lo, b.hi), (3, 7), "into the block: on to its far end");
        assert_eq!(rows(&b.base), [3], "merged marks are the range's now");
        b.hi = 4;
        assert_eq!(rows(&b.marks()), [3, 4], "shrinking gives merged rows back");
        let mut b = bulk(&[0, 1, 5], 6, 6);
        b.lo = 2;
        b.absorb(6, 6, 10);
        assert_eq!((b.lo, b.hi), (2, 6));
        assert_eq!(
            rows(&b.base),
            [0, 1],
            "5 passed over: merged; 0–1 only touched"
        );
        b.lo = 1;
        b.absorb(2, 6, 10);
        assert_eq!((b.lo, b.hi), (0, 6), "into 0–1: on to 0");
        assert_eq!(rows(&b.base), [] as [u32; 0]);
    }

    fn shrinking_keeps_earlier_marks() {
        let mut b = bulk(&[1, 5], 3, 6);
        assert_eq!(rows(&b.marks()), [1, 3, 4, 5, 6]);
        let (lo, hi, _) = step(b.lo, b.hi, 8, false, false, 2).unwrap();
        (b.lo, b.hi) = (lo, hi);
        assert_eq!(rows(&b.marks()), [1, 3, 4, 5]);
    }

    fn a_range_closes_when_the_list_marks_or_cursor_moved_on() {
        let b = bulk(&[1, 5], 3, 6);
        let at = |i: u32| Some(PathBuf::from(format!("/r{i}")));
        let live = set(&[1, 3, 4, 5, 6]);
        assert!(b.still_open(8, at, &live, 7));
        assert!(!b.still_open(8, at, &live, 8));
        assert!(!b.still_open(8, at, &set(&[0, 1, 2, 3, 4, 5, 6, 7]), 7));
        assert!(!b.still_open(8, at, &set(&[]), 7));
        assert!(!b.still_open(8, |i| Some(PathBuf::from(format!("/s{i}"))), &live, 7));
        assert!(!b.still_open(9, at, &live, 7));
    }
}
