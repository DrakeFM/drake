//! `key_router` resolves a key press in a region with its own binding scope to one action and
//! calls [`DrakeWindow::run_region_action`]. `native` says the chord is GTK's
//! own binding for that very action on the focused widget: then GTK still
//! does the native part (the list moves its cursor, toggles an item) and Drake
//! only adds what it always added. On any other chord — an alias, a rebinding,
//! a call by name — Drake performs the action itself, since GTK never would.

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use super::views::ViewKind;
use crate::core::binding::{Hit, DRAKE};
use crate::core::{ClipKind, Command};
use crate::model::FileEntry;

use super::DrakeWindow;

fn key_of(dir: &str) -> Option<gtk4::gdk::Key> {
    use gtk4::gdk::Key;
    Some(match dir {
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "first" => Key::Home,
        "last" => Key::End,
        "page-up" => Key::Page_Up,
        "page-down" => Key::Page_Down,
        _ => return None,
    })
}

impl DrakeWindow {
    pub(crate) fn run_region_action(&self, hit: Hit, native: bool) -> bool {
        let action = DRAKE.action_def(hit.action).name;
        let scope = DRAKE.scope_def(hit.scope).name;
        tracing::debug!(action, scope, native, "bindings: run region action");
        #[cfg(feature = "test-hooks")]
        self.imp()
            .actions_run
            .borrow_mut()
            .entry(action)
            .and_modify(|n| *n += 1)
            .or_insert(1);
        match scope {
            "file-view" => self.run_file_view_action(action, native),
            "file-view.headers" => self.run_header_action(action),
            "tab-strip" => self.run_strip_action(action),
            "preview" => self.run_preview_action(action, native),
            "sidebar" => self.run_sidebar_action(action, native),
            "header" => self.run_toolbar_action(action, native),
            "path-bar" => self.run_path_bar_action(action),
            "file-view.rename" => self.run_rename_action(action),
            "preview.find" => self.run_find_action(action),
            // binding: search.next / search.previous (search-line) — the current match, wrapping
            // binding: search.enter (search-line) — into a folder match, the line staying open
            // binding: search.back (search-line) — the empty line: back to the folder the line last entered
            // binding: recursive.enter / recursive.back (search-line) — the recursive line's roots (recursive.rs)
            // binding: search.open.file / recursive.open.file (search-line) — open a file match or hit, the line staying open
            "search-line" => match action {
                "search.next" if self.in_recursive_mode() => self.recursive_step(true),
                "search.previous" if self.in_recursive_mode() => self.recursive_step(false),
                "search.next" => self.search_step(true),
                "search.previous" => self.search_step(false),
                "search.enter" => self.search_enter_folder(),
                "search.back" | "recursive.back" => self.line_back(),
                "recursive.enter" => self.recursive_enter_folder(),
                "search.open.file" => self.search_open_file_in_place(),
                "recursive.open.file" => self.recursive_open_file_in_place(),
                _ => false,
            },
            "menu" | "menu.picker.filter" | "picker" | "picker.filter" | "popup"
            | "popup.field" | "popup.link.target" => self.run_popup_action(action),
            _ => {
                tracing::error!(
                    action,
                    scope,
                    "bindings: no region implementation for a resolved action"
                );
                false
            }
        }
    }

    fn run_path_bar_action(&self, action: &str) -> bool {
        let Some(bar) = self.imp().path_bar.borrow().clone() else {
            return false;
        };
        let completion = bar.completion();
        match action {
            // binding: confirm (path-bar) — go to the highlighted completion or the typed path
            "confirm" => {
                if !bar.commit_current() {
                    tracing::debug!("path_bar: confirm navigated nowhere, focus to the file view");
                    self.grab_active_view_focus();
                }
                true
            }
            // binding: cancel (path-bar) — back to the crumbs, focus to the file view
            "cancel" => completion.cancel(),
            // binding: completion.accept (path-bar) — take the ghost, keep editing
            "completion.accept" => {
                completion.accept();
                true
            }
            // binding: completion.accept-at-end (path-bar) — the same, only at the
            // end of the text; elsewhere the key stays caret motion
            "completion.accept-at-end" => completion.accept_at_end(),
            // binding: completion.next / completion.previous (path-bar) — cycle the ghost
            "completion.next" => {
                completion.cycle(1);
                true
            }
            "completion.previous" => {
                completion.cycle(-1);
                true
            }
            // binding: delete.segment (path-bar) — drop the trailing fragment or slash
            "delete.segment" => {
                completion.delete_segment();
                true
            }
            _ => false,
        }
    }

