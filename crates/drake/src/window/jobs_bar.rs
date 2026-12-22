use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use uuid::Uuid;

use super::DrakeWindow;
use crate::core::{Command, JobKind, JobResult};
use crate::strings;

fn job_grace() -> std::time::Duration {
    std::time::Duration::from_millis(crate::config::get().jobs_bar.job_grace_ms)
}
fn effect_grace() -> std::time::Duration {
    std::time::Duration::from_millis(crate::config::get().jobs_bar.effect_grace_ms)
}
#[allow(clippy::cast_possible_truncation)] // a tuned pulse interval of a few hundred milliseconds
const PULSE_MS: u32 = crate::tuning::motion::JOBS_PULSE.as_millis() as u32;

pub struct JobRow {
    pub container: gtk4::Box,
    pub bar: gtk4::ProgressBar,
    pub counter: gtk4::Label,
    pub started: std::time::Instant,
    pub reversal: bool,
    pub operands: bool,
    pub(super) view: std::cell::Cell<Option<RowView>>,
    pub rate_last_bytes: std::cell::Cell<u64>,
    pub rate_last_at: std::cell::Cell<std::time::Instant>,
    pub rate_n: std::cell::Cell<f64>,
    pub rate_sum: std::cell::Cell<f64>,
    pub rate_sq: std::cell::Cell<f64>,
}

impl DrakeWindow {
    pub(super) fn on_job_started(&self, id: Uuid, _kind: JobKind) {
        let immediate = !self.imp().job_rows.borrow().is_empty();
        if immediate {
            self.create_job_row(id);
            return;
        }
        let win = self.downgrade();
        let source = glib::timeout_add_local_once(job_grace(), move || {
            let Some(win) = win.upgrade() else { return };
            win.imp().job_grace.borrow_mut().remove(&id);
            if win.core().borrow().jobs.get(id).is_some() {
                win.create_job_row(id);
            }
        });
        self.imp().job_grace.borrow_mut().insert(id, source);
    }

    fn create_job_row(&self, id: Uuid) {
        if self.imp().job_rows.borrow().contains_key(&id) {
            return;
        }
        let Some(bottom) = self.imp().jobs_overlay.borrow().clone() else {
            return;
        };

        let (verb, verb_class, label_text, tooltip, reversal, operands) = {
            let core = self.core();
            let c = core.borrow();
            let Some(h) = c.jobs.get(id) else { return };
            let base_verb = match h.kind {
                JobKind::Copy => "copy",
                JobKind::Move => "move",
                JobKind::Trash => "trash",
                JobKind::Delete => "delete",
                JobKind::Mutate => "mutate",
            };
            let verb = match h.reversal {
                Some(crate::ops::jobs::Direction::Undo) => "undo".to_string(),
                Some(crate::ops::jobs::Direction::Redo) => "redo".to_string(),
                None => base_verb.to_string(),
            };
            let verb_class = match h.kind {
                JobKind::Copy | JobKind::Mutate => "job-verb-copy",
                JobKind::Move => "job-verb-move",
                JobKind::Trash | JobKind::Delete => "job-verb-delete",
            };
            let name = h.primary_name();
            let extra = if h.sources.len() > 1 {
                format!(" (+{} more)", h.sources.len() - 1)
            } else {
                String::new()
            };
            let (label_text, tooltip) = match (&h.destination, h.reversal) {
                (_, Some(_)) => (
                    format!("{base_verb} {name}{extra}"),
                    format!("{verb} {base_verb} {name}{extra}"),
                ),
                (Some(dest), None) => (
                    format!("{name}{extra} → {}", dest.display()),
                    format!("{base_verb} {name}{extra} → {}", dest.display()),
                ),
                (None, None) => (
                    format!("{name}{extra}"),
                    format!("{base_verb} {name}{extra}"),
                ),
            };
            (
                verb,
                verb_class,
                label_text,
                tooltip,
                h.reversal.is_some(),
                h.kind == JobKind::Trash,
            )
        };

        let row = new_bar_row();

        row.append(&make_chip(&verb, verb_class));

        let name_label = gtk4::Label::new(Some(&label_text));
        name_label.set_xalign(0.0);
        // Ellipsize without a character-width minimum so the name can shrink
        // before pushing cancel outside the narrower file-area overlay. A
        // one-character natural width makes the name, not the counter, give
        // way first: it shows more only through hexpand's spare width.
        name_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        name_label.set_max_width_chars(1);
        name_label.set_single_line_mode(true);
        name_label.set_hexpand(true);
        name_label.set_tooltip_text(Some(&tooltip));
        row.append(&name_label);

        let bar = make_progress_bar();
        row.append(&bar);

        let counter = gtk4::Label::new(Some(""));
        counter.add_css_class("job-counter");
        counter.set_xalign(1.0);
        counter.set_max_width_chars(38);
        counter.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        counter.set_single_line_mode(true);
        row.append(&counter);

        let win = self.downgrade();
        row.append(&make_cancel_button("Cancel", move || {
            let Some(win) = win.upgrade() else { return };
            tracing::debug!(job_id = %id, reversal, "jobs-bar: cancel requested");
            win.dispatch(Command::CancelJob {
                window_id: win.window_id(),
                id,
            });
        }));

        bottom.prepend(&row);

        self.imp().job_rows.borrow_mut().insert(
            id,
            JobRow {
                container: row,
                bar,
                counter,
                started: std::time::Instant::now(),
                reversal,
                operands,
                view: std::cell::Cell::new(None),
                rate_last_bytes: std::cell::Cell::new(0),
                rate_last_at: std::cell::Cell::new(std::time::Instant::now()),
                rate_n: std::cell::Cell::new(0.0),
                rate_sum: std::cell::Cell::new(0.0),
                rate_sq: std::cell::Cell::new(0.0),
            },
        );
        self.ensure_pulse_timer();
    }

