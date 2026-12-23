//! Tabs addressed from outside the window: a command over the window socket
//! may name a tab by id. A named tab must be open in this window; a closed
//! or unknown id fails the command and never falls back to another tab.
//!
//! `focus_file` and `set_selection` from outside change what the window
//! shows, the tab's cursor and marks, and then the core's mirror of them.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4::prelude::{ListModelExt, SelectionModelExt};
use gtk4::subclass::prelude::ObjectSubclassIsExt;

use super::pane::{PaneRole, Place, Tab};
use super::DrakeWindow;
use crate::core::state::{PaneRole as WireRole, PaneView, TabInfo};
use crate::core::{Command, CommandResult};
use crate::strings;

fn wire_role(role: PaneRole) -> WireRole {
    match role {
        PaneRole::Primary => WireRole::Primary,
        PaneRole::Secondary => WireRole::Secondary,
    }
}

/// Whether the named action acts on one tab, so a command may name the tab
/// instead of the focused pane's active tab. Every other action acts where
/// keyboard focus is and takes no tab.
pub(crate) fn action_takes_tab(action: &str) -> bool {
    matches!(
        action,
        "tab.close" | "tab.duplicate" | "tab.close-others" | "tab.move-left" | "tab.move-right"
    )
}

/// The rows of `paths` in a listing, in their order; otherwise the first
/// path that has no row.
pub(crate) fn listed_rows(
    paths: &[PathBuf],
    row_of: impl Fn(&Path) -> Option<u32>,
) -> Result<Vec<u32>, &Path> {
    paths
        .iter()
        .map(|path| row_of(path).ok_or(path.as_path()))
        .collect()
}

impl DrakeWindow {
    /// Runs `f` acting on the tab `tab` names, else on the tab code acts on
    /// (the focused pane's active tab outside a tab-bound handler). A named
    /// tab that is not open fails the command and `f` does not run.
    pub(crate) fn on_addressed_tab(
        &self,
        tab: Option<u64>,
        f: impl FnOnce() -> CommandResult,
    ) -> CommandResult {
        match tab {
            Some(id) => match self.addressed_tab(id) {
                Ok(tab) => self.with_tab(&tab, f),
                Err(refused) => CommandResult::error(refused),
            },
            None => f(),
        }
    }

    /// `focus_file` from outside: the acting tab's cursor goes to `path`,
    /// which must be listed there; with marks as targets (Shallow Drake) the
    /// marks follow it. Like a late landing it takes keyboard focus into the
    /// file view only while focus is free, else it moves the cursor only.
    pub(crate) fn adapter_focus_file(&self, path: &Path) -> CommandResult {
        let tab = self.imp().tab().id.raw();
        let Some(row) = self.index_of_path(path) else {
            tracing::debug!(target: "drake::selection", tab, path = %path.display(),
                "sel/adapter: focus_file refused, the path is not listed in the tab");
            return CommandResult::error(strings::msg_not_listed(path));
        };
        let target_marks = self.mode_policy().target_marks;
        if target_marks {
            self.select_and_scroll_to(path);
            self.user_changed_marks("adapter focus_file");
        }
        let take_focus = self.imp().acting_is_visible() && self.focus_still_free(None);
        if take_focus {
            self.focus_active_view(row);
        } else {
            self.focus_row_at_index(row);
        }
        self.user_placed_cursor();
        tracing::debug!(target: "drake::selection", tab, row, path = %path.display(), take_focus,
            target_marks, "sel/adapter: cursor placed by focus_file over the window socket");
        self.dispatch_acting(Command::FocusFile {
            window_id: self.window_id(),
            path: path.to_path_buf(),
            tab: None,
        })
    }

    /// `set_selection` from outside: the acting tab's marks become exactly
    /// `paths`, which must all be listed there; one that is not changes
    /// nothing. The cursor stays.
    pub(crate) fn adapter_set_selection(&self, paths: &[PathBuf]) -> CommandResult {
        let tab = self.imp().tab().id.raw();
        let rows = match listed_rows(paths, |path| self.index_of_path(path)) {
            Ok(rows) => rows,
            Err(missing) => {
                tracing::debug!(target: "drake::selection", tab, path = %missing.display(),
                    "sel/adapter: set_selection refused, a path is not listed in the tab");
                return CommandResult::error(strings::msg_not_listed(missing));
            }
        };
        let selection = self.imp().tab().selection.borrow().clone();
        match selection {
            Some(selection) => {
                let marks = gtk4::Bitset::new_empty();
                for &row in &rows {
                    marks.add(row);
                }
                selection.set_selection(&marks, &gtk4::Bitset::new_range(0, selection.n_items()));
            }
            None if rows.is_empty() => {}
            None => {
                tracing::warn!(target: "drake::selection", tab, marks = rows.len(),
                    "sel/adapter: listed rows without a selection model; set_selection refused");
                let first = paths.first().map_or(Path::new(""), PathBuf::as_path);
                return CommandResult::error(strings::msg_not_listed(first));
            }
        }
        self.recursive_marks_replaced("adapter set_selection");
        self.user_changed_marks("adapter set_selection");
        tracing::debug!(target: "drake::selection", tab, marks = rows.len(),
            "sel/adapter: marks replaced by set_selection over the window socket");
        self.dispatch_acting(Command::SetSelection {
            window_id: self.window_id(),
            paths: self.selected_paths(),
            tab: None,
        })
    }

