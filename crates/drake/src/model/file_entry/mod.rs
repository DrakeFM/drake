mod imp;

use glib::subclass::prelude::*;
use std::path::{Path, PathBuf};

use crate::core::effect::DType;

glib::wrapper! {
    pub struct FileEntry(ObjectSubclass<imp::FileEntry>);
}

pub(crate) struct PreparedEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    is_link: bool,
    named: Named,
    pub sort_key: String,
    folder_key: String,
}

impl PreparedEntry {
    pub(crate) fn new(path: PathBuf, d_type: DType, raw_types: bool) -> Self {
        let is_dir = matches!(d_type, DType::Dir);
        let is_link = matches!(d_type, DType::Symlink);
        let named = Named::with_types(&path, is_dir, raw_types);
        let sort_key = crate::model::sort::natural_key(&named.name);
        let folder_key = format!("\u{1}{sort_key}");
        Self {
            path,
            is_dir,
            is_link,
            named,
            sort_key,
            folder_key,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum LinkKind {
    No = 0,
    Unknown = 1,
    Dir = 2,
    File = 3,
    Broken = 4,
}

impl LinkKind {
    fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Unknown,
            2 => Self::Dir,
            3 => Self::File,
            4 => Self::Broken,
            _ => Self::No,
        }
    }
}

impl FileEntry {
    pub fn new(path: &Path, d_type: DType) -> Self {
        Self::from_prepared(PreparedEntry::new(
            path.to_path_buf(),
            d_type,
            crate::config::get().columns.raw_types,
        ))
    }

    pub(crate) fn from_prepared(prepared: PreparedEntry) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.is_dot.set(prepared.named.name.starts_with('.'));
        *imp.name.borrow_mut() = prepared.named.name;
        *imp.type_text.borrow_mut() = prepared.named.type_text;
        *imp.mime_type.borrow_mut() = prepared.named.mime_type;
        *imp.is_dir.borrow_mut() = prepared.is_dir;
        if prepared.is_link {
            imp.link.set(LinkKind::Unknown as u32);
        }
        *imp.path.borrow_mut() = prepared.path;
        *imp.sort_key.borrow_mut() = prepared.sort_key;
        *imp.folder_key.borrow_mut() = prepared.folder_key;
        obj
    }

    pub fn rename_to(&self, path: &Path) {
        let named = Named::of(path, self.is_dir());
        *self.imp().path.borrow_mut() = path.to_path_buf();
        self.imp().is_dot.set(named.name.starts_with('.'));
        *self.imp().sort_key.borrow_mut() = crate::model::sort::natural_key(&named.name);
        *self.imp().folder_key.borrow_mut() = format!("\u{1}{}", self.imp().sort_key.borrow());
        self.set_name(named.name);
        self.set_mime_type(named.mime_type);
        self.set_type_text(named.type_text);
        self.show_link_columns();
    }

    // The separator sorts before names, so a folder's files precede its subfolders' files.
    pub fn set_flat_folder(&self, rel_dir: String) {
        let key = format!(
            "{}\u{1}{}",
            crate::model::sort::natural_key(&rel_dir),
            self.imp().sort_key.borrow()
        );
        *self.imp().folder_key.borrow_mut() = key;
        self.set_rel_dir(rel_dir);
    }

    pub fn path(&self) -> PathBuf {
        self.imp().path.borrow().clone()
    }

    pub fn link_kind(&self) -> LinkKind {
        LinkKind::from_u32(self.imp().link.get())
    }