    fn ensure_pulse_timer(&self) {
        if self.imp().jobs_pulse.borrow().is_some() {
            return;
        }
        let win = self.downgrade();
        let source = glib::timeout_add_local(
            std::time::Duration::from_millis(u64::from(PULSE_MS)),
            move || {
                let Some(win) = win.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if win.imp().job_rows.borrow().is_empty()
                    && win.imp().effect_rows.borrow().is_empty()
                {
                    *win.imp().jobs_pulse.borrow_mut() = None;
                    return glib::ControlFlow::Break;
                }
                // Snapshot each job's live progress from the handles first, so we
                // don't hold the core borrow while touching widgets.
                let stats: Vec<(Uuid, Option<String>, ProgressSnap)> = {
                    let core = win.core();
                    let c = core.borrow();
                    win.imp()
                        .job_rows
                        .borrow()
                        .keys()
                        .filter_map(|id| {
                            c.jobs.get(*id).map(|h| {
                                let p = &h.progress;
                                (
                                    *id,
                                    p.stop_diagnostic(),
                                    ProgressSnap {
                                        bytes: p.bytes(),
                                        items: p.items(),
                                        total_items: p.total_items(),
                                        total_bytes: p.total_bytes(),
                                        scan_done: p.scan_done(),
                                        preparing: p.preparing(),
                                        compensation: p.compensation(),
                                        cancelling: p.is_cancelled(),
                                    },
                                )
                            })
                        })
                        .collect()
                };
                let rows = win.imp().job_rows.borrow();
                for (id, diagnostic, s) in stats {
                    if let Some(row) = rows.get(&id) {
                        row.counter.set_tooltip_text(diagnostic.as_deref());
                        update_row(id, row, &s);
                    }
                }
                drop(rows);
                for row in win.imp().effect_rows.borrow().values() {
                    row.bar.pulse();
                }
                glib::ControlFlow::Continue
            },
        );
        *self.imp().jobs_pulse.borrow_mut() = Some(source);
    }

    pub(super) fn on_job_finished(&self, id: Uuid, result: &JobResult) {
        if let Some(source) = self.imp().job_grace.borrow_mut().remove(&id) {
            source.remove();
        }
        if let Some(row) = self.imp().job_rows.borrow_mut().remove(&id) {
            if let Some(bottom) = self.imp().jobs_overlay.borrow().as_ref() {
                bottom.remove(&row.container);
            }
        }
        if self.imp().closed.get() {
            self.imp().cut_paste_jobs.borrow_mut().remove(&id);
            self.imp().new_item_jobs.borrow_mut().remove(&id);
            self.on_trash_finished(id);
            return;
        }
        let was_cut_paste = self.imp().cut_paste_jobs.borrow_mut().remove(&id);
        if was_cut_paste && matches!(result, JobResult::Ok) {
            self.dispatch(Command::ClearClipboard {
                window_id: self.window_id(),
            });
        }
        let created = self.imp().new_item_jobs.borrow_mut().remove(&id);
        let created = created.filter(|_| matches!(result, JobResult::Ok));
        let acting = created.as_ref().and_then(|(_, _, tab)| self.enter(tab));
        if let (Some((path, follow_up, _)), Some(_acting)) = (created, acting) {
            let parent = path.parent().map(std::path::Path::to_path_buf);
            let elsewhere = parent
                .as_ref()
                .filter(|p| **p != self.imp().tab().dir_model.current_path())
                .cloned();
            match follow_up {
                crate::window::NewItemFollowUp::Rename(mode) => {
                    *self.imp().tab().pending_rename.borrow_mut() =
                        Some((path.clone(), mode, self.focus_region_weak()));
                    if let Some(dir) = elsewhere {
                        tracing::debug!(path = %path.display(), "new item: created outside the open folder → navigate + rename");
                        self.navigate(dir);
                    }
                }
                crate::window::NewItemFollowUp::Reveal => {
                    tracing::debug!(path = %path.display(), "link: created outside the open folder → reveal");
                    self.reveal_in_folder(path);
                }
            }
        }
        self.on_trash_finished(id);
        self.stop_pulse_if_idle();
    }
}