    fn run_rename_action(&self, action: &str) -> bool {
        let Some(cell) = self.editing_name_cell() else {
            return false;
        };
        match action {
            // binding: confirm (file-view.rename) — keep the typed name
            "confirm" => {
                cell.stop_editing(true);
                true
            }
            // binding: cancel (file-view.rename) — revert, focus back on the row
            "cancel" => {
                cell.stop_editing(false);
                true
            }
            // binding: confirm.step-up / confirm.step-down (file-view.rename) — commit,
            // then select the neighbouring item
            "confirm.step-up" | "confirm.step-down" => {
                self.commit_rename_and_step(action == "confirm.step-down");
                true
            }
            _ => false,
        }
    }

    fn enter_file_view(&self) {
        if let Some(node) = self.focused_pane_region() {
            node.enter(true);
        }
    }

    fn run_find_action(&self, action: &str) -> bool {
        #[cfg(feature = "preview-rich")]
        {
            let Some(panel) = self.imp().preview_panel.borrow().clone() else {
                return false;
            };
            match action {
                // binding: find.next / find.previous (preview.find) — step through the matches
                "find.next" => panel.find_step(true),
                "find.previous" => panel.find_step(false),
                // binding: cancel (preview.find) — close the bar, focus back where it was
                "cancel" => match panel.cancel_find() {
                    super::preview::FindCancel::NotOpen => false,
                    super::preview::FindCancel::FocusKept => true,
                    super::preview::FindCancel::FocusLost => {
                        self.enter_file_view();
                        true
                    }
                },
                _ => false,
            }
        }
        #[cfg(not(feature = "preview-rich"))]
        {
            tracing::error!(action, "bindings: preview find without a find bar");
            false
        }
    }

    fn run_toolbar_action(&self, action: &str, native: bool) -> bool {
        match action {
            // binding: focus.next / focus.previous (header) — wrap toolbar controls
            "focus.next" | "focus.previous" => {
                if let Some(root) = super::focus::owning_region(self) {
                    super::focus::step_focus_within(&root, action == "focus.previous");
                }
                true
            }
            // binding: confirm.control (header) — activate the focused control
            "confirm.control" => {
                if native {
                    return false;
                }
                if let Some(focus) = gtk4::prelude::GtkWindowExt::focus(self) {
                    focus.activate();
                }
                true
            }
            _ => false,
        }
    }

    fn run_sidebar_action(&self, action: &str, native: bool) -> bool {
        let Some(list) = self
            .imp()
            .sidebar
            .borrow()
            .as_ref()
            .map(|s| s.widget().clone())
        else {
            return false;
        };
        // The focus cycle runs from the places on into the shelf's items.
        let mut lists = vec![list.clone()];
        lists.extend(self.shelf_rows_list());
        match action {
            // binding: focus.next-group / focus.previous-group (sidebar) — list partitions, the shelf one more
            "focus.next-group" | "focus.previous-group" => {
                super::focus::step_list_partition(&lists, action == "focus.previous-group");
                true
            }
            // binding: move.up / move.down (sidebar) — wrap at the ends, through the shelf
            "move.up" | "move.down" => {
                super::focus::step_list_row(&lists, action == "move.down", native)
            }
            // binding: move.left / move.right (sidebar) — contain horizontal motion
            "move.left" | "move.right" => true,
            // binding: select.toggle (sidebar) — GTK single-selection toggle
            "select.toggle" => {
                if native {
                    return false;
                }
                list.emit_by_name::<()>("toggle-cursor-row", &[]);
                true
            }
            // binding: confirm (sidebar) — activate the focused row
            "confirm" => {
                if native {
                    return false;
                }
                if let Some(focus) = gtk4::prelude::GtkWindowExt::focus(self) {
                    focus.activate();
                }
                true
            }
            // binding: menu.context (sidebar) — favourite rows and shelf items
            "menu.context" => {
                if let Some(path) = self.focused_shelf_item() {
                    self.present_shelf_menu_at_focus(path);
                    return true;
                }
                gtk4::prelude::GtkWindowExt::focus(self)
                    .is_some_and(|f| super::sidebar::open_favorite_menu(&f))
            }
            // binding: shelf.remove / shelf.copy-here / shelf.move-here (sidebar) — the focused shelf item
            // binding: shelf.copy-all-here / shelf.move-all-here / shelf.clear (sidebar) — the whole shelf
            action if action.starts_with("shelf.") => {
                self.run_shelf_action(action, self.focused_shelf_item())
            }
            _ => false,
        }
    }

