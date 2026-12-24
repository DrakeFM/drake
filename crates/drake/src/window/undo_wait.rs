//! A window's undo requests. A Ctrl+Z that finds an operation younger than
//! the job-row grace waits for it: one pending request with a unique id,
//! which a second request joins rather than queueing behind. The wait ends
//! when the job finishes, when the grace runs out, or when the window closes;
//! the first two plan the undo again from scratch.

use std::time::Instant;

use gtk4::glib::{self, prelude::ObjectExt};
use gtk4::subclass::prelude::ObjectSubclassIsExt;
use uuid::Uuid;

use super::DrakeWindow;
use crate::core::window_core::{self as wcore, UndoStep};
use crate::core::CommandResult;

pub(super) type Reply = tokio::sync::oneshot::Sender<CommandResult>;

/// The pending undo of a window.
pub(crate) struct UndoWait {
    id: u64,
    job: Uuid,
    replies: Vec<Reply>,
    timer: Option<glib::SourceId>,
}

#[derive(Clone, Copy, Debug)]
enum WaitEnd {
    Finished,
    Grace,
    Closed,
}

impl DrakeWindow {
    /// Undoes now, or once the young operation the undo would skip has
    /// finished or its grace ran out. `reply` (a socket request) hears the
    /// result then; the status bar shows it either way.
    pub(super) fn undo_request(&self, reply: Option<Reply>) {
        if self.imp().closed.get() {
            if let Some(reply) = reply {
                let _ = reply.send(CommandResult::error("window closed"));
            }
            return;
        }
        if let Some(wait) = self.imp().undo_wait.borrow_mut().as_mut() {
            tracing::debug!(target: "drake::undo", request = wait.id, job = %wait.job,
                "undo: request joins the pending wait");
            wait.replies.extend(reply);
            return;
        }
        self.plan_undo(reply.into_iter().collect());
    }

    fn plan_undo(&self, replies: Vec<Reply>) {
        match wcore::request_undo(&self.core(), Instant::now()) {
            UndoStep::Done(result) => {
                self.show_history_result(&result);
                for reply in replies {
                    let _ = reply.send(result.clone());
                }
            }
            UndoStep::Wait { job, until, .. } => {
                let id = self.imp().undo_wait_ids.get().wrapping_add(1);
                self.imp().undo_wait_ids.set(id);
                let delay = until.saturating_duration_since(Instant::now());
                let win = self.downgrade();
                let timer = glib::timeout_add_local_once(delay, move || {
                    if let Some(win) = win.upgrade() {
                        win.end_undo_wait(id, WaitEnd::Grace);
                    }
                });
                tracing::debug!(target: "drake::undo", request = id, %job,
                    at_most_ms = delay.as_millis(), "undo: waiting");
                *self.imp().undo_wait.borrow_mut() = Some(UndoWait {
                    id,
                    job,
                    replies,
                    timer: Some(timer),
                });
            }
        }
    }

    /// Job `job` finished and folded: an undo waiting for it plans again.
    pub(super) fn undo_wait_job_finished(&self, job: Uuid) {
        let id = match self.imp().undo_wait.borrow().as_ref() {
            Some(wait) if wait.job == job => wait.id,
            _ => return,
        };
        self.end_undo_wait(id, WaitEnd::Finished);
    }

    /// The window closed: a pending undo is dropped.
    pub(super) fn drop_undo_wait(&self) {
        let id = self.imp().undo_wait.borrow().as_ref().map(|w| w.id);
        if let Some(id) = id {
            self.end_undo_wait(id, WaitEnd::Closed);
        }
    }

    fn end_undo_wait(&self, id: u64, end: WaitEnd) {
        let taken = {
            let mut slot = self.imp().undo_wait.borrow_mut();
            if slot.as_ref().is_some_and(|w| w.id == id) {
                slot.take()
            } else {
                None
            }
        };
        let Some(mut wait) = taken else {
            tracing::debug!(target: "drake::undo", request = id, ?end, "undo: stale wait end ignored");
            return;
        };
        if !matches!(end, WaitEnd::Grace) {
            if let Some(timer) = wait.timer.take() {
                timer.remove();
            }
        }
        let ended = match end {
            WaitEnd::Finished => "finished",
            WaitEnd::Grace => "grace",
            WaitEnd::Closed => "closed",
        };
        tracing::info!(target: "drake::undo", decision = "wait-ended", ended, request = id,
            job = %wait.job, "undo decision");
        if matches!(end, WaitEnd::Closed) {
            for reply in wait.replies {
                let _ = reply.send(CommandResult::error("window closed"));
            }
            return;
        }
        self.plan_undo(wait.replies);
    }

    /// Shows what an undo or redo request did: a refusal in the danger tone,
    /// information in the info tone; an empty history stays quiet.
    pub(super) fn show_history_result(&self, result: &CommandResult) {
        match result {
            CommandResult::Error { message } => {
                self.show_status_message(message, tracing::Level::ERROR);
            }
            CommandResult::Text { text }
                if text != crate::strings::MSG_NOTHING_LEFT_TO_UNDO
                    && text != crate::strings::MSG_NOTHING_LEFT_TO_REDO =>
            {
                self.show_status_message(text, tracing::Level::INFO);
            }
            _ => {}
        }
    }
}
