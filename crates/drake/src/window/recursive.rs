use std::path::PathBuf;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::core::binding::DRAKE;

use super::search::MatchKind;
use crate::core::recursive_search::effects::{
    submit_pass, submit_recursive_walk, submit_zoxide, PassConfig,
};
use crate::core::recursive_search::fold::{covered_by, insert_position, remap, Gone, Tombstones};
use crate::core::recursive_search::marks::MarkSet;
use crate::core::recursive_search::matching::RecursiveQuery;
use crate::core::recursive_search::session::{
    Action, CandBatch, CursorVerdict, HitBatch, RecursiveSession, SessionId, SessionLimits,
    WalkOutcome,
};
use crate::core::recursive_search::term::{Limits, TermError};
use crate::core::Command;
use crate::core::{EditRef, PathChange};
use crate::headless::walk_helper::WalkEnd;
use crate::model::dir_model::Appended;

use super::DrakeWindow;

struct RecursiveRun {
    session: RecursiveSession,
    hits_tx: async_channel::Sender<HitBatch>,
    view: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) struct Origin {
    pub root: PathBuf,
    pub cursor: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub(crate) struct Frozen {
    pub origin: Origin,
    pub term: String,
    pub hits: usize,
    pub complete: bool,
    pub view_id: u64,
    pub gone: Tombstones<crate::model::FileEntry>,
}

static NEXT_SEARCH_HIT_VIEW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

enum FoldGroup {
    Left {
        edit: Option<EditRef>,
        paths: Vec<PathBuf>,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
    Restored {
        edit: EditRef,
        paths: Vec<(PathBuf, bool)>,
    },
}

#[derive(Default)]
pub struct RecursiveState {
    run: Option<RecursiveRun>,
    origin: Option<Origin>,
    current: Option<PathBuf>,
    term_error: Option<TermError>,
    frozen: Option<Frozen>,
    over: Option<Frozen>,
    marks: Option<MarkSet>,
    held: Option<PathBuf>,
    projected: u32,
    query_started: Option<std::time::Instant>,
    fold_queue: std::collections::VecDeque<(Option<EditRef>, PathChange)>,
    folding: bool,
    kept: Option<KeptListing>,
}

pub(crate) struct KeptListing {
    root: PathBuf,
    rows: Vec<crate::model::FileEntry>,
    changed: bool,
}

impl DrakeWindow {
    pub(super) fn search_hit_view_id(&self) -> Option<u64> {
        self.imp()
            .tab()
            .recursive
            .borrow()
            .frozen
            .as_ref()
            .map(|f| f.view_id)
    }

    pub(super) fn in_recursive_mode(&self) -> bool {
        DRAKE.mode("recursive") == Some(self.core().borrow().mode())
    }

    pub(super) fn search_hit_view_shown(&self) -> bool {
        self.imp().tab().recursive.borrow().frozen.is_some()
    }

    pub(super) fn search_hit_view_active(&self) -> bool {
        let tab = self.imp().tab();
        let st = tab.recursive.borrow();
        st.frozen.is_some()
            || (self.in_recursive_mode()
                && (st.over.is_some() || st.run.as_ref().is_some_and(|r| r.view.is_some())))
    }

    pub(super) fn recursive_hidden_marks(&self, shown: &[PathBuf]) -> Vec<PathBuf> {
        let tab = self.imp().tab();
        let st = tab.recursive.borrow();
        let Some(marks) = st.marks.as_ref() else {
            return Vec::new();
        };
        let on_screen: std::collections::HashSet<&PathBuf> = shown.iter().collect();
        marks
            .iter()
            .filter(|p| !on_screen.contains(p))
            .cloned()
            .collect()
    }

    pub(super) fn recursive_marks_len(&self) -> Option<usize> {
        self.imp()
            .tab()
            .recursive
            .borrow()
            .marks
            .as_ref()
            .map(MarkSet::len)
    }

    pub(super) fn recursive_sync_marks(&self, sel: &gtk4::MultiSelection, position: u32, n: u32) {
        if self.imp().tab().recursive_marks_quiet.get()
            || self.imp().tab().recursive.borrow().marks.is_none()
        {
            return;
        }
        let bits = sel.selection();
        let end = position.saturating_add(n).min(sel.n_items());
        let tab = self.imp().tab();
        let mut st = tab.recursive.borrow_mut();
        let Some(marks) = st.marks.as_mut() else {
            return;
        };
        let (mut added, mut removed) = (0usize, 0usize);
        for i in position..end {
            let Some(path) = sel
                .item(i)
                .and_downcast::<crate::model::FileEntry>()
                .map(|e| e.path())
            else {
                continue;
            };
            if bits.contains(i) {
                added += usize::from(marks.insert(path));
            } else {
                removed += usize::from(marks.remove(&path));
            }
        }
        if added + removed > 0 {
            tracing::debug!(target: "drake::recursive", added, removed, marks = marks.len(), "recursive: marks synced");
        }
    }

    pub(super) fn recursive_marks_replaced(&self, why: &str) {
        let hidden = {
            let tab = self.imp().tab();
            let st = tab.recursive.borrow();
            match st.marks.as_ref() {
                Some(m) if !m.is_empty() => m.len(),
                _ => return,
            }
        };
        let shown: Vec<PathBuf> = {
            let tab = self.imp().tab();
            let sel = tab.selection.borrow();
            let Some(sel) = sel.as_ref() else { return };
            let bits = sel.selection();
            (0..super::saturating_u32(bits.size()))
                .filter_map(|i| {
                    sel.item(bits.nth(i))
                        .and_downcast::<crate::model::FileEntry>()
                })
                .map(|e| e.path())
                .collect()
        };
        let hidden = hidden.saturating_sub(shown.len());
        if hidden == 0 {
            return;
        }
        self.imp().tab().recursive.borrow_mut().marks = Some(MarkSet::from_paths(shown));
        tracing::debug!(target: "drake::recursive", why, hidden, "recursive: hidden marks replaced");
        self.dispatch(Command::SetSelection {
            tab: None,
            window_id: self.window_id(),
            paths: self.selected_paths(),
        });
        self.refresh_status();
    }

    pub(super) fn recursive_clear_marks(&self) -> bool {
        let had = {
            let tab = self.imp().tab();
            let mut st = tab.recursive.borrow_mut();
            match st.marks.as_mut() {
                Some(m) if !m.is_empty() => {
                    let n = m.len();
                    m.clear();
                    Some(n)
                }
                _ => None,
            }
        };
        let Some(n) = had else { return false };
        tracing::debug!(target: "drake::recursive", cleared = n, "recursive: marks cleared");
        if let Some(sel) = self.imp().tab().selection.borrow().clone() {
            sel.unselect_all();
        }
        // Hidden marks have no row, so clearing them emits no selection signal.
        self.dispatch(Command::SetSelection {
            tab: None,
            window_id: self.window_id(),
            paths: self.selected_paths(),
        });
        self.refresh_status();
        true
    }

    fn recursive_project_marks(&self) {
        let Some(sel) = self.imp().tab().selection.borrow().clone() else {
            return;
        };
        let n = sel.n_items();
        let from = self.imp().tab().recursive.borrow().projected.min(n);
        if from == n {
            return;
        }
        let bits = gtk4::Bitset::new_empty();
        {
            let tab = self.imp().tab();
            let st = tab.recursive.borrow();
            let Some(marks) = st.marks.as_ref().filter(|m| !m.is_empty()) else {
                drop(st);
                self.imp().tab().recursive.borrow_mut().projected = n;
                return;
            };
            for i in from..n {
                if sel
                    .item(i)
                    .and_downcast::<crate::model::FileEntry>()
                    .is_some_and(|e| marks.contains(&e.path()))
                {
                    bits.add(i);
                }
            }
        }
        self.imp().tab().recursive.borrow_mut().projected = n;
        let shown = bits.size();
        if shown > 0 {
            self.imp().tab().recursive_marks_quiet.set(true);
            sel.set_selection(&bits, &gtk4::Bitset::new_range(from, n - from));
            self.imp().tab().recursive_marks_quiet.set(false);
            tracing::debug!(target: "drake::recursive", from, to = n, shown, "recursive: marks projected");
        }
    }

    fn recursive_line_empty(&self) -> bool {
        self.imp()
            .command_line
            .borrow()
            .as_ref()
            .is_none_or(|l| l.text().is_empty())
    }

    pub(super) fn recursive_edge_ready(&self, action: &str) -> bool {
        match action {
            "mode.search-recursive" | "mode.recursive-flat" => self.recursive_line_empty(),
            // Backspace removes `//` only when it is the line's last step.
            "mode.recursive-search" => self.recursive_line_empty() && self.line_top_recursive(),
            // Empty-line Enter must reach the flat-view edge before its members.
            "mode.recursive-confirm.folder" => {
                !self.recursive_line_empty()
                    && self.recursive_current_kind() == Some(MatchKind::Folder)
            }
            "mode.recursive-confirm.file" | "mode.recursive-open.file" => {
                !self.recursive_line_empty()
                    && self.recursive_current_kind() == Some(MatchKind::File)
            }
            // The family edge handles implicit end; Enter without a hit does nothing.
            "mode.recursive-confirm" => false,
            _ => true,
        }
    }

    fn recursive_current_kind(&self) -> Option<MatchKind> {
        let current = self.imp().tab().recursive.borrow().current.clone();
        self.match_kind(current)
    }

    pub(super) fn recursive_current_is_folder(&self) -> bool {
        self.recursive_current_kind() == Some(MatchKind::Folder)
    }

    pub(super) fn recursive_current_is_file(&self) -> bool {
        self.recursive_current_kind() == Some(MatchKind::File)
    }

    pub(super) fn recursive_open_file(&self) {
        let current = self.imp().tab().recursive.borrow().current.clone();
        tracing::debug!(target: "drake::recursive", ?current, "recursive: open file");
        self.recursive_confirm();
        if let Some(path) = current {
            self.launch_file(path);
        }
    }

    pub(super) fn recursive_open_file_in_place(&self) -> bool {
        let Some(path) = self.imp().tab().recursive.borrow().current.clone() else {
            return false;
        };
        tracing::debug!(target: "drake::recursive", ?path, "recursive: open file, line stays");
        self.launch_file(path);
        true
    }

    pub(super) fn recursive_enter_folder(&self) -> bool {
        let Some(dir) = self.imp().tab().recursive.borrow().current.clone() else {
            return false;
        };
        let Some(from) = self
            .imp()
            .tab()
            .recursive
            .borrow()
            .origin
            .as_ref()
            .map(|o| o.root.clone())
        else {
            return false;
        };
        tracing::debug!(target: "drake::recursive", ?dir, ?from, "recursive: enter folder");
        self.line_navigate(dir, super::search::LineNavKind::Enter { from });
        true
    }

    pub(super) fn recursive_begin(&self) {
        self.line_push_recursive();
        let root = self.imp().tab().dir_model.current_path();
        let cursor = self.take_search_start();
        let prev = std::mem::take(&mut *self.imp().tab().recursive.borrow_mut());
        let state = match prev.frozen {
            Some(frozen) => RecursiveState {
                origin: Some(frozen.origin.clone()),
                marks: Some(prev.marks.unwrap_or_default()),
                current: cursor.clone(),
                over: Some(frozen),
                ..RecursiveState::default()
            },
            None => RecursiveState {
                origin: Some(Origin {
                    root: root.clone(),
                    cursor: cursor.clone(),
                }),
                marks: Some(MarkSet::from_paths(self.selected_paths())),
                ..RecursiveState::default()
            },
        };
        let marks = state.marks.as_ref().map_or(0, MarkSet::len);
        tracing::debug!(target: "drake::recursive", ?root, ?cursor, over = state.over.is_some(), marks, "recursive: begin");
        *self.imp().tab().recursive.borrow_mut() = state;
        if let Some(line) = self.imp().command_line.borrow().as_ref() {
            line.clear();
            line.open(crate::strings::RECURSIVE_PROMPT);
        }
        self.refresh_status();
    }

    pub(super) fn recursive_changed(&self) {
        if !self.in_recursive_mode() || !self.imp().acting_drives_window() {
            return;
        }
        let Some(line) = self.imp().command_line.borrow().clone() else {
            return;
        };
        let text = line.text();
        if text.is_empty() {
            self.recursive_set_query(None);
            line.set_no_match(false);
            return;
        }
        let compiled = RecursiveQuery::compile(
            &text,
            crate::config::recursive_match_mode(),
            crate::config::search_case(),
            Limits::tuned(),
        )
        .map(Arc::new);
        if let Err(e) = &compiled {
            self.show_status_message(
                &crate::strings::msg_search_term_invalid(e),
                tracing::Level::WARN,
            );
        }
        line.set_no_match(compiled.is_err());
        self.recursive_ensure_run();
        self.recursive_set_query(Some(compiled));
    }

    fn recursive_set_query(&self, query: Option<Result<Arc<RecursiveQuery>, TermError>>) {
        let empty = query.is_none();
        let term_error = query.as_ref().and_then(|q| q.as_ref().err().cloned());
        let valid = !empty && term_error.is_none();
        let (id, actions, had_view) = {
            let tab = self.imp().tab();
            let mut st = tab.recursive.borrow_mut();
            let held = if valid {
                st.current.take().or_else(|| st.held.take())
            } else {
                None
            };
            st.current = None;
            st.held = None;
            st.query_started = valid.then(std::time::Instant::now);
            st.term_error = term_error;
            let Some(run) = st.run.as_mut() else {
                return;
            };
            let keep = held
                .as_deref()
                .and_then(|p| p.strip_prefix(run.session.root()).ok())
                .map(PathBuf::from);
            let (generation, actions) = run.session.set_query_keeping(query, keep.clone());
            tracing::debug!(target: "drake::recursive", generation = generation.0, empty, ?keep, "recursive: query");
            let had_view = run.view.take().is_some();
            let id = run.session.id();
            if keep.is_some() {
                st.held = held;
            }
            (id, actions, had_view)
        };
        if empty {
            if had_view {
                let cursor = self
                    .imp()
                    .tab()
                    .recursive
                    .borrow()
                    .origin
                    .as_ref()
                    .and_then(|o| o.cursor.clone());
                self.recursive_restore_listing(cursor);
            }
        } else {
            let root = self.imp().tab().dir_model.current_path();
            let (view, rows) = self.imp().tab().dir_model.begin_hits(&root);
            self.recursive_view_layout(true);
            let tab = self.imp().tab();
            let mut st = tab.recursive.borrow_mut();
            if let Some(rows) = rows {
                tracing::debug!(target: "drake::recursive", rows = rows.len(), "recursive: listing kept for the way back");
                st.kept = Some(KeptListing {
                    root: root.clone(),
                    rows,
                    changed: false,
                });
            }
            st.over = None;
            st.projected = 0;
            if let Some(run) = st.run.as_mut() {
                run.view = Some(view);
            }
        }
        self.recursive_show_marks();
        self.recursive_exec(id, actions);
        self.refresh_status();
    }

    fn recursive_ensure_run(&self) {
        if self.imp().tab().recursive.borrow().run.is_some() {
            return;
        }
        let Some(root) = self
            .imp()
            .tab()
            .recursive
            .borrow()
            .origin
            .as_ref()
            .map(|o| o.root.clone())
        else {
            return;
        };
        let hidden = self.imp().tab().show_hidden.get();
        let limits = SessionLimits {
            max_entries: crate::config::get().recursive.max_entries,
            max_bytes: crate::tuning::recursive::CANDIDATE_BYTES,
        };
        let mut session = RecursiveSession::new(&root, hidden, limits);
        let id = session.id();
        let (cand_tx, cand_rx) = async_channel::bounded::<CandBatch>(2);
        let (hits_tx, hits_rx) = async_channel::bounded::<HitBatch>(2);
        let walk = submit_recursive_walk(id, root.clone(), hidden, limits.max_entries, cand_tx);
        session.bind_walk(walk.effect);
        let zoxide = crate::config::get().zoxide.query.then(|| {
            session.expect_zoxide();
            let deadline = crate::tuning::zoxide::QUERY_DEADLINE;
            let handle = submit_zoxide(
                id,
                crate::core::zoxide::program(),
                root.clone(),
                hidden,
                crate::core::zoxide::QueryLimits::tuned(),
                deadline,
            );
            session.bind_zoxide(handle.effect);
            (handle, deadline)
        });
        tracing::info!(target: "drake::recursive", session = id.0, ?root, hidden, zoxide = zoxide.is_some(), "recursive: walk start");
        self.imp().tab().recursive.borrow_mut().run = Some(RecursiveRun {
            session,
            hits_tx,
            view: None,
        });

        if let Some((handle, deadline)) = zoxide {
            let weak = self.downgrade();
            let tab_ref = self.tab_ref();
            glib::spawn_future_local(async move {
                let Ok(msg) = handle.end.await else { return };
                let Some(win) = weak.upgrade() else { return };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                let actions = {
                    let tab = win.imp().tab();
                    let mut st = tab.recursive.borrow_mut();
                    match st.run.as_mut().filter(|r| r.session.id() == id) {
                        Some(run) => run.session.on_zoxide(msg),
                        None => return,
                    }
                };
                win.recursive_exec(id, actions);
                win.recursive_progress();
            });
            let weak = self.downgrade();
            let tab_ref = self.tab_ref();
            glib::timeout_add_local_once(deadline, move || {
                let Some(win) = weak.upgrade() else { return };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                let actions = {
                    let tab = win.imp().tab();
                    let mut st = tab.recursive.borrow_mut();
                    match st.run.as_mut().filter(|r| r.session.id() == id) {
                        Some(run) => run.session.zoxide_deadline(id),
                        None => return,
                    }
                };
                win.recursive_exec(id, actions);
                win.recursive_progress();
            });
        }

        let weak = self.downgrade();

        let tab_ref = self.tab_ref();
        glib::spawn_future_local(async move {
            while let Ok(batch) = cand_rx.recv().await {
                let Some(win) = weak.upgrade() else { return };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                let actions = {
                    let tab = win.imp().tab();
                    let mut st = tab.recursive.borrow_mut();
                    match st.run.as_mut().filter(|r| r.session.id() == id) {
                        Some(run) => run.session.on_candidates(batch),
                        None => return,
                    }
                };
                win.recursive_exec(id, actions);
                win.recursive_apply_verdict(id);
                win.recursive_progress();
            }
        });
        let weak = self.downgrade();
        let tab_ref = self.tab_ref();
        glib::spawn_future_local(async move {
            let Ok(end) = walk.end.await else { return };
            let Some(win) = weak.upgrade() else { return };
            let Some(_acting) = win.enter(&tab_ref) else {
                return;
            };
            if let Some(run) = win
                .imp()
                .tab()
                .recursive
                .borrow_mut()
                .run
                .as_mut()
                .filter(|r| r.session.id() == id)
            {
                run.session.on_walk_end(end);
            }
            tracing::info!(target: "drake::recursive", session = id.0, status = ?win.recursive_session_status(), "recursive: walk end");
            win.recursive_progress();
        });
        let weak = self.downgrade();
        let tab_ref = self.tab_ref();
        glib::spawn_future_local(async move {
            let mut ui_batch = 64usize;
            while let Ok(batch) = hits_rx.recv().await {
                #[cfg(feature = "test-hooks")]
                if batch.keep.is_some() {
                    if let Err(e) = crate::ops::wayland_test::verdict().await {
                        tracing::warn!(target: "drake::recursive", error = %e, "recursive: verdict gate");
                    }
                }
                let Some(win) = weak.upgrade() else { return };
                let Some(acting) = win.enter(&tab_ref) else {
                    return;
                };
                let (hits, actions, view, root) = {
                    let tab = win.imp().tab();
                    let mut st = tab.recursive.borrow_mut();
                    let Some(run) = st.run.as_mut().filter(|r| r.session.id() == id) else {
                        return;
                    };
                    let (hits, actions) = run.session.on_hits(batch);
                    (hits, actions, run.view, run.session.root().to_path_buf())
                };
                win.recursive_exec(id, actions);
                win.recursive_apply_verdict(id);
                let Some(view) = view.filter(|_| !hits.is_empty()) else {
                    continue;
                };
                let records = hits.into_iter().map(|h| h.cand).collect();
                let model = win.imp().tab().dir_model.clone();
                drop(acting);
                drop(win);
                #[cfg(feature = "test-hooks")]
                if let Err(e) = crate::ops::wayland_test::hits().await {
                    tracing::warn!(target: "drake::recursive", error = %e, "recursive: hits gate");
                }
                let stop_weak = weak.clone();
                let stop = move || !stop_weak.upgrade().is_some_and(|w| w.recursive_run_is(id));
                let rows_weak = weak.clone();
                let on_batch = move |_: &crate::model::DirModel| {
                    if let Some(w) = rows_weak.upgrade() {
                        w.recursive_rows_added();
                    }
                };
                // A sorted hit list places each turn's hits one by one, which
                // the sorted model does up to its delta budget; beyond it the
                // hits would show unsorted until a full re-sort.
                let most_weak = weak.clone();
                let most = move || {
                    if most_weak.upgrade().is_some_and(|w| w.hit_list_sorted()) {
                        crate::tuning::listing::SORT_DELTA_ROWS
                    } else {
                        crate::tuning::listing::WALK_UI_ROWS
                    }
                };
                if model
                    .append_records(
                        view,
                        &root,
                        records,
                        crate::model::dir_model::Batching {
                            size: &mut ui_batch,
                            most: &most,
                        },
                        &stop,
                        &on_batch,
                    )
                    .await
                    == Appended::CountFailed
                {
                    tracing::error!(target: "drake::recursive", "recursive: folder counter overflow");
                }
            }
        });
    }

    fn recursive_apply_verdict(&self, id: SessionId) {
        let verdict = {
            let tab = self.imp().tab();
            let mut st = tab.recursive.borrow_mut();
            let Some(run) = st.run.as_mut().filter(|r| r.session.id() == id) else {
                return;
            };
            let Some(v) = run.session.take_cursor_verdict() else {
                return;
            };
            let Some(held) = st.held.take() else {
                tracing::debug!(target: "drake::recursive", ?v, "recursive: cursor verdict without a held hit, ignored");
                return;
            };
            if v == CursorVerdict::Survives(true) {
                st.current = Some(held.clone());
            }
            tracing::debug!(target: "drake::recursive", ?v, ?held, "recursive: cursor verdict");
            v
        };
        if verdict == CursorVerdict::Survives(true) {
            self.recursive_show_marks();
        } else {
            self.recursive_rows_added();
        }
    }

    fn recursive_run_is(&self, id: SessionId) -> bool {
        self.imp()
            .tab()
            .recursive
            .borrow()
            .run
            .as_ref()
            .is_some_and(|r| r.session.id() == id)
    }

    fn recursive_session_status(&self) -> Option<crate::core::recursive_search::session::Status> {
        self.imp()
            .tab()
            .recursive
            .borrow()
            .run
            .as_ref()
            .map(|r| r.session.status())
    }

    fn recursive_exec(&self, id: SessionId, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Cancel(effect) => crate::SCHEDULER.cancel(effect),
                Action::StartPass(spec) => {
                    let Some(tx) = self
                        .imp()
                        .tab()
                        .recursive
                        .borrow()
                        .run
                        .as_ref()
                        .filter(|r| r.session.id() == id)
                        .map(|r| r.hits_tx.clone())
                    else {
                        continue;
                    };
                    let handle = submit_pass(spec, tx, PassConfig::tuned());
                    if let Some(run) = self
                        .imp()
                        .tab()
                        .recursive
                        .borrow_mut()
                        .run
                        .as_mut()
                        .filter(|r| r.session.id() == id)
                    {
                        run.session.bind_pass(handle.pass, handle.effect);
                    }
                    let weak = self.downgrade();
                    let tab_ref = self.tab_ref();
                    glib::spawn_future_local(async move {
                        let Ok(end) = handle.end.await else { return };
                        let Some(win) = weak.upgrade() else { return };
                        let Some(_acting) = win.enter(&tab_ref) else {
                            return;
                        };
                        let actions = {
                            let tab = win.imp().tab();
                            let mut st = tab.recursive.borrow_mut();
                            match st.run.as_mut().filter(|r| r.session.id() == id) {
                                Some(run) => run.session.on_pass_end(end),
                                None => return,
                            }
                        };
                        win.recursive_exec(id, actions);
                        win.recursive_apply_verdict(id);
                        win.recursive_progress();
                    });
                }
            }
        }
    }

    fn recursive_rows_added(&self) {
        self.recursive_project_marks();
        let free = {
            let tab = self.imp().tab();
            let st = tab.recursive.borrow();
            st.current.is_none()
                && st.held.is_none()
                && st.run.as_ref().is_some_and(|r| r.view.is_some())
        };
        if free {
            let first = self.path_at(0);
            if first.is_some() {
                self.imp().tab().recursive.borrow_mut().current = first;
                self.reveal_row(0);
                self.recursive_show_marks();
            }
        }
        self.recursive_progress();
    }

    fn recursive_progress(&self) {
        let done = {
            let tab = self.imp().tab();
            let st = tab.recursive.borrow();
            match (st.run.as_ref(), st.query_started) {
                (Some(run), Some(started)) if run.view.is_some() && run.session.settled() => {
                    let shown = self.imp().tab().dir_model.imp().items.borrow().len();
                    let status = run.session.status();
                    (status.hits == shown).then(|| (started.elapsed(), shown, status.candidates))
                }
                _ => None,
            }
        };
        if let Some((elapsed, shown, candidates)) = done {
            self.imp().tab().recursive.borrow_mut().query_started = None;
            tracing::info!(target: "drake::recursive", hits = shown, candidates, ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX), "recursive: all hits shown");
        }
        self.refresh_status();
    }

    fn recursive_stop_run(&self) {
        let run = self.imp().tab().recursive.borrow_mut().run.take();
        if let Some(run) = run {
            for effect in run.session.live_effects() {
                crate::SCHEDULER.cancel(effect);
            }
            tracing::debug!(target: "drake::recursive", session = run.session.id().0, "recursive: session stopped");
        }
    }

    /// Whether the shown hit list is sorted by a column, not in discovery
    /// order.
    pub(crate) fn hit_list_sorted(&self) -> bool {
        self.imp()
            .tab()
            .detail_view
            .borrow()
            .as_ref()
            .is_some_and(|dv| dv.hit_list() && dv.primary_sort().is_some())
    }

    fn recursive_view_layout(&self, hits: bool) {
        if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
            self.imp().tab().applying_sort.set(true);
            dv.set_flat(hits || self.imp().tab().flat_view.get());
            dv.set_discovery_order(hits);
            self.imp().tab().applying_sort.set(false);
        }
    }

    fn recursive_restore_listing(&self, cursor: Option<PathBuf>) {
        self.recursive_view_layout(false);
        let (root, selection, kept) = {
            let tab = self.imp().tab();
            let mut st = tab.recursive.borrow_mut();
            let Some(root) = st.origin.as_ref().map(|o| o.root.clone()) else {
                return;
            };
            // Restrict lookup to direct children to avoid a scan for every deeper mark.
            let selection: Vec<PathBuf> = st
                .marks
                .iter()
                .flat_map(MarkSet::iter)
                .filter(|p| p.parent() == Some(root.as_path()))
                .cloned()
                .collect();
            let kept = st
                .kept
                .as_mut()
                .filter(|k| k.root == root)
                .map(|k| (k.rows.clone(), std::mem::take(&mut k.changed)));
            (root, selection, kept)
        };
        tracing::debug!(target: "drake::recursive", ?cursor, marks = selection.len(), kept = kept.is_some(),
            "recursive: listing restored");
        let refresh_after = if let Some((rows, changed)) = kept {
            self.imp().tab().dir_model.load_kept(&root, rows);
            changed
        } else {
            self.imp().tab().dir_model.load(&root);
            false
        };
        let generation = self.imp().tab().dir_model.generation();
        self.imp()
            .tab()
            .refresh_after_load
            .set(refresh_after.then_some(generation));
        *self.imp().tab().pending_select_restore.borrow_mut() = Some(super::imp::RestoreState {
            dir: self.imp().tab().dir_model.current_path(),
            generation,
            focus_path: cursor,
            selection,
            had_view_focus: self.focus_is_in_file_view(),
            focus_region: self.focus_region_weak(),
            intent: true,
            cursor_gen: self.imp().tab().cursor_gen.get(),
            marks_gen: self.imp().tab().marks_gen.get(),
            ..Default::default()
        });
    }

    pub(super) fn recursive_kept_listing_changed(&self) {
        if let Some(kept) = self.imp().tab().recursive.borrow_mut().kept.as_mut() {
            if !kept.changed {
                tracing::debug!(target: "drake::recursive", root = %kept.root.display(), "recursive: kept listing changed on disk");
            }
            kept.changed = true;
        }
    }

    fn recursive_resume_over(&self) -> bool {
        let tab = self.imp().tab();
        let mut st = tab.recursive.borrow_mut();
        let Some(over) = st.over.take() else {
            return false;
        };
        let marks = st.marks.take();
        *st = RecursiveState {
            frozen: Some(over),
            marks,
            ..RecursiveState::default()
        };
        tracing::debug!(target: "drake::recursive", "recursive: back to the search hit view it was opened over");
        true
    }

    fn recursive_show_marks(&self) {
        let current = self.imp().tab().recursive.borrow().current.clone();
        if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
            dv.set_search(None, current.as_deref());
        }
        if let Some(tv) = self.imp().tab().thumbnail_view.borrow().as_ref() {
            tv.set_search(None, current.as_deref());
        }
    }

    pub(super) fn recursive_confirm(&self) {
        let keep_cursor = self.imp().tab().recursive_keep_cursor.replace(false);
        let shown = self.imp().tab().dir_model.imp().items.borrow().len();
        let text = self
            .imp()
            .command_line
            .borrow()
            .as_ref()
            .map_or_default(super::command_line::CommandLine::text);
        let (complete, hits) = {
            let tab = self.imp().tab();
            let st = tab.recursive.borrow();
            match st.run.as_ref() {
                Some(run) if run.view.is_some() => {
                    let status = run.session.status();
                    (run.session.settled() && status.hits == shown, status.hits)
                }
                _ => (false, 0),
            }
        };
        self.recursive_stop_run();
        let (origin, current) = {
            let tab = self.imp().tab();
            let mut st = tab.recursive.borrow_mut();
            st.held = None;
            (st.origin.clone(), st.current.take())
        };
        self.imp().tab().recursive.borrow_mut().kept = None;
        tracing::info!(target: "drake::recursive", shown, hits, complete, ?current, "recursive: confirm");
        self.close_search_line();
        if let Some(origin) = origin {
            let view_id = NEXT_SEARCH_HIT_VIEW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.imp().tab().recursive.borrow_mut().frozen = Some(Frozen {
                origin,
                term: text,
                hits: shown,
                complete,
                view_id,
                gone: Tombstones::default(),
            });
        }
        self.recursive_show_marks();
        if !keep_cursor {
            match current.and_then(|p| self.index_of_path(&p)) {
                Some(i) => {
                    self.user_placed_cursor();
                    self.focus_active_view(i);
                }
                None => {
                    self.grab_active_view_focus();
                }
            }
        }
        self.refresh_status();
    }

    pub(super) fn recursive_cancel(&self) {
        let keep_cursor = self.imp().tab().recursive_keep_cursor.replace(false);
        let (had_view, typed) = {
            let tab = self.imp().tab();
            let st = tab.recursive.borrow();
            (
                st.run.as_ref().is_some_and(|r| r.view.is_some()),
                st.run.is_some(),
            )
        };
        self.recursive_stop_run();
        let origin = self.imp().tab().recursive.borrow().origin.clone();
        tracing::debug!(target: "drake::recursive", keep_cursor, had_view, typed, "recursive: cancel");
        let line_had_focus = self.search_line_has_focus();
        self.close_search_line();
        let current = self.imp().tab().recursive.borrow().current.clone();
        if self.recursive_resume_over() {
            self.recursive_show_marks();
            if line_had_focus {
                self.recursive_focus_in_list(current);
            }
            self.refresh_status();
            return;
        }
        let kept = self.imp().tab().recursive.borrow_mut().kept.take();
        *self.imp().tab().recursive.borrow_mut() = RecursiveState {
            origin: origin.clone(),
            kept: kept.filter(|_| !keep_cursor),
            ..RecursiveState::default()
        };
        self.recursive_show_marks();
        self.dispatch(Command::SetSelection {
            tab: None,
            window_id: self.window_id(),
            paths: self.selected_paths(),
        });
        if keep_cursor {
            self.recursive_view_layout(false);
            if !line_had_focus {
                return;
            }
            self.grab_active_view_focus();
            return;
        }
        let cursor = origin.and_then(|o| o.cursor);
        if had_view {
            self.recursive_restore_listing(cursor);
        } else {
            self.focus_start_or_first(cursor);
        }
        let tab = self.imp().tab();
        let mut st = tab.recursive.borrow_mut();
        st.origin = None;
        st.kept = None;
    }

    fn recursive_focus_in_list(&self, path: Option<PathBuf>) {
        match path.and_then(|p| self.index_of_path(&p)) {
            Some(i) => self.focus_active_view(i),
            None => {
                self.grab_active_view_focus();
            }
        }
    }

    pub(super) fn recursive_flat(&self) {
        self.recursive_stop_run();
        self.close_search_line();
        *self.imp().tab().recursive.borrow_mut() = RecursiveState::default();
        self.recursive_show_marks();
        self.recursive_view_layout(false);
        tracing::debug!(target: "drake::recursive", "recursive: flat view");
        self.set_flat_view(true, "recursive");
        self.grab_active_view_focus();
    }

    pub(super) fn recursive_to_search(&self) {
        self.line_pop_recursive();
        let had_view = self
            .imp()
            .tab()
            .recursive
            .borrow()
            .run
            .as_ref()
            .is_some_and(|r| r.view.is_some());
        self.recursive_stop_run();
        let current = self.imp().tab().recursive.borrow().current.clone();
        if self.recursive_resume_over() {
            self.recursive_show_marks();
            tracing::debug!(target: "drake::recursive", ?current, "recursive: back to search over the search hit view");
            self.search_resume(current);
            return;
        }
        let prev = std::mem::take(&mut *self.imp().tab().recursive.borrow_mut());
        let (origin, kept) = (prev.origin, prev.kept);
        let cursor = origin.as_ref().and_then(|o| o.cursor.clone());
        if had_view {
            *self.imp().tab().recursive.borrow_mut() = RecursiveState {
                origin: origin.clone(),
                kept,
                ..RecursiveState::default()
            };
            self.recursive_restore_listing(cursor.clone());
            *self.imp().tab().recursive.borrow_mut() = RecursiveState::default();
        } else {
            self.dispatch(Command::SetSelection {
                tab: None,
                window_id: self.window_id(),
                paths: self.selected_paths(),
            });
        }
        self.recursive_show_marks();
        tracing::debug!(target: "drake::recursive", ?cursor, "recursive: back to search");
        self.search_resume(cursor);
    }

    pub(super) fn recursive_focus_left(&self) {
        if !self.in_recursive_mode() || !crate::config::get().search.end_on_focus_leave {
            return;
        }
        if !self.is_active() {
            tracing::debug!(target: "drake::recursive", "recursive: window deactivated, the line keeps the search");
            return;
        }
        let edge = if self
            .imp()
            .tab()
            .recursive
            .borrow()
            .run
            .as_ref()
            .is_some_and(|r| r.view.is_some())
        {
            "mode.recursive-confirm"
        } else {
            "mode.recursive-cancel"
        };
        self.end_recursive_keeping_cursor(edge, "focus left the recursive line");
    }

    pub(super) fn end_recursive_keeping_cursor(&self, edge: &str, why: &str) {
        tracing::debug!(target: "drake::recursive", why, edge, "recursive: end");
        self.imp().tab().recursive_keep_cursor.set(true);
        let result = self.dispatch(Command::ModeTransition {
            window_id: self.window_id(),
            action: edge.into(),
        });
        if !matches!(result, crate::core::CommandResult::Ok) {
            self.imp().tab().recursive_keep_cursor.set(false);
            tracing::debug!(target: "drake::recursive", ?result, "recursive: end refused");
        }
    }

    pub(super) fn recursive_folder_changed(
        &self,
        path: &std::path::Path,
        nav: Option<&super::search::LineNavKind>,
    ) {
        if let Some(nav) = nav.filter(|_| self.in_recursive_mode()) {
            let old = self
                .imp()
                .tab()
                .recursive
                .borrow()
                .origin
                .as_ref()
                .map(|o| o.root.clone());
            self.recursive_stop_run();
            *self.imp().tab().recursive.borrow_mut() = RecursiveState {
                origin: Some(Origin {
                    root: path.to_path_buf(),
                    cursor: None,
                }),
                ..RecursiveState::default()
            };
            self.line_step_done(nav);
            if let Some(line) = self.imp().command_line.borrow().as_ref() {
                line.clear();
            }
            self.recursive_show_marks();
            self.recursive_view_layout(false);
            self.refresh_status();
            tracing::info!(target: "drake::recursive", ?old, new = ?path, ?nav, "recursive: new root from the line");
            return;
        }
        if self.in_recursive_mode() {
            self.end_recursive_keeping_cursor("mode.recursive-cancel", "folder changed");
        }
        if self
            .imp()
            .tab()
            .recursive
            .borrow_mut()
            .frozen
            .take()
            .is_some()
        {
            tracing::debug!(target: "drake::recursive", "recursive: search hit view left by navigation");
        }
        *self.imp().tab().recursive.borrow_mut() = RecursiveState::default();
        self.recursive_view_layout(false);
    }

    pub(super) fn recursive_leave_hit_view(&self) -> bool {
        let Some(frozen) = self.imp().tab().recursive.borrow_mut().frozen.take() else {
            return false;
        };
        let marks = self
            .imp()
            .tab()
            .recursive
            .borrow_mut()
            .marks
            .take()
            .map_or(0, |m| m.len());
        tracing::debug!(target: "drake::recursive", term = frozen.term, marks, "recursive: search hit view left, marks dropped");
        let cursor = frozen.origin.cursor.clone();
        self.imp().tab().recursive.borrow_mut().origin = Some(frozen.origin);
        self.recursive_restore_listing(cursor);
        self.imp().tab().recursive.borrow_mut().origin = None;
        self.refresh_status();
        true
    }

    pub(super) fn recursive_reveal_in_root(&self, path: PathBuf) -> bool {
        let Some(frozen) = self.imp().tab().recursive.borrow_mut().frozen.take() else {
            return false;
        };
        self.imp().tab().recursive.borrow_mut().marks = None;
        tracing::debug!(target: "drake::recursive", term = frozen.term, ?path, "recursive: search hit view left to reveal a hit");
        self.imp().tab().recursive.borrow_mut().origin = Some(frozen.origin);
        self.recursive_restore_listing(Some(path.clone()));
        if self.mode_policy().target_marks {
            if let Some(state) = self
                .imp()
                .tab()
                .pending_select_restore
                .borrow_mut()
                .as_mut()
            {
                state.selection = vec![path];
            }
        }
        self.imp().tab().recursive.borrow_mut().origin = None;
        self.refresh_status();
        true
    }

    pub(super) fn recursive_hidden_changed(&self) {
        if !self.in_recursive_mode() || self.imp().tab().recursive.borrow().run.is_none() {
            return;
        }
        tracing::debug!(target: "drake::recursive", "recursive: hidden toggled, new session");
        self.recursive_stop_run();
        self.recursive_changed();
    }

    pub(super) fn recursive_step(&self, forward: bool) -> bool {
        let Some(sel) = self.imp().tab().selection.borrow().clone() else {
            return false;
        };
        let n = sel.n_items();
        if n == 0 {
            return false;
        }
        let from = self
            .imp()
            .tab()
            .recursive
            .borrow()
            .current
            .clone()
            .and_then(|p| self.index_of_path(&p));
        let i = match from {
            Some(f) if forward => (f + 1) % n,
            Some(f) => (f + n - 1) % n,
            None if forward => 0,
            None => n - 1,
        };
        {
            let tab = self.imp().tab();
            let mut st = tab.recursive.borrow_mut();
            st.current = self.path_at(i);
            if let Some(held) = st.held.take() {
                tracing::debug!(target: "drake::recursive", ?held, "recursive: held hit dropped by a step");
            }
        }
        self.reveal_row(i);
        self.recursive_show_marks();
        true
    }

    pub(super) fn recursive_status_text(&self) -> Option<String> {
        let mut base = self.recursive_status_base()?;
        let note = self
            .imp()
            .tab()
            .recursive
            .borrow()
            .run
            .as_ref()
            .and_then(|r| r.session.status().zoxide);
        if let Some(note) = note {
            let text = match note {
                crate::core::recursive_search::session::ZoxideNote::TimedOut => {
                    crate::strings::MSG_RECURSIVE_ZOXIDE_TIMED_OUT.to_string()
                }
                crate::core::recursive_search::session::ZoxideNote::Failed(why) => {
                    crate::strings::msg_recursive_zoxide_failed(&why)
                }
            };
            base = format!("{base} · {text}");
        }
        let marked = self.recursive_marks_len().filter(|&n| n > 0);
        let Some(marked) = marked else {
            return Some(base);
        };
        let shown = self
            .imp()
            .tab()
            .selection
            .borrow()
            .as_ref()
            .map_or(0, |s| s.selection().size());
        let hidden = (marked as u64).saturating_sub(shown);
        Some(format!(
            "{base} · {}",
            crate::strings::msg_recursive_marks(
                marked,
                usize::try_from(hidden).unwrap_or(usize::MAX)
            )
        ))
    }

    fn recursive_status_base(&self) -> Option<String> {
        use crate::strings as s;
        let tab = self.imp().tab();
        let st = tab.recursive.borrow();
        if let Some(frozen) = st.frozen.as_ref() {
            return Some(if frozen.complete {
                s::msg_recursive_hits(frozen.hits, frozen.hits)
            } else {
                s::msg_recursive_incomplete(frozen.hits)
            });
        }
        if !self.in_recursive_mode() {
            return None;
        }
        let Some(run) = st.run.as_ref() else {
            return Some(s::MSG_RECURSIVE_TYPE_A_TERM.to_string());
        };
        if run.view.is_none() {
            return Some(s::MSG_RECURSIVE_TYPE_A_TERM.to_string());
        }
        let status = run.session.status();
        let shown = self.imp().tab().dir_model.imp().items.borrow().len();
        Some(match (&status.walk, &status.match_stopped, &status.fault) {
            (_, _, Some(why))
            | (_, Some(why), _)
            | (Some(WalkOutcome::Ended(WalkEnd::Failed(why))), _, _) => {
                s::msg_recursive_failed(why)
            }
            _ if !run.session.settled() || shown < status.hits => {
                s::msg_recursive_searching(shown, status.candidates)
            }
            (
                Some(WalkOutcome::CappedCandidates | WalkOutcome::Ended(WalkEnd::Capped(_))),
                _,
                _,
            ) => s::msg_recursive_capped(shown, status.candidates),
            (Some(WalkOutcome::Ended(WalkEnd::Partial(_)) | WalkOutcome::Interrupted), _, _) => {
                s::msg_recursive_incomplete(shown)
            }
            _ => s::msg_recursive_hits(shown, status.candidates),
        })
    }

    #[cfg(feature = "test-hooks")]
    pub(super) fn recursive_validation_state(
        &self,
        raw: &super::validation::RawPaths,
    ) -> serde_json::Value {
        let tab = self.imp().tab();
        let st = tab.recursive.borrow();
        let status = st.run.as_ref().map(|r| r.session.status());
        serde_json::json!({
            "mode": self.in_recursive_mode(),
            "session": st.run.as_ref().map(|r| r.session.id().0),
            "view": st.run.as_ref().is_some_and(|r| r.view.is_some()) || st.frozen.is_some(),
            "current": st.current,
            "term_error": st.term_error.as_ref().map(std::string::ToString::to_string),
            "candidates": status.as_ref().map(|s| s.candidates),
            "hits": status.as_ref().map(|s| s.hits),
            "settled": st.run.as_ref().map(|r| r.session.settled()),
            "walk": status.as_ref().and_then(|s| s.walk.as_ref()).map(|w| format!("{w:?}")),
            "frozen": st.frozen.as_ref().map(|f| serde_json::json!({"hits": f.hits, "complete": f.complete, "term": f.term})),
            "discovery_order": self.imp().tab().dir_model.is_hits(),
            "hit_sort": self.imp().tab().detail_view.borrow().as_ref()
                .filter(|dv| dv.hit_list())
                .and_then(super::views::detail::DetailView::primary_sort)
                .map(|(key, order)| format!("{key} {order:?}")),
            "held": st.held,
            "over": st.over.is_some(),
            "root": st.origin.as_ref().map(|o| raw.token(&o.root)),
            "line_steps": self.imp().tab().line_steps.borrow().iter().map(|s| match s {
                super::search::LineStep::Entered { from } => from.display().to_string(),
                super::search::LineStep::Recursive => "//".to_string(),
            }).collect::<Vec<_>>(),
            "line_nav": self.imp().tab().line_nav.borrow().is_some(),
            "zoxide_pending": st.run.as_ref().map(|r| r.session.zoxide_pending()),
            "view_id": st.frozen.as_ref().map(|f| f.view_id),
            "gone": st.frozen.as_ref().map(|f| f.gone.len()),
            "folding": st.folding,
            "last_file_op": self.imp().last_file_op.borrow().clone(),
            "zoxide_note": status.as_ref().and_then(|s| s.zoxide.as_ref()).map(|n| format!("{n:?}")),
            "marks": st.marks.as_ref().map(|m| m.iter().map(|p| raw.token(p)).collect::<Vec<_>>()),
        })
    }
}

