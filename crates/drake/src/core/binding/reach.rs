//! What an action acts on, for the rule that keys go only to the region that
//! has focus. A pane's marks and cursor row are a target only while that
//! pane's file list has focus; from any other region a key acts on what that
//! region owns, never on the pane behind it. Every action offered
//! window-wide declares its reach here, and a test refuses one that does not,
//! so a new file operation cannot reach past the region in front of a pane.

/// Where keyboard focus is, as far as the pane-item rule asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    /// A pane's file list: a row or the empty list, no text field.
    FileList,
    /// A column title of a pane's detail view.
    ColumnHeaders,
    /// A pane's tab strip.
    TabStrip,
    /// A sidebar place that names a folder.
    SidebarFolder,
    /// A sidebar place that names no folder (the trash).
    SidebarOther,
    /// An item on the shelf.
    ShelfItem,
    /// Any text field: rename, path field, search line, find, a dialog's.
    TextField,
    /// Everything else: the header's buttons, the preview, no focus at all.
    Elsewhere,
}

/// Actions on the focused pane's marks or cursor row; `paste` targets the
/// pane's folder through the same rule. Each runs from the file list only,
/// except where [`pane_item_rule`] names a region's own meaning.
pub const PANE_ITEM_ACTIONS: &[&str] = &[
    "copy",
    "cut",
    "paste",
    "file.rename",
    "file.trash",
    "file.delete",
    "link.edit",
    "menu.context",
];

/// Window-wide actions that act on the window or on the focused pane as a
/// whole (its folder, view, history, tabs, the preview), never on its marks
/// or cursor row. `family.*` covers every action under `family.`.
pub const WINDOW_REACH: &[&str] = &[
    "history.*",
    "path-bar.edit",
    "view.*",
    "nav.*",
    "preview.*",
    "find",
    "region.*",
    "tab.*",
    "pane.split",
    "focus.tabs",
    "mode.*",
];

/// Whether `action` may run with focus at `spot`: `None` when it is no
/// pane-item action. The file list owns them all; a sidebar folder place
/// copies itself and takes a paste, a shelf item copies its own path; every
/// other spot owns none of them.
pub fn pane_item_rule(action: &str, spot: Spot) -> Option<bool> {
    if !PANE_ITEM_ACTIONS.contains(&action) {
        return None;
    }
    Some(matches!(
        (spot, action),
        (Spot::FileList, _) | (Spot::SidebarFolder, "copy" | "paste") | (Spot::ShelfItem, "copy")
    ))
}

