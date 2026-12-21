pub mod headless;
pub mod ops;
#[cfg(test)]
mod scratch;
pub mod write_lock;

// Generated from tuning.toml; literals are emitted as written there.
#[allow(dead_code)]
pub mod tuning {
    include!(concat!(env!("OUT_DIR"), "/tuning.rs"));
}

pub const HELPER_ABI: &str = env!("DRAKE_HELPER_ABI");

pub fn helper_exe() -> std::path::PathBuf {
    std::path::PathBuf::from("/proc/self/exe")
}

pub static WRITE_LOCK: std::sync::LazyLock<write_lock::WriteLock> =
    std::sync::LazyLock::new(write_lock::WriteLock::new);
