//! A window's undo history: a branching tree of operations with a cursor.
//!
//! An operation enters the tree when it starts, as a running entry at the
//! cursor, and the cursor moves onto it; entries therefore stand in start
//! order. It becomes undoable in place once it finishes (`Done`), leaves the
//! tree when it changed nothing (spliced out), or becomes a barrier when its
//! outcome is unknown. Undo takes the newest finished entry and passes the
//! running ones between it and the cursor; they are path-disjoint from it
//! (checked before the undo starts), so a committed undo moves the target
//! above them.
//!
//! Invariant: every node off the path genesis→cursor is `Done`; running
//! entries and barriers lie only on that path and their edges are never
//! sealed. `check_invariants` verifies it after every change of the tree.

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant, SystemTime};

use slab::Slab;
use uuid::Uuid;

pub use super::undo::{Breakage, Direction, Edit, MaybeErr};
use crate::write_lock::Conflict;

type NodeId = usize;

/// A running operation's entry.
#[derive(Clone, Debug)]
pub struct Running {
    pub job: Uuid,
    pub label: String,
    pub started: Instant,
}

enum Kind<E> {
    Genesis,
    Running(Running),
    Done(E),
    Barrier { label: String },
}

struct Node<E> {
    kind: Kind<E>,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    parent_sealed: bool,
    seq: u64,
    when: SystemTime,
}

/// How a running operation ended, for its entry.
pub enum Finish<E> {
    /// It committed `E`.
    Done(E),
    /// It changed nothing: cancelled, failed cleanly or rolled back.
    Nothing,
    /// What it changed is unknown.
    Unknown,
}

pub struct History<E> {
    nodes: Slab<Node<E>>,
    cursor: NodeId,
    genesis: NodeId,
    next_seq: u64,
    by_seq: HashMap<u64, NodeId>,
    running: HashMap<Uuid, u64>,
}

impl<E: Edit> Default for History<E> {
    fn default() -> Self {
        Self::new()
    }
}

/// What the walk from the cursor towards genesis reaches.
struct Walk {
    target: Option<NodeId>,
    skipped: Vec<NodeId>,
}

impl<E: Edit> History<E> {
    pub fn new() -> Self {
        let mut nodes = Slab::new();
        let genesis = nodes.insert(Node {
            kind: Kind::Genesis,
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
            by_seq: std::iter::once((0, genesis)).collect(),
            running: HashMap::new(),
        }
    }

    fn insert_at_cursor(&mut self, kind: Kind<E>) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let parent = self.cursor;
        let child = self.nodes.insert(Node {
            kind,
            parent: Some(parent),
            children: Vec::new(),
            parent_sealed: false,
            seq,
            when: SystemTime::now(),
        });
        // The newest child is the branch redo enters.
        self.nodes[parent].children.push(child);
        self.cursor = child;
        self.by_seq.insert(seq, child);
        seq
    }

    /// Enters job `job` as a running entry at the cursor, started `started`;
    /// returns its seq, the entry's public id.
    pub fn start_entry(&mut self, job: Uuid, label: String, started: Instant) -> u64 {
        if let Some(seq) = self.running.get(&job) {
            tracing::warn!(target: "drake::undo", %job, seq, "history: job already has a running entry");
            return *seq;
        }
        let seq = self.insert_at_cursor(Kind::Running(Running {
            job,
            label,
            started,
        }));
        self.running.insert(job, seq);
        tracing::debug!(target: "drake::undo", transition = "start", seq, %job, "history: entry");
        self.check_invariants("start");
        seq
    }

    /// Ends job `job`'s entry: `Done` in place, spliced out when nothing
    /// changed, a barrier when the outcome is unknown. Returns the seq of
    /// the `Done` entry. A job without an entry is an error; its committed
    /// edit is still recorded at the cursor, so no work is dropped.
    pub fn finish_entry(&mut self, job: Uuid, finish: Finish<E>) -> Option<u64> {
        let Some(seq) = self.running.remove(&job) else {
            tracing::error!(target: "drake::undo", %job, "history: a job finished without an entry");
            return match finish {
                Finish::Done(edit) => Some(self.record(edit)),
                Finish::Nothing | Finish::Unknown => None,
            };
        };
        let Some(&node) = self.by_seq.get(&seq) else {
            tracing::warn!(target: "drake::undo", %job, seq, "history: a running entry is missing from the tree");
            return match finish {
                Finish::Done(edit) => Some(self.record(edit)),
                Finish::Nothing | Finish::Unknown => None,
            };
        };
        let done = match finish {
            Finish::Done(edit) => {
                self.nodes[node].kind = Kind::Done(edit);
                tracing::debug!(target: "drake::undo", transition = "done", seq, %job, "history: entry");
                Some(seq)
            }
            Finish::Unknown => {
                let label = match &self.nodes[node].kind {
                    Kind::Running(r) => r.label.clone(),
                    _ => String::new(),
                };
                self.nodes[node].kind = Kind::Barrier { label };
                tracing::debug!(target: "drake::undo", transition = "barrier", seq, %job, "history: entry");
                None
            }
            Finish::Nothing => {
                self.splice(node);
                tracing::debug!(target: "drake::undo", transition = "spliced", seq, %job, "history: entry");
                None
            }
        };
        self.check_invariants("finish");
        done
    }

