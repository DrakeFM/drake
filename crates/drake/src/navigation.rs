use std::path::{Path, PathBuf};

use crate::core::path::{absolutize, probe_candidate, Probe};

pub fn resolve_for_open(candidate: Option<&Path>) -> (PathBuf, Option<String>) {
    let Some(raw) = candidate else {
        return (home_or_root().0, None);
    };
    let path = absolutize(raw);
    classify_probe(&path, probe_candidate(&path))
}

pub fn classify_probe(path: &Path, probe: Probe) -> (PathBuf, Option<String>) {
    match probe {
        Probe::DirOk => (path.to_path_buf(), None),
        Probe::DirNoPerm | Probe::NoPerm => {
            fallback_home(crate::strings::msg_open_fallback_not_readable(path))
        }
        Probe::File => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                (
                    parent.to_path_buf(),
                    Some(crate::strings::msg_open_fallback_is_file(path)),
                )
            } else {
                fallback_home(crate::strings::msg_open_fallback_file_no_parent(path))
            }
        }
        Probe::Special => fallback_home(crate::strings::msg_open_fallback_not_a_directory(path)),
        Probe::NotFound => fallback_home(crate::strings::msg_open_fallback_does_not_exist(path)),
        Probe::OtherError => fallback_home(crate::strings::msg_open_fallback_error_generic(path)),
        Probe::Timeout => fallback_home(crate::strings::msg_open_fallback_timed_out(path)),
        Probe::HelperGone => fallback_home(crate::strings::msg_open_fallback_helper_failed(path)),
    }
}

pub fn classify_navigate(path: &Path, probe: Probe) -> Result<PathBuf, String> {
    match probe {
        Probe::DirOk => Ok(path.to_path_buf()),
        Probe::DirNoPerm | Probe::NoPerm => Err(crate::strings::msg_navigate_not_readable(path)),
        Probe::File => Err(crate::strings::msg_navigate_is_file(path)),
        Probe::Special => Err(crate::strings::msg_navigate_not_a_directory(path)),
        Probe::NotFound => Err(crate::strings::msg_navigate_does_not_exist(path)),
        Probe::OtherError => Err(crate::strings::msg_navigate_error_generic(path)),
        Probe::Timeout => Err(crate::strings::msg_navigate_timed_out(path)),
        Probe::HelperGone => Err(crate::strings::msg_navigate_helper_failed(path)),
    }
}

pub fn classify_reveal(path: &Path, probe: Probe) -> Result<(PathBuf, Option<PathBuf>), String> {
    match (probe, path.parent()) {
        (Probe::File, Some(parent)) => Ok((parent.to_path_buf(), Some(path.to_path_buf()))),
        (probe, _) => classify_navigate(path, probe).map(|dir| (dir, None)),
    }
}

pub fn classify_open(path: &Path, probe: Probe) -> (PathBuf, Option<PathBuf>, Option<String>) {
    match (probe, path.parent().filter(|p| !p.as_os_str().is_empty())) {
        (Probe::File, Some(parent)) => (parent.to_path_buf(), Some(path.to_path_buf()), None),
        (probe, _) => {
            let (dir, warning) = classify_probe(path, probe);
            (dir, None, warning)
        }
    }
}

pub fn resolve_for_navigate(candidate: &Path) -> Result<PathBuf, String> {
    let candidate = absolutize(candidate);
    classify_navigate(&candidate, probe_candidate(&candidate))
}

pub fn home_candidate() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

fn home_or_root() -> (PathBuf, Option<String>) {
    home_or_root_from(std::env::var_os("HOME"))
}

/// The folder a failed open falls back to. It is not probed here: callers run on the
/// main loop, and the window's own navigation probes it like any other folder.
fn home_or_root_from(home: Option<std::ffi::OsString>) -> (PathBuf, Option<String>) {
    match home.filter(|h| !h.is_empty()) {
        Some(home) => (PathBuf::from(home), None),
        None => (
            PathBuf::from("/"),
            Some("$HOME is not set; opened / instead".into()),
        ),
    }
}

