use std::fmt;
use std::time::SystemTime;

use slab::Slab;

pub use super::undo::{Breakage, Edit, MaybeErr};

pub type NodeId = usize;

struct Node<E> {
    edit: Option<E>,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    parent_sealed: bool,
    seq: u64,
    when: SystemTime,
}

pub struct History<E> {
    nodes: Slab<Node<E>>,
    cursor: NodeId,
    genesis: NodeId,
    next_seq: u64,
}

impl<E: Edit> Default for History<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: Edit> History<E> {
    pub fn new() -> Self {
        let mut nodes = Slab::new();
        let genesis = nodes.insert(Node {
            edit: None,
            parent: None,
            children: Vec::new(),
            parent_sealed: false,
            seq: 0,
            when: SystemTime::now(),
        });
        Self {
            nodes,
            cursor: genesis,
            genesis,
            next_seq: 1,
        }
    }

    pub fn edit(&mut self, target: &mut E::Target, mut edit: E) -> E::Output {
        let out = edit.edit(target);
        self.record_node(edit);
        out
    }

    fn record_node(&mut self, edit: E) -> NodeId {
        let seq = self.next_seq;
        self.next_seq += 1;
        let parent = self.cursor;
        let child = self.nodes.insert(Node {
            edit: Some(edit),
            parent: Some(parent), // one parent at birth preserves the tree invariant
            children: Vec::new(),
            parent_sealed: false,
            seq,
            when: SystemTime::now(),
        });
        // The newest child is the branch redo enters.
        self.nodes[parent].children.push(child);
        self.cursor = child;
        child
    }

    pub fn record(&mut self, edit: E) -> NodeId {
        self.record_node(edit)
    }

    pub fn undo(&mut self, target: &mut E::Target) -> Option<E::Output>
    where
        E::Output: MaybeErr,
    {
        if self.nodes[self.cursor].parent_sealed {
            return None;
        }
        let parent = self.nodes[self.cursor].parent?;

        let result = self.nodes[self.cursor]
            .edit
            .as_mut()
            .expect("non-genesis cursor carries an edit")
            .undo(target);

        self.apply_undo_breakage(parent, result.breakage());
        Some(result)
    }

    pub fn commit_undo(&mut self, breakage: Breakage) -> Option<Breakage> {
        if self.nodes[self.cursor].parent_sealed {
            return None;
        }
        let parent = self.nodes[self.cursor].parent?;
        self.apply_undo_breakage(parent, breakage);
        Some(breakage)
    }

    fn apply_undo_breakage(&mut self, parent: NodeId, breakage: Breakage) {
        match breakage {
            Breakage::None => self.cursor = parent,
            Breakage::Transient => {}
            Breakage::Permanent => self.nodes[self.cursor].parent_sealed = true,
        }
    }

    pub fn redo(&mut self, target: &mut E::Target) -> Option<E::Output>
    where
        E::Output: MaybeErr,
    {
        let fwd = self.nodes[self.cursor].children.last().copied()?;

        let result = self.nodes[fwd]
            .edit
            .as_mut()
            .expect("forward node carries an edit")
            .edit(target);

        self.apply_redo_breakage(fwd, result.breakage());
        Some(result)
    }

    pub fn commit_redo(&mut self, breakage: Breakage) -> Option<Breakage> {
        let fwd = self.nodes[self.cursor].children.last().copied()?;
        self.apply_redo_breakage(fwd, breakage);
        Some(breakage)
    }

    fn apply_redo_breakage(&mut self, fwd: NodeId, breakage: Breakage) {
        match breakage {
            Breakage::None => self.cursor = fwd,
            Breakage::Transient => {}
            Breakage::Permanent => {
                self.gc_subtree(fwd);
                self.nodes[self.cursor].children.retain(|&c| c != fwd);
            }
        }
    }

