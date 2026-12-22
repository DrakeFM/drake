use std::path::PathBuf;

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use super::DrakeWindow;
use crate::core::Command;
use crate::ops::trash_batch::report::{TrashEnd, TrashReport};
use crate::strings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListingSession {
    dir: PathBuf,
    flat: bool,
    search_hit_view: Option<u64>,
    epoch: u64,
}

#[derive(Debug, Clone)]
pub struct TrashStart {
    tab: super::tabs::TabRef,
    session: ListingSession,
    marks_gen: u64,
}

#[derive(Debug, Clone)]
pub struct Remark {
    tab: super::tabs::TabRef,
    session: ListingSession,
    marks_gen: u64,
    after_generation: u64,
    paths: Vec<PathBuf>,
}

impl DrakeWindow {
    pub(super) fn listing_session(&self) -> ListingSession {
        let imp = self.imp();
        ListingSession {
            dir: imp.tab().dir_model.current_path(),
            flat: imp.tab().flat_view.get(),
            search_hit_view: self.search_hit_view_id(),
            epoch: imp.tab().nav_epoch.get(),
        }
    }

    pub(super) fn start_trash(&self, operands: Vec<(PathBuf, Option<(u64, u64)>)>) -> bool {
        if operands.is_empty() {
            return false;
        }
        let start = TrashStart {
            tab: self.tab_ref(),
            session: self.listing_session(),
            marks_gen: self.imp().tab().marks_gen.get(),
        };
        let result = self.dispatch(Command::TrashExpecting { operands });
        if let crate::core::CommandResult::JobStarted { id } = result {
            self.imp().trash_jobs.borrow_mut().insert(id, start);
        }
        true
    }

    pub(super) fn on_trash_finished(&self, id: uuid::Uuid) {
        let start = self.imp().trash_jobs.borrow_mut().remove(&id);
        let report = {
            let core = self.core();
            let mut c = core.borrow_mut();
            let k = c.trash_reports.iter().position(|(j, _)| *j == id);
            k.and_then(|k| c.trash_reports.remove(k)).map(|(_, r)| r)
        };
        let (Some(start), Some(report)) = (start, report) else {
            return;
        };
        if self.imp().closed.get() {
            return;
        }
        if let Some(_acting) = self.enter(&start.tab) {
            if start.session == self.listing_session()
                && start.marks_gen == self.imp().tab().marks_gen.get()
            {
                *self.imp().trash_remark.borrow_mut() = Some(Remark {
                    tab: start.tab.clone(),
                    session: start.session,
                    marks_gen: start.marks_gen,
                    after_generation: self.imp().tab().dir_model.generation(),
                    paths: report.not_trashed(),
                });
            }
        }
        match &report.end {
            TrashEnd::Complete => {
                let no_trash = report.no_trash();
                if !no_trash.is_empty() {
                    self.offer_checked_delete(no_trash, None);
                }
            }
            TrashEnd::Stopped => {
                self.show_status_message(
                    &strings::msg_trash_cancelled(report.trashed_count(), report.operands.len()),
                    tracing::Level::INFO,
                );
            }
            TrashEnd::Stalled | TrashEnd::Broken { .. } => self.present_trash_stall_dialog(&report),
        }
    }

    pub(super) fn apply_trash_remark(&self) {
        let Some(remark) = self.imp().trash_remark.borrow().clone() else {
            return;
        };
        if !remark
            .tab
            .open()
            .is_some_and(|t| std::rc::Rc::ptr_eq(&t, &self.imp().tab()))
        {
            return;
        }
        if remark.session != self.listing_session()
            || remark.marks_gen != self.imp().tab().marks_gen.get()
        {
            tracing::debug!(target: "drake::selection", "trash remark dropped: listing or marks changed");
            self.imp().trash_remark.replace(None);
            return;
        }
        // Wait for the post-job listing; a rename intent owns this restore.
        if self.imp().tab().pending_rename.borrow().is_some()
            || self.imp().tab().dir_model.generation() <= remark.after_generation
        {
            return;
        }
        let Some(sel) = self.imp().tab().selection.borrow().clone() else {
            return;
        };
        let marked = gtk4::Bitset::new_empty();
        for path in &remark.paths {
            if let Some(i) = self.index_of_path(path) {
                marked.add(i);
            }
        }
        sel.set_selection(&marked, &gtk4::Bitset::new_range(0, sel.n_items()));
        tracing::debug!(target: "drake::selection", n = marked.size(), "trash remark applied");
        self.imp().trash_remark.replace(None);
    }