const FOLD_CHUNK: usize = 4096;
/// Removal and insertion budgets keep sorted-list shifts within a main-loop turn.
const FOLD_REMOVE: u32 = 2048;
/// Insert fewer rows because each sorted insertion shifts the published list.
const FOLD_INSERT: usize = 128;

impl DrakeWindow {
    pub(super) fn recursive_fold_enqueue(&self, edit: Option<EditRef>, changes: Vec<PathChange>) {
        let start = {
            let tab = self.imp().tab();
            let mut st = tab.recursive.borrow_mut();
            st.fold_queue.extend(changes.into_iter().map(|c| (edit, c)));
            !st.fold_queue.is_empty() && !std::mem::replace(&mut st.folding, true)
        };
        if !start {
            return;
        }
        let Some(view) = self
            .imp()
            .tab()
            .recursive
            .borrow()
            .frozen
            .as_ref()
            .map(|f| f.view_id)
        else {
            self.imp().tab().recursive.borrow_mut().folding = false;
            return;
        };
        let weak = self.downgrade();
        let tab_ref = self.tab_ref();
        let bound = self.tab_weak();
        glib::spawn_future_local(async move {
            loop {
                let Some(win) = weak.upgrade() else { return };
                let Some(acting) = win.enter(&tab_ref) else {
                    return;
                };
                let Some(group) = win.recursive_fold_next_group() else {
                    win.imp().tab().recursive.borrow_mut().folding = false;
                    return;
                };
                drop(acting);
                drop(win);
                #[cfg(feature = "test-hooks")]
                if let Err(e) = crate::ops::wayland_test::fold().await {
                    tracing::warn!(target: "drake::recursive", error = %e, "recursive: fold gate");
                }
                if !Self::recursive_fold_group(&bound, view, group).await {
                    if let Some(win) = weak.upgrade() {
                        let tab = win.imp().tab();
                        let mut st = tab.recursive.borrow_mut();
                        st.fold_queue.clear();
                        st.folding = false;
                    }
                    tracing::debug!(target: "drake::recursive", view, "recursive: fold dropped, view left");
                    return;
                }
            }
        });
    }

