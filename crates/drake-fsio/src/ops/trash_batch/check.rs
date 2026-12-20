use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::wire::Identity;

const MAX_RECORDS: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Present,
    Trashed,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub path: PathBuf,
    pub id: Identity,
    pub parent: Identity,
    pub rparent: PathBuf,
}

pub fn encode_probe(p: &Probe) -> Vec<u8> {
    let mut buf = Vec::new();
    for field in [
        p.path.as_os_str().as_bytes(),
        format!("{}:{}", p.id.dev, p.id.ino).as_bytes(),
        format!("{}:{}", p.parent.dev, p.parent.ino).as_bytes(),
        p.rparent.as_os_str().as_bytes(),
    ] {
        buf.extend_from_slice(field);
        buf.push(0);
    }
    buf
}

fn decode_probe(bytes: &[u8]) -> Option<Probe> {
    let fields: Vec<&[u8]> = bytes.split(|&b| b == 0).collect();
    if fields.len() != 5
        || !fields[4].is_empty()
        || fields[..4]
            .iter()
            .any(|f| f.is_empty() || f.len() > super::wire::MAX_FIELD)
    {
        return None;
    }
    let ident = |f: &[u8]| -> Option<Identity> {
        let (d, i) = std::str::from_utf8(f).ok()?.split_once(':')?;
        Some(Identity {
            dev: d.parse().ok()?,
            ino: i.parse().ok()?,
        })
    };
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(fields[0]));
    let rparent = PathBuf::from(std::ffi::OsStr::from_bytes(fields[3]));
    if !path.is_absolute() || !rparent.is_absolute() {
        return None;
    }
    Some(Probe {
        path,
        id: ident(fields[1])?,
        parent: ident(fields[2])?,
        rparent,
    })
}

pub fn encode_verdict(v: &Verdict) -> Vec<u8> {
    match v {
        Verdict::Present => b"present\0".to_vec(),
        Verdict::Trashed => b"trashed\0".to_vec(),
        Verdict::Unknown(reason) => {
            let mut b = b"unknown\0".to_vec();
            b.extend_from_slice(super::wire::clean_message(reason).as_bytes());
            b.push(0);
            b
        }
    }
}

pub fn decode_verdict(bytes: &[u8]) -> Verdict {
    let mut fields = bytes.split(|&b| b == 0);
    match (fields.next(), fields.next(), fields.next()) {
        (Some(b"present"), Some(b""), None) => Verdict::Present,
        (Some(b"trashed"), Some(b""), None) => Verdict::Trashed,
        (Some(b"unknown"), Some(reason), Some(b"")) => {
            Verdict::Unknown(String::from_utf8_lossy(reason).into_owned())
        }
        _ => Verdict::Unknown("the check gave no valid answer".into()),
    }
}

fn resolve_parent(path: &Path) -> Result<(PathBuf, Identity), String> {
    let parent = path.parent().ok_or("no parent folder")?;
    let real = std::fs::canonicalize(parent)
        .map_err(|e| format!("cannot resolve {}: {e}", parent.display()))?;
    let meta =
        std::fs::metadata(&real).map_err(|e| format!("cannot read {}: {e}", real.display()))?;
    Ok((
        real,
        Identity {
            dev: meta.dev(),
            ino: meta.ino(),
        },
    ))
}

pub fn classify(p: &Probe) -> Verdict {
    match std::fs::symlink_metadata(&p.path) {
        Ok(m)
            if (Identity {
                dev: m.dev(),
                ino: m.ino(),
            }) == p.id =>
        {
            return Verdict::Present
        }
        Ok(_) => return Verdict::Unknown("another file now has its name".into()),
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::NOENT.raw_os_error()) => {}
        Err(e) => return Verdict::Unknown(format!("cannot read it: {e}")),
    }
    match resolve_parent(&p.path) {
        Ok((real, id)) if real == p.rparent && id == p.parent => {}
        Ok(_) => return Verdict::Unknown("its folder changed".into()),
        Err(e) => return Verdict::Unknown(e),
    }
    let Some(name) = p.path.file_name() else {
        return Verdict::Unknown("no file name".into());
    };
    let mut errors = Vec::new();
    for dir in crate::ops::edit::restore_search_dirs(&p.path) {
        match scan_trash(&dir, p, name) {
            Ok(true) => return Verdict::Trashed,
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
    }
    match errors.first() {
        Some(e) => Verdict::Unknown(e.clone()),
        None => Verdict::Unknown("no trash record holds it".into()),
    }
}

