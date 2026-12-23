//! Repository tasks: `cargo xtask <task>`.

mod assets;
mod install;
mod target;
mod wayland;

use std::path::Path;
use std::process::{Command, ExitCode};

const TASKS: &[(&str, &str)] = &[
    (
        "check",
        "compile every crate, target and supported feature boundary",
    ),
    (
        "test",
        "unit and integration tests; file fixtures stay under target/",
    ),
    (
        "test-crash",
        "fault-injection suites with real helper children",
    ),
    (
        "test-wayland",
        "real windows in a private headless Sway; an argument filters the tests",
    ),
    ("lint", "rustfmt check, then clippy with warnings as errors"),
    ("fmt", "format every crate"),
    (
        "build",
        "release binaries (--lean: drake without WebKitGTK and poppler); fails if drake-fsio, draked or drake-mcp links a GUI library",
    ),
    (
        "install",
        "build (--lean as there), then install drake, drake-fsio, desktop files and themes into ~/.local",
    ),
    (
        "uninstall",
        "remove what install put in place; configuration and themes stay",
    ),
    (
        "install-daemon",
        "install, then draked, drake-mcp and the user service; restarts draked",
    ),
    (
        "uninstall-daemon",
        "stop the user service and remove draked and drake-mcp",
    ),
    (
        "config",
        "write the documented drake.toml template unless a configuration exists",
    ),
    (
        "deny",
        "advisories, licenses, bans and sources (needs cargo-deny)",
    ),
];

/// Shared-library name fragments that mean a GUI toolkit; every binary but `drake` must
/// link none.
const GUI_LIBRARIES: &[&str] = &[
    "gtk", "gdk", "gst", "poppler", "webkit", "adwaita", "pango", "cairo",
];

/// The crash suites of the `drake` crate; each starts real helper children.
const CRASH_SUITES: &[&str] = &[
    "review_followup",
    "reversal_shutdown",
    "reversal_abandon",
    "trash_batch",
    "queued_cancel",
    "child_signals",
    "shutdown_mark",
    "helper_parity",
    "trash_undo_timing",
];

struct Step {
    args: Vec<String>,
    /// Keeps fixtures, journals and trash data inside `target/`.
    contained: bool,
}

fn run(args: &[&str]) -> Step {
    Step {
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        contained: false,
    }
}