    /// Removes `node`; its children take its place in its parent's list, in
    /// order, and a cursor on it moves to the parent.
    fn splice(&mut self, node: NodeId) {
        let Some(parent) = self.nodes[node].parent else {
            tracing::warn!(target: "drake::undo", "history: refusing to splice genesis");
            return;
        };
        let children = std::mem::take(&mut self.nodes[node].children);
        for &c in &children {
            self.nodes[c].parent = Some(parent);
        }
        let siblings = &mut self.nodes[parent].children;
        if let Some(i) = siblings.iter().position(|&c| c == node) {
            siblings.splice(i..=i, children);
        } else {
            tracing::warn!(target: "drake::undo", "history: spliced node missing from its parent");
            siblings.extend(children);
        }
        if self.cursor == node {
            self.cursor = parent;
        }
        let removed = self.nodes.remove(node);
        self.by_seq.remove(&removed.seq);
    }

    /// Records a committed edit at the cursor without running it.
    pub fn record(&mut self, edit: E) -> u64 {
        let seq = self.insert_at_cursor(Kind::Done(edit));
        self.check_invariants("record");
        seq
    }

    fn walk_undo(&self) -> Walk {
        let mut skipped = Vec::new();
        let mut cur = self.cursor;
        loop {
            let node = &self.nodes[cur];
            match &node.kind {
                Kind::Genesis | Kind::Barrier { .. } => break,
                Kind::Running(_) => skipped.push(cur),
                Kind::Done(_) => {
                    let target = (!node.parent_sealed && node.parent.is_some()).then_some(cur);
                    return Walk { target, skipped };
                }
            }
            match node.parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        Walk {
            target: None,
            skipped,
        }
    }

    fn redo_node(&self) -> Option<NodeId> {
        let last = self.nodes[self.cursor].children.last().copied()?;
        matches!(self.nodes[last].kind, Kind::Done(_)).then_some(last)
    }

    /// The edit of the `Done` entry `seq`.
    pub fn edit_at(&self, seq: u64) -> Option<&E> {
        let node = self.nodes.get(*self.by_seq.get(&seq)?)?;
        match &node.kind {
            Kind::Done(edit) => Some(edit),
            _ => None,
        }
    }

    /// The seq of job `job`'s running entry.
    pub fn running_seq(&self, job: Uuid) -> Option<u64> {
        self.running.get(&job).copied()
    }

    /// The running entry `seq`.
    pub fn running_at(&self, seq: u64) -> Option<&Running> {
        match &self.nodes.get(*self.by_seq.get(&seq)?)?.kind {
            Kind::Running(r) => Some(r),
            _ => None,
        }
    }

    /// Replaces the edit of the `Done` entry `seq` with the one a reversal
    /// prepared.
    pub(crate) fn replace_prepared_at(&mut self, seq: u64, edit: E) {
        let Some(&node) = self.by_seq.get(&seq) else {
            tracing::warn!(target: "drake::undo", seq, "history: prepared edit for an entry that is gone");
            return;
        };
        match &mut self.nodes[node].kind {
            Kind::Done(old) => *old = edit,
            _ => {
                tracing::warn!(target: "drake::undo", seq, "history: prepared edit for an entry that is not done");
            }
        }
    }

    /// Commits an undo of the `Done` entry `seq`, pinned when the undo started
    /// with the running entries `skipped` above it. `Breakage::None` moves the
    /// target above the entries between it and the cursor (the pinned skipped
    /// ones that still exist) and the cursor onto the newest of them, or onto
    /// the target's parent; `Transient` changes nothing; `Permanent` seals the
    /// target's edge in place.
    pub fn commit_undo_at(
        &mut self,
        seq: u64,
        skipped: &[u64],
        breakage: Breakage,
    ) -> Option<Breakage> {
        let Some(&p) = self.by_seq.get(&seq) else {
            tracing::warn!(target: "drake::undo", seq, "history: undo target is gone");
            return None;
        };
        if !matches!(self.nodes[p].kind, Kind::Done(_)) || self.nodes[p].parent_sealed {
            tracing::warn!(target: "drake::undo", seq, "history: undo target is not an unsealed finished entry");
            return None;
        }
        let q = self.nodes[p].parent?;
        let mut chain = Vec::new();
        let mut cur = self.cursor;
        while cur != p {
            chain.push(cur);
            let Some(parent) = self.nodes[cur].parent else {
                tracing::warn!(target: "drake::undo", seq, "history: undo target is not on the cursor's path");
                return None;
            };
            cur = parent;
        }
        chain.reverse();
        let unpinned: Vec<u64> = chain
            .iter()
            .map(|&n| self.nodes[n].seq)
            .filter(|s| !skipped.contains(s))
            .collect();
        if !unpinned.is_empty() {
            tracing::warn!(target: "drake::undo", seq, ?unpinned, "history: entries between the undo target and the cursor were not checked when it started");
        }
        match breakage {
            Breakage::None => match (chain.first().copied(), chain.last().copied()) {
                (Some(r1), Some(rk)) => {
                    if let Some(i) = self.nodes[q].children.iter().position(|&c| c == p) {
                        self.nodes[q].children[i] = r1;
                    }
                    self.nodes[r1].parent = Some(q);
                    self.nodes[p].children.retain(|&c| c != r1);
                    let above = std::mem::take(&mut self.nodes[rk].children);
                    for &c in &above {
                        self.nodes[c].parent = Some(p);
                    }
                    self.nodes[p].children.extend(above);
                    self.nodes[rk].children = vec![p];
                    self.nodes[p].parent = Some(rk);
                    self.cursor = rk;
                    let moved: Vec<u64> = chain.iter().map(|&n| self.nodes[n].seq).collect();
                    tracing::debug!(target: "drake::undo", transition = "commuted", seq, above = ?moved, "history: entry");
                }
                _ => self.cursor = q,
            },
            Breakage::Transient => {}
            Breakage::Permanent => self.nodes[p].parent_sealed = true,
        }
        self.check_invariants("commit undo");
        Some(breakage)
    }

    /// Commits a redo of the `Done` entry `seq`, a child of the cursor.
    pub fn commit_redo_at(&mut self, seq: u64, breakage: Breakage) -> Option<Breakage> {
        let Some(&d) = self.by_seq.get(&seq) else {
            tracing::warn!(target: "drake::undo", seq, "history: redo target is gone");
            return None;
        };
        if self.nodes[d].parent != Some(self.cursor) || !matches!(self.nodes[d].kind, Kind::Done(_))
        {
            tracing::warn!(target: "drake::undo", seq, "history: redo target is not a finished child of the cursor");
            return None;
        }
        match breakage {
            Breakage::None => self.cursor = d,
            Breakage::Transient => {}
            Breakage::Permanent => {
                self.gc_subtree(d);
                let cursor = self.cursor;
                self.nodes[cursor].children.retain(|&c| c != d);
            }
        }
        self.check_invariants("commit redo");
        Some(breakage)
    }

    /// The number of finished entries undo can reach.
    pub fn len(&self) -> usize {
        let mut count = 0;
        let mut cur = self.cursor;
        loop {
            let node = &self.nodes[cur];
            match &node.kind {
                Kind::Genesis | Kind::Barrier { .. } => break,
                Kind::Running(_) => {}
                Kind::Done(_) => {
                    if node.parent_sealed {
                        break;
                    }
                    count += 1;
                }
            }
            match node.parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        count
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
            let removed = self.nodes.remove(n);
            self.by_seq.remove(&removed.seq);
            if let Kind::Running(r) = removed.kind {
                tracing::warn!(target: "drake::undo", job = %r.job, seq = removed.seq, "history: a running entry was in a discarded branch");
                self.running.remove(&r.job);
            }
        }
    }

    /// The violations of the tree's invariants; empty when it is sound.
    fn violations(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut on_path = std::collections::HashSet::new();
        let mut cur = Some(self.cursor);
        let mut steps = 0usize;
        while let Some(n) = cur {
            if !self.nodes.contains(n) {
                out.push(format!("cursor path reaches missing node {n}"));
                break;
            }
            on_path.insert(n);
            cur = self.nodes[n].parent;
            steps += 1;
            if steps > self.nodes.len() {
                out.push("cycle on the cursor path".into());
                break;
            }
        }
        if !on_path.contains(&self.genesis) {
            out.push("cursor path does not reach genesis".into());
        }
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![self.genesis];
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                out.push(format!("node {n} reached twice"));
                continue;
            }
            let node = &self.nodes[n];
            for &c in &node.children {
                match self.nodes.get(c) {
                    Some(child) if child.parent == Some(n) => stack.push(c),
                    Some(_) => out.push(format!("child {c} of {n} names another parent")),
                    None => out.push(format!("child {c} of {n} is missing")),
                }
            }
            match &node.kind {
                Kind::Genesis if n != self.genesis => out.push(format!("second genesis {n}")),
                Kind::Running(r) => {
                    if !on_path.contains(&n) {
                        out.push(format!(
                            "running entry #{} is off the cursor path",
                            node.seq
                        ));
                    }
                    if node.parent_sealed {
                        out.push(format!("running entry #{} has a sealed edge", node.seq));
                    }
                    if self.running.get(&r.job) != Some(&node.seq) {
                        out.push(format!("running entry #{} is not indexed", node.seq));
                    }
                }
                Kind::Barrier { .. } => {
                    if !on_path.contains(&n) {
                        out.push(format!("barrier #{} is off the cursor path", node.seq));
                    }
                    if node.parent_sealed {
                        out.push(format!("barrier #{} has a sealed edge", node.seq));
                    }
                }
                _ => {}
            }
            if self.by_seq.get(&node.seq) != Some(&n) {
                out.push(format!("entry #{} is not indexed by its seq", node.seq));
            }
        }
        if seen.len() != self.nodes.len() {
            out.push(format!(
                "{} node(s) unreachable from genesis",
                self.nodes.len().saturating_sub(seen.len())
            ));
        }
        if self.by_seq.len() != self.nodes.len() {
            out.push("the seq index does not match the tree".into());
        }
        for (job, seq) in &self.running {
            let running = self
                .by_seq
                .get(seq)
                .and_then(|&n| self.nodes.get(n))
                .is_some_and(|n| matches!(&n.kind, Kind::Running(r) if r.job == *job));
            if !running {
                out.push(format!(
                    "job {job} indexes #{seq}, which is not its running entry"
                ));
            }
        }
        out
    }

    fn check_invariants(&self, after: &str) {
        let violations = self.violations();
        if !violations.is_empty() {
            tracing::warn!(target: "drake::undo", after, ?violations, "history: invariant violated");
            #[cfg(test)]
            panic!("history invariant violated after {after}: {violations:?}");
        }
    }
}