    fn run_file_view_action(&self, action: &str, native: bool) -> bool {
        let (family, dir) = action.rsplit_once('.').unwrap_or((action, ""));
        match (family, dir) {
            // binding: cancel (file-view) — type-ahead, pending cut and selection, one press
            ("cancel", "") => self.cancel_in_file_view(),
            // binding: move.* / cursor.* / select.extend.* / select.grow.* / select.shrink.* (file-view)
            ("move" | "cursor" | "select.extend" | "select.grow" | "select.shrink", _) => {
                match key_of(dir) {
                    Some(key) => {
                        let done = self.file_view_motion(family, key, native);
                        self.user_placed_cursor();
                        if family == "select.grow" || family == "select.shrink" {
                            self.keep_bulk_open();
                        }
                        done
                    }
                    None => false,
                }
            }
            // binding: search.next / search.previous (file-view) — the confirmed term's next / previous match
            ("search", "next") => self.search_step(true),
            ("search", "previous") => self.search_step(false),
            // binding: file.delete (file-view) — permanent delete, confirmed
            ("file", "delete") => {
                self.confirm_and_delete_selected();
                true
            }
            // binding: link.edit (file-view) — the link form for the symbolic link at the cursor
            ("link", "edit") => {
                if let Some(path) = self.focused_path() {
                    self.request_link_edit(path);
                }
                true
            }
            // binding: media.play-pause (file-view) — before the list's own Space
            ("media", "play-pause") => {
                super::preview::toggle_media_playback();
                self.clear_type_ahead();
                true
            }
            // binding: menu.context (file-view) — the context menu at the focused row
            ("menu", "context") => {
                self.present_context_menu_at_focus();
                true
            }
            // binding: select.toggle (file-view) — GTK's Space, or Drake's on another chord
            ("select", "toggle") => {
                self.user_placed_cursor();
                self.user_changed_marks("select.toggle");
                // Grid cells are unselectable for GTK (`thumbnail.rs`), so its
                // own Space does nothing there: Drake toggles in the grid.
                let grid = self.imp().tab().current_view.get() == ViewKind::Thumb;
                (!native || grid) && self.toggle_focused_selection()
            }
            // binding: select.all / select.none (file-view)
            ("select", "all" | "none") => {
                self.user_changed_marks(if dir == "all" {
                    "select.all"
                } else {
                    "select.none"
                });
                if native {
                    return false;
                }
                if let Some(sel) = self.imp().tab().selection.borrow().as_ref() {
                    if dir == "all" {
                        sel.select_all();
                    } else {
                        sel.unselect_all();
                    }
                }
                if dir == "none" {
                    self.recursive_marks_replaced("select.none");
                }
                true
            }
            // binding: confirm (file-view) — open the focused entry
            ("confirm", "") => {
                if native {
                    return false;
                }
                if let Some(path) = self.focused_path() {
                    self.launch_file(path);
                }
                true
            }
            // binding: focus.headers (file-view) — Tab into the column headers
            ("focus", "headers") => {
                let ops = self.imp().tab().header_ops.borrow().clone();
                if let Some(ops) = ops.filter(|o| (o.header_count)() > 0) {
                    self.imp().tab().header_return.replace(self.focused_path());
                    (ops.enter_headers)();
                }
                // No headers (thumbnails): contained as a no-op.
                true
            }
            _ => {
                tracing::error!(
                    action,
                    "bindings: file view has no implementation for a resolved action"
                );
                false
            }
        }
    }

