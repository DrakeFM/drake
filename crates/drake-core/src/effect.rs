use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EffectId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectClass {
    Read,
    Mutation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectKind {
    Navigating,
    Listing,
    Details,
    Thumbnails,
    Preview,
    Walking,
}

impl EffectKind {
    pub fn config_token(self) -> &'static str {
        match self {
            EffectKind::Navigating => "navigating",
            EffectKind::Listing => "listing",
            EffectKind::Details => "details",
            EffectKind::Thumbnails => "thumbnails",
            EffectKind::Preview => "preview",
            EffectKind::Walking => "walking",
        }
    }

    pub fn from_config_token(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "navigating" => Some(EffectKind::Navigating),
            "listing" => Some(EffectKind::Listing),
            "details" => Some(EffectKind::Details),
            "thumbnails" => Some(EffectKind::Thumbnails),
            "preview" => Some(EffectKind::Preview),
            "walking" => Some(EffectKind::Walking),
            _ => None,
        }
    }
}

// Lower discriminant means higher scheduling priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Nav,
    Visible,
    Interactive,
    Background,
    Bulk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DType {
    Dir,
    File,
    Symlink,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    pub name: OsString,
    pub d_type: DType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryMeta {
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
    pub mime: String,
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub id: EffectId,
    pub kind: DecisionKind,
}

#[derive(Debug, Clone)]
pub enum DecisionKind {
    NameClash { src: PathBuf, dst: PathBuf },
}

#[derive(Debug)]
pub enum EffectOutcome {
    Unit,
    Entries(Vec<RawEntry>),
    Meta { path: PathBuf, meta: EntryMeta },
    Bytes(Vec<u8>),
    Mutation(MutationCommit),
}

#[derive(Debug, Clone)]
pub enum MutationCommit {
    Rename {
        dir: PathBuf,
        old: OsString,
        new: OsString,
    },
    Trash {
        srcs: Vec<PathBuf>,
    },
    Mkdir {
        path: PathBuf,
    },
    Touch {
        path: PathBuf,
    },
    Symlink {
        target: PathBuf,
        link_path: PathBuf,
    },
    Hardlink {
        target: PathBuf,
        link_path: PathBuf,
    },
    LinkReplaced {
        dir: PathBuf,
        old_name: OsString,
        old_target: PathBuf,
        new_name: OsString,
        new_target: PathBuf,
    },
}

#[derive(Debug)]
pub enum EffectState {
    Pending,
    Running,
    Done(EffectOutcome),
    Failed(std::io::Error),
    TimedOut,
    Abandoned,
    Deferred(Decision),
}

impl EffectState {
    pub fn outcome_name(&self) -> &'static str {
        match self {
            EffectState::Pending => "pending",
            EffectState::Running => "running",
            EffectState::Done(_) => "done",
            EffectState::Failed(_) => "failed",
            EffectState::TimedOut => "timed_out",
            EffectState::Abandoned => "abandoned",
            EffectState::Deferred(_) => "deferred",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EffectMeta {
    pub id: EffectId,
    pub class: EffectClass,
    pub priority: Priority,
    pub deadline: Option<Duration>,
    pub label: String,
    pub window: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_orders_nav_highest() {
        assert!(Priority::Nav < Priority::Visible);
        assert!(Priority::Visible < Priority::Interactive);
        assert!(Priority::Interactive < Priority::Background);
        assert!(Priority::Background < Priority::Bulk);
        let mut tiers = [
            Priority::Bulk,
            Priority::Visible,
            Priority::Nav,
            Priority::Background,
        ];
        tiers.sort();
        assert_eq!(tiers[0], Priority::Nav);
    }

    #[test]
    fn effect_id_is_ordered_and_copy() {
        let a = EffectId(1);
        let b = EffectId(2);
        assert!(a < b);
        let c = a;
        assert_eq!(a, c);
    }

    #[test]
    fn mutation_outcome_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<MutationCommit>();
        assert_send::<EffectOutcome>();
    }

    #[test]
    fn lifecycle_matches_exhaustively() {
        fn is_terminal(s: &EffectState) -> bool {
            match s {
                EffectState::Pending | EffectState::Running => false,
                EffectState::Done(_)
                | EffectState::Failed(_)
                | EffectState::TimedOut
                | EffectState::Abandoned
                | EffectState::Deferred(_) => true,
            }
        }
        assert!(!is_terminal(&EffectState::Pending));
        assert!(is_terminal(&EffectState::Done(EffectOutcome::Unit)));
        assert!(is_terminal(&EffectState::TimedOut));
    }
}
