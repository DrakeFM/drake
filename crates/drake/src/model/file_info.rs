use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::core::effect::EffectId;
use std::sync::Mutex;
use std::time::Duration;

use std::sync::LazyLock;

use super::{FileEntry, ListOwner};

const MAX_DIR_ITEMS: usize = crate::tuning::info::MAX_DIR_ITEMS;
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

    let (tx, rx) = async_channel::bounded::<String>(1);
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
                entry.set_info(if info.is_empty() {
                    " ".to_string()
                } else {
                    info
                });
            }
        }
    });
}

async fn cached_or_compute(path: &Path, mime: &str, is_dir: bool, mtime: i64, size: u64) -> String {
    let lookup = path.to_path_buf();
    let hit = tokio::task::spawn_blocking(move || {
        with_cache(|c| crate::db::file_info_load(c, &lookup, mtime, size)).flatten()
    })
    .await
    .ok()
    .flatten();
    if let Some(hit) = hit {
        return hit;
    }

    let info = compute(path, mime, is_dir).await;

    let (store, stored) = (path.to_path_buf(), info.clone());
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

async fn compute(path: &Path, mime: &str, is_dir: bool) -> String {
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
    String::new()
}

async fn with_content_deadline(fut: impl std::future::Future<Output = String>) -> String {
    if let Ok(s) = tokio::time::timeout(content_io_deadline(), fut).await {
        s
    } else {
        tracing::debug!("file_info: content read hit timeouts.content_io_ms — blank");
        String::new()
    }
}

async fn dir_items(path: &Path) -> String {
    let Ok(mut rd) = tokio::fs::read_dir(path).await else {
        return String::new();
    };
    let mut n = 0usize;
    while let Ok(Some(_)) = rd.next_entry().await {
        n += 1;
        if n >= MAX_DIR_ITEMS {
            return crate::strings::info_items_capped(&group_thousands(MAX_DIR_ITEMS));
        }
    }
    match n {
        1 => crate::strings::INFO_ONE_ITEM.to_string(),
        _ => crate::strings::info_items(&group_thousands(n)),
    }
}

async fn image_dimensions(path: &Path) -> String {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || match imagesize::size(&path) {
        Ok(d) => crate::strings::info_dimensions_px(d.width, d.height),
        Err(_) => String::new(),
    })
    .await
    .unwrap_or_default()
}

async fn text_lines(path: &Path) -> String {
    use tokio::io::AsyncReadExt;
    let Ok(f) = tokio::fs::File::open(path).await else {
        return String::new();
    };
    let mut reader = tokio::io::BufReader::with_capacity(64 * 1024, f);
    // Keep the 64 KiB buffer off the deeply nested async future's stack.
    let mut buf = vec![0u8; 64 * 1024];
    let mut lines = 0usize;
    let mut total = 0u64;
    let mut last_byte = b'\n';
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                // A plain count keeps the crate free of a bytecount dependency for 64 KiB reads.
                #[allow(clippy::naive_bytecount)]
                let newlines = buf[..n].iter().filter(|&&b| b == b'\n').count();
                lines += newlines;
                last_byte = buf[n - 1];
                total += n as u64;
                if total >= MAX_TEXT_BYTES {
                    return crate::strings::info_lines_capped(&group_thousands(lines));
                }
            }
            Err(_) => return String::new(),
        }
    }
    if total > 0 && last_byte != b'\n' {
        // A final line without a newline still counts.
        lines += 1;
    }
    match lines {
        1 => crate::strings::INFO_ONE_LINE.to_string(),
        _ => crate::strings::info_lines(&group_thousands(lines)),
    }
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

async fn pdf_pages(path: &Path) -> String {
    let mut cmd = tokio::process::Command::new("pdfinfo");
    cmd.arg(path).kill_on_drop(true);
    let Some(Ok(out)) = tool_output(cmd).await else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Pages:") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                return match n {
                    1 => crate::strings::INFO_ONE_PAGE.to_string(),
                    _ => crate::strings::info_pages(n),
                };
            }
        }
    }
    String::new()
}

async fn media_duration(path: &Path) -> String {
    if let Some(secs) = ffprobe_duration(path).await {
        return format_duration(secs);
    }
    if let Some(secs) = gst_discoverer_duration(path).await {
        return format_duration(secs);
    }
    String::new()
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

fn format_duration(secs: f64) -> String {
    // Float-to-int `as` saturates and maps NaN and negative tool output to 0, the wanted clamp.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let total = secs.round() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        crate::strings::info_duration_hours(h, m, s)
    } else {
        crate::strings::info_duration_minutes(m, s)
    }
}

fn group_thousands(n: usize) -> String {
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
        assert_eq!(format_duration(225.4), "3:45 min");
        assert_eq!(format_duration(5025.0), "1:23:45 h");
        assert_eq!(format_duration(2.0), "0:02 min");
    }

    #[test]
    fn thousands_grouping() {
        assert_eq!(group_thousands(7), "7");
        assert_eq!(group_thousands(1204), "1,204");
        assert_eq!(group_thousands(1_234_567), "1,234,567");
    }
}