    fn recursive_fold_next_group(&self) -> Option<FoldGroup> {
        let tab = self.imp().tab();
        let mut st = tab.recursive.borrow_mut();
        loop {
            let (edit, change) = st.fold_queue.pop_front()?;
            match change {
                PathChange::Created { .. } => {}
                PathChange::Renamed { from, to } => return Some(FoldGroup::Renamed { from, to }),
                PathChange::Left { path } => {
                    let mut paths = vec![path];
                    while let Some((e, PathChange::Left { .. })) = st.fold_queue.front() {
                        if *e != edit {
                            break;
                        }
                        if let Some((_, PathChange::Left { path })) = st.fold_queue.pop_front() {
                            paths.push(path);
                        }
                    }
                    return Some(FoldGroup::Left { edit, paths });
                }
                PathChange::Restored {
                    path,
                    subtree_complete,
                } => {
                    let Some(edit) = edit else { continue };
                    let mut paths = vec![(path, subtree_complete)];
                    while let Some((e, PathChange::Restored { .. })) = st.fold_queue.front() {
                        if *e != Some(edit) {
                            break;
                        }
                        if let Some((
                            _,
                            PathChange::Restored {
                                path,
                                subtree_complete,
                            },
                        )) = st.fold_queue.pop_front()
                        {
                            paths.push((path, subtree_complete));
                        }
                    }
                    return Some(FoldGroup::Restored { edit, paths });
                }
            }
        }
    }

