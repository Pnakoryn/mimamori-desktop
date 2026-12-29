//! The store reads and writes of the library scan (#51), ported from mimamori v0.1.0
//! `internal/store/library.go` and `series.go` onto the desktop schema: rows are keyed by
//! `(root_id, path)`, and a series' own folder is the `library_folders` row with `own = 1`
//! (`docs/decisions/2026-12-17-51-library-roots.md`).

use std::collections::BTreeMap;
use std::path::Path;

use mimamori_core::library::{FileOverride as OverrideRow, LibraryFolder, LocalFile};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, params};

use super::Error;

/// One `library_roots` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryRoot {
    pub id: i64,
    pub path: String,
}

/// Every library root, by id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_library_roots(c: &Connection) -> Result<Vec<LibraryRoot>, Error> {
    let mut st = c.prepare("SELECT id, path FROM library_roots ORDER BY id")?;
    let rows = st.query_map([], |r| {
        Ok(LibraryRoot {
            id: r.get(0)?,
            path: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The root a new series folder goes to: the one the setting `library.download_root` (a root
/// id) names, else the one with the lowest id. `None` when there is no root.
///
/// # Errors
/// `Error::Sqlite` or `Error::Json` on a read failure.
pub fn download_root(c: &Connection) -> Result<Option<LibraryRoot>, Error> {
    let mut roots = list_library_roots(c)?;
    let want = super::get_setting(c, "library.download_root")?.and_then(|v| v.as_i64());
    let at = want
        .and_then(|id| roots.iter().position(|r| r.id == id))
        .unwrap_or(0);
    Ok((at < roots.len()).then(|| roots.swap_remove(at)))
}

/// Add a library folder; the same folder again returns its row.
///
/// # Errors
/// `Error::Invalid` for a relative path or one nested with an existing root (a scan would see
/// the files twice); `Error::Sqlite` on failure.
pub fn add_library_root(c: &Connection, path: &Path, now: i64) -> Result<i64, Error> {
    if !path.is_absolute() {
        return Err(Error::Invalid(format!(
            "library folder {} is not an absolute path",
            path.display()
        )));
    }
    for r in list_library_roots(c)? {
        let existing = Path::new(&r.path);
        if existing == path {
            return Ok(r.id);
        }
        if path.starts_with(existing) || existing.starts_with(path) {
            return Err(Error::Invalid(format!(
                "library folder {} is nested with {}",
                path.display(),
                existing.display()
            )));
        }
    }
    c.execute(
        "INSERT INTO library_roots (path, added_at) VALUES (?1, ?2)",
        params![path.display().to_string(), now],
    )?;
    Ok(c.last_insert_rowid())
}

/// Remove a library folder; its file and folder rows go with it (`ON DELETE CASCADE`), and
/// it stops being the download folder.
///
/// # Errors
/// `Error::NotFound` when there is no such root; `Error::Sqlite` on failure.
pub fn remove_library_root(c: &Connection, id: i64) -> Result<(), Error> {
    if c.execute("DELETE FROM library_roots WHERE id = ?1", [id])? == 0 {
        return Err(Error::NotFound);
    }
    let want = super::get_setting(c, "library.download_root")?.and_then(|v| v.as_i64());
    if want == Some(id) {
        super::delete_setting(c, "library.download_root")?;
    }
    Ok(())
}

/// Makes `path` the download folder; its id when it is new, or when this setup added it
/// before. The folder this setup saved `before` goes: the user went back and chose another. One
/// with files placed by hand stays, since removing it would drop them.
///
/// # Errors
/// As [`add_library_root`]; `Error::Sqlite` on a store failure.
pub fn choose_library(
    c: &Connection,
    path: &Path,
    before: Option<i64>,
    now: i64,
) -> Result<Option<i64>, Error> {
    // All or nothing: a folder that cannot be added leaves the earlier one.
    let tx = c.unchecked_transaction()?;
    let roots = list_library_roots(c)?;
    let known = roots.iter().find(|r| Path::new(&r.path) == path);
    let old = before.filter(|b| known.is_none_or(|k| k.id != *b));
    if let Some(b) = old.filter(|b| roots.iter().any(|r| r.id == *b))
        && list_file_overrides(c, b)?.is_empty()
    {
        remove_library_root(c, b)?;
    }
    let id = add_library_root(c, path, now)?;
    set_download_root(c, id, now)?;
    tx.commit()?;
    Ok((known.is_none() || before == Some(id)).then_some(id))
}

/// Make a root the one new series folders go to.
///
/// # Errors
/// `Error::NotFound` when `id` is not a root; a store error otherwise.
pub fn set_download_root(c: &Connection, id: i64, now: i64) -> Result<(), Error> {
    if !list_library_roots(c)?.iter().any(|r| r.id == id) {
        return Err(Error::NotFound);
    }
    super::set_setting(c, "library.download_root", &serde_json::json!(id), now)
}

/// Go's `%g` for the numbers of an error text.
fn g(x: f64) -> String {
    if x.is_nan() {
        "NaN".to_owned()
    } else if x.is_infinite() {
        (if x > 0.0 { "+Inf" } else { "-Inf" }).to_owned()
    } else {
        x.to_string()
    }
}

/// Ports `SetFileOverride`: stores `o`, replacing the choice for the same `(root_id, path)`.
/// An episode choice needs an existing series and `0 < ep_from <= ep_to`.
///
/// # Errors
/// `Error::Invalid` with Go's text when `o` is not valid; `Error::Sqlite` on write failure.
pub fn set_file_override(c: &Connection, o: &OverrideRow) -> Result<(), Error> {
    let (series, from, to) = match o.kind.as_str() {
        "episode" => {
            // A NaN fails the comparisons, so it is rejected too.
            let valid = o.ep_from > 0.0 && o.ep_to >= o.ep_from && o.ep_to.is_finite();
            if !valid {
                return Err(Error::Invalid(format!(
                    "store: file override {:?}: episodes {}-{} are not valid",
                    o.path,
                    g(o.ep_from),
                    g(o.ep_to)
                )));
            }
            let exists = c
                .query_row("SELECT 1 FROM series WHERE id = ?1", [o.series_id], |_| {
                    Ok(())
                })
                .optional()?;
            if exists.is_none() {
                return Err(Error::Invalid(format!(
                    "store: file override {:?}: series {} does not exist",
                    o.path, o.series_id
                )));
            }
            (Some(o.series_id), Some(o.ep_from), Some(o.ep_to))
        }
        "extra" | "ignore" => (None, None, None),
        k => {
            return Err(Error::Invalid(format!(
                "store: file override {:?}: unknown kind {k:?}",
                o.path
            )));
        }
    };
    c.execute(
        "INSERT INTO file_overrides (root_id, path, kind, series_id, ep_from, ep_to, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(root_id, path) DO UPDATE SET kind = excluded.kind,
            series_id = excluded.series_id, ep_from = excluded.ep_from, ep_to = excluded.ep_to,
            created_at = excluded.created_at",
        params![o.root_id, o.path, o.kind, series, from, to, o.created_at],
    )?;
    Ok(())
}

/// Ports `DeleteFileOverride`: removes the choice at `(root_id, path)`; none is not an error.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn delete_file_override(c: &Connection, root_id: i64, path: &str) -> Result<(), Error> {
    c.execute(
        "DELETE FROM file_overrides WHERE root_id = ?1 AND path = ?2",
        params![root_id, path],
    )?;
    Ok(())
}

/// What a `file_overrides` row chooses (`store.FileOverrideKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverrideKind {
    Episode,
    Extra,
    Ignore,
}

/// One `file_overrides` row (`store.FileOverride`): the owner's by-hand choice for a file.
#[derive(Clone, Debug, PartialEq)]
pub struct FileOverride {
    pub kind: OverrideKind,
    /// 0 when the row has none, as in Go.
    pub series_id: i64,
    pub ep_from: f64,
    pub ep_to: f64,
}

/// The overrides of a root by path.
///
/// # Errors
/// `Error::Sqlite` on query failure; `Error::Other` for an unknown kind.
pub fn list_file_overrides(
    c: &Connection,
    root_id: i64,
) -> Result<BTreeMap<String, FileOverride>, Error> {
    let mut st = c.prepare(
        "SELECT path, kind, series_id, ep_from, ep_to FROM file_overrides WHERE root_id = ?1",
    )?;
    let rows = st.query_map([root_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, Option<f64>>(3)?,
            r.get::<_, Option<f64>>(4)?,
        ))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (path, kind, series_id, from, to) = row?;
        let kind = match kind.as_str() {
            "episode" => OverrideKind::Episode,
            "extra" => OverrideKind::Extra,
            "ignore" => OverrideKind::Ignore,
            k => return Err(Error::Other(format!("store: file override kind {k:?}"))),
        };
        out.insert(
            path,
            FileOverride {
                kind,
                series_id: series_id.unwrap_or(0),
                ep_from: from.unwrap_or(0.0),
                ep_to: to.unwrap_or(0.0),
            },
        );
    }
    Ok(out)
}

/// What the scanner reads of a `series` row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LibrarySeries {
    pub id: i64,
    pub title_romaji: String,
    pub title_english: String,
    pub title_native: String,
    pub season_year: Option<i64>,
    /// The show mapping: the show folder's title, the season and the episode offset.
    pub show_title: String,
    pub show_season: Option<i64>,
    pub show_ep_offset: i64,
}

/// Every series, by id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_library_series(c: &Connection) -> Result<Vec<LibrarySeries>, Error> {
    let mut st = c.prepare(
        "SELECT id, title_romaji, title_english, title_native, season_year, show_title,
                show_season, show_ep_offset
         FROM series ORDER BY id",
    )?;
    let rows = st.query_map([], |r| {
        Ok(LibrarySeries {
            id: r.get(0)?,
            title_romaji: r.get(1)?,
            title_english: r.get(2)?,
            title_native: r.get(3)?,
            season_year: r.get(4)?,
            show_title: r.get(5)?,
            show_season: r.get(6)?,
            show_ep_offset: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ports `UpsertLocalFile`: inserts `f` or updates the row at its `(root_id, path)`,
/// keeping the row's id. `f.id` is ignored.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn upsert_local_file(c: &Connection, f: &LocalFile) -> Result<(), Error> {
    let parsed = if f.parsed_json.is_empty() {
        "{}"
    } else {
        f.parsed_json.as_str()
    };
    c.execute(
        "INSERT INTO local_files (root_id, path, series_id, size, mtime, ep_from, ep_to,
                group_name, resolution, version, parsed_json, status, confidence, method, reason,
                folder_series_id, suggestion, scanned_at, ident_context, ignore_kind)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20)
         ON CONFLICT(root_id, path) DO UPDATE SET
            series_id = excluded.series_id, size = excluded.size, mtime = excluded.mtime,
            ep_from = excluded.ep_from, ep_to = excluded.ep_to, group_name = excluded.group_name,
            resolution = excluded.resolution, version = excluded.version,
            parsed_json = excluded.parsed_json, status = excluded.status,
            confidence = excluded.confidence, method = excluded.method, reason = excluded.reason,
            folder_series_id = excluded.folder_series_id, suggestion = excluded.suggestion,
            scanned_at = excluded.scanned_at, ident_context = excluded.ident_context,
            ignore_kind = excluded.ignore_kind",
        params![
            f.root_id,
            f.path,
            f.series_id,
            f.size,
            f.mtime,
            f.ep_from,
            f.ep_to,
            f.group,
            f.resolution,
            f.version.max(1),
            parsed,
            f.status.as_str(),
            f.confidence,
            f.method,
            f.reason,
            f.folder_series_id,
            f.suggestion,
            f.scanned_at,
            f.context,
            f.ignore_kind.as_str(),
        ],
    )?;
    Ok(())
}

/// Ports `DeleteLocalFile`: removes the row at `(root_id, path)`, if any.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn delete_local_file(c: &Connection, root_id: i64, path: &str) -> Result<(), Error> {
    c.execute(
        "DELETE FROM local_files WHERE root_id = ?1 AND path = ?2",
        params![root_id, path],
    )?;
    Ok(())
}

fn join_ids(ids: &[i64]) -> String {
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Ports `UpsertLibraryFolder`: inserts `f` or updates the row at its `(root_id, path)`.
/// `f.own` is ignored: the row keeps its flag while it stays with its series, and loses
/// it when it moves to another one (a series' own folder is set by [`set_own_folder`]).
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn upsert_library_folder(c: &Connection, f: &LibraryFolder) -> Result<(), Error> {
    c.execute(
        "INSERT INTO library_folders (root_id, path, series_id, confidence, method, suggestion,
                candidates, notes, scanned_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(root_id, path) DO UPDATE SET
            own = CASE WHEN library_folders.series_id IS excluded.series_id
                       THEN library_folders.own ELSE 0 END,
            series_id = excluded.series_id, confidence = excluded.confidence,
            method = excluded.method, suggestion = excluded.suggestion,
            candidates = excluded.candidates, notes = excluded.notes,
            scanned_at = excluded.scanned_at",
        params![
            f.root_id,
            f.path,
            f.series_id,
            f.confidence,
            f.method,
            f.suggestion,
            join_ids(&f.candidates),
            f.notes,
            f.scanned_at,
        ],
    )?;
    Ok(())
}

/// Ports `DeleteLibraryFolder`: removes the row at `(root_id, path)`, if any.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn delete_library_folder(c: &Connection, root_id: i64, path: &str) -> Result<(), Error> {
    c.execute(
        "DELETE FROM library_folders WHERE root_id = ?1 AND path = ?2",
        params![root_id, path],
    )?;
    Ok(())
}

/// A series' own folder whose folder is gone from disk: Go deleted the folder row and kept
/// `series.folder_path`. The row stays as the own folder, reset to what a `folder_path`
/// without a row reads as: method `created` (`manual` when it was locked), never scanned.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn keep_gone_own_folder(c: &Connection, root_id: i64, path: &str) -> Result<(), Error> {
    c.execute(
        "UPDATE library_folders SET confidence = 1,
            method = CASE WHEN method = 'manual' THEN 'manual' ELSE 'created' END,
            suggestion = NULL, notes = '', scanned_at = 0, candidates = ''
         WHERE root_id = ?1 AND path = ?2",
        params![root_id, path],
    )?;
    Ok(())
}

