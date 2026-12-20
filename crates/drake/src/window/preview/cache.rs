use std::path::{Path, PathBuf};

pub(super) fn cache_root() -> Option<PathBuf> {
    let xdg = xdg::BaseDirectories::with_prefix("drake").ok()?;
    xdg.create_cache_directory("preview").ok()
}

pub(super) fn cache_path(path: &Path, suffix: &str) -> Option<PathBuf> {
    let meta = std::fs::metadata(path).ok()?;
    Some(cache_root()?.join(format!("{}{suffix}", cache_key(path, &meta))))
}

fn cache_key(path: &Path, meta: &std::fs::Metadata) -> String {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let mut input = path.as_os_str().as_bytes().to_vec();
    input.extend_from_slice(
        format!("|{}.{}|{}", meta.mtime(), meta.mtime_nsec(), meta.size()).as_bytes(),
    );
    format!("{:x}", md5::compute(&input))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_follows_path_mtime_and_size() {
        let dir = std::env::temp_dir().join(format!("drake-cache-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"one").unwrap();
        std::fs::write(&b, b"one").unwrap();
        let key = |p: &Path| cache_key(p, &std::fs::metadata(p).unwrap());

        let first = key(&a);
        assert_eq!(first, key(&a), "stable for an unchanged file");
        assert_ne!(first, key(&b), "path is part of the key");

        std::fs::write(&a, b"one more").unwrap();
        assert_ne!(first, key(&a), "size is part of the key");

        let resized = key(&a);
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&a)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_ne!(resized, key(&a), "mtime is part of the key");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
