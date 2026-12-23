use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use uuid::Uuid;

use crate::command::{JobKind, ViewKind};
use crate::state::ClipKind;

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    FolderChanged {
        window_id: u32,
        path: PathBuf,
    },

    FolderRefreshed {
        window_id: u32,
        path: PathBuf,
    },

    SelectionChanged {
        window_id: u32,
        paths: Vec<PathBuf>,
    },

    ModeChanged {
        window_id: u32,
        from: String,
        to: String,
    },

    FileOpDone {
        window_id: u32,
        op: FileOp,
        paths: Vec<PathBuf>,
        #[serde(default)]
        edit: Option<EditRef>,
        #[serde(default)]
        changes: Vec<PathChange>,
    },

    ViewChanged {
        window_id: u32,
        kind: ViewKind,
    },

    FlatViewChanged {
        window_id: u32,
        on: bool,
    },

    ClipboardChanged {
        window_id: u32,
        kind: Option<ClipKind>,
        paths: Vec<PathBuf>,
    },

    ShelfChanged {
        window_id: u32,
        paths: Vec<PathBuf>,
    },

    ShelfRestore {
        window_id: u32,
        paths: Vec<PathBuf>,
    },

    UndoMoved {
        window_id: u32,
        depth: usize,
    },

    WindowOpened {
        window_id: u32,
        cwd: PathBuf,
    },

    WindowClosed {
        window_id: u32,
    },

    JobStarted {
        window_id: u32,
        id: Uuid,
        kind: JobKind,
        sources: Vec<PathBuf>,
        destination: Option<PathBuf>,
    },

    JobProgress {
        window_id: u32,
        id: Uuid,
        bytes: u64,
        items: usize,
    },

    JobFinished {
        window_id: u32,
        id: Uuid,
        result: JobResult,
    },
}

impl Event {
    pub fn name(&self) -> &'static str {
        match self {
            Event::FolderChanged { .. } => "event-folder-changed",
            Event::FolderRefreshed { .. } => "event-folder-refreshed",
            Event::SelectionChanged { .. } => "event-selection-changed",
            Event::ModeChanged { .. } => "event-mode-changed",
            Event::FileOpDone { .. } => "event-file-op-done",
            Event::ViewChanged { .. } => "event-view-changed",
            Event::FlatViewChanged { .. } => "event-flat-view-changed",
            Event::ClipboardChanged { .. } => "event-clipboard-changed",
            Event::ShelfChanged { .. } => "event-shelf-changed",
            Event::ShelfRestore { .. } => "event-shelf-restore",
            Event::UndoMoved { .. } => "event-undo-moved",
            Event::WindowOpened { .. } => "event-window-opened",
            Event::WindowClosed { .. } => "event-window-closed",
            Event::JobStarted { .. } => "event-job-started",
            Event::JobProgress { .. } => "event-job-progress",
            Event::JobFinished { .. } => "event-job-finished",
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum JobResult {
    Ok,
    Cancelled,
    Failed {
        message: String,
        #[serde(default, skip_serializing_if = "is_false")]
        no_trash: bool,
    },
    Partial {
        trashed: usize,
        message: String,
        #[serde(default, skip_serializing_if = "is_false")]
        no_trash: bool,
    },
    /// The last window closed and draked took the running job over; it
    /// finishes there, outside this process's history.
    HandedOver,
}

impl JobResult {
    pub fn failed(message: impl Into<String>) -> Self {
        JobResult::Failed {
            message: message.into(),
            no_trash: false,
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
fn is_false(b: &bool) -> bool {
    !b
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EditRef {
    pub window_id: u32,
    pub seq: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PathChange {
    Left {
        path: PathBuf,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
    Restored {
        path: PathBuf,
        subtree_complete: bool,
    },
    Created {
        path: PathBuf,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileOp {
    Trash,
    Copy,
    Move,
    Rename,
    Mkdir,
    Delete,
    Touch,
    Symlink,
    Hardlink,
    PasteBytes,
    EditLink,
}
