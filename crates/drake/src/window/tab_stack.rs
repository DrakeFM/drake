//! One tab's list stack: its model chain, both views, its scrolled window and
//! every handler wired to them, each bound to the tab it was built for.

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use std::path::PathBuf;
use std::rc::Rc;

use super::pane::Tab;
use super::{saturating_u32, set_density_class, strings, views, DrakeWindow, ViewKind};
use crate::core::Command;
use crate::model::FileEntry;

impl DrakeWindow {
    /// Builds `tab`'s list stack and returns its page: the scrolled window
    /// that shows the tab's list.
    pub(super) fn build_tab_stack(&self, tab: &Rc<Tab>) -> gtk4::ScrolledWindow {
        self.with_tab(tab, || self.build_acting_tab_stack())
    }

    #[allow(clippy::too_many_lines)] // one tab's widgets and their handlers, wired in one place
    fn build_acting_tab_stack(&self) -> gtk4::ScrolledWindow {
        let filter = {
            let win_weak = self.downgrade();
            let tab_ref = self.tab_ref();
            gtk4::CustomFilter::new(move |obj| {
                match (obj.downcast_ref::<FileEntry>(), win_weak.upgrade()) {
                    (Some(e), Some(w)) => match w.enter(&tab_ref) {
                        Some(_acting) => w.row_shown(e),
                        None => true,
                    },
                    _ => true,
                }
            })
        };
        *self.imp().tab().dir_filter.borrow_mut() = Some(filter.clone());

        let filter_model =
            gtk4::FilterListModel::new(Some(self.imp().tab().dir_model.clone()), Some(filter));
        let sort_model = crate::model::sorted::SortedModel::new(&filter_model);
        let selection = gtk4::MultiSelection::new(Some(sort_model.clone()));

        let on_rename: views::detail::RenameCommit = {
            let win = self.downgrade();
            let tab_ref = self.tab_ref();
            std::rc::Rc::new(move |path: PathBuf, new_name: String| {
                let Some(win) = win.upgrade() else { return };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                if let Some(parent) = path.parent() {
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    let new_path = parent.join(new_name.trim());
                    *win.imp().tab().pending_rename_focus.borrow_mut() =
                        Some((new_path.clone(), 2, until, win.imp().tab().marks_gen.get()));
                    let tab = win.imp().tab();
                    let mut renamed = tab.renamed_marks.borrow_mut();
                    renamed.retain(|(_, _, deadline)| std::time::Instant::now() <= *deadline);
                    renamed.push((path.clone(), new_path, until));
                }
                win.dispatch(Command::Rename { path, new_name });
            })
        };
        let detail_view = {
            let _s = crate::perf::span("setup-detail-view");
            views::DetailView::new(
                crate::model::ListOwner {
                    window: self.window_id(),
                    list: self.imp().tab().id.raw(),
                },
                &sort_model,
                selection.clone(),
                on_rename.clone(),
            )
        };
        let thumbnail_view = {
            let _s = crate::perf::span("setup-thumbnail-view");
            views::ThumbnailView::new(selection.clone(), on_rename)
        };
        thumbnail_view.set_window_id(self.window_id());

        {
            let win = self.downgrade();
            let tab_ref = self.tab_ref();
            detail_view.connect_activate(move |entry| {
                let Some(win) = win.upgrade() else { return };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                win.launch_file(entry.path());
            });
        }
        {
            let win = self.downgrade();
            let tab_ref = self.tab_ref();
            thumbnail_view.connect_activate(move |entry| {
                let Some(win) = win.upgrade() else { return };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                win.launch_file(entry.path());
            });
        }
        thumbnail_view.set_selection_model(None);

        {
            let win = self.downgrade();
            let tab_ref = self.tab_ref();
            detail_view.connect_sort_changed(move || {
                let Some(win) = win.upgrade() else { return };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                if win.imp().tab().applying_sort.get() {
                    return;
                }
                win.save_sort_memory();
            });
            let win = self.downgrade();
            let tab_ref = self.tab_ref();
            detail_view.connect_sort_changed(move || {
                if let Some(win) = win.upgrade() {
                    let Some(_acting) = win.enter(&tab_ref) else {
                        return;
                    };
                    win.stat_rows_for_sort();
                }
            });
        }

        let scroll = gtk4::ScrolledWindow::new();
        scroll.add_css_class("file-scroll");
        set_density_class(&scroll);
        scroll.set_vexpand(true);
        scroll.set_hexpand(true);
        scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
        scroll.set_child(Some(&detail_view.widget()));

        self.setup_list_controllers(&scroll);

        {
            let win = self.downgrade();
            let tab_ref = self.tab_ref();
            let scroll_ctrl = gtk4::EventControllerScroll::new(
                gtk4::EventControllerScrollFlags::VERTICAL
                    | gtk4::EventControllerScrollFlags::DISCRETE,
            );
            scroll_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
            scroll_ctrl.connect_scroll(move |ctrl, _dx, dy| {
                let Some(win) = win.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return glib::Propagation::Proceed;
                };
                let mods = ctrl.current_event_state();
                if mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK) {
                    if win.imp().tab().current_view.get() == ViewKind::Thumb {
                        if let Some(tv) = win.imp().tab().thumbnail_view.borrow().as_ref() {
                            let cur = win.imp().tab().thumb_cell_size.get();
                            let view_width = u32::try_from(tv.widget().width()).unwrap_or(0);
                            let view_width = if view_width > 40 { view_width } else { 1200 };
                            let max_px = (view_width / 2).saturating_sub(12).max(64);
                            let new_px = if dy < 0.0 {
                                (cur + 16).min(max_px)
                            } else {
                                cur.saturating_sub(16).max(48)
                            };
                            if new_px != cur {
                                tracing::debug!(cur, new_px, max_px, view_width, "thumb zoom");
                                win.imp().tab().thumb_cell_size.set(new_px);
                                tv.set_pixel_size(new_px);
                            }
                        }
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            scroll.add_controller(scroll_ctrl);
        }

        *self.imp().tab().file_scroll.borrow_mut() = Some(scroll.clone());
        *self.imp().tab().detail_view.borrow_mut() = Some(detail_view);
        *self.imp().tab().thumbnail_view.borrow_mut() = Some(thumbnail_view);
        *self.imp().tab().selection.borrow_mut() = Some(selection.clone());
        *self.imp().tab().sort_model.borrow_mut() = Some(sort_model);
        self.imp().tab().dir_model.set_window_id(self.window_id());
        self.imp()
            .tab()
            .dir_model
            .set_list(self.imp().tab().id.raw());

        let win_weak = self.downgrade();
        let tab_ref = self.tab_ref();
        selection.connect_selection_changed(move |sel, position, n_items| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let Some(_acting) = win.enter(&tab_ref) else {
                return;
            };
            let _s = crate::perf::span("selection-changed");
            let total = saturating_u32(win.imp().tab().dir_model.imp().items.borrow().len());
            let selected = saturating_u32(sel.selection().size());
            tracing::debug!(selected, total, position, n_items, "selection changed");
            if win.imp().tab().recursive_marks_quiet.get() {
                win.update_status(total, selected);
                return;
            }
            win.recursive_sync_marks(sel, position, n_items);
            win.update_status(total, selected);
            {
                let _s = crate::perf::span("selection-preview");
                win.update_preview(sel);
            }
            let paths = {
                let _s = crate::perf::span("selection-paths");
                win.selected_paths()
            };
            // The Open-with picker of this selection should find its answers
            // ready; the first path's type stands for the selection.
            super::app_catalogue::prefetch(
                Self::content_type_of(&paths[..paths.len().min(1)]).as_deref(),
            );
            win.dispatch(Command::SetSelection {
                tab: None,
                window_id: win.window_id(),
                paths,
            });
        });

        {
            let weak = self.downgrade();
            let tab_ref = self.tab_ref();
            self.imp()
                .tab()
                .dir_model
                .connect_items_changed(move |model, _, _, added| {
                    if added > 0 && model.n_items() > 0 {
                        if let Some(win) = weak.upgrade() {
                            let Some(_acting) = win.enter(&tab_ref) else {
                                return;
                            };
                            win.mark_first_listing_frame();
                        }
                    }
                });
        }

        {
            let weak = self.downgrade();
            let tab_ref = self.tab_ref();
            self.imp().tab().dir_model.connect_closure(
                "load-started",
                false,
                glib::closure_local!(move |_model: crate::model::DirModel| {
                    if let Some(win) = weak.upgrade() {
                        let Some(_acting) = win.enter(&tab_ref) else {
                            return;
                        };
                        if let Some(view) = win.imp().tab().detail_view.borrow().as_ref() {
                            view.cancel_autofit();
                        }
                        // A sorted hit list's next term places every hit at
                        // once; a batched re-sort would show them unsorted.
                        let sorted_hits = win.hit_list_sorted();
                        if let Some(sort) = win.imp().tab().sort_model.borrow().as_ref() {
                            if sorted_hits {
                                sort.stop_streaming();
                            } else {
                                sort.set_streaming(true);
                            }
                        }
                    }
                }),
            );
        }

        {
            let win_weak = self.downgrade();
            let tab_ref = self.tab_ref();
            self.imp().tab().dir_model.connect_closure(
                "delta-applied",
                false,
                glib::closure_local!(move |model: crate::model::DirModel| {
                    let Some(win) = win_weak.upgrade() else {
                        return;
                    };
                    let Some(_acting) = win.enter(&tab_ref) else {
                        return;
                    };
                    model.resolve_links();
                    let added = model.take_recent();
                    if let Some(clip) = win.core().borrow().clipboard.clone() {
                        if clip.kind == crate::core::ClipKind::Cut {
                            let set: std::collections::HashSet<PathBuf> =
                                clip.paths.into_iter().collect();
                            crate::model::dir_model::mark_cut_in(&added, &set);
                        }
                    }
                    if let Some(pinned) = win.imp().tab().pinned_preview.borrow().clone() {
                        for e in &added {
                            if e.path_is(&pinned) {
                                e.set_pinned(true);
                            }
                        }
                    }
                    win.refresh_status_total();
                    #[cfg(feature = "git")]
                    win.queue_git_refresh();
                }),
            );
        }

        {
            let win_weak = self.downgrade();
            let tab_ref = self.tab_ref();
            self.imp().tab().dir_model.connect_closure(
                "delta-failed",
                false,
                glib::closure_local!(move |_model: crate::model::DirModel| {
                    if let Some(win) = win_weak.upgrade() {
                        let Some(_acting) = win.enter(&tab_ref) else {
                            return;
                        };
                        win.refresh();
                    }
                }),
            );
        }

        let win_weak2 = self.downgrade();

        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "load-done",
            false,
            glib::closure_local!(move |model: crate::model::DirModel| {
                let Some(win) = win_weak2.upgrade() else {
                    return;
                };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                if let Some(sort) = win.imp().tab().sort_model.borrow().as_ref() {
                    sort.set_streaming(false);
                }
                model.resolve_links();
                let mut load_done_span = crate::perf::span("load-done");
                let entered = win
                    .imp()
                    .tab()
                    .zoxide_entered
                    .borrow()
                    .clone()
                    .filter(|d| *d == win.imp().tab().dir_model.current_path());
                if let Some(dir) = entered {
                    let weak = win.downgrade();
                    let tab_ref = tab_ref.clone();
                    glib::idle_add_local_once(move || {
                        let Some(win) = weak.upgrade() else { return };
                        let Some(_acting) = win.enter(&tab_ref) else {
                            return;
                        };
                        let still = win.imp().tab().zoxide_entered.borrow().as_ref() == Some(&dir);
                        if still {
                            win.imp().tab().zoxide_entered.replace(None);
                            crate::core::zoxide::submit_add(dir);
                        }
                    });
                }
                let total = saturating_u32(win.imp().tab().dir_model.imp().items.borrow().len());
                load_done_span.count(total as usize);
                win.recount_dot_entries();
                win.update_status(total, 0);
                use crate::model::dir_model::FlatEnd;
                match win.imp().tab().dir_model.flat_end() {
                    Some(FlatEnd::Partial(u)) => {
                        win.show_status_message(
                            &strings::msg_flat_partial(&u),
                            tracing::Level::WARN,
                        );
                    }
                    Some(FlatEnd::Capped(crate::model::walk_helper::CapCause::Rows)) => win
                        .show_status_message(
                            &strings::msg_flat_capped(crate::model::dir_model::max_flat_files()),
                            tracing::Level::WARN,
                        ),
                    Some(FlatEnd::Capped(crate::model::walk_helper::CapCause::Queue(why))) => {
                        win.show_status_message(
                            &strings::msg_flat_capped_queue(&why),
                            tracing::Level::WARN,
                        );
                    }
                    Some(FlatEnd::Failed(why)) => {
                        win.show_status_message(
                            &strings::msg_flat_failed(&why),
                            tracing::Level::WARN,
                        );
                    }
                    Some(FlatEnd::Cancelled) => {
                        win.show_status_message(strings::MSG_FLAT_STOPPED, tracing::Level::WARN);
                    }
                    Some(FlatEnd::Complete) | None => {}
                }
                win.autofit_detail_columns();
                {
                    let _s = crate::perf::span("load-done-stat-for-sort");
                    win.stat_rows_for_sort();
                }
                #[cfg(feature = "git")]
                win.update_git_symbols(&win.imp().tab().dir_model.current_path());

                if let Some(clip) = win.core().borrow().clipboard.clone() {
                    if clip.kind == crate::core::ClipKind::Cut {
                        let _s = crate::perf::span("load-done-mark-cut");
                        let set: std::collections::HashSet<PathBuf> =
                            clip.paths.into_iter().collect();
                        win.imp().tab().dir_model.mark_cut(&set);
                    }
                }
                let pinned = win.imp().tab().pinned_preview.borrow().clone();
                if pinned.is_some() {
                    let _s = crate::perf::span("load-done-mark-pinned");
                    win.imp().tab().dir_model.mark_pinned(pinned.as_deref());
                }

                let restore = win.imp().tab().pending_select_restore.borrow_mut().take();
                if let Some(state) = restore {
                    let cur = win.imp().tab().dir_model.current_path();
                    let gen_now = win.imp().tab().dir_model.generation();
                    let belongs = state.dir == cur && state.generation == gen_now;
                    if belongs && win.imp().tab().pending_rename.borrow().is_none() {
                        let _s = crate::perf::span("load-done-restore");
                        let intent_path = state.intent.then(|| state.focus_path.clone()).flatten();
                        win.restore_after_refresh(state);
                        if let Some(path) = intent_path {
                            win.consume_rename_focus_intent(&path);
                        }
                        if let Some(sel) = win.imp().tab().selection.borrow().as_ref() {
                            win.update_status(total, saturating_u32(sel.selection().size()));
                        }
                    }
                }
                win.apply_trash_remark();
                let gen_now = win.imp().tab().dir_model.generation();
                if win.imp().tab().refresh_after_load.get() == Some(gen_now) {
                    win.imp().tab().refresh_after_load.set(None);
                    win.queue_watch_refresh();
                }

                win.dispatch(Command::SetSelection {
                    tab: None,
                    window_id: win.window_id(),
                    paths: win.selected_paths(),
                });
                win.mark_first_listing_frame();
                win.queue_preview_refresh();
                win.start_pending_rename_after_listing();
                win.search_changed();
                if let Some(value) = win.imp().tab().pending_scroll.take() {
                    win.restore_scroll(value);
                }
            }),
        );

        let applying_win = self.downgrade();

        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "refresh-applying",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = applying_win.upgrade() else {
                    return;
                };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                let cursor_gen = win.imp().tab().cursor_gen.get();
                let (should_capture, marks_stale) = win
                    .imp()
                    .tab()
                    .pending_select_restore
                    .borrow()
                    .as_ref()
                    .map_or((false, false), |state| {
                        (
                            !state.intent || state.cursor_gen != cursor_gen,
                            state.marks_gen != win.imp().tab().marks_gen.get(),
                        )
                    });
                if !should_capture {
                    if marks_stale {
                        win.recapture_restore_marks("refresh");
                    }
                    return;
                }
                let select_all = win
                    .imp()
                    .tab()
                    .selection
                    .borrow()
                    .as_ref()
                    .is_some_and(|sel| {
                        sel.n_items() > 0 && sel.selection().size() == u64::from(sel.n_items())
                    });
                let selection = if select_all {
                    Vec::new()
                } else {
                    win.marks_by_path()
                };
                let focus_path = win.snapshot_cursor_path();
                let focus_index = focus_path
                    .as_ref()
                    .and_then(|p| win.index_of_path(p))
                    .unwrap_or(0);
                let (landing_after, landing_before) =
                    win.vanish_landing(focus_path.is_some().then_some(focus_index));
                let had_view_focus = win.focus_is_in_file_view() && !win.focus_in_headers();
                let tab = win.imp().tab();
                let mut restore = tab.pending_select_restore.borrow_mut();
                if let Some(state) = restore.as_mut() {
                    state.selection = selection;
                    state.select_all = select_all;
                    state.focus_path = focus_path;
                    state.focus_index = focus_index;
                    state.landing_after = landing_after;
                    state.landing_before = landing_before;
                    state.had_view_focus = had_view_focus;
                    state.intent = false;
                    state.marks_gen = win.imp().tab().marks_gen.get();
                }
            }),
        );

        let fold_win = self.downgrade();

        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "listing-applying",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = fold_win.upgrade() else {
                    return;
                };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                let stale = win
                    .imp()
                    .tab()
                    .pending_select_restore
                    .borrow()
                    .as_ref()
                    .is_some_and(|state| state.marks_gen != win.imp().tab().marks_gen.get());
                if stale {
                    win.recapture_restore_marks("load");
                }
                win.imp()
                    .tab()
                    .fold_had_view_focus
                    .set(win.focus_is_in_file_view());
            }),
        );

        let cleared_win = self.downgrade();

        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "listing-cleared",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = cleared_win.upgrade() else {
                    return;
                };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                if win.imp().tab().fold_had_view_focus.replace(false)
                    && !win.focus_is_in_file_view()
                {
                    let grabbed = win.grab_active_view_focus();
                    tracing::debug!(
                        grabbed,
                        "fold: focus back to the list after its rows were cleared"
                    );
                }
            }),
        );

        let tier_win = self.downgrade();

        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "link-tier-changed",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = tier_win.upgrade() else {
                    return;
                };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                if win.imp().tab().tier_resort_armed.replace(true) {
                    return;
                }
                let weak = win.downgrade();
                let tab_ref = tab_ref.clone();
                glib::timeout_add_local_once(crate::tuning::listing::RESORT_GAP, move || {
                    let Some(win) = weak.upgrade() else { return };
                    let Some(_acting) = win.enter(&tab_ref) else {
                        return;
                    };
                    win.imp().tab().tier_resort_armed.set(false);
                    tracing::debug!("sort: re-sort, links resolved (folders' tier, Type, Size)");
                    let sort = win.imp().tab().sort_model.borrow().clone();
                    if let Some(sort) = sort {
                        sort.resort();
                    }
                    // The columns were fitted to the texts before the links
                    // resolved; a link's Type is now its arrow and target type.
                    tracing::debug!("detail widths: refit, links resolved (Type, Size)");
                    win.autofit_detail_columns();
                });
            }),
        );
        let refreshed_win = self.downgrade();
        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "refreshed",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = refreshed_win.upgrade() else {
                    return;
                };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                let _refresh = crate::perf::span("refresh-window");
                win.imp().tab().dir_model.resolve_links();
                let total = saturating_u32(win.imp().tab().dir_model.imp().items.borrow().len());
                win.recount_dot_entries();
                let recent = win.imp().tab().dir_model.take_recent();
                if !recent.is_empty() {
                    if let Some(clip) = win.core().borrow().clipboard.clone() {
                        if clip.kind == crate::core::ClipKind::Cut {
                            let paths: std::collections::HashSet<PathBuf> =
                                clip.paths.into_iter().collect();
                            for entry in &recent {
                                entry.set_cut(paths.contains(&entry.path()));
                            }
                        }
                    }
                    let pinned = win.imp().tab().pinned_preview.borrow().clone();
                    for entry in &recent {
                        entry.set_pinned(pinned.as_deref().is_some_and(|p| entry.path_is(p)));
                    }
                }
                {
                    let _stat = crate::perf::span("refresh-window-stat");
                    win.stat_rows_for_sort();
                }
                if let Some(view) = win.imp().tab().detail_view.borrow().as_ref() {
                    let _visible = crate::perf::span("refresh-window-visible");
                    view.request_visible_metadata();
                }
                #[cfg(feature = "git")]
                win.update_git_symbols(&win.imp().tab().dir_model.current_path());
                let restore = win.imp().tab().pending_select_restore.borrow_mut().take();
                if let Some(state) = restore {
                    let model = &win.imp().tab().dir_model;
                    if state.dir == model.current_path()
                        && state.generation == model.generation()
                        && win.imp().tab().pending_rename.borrow().is_none()
                    {
                        let intent_path = state.intent.then(|| state.focus_path.clone()).flatten();
                        let _restore = crate::perf::span("refresh-window-restore");
                        win.restore_after_refresh(state);
                        if let Some(path) = intent_path {
                            win.consume_rename_focus_intent(&path);
                        }
                    }
                }
                win.apply_trash_remark();
                let selected = win
                    .imp()
                    .tab()
                    .selection
                    .borrow()
                    .as_ref()
                    .map_or(0, |sel| saturating_u32(sel.selection().size()));
                {
                    let _status = crate::perf::span("refresh-window-status");
                    win.update_status(total, selected);
                }
                win.queue_preview_refresh();
                win.start_pending_rename_after_listing();
            }),
        );

        let failed_win = self.downgrade();

        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "refresh-failed",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel, message: String| {
                if let Some(win) = failed_win.upgrade() {
                    let Some(_acting) = win.enter(&tab_ref) else {
                        return;
                    };
                    win.imp().tab().pending_select_restore.borrow_mut().take();
                    win.show_status_message(&message, tracing::Level::WARN);
                }
            }),
        );
        let load_failed_win = self.downgrade();
        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "load-failed",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel, message: String| {
                if let Some(win) = load_failed_win.upgrade() {
                    let Some(_acting) = win.enter(&tab_ref) else { return };
                    if let Some(dir) = win.imp().tab().zoxide_entered.borrow_mut().take() {
                        tracing::debug!(target: "drake::zoxide", ?dir, "zoxide: not told, the listing failed");
                    }
                    win.show_status_message(&message, tracing::Level::WARN);
                }
            }),
        );

        let win_weak3 = self.downgrade();

        let tab_ref = self.tab_ref();
        self.imp().tab().dir_model.connect_closure(
            "flat-batch",
            false,
            glib::closure_local!(move |_model: crate::model::DirModel| {
                let Some(win) = win_weak3.upgrade() else {
                    return;
                };
                let Some(_acting) = win.enter(&tab_ref) else {
                    return;
                };
                win.refresh_status_total();
            }),
        );

        {
            let ops = crate::window::focus::BodyHeaderOps {
                in_header: {
                    let win = self.downgrade();
                    Box::new(move || win.upgrade().is_some_and(|w| w.focus_is_in_headers()))
                },
                header_count: {
                    let win = self.downgrade();
                    Box::new(move || {
                        win.upgrade()
                            .filter(|w| w.imp().tab().current_view.get() == ViewKind::Detail)
                            .and_then(|w| {
                                w.imp()
                                    .tab()
                                    .detail_view
                                    .borrow()
                                    .as_ref()
                                    .map(|dv| dv.header_titles().len())
                            })
                            .unwrap_or(0)
                    })
                },
                focused_header: {
                    let win = self.downgrade();
                    Box::new(move || {
                        win.upgrade().and_then(|w| {
                            w.imp()
                                .tab()
                                .detail_view
                                .borrow()
                                .as_ref()
                                .and_then(views::detail::DetailView::focused_header_index)
                        })
                    })
                },
                focus_header: {
                    let win = self.downgrade();
                    Box::new(move |i| {
                        if let Some(w) = win.upgrade() {
                            if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                                if let Some(t) = dv.header_titles().get(i) {
                                    t.grab_focus();
                                }
                            }
                        }
                    })
                },
                enter_headers: {
                    let win = self.downgrade();
                    Box::new(move || {
                        if let Some(w) = win.upgrade() {
                            if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                                dv.focus_first_header();
                            }
                        }
                    })
                },
                sort_header: {
                    let win = self.downgrade();
                    Box::new(move |i| {
                        if let Some(w) = win.upgrade() {
                            if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                                dv.sort_header_at(i);
                            }
                        }
                    })
                },
                return_to_body: {
                    let win = self.downgrade();
                    Box::new(move || {
                        if let Some(w) = win.upgrade() {
                            if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                                dv.set_header_focusable(false);
                            }
                            let ret = w.imp().tab().header_return.take();
                            let back = ret.as_ref().and_then(|p| w.index_of_path(p));
                            tracing::debug!(?ret, ?back, "headers: return to body");
                            match back {
                                Some(i) => w.focus_active_view(i),
                                None => {
                                    w.grab_active_view_focus();
                                }
                            }
                        }
                    })
                },
            };
            let ops = std::rc::Rc::new(ops);
            self.imp().tab().header_ops.replace(Some(ops.clone()));
            let yielder = crate::window::focus::body_header_yield(ops);
            if let Some(dv) = self.imp().tab().detail_view.borrow().as_ref() {
                dv.set_header_yield(yielder);
            }
        }
        {
            let win = self.downgrade();
            let tab_ref = self.tab_ref();
            let leave = gtk4::EventControllerFocus::new();
            leave.connect_leave(move |_| {
                if let Some(w) = win.upgrade() {
                    let Some(_acting) = w.enter(&tab_ref) else {
                        return;
                    };
                    if let Some(dv) = w.imp().tab().detail_view.borrow().as_ref() {
                        dv.set_header_focusable(false);
                    }
                }
            });
            scroll.add_controller(leave);
        }

        let click = gtk4::GestureClick::new();
        click.set_button(0);
        let win = self.downgrade();
        let tab_ref = self.tab_ref();
        let scroll_w = scroll.downgrade();
        click.connect_pressed(move |gesture, _, sx, sy| {
            let Some(win) = win.upgrade() else { return };
            let Some(_acting) = win.enter(&tab_ref) else {
                return;
            };
            let mods = gesture.current_event_state();
            if mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK)
                || mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK)
            {
                return;
            }
            if let Some(scroll) = scroll_w.upgrade() {
                win.unselect_if_view_empty_space(&scroll, sx, sy);
            }
        });
        scroll.add_controller(click);
        scroll
    }
}
