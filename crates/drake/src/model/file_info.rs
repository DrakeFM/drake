use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::core::effect::EffectId;
use std::sync::Mutex;
use std::time::Duration;

use std::sync::LazyLock;

use super::{FileEntry, ListOwner};

const MAX_DIR_ITEMS: u64 = crate::tuning::info::MAX_DIR_ITEMS as u64;
const MAX_TEXT_BYTES: u64 = crate::tuning::info::MAX_TEXT_MIB as u64 * 1024 * 1024;

fn content_io_deadline() -> Duration {
    crate::config::get().timeouts.content_io()
}

fn tool_deadline() -> Duration {
    crate::config::get().timeouts.tool()
}

static CACHE: LazyLock<Mutex<Option<rusqlite::Connection>>> =
    LazyLock::new(|| Mutex::new(crate::db::open_info_cache().ok()));

/// Extractions in flight, one per list and path: lists showing the same path each
/// get their own, so one list's unbind or navigation never cancels another's.
#[derive(Default)]
struct Pending(HashMap<(ListOwner, PathBuf), EffectId>);

impl Pending {
    /// Records a new extraction; false when this list already has one for `path`.
    fn claim(&mut self, window_id: ListOwner, path: &Path, id: EffectId) -> bool {
        match self.0.entry((window_id, path.to_path_buf())) {
            std::collections::hash_map::Entry::Occupied(_) => false,
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(id);
                true
            }
        }
    }

    /// Forgets this list's extraction for `path`, returning it for cancellation.
    fn release(&mut self, window_id: ListOwner, path: &Path) -> Option<EffectId> {
        self.0.remove(&(window_id, path.to_path_buf()))
    }

    /// True, and forgotten, when `id` is still this list's extraction for `path`.
    fn finish(&mut self, window_id: ListOwner, path: &Path, id: EffectId) -> bool {
        let key = (window_id, path.to_path_buf());
        if self.0.get(&key) == Some(&id) {
            self.0.remove(&key);
            true
        } else {
            false
        }
    }

    /// Forgets every extraction of the list, returning them for cancellation.
    fn cancel_list(&mut self, window_id: ListOwner) -> Vec<EffectId> {
        let ids = self
            .0
            .iter()
            .filter(|((w, _), _)| *w == window_id)
            .map(|(_, id)| *id)
            .collect();
        self.0.retain(|(w, _), _| *w != window_id);
        ids
    }
}

thread_local! {
    static PENDING: RefCell<Pending> = RefCell::new(Pending::default());
}

pub fn cancel_list(window_id: ListOwner) {
    let ids = PENDING.with(|p| p.borrow_mut().cancel_list(window_id));
    if !ids.is_empty() {
        tracing::debug!(
            window_id = window_id.window,
            list = window_id.list,
            n = ids.len(),
            "file_info: cancelled pending extractions"
        );
    }
    for id in ids {
        crate::SCHEDULER.cancel(id);
    }
}

pub fn release(path: &std::path::Path, window_id: ListOwner) {
    let id = PENDING.with(|p| p.borrow_mut().release(window_id, path));
    if let Some(id) = id {
        tracing::debug!(path = %path.display(), "info: released on unbind");
        crate::SCHEDULER.cancel(id);
    }
}

pub fn request(entry: &FileEntry, window_id: ListOwner) {
    if !entry.info().is_empty() {
        return;
    }
    let path = entry.path();
    let eid = crate::SCHEDULER.next_id();
    if !PENDING.with(|p| p.borrow_mut().claim(window_id, &path, eid)) {
        return;
    }

    let mime = entry.mime_type();
    let is_dir = entry.is_dir();

    let (tx, rx) = async_channel::bounded::<Option<Info>>(1);
    use crate::core::effect::{EffectClass, EffectMeta, EffectOutcome, EffectState, Priority};
    crate::window::arm_effect_row(
        window_id.window,
        eid,
        crate::core::effect::EffectKind::Details,
    );
    let meta = EffectMeta {
        id: eid,
        class: EffectClass::Read,
        priority: Priority::Background,
        deadline: None,
        label: crate::strings::msg_reading_info(&path),
        window: Some(window_id.window),
    };
    crate::SCHEDULER.submit(meta, {
        let path = path.clone();
        async move {
            let (mtime, size) = match super::stat_helper::stat_one(&path).await {
                Some((size, mtime)) => (mtime, size),
                None => (0, 0),
            };
            let info = cached_or_compute(&path, &mime, is_dir, mtime, size).await;
            let _ = tx.send(info).await;
            EffectState::Done(EffectOutcome::Unit)
        }
    });

    let entry = entry.clone();
    gtk4::glib::spawn_future_local(async move {
        let result = rx.recv().await;
        let current = PENDING.with(|p| p.borrow_mut().finish(window_id, &entry.path(), eid));
        if current {
            if let Ok(info) = result {
                entry.set_file_info(info);
            }
        }
    });
}