/// Whether `action` is declared in [`WINDOW_REACH`].
pub fn window_reach(action: &str) -> bool {
    WINDOW_REACH
        .iter()
        .any(|entry| match entry.strip_suffix(".*") {
            Some(family) => action
                .strip_prefix(family)
                .is_some_and(|rest| rest.starts_with('.')),
            None => *entry == action,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::binding::{Catalogue, Kind, DRAKE};

    const SPOTS: [Spot; 8] = [
        Spot::FileList,
        Spot::ColumnHeaders,
        Spot::TabStrip,
        Spot::SidebarFolder,
        Spot::SidebarOther,
        Spot::ShelfItem,
        Spot::TextField,
        Spot::Elsewhere,
    ];

    /// Every action offered window-wide declares its reach, exactly once:
    /// a new window action without one fails here.
    #[test]
    fn every_window_action_declares_its_reach() {
        let mut missing = Vec::new();
        let mut both = Vec::new();
        for id in DRAKE.ids() {
            let def = DRAKE.action_def(id);
            if matches!(def.kind, Kind::Alias(_)) || !DRAKE.offered_at(id, Catalogue::ROOT) {
                continue;
            }
            match (
                PANE_ITEM_ACTIONS.contains(&def.name),
                window_reach(def.name),
            ) {
                (false, false) => missing.push(def.name),
                (true, true) => both.push(def.name),
                _ => {}
            }
        }
        assert!(
            missing.is_empty(),
            "window actions without a reach (PANE_ITEM_ACTIONS or WINDOW_REACH): {missing:?}"
        );
        assert!(both.is_empty(), "declared with both reaches: {both:?}");
    }

    /// The file operations (`file.*`, `link.*`) are pane-item actions in
    /// every scope they are offered in.
    #[test]
    fn every_file_operation_is_a_pane_item_action() {
        let missing: Vec<_> = DRAKE
            .ids()
            .map(|id| DRAKE.action_def(id).name)
            .filter(|name| name.starts_with("file.") || name.starts_with("link."))
            .filter(|name| !PANE_ITEM_ACTIONS.contains(name))
            .collect();
        assert!(
            missing.is_empty(),
            "file operations without a region rule: {missing:?}"
        );
    }

    /// Each pane-item action exists and is offered window-wide or in the
    /// file view, where the rule is checked.
    #[test]
    fn pane_item_actions_are_catalogue_actions() {
        let file_view = DRAKE.scope("file-view").expect("file-view scope");
        for name in PANE_ITEM_ACTIONS {
            let id = DRAKE
                .declared(name)
                .unwrap_or_else(|| panic!("{name} is no catalogue action"));
            assert!(
                DRAKE.offered_at(id, Catalogue::ROOT) || DRAKE.offered_at(id, file_view),
                "{name} is offered neither window-wide nor in the file view"
            );
        }
        for entry in WINDOW_REACH {
            let covers = DRAKE.ids().any(|id| {
                let name = DRAKE.action_def(id).name;
                match entry.strip_suffix(".*") {
                    Some(family) => name.starts_with(&format!("{family}.")),
                    None => name == *entry,
                }
            });
            assert!(covers, "WINDOW_REACH entry {entry} names no action");
            assert_eq!(
                WINDOW_REACH.iter().filter(|e| *e == entry).count(),
                1,
                "WINDOW_REACH lists {entry} twice"
            );
        }
    }

    #[test]
    fn only_the_file_list_owns_the_file_operations() {
        for action in [
            "file.rename",
            "file.trash",
            "file.delete",
            "link.edit",
            "menu.context",
            "cut",
        ] {
            for spot in SPOTS {
                assert_eq!(
                    pane_item_rule(action, spot),
                    Some(spot == Spot::FileList),
                    "{action} at {spot:?}"
                );
            }
        }
    }

    #[test]
    fn sidebar_places_and_shelf_items_keep_their_clipboard_meaning() {
        let table = [
            ("copy", Spot::SidebarFolder, true),
            ("paste", Spot::SidebarFolder, true),
            ("copy", Spot::ShelfItem, true),
            ("paste", Spot::ShelfItem, false),
            ("copy", Spot::SidebarOther, false),
            ("paste", Spot::SidebarOther, false),
            ("copy", Spot::FileList, true),
            ("paste", Spot::FileList, true),
        ];
        for (action, spot, expected) in table {
            assert_eq!(
                pane_item_rule(action, spot),
                Some(expected),
                "{action} at {spot:?}"
            );
        }
        for spot in [
            Spot::ColumnHeaders,
            Spot::TabStrip,
            Spot::TextField,
            Spot::Elsewhere,
        ] {
            for action in ["copy", "cut", "paste"] {
                assert_eq!(
                    pane_item_rule(action, spot),
                    Some(false),
                    "{action} at {spot:?}"
                );
            }
        }
    }

    #[test]
    fn other_actions_have_no_pane_item_rule() {
        for action in [
            "tab.new",
            "nav.back",
            "view.refresh",
            "history.undo",
            "shelf.remove",
        ] {
            assert_eq!(pane_item_rule(action, Spot::Elsewhere), None, "{action}");
        }
    }

    #[test]
    fn window_reach_matches_whole_family_segments() {
        assert!(window_reach("tab.new"));
        assert!(window_reach("mode.search-confirm.file"));
        assert!(window_reach("find"));
        assert!(!window_reach("finder"));
        assert!(!window_reach("tabs.new"));
        assert!(!window_reach("file.trash"));
    }
}