fn new_bar_row() -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    row.add_css_class("job-row");
    row.set_margin_start(8);
    row.set_margin_end(8);
    row.set_margin_top(2);
    row.set_margin_bottom(2);
    row
}

fn make_chip(text: &str, variant_class: &str) -> gtk4::Label {
    let chip = gtk4::Label::new(Some(text));
    chip.add_css_class("job-verb");
    chip.add_css_class(variant_class);
    chip
}

fn make_progress_bar() -> gtk4::ProgressBar {
    let bar = gtk4::ProgressBar::new();
    bar.add_css_class("job-progress");
    bar.set_valign(gtk4::Align::Center);
    bar.set_width_request(120);
    bar.set_pulse_step(0.1);
    bar
}

fn make_cancel_button(tooltip: &str, on_click: impl Fn() + 'static) -> gtk4::Button {
    let cancel = gtk4::Button::from_icon_name("window-close-symbolic");
    cancel.add_css_class("job-cancel");
    cancel.add_css_class("flat");
    cancel.set_focusable(false);
    cancel.set_tooltip_text(Some(tooltip));
    cancel.connect_clicked(move |button| {
        button.set_sensitive(false);
        on_click();
    });
    cancel
}

use crate::core::effect::{EffectId, EffectKind};

impl DrakeWindow {
    pub(super) fn on_effect_started(&self, id: EffectId, kind: EffectKind) {
        let first_of_kind = {
            let mut inflight = self.imp().effect_inflight.borrow_mut();
            let set = inflight.entry(kind).or_default();
            let was_empty = set.is_empty();
            set.insert(id);
            was_empty
        };

        if kind == EffectKind::Walking {
            if self.imp().effect_rows.borrow().contains_key(&kind) {
                self.refresh_effect_row(kind);
            } else {
                self.create_effect_row(kind);
            }
            return;
        }
        if crate::config::effect_kind_hidden(kind) {
            return;
        }

        if self.imp().effect_rows.borrow().contains_key(&kind) {
            self.refresh_effect_row(kind);
            return;
        }
        if !first_of_kind {
            return;
        }
        let win = self.downgrade();
        let source = glib::timeout_add_local_once(effect_grace(), move || {
            let Some(win) = win.upgrade() else { return };
            win.imp().effect_grace.borrow_mut().remove(&kind);
            let still_busy = win
                .imp()
                .effect_inflight
                .borrow()
                .get(&kind)
                .is_some_and(|s| !s.is_empty());
            if still_busy {
                win.create_effect_row(kind);
            }
        });
        self.imp().effect_grace.borrow_mut().insert(kind, source);
    }

    fn create_effect_row(&self, kind: EffectKind) {
        if self.imp().effect_rows.borrow().contains_key(&kind) {
            return;
        }
        let Some(bottom) = self.imp().jobs_overlay.borrow().clone() else {
            return;
        };

        let row = new_bar_row();

        row.append(&make_chip(effect_kind_chip(kind), "job-verb-effect"));

        let count_label = gtk4::Label::new(None);
        count_label.add_css_class("job-counter");
        count_label.set_xalign(0.0);
        count_label.set_single_line_mode(true);
        count_label.set_hexpand(true);
        row.append(&count_label);

        let bar = make_progress_bar();
        row.append(&bar);

        let win = self.downgrade();
        row.append(&make_cancel_button("Abandon", move || {
            let Some(win) = win.upgrade() else { return };
            let ids: Vec<EffectId> = win
                .imp()
                .effect_inflight
                .borrow()
                .get(&kind)
                .map_or_default(|s| s.iter().copied().collect());
            for id in ids {
                crate::SCHEDULER.cancel(id);
            }
        }));

        bottom.prepend(&row);

        self.imp().effect_rows.borrow_mut().insert(
            kind,
            JobRow {
                container: row,
                bar,
                counter: count_label,
                started: std::time::Instant::now(),
                reversal: false,
                operands: false,
                view: std::cell::Cell::new(None),
                rate_last_bytes: std::cell::Cell::new(0),
                rate_last_at: std::cell::Cell::new(std::time::Instant::now()),
                rate_n: std::cell::Cell::new(0.0),
                rate_sum: std::cell::Cell::new(0.0),
                rate_sq: std::cell::Cell::new(0.0),
            },
        );
        self.refresh_effect_row(kind);
        self.ensure_pulse_timer();
    }

    fn refresh_effect_row(&self, kind: EffectKind) {
        let n = self
            .imp()
            .effect_inflight
            .borrow()
            .get(&kind)
            .map_or(0, std::collections::HashSet::len);
        if let Some(row) = self.imp().effect_rows.borrow().get(&kind) {
            row.counter.set_text(&effect_kind_label(kind, n));
        }
    }