/// What an undo or redo may not start behind.
#[derive(Clone, Debug, Default)]
pub struct Fence {
    /// A reversal of this window runs.
    pub reversal_running: bool,
    /// A reversal that failed transiently and keeps its recovery data: its
    /// direction and the target and skipped entries pinned when it started.
    pub pending: Option<Pin>,
}

/// The target of a reversal, fixed when it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub direction: Direction,
    pub target: u64,
    pub skipped: Vec<u64>,
}

/// Why an undo or redo is fenced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fenced {
    ReversalRunning,
    PendingOtherDirection,
}

/// What an undo or redo request does now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Reverse entry `seq`, passing the running entries `skipped`.
    Target {
        seq: u64,
        skipped: Vec<u64>,
    },
    /// Wait for job `job` (entry `seq`) to finish, at most until `until`,
    /// then plan again.
    Wait {
        job: Uuid,
        seq: u64,
        until: Instant,
    },
    /// A running operation uses the paths of target `seq`.
    Refuse {
        seq: u64,
        conflict: Conflict,
    },
    /// No target; `running` names the nearest running operation passed.
    Nothing {
        running: Option<String>,
    },
    Fenced(Fenced),
}

/// Decides an undo: fence, then target, then the wait for a skipped entry
/// younger than `grace` (its job row is not shown yet, so to the user it is
/// done), then the conflict of the target's paths with running operations
/// (`conflict`). A pending undo keeps its pinned target.
pub fn plan_undo<E: Edit>(
    history: &History<E>,
    fence: &Fence,
    conflict: &dyn Fn(&E) -> Option<Conflict>,
    now: Instant,
    grace: Duration,
) -> Plan {
    if fence.reversal_running {
        return Plan::Fenced(Fenced::ReversalRunning);
    }
    if let Some(pin) = &fence.pending {
        if pin.direction != Direction::Undo {
            return Plan::Fenced(Fenced::PendingOtherDirection);
        }
        return pinned(history, pin, conflict);
    }
    let walk = history.walk_undo();
    let young = walk
        .skipped
        .iter()
        .find_map(|&n| match &history.nodes[n].kind {
            Kind::Running(r) if now.saturating_duration_since(r.started) < grace => {
                Some((r.job, history.nodes[n].seq, r.started + grace))
            }
            _ => None,
        });
    if let Some((job, seq, until)) = young {
        return Plan::Wait { job, seq, until };
    }
    let skipped: Vec<u64> = walk.skipped.iter().map(|&n| history.nodes[n].seq).collect();
    let Some(target) = walk.target else {
        let running = walk
            .skipped
            .first()
            .and_then(|&n| match &history.nodes[n].kind {
                Kind::Running(r) => Some(r.label.clone()),
                _ => None,
            });
        return Plan::Nothing { running };
    };
    let Kind::Done(edit) = &history.nodes[target].kind else {
        return Plan::Nothing { running: None };
    };
    let seq = history.nodes[target].seq;
    if let Some(conflict) = conflict(edit) {
        return Plan::Refuse { seq, conflict };
    }
    Plan::Target { seq, skipped }
}