    pub(crate) fn set_link_target(&self, target: &crate::headless::stat_helper::LinkTarget) {
        use crate::headless::stat_helper::LinkTarget as T;
        let raw = crate::config::get().columns.raw_types;
        let (kind, size, type_text) = match target {
            T::Dir => {
                let named = Named::with_types(Path::new(""), true, raw);
                (LinkKind::Dir, None, named.type_text)
            }
            T::File { name, size } => {
                let named = Named::with_types(Path::new(name), false, raw);
                *self.imp().link_mime.borrow_mut() = named.mime_type;
                (LinkKind::File, Some(*size), named.type_text)
            }
            T::Broken => (LinkKind::Broken, None, String::new()),
        };
        *self.imp().link_type_text.borrow_mut() = match (kind, raw) {
            (LinkKind::Broken, true) => "inode/symlink".to_string(),
            (LinkKind::Broken, false) => crate::strings::TYPE_BROKEN_LINK.to_string(),
            (_, true) => type_text,
            (_, false) => crate::strings::type_label_link(&type_text),
        };
        self.imp().link_size.set(size);
        self.set_link(kind as u32);
        self.show_link_columns();
    }

    fn show_link_columns(&self) {
        if self.link_kind() == LinkKind::No {
            return;
        }
        let label = self.imp().link_type_text.borrow().clone();
        if !label.is_empty() && *self.imp().type_text.borrow() != label {
            self.set_type_text(label);
        }
        let size = self.imp().link_size.get().unwrap_or(0);
        self.set_size(size);
        self.set_size_text(format_size(size));
    }

    pub(crate) fn link_tried(&self) -> bool {
        self.imp().link_tried.get()
    }

    pub(crate) fn mark_link_tried(&self) {
        self.imp().link_tried.set(true);
    }

    pub fn sorts_as_dir(&self) -> bool {
        *self.imp().is_dir.borrow() || self.link_kind() == LinkKind::Dir
    }

    pub fn icon_mime(&self) -> String {
        match self.link_kind() {
            LinkKind::No => self.mime_type(),
            LinkKind::Dir => "inode/directory".into(),
            LinkKind::File => self.imp().link_mime.borrow().clone(),
            LinkKind::Unknown | LinkKind::Broken => "inode/symlink".into(),
        }
    }

    pub fn hit_rank(&self) -> u32 {
        self.imp().hit_rank.get()
    }

    pub(crate) fn set_hit_rank(&self, rank: u32) {
        self.imp().hit_rank.set(rank);
    }

    pub(crate) fn sort_key_of(&self, key: &str) -> (super::sorted::Key, bool) {
        use super::sorted::Key;
        let imp = self.imp();
        let key = match key {
            "size" => Key::Size(*imp.size.borrow()),
            "mtime" => Key::Time(*imp.mtime.borrow()),
            "name" => Key::Text(imp.sort_key.borrow().clone()),
            "folder" => Key::Text(imp.folder_key.borrow().clone()),
            "type" => Key::Text(imp.type_text.borrow().to_lowercase()),
            "info" => Key::Info(imp.info_key.get()),
            "git" => Key::Text(imp.git_symbol.borrow().clone()),
            "acl" => Key::Text(imp.access_text.borrow().clone()),
            _ => Key::Text(String::new()),
        };
        (key, self.sorts_as_dir())
    }

    pub fn is_dot(&self) -> bool {
        self.imp().is_dot.get()
    }

    pub fn path_is(&self, path: &Path) -> bool {
        *self.imp().path.borrow() == path
    }

    pub(crate) fn with_path<R>(&self, f: impl FnOnce(&Path) -> R) -> R {
        f(&self.imp().path.borrow())
    }

    /// Shows and keys an Info value; `None` once read with nothing to show,
    /// which the cell holds as a blank so the entry is not read again.
    pub(crate) fn set_file_info(&self, info: Option<super::file_info::Info>) {
        self.imp()
            .info_key
            .set(info.map_or_else(Default::default, super::file_info::Info::sort_key));
        self.set_info(info.map_or_else(|| " ".to_string(), super::file_info::Info::text));
    }

    /// Forgets the Info value, so the next bind reads it again.
    pub(crate) fn clear_info(&self) {
        self.imp()
            .info_key
            .set(super::file_info::InfoKey::default());
        self.set_info(String::new());
    }

    pub(crate) fn info_bound(&self) -> bool {
        self.imp().info_bound.get() > 0
    }

    pub(crate) fn bind_info(&self) {
        self.imp()
            .info_bound
            .set(self.imp().info_bound.get().saturating_add(1));
    }

