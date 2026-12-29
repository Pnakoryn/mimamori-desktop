//! The `SQLite` store: open, migrations, settings, cache and transactions
//! (`docs/decisions/2026-12-17-38-store-schema.md`).

use std::fmt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

mod approvals;
mod downloads;
mod engine;
mod ids;
mod library;
mod planner;
mod releases;
mod rules;
mod runs;
mod series;
mod wanted;

pub use self::approvals::{
    Approval, ApprovalStatus, DECIDED_RETENTION, NewApproval, count_pending_approvals,
    decide_approval, expire_approvals, get_approval, insert_approval, list_approvals,
    reopen_approval, set_approval_note,
};
pub use self::downloads::{download_state_of, redownload_download, upsert_download};
pub use self::engine::{
    EngineTorrent, delete_engine_torrent, list_engine_torrents, upsert_engine_torrent,
};
pub use self::ids::{
    ExternalId, FIRST_ALLOCATED_ID, IdConflict, Rejection, delete_external_id, external_ids_of,
    get_external_id, held_series, list_external_ids, list_id_conflicts, list_rejections,
    new_series_id, put_external_id, record_id_conflict, reject_external_id, set_id_conflict_status,
    upsert_series,
};
pub use self::library::{
    FileOverride, LibraryRoot, LibrarySeries, OverrideKind, add_folder_title, add_library_root,
    cache_value, choose_library, delete_file_override, delete_library_folder, delete_local_file,
    download_root, keep_gone_own_folder, list_file_overrides, list_library_roots,
    list_library_series, remove_library_root, set_download_root, set_file_override, set_own_folder,
    upsert_library_folder, upsert_local_file,
};
pub use self::planner::{
    SearchState, SeriesRow, count_downloads_since, get_series_row, list_episode_history,
    list_search_states, list_series_queries, list_series_rows, list_titles, save_search_state,
};
pub use self::releases::{
    Release, ReleaseMatch, get_release, list_recent_releases, set_release_match, upsert_release,
};
pub use self::runs::{
    Run, finish_run, interrupt_runs, last_run_start, list_runs, prune_decisions, prune_runs,
    save_decisions, start_run,
};
pub use self::series::{
    AniListMedia, Relation, clear_show_mapping_auto, list_all_relations, list_anilist_media,
    list_present_file_parsed, list_series, set_show_mapping, set_show_mapping_auto,
    upsert_anilist_media,
};
pub use self::wanted::{
    Download, DownloadState, Replacement, clear_series_gates, episode_first_seen, list_downloads,
    list_library_folders, list_local_files, list_replacements, list_series_gates,
    max_release_episode, set_series_gates,
};
pub use mimamori_core::layout::ShowMapping;
pub use rules::{
    block_release, blocked_releases, create_rule, episode_groups, group_lock, group_locks,
    last_aired, list_group_priority, list_rules, lock_group_if_unset, replace_group_priority,
    set_setting_raw,
};

/// One schema migration, embedded in the binary.
pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

/// Every migration, in version order starting at 1.
pub const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "init",
    sql: include_str!("../../migrations/0001_init.sql"),
}];

/// A store failure.
#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    NotFound,
    /// A validation error; the text is shown as it is.
    Invalid(String),
    /// An episode's state differs from the one a transition expected.
    StaleTransition(String),
    /// A ledger transition the actor may not make.
    NotAllowed(String),
    /// A rule or ranking that does not compile; the text is mimamori's.
    Rules(mimamori_core::rules::Error),
    /// A message from a ported package.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sqlite(e) => write!(f, "sqlite: {e}"),
            Error::Json(e) => write!(f, "json: {e}"),
            Error::NotFound => f.write_str("not found"),
            Error::StaleTransition(d) => write!(f, "store: episode state changed: {d}"),
            Error::NotAllowed(d) => write!(f, "ledger: transition not allowed: {d}"),
            Error::Rules(e) => e.fmt(f),
            Error::Other(m) | Error::Invalid(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Sqlite(e) => Some(e),
            Error::Json(e) => Some(e),
            Error::Rules(e) => Some(e),
            Error::NotFound
            | Error::StaleTransition(_)
            | Error::NotAllowed(_)
            | Error::Invalid(_)
            | Error::Other(_) => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sqlite(e)
    }
}

