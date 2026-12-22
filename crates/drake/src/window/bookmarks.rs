use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use gtk4::glib;
use gtk4::subclass::prelude::*;

use super::sidebar::{BookmarkEdit, SidebarData};
use super::DrakeWindow;
use crate::core::path::Probe;
use crate::ops::bookmarks::{Edit, EditError, Stuck};
use crate::strings;

/// The bookmark requests of all windows, run one at a time. `W` is the
/// requester's handle; tests use a plain value.
struct Queue<W> {
    items: VecDeque<(BookmarkEdit, W)>,
    busy: bool,
    /// A main-loop task waits for the stuck helper's reap.
    waiting: bool,
}

impl<W> Default for Queue<W> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            busy: false,
            waiting: false,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Next<W> {
    Idle,
    Run(W),
    /// Start a task that waits for the reap and then asks again.
    AwaitReap,
}

/// Whether a new request is refused at once rather than queued. While a
/// timed-out helper has not exited, an edit is refused; a load waits for
/// the reap, since it changes nothing and the sidebar needs it.
fn refuses(edit: &BookmarkEdit, stuck: bool) -> bool {
    stuck && !matches!(edit, BookmarkEdit::Load)
}

impl<W> Queue<W> {
    /// The next step. While a timed-out helper has not exited no second one
    /// starts: queued edits get their one terminal answer now, through
    /// `refused`, instead of waiting for that exit; queued loads stay and run
    /// once the helper is reaped.
    fn next(&mut self, stuck: bool, refused: &mut Vec<W>) -> (Next<W>, Option<BookmarkEdit>) {
        if self.busy {
            return (Next::Idle, None);
        }
        if stuck {
            let (loads, edits): (VecDeque<_>, VecDeque<_>) = self
                .items
                .drain(..)
                .partition(|(edit, _)| matches!(edit, BookmarkEdit::Load));
            refused.extend(edits.into_iter().map(|(_, w)| w));
            self.items = loads;
            if self.items.is_empty() || self.waiting {
                return (Next::Idle, None);
            }
            self.waiting = true;
            return (Next::AwaitReap, None);
        }
        let Some((edit, w)) = self.items.pop_front() else {
            return (Next::Idle, None);
        };
        self.busy = true;
        (Next::Run(w), Some(edit))
    }
}

#[derive(Default)]
struct Runner {
    queue: Queue<glib::WeakRef<DrakeWindow>>,
    stuck: Arc<Stuck>,
}

thread_local! {
    static RUNNER: RefCell<Runner> = RefCell::new(Runner::default());
}

const PROBES_AT_ONCE: usize = 8;

pub(super) fn request(win: &DrakeWindow, edit: BookmarkEdit) {
    let refused = RUNNER.with(|r| {
        let mut r = r.borrow_mut();
        if refuses(&edit, r.stuck.is_set()) {
            return true;
        }
        r.queue
            .items
            .push_back((edit, glib::prelude::ObjectExt::downgrade(win)));
        false
    });
    if refused {
        win.show_status_message(strings::MSG_BOOKMARKS_UNAVAILABLE, tracing::Level::WARN);
        return;
    }
    run_next();
}