    fn present_trash_stall_dialog(&self, report: &TrashReport) {
        use crate::window::popup::{actions::Role, stack::Stack, Body, Surface};
        let heading = match &report.end {
            TrashEnd::Broken { .. } => strings::MSG_TRASH_HELPER_FAILED,
            _ => strings::MSG_TRASH_DISK_STOPPED,
        };
        let retry = report.retry();
        let delete = report.delete();
        let mut prose = vec![strings::msg_trash_stall_counts(
            report.trashed_count(),
            report.operands.len() - report.trashed_count(),
        )];
        if let Some(u) = report.unknown() {
            prose.push(strings::msg_trash_unknown(&u.path));
        }
        let unidentified: Vec<String> = report
            .unidentified()
            .map(|o| o.path.display().to_string())
            .collect();
        if !unidentified.is_empty() {
            prose.push(strings::msg_trash_unidentified(unidentified.len()));
        }
        for o in report.failures().take(5) {
            if let crate::ops::trash_batch::report::OperandStatus::Failed { message, .. } =
                &o.status
            {
                prose.push(message.clone());
            }
        }
        let mut stack = Stack::new();
        for p in &prose {
            stack = stack.prose(p);
        }
        tracing::debug!(
            retry = retry.len(),
            delete = delete.len(),
            "trash: stall dialog"
        );
        let mut surface = Surface::centred(heading.to_string()).body(Body::Stack(stack));
        surface = surface
            .action_close(Role::Cancel, strings::LBL_TRASH_LEAVE)
            .default();
        if !retry.is_empty() {
            let win = self.downgrade();
            let once = std::rc::Rc::new(std::cell::Cell::new(false));
            let label = strings::lbl_trash_retry(retry.len());
            surface = surface.action(Role::Primary, label, move || {
                let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                    return;
                };
                if once.replace(true) {
                    return;
                }
                win.start_trash(retry.iter().map(|(p, id)| (p.clone(), Some(*id))).collect());
            });
        }
        if !delete.is_empty() {
            let win = self.downgrade();
            let once = std::rc::Rc::new(std::cell::Cell::new(false));
            let label = strings::lbl_trash_delete(delete.len());
            surface = surface.action(Role::Destructive, label, move || {
                let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                    return;
                };
                if once.replace(true) {
                    return;
                }
                win.offer_checked_delete(delete.clone(), Some(strings::MSG_TRASH_DELETE_DETAIL));
            });
        }
        surface.present(self);
    }

    fn offer_checked_delete(&self, entries: Vec<(PathBuf, (u64, u64))>, explain: Option<&str>) {
        let n = entries.len();
        let message = if n == 1 {
            strings::MSG_TRASH_FALLBACK_ONE.to_string()
        } else {
            strings::msg_trash_fallback_many(n)
        };
        let explain = explain.unwrap_or(strings::MSG_TRASH_FALLBACK_DETAIL_HEAD);
        let paths: Vec<PathBuf> = entries.iter().map(|(p, _)| p.clone()).collect();
        let win = self.downgrade();
        self.confirm_permanent_delete_then(&paths, message, explain, move || {
            let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                return;
            };
            let entries = entries.clone();
            let weak = win.downgrade();
            glib::spawn_future_local(async move {
                let checked =
                    crate::TOKIO
                        .spawn({
                            let entries = entries.clone();
                            async move {
                                crate::ops::trash_batch::identities::revalidate(&entries).await
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                let Some(win) = weak.upgrade().filter(|w| !w.imp().closed.get()) else {
                    return;
                };
                match checked {
                    Ok(matches) => {
                        let (same, other): (Vec<_>, Vec<_>) =
                            entries.into_iter().zip(matches).partition(|(_, m)| {
                                *m == crate::ops::trash_batch::identities::Match::Same
                            });
                        if !other.is_empty() {
                            win.show_status_message(
                                &strings::msg_trash_delete_skipped(other.len()),
                                tracing::Level::WARN,
                            );
                        }
                        let paths: Vec<PathBuf> = same.into_iter().map(|((p, _), _)| p).collect();
                        if !paths.is_empty() {
                            win.dispatch(Command::Delete { paths });
                            win.imp().last_was_perm_delete.set(true);
                        }
                    }
                    Err(e) => win.show_status_message(
                        &strings::msg_trash_delete_unchecked(&e),
                        tracing::Level::WARN,
                    ),
                }
            });
        });
    }
}
