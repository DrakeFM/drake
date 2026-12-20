//! Repository tasks: `cargo xtask <task>`.

use std::process::{Command, ExitCode};

const TASKS: &[(&str, &str)] = &[
    (
        "check",
        "compile every crate, target and supported feature boundary",
    ),
    ("test", "run the unit and integration tests"),
    (
        "test-crash",
        "fault-injection tests with real helper children",
    ),
    ("lint", "rustfmt check, then clippy with warnings as errors"),
    ("fmt", "format every crate"),
    (
        "build",
        "release build; fails if drake-fsio links a GUI library",
    ),
    (
        "deny",
        "advisories, licenses, bans and sources (needs cargo-deny)",
    ),
];

/// Shared-library name fragments that mean a GUI toolkit; `drake-fsio` must link none.
const GUI_LIBRARIES: &[&str] = &[
    "gtk", "gdk", "gst", "poppler", "webkit", "adwaita", "pango", "cairo",
];

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    let ok = match task.as_deref() {
        Some("check") => cargo_all(&[
            &["check", "--locked", "--workspace", "--all-targets"],
            &[
                "check",
                "--locked",
                "-p",
                "drake-fsio",
                "--all-targets",
                "--features",
                "test-hooks,testing",
            ],
        ]),
        Some("test") => cargo_all(&[&["test", "--locked", "--workspace"]]),
        Some("test-crash") => cargo_all(&[
            &[
                "build",
                "--locked",
                "-p",
                "drake-fsio",
                "--features",
                "test-hooks,testing",
                "--bin",
                "drake-fsio",
            ],
            &[
                "test",
                "--locked",
                "-p",
                "drake-fsio",
                "--features",
                "test-hooks",
                "--test",
                "helper_requests",
            ],
        ]),
        Some("lint") => cargo_all(&[
            &["fmt", "--all", "--check"],
            &[
                "clippy",
                "--locked",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
            &[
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
            ],
        ]),
        Some("fmt") => cargo_all(&[&["fmt", "--all"]]),
        Some("build") => {
            cargo_all(&[&[
                "build",
                "--locked",
                "--release",
                "-p",
                "drake-fsio",
                "--bin",
                "drake-fsio",
            ]]) && gui_free("target/release/drake-fsio")
        }
        Some("deny") => {
            cargo_all(&[&["deny", "check", "advisories", "bans", "licenses", "sources"]])
        }
        other => {
            if let Some(unknown) = other {
                eprintln!("xtask: unknown task {unknown:?}");
            }
            eprintln!("usage: cargo xtask <task>\n");
            for (name, what) in TASKS {
                eprintln!("  {name:<10} {what}");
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

/// Runs cargo invocations in order with inherited stdio; stops at the first failure.
fn cargo_all(steps: &[&[&str]]) -> bool {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    steps
        .iter()
        .all(|args| match Command::new(&cargo).args(*args).status() {
            Ok(status) => status.success(),
            Err(e) => {
                eprintln!("xtask: cannot run cargo {}: {e}", args.join(" "));
                false
            }
        })
}

/// Lists the binary's shared libraries with `ldd` and refuses any GUI toolkit.
fn gui_free(binary: &str) -> bool {
    let out = match Command::new("ldd").arg(binary).output() {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            eprintln!(
                "xtask: ldd {binary} failed: {}",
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
            "{binary}: {} shared libraries, no GUI library",
            listing.lines().count()
        );
        true
    } else {
        eprintln!("{binary} links GUI libraries; it must stay GTK-free:");
        for line in gui {
            eprintln!("  {}", line.trim());
        }
        false
    }
}
