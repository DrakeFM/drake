pub mod dir_model;
pub mod file_entry;
pub mod file_info;
pub mod sort;
pub mod stat_entry;
// The helpers live GTK-free in `headless` so drake-fsio shares them; model code names them here.
pub use crate::headless::{access, stat_helper, walk_helper};

pub use dir_model::DirModel;
pub use file_entry::FileEntry;

/// Whose metadata request a row's stat or info extraction is: one list of
/// one window. Two lists showing the same folder each get their rows filled,
/// and one list moving on cancels only its own requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ListOwner {
    pub window: u32,
    pub list: u64,
}

pub mod sorted;

/// GIO list positions and counts are `u32`; a longer list saturates instead of wrapping.
pub(crate) fn row_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