    pub fn len(&self) -> usize {
        let mut count = 0;
        let mut cur = self.cursor;
        while !self.nodes[cur].parent_sealed {
            match self.nodes[cur].parent {
                Some(p) => {
                    count += 1;
                    cur = p;
                }
                None => break,
            }
        }
        count
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn peek_undo(&self) -> Option<&E> {
        if self.nodes[self.cursor].parent_sealed {
            return None;
        }
        self.nodes[self.cursor].parent?;
        self.nodes[self.cursor].edit.as_ref()
    }

    pub fn seq_of(&self, node: NodeId) -> Option<u64> {
        self.nodes.get(node).map(|n| n.seq)
    }

    pub fn undo_target(&self) -> Option<NodeId> {
        let node = self.nodes.get(self.cursor)?;
        (!node.parent_sealed && node.parent.is_some()).then_some(self.cursor)
    }

    pub fn redo_target(&self) -> Option<NodeId> {
        self.nodes.get(self.cursor)?.children.last().copied()
    }

    pub fn peek_redo(&self) -> Option<&E> {
        let fwd = self.nodes[self.cursor].children.last().copied()?;
        self.nodes[fwd].edit.as_ref()
    }

    pub(crate) fn replace_prepared(&mut self, undo: bool, edit: E) {
        let node = if undo {
            Some(self.cursor)
        } else {
            self.nodes[self.cursor].children.last().copied()
        };
        if let Some(node) = node {
            if self.nodes[node].edit.is_some() {
                self.nodes[node].edit = Some(edit);
            }
        }
    }

    pub fn at_genesis(&self) -> bool {
        self.cursor == self.genesis
    }

    pub fn display(&self) -> HistoryDisplay<'_, E>
    where
        E: fmt::Display,
    {
        HistoryDisplay(self)
    }

    fn gc_subtree(&mut self, root: NodeId) {
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            let kids = std::mem::take(&mut self.nodes[n].children);
            stack.extend(kids);
            self.nodes.remove(n);
        }
    }
}

pub struct HistoryDisplay<'a, E>(&'a History<E>);

