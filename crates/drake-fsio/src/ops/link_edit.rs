//! Replacing a symbolic link: a new name, a new target, or both, as one step.
//!
//! The new link is created under a hidden temporary name in the same folder
//! and moved into place with one rename, so the link's name never points
//! anywhere half-written. With the name kept, `RENAME_EXCHANGE` swaps the new
//! link in and the swapped-out entry is unlinked only once it is proven to be
//! the link that was checked; a changed entry is swapped back. With a new
//! name, the old link is unlinked only after the new one is durable.

use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::{renameat_with, RenameFlags, CWD};
use rustix::io::Errno;

use super::durability;

/// The link `dir/from` pointing at `from_target` becomes `dir/to` pointing
/// at `to_target`.
#[derive(Debug, Clone, Copy)]
pub struct LinkSwap<'a> {
    pub dir: &'a Path,
    pub from: &'a OsStr,
    pub from_target: &'a Path,
    pub to: &'a OsStr,
    pub to_target: &'a Path,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Absent,
    Link { dev: u64, ino: u64, target: PathBuf },
    Other,
}

fn state(p: &Path) -> io::Result<State> {
    let meta = match std::fs::symlink_metadata(p) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::Absent),
        Err(e) => return Err(error(format!("inspect {}: {e}", p.display()))),
    };
    if !meta.file_type().is_symlink() {
        return Ok(State::Other);
    }
    let target =
        std::fs::read_link(p).map_err(|e| error(format!("read the link {}: {e}", p.display())))?;
    Ok(State::Link {
        dev: meta.dev(),
        ino: meta.ino(),
        target,
    })
}

fn is_link_to(state: &State, target: &Path) -> bool {
    matches!(state, State::Link { target: t, .. } if t == target)
}

fn same_node(state: &State, node: (u64, u64)) -> bool {
    matches!(state, State::Link { dev, ino, .. } if (*dev, *ino) == node)
}

fn error(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// A link name: one non-empty path component.
pub fn valid_name(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    !bytes.is_empty() && bytes != b"." && bytes != b".." && !bytes.contains(&b'/')
}

fn validate(swap: &LinkSwap) -> io::Result<()> {
    if !valid_name(swap.from) || !valid_name(swap.to) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a link name must be one non-empty path component",
        ));
    }
    if swap.from_target.as_os_str().is_empty() || swap.to_target.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a link target must not be empty",
        ));
    }
    Ok(())
}

fn hit(name: &str, operand: &Path) {
    #[cfg(feature = "test-hooks")]
    super::crash_test::hit(name, operand);
    #[cfg(not(feature = "test-hooks"))]
    let _ = (name, operand);
}

/// Removes `p` when it still is the link created as `node`; anything else
/// there is left alone.
fn remove_own(p: &Path, node: (u64, u64)) -> io::Result<()> {
    if same_node(&state(p)?, node) {
        std::fs::remove_file(p).map_err(|e| error(format!("remove {}: {e}", p.display())))?;
        durability::sync_parent(p)?;
    }
    Ok(())
}