async fn cached_or_compute(
    path: &Path,
    mime: &str,
    is_dir: bool,
    mtime: i64,
    size: u64,
) -> Option<Info> {
    let lookup = path.to_path_buf();
    let hit = tokio::task::spawn_blocking(move || {
        with_cache(|c| crate::db::file_info_load(c, &lookup, mtime, size)).flatten()
    })
    .await
    .ok()
    .flatten();
    if let Some(stored) = hit {
        if stored.is_empty() {
            return None;
        }
        if let Some(info) = Info::decode(&stored) {
            return Some(info);
        }
        tracing::warn!(path = %path.display(), stored, "file_info: unreadable cached value, read again");
    }

    let info = compute(path, mime, is_dir).await;

    let (store, stored) = (path.to_path_buf(), Info::encode(info));
    let _ = tokio::task::spawn_blocking(move || {
        with_cache(|c| crate::db::file_info_save(c, &store, mtime, size, &stored));
    })
    .await;
    info
}

/// Runs `f` on the cache connection; `None` when there is no cache. A poisoned lock
/// means a panic under it, and the cache only saves recomputation, so it is skipped.
fn with_cache<T>(f: impl FnOnce(&rusqlite::Connection) -> T) -> Option<T> {
    let guard = CACHE.lock().ok()?;
    guard.as_ref().map(f)
}

async fn compute(path: &Path, mime: &str, is_dir: bool) -> Option<Info> {
    if is_dir {
        return with_content_deadline(dir_items(path)).await;
    }
    if mime.starts_with("image/") {
        return with_content_deadline(image_dimensions(path)).await;
    }
    if mime.starts_with("audio/") || mime.starts_with("video/") {
        return media_duration(path).await;
    }
    if mime == "application/pdf" {
        return pdf_pages(path).await;
    }
    if mime.starts_with("text/")
        || matches!(
            mime,
            "application/json" | "application/xml" | "application/toml"
        )
    {
        return with_content_deadline(text_lines(path)).await;
    }
    None
}

async fn with_content_deadline(
    fut: impl std::future::Future<Output = Option<Info>>,
) -> Option<Info> {
    if let Ok(info) = tokio::time::timeout(content_io_deadline(), fut).await {
        info
    } else {
        tracing::debug!("file_info: content read hit timeouts.content_io_ms — blank");
        None
    }
}

async fn dir_items(path: &Path) -> Option<Info> {
    let mut rd = tokio::fs::read_dir(path).await.ok()?;
    let mut n = 0u64;
    while let Ok(Some(_)) = rd.next_entry().await {
        n += 1;
        if n >= MAX_DIR_ITEMS {
            return Some(Info::Items {
                count: MAX_DIR_ITEMS,
                capped: true,
            });
        }
    }
    Some(Info::Items {
        count: n,
        capped: false,
    })
}

async fn image_dimensions(path: &Path) -> Option<Info> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let d = imagesize::size(&path).ok()?;
        Some(Info::Pixels {
            width: u64::try_from(d.width).ok()?,
            height: u64::try_from(d.height).ok()?,
        })
    })
    .await
    .ok()
    .flatten()
}

async fn text_lines(path: &Path) -> Option<Info> {
    use tokio::io::AsyncReadExt;
    let f = tokio::fs::File::open(path).await.ok()?;
    let mut reader = tokio::io::BufReader::with_capacity(64 * 1024, f);
    // Keep the 64 KiB buffer off the deeply nested async future's stack.
    let mut buf = vec![0u8; 64 * 1024];
    let mut lines = 0u64;
    let mut total = 0u64;
    let mut last_byte = b'\n';
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                // A plain count keeps the crate free of a bytecount dependency for 64 KiB reads.
                #[allow(clippy::naive_bytecount)]
                let newlines = buf[..n].iter().filter(|&&b| b == b'\n').count();
                lines += newlines as u64;
                last_byte = buf[n - 1];
                total += n as u64;
                if total >= MAX_TEXT_BYTES {
                    return Some(Info::Lines {
                        count: lines,
                        capped: true,
                    });
                }
            }
            Err(_) => return None,
        }
    }
    if total > 0 && last_byte != b'\n' {
        // A final line without a newline still counts.
        lines += 1;
    }
    Some(Info::Lines {
        count: lines,
        capped: false,
    })
}