impl<E: Edit + fmt::Display> fmt::Display for HistoryDisplay<'_, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let h = self.0;
        writeln!(f, "undo history (depth {}):", h.len())?;
        let mut cur = Some(h.cursor);
        let mut came_from_child: Option<NodeId> = None;
        let mut first = true;
        while let Some(id) = cur {
            let node = &h.nodes[id];
            let marker = if first { "> " } else { "* " };
            match &node.edit {
                Some(e) => {
                    let secs = node
                        .when
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let (y, mo, d, h_, mi, s) = super::edit::secs_to_ymd_hms(secs);
                    write!(
                        f,
                        "{marker}#{} {:04}-{:02}-{:02} {:02}:{:02}:{:02}  {}",
                        node.seq, y, mo, d, h_, mi, s, e
                    )?;
                }
                None => write!(f, "{marker}(initial state)")?,
            }
            let extra = node
                .children
                .iter()
                .filter(|&&c| Some(c) != came_from_child)
                .count();
            if extra > 0 {
                write!(
                    f,
                    "  (+{extra} branch{})",
                    if extra == 1 { "" } else { "es" }
                )?;
            }
            writeln!(f)?;
            first = false;

            if node.parent_sealed {
                break;
            }
            came_from_child = Some(id);
            cur = node.parent;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(unused_must_use)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::{fs, io};

    struct Mock {
        label: char,
        fail_undo: Cell<bool>,
        fail_edit: Cell<bool>,
    }

    impl Mock {
        fn new(label: char) -> Self {
            Mock {
                label,
                fail_undo: Cell::new(false),
                fail_edit: Cell::new(false),
            }
        }
        fn failing_undo(label: char) -> Self {
            let m = Mock::new(label);
            m.fail_undo.set(true);
            m
        }
    }

    impl fmt::Display for Mock {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "mock {}", self.label)
        }
    }

    impl Edit for Mock {
        type Target = ();
        type Output = io::Result<()>;
        fn edit(&mut self, (): &mut ()) -> io::Result<()> {
            if self.fail_edit.get() {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("edit {} failed", self.label),
                ))
            } else {
                Ok(())
            }
        }
        fn undo(&mut self, (): &mut ()) -> io::Result<()> {
            if self.fail_undo.get() {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("undo {} failed", self.label),
                ))
            } else {
                Ok(())
            }
        }
    }

    fn h() -> History<Mock> {
        History::new()
    }

    #[test]
    fn seal_keeps_parent_side_history() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        let a = h.cursor;
        h.nodes[a].edit.as_ref().unwrap().fail_undo.set(true);
        let out = h.undo(&mut ());
        assert!(matches!(out, Some(Err(_))));
        assert!(h.nodes.get(h.genesis).is_some());
        assert_eq!(h.nodes.len(), 2);
        assert_eq!(h.nodes[a].parent, Some(h.genesis));
        assert!(h.nodes[a].parent_sealed);
        assert_eq!(h.cursor, a);
        assert!(h.undo(&mut ()).is_none());
        assert_eq!(h.len(), 0);
    }

    #[test]
    fn seal_frees_nothing() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        let a = h.cursor;
        h.edit(&mut (), Mock::new('b'));
        let b = h.cursor;
        h.undo(&mut ());
        h.edit(&mut (), Mock::new('d'));
        let d = h.cursor;
        h.undo(&mut ());
        assert_eq!(h.cursor, a);

        h.nodes[a].edit.as_ref().unwrap().fail_undo.set(true);
        assert!(matches!(h.undo(&mut ()), Some(Err(_))));

        assert!(h.nodes.get(h.genesis).is_some());
        assert!(h.nodes.get(a).is_some());
        assert!(h.nodes.get(b).is_some());
        assert!(h.nodes.get(d).is_some());
        assert_eq!(h.nodes.len(), 4);
        assert_eq!(h.nodes[a].parent, Some(h.genesis));
        assert!(h.nodes[a].parent_sealed);
    }

    #[test]
    fn gc_does_not_cross_cursor() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        let a = h.cursor;
        h.edit(&mut (), Mock::new('x'));
        let x = h.cursor;
        h.undo(&mut ());
        h.edit(&mut (), Mock::new('y'));
        let y = h.cursor;
        h.undo(&mut ());
        h.edit(&mut (), Mock::new('z'));
        let z = h.cursor;
        h.undo(&mut ());
        assert_eq!(h.cursor, a);
        h.nodes[z].edit.as_ref().unwrap().fail_edit.set(true);
        assert!(matches!(h.redo(&mut ()), Some(Err(_))));
        assert!(h.nodes.get(z).is_none());
        assert!(h.nodes.get(x).is_some());
        assert!(h.nodes.get(y).is_some());
        assert_eq!(h.cursor, a);
    }

    #[test]
    fn undo_stops_at_seal_with_reason() {
        let mut h = h();
        h.edit(&mut (), Mock::failing_undo('a'));
        let cursor_before = h.cursor;
        let len_before = h.len();
        let out = h.undo(&mut ());
        match out {
            Some(Err(e)) => assert!(e.to_string().contains("undo a failed")),
            other => panic!("expected Some(Err), got {other:?}"),
        }
        assert_eq!(h.cursor, cursor_before);
        assert_eq!(h.len(), 0);
        let _ = len_before;
    }

    #[test]
    fn transient_undo_error_does_not_seal_and_retries() {
        struct Flaky {
            fail_once: Cell<bool>,
        }
        impl fmt::Display for Flaky {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "flaky")
            }
        }
        impl Edit for Flaky {
            type Target = ();
            type Output = io::Result<()>;
            fn edit(&mut self, (): &mut ()) -> io::Result<()> {
                Ok(())
            }
            fn undo(&mut self, (): &mut ()) -> io::Result<()> {
                if self.fail_once.replace(false) {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "busy"))
                } else {
                    Ok(())
                }
            }
        }

        let mut h: History<Flaky> = History::new();
        h.edit(
            &mut (),
            Flaky {
                fail_once: Cell::new(true),
            },
        )
        .unwrap();
        let node = h.cursor;

        assert!(matches!(h.undo(&mut ()), Some(Err(_))));
        assert_eq!(
            h.cursor, node,
            "cursor must not move on a transient failure"
        );
        assert!(
            !h.nodes[node].parent_sealed,
            "a transient error must not seal"
        );

        assert!(matches!(h.undo(&mut ()), Some(Ok(()))));
        assert_eq!(h.cursor, h.genesis);
    }

    #[test]
    fn peek_reports_next_edit_without_running_it() {
        let mut h = h();
        assert!(h.peek_undo().is_none());
        assert!(h.peek_redo().is_none());

        h.edit(&mut (), Mock::new('a'));
        assert_eq!(h.peek_undo().map(|m| m.label), Some('a'));
        assert!(h.peek_redo().is_none());
        let before = h.cursor;
        assert_eq!(h.peek_undo().map(|m| m.label), Some('a'));
        assert_eq!(h.cursor, before, "peek must not move the cursor");

        h.undo(&mut ());
        assert!(h.peek_undo().is_none());
        assert_eq!(h.peek_redo().map(|m| m.label), Some('a'));

        h.redo(&mut ());
        h.nodes[h.cursor].parent_sealed = true;
        assert!(h.peek_undo().is_none(), "peek_undo must not cross a seal");
    }

    #[test]
    fn undo_stops_at_dead_end() {
        let mut h = h();
        assert!(h.undo(&mut ()).is_none());
        assert_eq!(h.cursor, h.genesis);
        assert_eq!(h.len(), 0);
    }

    #[test]
    fn recency_surface_picks_latest_branch() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        let a = h.cursor;
        h.edit(&mut (), Mock::new('b'));
        let b = h.cursor;
        h.undo(&mut ());
        h.edit(&mut (), Mock::new('c'));
        let c = h.cursor;
        h.undo(&mut ());
        assert_eq!(h.cursor, a);
        assert!(matches!(h.redo(&mut ()), Some(Ok(()))));
        assert_eq!(h.cursor, c);
        assert_ne!(h.cursor, b);
    }

    #[test]
    fn fork_on_edit_after_undo() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        let a = h.cursor;
        h.undo(&mut ());
        h.edit(&mut (), Mock::new('b'));
        let b = h.cursor;
        assert!(h.nodes.get(a).is_some());
        assert!(h.nodes.get(b).is_some());
        assert!(h.nodes[h.genesis].children.contains(&a));
        assert!(h.nodes[h.genesis].children.contains(&b));
        assert_eq!(*h.nodes[h.genesis].children.last().unwrap(), b);
    }

    #[test]
    fn redo_after_fork() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        let a = h.cursor;
        h.undo(&mut ());
        h.edit(&mut (), Mock::new('b'));
        let b = h.cursor;
        h.undo(&mut ());
        assert!(matches!(h.redo(&mut ()), Some(Ok(()))));
        assert_eq!(h.cursor, b);
        assert!(h.nodes.get(a).is_some());
    }

    #[test]
    fn len_counts_backward_spine() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        h.edit(&mut (), Mock::new('b'));
        h.edit(&mut (), Mock::new('c'));
        assert_eq!(h.len(), 3);
        h.undo(&mut ());
        assert_eq!(h.len(), 2);
        h.undo(&mut ());
        h.undo(&mut ());
        assert_eq!(h.len(), 0);
        h.edit(&mut (), Mock::new('d'));
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn display_renders_spine_and_branch_markers() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        h.undo(&mut ());
        h.edit(&mut (), Mock::new('b'));
        let s = format!("{}", h.display());
        assert!(s.contains("undo history (depth 1)"));
        assert!(s.contains("> "));
        assert!(s.contains("mock b"));
    }

    #[test]
    fn multiple_seals_on_junction() {
        let mut h = h();
        h.edit(&mut (), Mock::new('a'));
        let a = h.cursor;
        h.edit(&mut (), Mock::new('x'));
        let x = h.cursor;
        h.undo(&mut ());
        h.edit(&mut (), Mock::new('y'));
        let y = h.cursor;
        h.undo(&mut ());
        h.nodes[y].edit.as_ref().unwrap().fail_edit.set(true);
        assert!(matches!(h.redo(&mut ()), Some(Err(_))));
        assert!(h.nodes.get(y).is_none());
        assert_eq!(h.cursor, a);
        h.nodes[x].edit.as_ref().unwrap().fail_edit.set(true);
        assert!(matches!(h.redo(&mut ()), Some(Err(_))));
        assert!(h.nodes.get(x).is_none());
        assert_eq!(h.cursor, a);
        assert!(h.redo(&mut ()).is_none());
    }

    struct CountMock {
        undo_calls: std::rc::Rc<Cell<u32>>,
        edit_calls: std::rc::Rc<Cell<u32>>,
        result: Breakage,
    }
    impl CountMock {
        fn new(result: Breakage) -> Self {
            CountMock {
                undo_calls: std::rc::Rc::new(Cell::new(0)),
                edit_calls: std::rc::Rc::new(Cell::new(0)),
                result,
            }
        }
        fn out(&self) -> io::Result<()> {
            match self.result {
                Breakage::None => Ok(()),
                Breakage::Permanent => Err(io::Error::new(io::ErrorKind::NotFound, "gone")),
                Breakage::Transient => Err(io::Error::new(io::ErrorKind::PermissionDenied, "busy")),
            }
        }
    }
    impl fmt::Display for CountMock {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "count")
        }
    }
    impl Edit for CountMock {
        type Target = ();
        type Output = io::Result<()>;
        fn edit(&mut self, (): &mut ()) -> io::Result<()> {
            self.edit_calls.set(self.edit_calls.get() + 1);
            self.out()
        }
        fn undo(&mut self, (): &mut ()) -> io::Result<()> {
            self.undo_calls.set(self.undo_calls.get() + 1);
            self.out()
        }
    }

    #[test]
    fn record_moves_cursor_without_running_edit() {
        let mut h: History<CountMock> = History::new();
        let m = CountMock::new(Breakage::None);
        let (undo_calls, edit_calls) = (m.undo_calls.clone(), m.edit_calls.clone());
        h.record(m);
        assert_eq!(edit_calls.get(), 0, "record must not run edit()");
        assert_eq!(undo_calls.get(), 0);
        assert_eq!(h.len(), 1, "recorded node is on the spine");
        assert!(matches!(h.undo(&mut ()), Some(Ok(()))));
        assert_eq!(undo_calls.get(), 1, "the revert runs exactly once, on undo");
        assert_eq!(h.cursor, h.genesis);
    }

    #[test]
    fn record_forks_after_undo() {
        let mut h: History<CountMock> = History::new();
        h.record(CountMock::new(Breakage::None));
        let a = h.cursor;
        h.undo(&mut ());
        h.record(CountMock::new(Breakage::None));
        let b = h.cursor;
        assert!(h.nodes.get(a).is_some(), "old branch retained");
        assert!(h.nodes[h.genesis].children.contains(&a));
        assert!(h.nodes[h.genesis].children.contains(&b));
        assert_eq!(
            *h.nodes[h.genesis].children.last().unwrap(),
            b,
            "b is recency tail"
        );
    }

    #[test]
    fn commit_undo_none_moves_without_running() {
        let mut h: History<CountMock> = History::new();
        let m = CountMock::new(Breakage::None);
        let undo_calls = m.undo_calls.clone();
        h.record(m);
        assert_eq!(h.commit_undo(Breakage::None), Some(Breakage::None));
        assert_eq!(h.cursor, h.genesis, "cursor stepped back");
        assert_eq!(undo_calls.get(), 0, "commit_undo must not run the edit");
    }

    #[test]
    fn commit_undo_permanent_seals_without_running() {
        let mut h: History<CountMock> = History::new();
        let m = CountMock::new(Breakage::None);
        let undo_calls = m.undo_calls.clone();
        h.record(m);
        let node = h.cursor;
        assert_eq!(
            h.commit_undo(Breakage::Permanent),
            Some(Breakage::Permanent)
        );
        assert_eq!(h.cursor, node, "cursor did not move");
        assert!(h.nodes[node].parent_sealed, "edge sealed");
        assert!(h.nodes.get(h.genesis).is_some(), "parent side retained");
        assert_eq!(undo_calls.get(), 0);
        assert_eq!(h.len(), 0);
        assert!(
            h.commit_undo(Breakage::None).is_none(),
            "a sealed edge is a dead end"
        );
    }

    #[test]
    fn commit_undo_transient_holds_then_moves() {
        let mut h: History<CountMock> = History::new();
        h.record(CountMock::new(Breakage::None));
        let node = h.cursor;
        assert_eq!(
            h.commit_undo(Breakage::Transient),
            Some(Breakage::Transient)
        );
        assert_eq!(h.cursor, node, "transient holds the cursor");
        assert!(!h.nodes[node].parent_sealed, "transient never seals");
        assert_eq!(h.commit_undo(Breakage::None), Some(Breakage::None));
        assert_eq!(h.cursor, h.genesis);
    }

    #[test]
    fn commit_undo_dead_end_is_none() {
        let mut h: History<CountMock> = History::new();
        assert!(
            h.commit_undo(Breakage::None).is_none(),
            "genesis → dead end"
        );
        h.record(CountMock::new(Breakage::None));
        let node = h.cursor;
        h.nodes[node].parent_sealed = true;
        assert!(
            h.commit_undo(Breakage::None).is_none(),
            "sealed backward edge → None"
        );
    }

    #[test]
    fn commit_redo_none_moves_and_permanent_gcs() {
        let mut h: History<CountMock> = History::new();
        h.record(CountMock::new(Breakage::None));
        let a = h.cursor;
        h.undo(&mut ());
        let ec = h.nodes[a].edit.as_ref().unwrap().edit_calls.clone();
        assert_eq!(h.commit_redo(Breakage::None), Some(Breakage::None));
        assert_eq!(h.cursor, a, "commit_redo stepped forward");
        assert_eq!(ec.get(), 0, "commit_redo must not run edit()");
        h.undo(&mut ());
        assert_eq!(
            h.commit_redo(Breakage::Permanent),
            Some(Breakage::Permanent)
        );
        assert!(
            h.nodes.get(a).is_none(),
            "permanent redo GCs the dead branch"
        );
        assert_eq!(h.cursor, h.genesis);
        assert!(
            h.commit_redo(Breakage::None).is_none(),
            "no forward branch left"
        );
    }

    #[test]
    fn commit_undo_matches_undo_shape() {
        for b in [Breakage::None, Breakage::Transient, Breakage::Permanent] {
            let mut hu: History<CountMock> = History::new();
            hu.record(CountMock::new(Breakage::None));
            hu.record(CountMock::new(b));
            let u_out = hu.undo(&mut ());

            let mut hc: History<CountMock> = History::new();
            hc.record(CountMock::new(Breakage::None));
            hc.record(CountMock::new(b));
            let c_out = hc.commit_undo(b);

            assert_eq!(hu.cursor, hc.cursor, "cursor mismatch for {b:?}");
            assert_eq!(hu.len(), hc.len(), "len mismatch for {b:?}");
            assert_eq!(
                hu.nodes.len(),
                hc.nodes.len(),
                "node count mismatch for {b:?}"
            );
            assert_eq!(
                u_out.is_some(),
                c_out.is_some(),
                "some/none mismatch for {b:?}"
            );
            assert_eq!(
                hu.nodes[hu.cursor].parent_sealed, hc.nodes[hc.cursor].parent_sealed,
                "seal mismatch for {b:?}"
            );
        }
    }

    use crate::ops::edit::{mkdir_edit, FileEdit};

    fn scratch(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "drake-history-test-{}-{}-{}",
            tag,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn idempotency_interplay_with_fileedit() {
        let base = scratch("mkdir");
        let d = base.join("newdir");
        let mut h: History<FileEdit> = History::new();
        assert!(h.edit(&mut (), mkdir_edit(d.clone())).is_ok());
        assert!(d.is_dir());
        assert!(matches!(h.undo(&mut ()), Some(Ok(()))));
        assert!(!d.exists());
        assert!(matches!(h.redo(&mut ()), Some(Ok(()))));
        assert!(d.is_dir());
        assert!(matches!(h.undo(&mut ()), Some(Ok(()))));
        assert!(!d.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn trash_seal_on_emptied_trash() {
        struct Counting {
            undo_calls: std::rc::Rc<Cell<u32>>,
            fail: bool,
        }
        impl fmt::Display for Counting {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "counting")
            }
        }
        impl Edit for Counting {
            type Target = ();
            type Output = io::Result<()>;
            fn edit(&mut self, (): &mut ()) -> io::Result<()> {
                Ok(())
            }
            fn undo(&mut self, (): &mut ()) -> io::Result<()> {
                self.undo_calls.set(self.undo_calls.get() + 1);
                if self.fail {
                    Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "trashed file is missing (trash emptied)",
                    ))
                } else {
                    Ok(())
                }
            }
        }

        let behind_calls = std::rc::Rc::new(Cell::new(0u32));
        let mut h: History<Counting> = History::new();
        h.edit(
            &mut (),
            Counting {
                undo_calls: behind_calls.clone(),
                fail: false,
            },
        )
        .unwrap();
        h.edit(
            &mut (),
            Counting {
                undo_calls: std::rc::Rc::new(Cell::new(0)),
                fail: true,
            },
        )
        .unwrap();

        let cursor_at_break = h.cursor;
        let out = h.undo(&mut ());
        assert!(matches!(out, Some(Err(_))), "expected the failed restore");
        assert_eq!(
            h.cursor, cursor_at_break,
            "cursor must not advance past the break"
        );
        assert!(h.nodes[h.cursor].parent_sealed, "the broken edge is sealed");

        let out2 = h.undo(&mut ());
        assert!(out2.is_none(), "must not walk past the severed edge");
        assert_eq!(
            behind_calls.get(),
            0,
            "the edit behind the break was never reverted"
        );
    }
}