    pub(super) fn on_effect_finished(&self, id: EffectId, kind: EffectKind) {
        let now_empty = {
            let mut inflight = self.imp().effect_inflight.borrow_mut();
            if let Some(set) = inflight.get_mut(&kind) {
                set.remove(&id);
                let empty = set.is_empty();
                if empty {
                    inflight.remove(&kind);
                }
                empty
            } else {
                true
            }
        };

        if now_empty {
            if let Some(source) = self.imp().effect_grace.borrow_mut().remove(&kind) {
                source.remove();
            }
            if let Some(row) = self.imp().effect_rows.borrow_mut().remove(&kind) {
                if let Some(bottom) = self.imp().jobs_overlay.borrow().as_ref() {
                    bottom.remove(&row.container);
                }
            }
            self.stop_pulse_if_idle();
        } else {
            self.refresh_effect_row(kind);
        }
    }

    pub(super) fn effect_kind_of(&self, id: EffectId) -> Option<EffectKind> {
        self.imp()
            .effect_inflight
            .borrow()
            .iter()
            .find_map(|(k, set)| set.contains(&id).then_some(*k))
    }

    pub(super) fn clear_effect_rows(&self) {
        let imp = self.imp();
        for (_, source) in imp.effect_grace.borrow_mut().drain() {
            source.remove();
        }
        for (_, source) in imp.job_grace.borrow_mut().drain() {
            source.remove();
        }
        imp.effect_inflight.borrow_mut().clear();
        let bottom = imp.jobs_overlay.borrow().clone();
        for (_, row) in imp.effect_rows.borrow_mut().drain() {
            if let Some(bottom) = &bottom {
                bottom.remove(&row.container);
            }
        }
        for (_, row) in imp.job_rows.borrow_mut().drain() {
            if let Some(bottom) = &bottom {
                bottom.remove(&row.container);
            }
        }
        if let Some(source) = imp.jobs_pulse.borrow_mut().take() {
            source.remove();
        }
    }

    fn stop_pulse_if_idle(&self) {
        if self.imp().job_rows.borrow().is_empty() && self.imp().effect_rows.borrow().is_empty() {
            if let Some(source) = self.imp().jobs_pulse.borrow_mut().take() {
                source.remove();
            }
        }
    }
}

fn effect_kind_chip(kind: EffectKind) -> &'static str {
    match kind {
        EffectKind::Navigating => "opening",
        EffectKind::Listing => "listing",
        EffectKind::Details => "gathering",
        EffectKind::Thumbnails => "thumbs",
        EffectKind::Preview => "previewing",
        EffectKind::Walking => "scanning",
    }
}

fn effect_kind_label(kind: EffectKind, n: usize) -> String {
    let (one, many) = match kind {
        EffectKind::Navigating | EffectKind::Preview | EffectKind::Walking => {
            return "…".to_string()
        }
        EffectKind::Listing => ("batch", "batches"),
        EffectKind::Details | EffectKind::Thumbnails => ("file", "files"),
    };
    format!("{n} {}…", if n == 1 { one } else { many })
}

static RECOVERY_PROMPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl DrakeWindow {
    pub fn prompt_job_recovery_once(&self) {
        use std::sync::atomic::Ordering;
        if RECOVERY_PROMPTED.swap(true, Ordering::Relaxed) {
            return;
        }
        let (tx, rx) = async_channel::bounded::<Vec<crate::ops::recovery::IncompleteJob>>(1);
        self.submit_effect(
            crate::core::effect::Priority::Interactive,
            crate::core::effect::EffectKind::Navigating,
            None,
            strings::MSG_RECOVERY_SCANNING.to_string(),
            {
                let tx = tx.clone();
                async move {
                    let scan = tokio::task::spawn_blocking(crate::ops::recovery::scan_incomplete)
                        .await
                        .unwrap_or_default();
                    if !scan.held.is_empty() {
                        tracing::info!(
                            held = scan.held.len(),
                            "recovery: journals held by another process; skipped"
                        );
                    }
                    let _ = tx.send(scan.jobs).await;
                    crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
                }
            },
        );
        tracing::debug!("recovery: scan submitted (off-loop)");
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(jobs) = rx.recv().await else { return };
            let Some(win) = win.upgrade() else { return };
            let n = jobs.len();
            tracing::debug!(n, "recovery: scan folded");
            if jobs.is_empty() {
                return;
            }
            use crate::window::popup::{actions::Role, stack::Stack, Body, Surface};
            let lines: Vec<String> = jobs
                .iter()
                .map(drake_fsio::ops::recovery::IncompleteJob::describe)
                .collect();
            let all_completed = jobs.iter().all(|j| j.completed);
            let jobs = std::rc::Rc::new(std::cell::RefCell::new(Some(jobs)));
            let (keep_jobs, keep_win) = (jobs.clone(), win.downgrade());
            let (revert_jobs, revert_win) = (jobs, win.downgrade());
            let title = if all_completed {
                strings::msg_recovery_completed(n)
            } else {
                strings::msg_recovery_found(n)
            };
            let (detail, keep_role, revert_role) = if all_completed {
                (
                    strings::MSG_RECOVERY_COMPLETED_DETAIL,
                    Role::Primary,
                    Role::Neutral,
                )
            } else {
                (strings::MSG_RECOVERY_DETAIL, Role::Cancel, Role::Primary)
            };
            Surface::centred(title)
                .body(Body::Stack(Stack::new().paths(lines, None).prose(detail)))
                .action(keep_role, strings::LBL_RECOVERY_KEEP, move || {
                    if let Some(jobs) = keep_jobs.borrow_mut().take() {
                        finish_recovery(&keep_win, jobs, false);
                    }
                })
                .action(revert_role, strings::LBL_RECOVERY_REVERT, move || {
                    if let Some(jobs) = revert_jobs.borrow_mut().take() {
                        finish_recovery(&revert_win, jobs, true);
                    }
                })
                .present(&win);
        });
    }
}