/// Decides a redo: fence, then the cursor's newest finished child, then its
/// conflict with running operations. A redo target is never running.
pub fn plan_redo<E: Edit>(
    history: &History<E>,
    fence: &Fence,
    conflict: &dyn Fn(&E) -> Option<Conflict>,
) -> Plan {
    if fence.reversal_running {
        return Plan::Fenced(Fenced::ReversalRunning);
    }
    if let Some(pin) = &fence.pending {
        if pin.direction != Direction::Redo {
            return Plan::Fenced(Fenced::PendingOtherDirection);
        }
        return pinned(history, pin, conflict);
    }
    let Some(node) = history.redo_node() else {
        return Plan::Nothing { running: None };
    };
    let Kind::Done(edit) = &history.nodes[node].kind else {
        return Plan::Nothing { running: None };
    };
    let seq = history.nodes[node].seq;
    if let Some(conflict) = conflict(edit) {
        return Plan::Refuse { seq, conflict };
    }
    Plan::Target {
        seq,
        skipped: Vec::new(),
    }
}

/// A retry continues the pending reversal on its pinned target.
fn pinned<E: Edit>(
    history: &History<E>,
    pin: &Pin,
    conflict: &dyn Fn(&E) -> Option<Conflict>,
) -> Plan {
    let Some(edit) = history.edit_at(pin.target) else {
        tracing::warn!(target: "drake::undo", seq = pin.target, "history: the pending reversal's target is gone");
        return Plan::Nothing { running: None };
    };
    if let Some(conflict) = conflict(edit) {
        return Plan::Refuse {
            seq: pin.target,
            conflict,
        };
    }
    Plan::Target {
        seq: pin.target,
        skipped: pin.skipped.clone(),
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
            let secs = node
                .when
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let (y, mo, d, h_, mi, s) = super::edit::secs_to_ymd_hms(secs);
            let stamp = format!("{y:04}-{mo:02}-{d:02} {h_:02}:{mi:02}:{s:02}");
            match &node.kind {
                Kind::Done(e) => write!(f, "{marker}#{} {stamp}  {e}", node.seq)?,
                Kind::Running(r) => {
                    write!(f, "{marker}#{} {stamp}  {} (running)", node.seq, r.label)?;
                }
                Kind::Barrier { label } => {
                    write!(
                        f,
                        "{marker}#{} {stamp}  {label} (outcome unknown)",
                        node.seq
                    )?;
                }
                Kind::Genesis => write!(f, "{marker}(initial state)")?,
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

            if node.parent_sealed || matches!(node.kind, Kind::Barrier { .. }) {
                break;
            }
            came_from_child = Some(id);
            cur = node.parent;
        }
        Ok(())
    }
}

#[cfg(test)]
impl<E: Edit> History<E> {
    fn done(&self, node: NodeId) -> &E {
        match &self.nodes[node].kind {
            Kind::Done(edit) => edit,
            _ => panic!("node {node} is not done"),
        }
    }

    fn node(&self, seq: u64) -> NodeId {
        self.by_seq[&seq]
    }

    fn seq_at(&self, node: NodeId) -> u64 {
        self.nodes[node].seq
    }

    pub fn edit(&mut self, target: &mut E::Target, mut edit: E) -> E::Output {
        let out = edit.edit(target);
        self.record(edit);
        out
    }

