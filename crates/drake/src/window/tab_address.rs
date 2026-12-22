//! Tabs addressed from outside the window: a command over the window socket
//! may name a tab by id. A named tab must be open in this window; a closed
//! or unknown id fails the command and never falls back to another tab.

use std::rc::Rc;

use gtk4::subclass::prelude::ObjectSubclassIsExt;

use super::pane::{PaneRole, Place, Tab};
use super::DrakeWindow;
use crate::core::state::{PaneRole as WireRole, PaneView, TabInfo};
use crate::core::CommandResult;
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

impl DrakeWindow {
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
    use super::action_takes_tab;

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
}