/// The command must kill its child on drop so a timeout reclaims the work.
async fn tool_output(
    mut cmd: tokio::process::Command,
) -> Option<std::io::Result<std::process::Output>> {
    if let Ok(res) = tokio::time::timeout(tool_deadline(), cmd.output()).await {
        Some(res)
    } else {
        tracing::debug!("file_info: external tool hit timeouts.tool_ms — killed");
        None
    }
}

async fn pdf_pages(path: &Path) -> Option<Info> {
    let mut cmd = tokio::process::Command::new("pdfinfo");
    cmd.arg(path).kill_on_drop(true);
    let out = tool_output(cmd).await?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Pages:") {
            if let Ok(count) = rest.trim().parse::<u64>() {
                return Some(Info::Pages { count });
            }
        }
    }
    None
}

async fn media_duration(path: &Path) -> Option<Info> {
    let secs = match ffprobe_duration(path).await {
        Some(secs) => secs,
        None => gst_discoverer_duration(path).await?,
    };
    Some(Info::Duration {
        secs: whole_seconds(secs),
    })
}

async fn ffprobe_duration(path: &Path) -> Option<f64> {
    let mut cmd = tokio::process::Command::new("ffprobe");
    cmd.args(["-v", "error", "-print_format", "json", "-show_format"])
        .arg(path)
        .kill_on_drop(true);
    let out = tool_output(cmd).await?.ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v["format"]["duration"].as_str()?.parse::<f64>().ok()
}

async fn gst_discoverer_duration(path: &Path) -> Option<f64> {
    let mut cmd = tokio::process::Command::new("gst-discoverer-1.0");
    cmd.arg(path).kill_on_drop(true);
    let out = tool_output(cmd).await?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("Duration:"))?;
    let hms = line.split_once(':').map(|(_, r)| r.trim())?;
    let mut parts = hms.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.split('.').next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s)
}

/// A tool's duration in whole seconds, rounded.
fn whole_seconds(secs: f64) -> u64 {
    // Float-to-int `as` saturates and maps NaN and negative tool output to 0, the wanted clamp.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let total = secs.round() as u64;
    total
}

fn format_duration(total: u64) -> String {
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        crate::strings::info_duration_hours(h, m, s)
    } else {
        crate::strings::info_duration_minutes(m, s)
    }
}

/// What the Info column knows about an entry: the cell shows [`Info::text`],
/// the column sorts by [`Info::sort_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Info {
    /// A folder's entries; `capped` when counting stopped at the limit.
    Items {
        count: u64,
        capped: bool,
    },
    /// A text file's lines; `capped` when reading stopped at the size limit.
    Lines {
        count: u64,
        capped: bool,
    },
    Pixels {
        width: u64,
        height: u64,
    },
    Duration {
        secs: u64,
    },
    Pages {
        count: u64,
    },
}

/// The Info column's sort key: the kind first, so a mixed folder groups its
/// item counts, line counts, image sizes, durations and page counts in that
/// order, then the kind's numbers. An entry without a value (not read yet, or
/// nothing to show) has the zero key and sorts before every kind, as an
/// empty Size does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct InfoKey {
    kind: u8,
    first: u64,
    second: u64,
}

impl Info {
    pub(crate) fn sort_key(self) -> InfoKey {
        let (kind, first, second) = match self {
            Self::Items { count, capped } => (1, count, u64::from(capped)),
            Self::Lines { count, capped } => (2, count, u64::from(capped)),
            // By area, then width: 1920 × 1080 after 1080 × 1920.
            Self::Pixels { width, height } => (3, width.saturating_mul(height), width),
            Self::Duration { secs } => (4, secs, 0),
            Self::Pages { count } => (5, count, 0),
        };
        InfoKey {
            kind,
            first,
            second,
        }
    }