    fn undo_pin(&self) -> Option<(u64, Vec<u64>)> {
        let walk = self.walk_undo();
        let target = walk.target?;
        Some((
            self.nodes[target].seq,
            walk.skipped.iter().map(|&n| self.nodes[n].seq).collect(),
        ))
    }

    pub fn undo(&mut self, target: &mut E::Target) -> Option<E::Output>
    where
        E::Output: MaybeErr,
    {
        let (seq, skipped) = self.undo_pin()?;
        let node = self.node(seq);
        let result = match &mut self.nodes[node].kind {
            Kind::Done(edit) => edit.undo(target),
            _ => return None,
        };
        self.commit_undo_at(seq, &skipped, result.breakage());
        Some(result)
    }

    pub fn redo(&mut self, target: &mut E::Target) -> Option<E::Output>
    where
        E::Output: MaybeErr,
    {
        let node = self.redo_node()?;
        let seq = self.nodes[node].seq;
        let result = match &mut self.nodes[node].kind {
            Kind::Done(edit) => edit.edit(target),
            _ => return None,
        };
        self.commit_redo_at(seq, result.breakage());
        Some(result)
    }

    pub fn commit_undo(&mut self, breakage: Breakage) -> Option<Breakage> {
        let (seq, skipped) = self.undo_pin()?;
        self.commit_undo_at(seq, &skipped, breakage)
    }

    pub fn commit_redo(&mut self, breakage: Breakage) -> Option<Breakage> {
        let seq = self.nodes[self.redo_node()?].seq;
        self.commit_redo_at(seq, breakage)
    }

    pub fn peek_undo(&self) -> Option<&E> {
        self.edit_at(self.undo_pin()?.0)
    }

    pub fn peek_redo(&self) -> Option<&E> {
        let node = self.redo_node()?;
        self.edit_at(self.nodes[node].seq)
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
        h.done(a).fail_undo.set(true);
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

        h.done(a).fail_undo.set(true);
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
        h.done(z).fail_edit.set(true);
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
        h.done(y).fail_edit.set(true);
        assert!(matches!(h.redo(&mut ()), Some(Err(_))));
        assert!(h.nodes.get(y).is_none());
        assert_eq!(h.cursor, a);
        h.done(x).fail_edit.set(true);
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
        let ec = h.done(a).edit_calls.clone();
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

#[cfg(test)]
mod support {
    use super::*;
    use std::io;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) struct Op(pub(super) char);

    impl fmt::Display for Op {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "op {}", self.0)
        }
    }

    impl Edit for Op {
        type Target = ();
        type Output = io::Result<()>;
        fn edit(&mut self, (): &mut ()) -> io::Result<()> {
            Ok(())
        }
        fn undo(&mut self, (): &mut ()) -> io::Result<()> {
            Ok(())
        }
    }

    pub(super) fn job(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// Long enough ago that no wait applies.
    pub(super) fn old() -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(60))
            .unwrap_or_else(Instant::now)
    }

    pub(super) fn none(_: &Op) -> Option<Conflict> {
        None
    }

    pub(super) fn plan(h: &History<Op>) -> Plan {
        plan_undo(
            h,
            &Fence::default(),
            &none,
            Instant::now(),
            Duration::from_millis(250),
        )
    }

    pub(super) fn redo_plan(h: &History<Op>) -> Plan {
        plan_redo(h, &Fence::default(), &none)
    }

    pub(super) fn target(p: &Plan) -> (u64, Vec<u64>) {
        match p {
            Plan::Target { seq, skipped } => (*seq, skipped.clone()),
            other => panic!("expected a target, got {other:?}"),
        }
    }

    /// Starts a running entry for job `n`, started long ago.
    pub(super) fn start(h: &mut History<Op>, n: u128) -> u64 {
        h.start_entry(job(n), format!("job {n}"), old())
    }

    /// Starts and finishes job `n` with `Op(c)`.
    pub(super) fn done(h: &mut History<Op>, n: u128, c: char) -> u64 {
        let seq = start(h, n);
        assert_eq!(h.finish_entry(job(n), Finish::Done(Op(c))), Some(seq));
        seq
    }

    /// Undoes along the plan's pin with `breakage`; returns the pin.
    pub(super) fn undo(h: &mut History<Op>, breakage: Breakage) -> (u64, Vec<u64>) {
        let (seq, skipped) = target(&plan(h));
        assert_eq!(h.commit_undo_at(seq, &skipped, breakage), Some(breakage));
        (seq, skipped)
    }

    pub(super) fn redo(h: &mut History<Op>, breakage: Breakage) -> u64 {
        let (seq, _) = target(&redo_plan(h));
        assert_eq!(h.commit_redo_at(seq, breakage), Some(breakage));
        seq
    }

    pub(super) fn label(h: &History<Op>, seq: u64) -> char {
        h.edit_at(seq).map(|o| o.0).expect("a finished entry")
    }
}

#[cfg(test)]
mod running_entries {
    use super::support::*;
    use super::*;

    #[test]
    fn an_empty_history_has_no_target() {
        let h: History<Op> = History::new();
        assert_eq!(plan(&h), Plan::Nothing { running: None });
        assert_eq!(redo_plan(&h), Plan::Nothing { running: None });
    }

    #[test]
    fn only_running_entries_name_the_nearest_one() {
        let mut h = History::new();
        start(&mut h, 1);
        start(&mut h, 2);
        assert_eq!(
            plan(&h),
            Plan::Nothing {
                running: Some("job 2".into())
            }
        );
        assert_eq!(h.len(), 0, "running entries do not count");
    }

