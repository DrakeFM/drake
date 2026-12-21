pub const MSG_CHECKING_HELPER: &str = "Checking drake-fsio";

pub fn msg_trash_changed(p: &std::path::Path) -> String {
    format!(
        "Didn't trash {}: it was replaced by another file.",
        p.display()
    )
}

pub fn msg_undo_copy_not_ours(path: &std::path::Path) -> String {
    format!(
        "{} was added or changed after the copy, and this drive has no trash to keep it",
        path.display()
    )
}

pub const MSG_MUTATE_LATE: &str = "helper exceeded its deadline";

pub fn msg_mutate_outcome_unknown(verb: &str, paths: &[std::path::PathBuf]) -> String {
    let paths = paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!("{verb} timed out; outcome unknown; check {paths}")
}

pub fn msg_mutate_no_reply(verb: &str) -> String {
    format!("{verb} failed (no response from helper)")
}

pub const MSG_TRANSFER_CHILD_DIED: &str =
    "The file operation stopped unexpectedly; recovery data was kept.";

pub fn msg_transfer_child_panicked(what: &str) -> String {
    format!("The file operation hit an internal error ({what}); recovery data was kept.")
}

pub fn msg_op_no_file_name(src: &std::path::Path) -> String {
    format!("no file name in {}", src.display())
}

pub fn msg_op_already_there(src: &std::path::Path) -> String {
    format!("{} is already in that folder", src.display())
}

pub fn msg_op_no_parent_dir(src: &std::path::Path) -> String {
    format!("no parent dir for {}", src.display())
}

pub fn msg_op_invalid_new_name(name: &str) -> String {
    format!("invalid new name: {name:?}")
}

pub fn msg_op_symlink_target_not_utf8(target: &std::path::Path) -> String {
    format!("symlink target not valid UTF-8: {}", target.display())
}

