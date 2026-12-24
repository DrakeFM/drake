use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShelfAfter {
    Clear,
    Keep,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    Copy,
    Move,
    Trash,
    Delete,
    Mutate,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    #[default]
    KeepBoth,
    Overwrite,
    Skip,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ViewKind {
    Detail,
    Thumb,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UniqueCreateKind {
    Folder,
    File,
    Symlink { target: PathBuf },
    Hardlink { target: PathBuf },
    Bytes { bytes: Vec<u8> },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    Trash {
        paths: Vec<PathBuf>,
    },
    TrashExpecting {
        operands: Vec<(PathBuf, Option<(u64, u64)>)>,
    },
    Copy {
        sources: Vec<PathBuf>,
        destination: PathBuf,
        #[serde(default)]
        conflict: ConflictPolicy,
        #[serde(default)]
        shelf: Option<ShelfAfter>,
    },
    Move {
        sources: Vec<PathBuf>,
        destination: PathBuf,
        #[serde(default)]
        conflict: ConflictPolicy,
        #[serde(default)]
        shelf: Option<ShelfAfter>,
    },
    Rename {
        path: PathBuf,
        new_name: String,
    },
    Mkdir {
        path: PathBuf,
    },
    Touch {
        path: PathBuf,
    },
    Symlink {
        target: PathBuf,
        link_path: PathBuf,
    },
    Hardlink {
        target: PathBuf,
        link_path: PathBuf,
    },
    CreateUnique {
        dir: PathBuf,
        stem: String,
        kind: UniqueCreateKind,
    },
    /// The symbolic link `link_path` → `old_target` becomes `new_link_path`
    /// → `new_target`, in the same folder, as one undoable step.
    /// `old_target` is the target the request was made against; a link that
    /// changed since is refused.
    EditLink {
        window_id: u32,
        link_path: PathBuf,
        old_target: PathBuf,
        new_link_path: PathBuf,
        new_target: PathBuf,
    },

    Delete {
        paths: Vec<PathBuf>,
    },

    ClipCut {
        window_id: u32,
        paths: Vec<PathBuf>,
    },
    ClipCopy {
        window_id: u32,
        paths: Vec<PathBuf>,
    },
    Paste {
        window_id: u32,
        destination: PathBuf,
    },
    ClearClipboard {
        window_id: u32,
    },
    PasteBytes {
        window_id: u32,
        path: PathBuf,
        bytes: Vec<u8>,
    },

    ShelfAdd {
        window_id: u32,
        paths: Vec<PathBuf>,
    },
    ShelfRemove {
        window_id: u32,
        paths: Vec<PathBuf>,
    },
    ShelfClear {
        window_id: u32,
    },
    ShelfSync {
        window_id: u32,
        paths: Vec<PathBuf>,
    },

    Navigate {
        window_id: u32,
        path: PathBuf,
        #[serde(default)]
        already_resolved: bool,
        /// The tab the command acts on; without one, the focused pane's
        /// active tab. A tab that is not open fails the command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u64>,
    },
    SetView {
        window_id: u32,
        kind: ViewKind,
        /// The tab the command acts on; without one, the focused pane's
        /// active tab. A tab that is not open fails the command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u64>,
    },
    SetFlatView {
        window_id: u32,
        on: bool,
        /// The tab the command acts on; without one, the focused pane's
        /// active tab. A tab that is not open fails the command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u64>,
    },
    FocusFile {
        window_id: u32,
        path: PathBuf,
        /// The tab the command acts on; without one, the focused pane's
        /// active tab. A tab that is not open fails the command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u64>,
    },
    SetSelection {
        window_id: u32,
        paths: Vec<PathBuf>,
        /// The tab the command acts on; without one, the focused pane's
        /// active tab. A tab that is not open fails the command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u64>,
    },
    Refresh {
        window_id: u32,
        /// The tab the command acts on; without one, the focused pane's
        /// active tab. A tab that is not open fails the command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u64>,
    },

    OpenWindow {
        path: Option<PathBuf>,
    },
    CloseWindow {
        window_id: u32,
    },

    Action {
        window_id: u32,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        character: Option<char>,
        /// The tab the command acts on; without one, the focused pane's
        /// active tab. A tab that is not open fails the command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u64>,
    },

    ModeTransition {
        window_id: u32,
        action: String,
    },

    CancelJob {
        window_id: u32,
        id: Uuid,
    },
    ListJobs {
        window_id: u32,
    },

    Undo {
        window_id: u32,
    },
    Redo {
        window_id: u32,
    },

    Snapshot {
        window_id: u32,
        /// The tab the command acts on; without one, the focused pane's
        /// active tab. A tab that is not open fails the command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u64>,
    },
    /// Makes `tab` the active tab of the pane that holds it and that pane
    /// the focused pane, with keyboard focus in its file list. A tab that
    /// is not open fails the command.
    ShowTab {
        window_id: u32,
        tab: u64,
    },
    /// Opens the folder `path` (absolute) in a new tab right of the active
    /// tab of `pane`, by default the focused pane, showing a hidden
    /// secondary first as `Ctrl+P` would. With `activate` the tab becomes
    /// its pane's active tab and that pane the focused pane. Answers
    /// [`CommandResult::TabId`].
    OpenTab {
        window_id: u32,
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane: Option<crate::state::PaneRole>,
        #[serde(default = "activate_by_default")]
        activate: bool,
        /// A file in `path` the new tab selects and puts its cursor on once
        /// listed, as a revealed file is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        select: Option<PathBuf>,
        /// An XDG activation token: the window presents itself with it, so
        /// the compositor may raise it for the program that asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activation_token: Option<String>,
    },
    UndoHistory {
        window_id: u32,
    },
}

impl Command {
    /// The window the command addresses; `None` for commands that address
    /// no window (file operations, opening a window).
    pub fn window_id(&self) -> Option<u32> {
        match self {
            Self::ClipCut { window_id, .. }
            | Self::ClipCopy { window_id, .. }
            | Self::Paste { window_id, .. }
            | Self::ClearClipboard { window_id, .. }
            | Self::PasteBytes { window_id, .. }
            | Self::ShelfAdd { window_id, .. }
            | Self::ShelfRemove { window_id, .. }
            | Self::ShelfClear { window_id, .. }
            | Self::ShelfSync { window_id, .. }
            | Self::Navigate { window_id, .. }
            | Self::SetView { window_id, .. }
            | Self::SetFlatView { window_id, .. }
            | Self::FocusFile { window_id, .. }
            | Self::SetSelection { window_id, .. }
            | Self::Refresh { window_id, .. }
            | Self::ModeTransition { window_id, .. }
            | Self::CancelJob { window_id, .. }
            | Self::ListJobs { window_id, .. }
            | Self::Undo { window_id, .. }
            | Self::Redo { window_id, .. }
            | Self::Snapshot { window_id, .. }
            | Self::ShowTab { window_id, .. }
            | Self::OpenTab { window_id, .. }
            | Self::UndoHistory { window_id, .. }
            | Self::EditLink { window_id, .. }
            | Self::CloseWindow { window_id }
            | Self::Action { window_id, .. } => Some(*window_id),
            Self::Trash { .. }
            | Self::TrashExpecting { .. }
            | Self::Copy { .. }
            | Self::Move { .. }
            | Self::Rename { .. }
            | Self::Mkdir { .. }
            | Self::Touch { .. }
            | Self::Symlink { .. }
            | Self::Hardlink { .. }
            | Self::CreateUnique { .. }
            | Self::Delete { .. }
            | Self::OpenWindow { .. } => None,
        }
    }

    /// The tab the command names; `None` for a command that names none,
    /// which acts on the focused pane's active tab when it acts on a tab.
    pub fn tab(&self) -> Option<u64> {
        match self {
            Self::Navigate { tab, .. }
            | Self::SetView { tab, .. }
            | Self::SetFlatView { tab, .. }
            | Self::FocusFile { tab, .. }
            | Self::SetSelection { tab, .. }
            | Self::Refresh { tab, .. }
            | Self::Action { tab, .. }
            | Self::Snapshot { tab, .. } => *tab,
            Self::ShowTab { tab, .. } => Some(*tab),
            _ => None,
        }
    }

    /// Point the command at window `id` wherever it names a window — the
    /// daemon's translation from its public id to the window's local id.
    /// Commands without a window field are unchanged.
    pub fn set_window_id(&mut self, id: u32) {
        match self {
            Self::ClipCut { window_id, .. }
            | Self::ClipCopy { window_id, .. }
            | Self::Paste { window_id, .. }
            | Self::ClearClipboard { window_id, .. }
            | Self::PasteBytes { window_id, .. }
            | Self::ShelfAdd { window_id, .. }
            | Self::ShelfRemove { window_id, .. }
            | Self::ShelfClear { window_id, .. }
            | Self::ShelfSync { window_id, .. }
            | Self::Navigate { window_id, .. }
            | Self::SetView { window_id, .. }
            | Self::SetFlatView { window_id, .. }
            | Self::FocusFile { window_id, .. }
            | Self::SetSelection { window_id, .. }
            | Self::Refresh { window_id, .. }
            | Self::ModeTransition { window_id, .. }
            | Self::CancelJob { window_id, .. }
            | Self::ListJobs { window_id, .. }
            | Self::Undo { window_id, .. }
            | Self::Redo { window_id, .. }
            | Self::Snapshot { window_id, .. }
            | Self::ShowTab { window_id, .. }
            | Self::OpenTab { window_id, .. }
            | Self::UndoHistory { window_id, .. }
            | Self::EditLink { window_id, .. }
            | Self::CloseWindow { window_id }
            | Self::Action { window_id, .. } => *window_id = id,
            Self::Trash { .. }
            | Self::TrashExpecting { .. }
            | Self::Copy { .. }
            | Self::Move { .. }
            | Self::Rename { .. }
            | Self::Mkdir { .. }
            | Self::Touch { .. }
            | Self::Symlink { .. }
            | Self::Hardlink { .. }
            | Self::CreateUnique { .. }
            | Self::Delete { .. }
            | Self::OpenWindow { .. } => {}
        }
    }
}

fn activate_by_default() -> bool {
    true
}

/// Internally tagged enums require struct variants.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum CommandResult {
    Ok,
    JobStarted {
        id: Uuid,
    },
    WindowId {
        id: u32,
    },
    /// The id of a tab the command opened.
    TabId {
        id: u64,
    },
    State {
        snapshot: crate::state::StateView,
    },
    Text {
        text: String,
    },
    Cancelled,
    Error {
        message: String,
    },
}

impl CommandResult {
    pub fn error(message: impl Into<String>) -> Self {
        CommandResult::Error {
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_window_id_points_every_window_command_at_the_target() {
        let mut close = Command::CloseWindow {
            window_id: 4_000_000_000,
        };
        close.set_window_id(3);
        assert_eq!(close.window_id(), Some(3));

        let mut action = Command::Action {
            window_id: 9,
            action: "view.mode".into(),
            character: None,
            tab: None,
        };
        action.set_window_id(3);
        assert_eq!(action.window_id(), Some(3));

        let mut undo = Command::Undo { window_id: 1 };
        assert_eq!(undo.window_id(), Some(1));
        undo.set_window_id(3);
        assert_eq!(undo.window_id(), Some(3));
    }

    #[test]
    fn window_commands_refuse_a_missing_window_id() {
        for json in [
            r#"{"op":"undo"}"#,
            r#"{"op":"undo","window_id":null}"#,
            r#"{"op":"navigate","path":"/tmp"}"#,
            r#"{"op":"snapshot","window_id":null}"#,
        ] {
            assert!(
                serde_json::from_str::<Command>(json).is_err(),
                "{json} parsed without a window id"
            );
        }
        let undo: Command = serde_json::from_str(r#"{"op":"undo","window_id":2}"#).unwrap();
        assert_eq!(undo.window_id(), Some(2));
    }

    #[test]
    fn a_tab_is_optional_and_kept_through_the_window_rewrite() {
        let plain: Command =
            serde_json::from_str(r#"{"op":"navigate","window_id":2,"path":"/x"}"#).unwrap();
        assert_eq!(plain.tab(), None);
        let mut named: Command =
            serde_json::from_str(r#"{"op":"set_view","window_id":2,"kind":"thumb","tab":17}"#)
                .unwrap();
        named.set_window_id(5);
        assert_eq!((named.window_id(), named.tab()), (Some(5), Some(17)));
        let json = serde_json::to_string(&named).unwrap();
        assert!(json.contains(r#""tab":17"#), "{json}");
        let unnamed = serde_json::to_string(&Command::Snapshot {
            window_id: 2,
            tab: None,
        })
        .unwrap();
        assert!(!unnamed.contains("tab"), "{unnamed}");
    }

    #[test]
    fn a_tab_that_is_no_id_is_refused() {
        for json in [
            r#"{"op":"refresh","window_id":2,"tab":-1}"#,
            r#"{"op":"refresh","window_id":2,"tab":"3"}"#,
            r#"{"op":"refresh","window_id":2,"tab":1.5}"#,
        ] {
            assert!(
                serde_json::from_str::<Command>(json).is_err(),
                "{json} parsed"
            );
        }
    }

    #[test]
    fn show_tab_needs_its_tab_and_open_tab_its_folder() {
        for json in [
            r#"{"op":"show_tab","window_id":2}"#,
            r#"{"op":"show_tab","window_id":2,"tab":null}"#,
            r#"{"op":"open_tab","window_id":2}"#,
            r#"{"op":"open_tab","window_id":2,"path":"/x","pane":"left"}"#,
        ] {
            assert!(
                serde_json::from_str::<Command>(json).is_err(),
                "{json} parsed"
            );
        }
        let mut show: Command =
            serde_json::from_str(r#"{"op":"show_tab","window_id":2,"tab":17}"#).unwrap();
        show.set_window_id(5);
        assert_eq!((show.window_id(), show.tab()), (Some(5), Some(17)));
        let open: Command =
            serde_json::from_str(r#"{"op":"open_tab","window_id":2,"path":"/x"}"#).unwrap();
        assert!(
            matches!(
                open,
                Command::OpenTab {
                    pane: None,
                    activate: true,
                    ..
                }
            ),
            "{open:?}"
        );
        assert_eq!(open.tab(), None, "open_tab names a pane, not a tab");
        let open: Command = serde_json::from_str(
            r#"{"op":"open_tab","window_id":2,"path":"/x","pane":"secondary","activate":false}"#,
        )
        .unwrap();
        assert!(
            matches!(
                open,
                Command::OpenTab {
                    pane: Some(crate::state::PaneRole::Secondary),
                    activate: false,
                    ..
                }
            ),
            "{open:?}"
        );
        let opened = serde_json::to_string(&CommandResult::TabId { id: 9 }).unwrap();
        assert_eq!(opened, r#"{"result":"tab_id","id":9}"#);
    }

    #[test]
    fn commands_without_a_window_stay_without_one() {
        let mut trash = Command::Trash {
            paths: vec![PathBuf::from("/x")],
        };
        trash.set_window_id(3);
        assert_eq!(trash.window_id(), None);
        let mut open = Command::OpenWindow { path: None };
        open.set_window_id(3);
        assert_eq!(open.window_id(), None);
    }
}