/// Ports `SetSeriesFolder(id, path, false)` (#51 D2): the row at `(root_id, path)` becomes
/// the series' own folder; the series' other rows lose the flag, and those kept only as a
/// gone own folder (see [`keep_gone_own_folder`]) are deleted. Returns whether the row
/// exists.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn set_own_folder(
    c: &Connection,
    series_id: i64,
    root_id: i64,
    path: &str,
) -> Result<bool, Error> {
    c.execute(
        "DELETE FROM library_folders WHERE series_id = ?1 AND own = 1 AND scanned_at = 0
            AND NOT (root_id = ?2 AND path = ?3)",
        params![series_id, root_id, path],
    )?;
    c.execute(
        "UPDATE library_folders SET own = 0 WHERE series_id = ?1 AND own = 1",
        [series_id],
    )?;
    let n = c.execute(
        "UPDATE library_folders SET own = 1 WHERE root_id = ?1 AND path = ?2 AND series_id = ?3",
        params![root_id, path, series_id],
    )?;
    Ok(n > 0)
}

/// Ports `AddTitleIfMissing` for a folder title: inserts it unless the series has a title
/// that equals it or normalises to the same text. Returns whether it was added.
///
/// # Errors
/// `Error::Sqlite` on failure.
pub fn add_folder_title(
    c: &Connection,
    series_id: i64,
    title: &str,
    normalized: &str,
) -> Result<bool, Error> {
    let dup: Option<i64> = c
        .query_row(
            "SELECT 1 FROM series_titles WHERE series_id = ?1 AND (normalized = ?2 OR title = ?3)",
            params![series_id, normalized, title],
            |r| r.get(0),
        )
        .optional()?;
    if dup.is_some() {
        return Ok(false);
    }
    let n = c.execute(
        "INSERT INTO series_titles (series_id, title, kind, normalized, provider)
         VALUES (?1, ?2, 'folder', ?3, '') ON CONFLICT(series_id, title) DO NOTHING",
        params![series_id, title, normalized],
    )?;
    Ok(n > 0)
}

/// The value of a `kv_cache` entry (TEXT or BLOB) whatever its expiry; `None` when missing.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn cache_value(c: &Connection, key: &str) -> Result<Option<Vec<u8>>, Error> {
    Ok(
        c.query_row("SELECT value FROM kv_cache WHERE key = ?1", [key], |r| {
            Ok(match r.get_ref(0)? {
                ValueRef::Text(b) | ValueRef::Blob(b) => b.to_vec(),
                _ => Vec::new(),
            })
        })
        .optional()?,
    )
}
