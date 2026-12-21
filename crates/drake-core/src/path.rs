use std::path::{Component, Path, PathBuf};

pub fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        absolutize_from(path, Path::new(""))
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        absolutize_from(path, &cwd)
    }
}

/// Joins a relative `path` onto `base` and resolves `.` and `..` lexically; an absolute
/// `path` ignores `base`. Symlinks are not followed.
fn absolutize_from(path: &Path, base: &Path) -> PathBuf {
    let mut out = if path.is_absolute() {
        PathBuf::new()
    } else {
        base.to_path_buf()
    };
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    DirOk,
    DirNoPerm,
    File,
    Special,
    NotFound,
    NoPerm,
    OtherError,
    Timeout,
    HelperGone,
}

pub fn probe_candidate(path: &Path) -> Probe {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => match std::fs::read_dir(path) {
            Ok(_) => Probe::DirOk,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Probe::DirNoPerm,
            Err(_) => Probe::OtherError,
        },
        Ok(meta) if meta.is_file() => Probe::File,
        Ok(_) => Probe::Special,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Probe::NotFound,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Probe::NoPerm,
        Err(_) => Probe::OtherError,
    }
}

pub fn collapse_link_loop(canon_target: &Path, canon_parent: &Path) -> Option<PathBuf> {
    canon_parent
        .starts_with(canon_target)
        .then(|| canon_target.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_to_an_ancestor_collapses_to_it() {
        assert_eq!(
            collapse_link_loop(
                Path::new("/h/local/drake"),
                Path::new("/h/local/drake/testbench")
            ),
            Some(PathBuf::from("/h/local/drake"))
        );
        assert_eq!(
            collapse_link_loop(Path::new("/a/b"), Path::new("/a/b")),
            Some(PathBuf::from("/a/b"))
        );
    }

    #[test]
    fn ordinary_folders_and_side_links_do_not_collapse() {
        assert_eq!(
            collapse_link_loop(Path::new("/a/b/c"), Path::new("/a/b")),
            None
        );
        assert_eq!(
            collapse_link_loop(Path::new("/x/y"), Path::new("/a/b")),
            None
        );
        assert_eq!(
            collapse_link_loop(Path::new("/a/bc"), Path::new("/a/b")),
            None
        );
    }

    #[test]
    fn absolutize_collapses_curdir() {
        assert_eq!(absolutize(Path::new("/a/./b/./c")), PathBuf::from("/a/b/c"));
    }

    #[test]
    fn absolutize_pops_parentdir() {
        assert_eq!(absolutize(Path::new("/a/b/../c")), PathBuf::from("/a/c"));
    }

    #[test]
    fn absolutize_parentdir_at_root_is_noop() {
        assert_eq!(absolutize(Path::new("/..")), PathBuf::from("/"));
        assert_eq!(absolutize(Path::new("/../..")), PathBuf::from("/"));
    }

    #[test]
    fn absolutize_leaves_clean_absolute_untouched() {
        assert_eq!(
            absolutize(Path::new("/etc/hostname")),
            PathBuf::from("/etc/hostname")
        );
    }

    #[test]
    fn absolutize_does_not_deref_symlinks() {
        assert_eq!(
            absolutize(Path::new("/var/./run/../run/foo")),
            PathBuf::from("/var/run/foo")
        );
    }

    #[test]
    fn absolutize_joins_relative_onto_its_base() {
        let base = Path::new("/base/dir");
        assert_eq!(absolutize_from(Path::new("."), base), base);
        assert_eq!(absolutize_from(Path::new("./sub"), base), base.join("sub"));
        assert_eq!(absolutize_from(Path::new("foo"), base), base.join("foo"));
        assert_eq!(absolutize_from(Path::new("a/../b"), base), base.join("b"));
        assert_eq!(absolutize_from(Path::new("/abs"), base), Path::new("/abs"));
    }

    #[test]
    fn absolutize_uses_the_working_directory_without_changing_it() {
        let cwd = std::env::current_dir().expect("working directory");
        assert_eq!(absolutize(Path::new("foo")), cwd.join("foo"));
        assert_eq!(std::env::current_dir().expect("working directory"), cwd);
    }
}
