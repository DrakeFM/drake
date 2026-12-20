use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const MAX_DEPTH: usize = 16;
const MAX_FILES: usize = 128;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 8 * MAX_FILE_BYTES;
const MAX_TABLE_DEPTH: usize = 64;
const MAX_WATCH_DIRS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WatchDirectory {
    pub path: PathBuf,
    pub children: BTreeSet<PathBuf>,
}

pub(super) struct Loaded {
    pub table: toml::Table,
    pub watches: Vec<WatchDirectory>,
}

pub(super) fn load(path: &Path, warnings: &mut Vec<String>) -> Loaded {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(error) => {
                warn(warnings, path, error);
                return Loaded {
                    table: toml::Table::new(),
                    watches: Vec::new(),
                };
            }
        }
    };
    let base = absolute.parent().unwrap_or(Path::new("/"));
    let mut loader = Loader {
        base,
        active: BTreeSet::new(),
        dependencies: BTreeSet::new(),
        visits: 0,
        bytes: 0,
        warnings,
    };
    let table = loader.read(&absolute, 0);
    let watches = watch_plan(&loader.dependencies, loader.warnings);
    Loaded { table, watches }
}

fn warn(warnings: &mut Vec<String>, path: &Path, detail: impl std::fmt::Display) {
    warnings.push(crate::strings::msg_config_file_problem(path, detail));
}

struct Loader<'a> {
    base: &'a Path,
    active: BTreeSet<PathBuf>,
    dependencies: BTreeSet<PathBuf>,
    visits: usize,
    bytes: usize,
    warnings: &'a mut Vec<String>,
}

impl Loader<'_> {
    fn read(&mut self, path: &Path, depth: usize) -> toml::Table {
        if path.as_os_str().len() > 4096 || path.components().count() > 128 {
            warn(
                self.warnings,
                Path::new("include"),
                "path limit exceeded (4096 bytes, 128 components)",
            );
            return toml::Table::new();
        }
        if depth > MAX_DEPTH || self.visits >= MAX_FILES {
            warn(
                self.warnings,
                path,
                "include limit reached (16 levels, 128 file visits)",
            );
            return toml::Table::new();
        }
        self.visits += 1;
        self.dependencies.insert(path.to_path_buf());
        let mut link = path.to_path_buf();
        for _ in 0..MAX_DEPTH {
            let Ok(target) = std::fs::read_link(&link) else {
                break;
            };
            link = if target.is_absolute() {
                target
            } else {
                link.parent().unwrap_or(self.base).join(target)
            };
            if !self.dependencies.insert(link.clone()) {
                break;
            }
        }
        let identity = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        self.dependencies.insert(identity.clone());
        if !self.active.insert(identity.clone()) {
            warn(
                self.warnings,
                path,
                "include cycle; this occurrence was skipped",
            );
            return toml::Table::new();
        }
        let table = self.read_active(path, depth);
        self.active.remove(&identity);
        table
    }

    fn read_active(&mut self, path: &Path, depth: usize) -> toml::Table {
        let result = (|| -> std::io::Result<String> {
            // NONBLOCK prevents a mistaken FIFO path from parking the worker.
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
                .open(path)?;
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::other(
                    "configuration must be a regular file",
                ));
            }
            let remaining = MAX_TOTAL_BYTES.saturating_sub(self.bytes);
            if remaining == 0 {
                return Err(std::io::Error::other(
                    "configuration size limit exceeded (8 MiB/load)",
                ));
            }
            let limit = MAX_FILE_BYTES.min(remaining);
            let mut bytes = Vec::new();
            file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
            self.bytes += bytes.len();
            if bytes.len() > limit {
                return Err(std::io::Error::other(
                    "configuration size limit exceeded (1 MiB/file, 8 MiB/load)",
                ));
            }
            String::from_utf8(bytes)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        })();
        let text = match result {
            Ok(text) => text,
            Err(error) => {
                if depth != 0 || error.kind() != std::io::ErrorKind::NotFound {
                    warn(self.warnings, path, error);
                }
                return toml::Table::new();
            }
        };
        let text = super::dedupe_toml_keys(&text, &path.display().to_string(), self.warnings);
        let mut own: toml::Table = match text.parse() {
            Ok(table) => table,
            Err(error) => {
                warn(self.warnings, path, error);
                return toml::Table::new();
            }
        };
        if !table_depth_ok(&own, 0) {
            warn(self.warnings, path, "configuration tables exceed 64 levels");
            return toml::Table::new();
        }
        let mut merged = toml::Table::new();
        if let Some(includes) = own.remove("include") {
            match includes.as_array() {
                Some(paths) => {
                    if paths.len() > MAX_FILES {
                        warn(
                            self.warnings,
                            path,
                            "include list exceeds 128 entries; remaining entries skipped",
                        );
                    }
                    for include in paths.iter().take(MAX_FILES) {
                        let Some(name) = include.as_str().filter(|s| !s.is_empty()) else {
                            warn(
                                self.warnings,
                                path,
                                "include entries must be non-empty path strings",
                            );
                            continue;
                        };
                        if self.visits >= MAX_FILES {
                            warn(
                                self.warnings,
                                path,
                                "include limit reached (128 file visits); remaining entries skipped",
                            );
                            break;
                        }
                        let included = self.read(&self.base.join(name), depth + 1);
                        merge(&mut merged, included);
                    }
                }
                None => warn(self.warnings, path, "include must be a list of file paths"),
            }
        }
        merge(&mut merged, own);
        merged
    }
}