fn finish_recovery(
    win: &glib::WeakRef<DrakeWindow>,
    jobs: Vec<crate::ops::recovery::IncompleteJob>,
    revert: bool,
) {
    tracing::debug!(
        revert,
        n = jobs.len(),
        "recovery: rollback submitted (off-loop)"
    );
    let (done_tx, done_rx) = async_channel::bounded::<Vec<String>>(1);
    crate::TOKIO.spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            let mut errors = Vec::new();
            for j in &jobs {
                if revert {
                    if let Err(e) = j.revert() {
                        errors.push(e);
                    }
                } else if let Err(e) = j.discard() {
                    errors.push(e);
                }
            }
            errors
        })
        .await
        .unwrap_or_else(|e| vec![format!("recovery worker failed: {e}")]);
        let _ = done_tx.send(result).await;
    });
    let win = win.clone();
    glib::spawn_future_local(async move {
        let Ok(errors) = done_rx.recv().await else {
            return;
        };
        let what = if revert { "revert" } else { "keep" };
        if errors.is_empty() {
            tracing::debug!(what, "recovery: done");
        } else {
            tracing::warn!(what, errors = %errors.join("; "), "recovery: failed, journal retained");
        }
        let Some(win) = win.upgrade() else { return };
        if revert {
            win.refresh();
        }
        if !errors.is_empty() {
            win.show_logged_status_message(&errors.join("; "), tracing::Level::WARN);
        }
    });
}

struct ProgressSnap {
    bytes: u64,
    items: usize,
    total_items: usize,
    total_bytes: u64,
    scan_done: bool,
    preparing: bool,
    cancelling: bool,
    compensation: Option<(u64, Option<u64>)>,
}

/// Byte and item counts become fractions and rates; f64's 52-bit mantissa is
/// exact far beyond any real file size or count.
#[allow(clippy::cast_precision_loss)]
fn to_f64(n: u64) -> f64 {
    n as f64
}

fn ratio(done: u64, total: u64) -> f64 {
    to_f64(done) / to_f64(total)
}

/// Whole percent and whole seconds for display; callers pass clamped, non-negative values
/// and an out-of-range float saturates.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(v: f64) -> u64 {
    v.round() as u64
}

/// The counter's texts for one state, longest first. Each later text drops
/// words, never a number, so the shortest still shows the complete count.
type Texts = Vec<String>;

fn cancelling_display(compensation: Option<(u64, Option<u64>)>) -> (Texts, Option<f64>) {
    match compensation {
        Some((done, Some(total))) if total > 0 => (
            vec![
                strings::msg_cancelling_restored(done, total),
                strings::msg_restored(done, total),
                strings::msg_count_compact(done, total),
            ],
            Some(ratio(done, total).clamp(0.0, 1.0)),
        ),
        _ => (vec![strings::LBL_CANCELLING.to_string()], None),
    }
}

fn operands_display(done: usize, total: usize) -> (Texts, f64) {
    let fraction = if total == 0 {
        0.0
    } else {
        ratio(done as u64, total as u64).clamp(0.0, 1.0)
    };
    let done = done.min(total);
    (
        vec![
            strings::msg_trash_progress(done, total),
            strings::msg_count_compact(done as u64, total as u64),
        ],
        fraction,
    )
}

fn determinate_display(pct: u64, done: &str, total: &str, eta: &str) -> Texts {
    vec![
        format!("{pct}%  ·  {done} of {total}{eta}"),
        format!("{pct}%  ·  {done} of {total}"),
        format!("{pct}%"),
    ]
}

/// The first text that fits, else the last: the shortest is shown even
/// where it does not fit, and the label's own ellipsis is the last resort.
fn fitting(texts: &[String], fits: impl Fn(&str) -> bool) -> &str {
    texts
        .iter()
        .find(|t| fits(t))
        .or(texts.last())
        .map_or("", String::as_str)
}

