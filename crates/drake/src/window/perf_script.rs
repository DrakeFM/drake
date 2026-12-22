use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::ObjectSubclassIsExt;

use super::DrakeWindow;

const DEFAULT_WAIT_MS: u64 = 1500;

pub(crate) const FIXTURE_MARKER: &str = ".drake-perf-fixture";

static LAST_TOUCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

thread_local! {
    static FOLD_PATHS: std::cell::RefCell<Vec<std::path::PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn start(win: &DrakeWindow) {
    if !crate::perf::enabled() {
        return;
    }
    let Ok(script) = std::env::var("DRAKE_PERF_SCRIPT") else {
        return;
    };
    let steps: Vec<(String, u64)> = script
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.split_once(':') {
            Some((step, ms)) => (step.to_string(), ms.parse().unwrap_or(DEFAULT_WAIT_MS)),
            None => (s.to_string(), DEFAULT_WAIT_MS),
        })
        .collect();
    tracing::debug!(target: "drake::perf", steps = steps.len(), "perf: script start");
    let win = win.downgrade();
    glib::spawn_future_local(async move {
        let delay = std::env::var("DRAKE_PERF_SCRIPT_DELAY_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(DEFAULT_WAIT_MS)
            .min(60_000);
        glib::timeout_future(std::time::Duration::from_millis(delay)).await;
        for (step, wait) in steps {
            let Some(w) = win.upgrade() else { return };
            crate::perf::script_step(&step);
            run(&w, &step);
            drop(w);
            glib::timeout_future(std::time::Duration::from_millis(wait)).await;
        }
        crate::perf::mark("script-done");
    });
}

fn run(win: &DrakeWindow, step: &str) {
    if let Some(term) = step.strip_prefix("recursive=") {
        recursive_step(win, term);
        return;
    }
    match step {
        "recursive-escape" => {
            let action = if win.in_recursive_mode() {
                "mode.recursive-cancel"
            } else {
                ""
            };
            if action.is_empty() {
                win.recursive_leave_hit_view();
            } else {
                let _ = win.dispatch(crate::core::Command::ModeTransition {
                    window_id: win.window_id(),
                    action: action.into(),
                });
            }
        }
        "f4" => win.toggle_view(),
        "hidden" => {
            let _ = WidgetExt::activate_action(win, "win.toggle-hidden", None);
        }
        "flat" => {
            let _ = WidgetExt::activate_action(win, "win.toggle-flat", None);
        }
        "cancel-load" => {
            if let Some(id) = win.imp().tab().dir_model.imp().listing.get() {
                crate::SCHEDULER.cancel(id);
            }
        }
        "refresh" => win.refresh(),
        "up" => win.go_up(),
        "back" => win.go_back(),
        "forward" => win.go_forward(),
        "touch" | "edit" | "replace" | "rm" | "mv" => file_step(win, step),
        "preview" => win.toggle_preview(),
        #[cfg(feature = "git")]
        "log-git" => {
            let n = LAST_TOUCH.load(std::sync::atomic::Ordering::Relaxed);
            let path = win
                .imp()
                .tab()
                .dir_model
                .current_path()
                .join(format!("perf-touch-{n}"));
            if let Some(i) = win.index_of_path(&path) {
                if let Some(entry) = win
                    .imp()
                    .tab()
                    .selection
                    .borrow()
                    .as_ref()
                    .and_then(|sel| sel.item(i))
                    .and_downcast::<crate::model::FileEntry>()
                {
                    tracing::debug!(target: "drake::perf", symbol = %entry.git_symbol(), "perf: script git symbol");
                }
            }
        }
        "trash" => win.trash_selected(),
        "fold-leave-all" | "fold-restore-all" => {
            const EDIT: crate::core::EditRef = crate::core::EditRef {
                window_id: u32::MAX,
                seq: u64::MAX,
            };
            let leave = step == "fold-leave-all";
            if leave {
                let model = &win.imp().tab().dir_model;
                let paths: Vec<std::path::PathBuf> = (0..super::saturating_u32(model.row_count()))
                    .filter_map(|i| model.entry_at(i))
                    .map(|e| e.path())
                    .collect();
                FOLD_PATHS.with(|f| *f.borrow_mut() = paths);
            }
            let changes = FOLD_PATHS.with(|f| {
                f.borrow()
                    .iter()
                    .map(|p| {
                        if leave {
                            crate::core::PathChange::Left { path: p.clone() }
                        } else {
                            crate::core::PathChange::Restored {
                                path: p.clone(),
                                subtree_complete: true,
                            }
                        }
                    })
                    .collect::<Vec<_>>()
            });
            tracing::debug!(target: "drake::perf", n = changes.len(), leave, "perf: script fold");
            win.recursive_fold_enqueue(Some(EDIT), changes);
        }
        "undo" => {
            let _ = win.dispatch(crate::core::Command::Undo {
                window_id: win.window_id(),
            });
        }
        "recursive-confirm" => {
            let _ = win.dispatch(crate::core::Command::ModeTransition {
                window_id: win.window_id(),
                action: "mode.recursive-confirm".into(),
            });
        }
        "select-all" => {
            if let Some(sel) = win.imp().tab().selection.borrow().as_ref() {
                sel.select_all();
            }
        }
        "log-selection-count" => {
            if let Some(sel) = win.imp().tab().selection.borrow().as_ref() {
                tracing::debug!(target: "drake::perf", selected = sel.selection().size(),
                    total = sel.n_items(), "perf: script selection count");
            }
        }
        "focus-touched" | "select-touched" => {
            let n = LAST_TOUCH.load(std::sync::atomic::Ordering::Relaxed);
            let path = win
                .imp()
                .tab()
                .dir_model
                .current_path()
                .join(format!("perf-touch-{n}"));
            if let Some(idx) = win.index_of_path(&path) {
                if step == "select-touched" {
                    if let Some(sel) = win.imp().tab().selection.borrow().as_ref() {
                        sel.select_item(idx, true);
                    }
                }
                win.focus_active_view(idx);
                tracing::debug!(target: "drake::perf", idx, path = %path.display(), "perf: script focused");
            } else {
                tracing::warn!(target: "drake::perf", path = %path.display(), "perf: script: touched file not listed");
            }
        }
        "log-focus" => {
            let focused = win.focused_path();
            let idx = focused.as_ref().and_then(|p| win.index_of_path(p));
            let selected = win.selected_paths();
            tracing::debug!(
                target: "drake::perf",
                focused = ?focused,
                idx = ?idx,
                in_view = win.focus_is_in_file_view(),
                selected = ?selected,
                "perf: script focus"
            );
        }
        "wait" => {}
        _ => {
            if let Some(key) = step.strip_prefix("sort-") {
                let clicked = win
                    .imp()
                    .tab()
                    .detail_view
                    .borrow()
                    .as_ref()
                    .is_some_and(|dv| dv.click_header(key));
                if !clicked {
                    tracing::warn!(target: "drake::perf", key, "perf: script: no such column header");
                }
            } else {
                tracing::warn!(target: "drake::perf", step, "perf: script: unknown step");
            }
        }
    }
}

fn file_step(win: &DrakeWindow, step: &str) {
    use std::sync::atomic::Ordering;
    let dir = win.imp().tab().dir_model.current_path();
    let n = match step {
        "touch" => LAST_TOUCH.fetch_add(1, Ordering::Relaxed) + 1,
        _ => LAST_TOUCH.load(Ordering::Relaxed),
    };
    let step = step.to_string();
    let meta = crate::core::effect::EffectMeta {
        id: crate::SCHEDULER.next_id(),
        class: crate::core::effect::EffectClass::Mutation,
        // Keep scripted edits ahead of viewport metadata so load races remain measurable.
        priority: crate::core::effect::Priority::Interactive,
        deadline: Some(std::time::Duration::from_secs(5)),
        label: format!("perf script {step}"),
        window: None,
    };
    crate::SCHEDULER.submit(meta, async move {
        let result = tokio::task::spawn_blocking(move || {
            if !dir.join(FIXTURE_MARKER).is_file() {
                return Err(format!("{} is not a perf fixture", dir.display()));
            }
            let touched = dir.join(format!("perf-touch-{n}"));
            match step.as_str() {
                "touch" => std::fs::write(&touched, b"perf").map_err(|e| e.to_string()),
                "edit" => {
                    std::fs::write(&touched, b"edited preview content\n").map_err(|e| e.to_string())
                }
                "replace" => {
                    let replacement = dir.join("perf-replacement");
                    std::fs::write(&replacement, b"atomically replaced preview\n")
                        .and_then(|()| std::fs::rename(&replacement, &touched))
                        .map_err(|e| e.to_string())
                }
                "rm" => std::fs::remove_file(&touched).map_err(|e| e.to_string()),
                _ => std::fs::rename(&touched, dir.join(format!("perf-moved-{n}")))
                    .map_err(|e| e.to_string()),
            }
        })
        .await;
        match result {
            Ok(Ok(())) => {
                crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
            }
            Ok(Err(e)) => {
                tracing::warn!(target: "drake::perf", "perf: script file step: {e}");
                crate::core::effect::EffectState::Failed(std::io::Error::other(e))
            }
            Err(e) => {
                crate::core::effect::EffectState::Failed(std::io::Error::other(e.to_string()))
            }
        }
    });
}

fn recursive_step(win: &DrakeWindow, term: &str) {
    use crate::core::Command;
    for action in [
        "mode.shallow-normal",
        "mode.normal-search",
        "mode.search-recursive",
    ] {
        let _ = win.dispatch(Command::ModeTransition {
            window_id: win.window_id(),
            action: action.into(),
        });
    }
    if !win.in_recursive_mode() {
        tracing::warn!(target: "drake::perf", term, "perf: recursive step could not enter recursive search");
        return;
    }
    if let Some(line) = win.imp().command_line.borrow().as_ref() {
        line.text_widget().set_text(term);
    }
}
