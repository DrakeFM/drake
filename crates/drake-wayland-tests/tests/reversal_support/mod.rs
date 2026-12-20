//! Fixture helpers of the reversal suite: random payloads, their SHA-256
//! digests and private directories outside the evidence root.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use harness::{require, Error, Result};

/// The SHA-256 of a file's contents, in lowercase hex, from coreutils'
/// `sha256sum`: the suite's tests build without optimisation, where hashing
/// the 2000 MiB fixture over and over in Rust would take most of a run.
pub(crate) fn digest(path: &Path) -> Result<String> {
    let output = Command::new("sha256sum")
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .output()?;
    require(
        output.status.success(),
        format!(
            "sha256sum {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    let hex: String = String::from_utf8_lossy(&output.stdout)
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    require(
        hex.len() == 64,
        format!("sha256sum {} printed no digest", path.display()),
    )?;
    Ok(hex)
}

/// Writes `mebibytes` MiB of random bytes to a new file at `path`.
pub(crate) fn write_random(path: &Path, mebibytes: usize) -> Result<()> {
    let mut random = File::open("/dev/urandom")?;
    let mut output = File::create(path)?;
    let mut chunk = vec![0; 1024 * 1024];
    for _ in 0..mebibytes {
        random.read_exact(&mut chunk)?;
        output.write_all(&chunk)?;
    }
    Ok(())
}

/// A new private (0700) directory `<base>/<prefix><random>`.
pub(crate) fn private_dir(base: &Path, prefix: &str) -> Result<PathBuf> {
    for _ in 0..100 {
        use std::hash::{BuildHasher, Hasher};
        let mut seed = std::hash::RandomState::new().build_hasher().finish();
        let name: String = (0..8)
            .map(|_| {
                let digit = u32::try_from(seed % 36).unwrap_or(0);
                seed /= 36;
                char::from_digit(digit, 36).unwrap_or('x')
            })
            .collect();
        let dir = base.join(format!("{prefix}{name}"));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::Assertion(format!(
        "no free {prefix} directory under {}",
        base.display()
    )))
}
