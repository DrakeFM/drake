//! Where cargo puts its build output: `CARGO_TARGET_DIR` when set, otherwise the
//! `target_directory` that `cargo metadata` reports, which also follows
//! `build.target-dir` in a cargo configuration file.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The directory of the release binaries, absolute.
pub(crate) fn release_dir() -> io::Result<PathBuf> {
    Ok(target_dir()?.join("release"))
}

/// The workspace's target directory, absolute.
pub(crate) fn target_dir() -> io::Result<PathBuf> {
    resolve(std::env::var_os("CARGO_TARGET_DIR").as_deref())
}

/// `override_dir` is `CARGO_TARGET_DIR`; an empty value counts as unset, as in cargo.
fn resolve(override_dir: Option<&OsStr>) -> io::Result<PathBuf> {
    if let Some(dir) = override_dir.filter(|d| !d.is_empty()) {
        // Cargo resolves a relative CARGO_TARGET_DIR against its working directory,
        // which is the xtask's own.
        return std::path::absolute(Path::new(dir));
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = Command::new(&cargo)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .map_err(|e| io::Error::new(e.kind(), format!("cannot run cargo metadata: {e}")))?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let json = String::from_utf8(out.stdout)
        .map_err(|_| io::Error::other("cargo metadata printed non-UTF-8 output"))?;
    target_directory(&json)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("cargo metadata reported no target_directory"))
}

/// The top-level `"target_directory"` string of `cargo metadata`'s JSON. With
/// `--no-deps` no other object carries that key unless a manifest's free-form
/// `metadata` table does, and no manifest of this workspace does.
fn target_directory(json: &str) -> Option<String> {
    const KEY: &str = "\"target_directory\"";
    let rest = &json[json.find(KEY)? + KEY.len()..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    json_string(rest.strip_prefix('"')?)
}

/// Decodes a JSON string body up to its closing quote; `None` if it is malformed.
fn json_string(body: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = body.chars();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if hex.len() != 4 {
                        return None;
                    }
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                _ => return None,
            },
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_target_directory_of_cargo_metadata() {
        let json = r#"{"packages":[],"target_directory":"/work/out","version":1}"#;
        assert_eq!(target_directory(json).as_deref(), Some("/work/out"));
    }

    #[test]
    fn decodes_escapes_in_the_path() {
        let json = r#"{"target_directory" : "/a \"b\"\\c\/d\u00e9"}"#;
        assert_eq!(
            target_directory(json).as_deref(),
            Some("/a \"b\"\\c/d\u{e9}")
        );
    }

    #[test]
    fn malformed_output_has_no_target_directory() {
        assert_eq!(target_directory(r#"{"packages":[]}"#), None);
        assert_eq!(target_directory(r#"{"target_directory":"/open"#), None);
        assert_eq!(target_directory(r#"{"target_directory":"\q"}"#), None);
        assert_eq!(target_directory(r#"{"target_directory":"\u00"}"#), None);
        assert_eq!(target_directory(r#"{"target_directory":7}"#), None);
    }

    #[test]
    fn cargo_target_dir_wins_and_is_made_absolute() {
        let Ok(cwd) = std::env::current_dir() else {
            panic!("the test has a working directory");
        };
        let Ok(dir) = resolve(Some(OsStr::new("elsewhere/out"))) else {
            panic!("a relative CARGO_TARGET_DIR resolves");
        };
        assert_eq!(dir, cwd.join("elsewhere/out"));
        let Ok(dir) = resolve(Some(OsStr::new("/abs/out"))) else {
            panic!("an absolute CARGO_TARGET_DIR resolves");
        };
        assert_eq!(dir, PathBuf::from("/abs/out"));
    }

    #[test]
    fn without_cargo_target_dir_cargo_metadata_decides() {
        for unset in [None, Some(OsStr::new(""))] {
            let Ok(dir) = resolve(unset) else {
                panic!("cargo metadata runs inside the workspace");
            };
            assert!(dir.is_absolute(), "{}", dir.display());
        }
    }
}