    /// The open tab of this window that `id` names; otherwise the message
    /// that the tab is closed, or that the window has no such tab.
    pub(crate) fn addressed_tab(&self, id: u64) -> Result<Rc<Tab>, String> {
        let found = self
            .imp()
            .panes
            .borrow()
            .all_tabs()
            .into_iter()
            .find(|t| t.id.raw() == id && t.open.get());
        found.ok_or_else(|| {
            let closed = self.core().borrow().tab_was_closed(id);
            tracing::debug!(tab = id, closed, "tab: addressed tab not open, refused");
            if closed {
                strings::msg_tab_closed(id)
            } else {
                strings::msg_tab_unknown(id)
            }
        })
    }

    /// The window's state with `tab`'s view, its panes and their tabs.
    pub(crate) fn state_view(&self, tab: &Rc<Tab>) -> CommandResult {
        let core = self.core();
        let core = core.borrow();
        let Some(mut snapshot) = core.snapshot_of(tab.id.raw()) else {
            return CommandResult::error(strings::msg_tab_closed(tab.id.raw()));
        };
        let panes = self.imp().panes.borrow();
        snapshot.focused_pane = wire_role(panes.focused_role());
        snapshot.panes = panes
            .all()
            .iter()
            .map(|pane| PaneView {
                role: wire_role(pane.role),
                active_tab: pane.active().id.raw(),
                tabs: pane
                    .tabs()
                    .iter()
                    .map(|t| TabInfo {
                        id: t.id.raw(),
                        cwd: core.tab_cwd(t.id.raw()).unwrap_or_default(),
                        home: wire_role(t.home.get()),
                    })
                    .collect(),
            })
            .collect();
        CommandResult::State { snapshot }
    }

    /// Runs a tab action of [`action_takes_tab`] on `tab`, in the pane that
    /// holds it. False when it does not apply (a move towards the pane the
    /// tab is in).
    pub(crate) fn run_tab_action(&self, action: &str, tab: &Rc<Tab>) -> bool {
        tracing::debug!(tab = tab.id.raw(), action, "tab: action for a named tab");
        match action {
            "tab.close" => {
                self.close_tab(tab);
                true
            }
            "tab.duplicate" => {
                self.duplicate_tab(tab);
                true
            }
            "tab.close-others" => {
                self.close_other_tabs(tab);
                true
            }
            "tab.move-left" => self.move_tab_to(tab, PaneRole::Primary, Place::AfterActive),
            "tab.move-right" => self.move_tab_to(tab, PaneRole::Secondary, Place::AfterActive),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{action_takes_tab, listed_rows};
    use std::path::{Path, PathBuf};

    #[test]
    fn only_actions_on_one_tab_take_a_tab() {
        for action in [
            "tab.close",
            "tab.duplicate",
            "tab.close-others",
            "tab.move-left",
            "tab.move-right",
        ] {
            assert!(action_takes_tab(action), "{action}");
        }
        for action in [
            "tab.new",
            "tab.reopen",
            "tab.next",
            "tab.previous",
            "tab.go-1",
            "tab.go-last",
            "pane.split",
            "focus.tabs",
            "view.hidden",
            "file.trash",
        ] {
            assert!(!action_takes_tab(action), "{action}");
        }
    }

    #[test]
    fn every_action_that_takes_a_tab_is_in_the_catalogue() {
        for action in [
            "tab.close",
            "tab.duplicate",
            "tab.close-others",
            "tab.move-left",
            "tab.move-right",
        ] {
            assert!(
                crate::core::binding::DRAKE.action(action).is_ok(),
                "{action}"
            );
        }
    }

    #[test]
    fn listed_rows_answer_every_path_or_the_first_missing_one() {
        let listing = [
            PathBuf::from("/r/a"),
            PathBuf::from("/r/b"),
            PathBuf::from("/r/c"),
        ];
        let row_of = |path: &Path| {
            listing
                .iter()
                .position(|p| p == path)
                .and_then(|i| u32::try_from(i).ok())
        };
        let paths = |names: &[&str]| -> Vec<PathBuf> {
            names
                .iter()
                .map(|n| PathBuf::from(format!("/r/{n}")))
                .collect()
        };
        assert_eq!(listed_rows(&paths(&["c", "a"]), row_of), Ok(vec![2, 0]));
        assert_eq!(
            listed_rows(&[], row_of),
            Ok(vec![]),
            "no paths clear the marks"
        );
        let asked = paths(&["a", "x", "y"]);
        assert_eq!(
            listed_rows(&asked, row_of),
            Err(Path::new("/r/x")),
            "the first unlisted path refuses the whole request"
        );
    }
}