fn scan_trash(dir: &Path, p: &Probe, name: &std::ffi::OsStr) -> Result<bool, String> {
    let info_dir = dir.join("info");
    let entries = match std::fs::read_dir(&info_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("cannot read {}: {e}", info_dir.display())),
    };
    for (n, entry) in entries.enumerate() {
        if n >= MAX_RECORDS {
            return Err(format!("{} holds too many records", info_dir.display()));
        }
        let info = entry
            .map_err(|e| format!("cannot read {}: {e}", info_dir.display()))?
            .path();
        if info.extension().is_none_or(|e| e != "trashinfo") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&info) else {
            continue;
        };
        let Some(origin) = content
            .lines()
            .find_map(|l| l.strip_prefix("Path="))
            .and_then(|v| {
                crate::ops::edit::recorded_original(
                    &info,
                    PathBuf::from(drake_core::file_uri::percent_decode(v)),
                )
            })
        else {
            continue;
        };
        if origin.file_name() != Some(name) {
            continue;
        }
        match resolve_parent(&origin) {
            Ok((real, _)) if real == p.rparent => {}
            _ => continue,
        }
        let Some(stem) = info.file_stem() else {
            continue;
        };
        if let Ok(m) = std::fs::symlink_metadata(dir.join("files").join(stem)) {
            if (Identity {
                dev: m.dev(),
                ino: m.ino(),
            }) == p.id
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub fn run() -> i32 {
    let mut input = Vec::new();
    let limit = (4 * super::wire::MAX_FIELD + 8) as u64;
    if std::io::stdin()
        .take(limit)
        .read_to_end(&mut input)
        .is_err()
    {
        return 2;
    }
    let verdict = match decode_probe(&input) {
        Some(p) => classify(&p),
        None => Verdict::Unknown("invalid check request".into()),
    };
    let mut out = std::io::stdout().lock();
    if out
        .write_all(&encode_verdict(&verdict))
        .and_then(|()| out.flush())
        .is_err()
    {
        return 3;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);
    impl Scratch {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tempdir() -> Scratch {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("drake-trash-check-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn ident(m: &std::fs::Metadata) -> Identity {
        Identity {
            dev: m.dev(),
            ino: m.ino(),
        }
    }

    fn probe_for(path: &Path) -> Probe {
        let id = ident(&std::fs::symlink_metadata(path).unwrap());
        let (rparent, parent) = resolve_parent(path).unwrap();
        Probe {
            path: path.to_path_buf(),
            id,
            parent,
            rparent,
        }
    }

    #[test]
    fn probe_and_verdict_round_trip() {
        let p = Probe {
            path: PathBuf::from(std::ffi::OsStr::from_bytes(b"/t/caf\xe9")),
            id: Identity { dev: 1, ino: 2 },
            parent: Identity { dev: 3, ino: 4 },
            rparent: PathBuf::from("/t"),
        };
        assert_eq!(decode_probe(&encode_probe(&p)), Some(p));
        for v in [
            Verdict::Present,
            Verdict::Trashed,
            Verdict::Unknown("x".into()),
        ] {
            assert_eq!(decode_verdict(&encode_verdict(&v)), v);
        }
        assert_eq!(
            decode_verdict(b"trashed"),
            Verdict::Unknown("the check gave no valid answer".into())
        );
        assert_eq!(decode_probe(b"rel\x001:2\x003:4\0/t\0"), None);
    }

    #[test]
    fn present_replaced_and_missing() {
        let tmp = tempdir();
        let f = tmp.path().join("x");
        std::fs::write(&f, "a").unwrap();
        let probe = probe_for(&f);
        assert_eq!(classify(&probe), Verdict::Present);
        let g = tmp.path().join("g");
        std::fs::write(&g, "b").unwrap();
        std::fs::rename(&g, &f).unwrap();
        assert!(matches!(classify(&probe), Verdict::Unknown(r) if r.contains("another file")));
        std::fs::remove_file(&f).unwrap();
        assert!(matches!(classify(&probe), Verdict::Unknown(_)));
    }

    #[test]
    fn a_replaced_parent_is_unknown() {
        let tmp = tempdir();
        let d = tmp.path().join("d");
        std::fs::create_dir(&d).unwrap();
        let f = d.join("x");
        std::fs::write(&f, "a").unwrap();
        let probe = probe_for(&f);
        std::fs::remove_file(&f).unwrap();
        std::fs::remove_dir(&d).unwrap();
        std::fs::create_dir(&d).unwrap();
        assert!(matches!(classify(&probe), Verdict::Unknown(r) if r.contains("folder changed")));
    }

    fn trash_with(top: &Path, name: &str, payload_from: &Path, path_value: &str) -> PathBuf {
        let trash = top.join(".Trash-test");
        std::fs::create_dir_all(trash.join("files")).unwrap();
        std::fs::create_dir_all(trash.join("info")).unwrap();
        std::fs::rename(payload_from, trash.join("files").join(name)).unwrap();
        std::fs::write(
            trash.join("info").join(format!("{name}.trashinfo")),
            format!("[Trash Info]\nPath={path_value}\nDeletionDate=2026-12-02T00:00:00\n"),
        )
        .unwrap();
        trash
    }

    #[test]
    fn scan_finds_the_payload_by_identity_only() {
        let tmp = tempdir();
        let d = tmp.path().join("d");
        std::fs::create_dir(&d).unwrap();
        let f = d.join("x");
        std::fs::write(&f, "a").unwrap();
        let probe = probe_for(&f);
        let trash = trash_with(tmp.path(), "x", &f, &f.display().to_string());
        assert_eq!(scan_trash(&trash, &probe, f.file_name().unwrap()), Ok(true));
        let other = Probe {
            id: Identity {
                dev: probe.id.dev,
                ino: probe.id.ino + 1,
            },
            ..probe.clone()
        };
        assert_eq!(
            scan_trash(&trash, &other, f.file_name().unwrap()),
            Ok(false)
        );
    }

    #[test]
    fn a_record_without_its_file_is_left_alone() {
        let tmp = tempdir();
        let f = tmp.path().join("x");
        std::fs::write(&f, "a").unwrap();
        let probe = probe_for(&f);
        let trash = tmp.path().join(".Trash-test");
        std::fs::create_dir_all(trash.join("info")).unwrap();
        std::fs::create_dir_all(trash.join("files")).unwrap();
        let record = trash.join("info").join("x.trashinfo");
        std::fs::write(&record, format!("[Trash Info]\nPath={}\n", f.display())).unwrap();
        assert_eq!(
            scan_trash(&trash, &probe, f.file_name().unwrap()),
            Ok(false)
        );
        assert!(record.exists(), "the check never removes a record");
    }

    #[test]
    fn a_dangling_symlink_payload_counts() {
        let tmp = tempdir();
        let link = tmp.path().join("l");
        std::os::unix::fs::symlink(tmp.path().join("nowhere"), &link).unwrap();
        let probe = probe_for(&link);
        let trash = trash_with(tmp.path(), "l", &link, &link.display().to_string());
        assert_eq!(
            scan_trash(&trash, &probe, link.file_name().unwrap()),
            Ok(true)
        );
    }
}