    fn cancel_in_file_view(&self) -> bool {
        self.user_changed_marks("cancel");
        if self.search_hit_view_shown() {
            self.clear_type_ahead();
            if self.recursive_clear_marks() {
                self.imp().tab().bulk.replace(None);
                return true;
            }
            return self.recursive_leave_hit_view();
        }
        self.clear_type_ahead();
        let mut handled = self.clear_search_term();
        let is_cut = self
            .core()
            .borrow()
            .clipboard
            .as_ref()
            .is_some_and(|c| c.kind == ClipKind::Cut);
        if is_cut {
            self.dispatch(Command::ClearClipboard {
                window_id: self.window_id(),
            });
            self.imp()
                .tab()
                .dir_model
                .mark_cut(&std::collections::HashSet::new());
            handled = true;
        }
        if let Some(sel) = self.imp().tab().selection.borrow().as_ref() {
            if sel.selection().size() > 0 {
                sel.unselect_all();
                handled = true;
            }
        }
        handled
    }

    fn file_view_motion(&self, family: &str, key: gtk4::gdk::Key, native: bool) -> bool {
        use gtk4::gdk::Key;
        let thumb = self.imp().tab().current_view.get() == ViewKind::Thumb;
        let arrow = matches!(key, Key::Up | Key::Down | Key::Left | Key::Right);
        if family == "select.grow" || family == "select.shrink" {
            let grow = family == "select.grow";
            if !arrow {
                self.page_bulk_edge(key, grow);
                return true;
            }
            let downward = matches!(key, Key::Down | Key::Right);
            let step = if thumb && matches!(key, Key::Up | Key::Down) {
                self.imp()
                    .tab()
                    .thumbnail_view
                    .borrow()
                    .as_ref()
                    .map_or(1, super::views::thumbnail::ThumbnailView::columns)
            } else {
                1
            };
            self.adjust_selection_edge(grow, downward, step);
            return true;
        }
        if arrow && !thumb && matches!(key, Key::Left | Key::Right) {
            return !native;
        }
        if arrow
            && family != "select.extend"
            && self.step_from_empty_selection(key, family == "move")
        {
            return true;
        }
        let Some(target) = self.motion_target(key) else {
            return true;
        };
        match family {
            "move" => self.move_and_select(target),
            "select.extend" => self.extend_to(target),
            _ => self.focus_row_at_index(target),
        }
        true
    }

    fn toggle_focused_selection(&self) -> bool {
        let Some(path) = self.focused_path() else {
            return true;
        };
        let Some(i) = self.index_of_path(&path) else {
            return true;
        };
        if let Some(sel) = self.imp().tab().selection.borrow().as_ref() {
            if sel.is_selected(i) {
                sel.unselect_item(i);
            } else {
                sel.select_item(i, false);
            }
        }
        let entry_path = self
            .imp()
            .tab()
            .selection
            .borrow()
            .as_ref()
            .and_then(|s| s.item(i).and_downcast::<FileEntry>().map(|e| e.path()));
        self.set_anchor(entry_path, "select.toggle");
        true
    }