fn table_depth_ok(table: &toml::Table, depth: usize) -> bool {
    depth <= MAX_TABLE_DEPTH
        && table.values().all(|v| match v {
            toml::Value::Table(t) => table_depth_ok(t, depth + 1),
            _ => true,
        })
}

fn merge(base: &mut toml::Table, later: toml::Table) {
    for (key, value) in later {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(old)), toml::Value::Table(new)) => merge(old, new),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn watch_plan(paths: &BTreeSet<PathBuf>, warnings: &mut Vec<String>) -> Vec<WatchDirectory> {
    let mut dirs: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for path in paths {
        let mut child = path.as_path();
        while let Some(parent) = child.parent() {
            if parent.is_dir() {
                if dirs.len() >= MAX_WATCH_DIRS && !dirs.contains_key(parent) {
                    warn(
                        warnings,
                        path,
                        "configuration watch limit reached (512 directories)",
                    );
                    break;
                }
                dirs.entry(parent.to_path_buf())
                    .or_default()
                    .insert(child.to_path_buf());
            }
            child = parent;
        }
    }
    dirs.into_iter()
        .map(|(path, children)| WatchDirectory { path, children })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("drake-includes-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn write(&self, name: &str, text: &str) {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        fn load(&self) -> (super::super::Config, Vec<String>) {
            super::super::load_path(&self.0.join("drake.toml"))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn nested_includes_merge_all_sections_in_order_from_main_directory() {
        let f = Fixture::new();
        f.write("common.toml", "[git.symbols]\nstaged = 'S'\nmodified = 'M'\n[view]\nfolders_first = false\n[theme]\npreset = 'dark'\naccent = '#112233'\n");
        f.write("parts/first.toml", "include = ['common.toml']\n[columns]\norder = ['name', 'size']\n[bindings]\ncopy = ['Ctrl+C', 'F8']\n[typing]\ntype_ahead_ms = 450\n");
        f.write("second.toml", "[git.symbols]\nstaged = '+'\n[columns]\norder = ['name']\n[bindings]\ncopy = []\n[theme]\naccent = '#445566'\n");
        f.write("drake.toml", "include = ['parts/first.toml', 'second.toml']\n[theme]\naccent = '#778899'\n[typing]\ntype_ahead_miss_ms = 200\n");
        let (c, warnings) = f.load();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!c.view.folders_first);
        assert_eq!(c.git.symbols.staged.as_deref(), Some("+"));
        assert_eq!(c.git.symbols.modified.as_deref(), Some("M"));
        assert_eq!(c.columns.order.unwrap(), ["name"]);
        assert!(c.bindings["copy"].as_array().is_some_and(Vec::is_empty));
        assert_eq!(c.typing.type_ahead_ms, 450);
        assert_eq!(c.typing.type_ahead_miss_ms, 200);
        assert_eq!(c.theme["accent"], "#778899");
        assert!(c.theme.contains_key("fg-muted"));
    }

    #[test]
    fn repeated_include_reapplies_in_place_instead_of_being_a_cycle() {
        let f = Fixture::new();
        f.write("a.toml", "[typing]\ntype_ahead_ms = 300\n");
        f.write("b.toml", "[typing]\ntype_ahead_ms = 700\n");
        f.write("drake.toml", "include = ['a.toml', 'b.toml', 'a.toml']\n");
        let (c, warnings) = f.load();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(c.typing.type_ahead_ms, 300);
    }

    #[test]
    fn cycles_including_symlink_aliases_preserve_noncyclic_settings() {
        let f = Fixture::new();
        f.write(
            "drake.toml",
            "include = ['child.toml']\n[typing]\ntype_ahead_ms = 333\n",
        );
        f.write(
            "child.toml",
            "include = ['root-alias.toml']\n[view]\nfolders_first = false\n",
        );
        std::os::unix::fs::symlink(f.0.join("drake.toml"), f.0.join("root-alias.toml")).unwrap();
        let (c, warnings) = f.load();
        assert_eq!(c.typing.type_ahead_ms, 333);
        assert!(!c.view.folders_first);
        assert!(warnings
            .iter()
            .any(|w| w.contains("include cycle") && w.contains("root-alias.toml")));
    }

    #[test]
    fn missing_malformed_and_non_file_includes_warn_but_siblings_apply() {
        let f = Fixture::new();
        f.write("broken.toml", "[not valid");
        f.write("good.toml", "[view]\nfolders_first = false\n");
        std::fs::create_dir(f.0.join("directory")).unwrap();
        f.write("drake.toml", "include = ['missing.toml', 'broken.toml', 'directory', 'good.toml']\n[typing]\ntype_ahead_ms = 321\n");
        let (c, warnings) = f.load();
        assert!(!c.view.folders_first);
        assert_eq!(c.typing.type_ahead_ms, 321);
        for name in ["missing.toml", "broken.toml", "directory"] {
            assert!(warnings.iter().any(|w| w.contains(name)), "{warnings:?}");
        }
        assert_eq!(warnings.len(), 3, "{warnings:?}");
    }

    #[test]
    fn invalid_include_entries_do_not_discard_valid_entries_or_own_settings() {
        let f = Fixture::new();
        f.write("good.toml", "[view]\nfolders_first = false\n");
        f.write(
            "drake.toml",
            "include = [42, '', 'good.toml']\n[typing]\ntype_ahead_ms = 321\n",
        );
        let (c, warnings) = f.load();
        assert_eq!(warnings.len(), 2);
        assert!(!c.view.folders_first);
        assert_eq!(c.typing.type_ahead_ms, 321);
        f.write(
            "drake.toml",
            "include = 'good.toml'\n[typing]\ntype_ahead_ms = 444\n",
        );
        let (c, warnings) = f.load();
        assert_eq!(c.typing.type_ahead_ms, 444);
        assert!(warnings[0].contains("include must be a list"));
    }

    #[test]
    fn absent_root_is_quiet_and_missing_ancestors_are_watched() {
        let f = Fixture::new();
        let (_, warnings) = f.load();
        assert!(warnings.is_empty(), "{warnings:?}");
        f.write("drake.toml", "include = ['future/nested/part.toml']\n");
        let (c, _) = f.load();
        assert!(c
            .watches
            .iter()
            .any(|w| w.path == f.0 && w.children.contains(&f.0.join("future"))));
        f.write("future/nested/part.toml", "[view]\nfolders_first = false\n");
        let (c, warnings) = f.load();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!c.view.folders_first);
        assert!(c
            .watches
            .iter()
            .any(|w| w.children.contains(&f.0.join("future/nested/part.toml"))));
    }

    #[test]
    fn dangling_symlink_target_creation_can_be_observed() {
        let f = Fixture::new();
        f.write("drake.toml", "include = ['alias.toml']\n");
        std::os::unix::fs::symlink("future/value.toml", f.0.join("alias.toml")).unwrap();
        let (c, warnings) = f.load();
        assert!(warnings.iter().any(|w| w.contains("alias.toml")));
        assert!(c
            .watches
            .iter()
            .any(|w| w.path == f.0 && w.children.contains(&f.0.join("future"))));
        f.write("future/value.toml", "[view]\nfolders_first = false\n");
        assert!(!f.load().0.view.folders_first);
    }

    #[test]
    fn limits_bound_depth_visits_file_size_and_total_reads() {
        let f = Fixture::new();
        f.write("drake.toml", "include = ['0.toml']\n");
        for n in 0..20 {
            f.write(
                &format!("{n}.toml"),
                &format!("include = ['{}.toml']\n", n + 1),
            );
        }
        assert!(f.load().1.iter().any(|w| w.contains("16 levels")));
        f.write("large.toml", &"#".repeat(MAX_FILE_BYTES + 1));
        f.write(
            "drake.toml",
            "include = ['large.toml']\n[view]\nfolders_first = false\n",
        );
        let (c, warnings) = f.load();
        assert!(!c.view.folders_first);
        assert!(warnings.iter().any(|w| w.contains("size limit")));
        f.write("small.toml", "");
        f.write(
            "drake.toml",
            &format!("include = [{}]", vec!["'small.toml'"; 130].join(",")),
        );
        assert!(f.load().1.iter().any(|w| w.contains("128")));
        f.write(
            "large.toml",
            &format!("#{}", "x".repeat(MAX_FILE_BYTES - 1)),
        );
        f.write(
            "drake.toml",
            &format!("include = [{}]", ["'large.toml'"; 9].join(",")),
        );
        assert!(f.load().1.iter().any(|w| w.contains("8 MiB/load")));
    }

    #[test]
    fn fifo_is_rejected_without_waiting_for_a_writer() {
        let f = Fixture::new();
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            f.0.join("fifo"),
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        f.write("drake.toml", "include = ['fifo']\n");
        assert!(f.load().1.iter().any(|w| w.contains("regular file")));
    }

    #[test]
    fn non_utf8_root_paths_and_absolute_includes_work() {
        use std::os::unix::ffi::OsStringExt;
        let f = Fixture::new();
        let odd =
            f.0.join(std::ffi::OsString::from_vec(b"config-\xff".to_vec()));
        std::fs::create_dir(&odd).unwrap();
        f.write("part.toml", "[view]\nfolders_first = false\n");
        let quoted = toml::Value::String(f.0.join("part.toml").to_str().unwrap().into());
        std::fs::write(odd.join("drake.toml"), format!("include = [{quoted}]\n")).unwrap();
        let (c, warnings) = super::super::load_path(&odd.join("drake.toml"));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!c.view.folders_first);
        assert!(c.watches.iter().any(|w| w.path == odd));
    }
}
