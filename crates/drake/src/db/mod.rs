use rusqlite::{params, Connection, Result};
use std::path::Path;

/// The database file in Drake's data folder, created on demand. Without a home folder
/// or a writable data folder there is none, and callers carry on without stored state.
fn db_path() -> Result<std::path::PathBuf> {
    let cant_open = |message: String| {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some(message),
        )
    };
    xdg::BaseDirectories::with_prefix("drake")
        .map_err(|e| cant_open(format!("no data folder: {e}")))?
        .place_data_file("drake.db")
        .map_err(|e| cant_open(format!("cannot create the data folder: {e}")))
}

pub fn open() -> Result<Connection> {
    let db_path = db_path()?;
    let conn = Connection::open(db_path)?;
    // WAL lets main-thread reads see committed snapshots during cache writes;
    // the timeout covers rare writer contention.
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=500;")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS folder_memory (
            path     TEXT PRIMARY KEY,
            sort_col TEXT NOT NULL DEFAULT 'name',
            sort_dir TEXT NOT NULL DEFAULT 'asc'
        );",
    )?;
    create_ui_state(&conn)?;
    Ok(conn)
}

fn create_ui_state(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_state (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );",
    )
}

/// Rows stored under another version are cache misses; bump it when the
/// stored value form (`file_info::Info::encode`) or what is extracted changes.
pub const FILE_INFO_VERSION: i64 = 3;

/// SQLite integers are signed; sizes beyond `i64::MAX` saturate, the same way on load and save.
fn size_key(size: u64) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

/// The file-info cache has its own connection because `Connection` is `Send` but not `Sync`.
pub fn open_info_cache() -> Result<Connection> {
    let db_path = db_path()?;
    let conn = Connection::open(db_path)?;
    conn.busy_timeout(std::time::Duration::from_millis(500))?;
    conn.execute_batch("PRAGMA journal_mode=WAL;")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS file_info (
            path    TEXT PRIMARY KEY,
            mtime   INTEGER NOT NULL,
            size    INTEGER NOT NULL,
            info    TEXT NOT NULL,
            version INTEGER NOT NULL DEFAULT 1
        );",
    )?;
    let _ = conn.execute(
        "ALTER TABLE file_info ADD COLUMN version INTEGER NOT NULL DEFAULT 1",
        [],
    );
    Ok(conn)
}

pub fn file_info_load(conn: &Connection, path: &Path, mtime: i64, size: u64) -> Option<String> {
    let key = path.to_string_lossy();
    conn.query_row(
        "SELECT info FROM file_info
         WHERE path = ?1 AND mtime = ?2 AND size = ?3 AND version = ?4",
        params![key.as_ref(), mtime, size_key(size), FILE_INFO_VERSION],
        |row| row.get(0),
    )
    .ok()
}

pub fn file_info_save(conn: &Connection, path: &Path, mtime: i64, size: u64, info: &str) {
    let key = path.to_string_lossy();
    conn.execute(
        "INSERT INTO file_info (path, mtime, size, info, version)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(path) DO UPDATE SET mtime = ?2, size = ?3, info = ?4, version = ?5",
        params![key.as_ref(), mtime, size_key(size), info, FILE_INFO_VERSION],
    )
    .ok();
}

pub fn folder_memory_load(conn: &Connection, path: &Path) -> (String, String) {
    let key = path.to_string_lossy();
    conn.query_row(
        "SELECT sort_col, sort_dir FROM folder_memory WHERE path = ?1",
        params![key.as_ref()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap_or_else(|_| ("name".to_string(), "asc".to_string()))
}

pub fn folder_memory_save(conn: &Connection, path: &Path, sort_col: &str, sort_dir: &str) {
    let key = path.to_string_lossy();
    conn.execute(
        "INSERT INTO folder_memory (path, sort_col, sort_dir) VALUES (?1, ?2, ?3)
         ON CONFLICT(path) DO UPDATE SET sort_col = ?2, sort_dir = ?3",
        params![key.as_ref(), sort_col, sort_dir],
    )
    .ok();
}

/// Worker variants open their own connection because `Connection` is `Send`
/// but not `Sync`. Loads fall back to `name`/`asc` on open errors; saves do nothing.
pub fn folder_memory_load_owned(path: &Path) -> (String, String) {
    match open() {
        Ok(conn) => folder_memory_load(&conn, path),
        Err(_) => ("name".to_string(), "asc".to_string()),
    }
}

pub fn folder_memory_save_owned(path: &Path, sort_col: &str, sort_dir: &str) {
    if let Ok(conn) = open() {
        folder_memory_save(&conn, path, sort_col, sort_dir);
    }
}

pub fn ui_state_load(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        "SELECT value FROM ui_state WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .ok()
}

pub fn ui_state_save(conn: &Connection, key: &str, value: &str) {
    conn.execute(
        "INSERT INTO ui_state (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = ?2",
        params![key, value],
    )
    .ok();
}

pub fn ui_state_load_owned(key: &str) -> Option<String> {
    open().ok().and_then(|conn| ui_state_load(&conn, key))
}

pub fn ui_state_save_owned(key: &str, value: &str) {
    if let Ok(conn) = open() {
        ui_state_save(&conn, key, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_state_round_trips_and_overwrites() {
        let conn = Connection::open_in_memory().unwrap();
        create_ui_state(&conn).unwrap();
        assert_eq!(ui_state_load(&conn, "preview_width_px"), None);
        ui_state_save(&conn, "preview_width_px", "420");
        assert_eq!(
            ui_state_load(&conn, "preview_width_px").as_deref(),
            Some("420")
        );
        ui_state_save(&conn, "preview_width_px", "512");
        assert_eq!(
            ui_state_load(&conn, "preview_width_px").as_deref(),
            Some("512")
        );
    }
}
