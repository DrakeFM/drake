//! Tabs addressed from outside the window: a command over the window socket
//! may name a tab by id. A named tab must be open in this window; a closed
//! or unknown id fails the command and never falls back to another tab.
//!
//! `focus_file` and `set_selection` from outside change what the window
//! shows, the tab's cursor and marks, and then the core's mirror of them.
//!
//! `show_tab` and `open_tab` from outside show a tab or open one, in the
//! pane they name, under the same rules as the keys.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::{GtkWindowExt, ListModelExt, ObjectExt, SelectionModelExt};
use gtk4::subclass::prelude::ObjectSubclassIsExt;

use super::pane::{PaneRole, Place, Tab};
use super::split::SecondaryShown;
use super::DrakeWindow;
use crate::core::state::{PaneRole as WireRole, PaneView, TabInfo};
use crate::core::{Command, CommandResult};
use crate::strings;

/// What `open_tab` asks for besides its folder and pane.
#[derive(Debug, Default)]
pub(crate) struct OpenTabExtras {
    /// A file in the folder the new tab reveals once listed.
    pub select: Option<PathBuf>,
    /// An XDG activation token the window presents itself with.
    pub activation_token: Option<String>,
}

fn wire_role(role: PaneRole) -> WireRole {
    match role {
        PaneRole::Primary => WireRole::Primary,
        PaneRole::Secondary => WireRole::Secondary,
    }
}