    pub(crate) fn text(self) -> String {
        use crate::strings;
        match self {
            Self::Items {
                count,
                capped: true,
            } => strings::info_items_capped(&group_thousands(count)),
            Self::Items { count: 1, .. } => strings::INFO_ONE_ITEM.to_string(),
            Self::Items { count, .. } => strings::info_items(&group_thousands(count)),
            Self::Lines {
                count,
                capped: true,
            } => strings::info_lines_capped(&group_thousands(count)),
            Self::Lines { count: 1, .. } => strings::INFO_ONE_LINE.to_string(),
            Self::Lines { count, .. } => strings::info_lines(&group_thousands(count)),
            Self::Pixels { width, height } => strings::info_dimensions_px(width, height),
            Self::Duration { secs } => format_duration(secs),
            Self::Pages { count: 1 } => strings::INFO_ONE_PAGE.to_string(),
            Self::Pages { count } => strings::info_pages(count),
        }
    }

    /// The cache's form of a value: a kind tag and its numbers, or empty for
    /// no value. The cache keeps values, not wording, so the text follows
    /// the strings of the running build.
    fn encode(info: Option<Self>) -> String {
        match info {
            None => String::new(),
            Some(Self::Items { count, capped }) => format!("items {count} {}", u8::from(capped)),
            Some(Self::Lines { count, capped }) => format!("lines {count} {}", u8::from(capped)),
            Some(Self::Pixels { width, height }) => format!("px {width} {height}"),
            Some(Self::Duration { secs }) => format!("secs {secs}"),
            Some(Self::Pages { count }) => format!("pages {count}"),
        }
    }

    /// The value [`encode`](Info::encode) stored; `None` for text that is
    /// no stored value, the empty "no value" included.
    fn decode(stored: &str) -> Option<Self> {
        let mut words = stored.split(' ');
        let tag = words.next()?;
        let numbers: Vec<u64> = words.map(str::parse).collect::<Result<_, _>>().ok()?;
        let flag = |n: u64| match n {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
        let info = match (tag, numbers.as_slice()) {
            ("items", &[count, capped]) => Self::Items {
                count,
                capped: flag(capped)?,
            },
            ("lines", &[count, capped]) => Self::Lines {
                count,
                capped: flag(capped)?,
            },
            ("px", &[width, height]) => Self::Pixels { width, height },
            ("secs", &[secs]) => Self::Duration { secs },
            ("pages", &[count]) => Self::Pages { count },
            _ => return None,
        };
        Some(info)
    }
}

fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    fn list(window: u32, list: u64) -> ListOwner {
        ListOwner { window, list }
    }

    #[test]
    fn two_windows_keep_their_own_extraction_for_one_path() {
        let path = Path::new("/r/shared.txt");
        let mut p = Pending::default();
        assert!(p.claim(list(1, 1), path, EffectId(10)));
        assert!(
            p.claim(list(2, 2), path, EffectId(20)),
            "the second window gets its own"
        );
        assert_eq!(p.release(list(1, 1), path), Some(EffectId(10)));
        assert!(
            p.finish(list(2, 2), path, EffectId(20)),
            "window 1's unbind left window 2's alone"
        );
        assert!(p.claim(list(3, 3), path, EffectId(30)));
        assert_eq!(p.cancel_list(list(4, 4)), Vec::<EffectId>::new());
        assert_eq!(p.cancel_list(list(3, 3)), vec![EffectId(30)]);
    }

    #[test]
    fn one_list_moving_on_keeps_the_other_lists_extractions() {
        let path = Path::new("/r/shared.txt");
        let other = Path::new("/r/other.txt");
        let mut p = Pending::default();
        assert!(p.claim(list(1, 1), path, EffectId(10)));
        assert!(
            p.claim(list(1, 2), path, EffectId(20)),
            "the second list of the window gets its own"
        );
        assert!(p.claim(list(1, 2), other, EffectId(21)));
        assert_eq!(p.cancel_list(list(1, 1)), vec![EffectId(10)]);
        assert!(
            p.finish(list(1, 2), path, EffectId(20)),
            "the first list's navigation left the second list's alone"
        );
        assert!(p.finish(list(1, 2), other, EffectId(21)));
    }

    use super::*;

    #[test]
    fn duration_formats() {
        assert_eq!(format_duration(whole_seconds(225.4)), "3:45 min");
        assert_eq!(format_duration(whole_seconds(5025.0)), "1:23:45 h");
        assert_eq!(format_duration(whole_seconds(2.0)), "0:02 min");
        assert_eq!(whole_seconds(f64::NAN), 0);
        assert_eq!(whole_seconds(-3.0), 0);
    }

