use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::wire::Code;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "end", rename_all = "snake_case")]
pub enum TrashEnd {
    Complete,
    Stopped,
    Stalled,
    Broken { reason: String },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailCode {
    NoTrash,
    Changed,
    Gone,
    Perm,
    Other,
}

impl From<Code> for FailCode {
    fn from(c: Code) -> Self {
        match c {
            Code::NoTrash => FailCode::NoTrash,
            Code::Changed => FailCode::Changed,
            Code::Gone => FailCode::Gone,
            Code::Perm => FailCode::Perm,
            Code::Other => FailCode::Other,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "check", rename_all = "snake_case")]
pub enum InFlight {
    Present,
    Trashed,
    Unknown { reason: String },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OperandStatus {
    Trashed,
    TrashedWithFolder,
    Failed { code: FailCode, message: String },
    NotStarted,
    InFlight(InFlight),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct OperandReport {
    pub path: PathBuf,
    pub status: OperandStatus,
    pub identity: Option<(u64, u64)>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct TrashReport {
    #[serde(flatten)]
    pub end: TrashEnd,
    pub operands: Vec<OperandReport>,
}

impl TrashReport {
    pub fn not_started(operands: &[super::wire::Operand]) -> Self {
        Self {
            end: TrashEnd::Stopped,
            operands: operands
                .iter()
                .map(|o| OperandReport {
                    path: o.path.clone(),
                    status: OperandStatus::NotStarted,
                    identity: None,
                })
                .collect(),
        }
    }

    pub fn trashed(&self) -> Vec<PathBuf> {
        self.operands
            .iter()
            .filter(|o| {
                matches!(
                    o.status,
                    OperandStatus::Trashed | OperandStatus::InFlight(InFlight::Trashed)
                )
            })
            .map(|o| o.path.clone())
            .collect()
    }

    pub fn trashed_count(&self) -> usize {
        self.operands
            .iter()
            .filter(|o| {
                matches!(
                    o.status,
                    OperandStatus::Trashed
                        | OperandStatus::TrashedWithFolder
                        | OperandStatus::InFlight(InFlight::Trashed)
                )
            })
            .count()
    }

    pub fn retry(&self) -> Vec<(PathBuf, (u64, u64))> {
        self.operands
            .iter()
            .filter(|o| {
                matches!(
                    o.status,
                    OperandStatus::NotStarted | OperandStatus::InFlight(InFlight::Present)
                )
            })
            .filter_map(|o| o.identity.map(|id| (o.path.clone(), id)))
            .collect()
    }

    pub fn delete(&self) -> Vec<(PathBuf, (u64, u64))> {
        let mut out = self.retry();
        out.extend(
            self.operands
                .iter()
                .filter_map(|o| match (&o.status, o.identity) {
                    (
                        OperandStatus::Failed {
                            code: FailCode::NoTrash,
                            ..
                        },
                        Some(id),
                    ) => Some((o.path.clone(), id)),
                    _ => None,
                }),
        );
        out
    }

    pub fn no_trash(&self) -> Vec<(PathBuf, (u64, u64))> {
        self.operands
            .iter()
            .filter_map(|o| match (&o.status, o.identity) {
                (
                    OperandStatus::Failed {
                        code: FailCode::NoTrash,
                        ..
                    },
                    Some(id),
                ) => Some((o.path.clone(), id)),
                _ => None,
            })
            .collect()
    }

    pub fn not_trashed(&self) -> Vec<PathBuf> {
        self.operands
            .iter()
            .filter(|o| match &o.status {
                OperandStatus::NotStarted | OperandStatus::InFlight(InFlight::Present) => true,
                // A changed name may belong to another file; never mark it.
                OperandStatus::Failed { code, .. } => {
                    !matches!(code, FailCode::Gone | FailCode::Changed)
                }
                _ => false,
            })
            .map(|o| o.path.clone())
            .collect()
    }

    pub fn unknown(&self) -> Option<&OperandReport> {
        self.operands
            .iter()
            .find(|o| matches!(o.status, OperandStatus::InFlight(InFlight::Unknown { .. })))
    }

    pub fn failures(&self) -> impl Iterator<Item = &OperandReport> {
        self.operands
            .iter()
            .filter(|o| matches!(o.status, OperandStatus::Failed { .. }))
    }

    pub fn unidentified(&self) -> impl Iterator<Item = &OperandReport> {
        self.operands
            .iter()
            .filter(|o| matches!(o.status, OperandStatus::NotStarted) && o.identity.is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(path: &str, status: OperandStatus, id: Option<(u64, u64)>) -> OperandReport {
        OperandReport {
            path: PathBuf::from(path),
            status,
            identity: id,
        }
    }

    #[test]
    fn sets_are_disjoint_and_exclude_unknown_and_identityless() {
        let r = TrashReport {
            end: TrashEnd::Stalled,
            operands: vec![
                op("/a", OperandStatus::Trashed, Some((1, 1))),
                op("/a/b", OperandStatus::TrashedWithFolder, Some((1, 2))),
                op(
                    "/c",
                    OperandStatus::InFlight(InFlight::Unknown { reason: "x".into() }),
                    Some((1, 3)),
                ),
                op("/d", OperandStatus::NotStarted, Some((1, 4))),
                op("/e", OperandStatus::NotStarted, None),
                op(
                    "/f",
                    OperandStatus::Failed {
                        code: FailCode::NoTrash,
                        message: String::new(),
                    },
                    Some((1, 6)),
                ),
                op(
                    "/g",
                    OperandStatus::Failed {
                        code: FailCode::Perm,
                        message: String::new(),
                    },
                    Some((1, 7)),
                ),
                op(
                    "/h",
                    OperandStatus::InFlight(InFlight::Trashed),
                    Some((1, 8)),
                ),
            ],
        };
        assert_eq!(r.trashed(), vec![PathBuf::from("/a"), PathBuf::from("/h")]);
        assert_eq!(r.trashed_count(), 3);
        assert_eq!(r.retry(), vec![(PathBuf::from("/d"), (1, 4))]);
        assert_eq!(
            r.delete(),
            vec![(PathBuf::from("/d"), (1, 4)), (PathBuf::from("/f"), (1, 6))]
        );
        assert_eq!(
            r.not_trashed(),
            vec![
                PathBuf::from("/d"),
                PathBuf::from("/e"),
                PathBuf::from("/f"),
                PathBuf::from("/g")
            ]
        );
        assert_eq!(
            r.unknown().map(|o| o.path.clone()),
            Some(PathBuf::from("/c"))
        );
        assert_eq!(r.unidentified().count(), 1);
    }

    #[test]
    fn report_serializes() {
        let r = TrashReport {
            end: TrashEnd::Broken { reason: "x".into() },
            operands: vec![op("/a", OperandStatus::NotStarted, None)],
        };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<TrashReport>(&json).unwrap(), r);
    }
}
