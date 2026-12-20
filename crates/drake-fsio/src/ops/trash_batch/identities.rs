use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use super::wire::{FieldReader, Identity, MAX_FIELD, MAX_OPERANDS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    Same,
    Changed,
    Missing,
    Error,
}

fn encode(entries: &[(PathBuf, (u64, u64))]) -> Vec<u8> {
    let mut buf = Vec::new();
    for (p, (dev, ino)) in entries {
        buf.extend_from_slice(p.as_os_str().as_bytes());
        buf.push(0);
        buf.extend_from_slice(format!("{dev}:{ino}").as_bytes());
        buf.push(0);
    }
    buf.push(0);
    buf
}

fn decode(bytes: &[u8]) -> Option<Vec<(PathBuf, Identity)>> {
    let mut r = FieldReader::new();
    r.push(bytes);
    let mut out = Vec::new();
    loop {
        let path = r.field(MAX_FIELD).ok()??;
        if path.is_empty() {
            return (r.pending() == 0 && !out.is_empty()).then_some(out);
        }
        let id = r.field(MAX_FIELD).ok()??;
        let (d, i) = std::str::from_utf8(&id).ok()?.split_once(':')?;
        out.push((
            PathBuf::from(std::ffi::OsStr::from_bytes(&path)),
            Identity {
                dev: d.parse().ok()?,
                ino: i.parse().ok()?,
            },
        ));
        if out.len() > MAX_OPERANDS {
            return None;
        }
    }
}

pub fn compare(path: &std::path::Path, expected: Identity) -> Match {
    match std::fs::symlink_metadata(path) {
        Ok(m)
            if (Identity {
                dev: m.dev(),
                ino: m.ino(),
            }) == expected =>
        {
            Match::Same
        }
        Ok(_) => Match::Changed,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Match::Missing,
        Err(_) => Match::Error,
    }
}

pub fn run() -> i32 {
    let mut input = Vec::new();
    if std::io::stdin().read_to_end(&mut input).is_err() {
        return 2;
    }
    let Some(entries) = decode(&input) else {
        return 2;
    };
    let mut out = Vec::with_capacity(entries.len() * 8);
    for (path, id) in entries {
        out.extend_from_slice(match compare(&path, id) {
            Match::Same => b"same\0".as_slice(),
            Match::Changed => b"changed\0".as_slice(),
            Match::Missing => b"missing\0".as_slice(),
            Match::Error => b"error\0".as_slice(),
        });
    }
    let mut stdout = std::io::stdout().lock();
    if stdout
        .write_all(&out)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return 3;
    }
    0
}

pub async fn revalidate(entries: &[(PathBuf, (u64, u64))]) -> Result<Vec<Match>, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut child = tokio::process::Command::new(crate::headless::headless_exe())
        .arg("--trash-identities")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot start the identity check: {e}"))?;
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("identity check pipes unavailable".into());
    };
    let request = encode(entries);
    let exchange = async {
        stdin.write_all(&request).await?;
        drop(stdin);
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).await?;
        Ok::<_, std::io::Error>(out)
    };
    let out =
        match tokio::time::timeout(crate::ops::mutate_helper::mutate_deadline(), exchange).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => return Err(format!("the identity check failed: {e}")),
            Err(_) => return Err("the identity check did not answer in time".into()),
        };
    let tokens: Vec<Match> = out
        .split(|&b| b == 0)
        .filter(|t| !t.is_empty())
        .map(|t| match t {
            b"same" => Match::Same,
            b"changed" => Match::Changed,
            b"missing" => Match::Missing,
            _ => Match::Error,
        })
        .collect();
    if tokens.len() != entries.len() {
        return Err("the identity check gave an incomplete answer".into());
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_and_rejects_garbage() {
        let e = vec![(
            PathBuf::from(std::ffi::OsStr::from_bytes(b"/t/caf\xe9")),
            (1, 2),
        )];
        assert_eq!(
            decode(&encode(&e)),
            Some(vec![(e[0].0.clone(), Identity { dev: 1, ino: 2 })])
        );
        assert_eq!(decode(b"/a\0x\0\0"), None);
        assert_eq!(decode(b"\0"), None, "empty");
        assert_eq!(decode(b"/a\x001:2\0"), None, "no terminator");
    }

    #[test]
    fn compare_tells_same_changed_and_missing() {
        let dir = std::env::temp_dir().join(format!("drake-trash-ident-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x");
        std::fs::write(&f, "a").unwrap();
        let m = std::fs::symlink_metadata(&f).unwrap();
        let id = Identity {
            dev: m.dev(),
            ino: m.ino(),
        };
        assert_eq!(compare(&f, id), Match::Same);
        let g = dir.join("g");
        std::fs::write(&g, "b").unwrap();
        std::fs::rename(&g, &f).unwrap();
        assert_eq!(compare(&f, id), Match::Changed);
        std::fs::remove_file(&f).unwrap();
        assert_eq!(compare(&f, id), Match::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
