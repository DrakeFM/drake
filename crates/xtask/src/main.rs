//! Repository tasks: `cargo xtask <task>`.

use std::process::{Command, ExitCode};

const TASKS: &[(&str, &str)] = &[
    ("check", "compile every crate and target"),
    ("test", "run the unit and integration tests"),
    ("lint", "rustfmt check, then clippy with warnings as errors"),
    ("fmt", "format every crate"),
    (
        "deny",
        "advisories, licenses, bans and sources (needs cargo-deny)",
    ),
];

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    let steps: &[&[&str]] = match task.as_deref() {
        Some("check") => &[&["check", "--locked", "--workspace", "--all-targets"]],
        Some("test") => &[&["test", "--locked", "--workspace"]],
        Some("lint") => &[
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
        ],
        Some("fmt") => &[&["fmt", "--all"]],
        Some("deny") => &[&["deny", "check", "advisories", "bans", "licenses", "sources"]],
        other => {
            if let Some(unknown) = other {
                eprintln!("xtask: unknown task {unknown:?}");
            }
            eprintln!("usage: cargo xtask <task>\n");
            for (name, what) in TASKS {
                eprintln!("  {name:<6} {what}");
            }
            return ExitCode::FAILURE;
        }
    };
    for args in steps {
        if !cargo(args) {
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// Runs one cargo invocation with inherited stdio; false if it could not start or failed.
fn cargo(args: &[&str]) -> bool {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    match Command::new(cargo).args(args).status() {
        Ok(status) => status.success(),
        Err(e) => {
            eprintln!("xtask: cannot run cargo {}: {e}", args.join(" "));
            false
        }
    }
}
