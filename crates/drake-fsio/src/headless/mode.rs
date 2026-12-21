use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperMode {
    StatBatch,
    ProbeDir(PathBuf),
    ReadDir(PathBuf),
    ReadLink(PathBuf),
    WalkDir { path: PathBuf, hidden: bool },
    MutateOne,
    TrashBatch,
    TrashCheck,
    TrashIdentities,
    BookmarkEdit,
    TransferJob,
    ReversalJob,
}

impl HelperMode {
    pub fn flag(&self) -> &'static str {
        match self {
            HelperMode::StatBatch => "--stat-batch",
            HelperMode::ProbeDir(_) => "--probe-dir",
            HelperMode::ReadDir(_) => "--read-dir",
            HelperMode::ReadLink(_) => "--read-link",
            HelperMode::WalkDir { .. } => "--walk-dir",
            HelperMode::MutateOne => "--mutate-one",
            HelperMode::TrashBatch => "--trash-batch",
            HelperMode::TrashCheck => "--trash-check",
            HelperMode::TrashIdentities => "--trash-identities",
            HelperMode::BookmarkEdit => "--bookmark-edit",
            HelperMode::TransferJob => "--transfer-job",
            HelperMode::ReversalJob => "--reversal-job",
        }
    }
}

pub fn from_flag<'a>(
    flag: &str,
    rest: &mut impl Iterator<Item = &'a OsString>,
) -> Option<Result<HelperMode, String>> {
    let path_arg = |rest: &mut dyn Iterator<Item = &'a OsString>, what: &str| {
        rest.next()
            .map(PathBuf::from)
            .ok_or_else(|| format!("{what} requires a path argument"))
    };
    Some(Ok(match flag {
        "--stat-batch" => HelperMode::StatBatch,
        "--mutate-one" => HelperMode::MutateOne,
        "--trash-batch" => HelperMode::TrashBatch,
        "--trash-check" => HelperMode::TrashCheck,
        "--trash-identities" => HelperMode::TrashIdentities,
        "--bookmark-edit" => HelperMode::BookmarkEdit,
        "--transfer-job" => HelperMode::TransferJob,
        "--reversal-job" => HelperMode::ReversalJob,
        "--probe-dir" => return Some(path_arg(rest, "--probe-dir").map(HelperMode::ProbeDir)),
        "--read-dir" => return Some(path_arg(rest, "--read-dir").map(HelperMode::ReadDir)),
        "--read-link" => return Some(path_arg(rest, "--read-link").map(HelperMode::ReadLink)),
        "--walk-dir" => {
            const USAGE: &str = "--walk-dir requires a mode (all|visible) and a path";
            let hidden = match rest.next().and_then(|m| m.to_str()) {
                Some("all") => true,
                Some("visible") => false,
                _ => return Some(Err(USAGE.into())),
            };
            return Some(
                rest.next()
                    .map(|p| HelperMode::WalkDir {
                        path: PathBuf::from(p),
                        hidden,
                    })
                    .ok_or_else(|| USAGE.into()),
            );
        }
        _ => return None,
    }))
}

pub fn run(mode: HelperMode) -> i32 {
    match mode {
        HelperMode::StatBatch => super::stat_helper::run(),
        HelperMode::ProbeDir(path) => super::stat_helper::run_probe(&path),
        HelperMode::ReadDir(path) => super::stat_helper::run_read_dir(&path),
        HelperMode::ReadLink(path) => super::stat_helper::run_read_link(&path),
        HelperMode::WalkDir { path, hidden } => super::walk_helper::run_walk_dir(&path, hidden),
        HelperMode::MutateOne => crate::ops::mutate_helper::run(),
        HelperMode::TrashBatch => crate::ops::trash_batch::child::run(),
        HelperMode::TrashCheck => crate::ops::trash_batch::check::run(),
        HelperMode::TrashIdentities => crate::ops::trash_batch::identities::run(),
        HelperMode::BookmarkEdit => crate::ops::bookmarks::run(),
        HelperMode::TransferJob => crate::ops::transfer_helper::child::run(),
        HelperMode::ReversalJob => crate::ops::reversal_helper::child::run(),
    }
}