/// Replaces the link as `swap` says. `tag` names the temporary link
/// (`part_path` of the final name), and `before_temp` runs before that link
/// is created, so a journal can claim it first. Already replaced (the final
/// link in place, the old one gone) is success, which makes a retried step
/// idempotent. Every refusal before the rename leaves the folder unchanged.
pub(crate) fn replace_link(
    swap: &LinkSwap,
    tag: &str,
    before_temp: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    validate(swap)?;
    let from = swap.dir.join(swap.from);
    let to = swap.dir.join(swap.to);
    let same = swap.from == swap.to;
    let from_state = state(&from)?;
    let to_state = if same { State::Absent } else { state(&to)? };
    let done = if same {
        is_link_to(&from_state, swap.to_target) && swap.from_target != swap.to_target
    } else {
        from_state == State::Absent && is_link_to(&to_state, swap.to_target)
    };
    if done {
        return durability::sync_parent(&to);
    }
    let State::Link { dev, ino, .. } = from_state else {
        return Err(error(format!(
            "{} is no longer a link; nothing changed",
            from.display()
        )));
    };
    if !is_link_to(&from_state, swap.from_target) {
        return Err(error(format!(
            "{} no longer points at {}; nothing changed",
            from.display(),
            swap.from_target.display()
        )));
    }
    let old = (dev, ino);
    if !same && to_state != State::Absent {
        return Err(error(format!(
            "{} already exists; nothing changed",
            to.display()
        )));
    }

    let temp = super::transfer::part_path(&to, tag);
    before_temp(&temp)?;
    rustix::fs::symlinkat(swap.to_target, CWD, &temp)
        .map_err(|e| error(format!("create the link {}: {e}", temp.display())))?;
    let new = match state(&temp)? {
        State::Link { dev, ino, .. } => (dev, ino),
        _ => return Err(error(format!("{} changed after creation", temp.display()))),
    };
    durability::sync_parent(&temp)?;
    hit("link-temp-created", &temp);

    if same {
        if let Err(e) = renameat_with(CWD, &temp, CWD, &from, RenameFlags::EXCHANGE) {
            remove_own(&temp, new)?;
            return Err(match e {
                Errno::INVAL | Errno::OPNOTSUPP | Errno::NOSYS => error(format!(
                    "this filesystem cannot replace {} atomically; nothing changed",
                    from.display()
                )),
                e => error(format!("replace {}: {e}; nothing changed", from.display())),
            });
        }
        hit("link-exchanged", &from);
        if !same_node(&state(&temp)?, old) {
            // Someone replaced the entry since the check: put it back.
            renameat_with(CWD, &temp, CWD, &from, RenameFlags::EXCHANGE).map_err(|e| {
                error(format!(
                    "{} changed while it was replaced and could not be put back ({e}): \
                     the entry found there is at {}",
                    from.display(),
                    temp.display()
                ))
            })?;
            remove_own(&temp, new)?;
            return Err(error(format!(
                "{} changed while it was replaced; nothing changed",
                from.display()
            )));
        }
        std::fs::remove_file(&temp)
            .map_err(|e| error(format!("remove the old link at {}: {e}", temp.display())))?;
        return durability::sync_parent(&from);
    }

    if let Err(e) = renameat_with(CWD, &temp, CWD, &to, RenameFlags::NOREPLACE) {
        remove_own(&temp, new)?;
        return Err(error(format!(
            "create {}: {e}; nothing changed",
            to.display()
        )));
    }
    durability::sync_parent(&to)?;
    hit("link-renamed", &to);
    let now = state(&from)?;
    if !(same_node(&now, old) && is_link_to(&now, swap.from_target)) {
        remove_own(&to, new)?;
        return Err(error(format!(
            "{} changed while it was replaced; nothing changed",
            from.display()
        )));
    }
    std::fs::remove_file(&from)
        .map_err(|e| error(format!("remove the old link {}: {e}", from.display())))?;
    durability::sync_parent(&from)
}

/// The checks a link edit request passes before anything is touched: both
/// paths in one folder, valid names, non-empty targets, something changed.
pub fn check_request(
    link: &Path,
    old_target: &Path,
    new_link: &Path,
    new_target: &Path,
) -> Result<(), String> {
    let (Some(dir), Some(from), Some(to)) = (link.parent(), link.file_name(), new_link.file_name())
    else {
        return Err("a link edit needs a link in a folder".into());
    };
    if new_link.parent() != Some(dir) {
        return Err("a link edit keeps the link in its folder".into());
    }
    if !valid_name(from) || !valid_name(to) {
        return Err("a link name must be one non-empty path component".into());
    }
    if old_target.as_os_str().is_empty() || new_target.as_os_str().is_empty() {
        return Err("a link target must not be empty".into());
    }
    if from == to && old_target == new_target {
        return Err("the link edit changes nothing".into());
    }
    Ok(())
}

