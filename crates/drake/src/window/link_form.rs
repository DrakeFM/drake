use std::collections::HashSet;

use super::actions::LinkKind;
use crate::strings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Info,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TargetFact {
    #[default]
    Unknown,
    Missing,
    Exists {
        is_dir: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Verdict {
    pub name_note: Option<(Tone, String)>,
    pub target_note: Option<(Tone, String)>,
    pub can_create: bool,
}

pub(crate) struct Input<'a> {
    pub kind: LinkKind,
    pub target: &'a str,
    pub name: &'a str,
    pub numbered: bool,
    pub taken: Option<&'a HashSet<String>>,
    pub target_fact: TargetFact,
}

/// The link an edit form was opened for: its path and raw target, as read
/// when the form opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Editing {
    pub link_path: std::path::PathBuf,
    pub target: std::path::PathBuf,
}

impl Editing {
    pub(crate) fn name(&self) -> &std::ffi::OsStr {
        self.link_path.file_name().unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditRequest {
    /// Name and target as they were: Confirm closes the form, nothing runs.
    Unchanged,
    Apply {
        new_name: std::ffi::OsString,
        new_target: std::path::PathBuf,
    },
}

/// What the edit form's fields ask for. A field still showing its original
/// text keeps the original bytes, so a non-UTF-8 name or target the user did
/// not touch survives unchanged; an edited target has its `~` expanded.
pub(crate) fn edit_request(editing: &Editing, name: &str, target: &str) -> EditRequest {
    let old_name = editing.name();
    let new_name = if name == old_name.to_string_lossy() {
        old_name.to_os_string()
    } else {
        std::ffi::OsString::from(name)
    };
    let new_target = if target == editing.target.to_string_lossy() {
        editing.target.clone()
    } else {
        std::path::PathBuf::from(crate::window::path_bar::expand_tilde(target))
    };
    if new_name == old_name && new_target == editing.target {
        EditRequest::Unchanged
    } else {
        EditRequest::Apply {
            new_name,
            new_target,
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub taken: std::cell::RefCell<Option<HashSet<String>>>,
    pub numbered: std::cell::Cell<bool>,
    pub filling: std::cell::Cell<bool>,
    pub target_fact: std::cell::Cell<TargetFact>,
    pub target_gen: std::cell::Cell<u64>,
}

#[allow(clippy::match_same_arms)] // one arm per (kind, fact) pair reads as the verdict table
pub(crate) fn verdict(input: &Input) -> Verdict {
    let mut v = Verdict {
        can_create: true,
        ..Verdict::default()
    };
    let danger = |text: &str| Some((Tone::Danger, text.to_string()));
    let info = |text: &str| Some((Tone::Info, text.to_string()));

    if input.name.is_empty() {
        v.can_create = false;
    } else if input.name == "." || input.name == ".." || input.name.contains('/') {
        v.name_note = danger(strings::MSG_LINK_NAME_INVALID);
        v.can_create = false;
    } else if input.taken.is_some_and(|taken| taken.contains(input.name)) {
        v.name_note = danger(strings::MSG_LINK_NAME_TAKEN);
        v.can_create = false;
    } else if input.numbered {
        v.name_note = info(strings::MSG_LINK_NAME_NUMBERED);
    }

    if input.target.is_empty() {
        v.can_create = false;
    } else {
        match (input.kind, input.target_fact) {
            (_, TargetFact::Unknown) => {}
            (LinkKind::Symbolic, TargetFact::Missing) => {
                v.target_note = info(strings::MSG_LINK_TARGET_MISSING_SYMLINK);
            }
            (LinkKind::Symbolic, TargetFact::Exists { .. }) => {}
            (LinkKind::Hard, TargetFact::Missing) => {
                v.target_note = danger(strings::MSG_LINK_TARGET_MISSING_HARDLINK);
                v.can_create = false;
            }
            (LinkKind::Hard, TargetFact::Exists { is_dir: true }) => {
                v.target_note = danger(strings::MSG_LINK_TARGET_FOLDER_HARDLINK);
                v.can_create = false;
            }
            (LinkKind::Hard, TargetFact::Exists { is_dir: false }) => {}
        }
    }
    v
}

pub(crate) fn autofill_name(target: &str, taken: Option<&HashSet<String>>) -> (String, bool) {
    let Some(basename) = std::path::Path::new(target)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
    else {
        return (String::new(), false);
    };
    let Some(taken) = taken.filter(|taken| taken.contains(&basename)) else {
        return (basename, false);
    };
    let free = crate::ops::transfer::unique_by(std::path::Path::new(""), &basename, |p| {
        taken.contains(p.to_string_lossy().as_ref())
    });
    (free.to_string_lossy().into_owned(), true)
}

/// Hard links use the directory entry itself; symbolic links follow its target.
pub(crate) fn target_fact(
    kind: LinkKind,
    folder: &std::path::Path,
    target: &std::path::Path,
    stats: &[crate::headless::stat_helper::Stat],
) -> TargetFact {
    use crate::headless::stat_helper::LinkTarget;
    if !stats.iter().any(|s| s.path == folder) {
        return TargetFact::Unknown;
    }
    match stats.iter().find(|s| s.path == target) {
        None => TargetFact::Missing,
        Some(s) => match (kind, &s.link) {
            (LinkKind::Symbolic, Some(LinkTarget::Broken)) => TargetFact::Missing,
            (LinkKind::Symbolic, Some(LinkTarget::Dir)) => TargetFact::Exists { is_dir: true },
            _ => TargetFact::Exists { is_dir: s.is_dir },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::stat_helper::{LinkTarget, Stat};
    use std::path::{Path, PathBuf};

    fn names(list: &[&str]) -> HashSet<String> {
        list.iter().map(std::string::ToString::to_string).collect()
    }

    fn input<'a>(
        kind: LinkKind,
        target: &'a str,
        name: &'a str,
        taken: Option<&'a HashSet<String>>,
    ) -> Input<'a> {
        Input {
            kind,
            target,
            name,
            numbered: false,
            taken,
            target_fact: TargetFact::Exists { is_dir: false },
        }
    }

    fn editing(link: &[u8], target: &[u8]) -> Editing {
        use std::os::unix::ffi::OsStrExt;
        Editing {
            link_path: std::path::Path::new("/d").join(std::ffi::OsStr::from_bytes(link)),
            target: std::ffi::OsStr::from_bytes(target).into(),
        }
    }

    #[test]
    fn an_untouched_edit_form_changes_nothing() {
        let e = editing(b"link", b"../target");
        assert_eq!(
            edit_request(&e, "link", "../target"),
            EditRequest::Unchanged
        );
        let raw = editing(b"caf\xe9", b"t\xfe");
        assert_eq!(
            edit_request(&raw, "caf\u{fffd}", "t\u{fffd}"),
            EditRequest::Unchanged,
            "lossy text of untouched non-UTF-8 fields is the original"
        );
    }

    #[test]
    fn an_edited_field_is_applied_and_the_other_keeps_its_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let raw = editing(b"caf\xe9", b"t\xfe");
        match edit_request(&raw, "caf\u{fffd}", "new/target") {
            EditRequest::Apply {
                new_name,
                new_target,
            } => {
                assert_eq!(
                    new_name.as_bytes(),
                    b"caf\xe9",
                    "untouched name keeps its bytes"
                );
                assert_eq!(new_target, std::path::Path::new("new/target"));
            }
            EditRequest::Unchanged => panic!("an edited field changed nothing"),
        }
        match edit_request(&raw, "renamed", "t\u{fffd}") {
            EditRequest::Apply {
                new_name,
                new_target,
            } => {
                assert_eq!(new_name, "renamed");
                assert_eq!(new_target.as_os_str().as_bytes(), b"t\xfe");
            }
            EditRequest::Unchanged => panic!("an edited field changed nothing"),
        }
        let relative = editing(b"link", b"old");
        assert_eq!(
            edit_request(&relative, "link", "../new"),
            EditRequest::Apply {
                new_name: "link".into(),
                new_target: "../new".into()
            },
            "a relative target stays relative"
        );
    }

    #[test]
    fn a_free_name_and_an_existing_target_create_without_a_note() {
        let taken = names(&["a.txt"]);
        for kind in [LinkKind::Symbolic, LinkKind::Hard] {
            let v = verdict(&input(kind, "a.txt", "b.txt", Some(&taken)));
            assert_eq!(
                v,
                Verdict {
                    name_note: None,
                    target_note: None,
                    can_create: true
                }
            );
        }
    }

    #[test]
    fn a_name_the_user_left_taken_is_an_error_and_blocks() {
        let taken = names(&["a.txt", "a-2.txt"]);
        let v = verdict(&input(LinkKind::Symbolic, "a.txt", "a.txt", Some(&taken)));
        assert_eq!(
            v.name_note,
            Some((Tone::Danger, strings::MSG_LINK_NAME_TAKEN.to_string()))
        );
        assert!(!v.can_create);
        let v = verdict(&Input {
            numbered: true,
            ..input(LinkKind::Hard, "a.txt", "a-2.txt", Some(&taken))
        });
        assert_eq!(v.name_note.map(|n| n.0), Some(Tone::Danger));
        assert!(!v.can_create);
    }

    #[test]
    fn the_numbered_autofill_is_said_quietly_and_creates() {
        let taken = names(&["a.txt"]);
        let v = verdict(&Input {
            numbered: true,
            ..input(LinkKind::Symbolic, "a.txt", "a-2.txt", Some(&taken))
        });
        assert_eq!(
            v.name_note,
            Some((Tone::Info, strings::MSG_LINK_NAME_NUMBERED.to_string()))
        );
        assert!(v.can_create);
    }

    #[test]
    fn empty_and_impossible_names_block() {
        let taken = names(&[]);
        let v = verdict(&input(LinkKind::Symbolic, "a.txt", "", Some(&taken)));
        assert_eq!(
            (v.name_note, v.can_create),
            (None, false),
            "an empty name blocks without scolding"
        );
        for name in [".", "..", "x/y", "/"] {
            let v = verdict(&input(LinkKind::Symbolic, "a.txt", name, Some(&taken)));
            assert_eq!(
                v.name_note,
                Some((Tone::Danger, strings::MSG_LINK_NAME_INVALID.to_string())),
                "{name}"
            );
            assert!(!v.can_create, "{name}");
        }
        let v = verdict(&input(LinkKind::Symbolic, "", "x", Some(&taken)));
        assert_eq!(
            (v.target_note, v.can_create),
            (None, false),
            "an empty target blocks without scolding"
        );
    }

    #[test]
    fn unknown_names_claim_nothing() {
        let v = verdict(&input(LinkKind::Symbolic, "a.txt", "a.txt", None));
        assert_eq!((v.name_note, v.can_create), (None, true));
    }

    #[test]
    fn a_missing_target_warns_a_symlink_and_blocks_a_hard_link() {
        let v = verdict(&Input {
            target_fact: TargetFact::Missing,
            ..input(LinkKind::Symbolic, "gone", "gone", None)
        });
        assert_eq!(
            v.target_note,
            Some((
                Tone::Info,
                strings::MSG_LINK_TARGET_MISSING_SYMLINK.to_string()
            ))
        );
        assert!(v.can_create);
        let v = verdict(&Input {
            target_fact: TargetFact::Missing,
            ..input(LinkKind::Hard, "gone", "gone", None)
        });
        assert_eq!(
            v.target_note,
            Some((
                Tone::Danger,
                strings::MSG_LINK_TARGET_MISSING_HARDLINK.to_string()
            ))
        );
        assert!(!v.can_create);
    }

    #[test]
    fn a_folder_blocks_a_hard_link_only() {
        let fact = TargetFact::Exists { is_dir: true };
        let v = verdict(&Input {
            target_fact: fact,
            ..input(LinkKind::Hard, "sub", "s", None)
        });
        assert_eq!(
            v.target_note,
            Some((
                Tone::Danger,
                strings::MSG_LINK_TARGET_FOLDER_HARDLINK.to_string()
            ))
        );
        assert!(!v.can_create);
        let v = verdict(&Input {
            target_fact: fact,
            ..input(LinkKind::Symbolic, "sub", "s", None)
        });
        assert_eq!((v.target_note, v.can_create), (None, true));
    }

    #[test]
    fn an_unknown_target_claims_nothing() {
        for kind in [LinkKind::Symbolic, LinkKind::Hard] {
            let v = verdict(&Input {
                target_fact: TargetFact::Unknown,
                ..input(kind, "x", "x", None)
            });
            assert_eq!((v.target_note, v.can_create), (None, true));
        }
    }

    #[test]
    fn autofill_takes_the_last_component_and_numbers_a_taken_one() {
        let taken = names(&["a.txt", "a-2.txt", "sub"]);
        assert_eq!(
            autofill_name("x/b.txt", Some(&taken)),
            ("b.txt".into(), false)
        );
        assert_eq!(
            autofill_name("../a.txt", Some(&taken)),
            ("a-3.txt".into(), true)
        );
        assert_eq!(
            autofill_name("/r/sub/", Some(&taken)),
            ("sub-2".into(), true),
            "a trailing slash still names the folder"
        );
        assert_eq!(
            autofill_name("a.txt", None),
            ("a.txt".into(), false),
            "unknown names: no number"
        );
        for none in ["", "/", "..", "x/.."] {
            assert_eq!(
                autofill_name(none, Some(&taken)),
                (String::new(), false),
                "{none}"
            );
        }
    }

    fn stat(path: &str, is_dir: bool, link: Option<LinkTarget>) -> Stat {
        Stat {
            path: PathBuf::from(path),
            size: 1,
            mtime: 1,
            is_dir,
            access: None,
            link,
        }
    }

    #[test]
    fn the_target_fact_needs_the_folders_own_record() {
        let (folder, target) = (Path::new("/r"), Path::new("/r/x"));
        let folder_rec = stat("/r", true, None);
        assert_eq!(
            target_fact(LinkKind::Hard, folder, target, &[]),
            TargetFact::Unknown
        );
        assert_eq!(
            target_fact(
                LinkKind::Hard,
                folder,
                target,
                std::slice::from_ref(&folder_rec)
            ),
            TargetFact::Missing
        );
        let file = [folder_rec.clone(), stat("/r/x", false, None)];
        assert_eq!(
            target_fact(LinkKind::Hard, folder, target, &file),
            TargetFact::Exists { is_dir: false }
        );
        let dir = [folder_rec.clone(), stat("/r/x", true, None)];
        assert_eq!(
            target_fact(LinkKind::Hard, folder, target, &dir),
            TargetFact::Exists { is_dir: true }
        );
        let broken = [
            folder_rec.clone(),
            stat("/r/x", false, Some(LinkTarget::Broken)),
        ];
        assert_eq!(
            target_fact(LinkKind::Hard, folder, target, &broken),
            TargetFact::Exists { is_dir: false }
        );
        assert_eq!(
            target_fact(LinkKind::Symbolic, folder, target, &broken),
            TargetFact::Missing
        );
        let to_dir = [folder_rec, stat("/r/x", false, Some(LinkTarget::Dir))];
        assert_eq!(
            target_fact(LinkKind::Hard, folder, target, &to_dir),
            TargetFact::Exists { is_dir: false }
        );
        assert_eq!(
            target_fact(LinkKind::Symbolic, folder, target, &to_dir),
            TargetFact::Exists { is_dir: true }
        );
    }
}
