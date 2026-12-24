pub mod adapters;
pub mod config;
pub mod core;
pub mod db;
pub use drake_fsio::headless;
pub mod navigation;
pub mod ops;
#[cfg(test)]
mod scratch;
pub mod session;
pub mod strings;

pub use drake_core::{log, perf, SCHEDULER, TOKIO};

pub mod version {
    pub use drake_core::version::*;
    pub use drake_fsio::HELPER_ABI;
}
#[allow(dead_code)]
pub mod tuning {
    include!(concat!(env!("OUT_DIR"), "/tuning.rs"));
}

#[cfg(feature = "git")]
pub mod git;

#[cfg(feature = "gui")]
pub mod app;
#[cfg(feature = "gui")]
pub mod clipboard_sys;
#[cfg(feature = "gui")]
pub mod model;
#[cfg(feature = "gui")]
pub mod theme;
#[cfg(feature = "gui")]
pub mod transfer_data;
#[cfg(feature = "gui")]
pub mod window;

/// `/proc/self/exe` remains executable if installation replaces the on-disk binary.
pub use drake_fsio::{helper_exe, write_lock, WRITE_LOCK};

pub static NEXT_WINDOW_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