/// The width the counter has when every other control of its row has its
/// natural width; `None` before the row is allocated.
fn counter_budget(row: &JobRow) -> Option<i32> {
    let width = row.container.width();
    if width <= 0 {
        return None;
    }
    let mut used = 0;
    let mut shown = 0;
    let mut child = row.container.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if !widget.is_visible() {
            continue;
        }
        shown += 1;
        if widget != *row.counter.upcast_ref::<gtk4::Widget>() {
            used += widget.measure(gtk4::Orientation::Horizontal, -1).1;
        }
    }
    let gaps = row.container.spacing() * (shown - 1).max(0);
    Some(width - used - gaps)
}

fn set_counter(row: &JobRow, texts: &[String]) {
    let text = match counter_budget(row) {
        Some(budget) => fitting(texts, |t| {
            row.counter.create_pango_layout(Some(t)).pixel_size().0 <= budget
        }),
        None => texts.first().map_or("", String::as_str),
    };
    if row.counter.text() != text {
        row.counter.set_text(text);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowView {
    Cancelling,
    Working,
    Determinate,
    Counting,
    Operands,
}

/// Guard the total with `>= bytes` so a still-rising forward scan denominator
/// never shows > 100%.
fn row_view(reversal: bool, operands: bool, s: &ProgressSnap) -> RowView {
    if s.cancelling {
        return RowView::Cancelling;
    }
    if operands && s.total_items > 0 {
        return RowView::Operands;
    }
    if reversal && (!s.scan_done || s.preparing) {
        return RowView::Working;
    }
    if s.total_bytes > 0 && (s.scan_done || s.total_bytes >= s.bytes) {
        return RowView::Determinate;
    }
    if reversal {
        RowView::Working
    } else {
        RowView::Counting
    }
}

fn update_row(id: Uuid, row: &JobRow, s: &ProgressSnap) {
    let view = row_view(row.reversal, row.operands, s);
    if row.view.replace(Some(view)) != Some(view) {
        tracing::debug!(job_id = %id, ?view, bytes = s.bytes, total = s.total_bytes,
            scan_done = s.scan_done, preparing = s.preparing, "jobs-bar row view");
    }
    match view {
        RowView::Cancelling => {
            let (texts, fraction) = cancelling_display(s.compensation);
            match fraction {
                Some(f) => row.bar.set_fraction(f),
                None => row.bar.pulse(),
            }
            set_counter(row, &texts);
        }
        RowView::Working => {
            row.bar.pulse();
            row.counter.set_text("working…");
            row.rate_last_bytes.set(s.bytes);
            row.rate_last_at.set(std::time::Instant::now());
        }
        RowView::Determinate => {
            let frac = ratio(s.bytes, s.total_bytes).clamp(0.0, 1.0);
            row.bar.set_fraction(frac);
            let pct = whole(frac * 100.0);
            sample_rate(row, s.bytes);
            let eta = eta_text(row, s.bytes, s.total_bytes);
            set_counter(
                row,
                &determinate_display(
                    pct,
                    &human_bytes(s.bytes),
                    &human_bytes(s.total_bytes),
                    &eta,
                ),
            );
        }
        RowView::Counting => {
            row.bar.pulse();
            row.counter
                .set_text(&format!("{} · {} items", human_bytes(s.bytes), s.items));
        }
        RowView::Operands => {
            let (texts, fraction) = operands_display(s.items, s.total_items);
            row.bar.set_fraction(fraction);
            set_counter(row, &texts);
        }
    }
}

/// Fold this tick's instantaneous throughput (Δbytes / Δt since the last tick)
/// into the row's running rate moments. This is the *recent* rate, so a copy
/// that speeds up or slows down late is tracked — unlike a cumulative
/// bytes/elapsed average, which lies at the end (the classic "20 s → 4 days →
/// 20 min" ETA). Keeping count/sum/sum-of-squares gives mean AND variance in
/// O(1) memory, which `eta_text` turns into a confidence band. A non-positive or
/// too-small dt is skipped (no sample) so a fast pulse can't divide by ~0.
fn sample_rate(row: &JobRow, bytes: u64) {
    let now = std::time::Instant::now();
    let dt = now.duration_since(row.rate_last_at.get()).as_secs_f64();
    let last_bytes = row.rate_last_bytes.get();
    let seeded = row.rate_n.get() > 0.0 || last_bytes > 0;
    if seeded && dt >= 0.05 && bytes >= last_bytes {
        let rate = to_f64(bytes - last_bytes) / dt;
        row.rate_n.set(row.rate_n.get() + 1.0);
        row.rate_sum.set(row.rate_sum.get() + rate);
        row.rate_sq.set(row.rate_sq.get() + rate * rate);
    }
    row.rate_last_bytes.set(bytes);
    row.rate_last_at.set(now);
}

/// `  ·  ~35–50 s left` from the row's rolling rate mean and variance. The band
/// comes from the standard deviation of the sampled per-tick rates (the
/// "simplified Monte Carlo": total time ≈ normal, so mean ± one σ of the rate
/// gives an honest spread instead of a single number that pretends to certainty).
/// A faster rate means less time, so the *longer* time bound pairs with the
/// *slower* rate. Empty until a couple of samples exist or when effectively done.
fn eta_text(row: &JobRow, bytes: u64, total: u64) -> String {
    if bytes == 0 || bytes >= total {
        return String::new();
    }
    let remaining = to_f64(total - bytes);
    let Some((t_lo, t_hi)) = eta_band(
        row.rate_n.get(),
        row.rate_sum.get(),
        row.rate_sq.get(),
        remaining,
    ) else {
        return String::new();
    };
    if t_hi - t_lo < 5.0 || t_hi < 10.0 {
        format!("  ·  {} left", human_duration(f64::midpoint(t_lo, t_hi)))
    } else if t_lo < 60.0 && t_hi < 60.0 {
        // Both bounds are seconds: drop the redundant unit on the low bound
        // ("7 to 12 s left"). Only safe within one unit — across a boundary
        // (e.g. 50 s to 3 m) each side keeps its own unit below.
        format!("  ·  {} to {} left", whole(t_lo), human_duration(t_hi))
    } else {
        format!(
            "  ·  {} to {} left",
            human_duration(t_lo),
            human_duration(t_hi)
        )
    }
}

/// The (fast-bound, slow-bound) seconds-remaining band from the rolling rate
/// moments (count `n`, Σrate, Σrate²) and `remaining` bytes. `None` until two
/// samples exist or if the mean rate is non-positive. A faster rate means less
/// time, so `t_lo` uses `mean + sd` and `t_hi` the slower `mean - sd`; the slow
/// bound is floored at a quarter of the mean so a near-stall tick can't blow the
/// ETA up to days. Pure — unit-tested below.
fn eta_band(n: f64, sum: f64, sq: f64, remaining: f64) -> Option<(f64, f64)> {
    if n < 2.0 {
        return None;
    }
    let mean = sum / n;
    if mean <= 0.0 {
        return None;
    }
    let sd = (sq / n - mean * mean).max(0.0).sqrt();
    let lo_rate = (mean - sd).max(mean * 0.25);
    let hi_rate = mean + sd;
    Some((remaining / hi_rate, remaining / lo_rate))
}

fn human_duration(secs: f64) -> String {
    let s = whole(secs);
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} m {:02} s", s / 60, s % 60)
    } else {
        format!("{} h {:02} m", s / 3600, (s % 3600) / 60)
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = to_f64(bytes);
    let mut i = 0;
    while v >= 1024.0 && i + 1 < UNITS.len() {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

#[cfg(test)]
mod effect_label_tests {
    use super::effect_kind_label;
    use crate::core::effect::EffectKind;

    #[test]
    fn counted_kinds_use_their_own_singular_and_plural() {
        assert_eq!(effect_kind_label(EffectKind::Listing, 1), "1 batch…");
        assert_eq!(effect_kind_label(EffectKind::Listing, 2), "2 batches…");
        assert_eq!(effect_kind_label(EffectKind::Details, 1), "1 file…");
        assert_eq!(effect_kind_label(EffectKind::Details, 2), "2 files…");
        assert_eq!(effect_kind_label(EffectKind::Thumbnails, 1), "1 file…");
        assert_eq!(effect_kind_label(EffectKind::Thumbnails, 2), "2 files…");
    }

    #[test]
    fn single_shot_kinds_show_no_count() {
        for kind in [
            EffectKind::Navigating,
            EffectKind::Preview,
            EffectKind::Walking,
        ] {
            assert_eq!(effect_kind_label(kind, 1), "…");
            assert_eq!(effect_kind_label(kind, 2), "…");
        }
    }
}

#[cfg(test)]
mod view_tests {
    use super::{row_view, ProgressSnap, RowView};

    fn snap(bytes: u64, total_bytes: u64, scan_done: bool, preparing: bool) -> ProgressSnap {
        ProgressSnap {
            bytes,
            items: 0,
            total_items: 0,
            total_bytes,
            scan_done,
            preparing,
            cancelling: false,
            compensation: None,
        }
    }

    #[test]
    fn cancelling_shows_restored_units_once_the_total_is_known() {
        use super::{cancelling_display, strings};
        assert_eq!(
            cancelling_display(None),
            (vec![strings::LBL_CANCELLING.to_string()], None)
        );
        assert_eq!(
            cancelling_display(Some((0, None))),
            (vec![strings::LBL_CANCELLING.to_string()], None)
        );
        assert_eq!(
            cancelling_display(Some((0, Some(0)))).1,
            None,
            "nothing to restore stays a pulse"
        );
        let (texts, fraction) = cancelling_display(Some((3, Some(12))));
        assert_eq!(texts[0], strings::msg_cancelling_restored(3, 12));
        assert_eq!(fraction, Some(0.25));
    }

    #[test]
    fn the_counter_drops_words_before_numbers() {
        use super::{cancelling_display, determinate_display, operands_display};
        let (texts, _) = cancelling_display(Some((1, Some(98))));
        assert_eq!(
            texts,
            [
                "Cancelling…  ·  1 of 98 restored",
                "1 of 98 restored",
                "1/98"
            ]
        );
        let (texts, _) = operands_display(7, 98);
        assert_eq!(texts, ["7 of 98", "7/98"]);
        assert_eq!(
            determinate_display(40, "4 MB", "10 MB", "  ·  3 s left"),
            [
                "40%  ·  4 MB of 10 MB  ·  3 s left",
                "40%  ·  4 MB of 10 MB",
                "40%"
            ]
        );
        for texts in [
            cancelling_display(Some((12, Some(345)))).0,
            operands_display(12, 345).0,
        ] {
            for text in &texts {
                assert!(
                    text.contains("12") && text.contains("345"),
                    "{text} lost a number"
                );
            }
        }
    }

    #[test]
    fn the_longest_text_that_fits_is_shown() {
        use super::fitting;
        let texts: Vec<String> = [
            "Cancelling…  ·  1 of 98 restored",
            "1 of 98 restored",
            "1/98",
        ]
        .map(String::from)
        .to_vec();
        let width = |limit: usize| move |t: &str| t.chars().count() <= limit;
        assert_eq!(fitting(&texts, width(100)), texts[0]);
        assert_eq!(fitting(&texts, width(20)), "1 of 98 restored");
        assert_eq!(fitting(&texts, width(4)), "1/98");
        assert_eq!(
            fitting(&texts, width(2)),
            "1/98",
            "the shortest when none fits"
        );
        assert_eq!(fitting(&[], width(2)), "");
    }

    #[test]
    fn reversal_with_total_in_transfer_phase_is_determinate() {
        assert_eq!(
            row_view(true, false, &snap(10, 100, true, false)),
            RowView::Determinate
        );
    }

    #[test]
    fn reversal_scanning_or_preparing_works_despite_total() {
        assert_eq!(
            row_view(true, false, &snap(0, 100, false, false)),
            RowView::Working
        );
        assert_eq!(
            row_view(true, false, &snap(10, 100, true, true)),
            RowView::Working
        );
    }

    #[test]
    fn reversal_without_total_works() {
        assert_eq!(
            row_view(true, false, &snap(0, 0, true, true)),
            RowView::Working
        );
        assert_eq!(
            row_view(true, false, &snap(500, 0, true, false)),
            RowView::Working
        );
    }

    #[test]
    fn forward_rows_keep_their_rules() {
        assert_eq!(
            row_view(false, false, &snap(10, 100, false, false)),
            RowView::Determinate
        );
        assert_eq!(
            row_view(false, false, &snap(200, 100, false, false)),
            RowView::Counting
        );
        assert_eq!(
            row_view(false, false, &snap(10, 0, false, false)),
            RowView::Counting
        );
        assert_eq!(
            row_view(false, false, &snap(10, 100, true, false)),
            RowView::Determinate
        );
    }

    #[test]
    fn cancelling_wins() {
        let mut s = snap(10, 100, true, false);
        s.cancelling = true;
        assert_eq!(row_view(false, false, &s), RowView::Cancelling);
        assert_eq!(row_view(true, false, &s), RowView::Cancelling);
    }
}

#[cfg(test)]
mod eta_tests {
    use super::eta_band;

    fn moments(rates: &[f64]) -> (f64, f64, f64) {
        let n = super::to_f64(rates.len() as u64);

        let sum = rates.iter().sum();
        let sq = rates.iter().map(|r| r * r).sum();
        (n, sum, sq)
    }

    #[test]
    fn none_until_two_samples() {
        assert!(eta_band(0.0, 0.0, 0.0, 1000.0).is_none());
        let (n, s, q) = moments(&[100.0]);
        assert!(eta_band(n, s, q, 1000.0).is_none());
    }

    #[test]
    fn steady_rate_tight_band_around_expected() {
        let (n, s, q) = moments(&[100.0, 100.0, 100.0, 100.0]);
        let (lo, hi) = eta_band(n, s, q, 1000.0).unwrap();
        assert!(lo > 0.0 && hi >= lo);
        assert!(
            (lo - 10.0).abs() < 0.5 && (hi - 10.0).abs() < 0.5,
            "lo={lo} hi={hi}"
        );
    }

    #[test]
    fn variable_rate_widens_band() {
        let (n, s, q) = moments(&[40.0, 160.0, 60.0, 140.0]);
        let (lo, hi) = eta_band(n, s, q, 1000.0).unwrap();
        assert!(hi - lo > 2.0, "expected a wide band, got lo={lo} hi={hi}");
    }

    #[test]
    fn near_stall_does_not_explode() {
        let (n, s, q) = moments(&[100.0, 100.0, 100.0, 1.0]);
        let (_lo, hi) = eta_band(n, s, q, 1000.0).unwrap();
        assert!(hi < 120.0, "slow bound not floored: hi={hi}");
    }

    #[test]
    fn zero_mean_is_none() {
        let (n, s, q) = moments(&[0.0, 0.0]);
        assert!(eta_band(n, s, q, 1000.0).is_none());
    }
}