    fn recursive_view_is(&self, view: u64) -> bool {
        self.imp()
            .tab()
            .recursive
            .borrow()
            .frozen
            .as_ref()
            .is_some_and(|f| f.view_id == view)
    }

    async fn recursive_fold_yield(weak: &super::tabs::TabWeak, view: u64) -> bool {
        glib::timeout_future_with_priority(glib::Priority::DEFAULT_IDLE, std::time::Duration::ZERO)
            .await;
        weak.upgrade().is_some_and(|w| w.recursive_view_is(view))
    }

    async fn recursive_fold_scan(
        weak: &super::tabs::TabWeak,
        view: u64,
        paths: &std::collections::HashSet<PathBuf>,
        cursor: Option<&std::path::Path>,
    ) -> Option<(Vec<(u32, u32)>, Option<u32>)> {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        let mut cursor_at = None;
        let mut i = 0usize;
        loop {
            {
                let win = weak.upgrade()?;
                let model = &win.imp().tab().dir_model;
                let n = model.row_count();
                if i >= n {
                    return Some((runs, cursor_at));
                }
                let end = (i + FOLD_CHUNK).min(n);
                for j in i..end {
                    let j = super::saturating_u32(j);
                    let Some(e) = model.entry_at(j) else { continue };
                    if cursor_at.is_none() && cursor.is_some_and(|c| e.path_is(c)) {
                        cursor_at = Some(j);
                    }
                    if covered_by(paths, &e.path()) {
                        match runs.last_mut() {
                            Some((s, len)) if *s + *len == j => *len += 1,
                            _ => runs.push((j, 1)),
                        }
                    }
                }
                i = end;
            }
            if !Self::recursive_fold_yield(weak, view).await {
                return None;
            }
        }
    }

