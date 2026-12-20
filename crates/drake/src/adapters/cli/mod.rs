use std::{ffi::OsString, path::PathBuf};

pub const USAGE: &str = "\
Usage: drake [OPTIONS] [PATH]

Options:
  -h, --help     Print this help message and exit
      --version  Print version information and exit
  -d, --debug    Run in the foreground and mirror the log to the terminal
                 (default: detach into the background, no terminal output)
      --select FILE
                 Open FILE's folder with FILE selected (a file PATH does the same)
      --file-manager1
                 Serve org.freedesktop.FileManager1 on the session bus
                 (started by D-Bus activation, not by hand)
  --             Treat remaining arguments as paths (for paths starting with -)

If PATH is omitted, opens the home directory.
For a path starting with \"-\", use:  drake -- -weird-name";

pub enum CliAction {
    Open {
        path: Option<PathBuf>,
        extra: Vec<PathBuf>,
        debug: bool,
        open_token: Option<String>,
    },
    PrintHelp,
    PrintVersion,
    PrintDaemonProtocol,
    Helper(crate::headless::mode::HelperMode),
    PreviewSession(PathBuf),
    PdfSession(PathBuf),
    FileManager1,
    Error(String),
}

pub fn parse(argv: &[OsString]) -> CliAction {
    let mut after_sep = false;
    let mut debug = false;
    let mut open_token = None;
    let mut paths: Vec<PathBuf> = Vec::new();

    let mut it = argv.iter().skip(1);
    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy();
        if after_sep {
            paths.push(PathBuf::from(arg));
        } else if s == "--" {
            after_sep = true;
        } else if s == "-h" || s == "--help" {
            return CliAction::PrintHelp;
        } else if s == "--version" {
            return CliAction::PrintVersion;
        } else if s == "--daemon-protocol" {
            return CliAction::PrintDaemonProtocol;
        } else if let Some(parsed) = crate::headless::mode::from_flag(&s, &mut it) {
            return match parsed {
                Ok(mode) => CliAction::Helper(mode),
                Err(e) => CliAction::Error(e),
            };
        } else if s == "--file-manager1" {
            return CliAction::FileManager1;
        } else if s == "--select" {
            match it.next() {
                Some(p) => paths.push(PathBuf::from(p)),
                None => return CliAction::Error("--select requires a file argument".into()),
            }
        } else if s == "--preview-session" {
            return match it.next() {
                Some(p) => CliAction::PreviewSession(PathBuf::from(p)),
                None => CliAction::Error("--preview-session requires a path argument".into()),
            };
        } else if s == "--pdf-session" {
            return match it.next() {
                Some(p) => CliAction::PdfSession(PathBuf::from(p)),
                None => CliAction::Error("--pdf-session requires a path argument".into()),
            };
        } else if s == "-d" || s == "--debug" {
            debug = true;
        } else if s == "--open-token" {
            match it.next() {
                Some(t) => open_token = Some(t.to_string_lossy().into_owned()),
                None => return CliAction::Error("--open-token requires a token".into()),
            }
        } else if s.starts_with('-') {
            return CliAction::Error(format!("unknown option: {s}"));
        } else {
            paths.push(PathBuf::from(arg));
        }
    }

    let path = paths.first().cloned();
    let extra = if paths.len() > 1 {
        paths[1..].to_vec()
    } else {
        Vec::new()
    };
    CliAction::Open {
        path,
        extra,
        debug,
        open_token,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<OsString> {
        std::iter::once("drake")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect()
    }

    #[test]
    fn no_args_opens_home() {
        let CliAction::Open { path, extra, .. } = parse(&argv(&[])) else {
            panic!()
        };
        assert!(path.is_none(), "{path:?}");
        assert!(extra.is_empty(), "{extra:?}");
    }

    #[test]
    fn single_path() {
        let CliAction::Open { path, extra, .. } = parse(&argv(&["/tmp"])) else {
            panic!()
        };
        assert_eq!(path, Some(PathBuf::from("/tmp")));
        assert!(extra.is_empty(), "{extra:?}");
    }

    #[test]
    fn extra_paths_captured() {
        let CliAction::Open { path, extra, .. } = parse(&argv(&["/tmp", "extra"])) else {
            panic!()
        };
        assert_eq!(path, Some(PathBuf::from("/tmp")));
        assert_eq!(extra, vec![PathBuf::from("extra")]);
    }

    #[test]
    fn dash_dash_separator() {
        let CliAction::Open { path, extra, .. } = parse(&argv(&["--", "-weird-name"])) else {
            panic!()
        };
        assert_eq!(path, Some(PathBuf::from("-weird-name")));
        assert!(extra.is_empty(), "{extra:?}");
    }

    #[test]
    fn dash_dash_before_path() {
        let CliAction::Open { path, .. } = parse(&argv(&["--", "/real/path"])) else {
            panic!()
        };
        assert_eq!(path, Some(PathBuf::from("/real/path")));
    }

    #[test]
    fn help_short() {
        assert!(matches!(parse(&argv(&["-h"])), CliAction::PrintHelp));
    }

    #[test]
    fn help_long() {
        assert!(matches!(parse(&argv(&["--help"])), CliAction::PrintHelp));
    }

    #[test]
    fn version() {
        assert!(matches!(
            parse(&argv(&["--version"])),
            CliAction::PrintVersion
        ));
        assert!(matches!(
            parse(&argv(&["--daemon-protocol"])),
            CliAction::PrintDaemonProtocol
        ));
    }

    #[test]
    fn stat_batch_flag() {
        assert!(matches!(
            parse(&argv(&["--stat-batch"])),
            CliAction::Helper(crate::headless::mode::HelperMode::StatBatch)
        ));
    }

    #[test]
    fn probe_dir_flag_takes_path() {
        let CliAction::Helper(crate::headless::mode::HelperMode::ProbeDir(p)) =
            parse(&argv(&["--probe-dir", "/mnt/x"]))
        else {
            panic!()
        };
        assert_eq!(p, PathBuf::from("/mnt/x"));
    }

    #[test]
    fn probe_dir_without_path_is_error() {
        assert!(matches!(
            parse(&argv(&["--probe-dir"])),
            CliAction::Error(_)
        ));
    }

    #[test]
    fn read_dir_flag_takes_path() {
        let CliAction::Helper(crate::headless::mode::HelperMode::ReadDir(p)) =
            parse(&argv(&["--read-dir", "/mnt/x"]))
        else {
            panic!()
        };
        assert_eq!(p, PathBuf::from("/mnt/x"));
    }

    #[test]
    fn read_dir_without_path_is_error() {
        assert!(matches!(parse(&argv(&["--read-dir"])), CliAction::Error(_)));
    }

    #[test]
    fn preview_session_flag_takes_path() {
        let CliAction::PreviewSession(p) = parse(&argv(&["--preview-session", "/v/clip.mp4"]))
        else {
            panic!()
        };
        assert_eq!(p, PathBuf::from("/v/clip.mp4"));
    }

    #[test]
    fn preview_session_without_path_is_error() {
        assert!(matches!(
            parse(&argv(&["--preview-session"])),
            CliAction::Error(_)
        ));
    }

    #[test]
    fn pdf_session_flag_takes_path() {
        let CliAction::PdfSession(p) = parse(&argv(&["--pdf-session", "/d/paper.pdf"])) else {
            panic!()
        };
        assert_eq!(p, PathBuf::from("/d/paper.pdf"));
    }

    #[test]
    fn pdf_session_without_path_is_error() {
        assert!(matches!(
            parse(&argv(&["--pdf-session"])),
            CliAction::Error(_)
        ));
    }

    #[test]
    fn unknown_flag_is_error() {
        let CliAction::Error(msg) = parse(&argv(&["--unknown"])) else {
            panic!()
        };
        assert!(msg.contains("--unknown"), "msg: {msg}");
    }

    #[test]
    fn unknown_short_flag_is_error() {
        let CliAction::Error(msg) = parse(&argv(&["-x"])) else {
            panic!()
        };
        assert!(msg.contains("-x"), "msg: {msg}");
    }

    #[test]
    fn help_short_circuits_before_path() {
        assert!(matches!(
            parse(&argv(&["--help", "/tmp"])),
            CliAction::PrintHelp
        ));
    }

    #[test]
    fn debug_flag_sets_debug_and_keeps_path() {
        let CliAction::Open { path, debug, .. } = parse(&argv(&["--debug", "/tmp"])) else {
            panic!()
        };
        assert!(debug);
        assert_eq!(path, Some(PathBuf::from("/tmp")));
        let CliAction::Open { debug, .. } = parse(&argv(&["-d"])) else {
            panic!()
        };
        assert!(debug);
        let CliAction::Open { debug, .. } = parse(&argv(&["/tmp"])) else {
            panic!()
        };
        assert!(!debug);
    }

    #[test]
    fn open_token_is_taken_and_not_a_path() {
        let CliAction::Open {
            path,
            extra,
            open_token,
            ..
        } = parse(&argv(&["--open-token", "abc", "--", "/tmp"]))
        else {
            panic!()
        };
        assert_eq!(open_token.as_deref(), Some("abc"));
        assert_eq!(path, Some(PathBuf::from("/tmp")));
        assert!(extra.is_empty(), "{extra:?}");
        assert!(matches!(
            parse(&argv(&["--open-token"])),
            CliAction::Error(_)
        ));
    }

    #[test]
    fn select_takes_the_file_as_the_path() {
        let CliAction::Open { path, extra, .. } = parse(&argv(&["--select", "/d/f.txt"])) else {
            panic!()
        };
        assert_eq!(path, Some(PathBuf::from("/d/f.txt")));
        assert!(extra.is_empty(), "{extra:?}");
        assert!(matches!(parse(&argv(&["--select"])), CliAction::Error(_)));
    }

    #[test]
    fn file_manager1_flag() {
        assert!(matches!(
            parse(&argv(&["--file-manager1"])),
            CliAction::FileManager1
        ));
    }

    #[test]
    fn after_sep_dashes_are_paths() {
        let CliAction::Open { path, .. } = parse(&argv(&["--", "--not-a-flag"])) else {
            panic!()
        };
        assert_eq!(path, Some(PathBuf::from("--not-a-flag")));
    }
}