pub enum HelperArgs {
    Mode(HelperMode),
    Version,
    Abi,
    NotAHelperCall,
}

pub fn parse_helper_args(argv: &[OsString]) -> HelperArgs {
    if argv.get(1).is_some_and(|a| a == "--abi") {
        return HelperArgs::Abi;
    }
    let mut it = argv.iter().skip(1);
    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy();
        if s == "--" || s == "-h" || s == "--help" {
            return HelperArgs::NotAHelperCall;
        }
        if s == "--version" {
            return HelperArgs::Version;
        }
        if let Some(parsed) = from_flag(&s, &mut it) {
            return parsed.map_or(HelperArgs::NotAHelperCall, HelperArgs::Mode);
        }
    }
    HelperArgs::NotAHelperCall
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<OsString> {
        std::iter::once("drake-fsio")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect()
    }

    #[test]
    fn every_flag_round_trips_through_its_mode() {
        for flag in [
            "--stat-batch",
            "--mutate-one",
            "--trash-batch",
            "--trash-check",
            "--trash-identities",
            "--bookmark-edit",
            "--transfer-job",
            "--reversal-job",
        ] {
            let mode = from_flag(flag, &mut [].iter()).unwrap().unwrap();
            assert_eq!(mode.flag(), flag);
        }
        let p = OsString::from("/mnt/x");
        assert_eq!(
            from_flag("--probe-dir", &mut [&p].into_iter()),
            Some(Ok(HelperMode::ProbeDir("/mnt/x".into())))
        );
        assert_eq!(
            from_flag("--read-link", &mut [&p].into_iter()),
            Some(Ok(HelperMode::ReadLink("/mnt/x".into())))
        );
        assert!(matches!(
            from_flag("--read-link", &mut [].iter()),
            Some(Err(_))
        ));
        assert_eq!(
            from_flag("--read-dir", &mut [&p].into_iter()),
            Some(Ok(HelperMode::ReadDir("/mnt/x".into())))
        );
        let all = OsString::from("all");
        assert_eq!(
            from_flag("--walk-dir", &mut [&all, &p].into_iter()),
            Some(Ok(HelperMode::WalkDir {
                path: "/mnt/x".into(),
                hidden: true
            }))
        );
        assert_eq!(from_flag("--select", &mut [].iter()), None);
    }

    #[test]
    fn missing_arguments_are_errors() {
        assert!(matches!(
            from_flag("--probe-dir", &mut [].iter()),
            Some(Err(_))
        ));
        let bogus = OsString::from("some");
        assert!(matches!(
            from_flag("--walk-dir", &mut [&bogus].into_iter()),
            Some(Err(_))
        ));
    }

    #[test]
    fn helper_args_follow_the_cli_order() {
        assert!(matches!(
            parse_helper_args(&argv(&["--abi"])),
            HelperArgs::Abi
        ));
        assert!(matches!(
            parse_helper_args(&argv(&["--version"])),
            HelperArgs::Version
        ));
        assert!(matches!(
            parse_helper_args(&argv(&["--stat-batch"])),
            HelperArgs::Mode(HelperMode::StatBatch)
        ));
        assert!(matches!(
            parse_helper_args(&argv(&["--help", "--stat-batch"])),
            HelperArgs::NotAHelperCall
        ));
        assert!(matches!(
            parse_helper_args(&argv(&["--", "--stat-batch"])),
            HelperArgs::NotAHelperCall
        ));
        assert!(matches!(
            parse_helper_args(&argv(&["--probe-dir"])),
            HelperArgs::NotAHelperCall
        ));
        assert!(matches!(
            parse_helper_args(&argv(&[])),
            HelperArgs::NotAHelperCall
        ));
    }
}
