use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShelfOp {
    Add(Vec<PathBuf>),
    Remove(Vec<PathBuf>),
    Clear,
    Follow {
        moved: Vec<(PathBuf, PathBuf)>,
        deleted: Vec<PathBuf>,
    },
}

pub fn apply_to(paths: &mut Vec<PathBuf>, op: &ShelfOp) {
    match op {
        ShelfOp::Add(add) => {
            for p in add {
                if !paths.contains(p) {
                    paths.push(p.clone());
                }
            }
        }
        ShelfOp::Remove(remove) => paths.retain(|p| !remove.contains(p)),
        ShelfOp::Clear => paths.clear(),
        ShelfOp::Follow { moved, deleted } => {
            paths.retain(|p| !deleted.iter().any(|d| p.starts_with(d)));
            for p in paths.iter_mut() {
                if let Some((from, to)) = moved.iter().find(|(from, _)| p.starts_with(from)) {
                    if let Ok(rest) = p.strip_prefix(from) {
                        *p = if rest.as_os_str().is_empty() {
                            to.clone()
                        } else {
                            to.join(rest)
                        };
                    }
                }
            }
            let mut seen = std::collections::HashSet::new();
            paths.retain(|p| seen.insert(p.clone()));
        }
    }
}

// Tests never write the user's shelf.
pub fn shelf_file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let xdg = xdg::BaseDirectories::with_prefix("drake").ok()?;
    xdg.place_state_file("shelf").ok()
}

pub fn load() -> Vec<PathBuf> {
    shelf_file().map_or_else(Vec::new, |f| load_from(&f))
}

pub fn apply(op: &ShelfOp) -> std::io::Result<Vec<PathBuf>> {
    let file =
        shelf_file().ok_or_else(|| std::io::Error::other("no state directory for the shelf"))?;
    apply_at(&file, op)
}

fn load_from(file: &Path) -> Vec<PathBuf> {
    fs::read(file).map_or_else(|_| Vec::new(), |bytes| decode(&bytes))
}

fn apply_at(file: &Path, op: &ShelfOp) -> std::io::Result<Vec<PathBuf>> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(file.with_extension("lock"))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)
        .map_err(std::io::Error::from)?;
    let mut paths = load_from(file);
    apply_to(&mut paths, op);
    let tmp = file.with_extension("tmp");
    {
        let mut out = File::create(&tmp)?;
        out.write_all(&encode(&paths))?;
        out.sync_data()?;
    }
    fs::rename(&tmp, file)?;
    drop(lock);
    Ok(paths)
}

fn encode(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in paths {
        out.extend_from_slice(p.as_os_str().as_bytes());
        out.push(0);
    }
    out
}

fn decode(bytes: &[u8]) -> Vec<PathBuf> {
    bytes
        .split(|&b| b == 0)
        .filter(|raw| !raw.is_empty())
        .map(|raw| PathBuf::from(std::ffi::OsStr::from_bytes(raw)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drake-shelf-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir.join("shelf")
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn add_keeps_order_and_drops_duplicates() {
        let file = scratch();
        apply_at(&file, &ShelfOp::Add(vec![p("/a"), p("/b")])).unwrap();
        let now = apply_at(&file, &ShelfOp::Add(vec![p("/b"), p("/c")])).unwrap();
        assert_eq!(now, vec![p("/a"), p("/b"), p("/c")]);
        assert_eq!(load_from(&file), now);
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn remove_and_clear() {
        let file = scratch();
        apply_at(&file, &ShelfOp::Add(vec![p("/a"), p("/b"), p("/c")])).unwrap();
        assert_eq!(
            apply_at(&file, &ShelfOp::Remove(vec![p("/b")])).unwrap(),
            vec![p("/a"), p("/c")]
        );
        let cleared = apply_at(&file, &ShelfOp::Clear).unwrap();
        assert!(cleared.is_empty(), "{cleared:?}");
        let loaded = load_from(&file);
        assert!(loaded.is_empty(), "{loaded:?}");
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn entries_follow_moves_and_deletions() {
        let mut paths = vec![p("/a/x"), p("/a/dir/y"), p("/b/z"), p("/c")];
        apply_to(
            &mut paths,
            &ShelfOp::Follow {
                moved: vec![(p("/a"), p("/new/a"))],
                deleted: vec![p("/b")],
            },
        );
        assert_eq!(paths, vec![p("/new/a/x"), p("/new/a/dir/y"), p("/c")]);
        let mut paths = vec![p("/x"), p("/y")];
        apply_to(
            &mut paths,
            &ShelfOp::Follow {
                moved: vec![(p("/x"), p("/y"))],
                deleted: vec![],
            },
        );
        assert_eq!(paths, vec![p("/y")]);
        // Path component matching keeps /a2 outside /a.
        let mut paths = vec![p("/a2/x")];
        apply_to(
            &mut paths,
            &ShelfOp::Follow {
                moved: vec![(p("/a"), p("/z"))],
                deleted: vec![],
            },
        );
        assert_eq!(paths, vec![p("/a2/x")]);
    }

    #[test]
    fn missing_file_loads_empty() {
        let file = scratch();
        let loaded = load_from(&file);
        assert!(loaded.is_empty(), "{loaded:?}");
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn any_file_name_round_trips() {
        let file = scratch();
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/new\nline \xff name"));
        apply_at(&file, &ShelfOp::Add(vec![odd.clone()])).unwrap();
        assert_eq!(load_from(&file), vec![odd]);
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }
}
