mod crumb_strip;
mod imp;

pub use imp::expand_tilde;

use std::path::{Path, PathBuf};

use glib::subclass::prelude::*;
use gtk4::{glib, prelude::*};

fn commit_text(text: &str) -> &str {
    match text.trim_end_matches('/') {
        "" if text.starts_with('/') => "/",
        trimmed => trimmed,
    }
}

#[cfg(test)]
mod tests {
    use super::commit_text;

    #[test]
    fn a_commit_keeps_the_root_and_drops_other_trailing_slashes() {
        assert_eq!(commit_text("/"), "/");
        assert_eq!(commit_text("///"), "/");
        assert_eq!(commit_text("/home/user/"), "/home/user");
        assert_eq!(commit_text("/home//"), "/home");
        assert_eq!(commit_text("~/"), "~");
        assert_eq!(commit_text(""), "");
        assert_eq!(commit_text("relative/"), "relative");
    }
}

glib::wrapper! {
    pub struct PathBar(ObjectSubclass<imp::PathBar>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget,
                    gtk4::Orientable;
}

impl Default for PathBar {
    fn default() -> Self {
        Self::new()
    }
}

impl PathBar {
    #[cfg(feature = "test-hooks")]
    pub(crate) fn validation_type(&self, text: &str, commit: bool) -> Result<(), String> {
        self.enter_edit_mode();
        let entry = self.imp().entry.get().ok_or("path entry absent")?;
        entry.set_text(text);
        if !entry.grab_focus() {
            return Err("path entry could not gain focus".into());
        }
        if commit {
            self.commit_with_suggestion();
        }
        Ok(())
    }
    #[cfg(feature = "test-hooks")]
    pub(crate) fn validation_selected(&self) -> Option<String> {
        self.completion().selected()
    }

    #[cfg(feature = "test-hooks")]
    pub(crate) fn validation_text(&self) -> Option<String> {
        self.imp().entry.get().map(|entry| entry.text().to_string())
    }

    pub fn new() -> Self {
        glib::Object::builder().build()
    }

    pub fn connect_navigate<F: Fn(PathBuf) + 'static>(&self, f: F) {
        *self.imp().navigate_cb.borrow_mut() = Some(Box::new(f));
    }

    /// A middle click on a crumb: its folder in a new tab.
    pub fn connect_open_tab<F: Fn(PathBuf) + 'static>(&self, f: F) {
        *self.imp().open_tab_cb.borrow_mut() = Some(Box::new(f));
    }

    pub fn connect_edit_changed<F: Fn(bool) + 'static>(&self, f: F) {
        *self.imp().edit_changed_cb.borrow_mut() = Some(Box::new(f));
    }

    fn fire_edit_changed(&self, editing: bool) {
        if let Some(cb) = self.imp().edit_changed_cb.borrow().as_ref() {
            cb(editing);
        }
    }

    pub fn set_path(&self, path: &Path) {
        *self.imp().current_path.borrow_mut() = path.to_path_buf();
        self.rebuild_crumbs(path);
        self.populate_crumb_ghost();
        if self.imp().reenter_after_set.replace(false) {
            self.enter_edit_mode();
        }
    }

    pub fn queue_reenter_edit_mode(&self) {
        self.imp().reenter_after_set.set(true);
    }

    pub(super) fn completion(&self) -> super::path_complete::PathCompletion {
        self.imp().completion.get().unwrap().clone()
    }

    pub fn pop_typed_segment(&self) {
        let typed = self.completion().typed();
        let new_typed = imp::pop_segment(&typed);
        if new_typed == typed {
            return;
        }
        self.completion().prime(&new_typed);
        let entry = self.imp().entry.get().unwrap();
        entry.grab_focus();
        entry.set_position(-1);
    }

    pub fn enter_edit_mode(&self) {
        let imp = self.imp();
        let base = imp.current_path.borrow().to_string_lossy().to_string();
        let path = if base.ends_with('/') {
            base
        } else {
            format!("{base}/")
        };
        imp.stack.get().unwrap().set_visible_child_name("edit");
        let entry = imp.entry.get().unwrap();
        entry.grab_focus();
        self.completion().prime(&path);
        entry.set_position(-1);
        self.fire_edit_changed(true);
    }

    pub fn is_editing(&self) -> bool {
        self.imp()
            .stack
            .get()
            .unwrap()
            .visible_child_name()
            .as_deref()
            == Some("edit")
    }

    pub fn cancel_current(&self) {
        if !self.is_editing() {
            return;
        }
        self.exit_edit_mode();
    }

    pub fn commit_current(&self) -> bool {
        if !self.is_editing() {
            return false;
        }
        self.commit_with_suggestion()
    }

    pub(super) fn commit_with_suggestion(&self) -> bool {
        let completion = self.completion();
        let typed = completion.typed();
        let fragment_start = typed.rfind('/').map_or(0, |i| i + 1);
        let has_fragment = fragment_start < typed.len();
        let target = if has_fragment
            && completion.completions_nonempty()
            && !self.names_listed_entry(&typed)
        {
            completion.selected().unwrap_or_else(|| typed.clone())
        } else {
            typed
        };
        self.commit_edit(target)
    }

    fn names_listed_entry(&self, typed: &str) -> bool {
        let hit = self.completion().cache_names_entry(typed);
        if hit {
            tracing::debug!(%typed, "path_bar: commit: exact entry name, committing literal");
        }
        hit
    }

    pub(super) fn cycle_completion(&self, delta: i32) {
        self.completion().cycle(delta);
    }

    pub(super) fn accept_current_completion(&self) {
        self.completion().accept();
    }

    pub(super) fn cycle_crumb_ghost(&self, delta: i32) {
        let imp = self.imp();
        let len = imp.crumb_completions.borrow().len();
        if len == 0 {
            return;
        }
        let cur = imp.crumb_idx.get();
        let next = if delta >= 0 {
            (cur + 1) % len
        } else if cur == 0 {
            len - 1
        } else {
            cur - 1
        };
        imp.crumb_idx.set(next);
        self.update_crumb_ghost_label();
    }

    pub(super) fn commit_crumb_ghost(&self) {
        let imp = self.imp();
        let completions = imp.crumb_completions.borrow();
        if completions.is_empty() {
            return;
        }
        let name = completions[imp.crumb_idx.get()].clone();
        drop(completions);
        let target = imp.current_path.borrow().join(&name);
        let cb = imp.navigate_cb.borrow();
        if let Some(f) = cb.as_ref() {
            f(target);
        }
    }

    fn populate_crumb_ghost(&self) {
        use crate::core::effect::{EffectClass, EffectMeta, EffectOutcome, EffectState, Priority};
        let imp = self.imp();
        let dir = imp.current_path.borrow().clone();
        let window_id = self
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
            .map_or(0, |w| w.window_id());
        let (tx, rx) =
            async_channel::bounded::<Vec<(std::ffi::OsString, crate::core::effect::DType)>>(2);
        let id = crate::SCHEDULER.next_id();
        crate::window::arm_effect_row(window_id, id, crate::core::effect::EffectKind::Listing);
        let meta = EffectMeta {
            id,
            class: EffectClass::Read,
            priority: Priority::Background,
            deadline: None, // Helper applies READ_DIR_DEADLINE.
            label: crate::strings::msg_loading_path(&dir),
            window: Some(window_id),
        };
        crate::SCHEDULER.submit(meta, {
            let dir = dir.clone();
            let tx = tx.clone();
            async move {
                let entries = crate::model::stat_helper::read_dir_via_helper(&dir)
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!("crumb-ghost: {e}");
                        Vec::new()
                    });
                // Send folders first; resolving links can stall on a hung target.
                if tx.send(entries.clone()).await.is_err() {
                    return EffectState::Done(EffectOutcome::Unit);
                }
                if let Some(with_links) =
                    crate::window::path_complete::resolve_folder_links(&dir, entries).await
                {
                    let _ = tx.send(with_links).await;
                }
                EffectState::Done(EffectOutcome::Unit)
            }
        });
        let prev = imp.crumb_gen.replace(id);
        crate::SCHEDULER.cancel(prev);
        tracing::debug!(gen = id.0, ?dir, "crumb-ghost: read submitted (off-loop)");

        let pb = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(entries) = rx.recv().await {
                let Some(pb) = pb.upgrade() else { return };
                let imp = pb.imp();
                if imp.crumb_gen.get() != id {
                    tracing::debug!(gen = id.0, "crumb-ghost: read superseded, dropping");
                    return;
                }
                if *imp.current_path.borrow() != dir {
                    tracing::debug!(gen = id.0, "crumb-ghost: read stale path, dropping");
                    return;
                }
                let mut subdirs: Vec<String> = entries
                    .into_iter()
                    .filter(|(_, dt)| *dt == crate::core::effect::DType::Dir)
                    .map(|(name, _)| name.to_string_lossy().into_owned())
                    .filter(|name| !name.starts_with('.'))
                    .collect();
                subdirs.sort_by_key(|s| s.to_lowercase());
                tracing::debug!(gen = id.0, n = subdirs.len(), "crumb-ghost: read folded");
                *imp.crumb_completions.borrow_mut() = subdirs;
                imp.crumb_idx.set(0);
                pb.update_crumb_ghost_label();
            }
        });
    }

    fn show_siblings_popover(&self, anchor: &gtk4::Widget, target: &Path, x: f64, y: f64) {
        let Some(parent) = target.parent() else {
            return;
        };
        let self_name = target
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        self.show_dir_popover(anchor, parent, &self_name, x, y);
    }

    fn show_dir_popover(&self, anchor: &gtk4::Widget, dir: &Path, current: &str, x: f64, y: f64) {
        use crate::core::effect::{EffectClass, EffectMeta, EffectOutcome, EffectState, Priority};
        let dir = dir.to_path_buf();
        let current = current.to_string();
        let window_id = self
            .root()
            .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
            .map_or(0, |w| w.window_id());
        let (tx, rx) =
            async_channel::bounded::<Vec<(std::ffi::OsString, crate::core::effect::DType)>>(1);
        let id = crate::SCHEDULER.next_id();
        crate::window::arm_effect_row(window_id, id, crate::core::effect::EffectKind::Listing);
        let meta = EffectMeta {
            id,
            class: EffectClass::Read,
            priority: Priority::Interactive,
            deadline: None,
            label: crate::strings::msg_loading_path(&dir),
            window: Some(window_id),
        };
        crate::SCHEDULER.submit(meta, {
            let dir = dir.clone();
            let tx = tx.clone();
            async move {
                let entries = crate::model::stat_helper::read_dir_via_helper(&dir)
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!("dir-popover: {e}");
                        Vec::new()
                    });
                // Resolve links once; the picker opens after this single result.
                let entries =
                    match crate::window::path_complete::resolve_folder_links(&dir, entries.clone())
                        .await
                    {
                        Some(with_links) => with_links,
                        None => entries,
                    };
                let _ = tx.send(entries).await;
                EffectState::Done(EffectOutcome::Unit)
            }
        });
        let prev = self.imp().popover_gen.replace(id);
        crate::SCHEDULER.cancel(prev);
        tracing::debug!(gen = id.0, ?dir, "dir-popover: read submitted (off-loop)");

        let pb = self.downgrade();
        let anchor = anchor.downgrade();
        glib::spawn_future_local(async move {
            let Ok(entries) = rx.recv().await else { return };
            let Some(pb) = pb.upgrade() else { return };
            if pb.imp().popover_gen.get() != id {
                tracing::debug!(gen = id.0, "dir-popover: read superseded, dropping");
                return;
            }
            let Some(anchor) = anchor.upgrade() else {
                return;
            };
            let mut siblings: Vec<String> = entries
                .into_iter()
                .filter(|(_, dt)| *dt == crate::core::effect::DType::Dir)
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect();
            siblings.sort_by_key(|s| s.to_lowercase());
            tracing::debug!(
                gen = id.0,
                n = siblings.len(),
                "dir-popover: read folded, popping"
            );
            if siblings.is_empty() {
                return;
            }
            pb.build_dir_popover(&anchor, &dir, &current, x, y, &siblings);
        });
    }

    fn build_dir_popover(
        &self,
        anchor: &gtk4::Widget,
        dir: &Path,
        current: &str,
        x: f64,
        y: f64,
        siblings: &[String],
    ) {
        let rows: Vec<(String, bool)> =
            siblings.iter().map(|n| (n.clone(), n == current)).collect();
        let dests: Vec<PathBuf> = siblings.iter().map(|n| dir.join(n)).collect();
        let obj_weak = self.downgrade();
        Self::present_dir_picker(
            anchor,
            x,
            y,
            "siblings",
            &rows,
            move |idx| {
                let (Some(pb), Some(dest)) = (obj_weak.upgrade(), dests.get(idx)) else {
                    return;
                };
                let cb = pb.imp().navigate_cb.borrow();
                if let Some(f) = cb.as_ref() {
                    f(dest.clone());
                }
            },
            || {},
        );
    }

    /// Row IDs are indices, so lossy labels never need to round-trip paths.
    fn present_dir_picker(
        anchor: &gtk4::Widget,
        x: f64,
        y: f64,
        kind: &'static str,
        rows: &[(String, bool)],
        on_pick: impl Fn(usize) + 'static,
        on_close: impl Fn() + 'static,
    ) {
        use crate::window::popup::list::{List, Row, RowState};
        use crate::window::popup::menu::Menu;
        tracing::debug!(kind, n = rows.len(), "path_bar: picker opened");
        let mut list = List::picker(crate::strings::PATH_PICKER_FILTER);
        for (i, (label, current)) in rows.iter().enumerate() {
            let mut row = Row::new(i.to_string(), label.as_str());
            if *current {
                row = row.state(RowState::Current);
            }
            list = list.row(row);
        }
        Menu::new(list)
            .on_activate(move |id| {
                let Ok(idx) = id.parse::<usize>() else { return };
                tracing::debug!(kind, idx, "path_bar: picker picked");
                on_pick(idx);
            })
            .on_close(on_close)
            .present(anchor, x, y);
    }

    pub(super) fn show_ghost_siblings_popover_display(&self, x: f64, y: f64) {
        let imp = self.imp();
        let ghost = imp.crumb_ghost.get().unwrap().clone();
        let dir = imp.current_path.borrow().clone();
        let current = ghost.text().to_string();
        self.show_dir_popover(ghost.upcast_ref::<gtk4::Widget>(), &dir, &current, x, y);
    }

    pub(super) fn show_ghost_siblings_popover_edit(&self, x: f64, y: f64) {
        let imp = self.imp();
        let ghost = imp.ghost_label.get().unwrap().clone();
        let completion = self.completion();
        let completions = completion.completions();
        if completions.is_empty() {
            return;
        }
        let seg = completion.segment_start_of_typed();
        let idx = completion.selected_index();
        let rows: Vec<(String, bool)> = completions
            .iter()
            .enumerate()
            .map(|(i, full)| (full.get(seg..).unwrap_or("").to_string(), i == idx))
            .collect();
        let pick_weak = self.downgrade();
        let close_weak = self.downgrade();
        Self::present_dir_picker(
            ghost.upcast_ref::<gtk4::Widget>(),
            x,
            y,
            "completions",
            &rows,
            move |i| {
                let Some(pb) = pick_weak.upgrade() else {
                    return;
                };
                let completion = pb.completion();
                completion.select(i);
                completion.accept();
            },
            move || {
                let Some(pb) = close_weak.upgrade() else {
                    return;
                };
                if !pb.is_editing() {
                    return;
                }
                let entry = pb.imp().entry.get().unwrap();
                entry.grab_focus();
                entry.set_position(-1);
            },
        );
    }

    fn update_crumb_ghost_label(&self) {
        let imp = self.imp();
        let ghost = imp.crumb_ghost.get().unwrap();
        let completions = imp.crumb_completions.borrow();
        if completions.is_empty() {
            ghost.set_text("");
        } else {
            ghost.set_text(&completions[imp.crumb_idx.get()]);
        }
    }

    pub fn exit_edit_mode(&self) {
        let imp = self.imp();
        self.completion().clear();
        imp.stack.get().unwrap().set_visible_child_name("crumbs");
        self.fire_edit_changed(false);
    }

    fn commit_edit(&self, text: String) -> bool {
        self.exit_edit_mode();
        let text = if text.starts_with("file://") {
            if let Some(p) = crate::transfer_data::file_uri_to_path(&text) {
                p.to_string_lossy().into_owned()
            } else {
                tracing::debug!(uri = %text, "path_bar: commit: not a local file:// path");
                if let Some(win) = self.root().and_downcast::<crate::window::DrakeWindow>() {
                    win.show_status_message(
                        &crate::strings::msg_navigate_bad_file_uri(&text),
                        tracing::Level::WARN,
                    );
                }
                return false;
            }
        } else {
            text
        };
        let text = imp::expand_tilde(commit_text(&text));
        if text.is_empty() {
            tracing::debug!("path_bar: commit: empty line, nothing to navigate to");
            return false;
        }
        tracing::debug!(%text, "path_bar: commit: navigate");
        let cb = self.imp().navigate_cb.borrow();
        if let Some(f) = cb.as_ref() {
            f(PathBuf::from(text));
        }
        true
    }

    fn rebuild_crumbs(&self, path: &Path) {
        let strip = self.imp().crumbs_box.get().unwrap();
        let ghost = self.imp().crumb_ghost.get().unwrap();
        let mut crumbs = Vec::new();

        let mut acc = PathBuf::new();
        let components: Vec<(String, PathBuf)> = path
            .components()
            .enumerate()
            .map(|(i, comp)| {
                acc.push(comp);
                let label = if i == 0 {
                    "/".to_string()
                } else {
                    comp.as_os_str().to_string_lossy().to_string()
                };
                (label, acc.clone())
            })
            .collect();

        let n = components.len();
        for (i, (label, target)) in components.into_iter().enumerate() {
            let btn = gtk4::Button::with_label(&label);
            btn.set_focusable(false);
            btn.add_css_class("path-btn");
            if i + 1 == n {
                btn.add_css_class("path-btn-current");
            }

            let obj_weak = self.downgrade();
            let target_for_click = target.clone();
            btn.connect_clicked(move |_| {
                let t = target_for_click.clone();
                if let Some(pb) = obj_weak.upgrade() {
                    let cb = pb.imp().navigate_cb.borrow();
                    if let Some(f) = cb.as_ref() {
                        f(t);
                    }
                }
            });

            {
                let middle = gtk4::GestureClick::new();
                middle.set_button(2);
                let obj_weak = self.downgrade();
                let target = target.clone();
                middle.connect_released(move |gesture, _, _, _| {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    let Some(pb) = obj_weak.upgrade() else { return };
                    let cb = pb.imp().open_tab_cb.borrow();
                    if let Some(f) = cb.as_ref() {
                        f(target.clone());
                    }
                });
                btn.add_controller(middle);
            }

            if target.parent().is_some() {
                let right = gtk4::GestureClick::new();
                right.set_button(3);
                let obj_weak = self.downgrade();
                let target = target.clone();
                right.connect_pressed(move |gesture, _, x, y| {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    let Some(pb) = obj_weak.upgrade() else { return };
                    let Some(btn) = gesture.widget() else { return };
                    pb.show_siblings_popover(btn.upcast_ref::<gtk4::Widget>(), &target, x, y);
                });
                btn.add_controller(right);
            }

            {
                let drop = gtk4::DropTarget::new(
                    gtk4::gdk::FileList::static_type(),
                    gtk4::gdk::DragAction::COPY | gtk4::gdk::DragAction::MOVE,
                );
                drop.connect_enter(|t, _, _| {
                    if let Some(w) = t.widget() {
                        w.add_css_class("drop-hover");
                    }
                    crate::window::views::drop_action(t)
                });
                drop.connect_motion(|t, _, _| crate::window::views::drop_action(t));
                drop.connect_leave(|t| {
                    if let Some(w) = t.widget() {
                        w.remove_css_class("drop-hover");
                    }
                });
                let dest = target.clone();
                drop.connect_drop(move |t, value, _, _| {
                    if let Some(w) = t.widget() {
                        w.remove_css_class("drop-hover");
                    }
                    let Some((paths, is_move)) = crate::window::views::drop_paths(t, value) else {
                        return false;
                    };
                    let Some(win) = t
                        .widget()
                        .and_then(|w| w.root())
                        .and_then(|r| r.downcast::<crate::window::DrakeWindow>().ok())
                    else {
                        return false;
                    };
                    win.drop_files_to(paths, dest.clone(), is_move)
                });
                btn.add_controller(drop);
            }

            let sep = (i > 0 && i + 1 < n).then(|| {
                let sep = gtk4::Label::new(Some("/"));
                sep.add_css_class("path-sep");
                sep
            });
            crumbs.push(crumb_strip::Crumb {
                button: btn,
                sep,
                label,
                target,
            });
        }

        let sep = gtk4::Label::new(Some("/"));
        sep.add_css_class("path-sep");
        ghost.set_margin_start(20);
        strip.set_crumbs(crumbs, vec![sep.upcast(), ghost.clone().upcast()]);
    }
}