fn local_role(role: WireRole) -> PaneRole {
    match role {
        WireRole::Primary => PaneRole::Primary,
        WireRole::Secondary => PaneRole::Secondary,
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

    /// Whether a dialog or a menu is open and holds keyboard focus: a
    /// command from outside that would move focus or change the tabs
    /// behind it is refused.
    fn popup_holds_focus(&self) -> bool {
        self.popup_open() || self.focus_in_popover()
    }

    /// `show_tab` from outside: the named tab becomes the active tab of the
    /// pane that holds it, and that pane the focused pane with keyboard
    /// focus in its file list. A tab that is not open fails, and so does
    /// the command while a dialog or menu is open: it would take focus out
    /// of it.
    pub(crate) fn adapter_show_tab(&self, id: u64) -> CommandResult {
        if self.popup_holds_focus() {
            tracing::debug!(tab = id, "tab: show_tab refused, a dialog or menu is open");
            return CommandResult::error(strings::msg_blocked_by_popup("show_tab"));
        }
        let tab = match self.addressed_tab(id) {
            Ok(tab) => tab,
            Err(refused) => return CommandResult::error(refused),
        };
        let Some(pane) = self.imp().panes.borrow().pane_of(&tab) else {
            tracing::warn!(
                tab = id,
                "tab: an open tab sits in no pane; show_tab refused"
            );
            return CommandResult::error(strings::msg_tab_unknown(id));
        };
        self.show_tab(&tab);
        self.focus_pane(pane.role);
        let focused = self.imp().panes.borrow().focused_role();
        if !Rc::ptr_eq(&pane.active(), &tab) || focused != pane.role {
            tracing::warn!(
                tab = id,
                pane = ?pane.role,
                active = pane.active().id.raw(),
                focused = ?focused,
                "tab: show_tab left another tab shown or another pane focused"
            );
        }
        tracing::debug!(tab = id, pane = ?pane.role, "tab: shown and focused by show_tab over the window socket");
        CommandResult::Ok
    }

    /// `open_tab` from outside: once a probe off the main loop says `path`
    /// is a readable folder, it opens in a new tab of `pane` (by default the
    /// pane focused now) and the reply carries the tab's id. Refused for a
    /// relative path, for anything but a readable folder and while a dialog
    /// or menu is open, when the command arrives and when the probe lands.
    pub(crate) fn adapter_open_tab(
        &self,
        path: PathBuf,
        pane: Option<WireRole>,
        activate: bool,
        extras: OpenTabExtras,
        reply: tokio::sync::oneshot::Sender<CommandResult>,
    ) {
        if self.popup_holds_focus() {
            tracing::debug!(path = %path.display(), "tab: open_tab refused, a dialog or menu is open");
            let _ = reply.send(CommandResult::error(strings::msg_blocked_by_popup(
                "open_tab",
            )));
            return;
        }
        if !path.is_absolute() {
            tracing::debug!(path = %path.display(), "tab: open_tab refused, the path is relative");
            let _ = reply.send(CommandResult::error(strings::msg_open_tab_relative(&path)));
            return;
        }
        let role = pane.map_or_else(|| self.imp().panes.borrow().focused_role(), local_role);
        tracing::debug!(path = %path.display(), pane = ?role, named = pane.is_some(), activate,
            select = ?extras.select, token = extras.activation_token.is_some(),
            "tab: open_tab requested, probing the folder");
        let (tx, rx) = async_channel::bounded::<crate::core::path::Probe>(1);
        {
            let path = path.clone();
            self.submit_effect(
                crate::core::effect::Priority::Interactive,
                crate::core::effect::EffectKind::Navigating,
                Some(crate::model::stat_helper::probe_deadline()),
                strings::msg_loading_path(&path),
                async move {
                    let probe = crate::model::stat_helper::probe_via_helper(&path).await;
                    let _ = tx.send(probe).await;
                    crate::core::effect::EffectState::Done(crate::core::effect::EffectOutcome::Unit)
                },
            );
        }
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            let probe = rx
                .recv()
                .await
                .unwrap_or(crate::core::path::Probe::HelperGone);
            let Some(win) = win.upgrade().filter(|w| !w.imp().closed.get()) else {
                let _ = reply.send(CommandResult::error("window closed"));
                return;
            };
            let result = match crate::navigation::classify_navigate(&path, probe) {
                Err(message) => {
                    tracing::debug!(path = %path.display(), ?probe, "tab: open_tab refused by the probe");
                    Err(message)
                }
                Ok(_) if win.popup_holds_focus() => {
                    tracing::debug!(path = %path.display(), "tab: open_tab refused, a dialog or menu opened meanwhile");
                    Err(strings::msg_blocked_by_popup("open_tab"))
                }
                Ok(folder) => win.open_tab_in(role, folder, activate),
            };
            if let Ok(id) = result {
                win.finish_open_tab(id, &path, extras);
            }
            let _ = reply.send(match result {
                Ok(id) => CommandResult::TabId { id },
                Err(message) => CommandResult::error(message),
            });
        });
    }

    /// What `open_tab` asks besides the folder: the file the new tab `id`
    /// reveals once `folder` is listed, and the activation token the window
    /// presents itself with.
    fn finish_open_tab(&self, id: u64, folder: &Path, extras: OpenTabExtras) {
        let OpenTabExtras {
            select,
            activation_token,
        } = extras;
        if let Some(file) = select {
            match self.addressed_tab(id) {
                Ok(tab) if file.parent() == Some(folder) => {
                    tracing::debug!(tab = id, file = %file.display(), "tab: open_tab reveals the file once listed");
                    *tab.pending_reveal.borrow_mut() =
                        Some((folder.to_path_buf(), file, tab.marks_gen.get()));
                }
                Ok(_) => {
                    tracing::warn!(tab = id, file = %file.display(), folder = %folder.display(),
                        "tab: open_tab's file to select is not in its folder; nothing selected");
                }
                Err(message) => {
                    tracing::warn!(tab = id, %message, "tab: the tab open_tab just opened is not open");
                }
            }
        }
        if let Some(token) = activation_token {
            tracing::debug!(
                tab = id,
                "tab: open_tab presents the window with the caller's activation token"
            );
            self.set_startup_id(&token);
        } else {
            tracing::debug!(
                tab = id,
                "tab: open_tab presents the window without an activation token"
            );
        }
        self.present();
    }

    /// Opens `folder` in a new tab right of the active tab of the pane of
    /// `role`. A hidden secondary is shown first, decided as for `Ctrl+P`;
    /// without tabs coming back with it, the new tab is its only tab. With
    /// `activate` the tab becomes its pane's active tab and that pane the
    /// focused pane; otherwise keyboard focus stays.
    fn open_tab_in(&self, role: PaneRole, folder: PathBuf, activate: bool) -> Result<u64, String> {
        let shown = self.imp().panes.borrow().get(role);
        let pane = if let Some(pane) = shown {
            pane
        } else {
            if !self.make_room_for_secondary("open_tab") {
                tracing::debug!(folder = %folder.display(), "tab: open_tab refused, two panes do not fit");
                return Err(strings::MSG_TOO_NARROW_FOR_TWO_PANES.to_string());
            }
            self.imp().secondary_folded.set(false);
            match self.show_secondary_with(folder.clone(), activate) {
                SecondaryShown::Refused => {
                    return Err(strings::MSG_SECONDARY_WOULD_EMPTY_PRIMARY.to_string());
                }
                SecondaryShown::Fresh(tab) => {
                    tracing::debug!(tab = tab.id.raw(), folder = %folder.display(), activate,
                        "tab: open_tab showed the secondary with the new tab");
                    return Ok(tab.id.raw());
                }
                SecondaryShown::Returned => {}
            }
            let Some(pane) = self.imp().panes.borrow().get(role) else {
                tracing::warn!(pane = ?role, "tab: the secondary was shown, yet it is not there");
                return Err(strings::MSG_SECONDARY_WOULD_EMPTY_PRIMARY.to_string());
            };
            pane
        };
        let tab = Tab::new();
        tab.home.set(pane.role);
        let at = pane.active_index() + 1;
        let tab = self.open_tab_at(&pane, at, tab, folder, None, activate);
        if activate {
            self.focus_pane(pane.role);
        }
        tracing::debug!(tab = tab.id.raw(), pane = ?pane.role, at, activate,
            "tab: opened by open_tab over the window socket");
        Ok(tab.id.raw())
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