impl From<mimamori_core::rules::Error> for Error {
    fn from(e: mimamori_core::rules::Error) -> Self {
        Error::Rules(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

/// The database, owning its connection.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Create or open the database file, in WAL mode, and migrate it.
    ///
    /// # Errors
    /// Fails when the file cannot be opened or a pragma or migration fails.
    pub fn open(path: &Path) -> Result<Store, Error> {
        let conn = Connection::open(path)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        Self::setup(conn)
    }

    /// Open a private in-memory database and migrate it.
    ///
    /// # Errors
    /// Fails when a pragma or migration fails.
    pub fn open_in_memory() -> Result<Store, Error> {
        Self::setup(Connection::open_in_memory()?)
    }

    fn setup(mut conn: Connection) -> Result<Store, Error> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                applied_at INTEGER NOT NULL
            )",
        )?;
        let current: u32 = conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )?;
        for m in MIGRATIONS.iter().filter(|m| m.version > current) {
            let applied_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
            let tx = conn.transaction()?;
            tx.execute_batch(m.sql)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                params![m.version, m.name, applied_at],
            )?;
            tx.commit()?;
        }
        Ok(Store { conn })
    }

    /// The underlying connection.
    #[must_use]
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// The highest applied migration version.
    ///
    /// # Errors
    /// Fails when the query fails.
    pub fn schema_version(&self) -> Result<u32, Error> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )?)
    }

    /// Run `f` in a transaction: commit on `Ok`, roll back otherwise.
    ///
    /// # Errors
    /// Returns `f`'s error, or a `SQLite` error from begin or commit.
    pub fn transaction<T>(
        &mut self,
        f: impl FnOnce(&Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let tx = self.conn.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// `transaction` for a caller with its own error type: commit on `Ok`, roll back
    /// otherwise.
    ///
    /// # Errors
    /// Returns `f`'s error, or a `SQLite` error from begin or commit.
    pub fn transaction_with<T, E: From<Error>>(
        &mut self,
        f: impl FnOnce(&Connection) -> Result<T, E>,
    ) -> Result<T, E> {
        let tx = self.conn.transaction().map_err(Error::from)?;
        let out = f(&tx)?;
        tx.commit().map_err(Error::from)?;
        Ok(out)
    }
}

/// Read a setting; `None` when the key is missing.
///
/// # Errors
/// `Error::Json` when the stored text is not JSON; `Error::Sqlite` on query failure.
pub fn get_setting(c: &Connection, key: &str) -> Result<Option<Value>, Error> {
    let raw: Option<String> = c
        .query_row(
            "SELECT value_json FROM settings WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(Error::from)
}

/// Write a setting (upsert).
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn set_setting(c: &Connection, key: &str, value: &Value, now: i64) -> Result<(), Error> {
    c.execute(
        "INSERT INTO settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json,
                                        updated_at = excluded.updated_at",
        params![key, value.to_string(), now],
    )?;
    Ok(())
}

/// Delete a setting.
///
/// # Errors
/// `Error::NotFound` when the key does not exist; `Error::Sqlite` on failure.
pub fn delete_setting(c: &Connection, key: &str) -> Result<(), Error> {
    match c.execute("DELETE FROM settings WHERE key = ?1", [key])? {
        0 => Err(Error::NotFound),
        _ => Ok(()),
    }
}

/// Read a cache entry (TEXT or BLOB) that has not expired at `now`.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn cache_get(c: &Connection, key: &str, now: i64) -> Result<Option<Vec<u8>>, Error> {
    Ok(c.query_row(
        "SELECT value FROM kv_cache WHERE key = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
        params![key, now],
        |r| {
            Ok(match r.get_ref(0)? {
                ValueRef::Text(b) | ValueRef::Blob(b) => b.to_vec(),
                _ => Vec::new(),
            })
        },
    )
    .optional()?)
}

/// Write a cache entry (upsert); `None` never expires.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn cache_set(
    c: &Connection,
    key: &str,
    value: &[u8],
    expires_at: Option<i64>,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO kv_cache (key, value, expires_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value,
                                        expires_at = excluded.expires_at",
        params![key, value, expires_at],
    )?;
    Ok(())
}

/// Delete expired cache entries; returns how many.
///
/// # Errors
/// `Error::Sqlite` on failure.
pub fn cache_purge(c: &Connection, now: i64) -> Result<usize, Error> {
    Ok(c.execute(
        "DELETE FROM kv_cache WHERE expires_at IS NOT NULL AND expires_at <= ?1",
        [now],
    )?)
}
