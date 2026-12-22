use std::path::PathBuf;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::core::binding::DRAKE;
use crate::core::recursive_search::term::{Limits, SearchTerm, TermError};
use crate::core::Command;
use crate::model::FileEntry;

use super::views::ViewKind;
use super::DrakeWindow;

#[derive(Debug, Default)]
pub struct SearchState {
    start: Option<PathBuf>,
    current: Option<PathBuf>,
    term: Option<Rc<SearchTerm>>,
    term_error: Option<TermError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MatchKind {
    Folder,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineStep {
    Entered { from: PathBuf },
    Recursive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineNavKind {
    Enter { from: PathBuf },
    Back,
}

#[derive(Debug, Clone)]
pub struct LineNav {
    pub kind: LineNavKind,
    pub generation: crate::core::effect::EffectId,
}

impl DrakeWindow {
    pub(super) fn after_transition(&self, action: &str) {
        match action {
            "mode.normal-search" => self.search_begin(),
            "mode.search-confirm" | "mode.search-confirm.folder" | "mode.search-confirm.file" => {
                self.search_confirm();
            }
            "mode.search-open.file" => self.search_open_file(),
            "mode.search-cancel" => self.search_cancel(),
            "mode.search-recursive" => self.recursive_begin(),
            "mode.recursive-search" => self.recursive_to_search(),
            "mode.recursive-confirm"
            | "mode.recursive-confirm.folder"
            | "mode.recursive-confirm.file" => self.recursive_confirm(),
            "mode.recursive-open.file" => self.recursive_open_file(),
            "mode.recursive-cancel" => self.recursive_cancel(),
            "mode.recursive-flat" => self.recursive_flat(),
            _ => {}
        }
    }

    pub(super) fn take_search_start(&self) -> Option<PathBuf> {
        let start = std::mem::take(&mut *self.imp().tab().search.borrow_mut()).start;
        self.show_search_marks();
        start
    }

    pub(super) fn search_resume(&self, start: Option<PathBuf>) {
        *self.imp().tab().search.borrow_mut() = SearchState {
            start,
            ..SearchState::default()
        };
        self.show_search_marks();
        if let Some(line) = self.imp().command_line.borrow().as_ref() {
            line.clear();
            line.open(crate::strings::SEARCH_PROMPT);
        }
    }

    pub(super) fn in_search_mode(&self) -> bool {
        DRAKE.mode("search") == Some(self.core().borrow().mode())
    }

    fn search_begin(&self) {
        let start = self
            .focus_is_in_file_view()
            .then(|| self.focused_path())
            .flatten();
        tracing::debug!(target: "drake::search", ?start, "search: begin");
        *self.imp().tab().search.borrow_mut() = SearchState {
            start,
            ..SearchState::default()
        };
        self.show_search_marks();
        if let Some(line) = self.imp().command_line.borrow().as_ref() {
            line.open(crate::strings::SEARCH_PROMPT);
        }
    }

    pub(super) fn search_changed(&self) {
        if !self.in_search_mode() || !self.imp().acting_drives_window() {
            return;
        }
        let Some(line) = self.imp().command_line.borrow().clone() else {
            return;
        };
        let text = line.text();
        let compiled = (!text.is_empty())
            .then(|| SearchTerm::compile(&text, Limits::tuned(), crate::config::search_case()));
        let (term, term_error) = match compiled {
            None => (None, None),
            Some(Ok(t)) => (Some(Rc::new(t)), None),
            Some(Err(e)) => (None, Some(e)),
        };
        let best = term
            .as_ref()
            .and_then(|t| self.best_match_by(|name| t.score(name)));
        let current = best.and_then(|i| self.path_at(i));
        if let Some(i) = best {
            self.reveal_row(i);
        }
        line.set_no_match(!text.is_empty() && best.is_none());
        tracing::debug!(target: "drake::search", text, ?best, error = ?term_error, "search: changed");
        if let Some(e) = &term_error {
            self.show_status_message(
                &crate::strings::msg_search_term_invalid(e),
                tracing::Level::WARN,
            );
        }
        {
            let tab = self.imp().tab();
            let mut st = tab.search.borrow_mut();
            st.term = term;
            st.term_error = term_error;
            st.current = current;
        }
        self.show_search_marks();
    }

    fn search_confirm(&self) {
        let (current, start) = {
            let tab = self.imp().tab();
            let st = tab.search.borrow();
            (st.current.clone(), st.start.clone())
        };
        tracing::debug!(target: "drake::search", ?current, "search: confirm");
        self.close_search_line();
        self.imp().tab().search.borrow_mut().current = None;
        self.show_search_marks();
        match current.or(start).and_then(|p| self.index_of_path(&p)) {
            Some(i) => {
                self.user_placed_cursor();
                self.focus_active_view(i);
            }
            None => {
                self.grab_active_view_focus();
            }
        }
    }

    fn search_cancel(&self) {
        let keep_cursor = self.imp().tab().search_keep_cursor.replace(false);
        let start = std::mem::take(&mut *self.imp().tab().search.borrow_mut()).start;
        tracing::debug!(target: "drake::search", keep_cursor, ?start, "search: cancel");
        let line_had_focus = self.search_line_has_focus();
        self.close_search_line();
        self.show_search_marks();
        if keep_cursor && !line_had_focus {
            return;
        }
        if keep_cursor {
            self.grab_active_view_focus();
            return;
        }
        self.focus_start_or_first(start);
    }

    pub(super) fn focus_start_or_first(&self, start: Option<PathBuf>) {
        let n = self
            .imp()
            .tab()
            .selection
            .borrow()
            .as_ref()
            .map_or(0, gtk4::prelude::ListModelExt::n_items);
        if let Some(i) = start
            .and_then(|p| self.index_of_path(&p))
            .or((n > 0).then_some(0))
        {
            self.focus_active_view(i);
        } else {
            self.grab_active_view_focus();
            if let Some(state) = self
                .imp()
                .tab()
                .pending_select_restore
                .borrow_mut()
                .as_mut()
            {
                state.had_view_focus = true;
            }
        }
    }

    pub(super) fn search_focus_left(&self) {
        if !self.in_search_mode() || !crate::config::get().search.end_on_focus_leave {
            return;
        }
        if !self.is_active() {
            tracing::debug!(target: "drake::search", "search: window deactivated, the line keeps the search");
            return;
        }
        self.end_search_keeping_cursor("focus left the search line");
    }

    pub(super) fn search_folder_changed(&self, nav: Option<&LineNavKind>) {
        if let Some(nav) = nav.filter(|_| self.in_search_mode()) {
            self.line_step_done(nav);
            *self.imp().tab().search.borrow_mut() = SearchState::default();
            if let Some(line) = self.imp().command_line.borrow().as_ref() {
                line.clear();
            }
            self.show_search_marks();
            tracing::debug!(target: "drake::search", "search: folder entered, line stays open");
            return;
        }
        if self.in_search_mode() {
            self.end_search_keeping_cursor("folder changed");
        }
        self.clear_search_term();
    }

    pub(super) fn search_current_is_folder(&self) -> bool {
        self.search_current_kind() == Some(MatchKind::Folder)
    }

    fn search_current_kind(&self) -> Option<MatchKind> {
        let current = self.imp().tab().search.borrow().current.clone();
        self.match_kind(current)
    }

    pub(super) fn match_kind(&self, path: Option<PathBuf>) -> Option<MatchKind> {
        path.and_then(|p| self.entry_of(&p)).map(|e| {
            if e.sorts_as_dir() {
                MatchKind::Folder
            } else {
                MatchKind::File
            }
        })
    }

    pub(super) fn search_current_is_file(&self) -> bool {
        self.search_current_kind() == Some(MatchKind::File)
    }

    pub(super) fn search_open_file_in_place(&self) -> bool {
        let Some(path) = self.imp().tab().search.borrow().current.clone() else {
            return false;
        };
        tracing::debug!(target: "drake::search", ?path, "search: open file, line stays");
        self.launch_file(path);
        true
    }

    pub(super) fn search_edge_ready(&self, action: &str) -> bool {
        match action {
            "mode.search-confirm.folder" => self.search_current_kind() == Some(MatchKind::Folder),
            "mode.search-confirm.file" | "mode.search-open.file" => {
                self.search_current_kind() == Some(MatchKind::File)
            }
            "mode.search-confirm" => self.search_current_kind().is_none(),
            _ => true,
        }
    }

    fn search_open_file(&self) {
        let current = self.imp().tab().search.borrow().current.clone();
        tracing::debug!(target: "drake::search", ?current, "search: open file");
        self.search_confirm();
        if let Some(path) = current {
            self.launch_file(path);
        }
    }

    pub(super) fn search_enter_folder(&self) -> bool {
        let Some(dir) = self.imp().tab().search.borrow().current.clone() else {
            return false;
        };
        let from = self.imp().tab().dir_model.current_path();
        tracing::debug!(target: "drake::search", ?dir, "search: enter folder");
        self.line_navigate(dir, LineNavKind::Enter { from });
        true
    }

    pub(super) fn line_top_entered(&self) -> bool {
        matches!(
            self.imp().tab().line_steps.borrow().last(),
            Some(LineStep::Entered { .. })
        )
    }

    pub(super) fn line_top_recursive(&self) -> bool {
        matches!(
            self.imp().tab().line_steps.borrow().last(),
            Some(LineStep::Recursive)
        )
    }

    pub(super) fn line_back(&self) -> bool {
        let Some(LineStep::Entered { from }) = self.imp().tab().line_steps.borrow().last().cloned()
        else {
            tracing::debug!(target: "drake::search", "line: back refused, nothing left");
            return false;
        };
        tracing::debug!(target: "drake::search", ?from, "line: back");
        self.line_navigate(from, LineNavKind::Back);
        true
    }

    pub(super) fn line_navigate(&self, dir: PathBuf, kind: LineNavKind) {
        self.navigate(dir);
        let generation = self.imp().tab().nav_generation.get();
        *self.imp().tab().line_nav.borrow_mut() = Some(LineNav { kind, generation });
    }

    pub(super) fn line_nav_arrived(&self) -> Option<LineNavKind> {
        let nav = self.imp().tab().line_nav.borrow_mut().take()?;
        let current = self.imp().tab().nav_generation.get();
        if nav.generation != current {
            tracing::debug!(target: "drake::search", stamp = nav.generation.0, current = current.0, "line nav: stale stamp ignored");
            return None;
        }
        Some(nav.kind)
    }

    pub(super) fn line_nav_failed(&self, generation: crate::core::effect::EffectId) {
        let tab = self.imp().tab();
        let mut nav = tab.line_nav.borrow_mut();
        if nav.as_ref().is_some_and(|n| n.generation == generation) {
            tracing::debug!(target: "drake::search", stamp = generation.0, "line nav: failed, the line keeps its state");
            *nav = None;
        }
    }

    pub(super) fn line_step_done(&self, nav: &LineNavKind) {
        let tab = self.imp().tab();
        let mut steps = tab.line_steps.borrow_mut();
        match nav {
            LineNavKind::Enter { from } => steps.push(LineStep::Entered { from: from.clone() }),
            LineNavKind::Back => {
                if !matches!(steps.pop(), Some(LineStep::Entered { .. })) {
                    tracing::error!(target: "drake::search", "line: a back step arrived without an entry on top");
                }
            }
        }
        tracing::debug!(target: "drake::search", ?nav, depth = steps.len(), "line: step recorded");
    }

    pub(super) fn line_push_recursive(&self) {
        let tab = self.imp().tab();
        let mut steps = tab.line_steps.borrow_mut();
        steps.push(LineStep::Recursive);
        tracing::debug!(target: "drake::search", depth = steps.len(), "line: push //");
    }

    pub(super) fn line_pop_recursive(&self) {
        let tab = self.imp().tab();
        let mut steps = tab.line_steps.borrow_mut();
        if matches!(steps.last(), Some(LineStep::Recursive)) {
            steps.pop();
        } else {
            tracing::error!(target: "drake::search", ?steps, "line: back to search without // on top");
        }
        tracing::debug!(target: "drake::search", depth = steps.len(), "line: pop //");
    }

    pub(super) fn line_closed(&self) {
        let depth = std::mem::take(&mut *self.imp().tab().line_steps.borrow_mut()).len();
        let nav = self.imp().tab().line_nav.borrow_mut().take();
        if depth > 0 || nav.is_some() {
            tracing::debug!(target: "drake::search", depth, pending_nav = nav.is_some(), "line: closed, steps dropped");
        }
    }

    pub(super) fn end_search_keeping_cursor(&self, why: &str) {
        tracing::debug!(target: "drake::search", why, "search: end");
        self.imp().tab().search_keep_cursor.set(true);
        let result = self.dispatch(Command::ModeTransition {
            window_id: self.window_id(),
            action: "mode.search-cancel".into(),
        });
        if !matches!(result, crate::core::CommandResult::Ok) {
            self.imp().tab().search_keep_cursor.set(false);
            tracing::debug!(target: "drake::search", ?result, "search: end refused");
        }
    }

    pub(super) fn clear_search_term(&self) -> bool {
        let had = self.imp().tab().search.borrow_mut().term.take().is_some();
        if had {
            self.show_search_marks();
        }
        had
    }

    pub(super) fn search_term_active(&self) -> bool {
        self.imp().tab().search.borrow().term.is_some()
    }

    pub(super) fn search_step(&self, forward: bool) -> bool {
        let Some(term) = self.imp().tab().search.borrow().term.clone() else {
            return false;
        };
        let in_line = self.in_search_mode();
        let from = if in_line {
            let tab = self.imp().tab();
            let st = tab.search.borrow();
            st.current.clone().or(st.start.clone())
        } else {
            self.focused_path()
        };
        let from = from.and_then(|p| self.index_of_path(&p));
        let Some(i) = self.next_search_match(&term, from, forward) else {
            return false;
        };
        tracing::debug!(target: "drake::search", term = term.text(), ?from, i, forward, in_line, "search: step");
        if in_line {
            self.imp().tab().search.borrow_mut().current = self.path_at(i);
            self.reveal_row(i);
            self.show_search_marks();
        } else {
            self.user_placed_cursor();
            self.focus_row_at_index(i);
        }
        true
    }

    fn next_search_match(
        &self,
        term: &SearchTerm,
        from: Option<u32>,
        forward: bool,
    ) -> Option<u32> {
        let sel = self.imp().tab().selection.borrow().clone()?;
        let n = sel.n_items();
        if n == 0 {
            return None;
        }
        let matches = |i: u32| {
            sel.item(i)
                .and_downcast::<FileEntry>()
                .is_some_and(|e| term.matches(&e.name()))
        };
        let start = from.unwrap_or(if forward { n - 1 } else { 0 });
        (1..=n)
            .map(|k| {
                if forward {
                    (start + k) % n
                } else {
                    (start + n - k % n) % n
                }
            })
            .find(|&i| matches(i))
    }

    pub(super) fn path_at(&self, i: u32) -> Option<PathBuf> {
        self.imp()
            .tab()
            .selection
            .borrow()
            .as_ref()?
            .item(i)
            .and_downcast::<FileEntry>()
            .map(|e| e.path())
    }

    pub(super) fn reveal_row(&self, i: u32) {
        let view = self.imp().tab().current_view.get();
        tracing::debug!(i, ?view, "reveal_row");
        match view {
            ViewKind::Detail => {
                if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
                    dv.reveal(i);
                }
            }
            ViewKind::Thumb => {
                if let Some(tv) = self.imp().tab().thumbnail_view.borrow().as_ref() {
                    tv.reveal(i);
                }
            }
        }
    }

    pub(super) fn close_search_line(&self) {
        let line = self.imp().command_line.borrow().clone();
        let Some(line) = line else { return };
        if self.search_line_has_focus() {
            let grabbed = self.grab_active_view_focus();
            tracing::debug!(
                grabbed,
                "line: focus handed to the file view before closing"
            );
        }
        line.close();
    }

    pub(super) fn search_line_has_focus(&self) -> bool {
        let line = self.imp().command_line.borrow().clone();
        let focus = gtk4::prelude::GtkWindowExt::focus(self);
        match (line, focus) {
            (Some(line), Some(f)) => {
                &f == line.text_widget().upcast_ref::<gtk4::Widget>()
                    || f.is_ancestor(line.text_widget())
            }
            _ => false,
        }
    }

    fn show_search_marks(&self) {
        let (term, current) = {
            let tab = self.imp().tab();
            let st = tab.search.borrow();
            (st.term.clone(), st.current.clone())
        };
        if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
            dv.set_search(term.as_ref(), current.as_deref());
        }
        if let Some(tv) = self.imp().tab().thumbnail_view.borrow().as_ref() {
            tv.set_search(term.as_ref(), current.as_deref());
        }
    }

    #[cfg(feature = "test-hooks")]
    pub(super) fn search_validation_state(&self) -> serde_json::Value {
        let tab = self.imp().tab();
        let st = tab.search.borrow();
        let line = self.imp().command_line.borrow().clone();
        serde_json::json!({
            "open": line.as_ref().is_some_and(super::command_line::CommandLine::is_open),
            "text": line.as_ref().map(super::command_line::CommandLine::text),
            "selected": line.as_ref().and_then(|l| l.text_widget().selection_bounds()),
            "no_match": line.as_ref().is_some_and(|l| l.text_widget().has_css_class("no-match")),
            "current": st.current,
            "term": st.term.as_ref().map(|t| t.text()),
            "term_error": st.term_error.as_ref().map(std::string::ToString::to_string),
        })
    }
}
