use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::command::ViewKind;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct StateView {
    pub window_id: u32,
    pub cwd: PathBuf,
    pub view: ViewKind,
    #[serde(default)]
    pub flat: bool,
    pub selection: Vec<PathBuf>,
    pub undo_depth: usize,
    pub clipboard: Option<ClipboardView>,
    #[serde(default)]
    pub shelf: Vec<PathBuf>,
    #[serde(default)]
    pub mode: String,
    /// The tab `cwd`, `view`, `flat` and `selection` describe: the tab the
    /// snapshot was asked for, else the focused pane's active tab.
    #[serde(default)]
    pub tab: u64,
    /// The pane the window's shared parts (header, sidebar, preview) work
    /// for; its active tab is what a command without a tab acts on.
    #[serde(default)]
    pub focused_pane: PaneRole,
    /// The shown panes, primary first, each with its tabs in strip order.
    #[serde(default)]
    pub panes: Vec<PaneView>,
}

/// A pane of a window: the primary on the left, always shown, or the
/// secondary on the right, shown while the window is split.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum PaneRole {
    #[default]
    Primary,
    Secondary,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PaneView {
    pub role: PaneRole,
    /// The tab the pane shows.
    pub active_tab: u64,
    pub tabs: Vec<TabInfo>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct TabInfo {
    pub id: u64,
    /// The folder the tab lists or is on its way to.
    pub cwd: PathBuf,
    /// The pane the tab belongs to; while the secondary is hidden, its tabs
    /// sit in the primary and keep this.
    pub home: PaneRole,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ClipKind {
    Copy,
    Cut,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ClipboardView {
    pub kind: ClipKind,
    pub paths: Vec<PathBuf>,
}