pub fn msg_op_two_path_failed(
    verb: OpVerb,
    src: &std::path::Path,
    dst: &std::path::Path,
    cause: impl Into<OpCause>,
) -> String {
    format!(
        "Couldn't {} {} → {}: {}.",
        verb.phrase(),
        src.display(),
        dst.display(),
        human_reason(verb, &cause.into())
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpVerb {
    Copy,
    Move,
    Rename,
    Trash,
    Create,
    Symlink,
    Hardlink,
    Mkdir,
    Rmdir,
    Delete,
    Read,
    Open,
    WriteInto,
}

impl OpVerb {
    fn phrase(self) -> &'static str {
        match self {
            OpVerb::Copy => "copy",
            OpVerb::Move => "move",
            OpVerb::Rename => "rename",
            OpVerb::Trash => "move to the trash",
            OpVerb::Create => "create",
            OpVerb::Symlink => "create symlink",
            OpVerb::Hardlink => "create hard link",
            OpVerb::Mkdir => "create folder",
            OpVerb::Rmdir => "remove folder",
            OpVerb::Delete => "delete",
            OpVerb::Read => "read",
            OpVerb::Open => "open",
            OpVerb::WriteInto => "write into",
        }
    }
}

#[derive(Debug)]
pub enum OpCause {
    Io(std::io::Error),
    Gio(gio::glib::Error),
    Reason(&'static str),
}

impl From<std::io::Error> for OpCause {
    fn from(e: std::io::Error) -> Self {
        OpCause::Io(e)
    }
}

impl From<rustix::io::Errno> for OpCause {
    fn from(e: rustix::io::Errno) -> Self {
        OpCause::Io(e.into())
    }
}

impl From<gio::glib::Error> for OpCause {
    fn from(e: gio::glib::Error) -> Self {
        OpCause::Gio(e)
    }
}

pub fn human_reason(verb: OpVerb, cause: &OpCause) -> String {
    use gio::IOErrorEnum as G;
    use rustix::io::Errno as E;
    const NO_PERMISSION: &str = "you don't have permission";
    const READ_ONLY: &str = "the drive is read-only";
    const NO_SPACE: &str = "there isn't enough space";
    const EXISTS: &str = "something with that name already exists";
    const NOT_EMPTY: &str = "the folder isn't empty";
    const NAME_TOO_LONG: &str = "the name is too long";
    const GONE: &str = "it no longer exists";
    const BUSY: &str = "it's in use";
    const LOOP: &str = "a symbolic link is in the way";
    const UNRESPONSIVE: &str = "the drive didn't respond";
    const IS_DIR: &str = "it's a folder";
    const NOT_DIR: &str = "part of the path isn't a folder";
    const UNSUPPORTED: &str = "the drive doesn't support it";

    let reason = match cause {
        OpCause::Reason(r) => Some(*r),
        OpCause::Io(e) => E::from_io_error(e).and_then(|errno| match errno {
            E::ACCESS => Some(NO_PERMISSION),
            E::PERM if verb == OpVerb::Hardlink => {
                Some("the system doesn't allow a hard link here")
            }
            E::PERM => Some("the system doesn't allow it"),
            E::ROFS => Some(READ_ONLY),
            E::NOSPC => Some(NO_SPACE),
            E::DQUOT => Some("your disk quota is full"),
            E::XDEV => Some("they're on different drives"),
            E::EXIST => Some(EXISTS),
            E::NOTEMPTY => Some(NOT_EMPTY),
            E::NAMETOOLONG => Some(NAME_TOO_LONG),
            E::NOENT => Some(GONE),
            E::BUSY | E::TXTBSY => Some(BUSY),
            E::LOOP => Some(LOOP),
            E::IO | E::TIMEDOUT | E::HOSTDOWN | E::HOSTUNREACH | E::NETUNREACH => {
                Some(UNRESPONSIVE)
            }
            E::ISDIR => Some(IS_DIR),
            E::NOTDIR => Some(NOT_DIR),
            E::MLINK => Some("it already has too many links"),
            E::OPNOTSUPP => Some(UNSUPPORTED),
            _ => None,
        }),
        OpCause::Gio(e) => e.kind::<G>().and_then(|kind| match kind {
            G::PermissionDenied => Some(NO_PERMISSION),
            G::ReadOnly => Some(READ_ONLY),
            G::NoSpace => Some(NO_SPACE),
            G::Exists => Some(EXISTS),
            G::NotEmpty => Some(NOT_EMPTY),
            G::FilenameTooLong => Some(NAME_TOO_LONG),
            G::InvalidFilename => Some("the name isn't allowed on this drive"),
            G::NotFound => Some(GONE),
            G::Busy => Some(BUSY),
            G::TooManyLinks => Some(LOOP),
            G::TimedOut | G::HostUnreachable | G::NetworkUnreachable | G::ConnectionRefused => {
                Some(UNRESPONSIVE)
            }
            G::IsDirectory => Some(IS_DIR),
            G::NotDirectory => Some(NOT_DIR),
            G::NotSupported if verb == OpVerb::Trash => Some("this drive has no trash"),
            G::NotSupported => Some(UNSUPPORTED),
            _ => None,
        }),
    };
    match (reason, cause) {
        (Some(r), _) => r.to_string(),
        (None, OpCause::Io(e)) => e.to_string(),
        (None, OpCause::Gio(e)) => e.message().to_string(),
        (None, OpCause::Reason(r)) => r.to_string(),
    }
}

pub fn msg_op_into_self(src: &std::path::Path) -> String {
    format!("can't copy {} into itself", src.display())
}

pub fn msg_op_path_failed(
    verb: OpVerb,
    path: &std::path::Path,
    cause: impl Into<OpCause>,
) -> String {
    format!(
        "Couldn't {} {}: {}.",
        verb.phrase(),
        path.display(),
        human_reason(verb, &cause.into())
    )
}
