#[path = "../../build/tuning.rs"]
mod tuning;

use std::path::{Path, PathBuf};

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    println!("cargo:rustc-env=DRAKE_HELPER_ABI={}", helper_abi(&root));
    tuning::generate(&root, Some(&["jobs", "listing", "sidebar"]), &[]);
}

fn helper_abi(root: &Path) -> String {
    let mut files = Vec::new();
    for dir in ["crates/drake-fsio/src", "crates/drake-core/src", "build"] {
        collect_files(&root.join(dir), &mut files);
        println!("cargo:rerun-if-changed={}", root.join(dir).display());
    }
    for name in [
        "crates/drake-fsio/build.rs",
        "crates/drake-fsio/Cargo.toml",
        "crates/drake-core/build.rs",
        "crates/drake-core/Cargo.toml",
        "Cargo.lock",
        "tuning.toml",
        "tuning.local.toml",
    ] {
        files.push(root.join(name));
        println!("cargo:rerun-if-changed={}", root.join(name).display());
    }
    files.sort();

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for path in &files {
        let rel = path.strip_prefix(root).unwrap_or(path);
        feed(rel.as_os_str().as_encoded_bytes());
        feed(&[0]);
        if let Ok(bytes) = std::fs::read(path) {
            feed(&(bytes.len() as u64).to_le_bytes());
            feed(&bytes);
        }
    }
    let mut features: Vec<String> = std::env::vars()
        .filter_map(|(key, _)| key.strip_prefix("CARGO_FEATURE_").map(str::to_owned))
        .collect();
    features.sort();
    for feature in &features {
        feed(feature.as_bytes());
        feed(&[0]);
    }
    format!("{hash:016x}")
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => collect_files(&path, out),
            Ok(t) if t.is_file() => out.push(path),
            _ => {}
        }
    }
}