/// The mutate helper's link edit: `link` → `old_target` becomes `new_link`
/// → `new_target`; `tag` names the temporary link.
pub fn edit_link(
    link: &Path,
    old_target: &Path,
    new_link: &Path,
    new_target: &Path,
    tag: &str,
) -> super::transfer::Outcome {
    let fail = |error: String| super::transfer::Outcome {
        committed: Vec::new(),
        error: Some(error),
        no_trash: false,
    };
    if let Err(e) = check_request(link, old_target, new_link, new_target) {
        return fail(e);
    }
    let (Some(dir), Some(from), Some(to)) = (link.parent(), link.file_name(), new_link.file_name())
    else {
        return fail("a link edit needs a link in a folder".into());
    };
    let swap = LinkSwap {
        dir,
        from,
        from_target: old_target,
        to,
        to_target: new_target,
    };
    match replace_link(&swap, tag, |_| Ok(())) {
        Ok(()) => super::transfer::Outcome {
            committed: vec![new_link.to_path_buf()],
            error: None,
            no_trash: false,
        },
        Err(e) => fail(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    fn tmpdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drake-link-edit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn swap<'a>(
        dir: &'a Path,
        from: &'a str,
        from_target: &'a str,
        to: &'a str,
        to_target: &'a str,
    ) -> LinkSwap<'a> {
        LinkSwap {
            dir,
            from: OsStr::new(from),
            from_target: Path::new(from_target),
            to: OsStr::new(to),
            to_target: Path::new(to_target),
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_request_names_one_link_in_one_folder_and_a_change() {
        let ok = check_request(
            Path::new("/d/a"),
            Path::new("t"),
            Path::new("/d/b"),
            Path::new("u"),
        );
        assert_eq!(ok, Ok(()));
        for (link, old, new_link, new, why) in [
            ("/d/a", "t", "/e/a", "u", "another folder"),
            ("/d/a", "t", "/d/a", "t", "no change"),
            ("/d/a", "", "/d/a", "u", "empty old target"),
            ("/d/a", "t", "/d/b", "", "empty new target"),
            ("/", "t", "/b", "u", "no link name"),
            ("/d/a", "t", "/d/..", "u", "dot-dot"),
        ] {
            assert!(
                check_request(
                    Path::new(link),
                    Path::new(old),
                    Path::new(new_link),
                    Path::new(new)
                )
                .is_err(),
                "{why}"
            );
        }
    }

    #[test]
    fn a_new_target_replaces_the_link_in_place() {
        let dir = tmpdir();
        symlink("old", dir.join("link")).unwrap();
        replace_link(
            &swap(&dir, "link", "old", "link", "../new/target"),
            "t",
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_link(dir.join("link")).unwrap(),
            Path::new("../new/target")
        );
        assert_eq!(names(&dir), ["link"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_name_and_target_leave_one_link() {
        let dir = tmpdir();
        std::fs::write(dir.join("file"), b"x").unwrap();
        symlink("missing", dir.join("broken")).unwrap();
        replace_link(
            &swap(&dir, "broken", "missing", "fixed", "file"),
            "t",
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_link(dir.join("fixed")).unwrap(),
            Path::new("file")
        );
        assert_eq!(names(&dir), ["file", "fixed"]);
        let again = replace_link(
            &swap(&dir, "broken", "missing", "fixed", "file"),
            "t",
            |_| Ok(()),
        );
        assert!(again.is_ok(), "an applied replacement is done: {again:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_utf8_names_and_targets_stay_byte_exact() {
        let dir = tmpdir();
        let old_name = OsStr::from_bytes(b"caf\xe9");
        let new_name = OsStr::from_bytes(b"n\xffw");
        let old_target = Path::new(OsStr::from_bytes(b"t\xfe"));
        let new_target = Path::new(OsStr::from_bytes(b"../\xfd"));
        symlink(old_target, dir.join(old_name)).unwrap();
        let s = LinkSwap {
            dir: &dir,
            from: old_name,
            from_target: old_target,
            to: new_name,
            to_target: new_target,
        };
        replace_link(&s, "t", |_| Ok(())).unwrap();
        assert_eq!(std::fs::read_link(dir.join(new_name)).unwrap(), new_target);
        assert!(std::fs::symlink_metadata(dir.join(old_name)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_changed_link_or_a_taken_name_is_refused_untouched() {
        let dir = tmpdir();
        symlink("elsewhere", dir.join("link")).unwrap();
        std::fs::write(dir.join("taken"), b"keep").unwrap();
        std::fs::write(dir.join("plain"), b"keep").unwrap();
        for (s, why) in [
            (swap(&dir, "link", "old", "link", "new"), "other target"),
            (
                swap(&dir, "link", "elsewhere", "taken", "new"),
                "name taken",
            ),
            (swap(&dir, "plain", "old", "plain", "new"), "not a link"),
            (swap(&dir, "gone", "old", "gone2", "new"), "absent"),
            (swap(&dir, "link", "elsewhere", "a/b", "new"), "bad name"),
            (swap(&dir, "link", "elsewhere", "..", "new"), "bad name"),
            (swap(&dir, "link", "elsewhere", "link", ""), "empty target"),
        ] {
            assert!(replace_link(&s, "t", |_| Ok(())).is_err(), "{why}");
            assert_eq!(names(&dir), ["link", "plain", "taken"], "{why}");
            assert_eq!(
                std::fs::read_link(dir.join("link")).unwrap(),
                Path::new("elsewhere")
            );
            assert_eq!(std::fs::read(dir.join("taken")).unwrap(), b"keep");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_entry_replaced_during_the_swap_is_put_back_untouched() {
        for to in ["link", "renamed"] {
            let dir = tmpdir();
            symlink("old", dir.join("link")).unwrap();
            let link = dir.join("link");
            let result = replace_link(&swap(&dir, "link", "old", to, "new"), "t", |_| {
                // Same name and target, another inode: only identity tells them apart.
                std::fs::remove_file(&link)?;
                symlink("old", &link)
            });
            assert!(result.is_err(), "{to}: a foreign entry was replaced");
            let foreign = std::fs::symlink_metadata(&link).unwrap();
            assert!(foreign.file_type().is_symlink());
            assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("old"));
            assert_eq!(names(&dir), ["link"], "{to}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn the_temporary_link_is_claimed_first_and_never_left() {
        let dir = tmpdir();
        symlink("old", dir.join("link")).unwrap();
        let mut claimed = None;
        replace_link(&swap(&dir, "link", "old", "link", "new"), "tag", |p| {
            claimed = Some(p.to_path_buf());
            assert!(
                std::fs::symlink_metadata(p).is_err(),
                "claimed before creation"
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(claimed.unwrap(), dir.join(".link.drake-tag.part"));
        assert_eq!(names(&dir), ["link"]);
        let refused = replace_link(&swap(&dir, "link", "new", "link", "x"), "tag", |_| {
            Err(io::Error::other("no claim"))
        });
        assert!(refused.is_err());
        assert_eq!(names(&dir), ["link"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
