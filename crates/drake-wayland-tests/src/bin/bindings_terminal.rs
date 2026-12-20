//! A stand-in terminal emulator for the bindings suite's `$TERMINAL`, copied
//! into a test's fixture directory as `alacritty` so Drake passes it
//! alacritty's working-directory flag. Each start appends one line
//! `<working directory>|<arguments joined by spaces>` to `terminal-cwd.log`
//! beside the copy, then exits.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::ExitCode;

/// The working directory as a shell's `$PWD` gives it: the inherited `PWD`
/// when it names this directory (keeping its symlinks), else the real path.
fn working_directory() -> std::io::Result<PathBuf> {
    let real = std::env::current_dir()?;
    if let Some(pwd) = std::env::var_os("PWD").map(PathBuf::from) {
        if pwd.is_absolute() {
            if let (Ok(logical), Ok(physical)) = (fs::metadata(&pwd), fs::metadata(&real)) {
                if logical.dev() == physical.dev() && logical.ino() == physical.ino() {
                    return Ok(pwd);
                }
            }
        }
    }
    Ok(real)
}

fn main() -> ExitCode {
    let record = || -> std::io::Result<()> {
        let exe = std::env::current_exe()?;
        let log = exe
            .parent()
            .ok_or_else(|| std::io::Error::other("executable has no directory"))?
            .join("terminal-cwd.log");
        let arguments: Vec<String> = std::env::args_os()
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let line = format!(
            "{}|{}\n",
            working_directory()?.display(),
            arguments.join(" ")
        );
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)?
            .write_all(line.as_bytes())
    };
    match record() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fake terminal: {error}");
            ExitCode::FAILURE
        }
    }
}