    async fn recursive_fold_group(
        weak: &super::tabs::TabWeak,
        view: u64,
        group: FoldGroup,
    ) -> bool {
        let started = std::time::Instant::now();
        let Some(win) = weak.upgrade() else {
            return false;
        };
        let cursor = win.focused_path().filter(|_| win.focus_is_in_file_view());
        let cursor_index = cursor.as_ref().and_then(|p| win.index_of_path(p));
        let gen = win.imp().tab().cursor_gen.get();
        drop(win);
        let (kind, touched) = match group {
            FoldGroup::Left { edit, paths } => {
                let set: std::collections::HashSet<PathBuf> = paths.into_iter().collect();
                let Some((runs, cursor_at)) =
                    Self::recursive_fold_scan(weak, view, &set, cursor.as_deref()).await
                else {
                    return false;
                };
                // Model indices are discovery order and include hidden rows;
                // the cursor's index is its shown position, sorted or not.
                // `slot` follows the cursor's shown position through the
                // removals: each removed row shown above it moves it up, and
                // once the cursor row itself is gone the slot is where its
                // successor slides in. Positions are read before each run is
                // taken, as earlier runs have shifted them. Remove runs
                // backwards so earlier scanned indices remain valid.
                let mut slot = cursor_index.filter(|_| cursor_at.is_some());
                let mut touched = 0usize;
                for &(start, len) in runs.iter().rev() {
                    let mut left = len;
                    while left > 0 {
                        let take = left.min(FOLD_REMOVE);
                        let at = start + left - take;
                        let Some(win) = weak.upgrade() else {
                            return false;
                        };
                        if let Some(tracked) = slot {
                            // While the cursor row is shown, its position wins
                            // (a re-sort between turns may have moved it).
                            let c = cursor
                                .as_ref()
                                .and_then(|p| win.index_of_path(p))
                                .unwrap_or(tracked);
                            if c != tracked {
                                tracing::debug!(target: "drake::recursive", tracked, now = c, "recursive: fold follows the cursor to its new position");
                            }
                            let above = (at..at + take)
                                .filter_map(|k| win.imp().tab().dir_model.entry_at(k))
                                .filter(|e| Some(e.path()) != cursor)
                                .filter(|e| win.index_of_path(&e.path()).is_some_and(|i| i < c))
                                .count();
                            slot = Some(c.saturating_sub(u32::try_from(above).unwrap_or(u32::MAX)));
                        }
                        let taken = win.imp().tab().dir_model.take_run(at, take);
                        {
                            let tab = win.imp().tab();
                            let mut st = tab.recursive.borrow_mut();
                            for e in &taken {
                                if let Some(m) = st.marks.as_mut() {
                                    m.remove(&e.path());
                                }
                            }
                            if let (Some(edit), Some(f)) = (edit, st.frozen.as_mut()) {
                                f.gone.bury(
                                    edit,
                                    taken.iter().map(|e| Gone {
                                        rank: e.hit_rank(),
                                        path: e.path(),
                                        item: e.clone(),
                                    }),
                                );
                            }
                        }
                        touched += taken.len();
                        left -= take;
                        drop(win);
                        if !Self::recursive_fold_yield(weak, view).await {
                            return false;
                        }
                    }
                }
                let Some(win) = weak.upgrade() else {
                    return false;
                };
                tracing::debug!(target: "drake::recursive", ?slot, "recursive: fold's landing slot for a removed cursor row");
                win.recursive_fold_cursor(cursor.as_ref(), slot, gen);
                ("left", touched)
            }
            FoldGroup::Renamed { from, to } => {
                let set: std::collections::HashSet<PathBuf> =
                    std::iter::once(from.clone()).collect();
                let Some((runs, _)) = Self::recursive_fold_scan(weak, view, &set, None).await
                else {
                    return false;
                };
                let mut touched = 0usize;
                for &(start, len) in &runs {
                    let mut done = 0u32;
                    while done < len {
                        let step = (len - done).min(super::saturating_u32(FOLD_CHUNK));
                        let Some(win) = weak.upgrade() else {
                            return false;
                        };
                        let root = win
                            .imp()
                            .tab()
                            .recursive
                            .borrow()
                            .frozen
                            .as_ref()
                            .map(|f| f.origin.root.clone());
                        for i in start + done..start + done + step {
                            let Some(e) = win.imp().tab().dir_model.entry_at(i) else {
                                continue;
                            };
                            let old = e.path();
                            let Some(new) = remap(&old, &from, &to) else {
                                continue;
                            };
                            e.rename_to(&new);
                            if let Some(rel) = root
                                .as_ref()
                                .and_then(|r| new.parent()?.strip_prefix(r).ok())
                            {
                                e.set_flat_folder(rel.to_string_lossy().into_owned());
                            }
                            let tab = win.imp().tab();
                            let mut st = tab.recursive.borrow_mut();
                            if let Some(m) = st.marks.as_mut() {
                                if m.remove(&old) {
                                    m.insert(new);
                                }
                            }
                        }
                        win.imp().tab().dir_model.changed_run(start + done, step);
                        touched += step as usize;
                        done += step;
                        drop(win);
                        if !Self::recursive_fold_yield(weak, view).await {
                            return false;
                        }
                    }
                }
                let Some(win) = weak.upgrade() else {
                    return false;
                };
                if let Some(f) = win.imp().tab().recursive.borrow_mut().frozen.as_mut() {
                    f.gone.remap(&from, &to);
                }
                let cursor = cursor.map(|c| remap(&c, &from, &to).unwrap_or(c));
                win.recursive_fold_cursor(cursor.as_ref(), None, gen);
                ("renamed", touched)
            }
            FoldGroup::Restored { edit, paths } => {
                // Raising is O(buried × depth); process path slices per turn.
                let mut up = Vec::new();
                for slice in paths.chunks(FOLD_CHUNK) {
                    let Some(win) = weak.upgrade() else {
                        return false;
                    };
                    let raised = win
                        .imp()
                        .tab()
                        .recursive
                        .borrow_mut()
                        .frozen
                        .as_mut()
                        .map_or_default(|f| f.gone.raise(edit, slice));
                    up.extend(raised);
                    drop(win);
                    if !Self::recursive_fold_yield(weak, view).await {
                        return false;
                    }
                }
                up.sort_by_key(|g| g.rank);
                let total = up.len();
                let mut pending = up.into_iter().peekable();
                while pending.peek().is_some() {
                    let Some(win) = weak.upgrade() else {
                        return false;
                    };
                    let model = &win.imp().tab().dir_model;
                    let rank_at = |i: usize| {
                        model
                            .entry_at(super::saturating_u32(i))
                            .map_or(u32::MAX, |e| e.hit_rank())
                    };
                    let mut budget = FOLD_INSERT;
                    while budget > 0 && pending.peek().is_some() {
                        let first = pending.peek().map_or(0, |g| g.rank);
                        let pos = insert_position(model.row_count(), first, rank_at);
                        let next_rank = (pos < model.row_count()).then(|| rank_at(pos));
                        let mut run = Vec::new();
                        while budget > 0 {
                            match pending.peek() {
                                Some(g) if next_rank.is_none_or(|r| g.rank < r) => {
                                    if let Some(g) = pending.next() {
                                        run.push(g.item);
                                    }
                                    budget -= 1;
                                }
                                _ => break,
                            }
                        }
                        model.put_run(super::saturating_u32(pos), run);
                    }
                    drop(win);
                    if !Self::recursive_fold_yield(weak, view).await {
                        return false;
                    }
                }
                let Some(win) = weak.upgrade() else {
                    return false;
                };
                tracing::debug!(target: "drake::recursive", seq = edit.seq, count = total, "recursive: restored");
                win.recursive_fold_cursor(cursor.as_ref(), None, gen);
                ("restored", total)
            }
        };
        let Some(win) = weak.upgrade() else {
            return false;
        };
        let rows = win.imp().tab().dir_model.row_count();
        if let Some(f) = win.imp().tab().recursive.borrow_mut().frozen.as_mut() {
            f.hits = rows;
        }
        win.dispatch(crate::core::Command::SetSelection {
            tab: None,
            window_id: win.window_id(),
            paths: win.selected_paths(),
        });
        win.refresh_status();
        tracing::debug!(target: "drake::recursive", view, kind, touched, rows, ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX), "recursive: fold");
        true
    }

    fn recursive_fold_cursor(
        &self,
        cursor: Option<&PathBuf>,
        index_after_removal: Option<u32>,
        gen: u64,
    ) {
        if self.imp().tab().cursor_gen.get() != gen {
            return;
        }
        let Some(path) = cursor else { return };
        let n = self.shown_row_count();
        let target = self
            .index_of_path(path)
            .or_else(|| index_after_removal.filter(|_| n > 0).map(|i| i.min(n - 1)));
        if let Some(i) = target {
            if self.focus_still_free(None) {
                self.focus_active_view(i);
            } else {
                self.focus_row_at_index(i);
            }
        }
    }
}
