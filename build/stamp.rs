use std::process::Command;

pub fn emit() {
    let sha = run(&["git", "rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "nogit".into());
    let dirty = match run(&["git", "status", "--porcelain"]) {
        Some(s) if !s.trim().is_empty() => "-dirty",
        _ => "",
    };
    println!("cargo:rerun-if-env-changed=DRAKE_BUILD_TIME");
    let build_time = std::env::var("DRAKE_BUILD_TIME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| run(&["date", "+%Y-%m-%d %H:%M %Z"]))
        .unwrap_or_else(|| {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("{} UTC", fmt_utc(secs))
        });
    println!("cargo:rustc-env=DRAKE_GIT_SHA={sha}{dirty}");
    println!("cargo:rustc-env=DRAKE_BUILD_TIME={build_time}");
}

fn run(args: &[&str]) -> Option<String> {
    let out = Command::new(args[0]).args(&args[1..]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn fmt_utc(secs: u64) -> String {
    let mi = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    let days = secs / 86400 + 719468;
    let era = days / 146097;
    let doe = days % 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}
