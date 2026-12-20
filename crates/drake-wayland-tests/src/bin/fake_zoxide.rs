//! A stand-in for `zoxide`, copied into a test's fixture directory so test-hooks
//! builds of Drake (`DRAKE_TEST_ZOXIDE`) never ask or tell the host's real one.
//! Driven by files beside the copy: `list` (printed by `query`), `delay` and
//! `exit` (for `query`), `add_delay` and `add_exit` (for `add`); `add` appends
//! each path to `add.log`. Delays are seconds and may be fractional.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

fn pause(file: &Path) {
    if let Some(seconds) = fs::read_to_string(file)
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
    {
        std::thread::sleep(Duration::from_secs_f64(seconds.max(0.0)));
    }
}

fn code(file: &Path) -> ExitCode {
    let code = fs::read_to_string(file)
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .unwrap_or(0);
    ExitCode::from(code)
}

fn main() -> ExitCode {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return ExitCode::FAILURE;
    };
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(|a| a.to_str()) {
        Some("query") => {
            pause(&dir.join("delay"));
            if let Ok(list) = fs::read(dir.join("list")) {
                let _ = std::io::stdout().write_all(&list);
            }
            code(&dir.join("exit"))
        }
        Some("add") => {
            let mut paths: Vec<_> = args.collect();
            if paths.first().is_some_and(|a| a == "--") {
                paths.remove(0);
            }
            pause(&dir.join("add_delay"));
            if let Ok(mut log) = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("add.log"))
            {
                for path in paths {
                    let mut line = path.into_encoded_bytes();
                    line.push(b'\n');
                    let _ = log.write_all(&line);
                }
            }
            code(&dir.join("add_exit"))
        }
        _ => ExitCode::SUCCESS,
    }
}
