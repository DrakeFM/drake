//! Keep the verified inode open so installation cannot redirect later child execs.

use std::ffi::OsStr;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

pub const HELPER_NAME: &str = "drake-fsio";

/// A slow ABI check leaves helper children on the full binary.
const PIN_DEADLINE: Duration = Duration::from_secs(2);

static PINNED: OnceLock<Option<Pinned>> = OnceLock::new();

struct Pinned {
    _file: std::fs::File,
    exec: PathBuf,
}

pub fn headless_exe() -> PathBuf {
    match PINNED.get() {
        Some(Some(p)) => p.exec.clone(),
        _ => crate::helper_exe(),
    }
}

pub fn helper_path_for(exe_link: &Path) -> Option<PathBuf> {
    let bytes = exe_link.as_os_str().as_bytes();
    let bytes = bytes.strip_suffix(b" (deleted)").unwrap_or(bytes);
    let dir = Path::new(OsStr::from_bytes(bytes)).parent()?;
    (!dir.as_os_str().is_empty()).then(|| dir.join(HELPER_NAME))
}

pub fn start_pin() {
    if PINNED.get().is_some() {
        return;
    }
    let meta = drake_core::effect::EffectMeta {
        id: drake_core::SCHEDULER.next_id(),
        class: drake_core::effect::EffectClass::Read,
        priority: drake_core::effect::Priority::Background,
        deadline: Some(PIN_DEADLINE),
        label: crate::ops::messages::MSG_CHECKING_HELPER.into(),
        window: None,
    };
    drake_core::SCHEDULER.submit(meta, async {
        let pinned = match pin().await {
            Ok(p) => {
                tracing::debug!(helper = %p.exec.display(), abi = crate::HELPER_ABI, "helper: slim drake-fsio pinned");
                Some(p)
            }
            Err(reason) => {
                tracing::info!("helper: using the full drake binary for helper children: {reason}");
                None
            }
        };
        let _ = PINNED.set(pinned);
        drake_core::effect::EffectState::Done(drake_core::effect::EffectOutcome::Unit)
    });
}

async fn pin() -> Result<Pinned, String> {
    if cfg!(feature = "test-hooks") {
        // Fault-injection builds keep their children on `/proc/self/exe`, whose `main`
        // dispatches the `ops::crash_test` hooks.
        return Err("test-hooks build".into());
    }
    let link = tokio::fs::read_link("/proc/self/exe")
        .await
        .map_err(|e| format!("/proc/self/exe: {e}"))?;
    let path =
        helper_path_for(&link).ok_or_else(|| format!("no directory for {}", link.display()))?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))?
        .into_std()
        .await;
    let exec = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
    let out = tokio::process::Command::new(&exec)
        .arg("--abi")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let answer = String::from_utf8_lossy(&out.stdout);
    let answer = answer.trim();
    if !out.status.success() || answer != crate::HELPER_ABI {
        return Err(format!(
            "{} is another build (abi {answer:?}, need {})",
            path.display(),
            crate::HELPER_ABI
        ));
    }
    Ok(Pinned { _file: file, exec })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_sits_next_to_the_executable() {
        assert_eq!(
            helper_path_for(Path::new("/home/u/.local/bin/drake")),
            Some(PathBuf::from("/home/u/.local/bin/drake-fsio"))
        );
    }

    #[test]
    fn a_replaced_executable_still_names_its_directory() {
        assert_eq!(
            helper_path_for(Path::new("/home/u/.local/bin/drake (deleted)")),
            Some(PathBuf::from("/home/u/.local/bin/drake-fsio"))
        );
    }

    #[test]
    fn no_directory_no_helper() {
        assert_eq!(helper_path_for(Path::new("drake")), None);
    }

    #[test]
    fn unpinned_falls_back_to_this_executable() {
        assert_eq!(headless_exe(), crate::helper_exe());
    }
}