fn fallback_home(reason: String) -> (PathBuf, Option<String>) {
    let (path, home_warn) = home_or_root();
    let msg = match home_warn {
        Some(extra) => format!("{reason}\n{extra}"),
        None => reason,
    };
    (path, Some(msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_home_fallback_is_named_not_probed() {
        let unreachable = std::ffi::OsString::from("/nonexistent/drake-home");
        assert_eq!(
            home_or_root_from(Some(unreachable)),
            (PathBuf::from("/nonexistent/drake-home"), None),
            "the window's navigation reports an unreachable home"
        );
        assert_eq!(home_or_root_from(None).0, PathBuf::from("/"));
        assert_eq!(home_or_root_from(Some("".into())).0, PathBuf::from("/"));
    }

    #[test]
    fn open_reveals_a_file_and_keeps_a_dir() {
        let file = Path::new("/srv/data/notes.txt");
        assert_eq!(
            classify_open(file, Probe::File),
            (PathBuf::from("/srv/data"), Some(file.to_path_buf()), None)
        );
        let dir = Path::new("/srv/data");
        assert_eq!(
            classify_open(dir, Probe::DirOk),
            (dir.to_path_buf(), None, None)
        );
    }

    #[test]
    fn open_falls_back_with_the_reason_for_everything_else() {
        let gone = Path::new("/srv/does-not-exist");
        for probe in [
            Probe::NotFound,
            Probe::NoPerm,
            Probe::DirNoPerm,
            Probe::Special,
            Probe::OtherError,
            Probe::Timeout,
            Probe::HelperGone,
        ] {
            let (dir, reveal, warning) = classify_open(gone, probe);
            assert_ne!(dir, gone, "{probe:?} must not open the candidate");
            assert_eq!(reveal, None, "{probe:?}");
            let warning = warning.unwrap_or_else(|| panic!("{probe:?} needs a warning"));
            assert!(
                warning.contains("/srv/does-not-exist"),
                "{probe:?}: {warning}"
            );
        }
    }

    #[test]
    fn classify_dir_ok_opens_that_path() {
        let (p, warn) = classify_probe(Path::new("/some/dir"), Probe::DirOk);
        assert_eq!(p, PathBuf::from("/some/dir"));
        assert!(warn.is_none());
    }

    #[test]
    fn classify_timeout_falls_back_with_warning() {
        let (p, warn) = classify_probe(Path::new("/mnt/hung"), Probe::Timeout);
        assert_ne!(p, PathBuf::from("/mnt/hung"));
        let msg = warn.expect("timeout must produce a warning");
        assert!(msg.contains("/mnt/hung"), "warning names the path: {msg}");
        assert!(
            msg.contains("timed out"),
            "warning explains the timeout: {msg}"
        );
    }

    #[test]
    fn classify_file_opens_parent() {
        let (p, warn) = classify_probe(Path::new("/a/b/file.txt"), Probe::File);
        assert_eq!(p, PathBuf::from("/a/b"));
        assert!(warn.is_some());
    }

    #[test]
    fn classify_notfound_falls_back() {
        let (p, warn) = classify_probe(Path::new("/nope"), Probe::NotFound);
        assert_ne!(p, PathBuf::from("/nope"));
        assert!(warn.unwrap().contains("does not exist"));
    }

    #[test]
    fn navigate_dir_ok_returns_that_path() {
        assert_eq!(
            classify_navigate(Path::new("/some/dir"), Probe::DirOk),
            Ok(PathBuf::from("/some/dir"))
        );
    }

    #[test]
    fn navigate_failures_are_strict_errors_naming_the_path() {
        for probe in [
            Probe::DirNoPerm,
            Probe::NoPerm,
            Probe::File,
            Probe::Special,
            Probe::NotFound,
            Probe::OtherError,
            Probe::Timeout,
        ] {
            let err = classify_navigate(Path::new("/x/y"), probe)
                .expect_err("non-DirOk must be a strict Err");
            assert!(err.contains("/x/y"), "error names the path: {err}");
        }
    }

    #[test]
    fn navigate_error_messages_match_intent() {
        assert!(classify_navigate(Path::new("/f"), Probe::File)
            .unwrap_err()
            .contains("is a file"));
        assert!(classify_navigate(Path::new("/n"), Probe::NotFound)
            .unwrap_err()
            .contains("does not exist"));
        assert!(classify_navigate(Path::new("/p"), Probe::DirNoPerm)
            .unwrap_err()
            .contains("not readable"));
        assert!(classify_navigate(Path::new("/t"), Probe::Timeout)
            .unwrap_err()
            .contains("timed out"));
        let gone = classify_navigate(Path::new("/h"), Probe::HelperGone).unwrap_err();
        assert!(
            gone.contains("couldn't start a helper") && !gone.contains("mount"),
            "{gone}"
        );
    }

    #[test]
    fn reveal_file_goes_to_parent_and_names_the_file() {
        assert_eq!(
            classify_reveal(Path::new("/a/b/file.txt"), Probe::File),
            Ok((PathBuf::from("/a/b"), Some(PathBuf::from("/a/b/file.txt"))))
        );
    }

    #[test]
    fn reveal_is_navigate_for_everything_but_a_file() {
        assert_eq!(
            classify_reveal(Path::new("/a/b"), Probe::DirOk),
            Ok((PathBuf::from("/a/b"), None))
        );
        for p in [
            Probe::DirNoPerm,
            Probe::NoPerm,
            Probe::Special,
            Probe::NotFound,
            Probe::OtherError,
            Probe::Timeout,
            Probe::HelperGone,
        ] {
            assert_eq!(
                classify_reveal(Path::new("/x"), p).unwrap_err(),
                classify_navigate(Path::new("/x"), p).unwrap_err()
            );
        }
    }
}