    #[test]
    fn undo_skips_a_running_entry_above_the_newest_finished_one() {
        let mut h = History::new();
        let p = done(&mut h, 1, 'p');
        let r = start(&mut h, 2);
        assert_eq!(target(&plan(&h)), (p, vec![r]));
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn a_finished_entry_above_a_running_one_goes_first() {
        let mut h = History::new();
        let p = done(&mut h, 1, 'p');
        let r = start(&mut h, 2);
        let x = done(&mut h, 3, 'x');
        assert_eq!(undo(&mut h, Breakage::None), (x, vec![]));
        assert_eq!(undo(&mut h, Breakage::None), (p, vec![r]));
        assert_eq!(
            plan(&h),
            Plan::Nothing {
                running: Some("job 2".into())
            }
        );
    }

    #[test]
    fn a_seal_or_a_barrier_under_a_running_entry_stops_undo() {
        let mut h = History::new();
        let p = done(&mut h, 1, 'p');
        assert_eq!(undo(&mut h, Breakage::Permanent).0, p, "seals p's edge");
        start(&mut h, 2);
        assert_eq!(
            plan(&h),
            Plan::Nothing {
                running: Some("job 2".into())
            }
        );

        let mut h = History::new();
        done(&mut h, 1, 'p');
        start(&mut h, 2);
        assert_eq!(h.finish_entry(job(2), Finish::Unknown), None);
        start(&mut h, 3);
        assert_eq!(
            plan(&h),
            Plan::Nothing {
                running: Some("job 3".into())
            },
            "the barrier stops the walk before p"
        );
        assert_eq!(h.len(), 0);
        assert!(h.display().to_string().contains("job 2 (outcome unknown)"));
        assert!(h.display().to_string().contains("job 3 (running)"));
    }

    #[test]
    fn a_committed_undo_moves_the_target_above_the_running_entries() {
        let mut h = History::new();
        let q = done(&mut h, 1, 'q');
        let p = done(&mut h, 2, 'p');
        let r1 = start(&mut h, 3);
        let r2 = start(&mut h, 4);
        assert_eq!(undo(&mut h, Breakage::None), (p, vec![r2, r1]));
        assert_eq!(
            h.cursor,
            h.node(r2),
            "the cursor is on the newest running entry"
        );
        assert_eq!(h.nodes[h.node(r1)].parent, Some(h.node(q)));
        assert_eq!(h.nodes[h.node(p)].parent, Some(h.node(r2)));
        assert_eq!(h.nodes[h.node(r2)].children, vec![h.node(p)]);
        assert_eq!(target(&redo_plan(&h)).0, p, "redo enters p again");
        assert_eq!(target(&plan(&h)), (q, vec![r2, r1]));
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn a_transient_undo_changes_nothing_and_a_permanent_one_seals_in_place() {
        let mut h = History::new();
        let p = done(&mut h, 1, 'p');
        let r = start(&mut h, 2);
        assert_eq!(undo(&mut h, Breakage::Transient), (p, vec![r]));
        assert_eq!(h.cursor, h.node(r));
        assert_eq!(target(&plan(&h)), (p, vec![r]), "still the target");

        assert_eq!(undo(&mut h, Breakage::Permanent), (p, vec![r]));
        assert_eq!(h.cursor, h.node(r), "no commute");
        assert!(h.nodes[h.node(p)].parent_sealed);
        assert_eq!(
            h.nodes[h.node(r)].parent,
            Some(h.node(p)),
            "r stays above the seal"
        );
        h.finish_entry(job(2), Finish::Done(Op('r')));
        assert_eq!(target(&plan(&h)), (r, vec![]), "r stays undoable");
    }

    #[test]
    fn redo_after_a_commute_and_the_running_entry_once_done() {
        let mut h = History::new();
        let p = done(&mut h, 1, 'p');
        let r = start(&mut h, 2);
        undo(&mut h, Breakage::None);
        assert_eq!(redo(&mut h, Breakage::None), p);
        assert_eq!(h.cursor, h.node(p));
        assert_eq!(
            target(&plan(&h)),
            (p, vec![]),
            "p, redone above r, is newest"
        );
        undo(&mut h, Breakage::None);
        assert_eq!(h.finish_entry(job(2), Finish::Done(Op('r'))), Some(r));
        assert_eq!(target(&plan(&h)), (r, vec![]), "r is undoable in place");
        undo(&mut h, Breakage::None);
        assert!(h.at_genesis());
        assert_eq!(redo(&mut h, Breakage::None), r, "redo follows start order");
        assert_eq!(redo(&mut h, Breakage::None), p);
        assert_eq!(label(&h, p), 'p');
    }

    #[test]
    fn a_finish_that_changed_nothing_splices_the_cursor_or_a_middle_entry() {
        let mut h = History::new();
        let p = done(&mut h, 1, 'p');
        start(&mut h, 2);
        h.finish_entry(job(2), Finish::Nothing);
        assert_eq!(h.cursor, h.node(p), "a cursor on it moves to the parent");

        let r = start(&mut h, 3);
        let x = done(&mut h, 4, 'x');
        h.finish_entry(job(3), Finish::Nothing);
        assert_eq!(
            h.nodes[h.node(x)].parent,
            Some(h.node(p)),
            "children move up"
        );
        assert_eq!(h.cursor, h.node(x));
        assert!(h.running_at(r).is_none());
        assert_eq!(target(&plan(&h)), (x, vec![]));
    }

    #[test]
    fn a_splice_keeps_the_childrens_order_in_place() {
        let mut h = History::new();
        let a = done(&mut h, 1, 'a');
        undo(&mut h, Breakage::None);
        let r = start(&mut h, 2);
        let b = done(&mut h, 3, 'b');
        undo(&mut h, Breakage::None);
        let c = done(&mut h, 4, 'c');
        undo(&mut h, Breakage::None);
        assert_eq!(h.cursor, h.node(r));
        h.finish_entry(job(2), Finish::Nothing);
        let g = h.genesis;
        assert_eq!(
            h.nodes[g].children,
            vec![h.node(a), h.node(b), h.node(c)],
            "r's children take its place, in order"
        );
        assert_eq!(redo(&mut h, Breakage::None), c, "the newest branch");
    }

    #[test]
    fn a_pinned_target_survives_finishes_splices_and_barriers() {
        let mut h = History::new();
        let p = done(&mut h, 1, 'p');
        let r1 = start(&mut h, 2);
        let r2 = start(&mut h, 3);
        let r3 = start(&mut h, 4);
        let (seq, skipped) = target(&plan(&h));
        assert_eq!((seq, skipped.clone()), (p, vec![r3, r2, r1]));
        h.finish_entry(job(2), Finish::Done(Op('a')));
        h.finish_entry(job(3), Finish::Nothing);
        h.finish_entry(job(4), Finish::Unknown);
        assert_eq!(
            h.commit_undo_at(seq, &skipped, Breakage::None),
            Some(Breakage::None)
        );
        assert_eq!(
            h.cursor,
            h.node(r3),
            "the barrier is the newest surviving entry"
        );
        assert_eq!(h.nodes[h.node(p)].parent, Some(h.node(r3)));
        assert_eq!(h.nodes[h.node(r3)].parent, Some(h.node(r1)));
        assert_eq!(
            plan(&h),
            Plan::Nothing { running: None },
            "the barrier stops undo"
        );
        assert_eq!(target(&redo_plan(&h)).0, p);
    }

    #[test]
    fn seqs_are_never_reused() {
        let mut h = History::new();
        let a = start(&mut h, 1);
        h.finish_entry(job(1), Finish::Nothing);
        let b = start(&mut h, 2);
        assert!(b > a, "a spliced entry's seq is not given out again");
        assert!(h.running_at(a).is_none());
        assert_eq!(h.running_seq(job(2)), Some(b));
    }

    #[test]
    fn a_job_without_an_entry_is_recorded_at_the_cursor() {
        let mut h = History::new();
        let seq = h
            .finish_entry(job(9), Finish::Done(Op('z')))
            .expect("recorded");
        assert_eq!(label(&h, seq), 'z');
        assert_eq!(h.finish_entry(job(8), Finish::Nothing), None);
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn depth_counts_finished_entries_only() {
        let mut h = History::new();
        done(&mut h, 1, 'a');
        start(&mut h, 2);
        done(&mut h, 3, 'b');
        assert_eq!(h.len(), 2);
        let _ = h.seq_at(h.cursor);
    }
}

#[cfg(test)]
mod plan_undo_tests {
    use super::support::*;
    use super::*;

    fn conflict() -> Conflict {
        Conflict {
            job: job(7),
            kind: "copy".into(),
            label: "Copy B to /dst".into(),
            path: "/d/B".into(),
            claimed: "/d/B".into(),
            claimed_access: crate::write_lock::Access::Read,
        }
    }

    #[test]
    fn plan_undo_fenced_by_a_running_reversal() {
        let mut h = History::new();
        done(&mut h, 1, 'a');
        let fence = Fence {
            reversal_running: true,
            pending: None,
        };
        let now = Instant::now();
        let grace = Duration::from_millis(250);
        assert_eq!(
            plan_undo(&h, &fence, &none, now, grace),
            Plan::Fenced(Fenced::ReversalRunning)
        );
        assert_eq!(
            plan_redo(&h, &fence, &none),
            Plan::Fenced(Fenced::ReversalRunning)
        );
    }

    #[test]
    fn plan_undo_fenced_by_a_pending_redo_and_retrying_a_pending_undo() {
        let mut h = History::new();
        let a = done(&mut h, 1, 'a');
        let r = start(&mut h, 2);
        let pin = |direction| Fence {
            reversal_running: false,
            pending: Some(Pin {
                direction,
                target: a,
                skipped: vec![r],
            }),
        };
        let (now, grace) = (Instant::now(), Duration::from_millis(250));
        assert_eq!(
            plan_undo(&h, &pin(Direction::Redo), &none, now, grace),
            Plan::Fenced(Fenced::PendingOtherDirection)
        );
        h.finish_entry(job(2), Finish::Done(Op('r')));
        assert_eq!(
            plan_undo(&h, &pin(Direction::Undo), &none, now, grace),
            Plan::Target {
                seq: a,
                skipped: vec![r]
            },
            "a retry keeps its pinned target although r finished above it"
        );
        assert_eq!(
            plan_redo(&h, &pin(Direction::Undo), &none),
            Plan::Fenced(Fenced::PendingOtherDirection)
        );
    }

    #[test]
    fn plan_undo_targets_the_newest_finished_entry() {
        let mut h = History::new();
        let a = done(&mut h, 1, 'a');
        let r = start(&mut h, 2);
        assert_eq!(
            plan(&h),
            Plan::Target {
                seq: a,
                skipped: vec![r]
            }
        );
    }

    #[test]
    fn plan_undo_waits_for_an_entry_younger_than_the_grace() {
        let mut h = History::new();
        done(&mut h, 1, 'a');
        let now = Instant::now();
        let r = h.start_entry(job(2), "young".into(), now);
        let grace = Duration::from_millis(250);
        assert_eq!(
            plan_undo(&h, &Fence::default(), &none, now, grace),
            Plan::Wait {
                job: job(2),
                seq: r,
                until: now + grace
            }
        );
    }

    #[test]
    fn plan_undo_waits_with_nothing_else_to_undo() {
        let mut h: History<Op> = History::new();
        let now = Instant::now();
        h.start_entry(job(2), "young".into(), now);
        assert!(matches!(
            plan_undo(
                &h,
                &Fence::default(),
                &none,
                now,
                Duration::from_millis(250)
            ),
            Plan::Wait { .. }
        ));
    }

    #[test]
    fn plan_undo_after_the_wait_takes_the_finished_entry() {
        let mut h = History::new();
        done(&mut h, 1, 'a');
        let now = Instant::now();
        let r = h.start_entry(job(2), "young".into(), now);
        h.finish_entry(job(2), Finish::Done(Op('r')));
        assert_eq!(
            plan_undo(
                &h,
                &Fence::default(),
                &none,
                now,
                Duration::from_millis(250)
            ),
            Plan::Target {
                seq: r,
                skipped: vec![]
            }
        );
    }

    #[test]
    fn plan_undo_after_the_grace_skips_the_entry() {
        let mut h = History::new();
        let a = done(&mut h, 1, 'a');
        let started = Instant::now();
        let r = h.start_entry(job(2), "slow".into(), started);
        let grace = Duration::from_millis(250);
        assert_eq!(
            plan_undo(&h, &Fence::default(), &none, started + grace, grace),
            Plan::Target {
                seq: a,
                skipped: vec![r]
            },
            "its row is visible by now"
        );
    }

    #[test]
    fn plan_undo_refuses_a_conflict() {
        let mut h = History::new();
        let a = done(&mut h, 1, 'a');
        start(&mut h, 2);
        let busy = |_: &Op| Some(conflict());
        let (now, grace) = (Instant::now(), Duration::from_millis(250));
        assert_eq!(
            plan_undo(&h, &Fence::default(), &busy, now, grace),
            Plan::Refuse {
                seq: a,
                conflict: conflict()
            }
        );
    }

    #[test]
    fn plan_undo_names_the_running_entry_when_nothing_is_left() {
        let mut h: History<Op> = History::new();
        start(&mut h, 2);
        assert_eq!(
            plan(&h),
            Plan::Nothing {
                running: Some("job 2".into())
            }
        );
    }

    #[test]
    fn plan_undo_redo_refuses_a_conflict_and_never_waits() {
        let mut h = History::new();
        let a = done(&mut h, 1, 'a');
        undo(&mut h, Breakage::None);
        h.start_entry(job(2), "young".into(), Instant::now());
        assert_eq!(
            redo_plan(&h),
            Plan::Nothing { running: None },
            "a new entry forks"
        );
        h.finish_entry(job(2), Finish::Nothing);
        assert_eq!(target(&redo_plan(&h)).0, a, "the fork changed nothing");
        let busy = |_: &Op| Some(conflict());
        assert_eq!(
            plan_redo(&h, &Fence::default(), &busy),
            Plan::Refuse {
                seq: a,
                conflict: conflict()
            }
        );
    }
}

#[cfg(test)]
mod invariants {
    use super::support::*;
    use super::*;

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    fn breakage(rng: &mut Rng) -> Breakage {
        match rng.below(6) {
            0 => Breakage::Transient,
            1 => Breakage::Permanent,
            _ => Breakage::None,
        }
    }

    fn finish(h: &mut History<Op>, rng: &mut Rng, running: &mut Vec<u128>) {
        if running.is_empty() {
            return;
        }
        let i = usize::try_from(rng.below(running.len() as u64)).unwrap_or(0);
        let n = running.swap_remove(i);
        let how = match rng.below(4) {
            0 => Finish::Nothing,
            1 => Finish::Unknown,
            _ => Finish::Done(Op('f')),
        };
        h.finish_entry(job(n), how);
    }

    /// Random starts, finishes, undos and redos, with finishes during a
    /// reversal, keep the tree sound (`check_invariants` panics in tests).
    #[test]
    fn random_sequences_keep_the_tree_sound() {
        for seed in 1..=300u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut h: History<Op> = History::new();
            let mut running: Vec<u128> = Vec::new();
            let mut next_job = 1u128;
            for _ in 0..120 {
                match rng.below(6) {
                    0 | 1 => {
                        start(&mut h, next_job);
                        running.push(next_job);
                        next_job += 1;
                    }
                    2 => finish(&mut h, &mut rng, &mut running),
                    3 | 4 => {
                        if let Plan::Target { seq, skipped } = plan(&h) {
                            for _ in 0..rng.below(3) {
                                finish(&mut h, &mut rng, &mut running);
                            }
                            let b = breakage(&mut rng);
                            assert_eq!(h.commit_undo_at(seq, &skipped, b), Some(b), "seed {seed}");
                            assert!(h.edit_at(seq).is_some(), "seed {seed}: the target stays");
                        }
                    }
                    _ => {
                        if let Plan::Target { seq, .. } = redo_plan(&h) {
                            for _ in 0..rng.below(3) {
                                finish(&mut h, &mut rng, &mut running);
                            }
                            let b = breakage(&mut rng);
                            assert_eq!(h.commit_redo_at(seq, b), Some(b), "seed {seed}");
                        }
                    }
                }
                assert!(
                    h.violations().is_empty(),
                    "seed {seed}: {:?}",
                    h.violations()
                );
                for n in &running {
                    assert!(
                        h.running_seq(job(*n)).is_some(),
                        "seed {seed}: a running job lost its entry"
                    );
                }
            }
        }
    }
}