    fn items(count: u64) -> Info {
        Info::Items {
            count,
            capped: false,
        }
    }

    fn lines(count: u64) -> Info {
        Info::Lines {
            count,
            capped: false,
        }
    }

    #[test]
    fn info_texts_keep_their_wording() {
        assert_eq!(items(1).text(), "1 item");
        assert_eq!(items(38).text(), "38 items");
        assert_eq!(
            Info::Items {
                count: 50_000,
                capped: true
            }
            .text(),
            "> 50,000 items"
        );
        assert_eq!(lines(1).text(), "1 line");
        assert_eq!(lines(1204).text(), "1,204 lines");
        assert_eq!(
            Info::Lines {
                count: 9,
                capped: true
            }
            .text(),
            "> 9 lines"
        );
        assert_eq!(
            Info::Pixels {
                width: 1920,
                height: 1080
            }
            .text(),
            "1920 × 1080 px"
        );
        assert_eq!(Info::Duration { secs: 222 }.text(), "3:42 min");
        assert_eq!(Info::Duration { secs: 5025 }.text(), "1:23:45 h");
        assert_eq!(Info::Pages { count: 1 }.text(), "1 page");
        assert_eq!(Info::Pages { count: 12 }.text(), "12 pages");
    }

    #[test]
    fn info_sorts_by_number_within_a_kind() {
        let ascending =
            |values: &[Info]| values.windows(2).all(|w| w[0].sort_key() < w[1].sort_key());
        assert!(ascending(&[items(1), items(9), items(10), items(1204)]));
        assert!(ascending(&[
            items(50_000),
            Info::Items {
                count: 50_000,
                capped: true
            }
        ]));
        assert!(ascending(&[lines(2), lines(98), lines(1204)]));
        assert!(ascending(&[
            Info::Pixels {
                width: 640,
                height: 480
            },
            Info::Pixels {
                width: 800,
                height: 600
            },
            Info::Pixels {
                width: 1080,
                height: 1920
            },
            Info::Pixels {
                width: 1920,
                height: 1080
            },
        ]));
        assert!(ascending(&[
            Info::Duration { secs: 59 },
            Info::Duration { secs: 222 },
            Info::Duration { secs: 5025 },
        ]));
        assert!(ascending(&[
            Info::Pages { count: 2 },
            Info::Pages { count: 12 }
        ]));
    }

    #[test]
    fn info_groups_kinds_in_a_fixed_order() {
        let groups = [
            items(u64::MAX),
            lines(0),
            lines(u64::MAX),
            Info::Pixels {
                width: 0,
                height: 0,
            },
            Info::Pixels {
                width: u64::MAX,
                height: u64::MAX,
            },
            Info::Duration { secs: 0 },
            Info::Duration { secs: u64::MAX },
            Info::Pages { count: 0 },
        ];
        assert!(groups.windows(2).all(|w| w[0].sort_key() < w[1].sort_key()));
        assert!(
            InfoKey::default() < items(0).sort_key(),
            "no value sorts before every kind"
        );
    }

    #[test]
    fn info_values_round_trip_through_the_cache() {
        assert_eq!(Info::encode(None), "", "no value is stored empty");
        let values = [
            Some(items(0)),
            Some(Info::Items {
                count: 50_000,
                capped: true,
            }),
            Some(lines(1204)),
            Some(Info::Lines {
                count: u64::MAX,
                capped: true,
            }),
            Some(Info::Pixels {
                width: 1920,
                height: 1080,
            }),
            Some(Info::Duration { secs: 5025 }),
            Some(Info::Pages { count: 12 }),
        ];
        for value in values {
            assert_eq!(Info::decode(&Info::encode(value)), value, "{value:?}");
        }
        for stored in [
            "",
            "38 items",
            "items",
            "items 3",
            "items 3 2",
            "items -3 0",
            "px 1 2 3",
            "pages x",
            "secs 1 ",
            "lines  4 0",
        ] {
            assert_eq!(Info::decode(stored), None, "{stored:?} is no stored value");
        }
    }

    #[test]
    fn thousands_grouping() {
        assert_eq!(group_thousands(7), "7");
        assert_eq!(group_thousands(1204), "1,204");
        assert_eq!(group_thousands(1_234_567), "1,234,567");
    }
}