    fn run_preview_action(&self, action: &str, native: bool) -> bool {
        let panel = self.imp().preview_panel.borrow().clone();
        let focus = gtk4::prelude::GtkWindowExt::focus(self);
        match action {
            // binding: cancel.selection (preview) — clear the document's text selection
            #[cfg(feature = "preview-rich")]
            "cancel.selection" => {
                if let Some(panel) = panel {
                    panel.take_selection(|_| {});
                }
                true
            }
            // binding: cancel.theater (preview) — leave theater, back to the prior layout
            #[cfg(feature = "preview-rich")]
            "cancel.theater" => {
                self.set_theater_mode(false);
                true
            }
            // binding: cancel (preview) — an open find bar closes first (from a
            // control of the bar, focus back where Ctrl+F was pressed; from
            // another control, focus stays on it), then focus back to the file view
            "cancel" => {
                #[cfg(feature = "preview-rich")]
                match panel.as_ref().map_or(
                    super::preview::FindCancel::NotOpen,
                    super::preview::PreviewPanel::cancel_find,
                ) {
                    super::preview::FindCancel::NotOpen | super::preview::FindCancel::FocusLost => {
                    }
                    super::preview::FindCancel::FocusKept => return true,
                }
                self.enter_file_view();
                true
            }
            // binding: copy.selection (preview) — the document's selection, through
            // Drake's clipboard (also on WebKit's own chord: its copy is invisible
            // to clipboard managers)
            #[cfg(feature = "preview-rich")]
            "copy.selection" => {
                if let Some(panel) = panel {
                    panel.copy_selection();
                }
                true
            }
            // binding: media.play-pause (preview)
            "media.play-pause" => {
                super::preview::toggle_media_playback();
                true
            }
            // binding: media.seek.forward / media.seek.backward (preview) — the focused seek scale
            "media.seek.forward" | "media.seek.backward" => {
                if native {
                    return false;
                }
                if let Some(range) = focus.as_ref().and_then(|f| f.downcast_ref::<gtk4::Range>()) {
                    let forward = action == "media.seek.forward";
                    range.emit_move_slider(if forward {
                        gtk4::ScrollType::StepForward
                    } else {
                        gtk4::ScrollType::StepBackward
                    });
                }
                true
            }
            // binding: scroll.* (preview) — the WebView document scrolls by itself
            // on its own arrows; on any other chord Drake scrolls it
            #[cfg(feature = "preview-rich")]
            "scroll.up" | "scroll.down" | "scroll.left" | "scroll.right" => {
                if native {
                    return false;
                }
                let dir = action.rsplit_once('.').map_or("", |(_, d)| d);
                if let (Some(panel), Some(arrow)) = (panel, key_of(dir)) {
                    panel.scroll_by_arrow(arrow);
                }
                true
            }
            // binding: focus.next / focus.previous (preview) — the toolbar's Tab/arrow wrap
            "focus.next" | "focus.previous" => {
                if let Some(panel) = panel {
                    super::focus::step_focus_within(&panel.widget(), action == "focus.previous");
                }
                true
            }
            // binding: confirm.control (preview) — activate the focused button
            "confirm.control" => {
                if native {
                    return false;
                }
                if let Some(widget) = focus {
                    widget.activate();
                }
                true
            }
            _ => {
                tracing::error!(
                    action,
                    "bindings: preview has no implementation for a resolved action"
                );
                false
            }
        }
    }

    fn run_header_action(&self, action: &str) -> bool {
        let Some(ops) = self.imp().tab().header_ops.borrow().clone() else {
            return false;
        };
        match action {
            // binding: focus.next / focus.previous (file-view.headers) — wrap the headers
            "focus.next" | "focus.previous" => {
                let n = (ops.header_count)();
                if n > 0 {
                    let cur = (ops.focused_header)().unwrap_or(0);
                    let next = if action == "focus.previous" {
                        (cur + n - 1) % n
                    } else {
                        (cur + 1) % n
                    };
                    (ops.focus_header)(next);
                }
                true
            }
            // binding: confirm (file-view.headers) — sort by the focused column
            "confirm" => {
                if let Some(i) = (ops.focused_header)() {
                    (ops.sort_header)(i);
                }
                true
            }
            // binding: focus.body / cancel (file-view.headers) — back to the body
            "focus.body" | "cancel" => {
                (ops.return_to_body)();
                true
            }
            _ => {
                tracing::error!(
                    action,
                    "bindings: headers have no implementation for a resolved action"
                );
                false
            }
        }
    }
}
