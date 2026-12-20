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