fn contained(args: &[&str]) -> Step {
    Step {
        contained: true,
        ..run(args)
    }
}

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    let options: Vec<String> = std::env::args().skip(2).collect();
    let ok = match task.as_deref() {
        Some("check") => cargo_all(&[
            run(&["check", "--locked", "--workspace", "--all-targets"]),
            run(&[
                "check",
                "--locked",
                "-p",
                "drake",
                "--no-default-features",
                "--features",
                "gui",
                "--all-targets",
            ]),
            run(&[
                "check",
                "--locked",
                "-p",
                "drake",
                "--no-default-features",
                "--features",
                "gui,git",
                "--all-targets",
            ]),
            run(&[
                "check",
                "--locked",
                "-p",
                "drake",
                "--no-default-features",
                "--features",
                "gui,preview-rich",
                "--all-targets",
            ]),
            run(&[
                "check",
                "--locked",
                "-p",
                "drake",
                "--features",
                "perf-script",
                "--all-targets",
            ]),
            run(&[
                "check",
                "--locked",
                "-p",
                "drake",
                "--no-default-features",
                "--lib",
            ]),
            run(&[
                "check",
                "--locked",
                "-p",
                "drake-fsio",
                "--all-targets",
                "--features",
                "test-hooks,testing",
            ]),
        ]),
        Some("test") => cargo_all(&[
            contained(&[
                "test",
                "--locked",
                "--workspace",
                "--exclude",
                "drake",
                "--exclude",
                "drake-wayland-tests",
            ]),
            contained(&[
                "test",
                "--locked",
                "-p",
                "drake",
                "--no-default-features",
                "--lib",
                "--test",
                "review",
                "--test",
                "review_followup",
            ]),
            // The GUI's own unit tests link GTK but need no display; the few
            // that do are ignored and belong to the Wayland suites.
            contained(&["test", "--locked", "-p", "drake", "--lib"]),
            contained(&[
                "test",
                "--locked",
                "-p",
                "drake",
                "--test",
                "production_build",
            ]),
            // The suites' own unit tests need neither a compositor nor FUSE.
            contained(&[
                "test",
                "--locked",
                "-p",
                "drake-wayland-tests",
                "--lib",
                "--bins",
            ]),
        ]),
        Some("test-crash") => {
            let mut drake = vec![
                "test",
                "--locked",
                "-p",
                "drake",
                "--no-default-features",
                "--features",
                "gui,test-hooks",
            ];
            for suite in CRASH_SUITES {
                drake.extend(["--test", suite]);
            }
            cargo_all(&[
                run(&[
                    "build",
                    "--locked",
                    "-p",
                    "drake-fsio",
                    "--features",
                    "test-hooks,testing",
                    "--bin",
                    "drake-fsio",
                ]),
                contained(&drake),
                contained(&[
                    "test",
                    "--locked",
                    "-p",
                    "drake-fsio",
                    "--features",
                    "test-hooks",
                    "--test",
                    "helper_requests",
                ]),
            ])
        }
        Some("test-wayland") => {
            let filter: Vec<String> = std::env::args().skip(2).collect();
            wayland::test_wayland(&filter)
        }
        Some("lint") => cargo_all(&[
            run(&["fmt", "--all", "--check"]),
            run(&[
                "clippy",
                "--locked",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ]),
            run(&[
                "clippy",
                "--locked",
                "-p",
                "drake",
                "--all-targets",
                "--features",
                "test-hooks,perf-script",
                "--",
                "-D",
                "warnings",
            ]),
            run(&[
                "clippy",
                "--locked",
                "-p",
                "drake-fsio",
                "--all-targets",
                "--features",
                "test-hooks,testing",
                "--",
                "-D",
                "warnings",
            ]),
        ]),
        Some("fmt") => cargo_all(&[run(&["fmt", "--all"])]),
        Some("build") => build(&options),
        Some("install") => build(&options) && report(install::install()),
        Some("uninstall") => report(install::uninstall()),
        Some("install-daemon") => {
            build(&options) && report(install::install()) && report(install::install_daemon())
        }
        Some("uninstall-daemon") => report(install::uninstall_daemon()),
        Some("config") => report(install::config()),
        Some("deny") => cargo_all(&[run(&[
            "deny",
            "check",
            "advisories",
            "bans",
            "licenses",
            "sources",
        ])]),
        other => {
            if let Some(unknown) = other {
                eprintln!("xtask: unknown task {unknown:?}");
            }
            eprintln!("usage: cargo xtask <task>\n");
            for (name, what) in TASKS {
                eprintln!("  {name:<16} {what}");
            }
            false
        }
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Which `drake` binary `build` and the install tasks produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavour {
    /// The default features: rich previews through `webkitgtk-6.0` and `poppler-glib`.
    Full,
    /// `gui,git` only, for systems without `webkitgtk-6.0` and `poppler-glib`.
    Lean,
}

/// The options after `build`, `install` or `install-daemon`: none, or `--lean`.
fn flavour(options: &[String]) -> Result<Flavour, String> {
    let mut flavour = Flavour::Full;
    for option in options {
        match option.as_str() {
            "--lean" => flavour = Flavour::Lean,
            other => return Err(format!("unknown option {other:?}; the only one is --lean")),
        }
    }
    Ok(flavour)
}

/// The release builds of one flavour. The lean `drake` builds on its own, so the
/// other crates keep their own features.
fn build_steps(flavour: Flavour) -> Vec<Step> {
    match flavour {
        Flavour::Full => vec![run(&[
            "build",
            "--locked",
            "--release",
            "-p",
            "drake",
            "-p",
            "drake-fsio",
            "-p",
            "drake-daemon",
            "-p",
            "drake-mcp",
        ])],
        Flavour::Lean => vec![
            run(&[
                "build",
                "--locked",
                "--release",
                "-p",
                "drake",
                "--no-default-features",
                "--features",
                "gui,git",
            ]),
            run(&[
                "build",
                "--locked",
                "--release",
                "-p",
                "drake-fsio",
                "-p",
                "drake-daemon",
                "-p",
                "drake-mcp",
            ]),
        ],
    }
}

fn build(options: &[String]) -> bool {
    let flavour = match flavour(options) {
        Ok(flavour) => flavour,
        Err(e) => {
            eprintln!("xtask: {e}");
            return false;
        }
    };
    if !cargo_all(&build_steps(flavour)) {
        return false;
    }
    let release = match target::release_dir() {
        Ok(release) => release,
        Err(e) => {
            eprintln!("xtask: {e}");
            return false;
        }
    };
    ["drake-fsio", "draked", "drake-mcp"]
        .iter()
        .all(|name| gui_free(&release.join(name)))
}

fn report(result: std::io::Result<()>) -> bool {
    result.map_err(|e| eprintln!("xtask: {e}")).is_ok()
}

/// Runs cargo invocations in order with inherited stdio; stops at the first failure.
fn cargo_all(steps: &[Step]) -> bool {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let runtime = Path::new("target/tmp/test-runtime");
    steps.iter().all(|step| {
        let mut cmd = Command::new(&cargo);
        cmd.args(&step.args);
        if step.contained {
            let data = runtime.join("data");
            if let Err(e) = std::fs::create_dir_all(&data) {
                eprintln!("xtask: cannot create {}: {e}", data.display());
                return false;
            }
            let abs =
                |p: &Path| std::env::current_dir().map_or_else(|_| p.to_path_buf(), |d| d.join(p));
            cmd.env("TMPDIR", abs(runtime))
                .env("XDG_DATA_HOME", abs(&data));
        }
        match cmd.status() {
            Ok(status) => status.success(),
            Err(e) => {
                eprintln!("xtask: cannot run cargo {}: {e}", step.args.join(" "));
                false
            }
        }
    })
}

/// Lists the binary's shared libraries with `ldd` and refuses any GUI toolkit.
fn gui_free(binary: &Path) -> bool {
    let out = match Command::new("ldd").arg(binary).output() {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            eprintln!(
                "xtask: ldd {} failed: {}",
                binary.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            return false;
        }
        Err(e) => {
            eprintln!("xtask: cannot run ldd: {e}");
            return false;
        }
    };
    let listing = String::from_utf8_lossy(&out.stdout);
    let gui: Vec<&str> = listing
        .lines()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            GUI_LIBRARIES.iter().any(|lib| lower.contains(lib))
        })
        .collect();
    if gui.is_empty() {
        println!(
            "{}: {} shared libraries, no GUI library",
            binary.display(),
            listing.lines().count()
        );
        true
    } else {
        eprintln!(
            "{} links GUI libraries; it must stay GTK-free:",
            binary.display()
        );
        for line in gui {
            eprintln!("  {}", line.trim());
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    fn drake_build(steps: &[Step]) -> Option<&Vec<String>> {
        steps
            .iter()
            .find(|s| s.args.windows(2).any(|w| w == ["-p", "drake"]))
            .map(|s| &s.args)
    }

    #[test]
    fn lean_builds_drake_without_the_rich_previews() {
        assert_eq!(flavour(&options(&["--lean"])), Ok(Flavour::Lean));
        let steps = build_steps(Flavour::Lean);
        let Some(drake) = drake_build(&steps) else {
            panic!("a step builds drake");
        };
        assert!(drake.iter().any(|a| a == "--no-default-features"));
        assert!(drake.windows(2).any(|w| w == ["--features", "gui,git"]));
        for crate_name in ["drake-fsio", "drake-daemon", "drake-mcp"] {
            assert!(
                steps
                    .iter()
                    .any(|s| s.args.windows(2).any(|w| w == ["-p", crate_name])),
                "{crate_name} is built"
            );
        }
    }

    #[test]
    fn without_options_drake_builds_with_its_default_features() {
        assert_eq!(flavour(&[]), Ok(Flavour::Full));
        let steps = build_steps(Flavour::Full);
        let Some(drake) = drake_build(&steps) else {
            panic!("a step builds drake");
        };
        assert!(!drake.iter().any(|a| a == "--no-default-features"));
    }

    #[test]
    fn an_unknown_option_is_refused() {
        assert!(flavour(&options(&["--leen"])).is_err());
        assert!(flavour(&options(&["--lean", "extra"])).is_err());
    }
}