    pub(crate) fn unbind_info(&self) {
        self.imp()
            .info_bound
            .set(self.imp().info_bound.get().saturating_sub(1));
    }

    pub fn meta_loaded(&self) -> bool {
        self.imp().meta_loaded.get()
    }

    pub fn invalidate_meta(&self) {
        self.imp().meta_loaded.set(false);
    }

    /// Stores a stat's size and modification time; true when either stored
    /// value changed. A folder's own length says nothing about its contents,
    /// so a folder stores no size and shows "—", the same as a flat view's
    /// folder rows; its item count is in Info.
    pub fn set_meta(&self, size: u64, mtime: i64) -> bool {
        let size = match self.link_kind() {
            LinkKind::No if self.is_dir() => 0,
            LinkKind::No => size,
            _ => self.imp().link_size.get().unwrap_or(0),
        };
        let changed = (self.size(), self.mtime()) != (size, mtime);
        self.set_size(size);
        self.set_mtime(mtime);
        self.set_size_text(format_size(size));
        self.set_mtime_text(format_mtime(mtime));
        self.imp().meta_loaded.set(true);
        changed
    }
}

struct Named {
    name: String,
    mime_type: String,
    type_text: String,
}

impl Named {
    fn of(path: &Path, is_dir: bool) -> Self {
        Self::with_types(path, is_dir, crate::config::get().columns.raw_types)
    }

    fn with_types(path: &Path, is_dir: bool, raw_types: bool) -> Self {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let mime_type = if is_dir {
            "inode/directory".to_string()
        } else {
            mime_guess::from_path(path)
                .first_or_octet_stream()
                .to_string()
        };
        let type_text = if raw_types {
            mime_type.clone()
        } else {
            crate::strings::type_label(&mime_type, &name)
        };
        Named {
            name,
            mime_type,
            type_text,
        }
    }
}