fn run_next() {
    let mut refused = Vec::new();
    let (next, edit, stuck) = RUNNER.with(|r| {
        let mut r = r.borrow_mut();
        let stuck = r.stuck.clone();
        let (next, edit) = r.queue.next(stuck.is_set(), &mut refused);
        (next, edit, stuck)
    });
    for win in refused {
        if let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) {
            win.show_status_message(strings::MSG_BOOKMARKS_UNAVAILABLE, tracing::Level::WARN);
        }
    }
    let (requester, edit) = match (next, edit) {
        (Next::Run(requester), Some(edit)) => (requester, edit),
        (Next::AwaitReap, _) => {
            // Waiting on a watch channel does no I/O; the reap itself runs
            // on the tokio runtime.
            glib::spawn_future_local(async move {
                stuck.cleared().await;
                RUNNER.with(|r| r.borrow_mut().queue.waiting = false);
                run_next();
            });
            return;
        }
        _ => return,
    };
    let was_load = matches!(edit, BookmarkEdit::Load);
    let fail_msg: fn(String) -> String = match edit {
        BookmarkEdit::Remove(_) => |e| strings::msg_bookmark_remove_failed(e),
        BookmarkEdit::Move { .. } => |e| strings::msg_bookmark_move_failed(e),
        _ => |e| strings::msg_bookmark_add_failed(e),
    };
    let (tx, rx) = async_channel::bounded(1);
    let id = crate::SCHEDULER.next_id();
    crate::SCHEDULER.submit(
        crate::core::effect::EffectMeta {
            id,
            class: crate::core::effect::EffectClass::Read,
            priority: crate::core::effect::Priority::Interactive,
            deadline: None, // the helper and every probe carry their own deadline
            label: strings::LBL_LOADING_SIDEBAR.into(),
            window: None,
        },
        async move {
            let _ = tx.send(run_edit(edit, &stuck).await).await;
            crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
        },
    );
    glib::spawn_future_local(async move {
        let result = rx.recv().await;
        deliver(&requester, result, fail_msg, was_load);
        RUNNER.with(|r| r.borrow_mut().queue.busy = false);
        run_next();
    });
}

type Outcome = Result<(Vec<(String, PathBuf)>, HashSet<PathBuf>, Vec<PathBuf>), EditError>;

async fn run_edit(edit: BookmarkEdit, stuck: &Arc<Stuck>) -> Outcome {
    let mut not_pinned = Vec::new();
    let edit = match edit {
        BookmarkEdit::Load => Edit::Load,
        BookmarkEdit::Add(p) => Edit::Add(p),
        BookmarkEdit::Remove(p) => Edit::Remove(p),
        BookmarkEdit::Move { path, before } => Edit::Move { path, before },
        BookmarkEdit::Pin { paths, before } => {
            let probes = probe_all(paths.clone()).await;
            let mut folders = Vec::new();
            for (path, probe) in paths.into_iter().zip(probes) {
                if matches!(probe, Probe::DirOk | Probe::DirNoPerm) {
                    folders.push(path);
                } else {
                    not_pinned.push(path);
                }
            }
            Edit::Pin {
                paths: folders,
                before,
            }
        }
    };
    let file = crate::config::bookmarks_path()
        .ok_or_else(|| EditError::Failed(strings::MSG_BOOKMARKS_NO_CONFIG_DIR.into()))?;
    let entries = crate::ops::bookmarks::edit(&file, &edit, stuck).await?;
    let mut checked: Vec<PathBuf> = entries.iter().map(|(_, p)| p.clone()).collect();
    checked.extend(super::sidebar::xdg_entries().into_iter().map(|(_, _, p)| p));
    let probes = probe_all(checked.clone()).await;
    let missing = checked
        .into_iter()
        .zip(probes)
        .filter(|(_, probe)| matches!(probe, Probe::NotFound))
        .map(|(p, _)| p)
        .collect();
    Ok((entries, missing, not_pinned))
}

async fn probe_all(paths: Vec<PathBuf>) -> Vec<Probe> {
    let n = paths.len();
    let slots = Arc::new(tokio::sync::Semaphore::new(PROBES_AT_ONCE));
    let mut set = tokio::task::JoinSet::new();
    for (i, path) in paths.into_iter().enumerate() {
        let slots = slots.clone();
        set.spawn(async move {
            let _slot = slots.acquire_owned().await;
            (i, crate::model::stat_helper::probe_via_helper(&path).await)
        });
    }
    let mut out = Vec::new();
    while let Some(joined) = set.join_next().await {
        if let Ok(pair) = joined {
            out.push(pair);
        }
    }
    place(n, out)
}

/// One probe per path, in path order. A path whose probe task failed counts
/// as unchecked (`Timeout`), so it is kept rather than hidden.
fn place(n: usize, out: Vec<(usize, Probe)>) -> Vec<Probe> {
    let mut probes = vec![Probe::Timeout; n];
    for (i, probe) in out {
        if let Some(slot) = probes.get_mut(i) {
            *slot = probe;
        }
    }
    probes
}

fn deliver(
    requester: &glib::WeakRef<DrakeWindow>,
    result: Result<Outcome, async_channel::RecvError>,
    fail_msg: fn(String) -> String,
    was_load: bool,
) {
    let Some(win) = requester.upgrade().filter(|w| !w.imp().closed.get()) else {
        return;
    };
    match result {
        Ok(Ok((entries, missing, not_pinned))) => {
            let data = SidebarData::new(entries, &missing, not_pinned);
            let skipped = data.not_pinned().len();
            if skipped > 0 {
                tracing::debug!(
                    window_id = win.window_id(),
                    not_pinned = skipped,
                    "sidebar: pin skipped non-folders"
                );
                win.show_status_message(&strings::msg_not_pinned(skipped), tracing::Level::WARN);
            }
            if let Some(sb) = win.imp().sidebar.borrow().as_ref() {
                sb.replace(data);
            }
            let w = glib::prelude::ObjectExt::downgrade(&win);
            glib::idle_add_local_once(move || {
                if let Some(win) = w.upgrade() {
                    win.update_shelf_ceiling();
                }
            });
            win.fit_sidebar_width();
            win.imp().sidebar_fitted.set(true);
        }
        Ok(Err(EditError::Failed(message))) => {
            win.show_status_message(&fail_msg(message), tracing::Level::WARN);
        }
        Ok(Err(EditError::TimedOut)) => {
            win.show_status_message(strings::MSG_BOOKMARKS_TIMED_OUT, tracing::Level::WARN);
            if !was_load {
                RUNNER.with(|r| {
                    r.borrow_mut()
                        .queue
                        .items
                        .push_front((BookmarkEdit::Load, requester.clone()));
                });
            }
        }
        Err(_) => {
            if !was_load {
                RUNNER.with(|r| {
                    r.borrow_mut()
                        .queue
                        .items
                        .push_front((BookmarkEdit::Load, requester.clone()));
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(name: &str) -> BookmarkEdit {
        BookmarkEdit::Add(PathBuf::from(name))
    }

    #[test]
    fn reload_after_timeout_waits_for_the_reap_and_then_runs() {
        let mut q = Queue::<u32>::default();
        // The timed-out edit queued its reload; another window's edit follows.
        q.items.push_back((BookmarkEdit::Load, 1));
        q.items.push_back((add("/a"), 2));
        let mut refused = Vec::new();
        let (next, edit) = q.next(true, &mut refused);
        assert_eq!(next, Next::AwaitReap);
        assert!(edit.is_none());
        assert_eq!(refused, [2], "the edit gets its terminal answer at once");
        // Asking again while still stuck starts no second waiter.
        let (next, _) = q.next(true, &mut refused);
        assert_eq!(next, Next::Idle);
        // The reap clears stuck; the waiter asks again.
        q.waiting = false;
        let (next, edit) = q.next(false, &mut refused);
        assert_eq!(next, Next::Run(1));
        assert!(matches!(edit, Some(BookmarkEdit::Load)));
    }

    #[test]
    fn a_load_requested_while_stuck_is_queued_and_an_edit_is_refused() {
        assert!(!refuses(&BookmarkEdit::Load, true));
        assert!(refuses(&add("/a"), true));
        assert!(!refuses(&add("/a"), false));
    }

    #[test]
    fn a_failed_last_probe_keeps_its_path() {
        let probes = place(3, vec![(1, Probe::NotFound), (0, Probe::DirOk)]);
        assert_eq!(probes.len(), 3, "a path lost its probe");
        assert!(matches!(
            probes.as_slice(),
            [Probe::DirOk, Probe::NotFound, Probe::Timeout]
        ));
    }

    #[test]
    fn edits_run_in_order_one_at_a_time() {
        let mut q = Queue::<u32>::default();
        q.items.push_back((add("/a"), 1));
        q.items.push_back((add("/b"), 2));
        let mut refused = Vec::new();
        assert_eq!(q.next(false, &mut refused).0, Next::Run(1));
        assert_eq!(q.next(false, &mut refused).0, Next::Idle);
        q.busy = false;
        assert_eq!(q.next(false, &mut refused).0, Next::Run(2));
        assert_eq!(refused, Vec::<u32>::new());
    }
}