pub fn format_size(s: u64) -> String {
    if s == 0 {
        return "—".to_string();
    }
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    // Display rounds to one decimal, far coarser than the precision f64 loses above 2^53.
    #[allow(clippy::cast_precision_loss)]
    let mut v = s as f64;
    let mut i = 0;
    while v >= 1024.0 && i + 1 < UNITS.len() {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{s} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// `mtime` (seconds since the epoch) as local wall-clock time in the system
/// time zone, with the offset that zone had at that instant (DST included).
pub fn format_mtime(mtime: i64) -> String {
    format_mtime_at(mtime, local_offset_at(mtime))
}

/// The system time zone's UTC offset in seconds at `t`.
fn local_offset_at(t: i64) -> i64 {
    let zone = local_time_zone();
    let interval = zone.find_interval(glib::TimeType::Universal, t);
    if interval < 0 {
        return 0;
    }
    i64::from(zone.offset(interval))
}

static LOCAL_TIME_ZONE: std::sync::OnceLock<glib::TimeZone> = std::sync::OnceLock::new();

/// The system time zone, loaded once. Each `glib::TimeZone::local` call
/// resolves `/etc/localtime` again when `TZ` is unset, which would put a
/// `stat` per formatted row on the main loop; a held zone object answers from
/// memory.
fn local_time_zone() -> &'static glib::TimeZone {
    LOCAL_TIME_ZONE.get_or_init(glib::TimeZone::local)
}

/// Loads the system time zone, so formatting a time on the main loop never
/// touches the zone file. Call once at startup, before the main loop runs.
pub fn load_local_time_zone() {
    let _ = local_time_zone();
}

fn format_mtime_at(mtime: i64, offset_secs: i64) -> String {
    if mtime == 0 {
        return "—".to_string();
    }
    let wall = mtime.saturating_add(offset_secs);
    let days = wall.div_euclid(86_400);
    let of_day = wall.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    let (h, mi) = (of_day / 3600, of_day % 3600 / 60);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// The proleptic Gregorian date `days` after 1970-01-01, for any sign.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, d_type: DType) -> FileEntry {
        FileEntry::from_prepared(PreparedEntry::new(PathBuf::from(path), d_type, false))
    }

    #[test]
    fn a_folder_shows_no_size_and_a_file_its_length() {
        let folder = entry("/r/folder", DType::Dir);
        assert!(folder.set_meta(4096, 1_700_000_000));
        assert_eq!(folder.size(), 0, "a folder's own length is not its size");
        assert_eq!(folder.size_text(), "\u{2014}");
        let file = entry("/r/file.txt", DType::File);
        assert!(file.set_meta(4096, 1_700_000_000));
        assert_eq!(file.size(), 4096);
        assert_eq!(file.size_text(), "4.0 KiB");
    }

    #[test]
    fn the_info_column_sorts_by_the_typed_value() {
        use super::super::file_info::Info;
        let key = |info: Option<Info>| {
            let e = entry("/r/x", DType::File);
            e.set_file_info(info);
            e.sort_key_of("info").0
        };
        let items = |count| {
            Some(Info::Items {
                count,
                capped: false,
            })
        };
        assert!(key(items(9)) < key(items(10)), "9 items before 10 items");
        assert!(
            key(Some(Info::Duration { secs: 222 })) < key(Some(Info::Duration { secs: 5025 })),
            "3:42 min before 1:23:45 h"
        );
        assert!(
            key(Some(Info::Pixels {
                width: 800,
                height: 600
            })) < key(Some(Info::Pixels {
                width: 1920,
                height: 1080
            })),
            "800 × 600 before 1920 × 1080"
        );
        assert!(key(None) < key(items(0)), "no value first");
        let cleared = entry("/r/y", DType::File);
        cleared.set_file_info(items(5));
        cleared.clear_info();
        assert_eq!(cleared.sort_key_of("info").0, key(None));
        assert_eq!(cleared.info(), "");
    }

    #[test]
    fn set_meta_reports_a_change_of_what_it_stores() {
        let folder = entry("/r/folder", DType::Dir);
        assert!(folder.set_meta(4096, 10));
        assert!(!folder.set_meta(4096, 10), "the same stat changes nothing");
        assert!(
            !folder.set_meta(8192, 10),
            "a folder's length is not stored, so its change is none"
        );
        assert!(folder.set_meta(8192, 11), "a new modification time is");
        let file = entry("/r/file.txt", DType::File);
        assert!(file.set_meta(1, 10));
        assert!(file.set_meta(2, 10), "a file's new length is a change");
    }

    #[test]
    fn times_before_1970_show_their_real_date() {
        assert_eq!(format_mtime_at(-1, 0), "1969-12-31 23:59");
        assert_eq!(format_mtime_at(-31_536_000, 0), "1969-01-01 00:00");
        assert_eq!(format_mtime_at(951_782_400, 0), "2000-02-29 00:00");
        assert_eq!(
            format_mtime(0),
            "\u{2014}",
            "0 is the unknown time of a failed stat"
        );
    }

    #[test]
    fn times_show_in_the_given_utc_offset() {
        assert_eq!(format_mtime_at(0, 3600), "\u{2014}", "0 stays unknown");
        assert_eq!(format_mtime_at(1, 3600), "1970-01-01 01:00");
        assert_eq!(
            format_mtime_at(951_782_400, -18_000),
            "2000-02-28 19:00",
            "a negative offset steps back over a leap day"
        );
        assert_eq!(
            format_mtime_at(-1, 19_800),
            "1970-01-01 05:29",
            "a pre-1970 time in a half-hour zone"
        );
        assert_eq!(
            format_mtime_at(-31_536_000, -3600),
            "1968-12-31 23:00",
            "a pre-1970 time across a year boundary"
        );
    }

    #[test]
    fn format_mtime_uses_the_system_time_zone() {
        for t in [-31_536_000, 951_782_400, 1_719_792_000] {
            let Ok(local) = glib::DateTime::from_unix_local(t) else {
                panic!("GLib represents {t}");
            };
            let Ok(expected) = local.format("%Y-%m-%d %H:%M") else {
                panic!("GLib formats {t}");
            };
            assert_eq!(format_mtime(t), expected.as_str(), "at {t}");
        }
    }
}
