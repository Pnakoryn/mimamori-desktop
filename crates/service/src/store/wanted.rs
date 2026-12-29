//! The store reads of the wanted calculation, ported from mimamori v0.1.0 `internal/store`
//! (`wanted.go`, `library.go`, `replacements.go`).

use std::collections::BTreeMap;

use mimamori_core::gates::quote;
use mimamori_core::library::{FileStatus, IgnoreKind, LibraryFolder, LocalFile};
use rusqlite::{Connection, params, params_from_iter};

use super::Error;

pub use mimamori_core::planner::DownloadState;

/// One `downloads` row (`store.Download`).
#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub id: i64,
    pub info_hash: String,
    pub series_id: Option<i64>,
    pub ep_from: Option<u32>,
    pub ep_to: Option<u32>,
    pub episodes: Option<Vec<u32>>,
    pub client_id: String,
    pub save_path: String,
    pub state: DownloadState,
    pub added_at: i64,
    pub finished_at: Option<i64>,
    pub stalled_since: Option<i64>,
    pub error: String,
    pub progress: f64,
}

/// One `episode_replacements` row (`store.Replacement`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub series_id: i64,
    pub episode: u32,
    pub old_file_id: i64,
    pub old_path: String,
    pub info_hash: String,
    pub requested_at: i64,
    pub requested_by: String,
}

pub(super) fn bad_column(i: usize, what: &str, text: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        i,
        rusqlite::types::Type::Text,
        format!("{what}: {text}").into(),
    )
}

/// Ports `ListLocalFiles`: every local file, ordered by root and path.
///
/// # Errors
/// `Error::Sqlite` on query failure or an unknown status or ignore kind.
pub fn list_local_files(c: &Connection) -> Result<Vec<LocalFile>, Error> {
    let mut st = c.prepare(
        "SELECT id, path, series_id, size, mtime, ep_from, ep_to, group_name, resolution,
                version, parsed_json, status, confidence, method, reason, folder_series_id,
                suggestion, scanned_at, ident_context, root_id, ignore_kind
         FROM local_files ORDER BY root_id, path",
    )?;
    let rows = st.query_map([], |r| {
        let status: String = r.get(11)?;
        Ok(LocalFile {
            id: r.get(0)?,
            path: r.get(1)?,
            series_id: r.get(2)?,
            size: r.get(3)?,
            mtime: r.get(4)?,
            ep_from: r.get(5)?,
            ep_to: r.get(6)?,
            group: r.get(7)?,
            resolution: r.get(8)?,
            version: r.get(9)?,
            parsed_json: r.get(10)?,
            status: FileStatus::parse(&status).ok_or_else(|| bad_column(11, "status", &status))?,
            confidence: r.get(12)?,
            method: r.get(13)?,
            reason: r.get(14)?,
            folder_series_id: r.get(15)?,
            suggestion: r.get(16)?,
            scanned_at: r.get(17)?,
            context: r.get(18)?,
            root_id: r.get(19)?,
            ignore_kind: {
                let k: String = r.get(20)?;
                IgnoreKind::parse(&k).ok_or_else(|| bad_column(20, "ignore_kind", &k))?
            },
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ports `ListLibraryFolders`: every library folder, ordered by root and path.
///
/// # Errors
/// `Error::Sqlite` on query failure; `Error::Other` for a candidate list that is not
/// comma-separated integers.
pub fn list_library_folders(c: &Connection) -> Result<Vec<LibraryFolder>, Error> {
    let mut st = c.prepare(
        "SELECT path, series_id, confidence, method, suggestion, candidates, notes, scanned_at,
                root_id, own
         FROM library_folders ORDER BY root_id, path",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            LibraryFolder {
                path: r.get(0)?,
                series_id: r.get(1)?,
                confidence: r.get(2)?,
                method: r.get(3)?,
                suggestion: r.get(4)?,
                candidates: Vec::new(),
                notes: r.get(6)?,
                scanned_at: r.get(7)?,
                root_id: r.get(8)?,
                own: r.get(9)?,
            },
            r.get::<_, String>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (mut f, raw) = row?;
        if !raw.is_empty() {
            f.candidates = raw
                .split(',')
                .map(str::parse::<i64>)
                .collect::<Result<_, _>>()
                .map_err(|_| {
                    Error::Other(format!(
                        "store: library folder {}: bad candidate list {}",
                        quote(&f.path),
                        quote(&raw)
                    ))
                })?;
        }
        out.push(f);
    }
    Ok(out)
}

/// Ports `ListDownloads`: every download, ordered by ID.
///
/// # Errors
/// `Error::Sqlite` on query failure; `Error::Json` for an `episodes` text that is not a
/// JSON array of episodes.
pub fn list_downloads(c: &Connection) -> Result<Vec<Download>, Error> {
    let mut st = c.prepare(
        "SELECT id, infohash, series_id, ep_from, ep_to, episodes, client_id, save_path, state,
                added_at, finished_at, stalled_since, error, progress
         FROM downloads ORDER BY id",
    )?;
    let rows = st.query_map([], |r| {
        let state: String = r.get(8)?;
        Ok((
            Download {
                id: r.get(0)?,
                info_hash: r.get(1)?,
                series_id: r.get(2)?,
                ep_from: r.get(3)?,
                ep_to: r.get(4)?,
                episodes: None,
                client_id: r.get(6)?,
                save_path: r.get(7)?,
                state: DownloadState::parse(&state)
                    .ok_or_else(|| bad_column(8, "state", &state))?,
                added_at: r.get(9)?,
                finished_at: r.get(10)?,
                stalled_since: r.get(11)?,
                error: r.get(12)?,
                progress: r.get(13)?,
            },
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (mut d, eps) = row?;
        d.episodes = eps.map(|s| serde_json::from_str(&s)).transpose()?;
        out.push(d);
    }
    Ok(out)
}

/// Ports `ListSeriesGates`: each series' stored gates JSON.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_series_gates(c: &Connection) -> Result<BTreeMap<i64, String>, Error> {
    let mut st = c.prepare("SELECT series_id, gates_json FROM series_gates")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ports `SetSeriesGates`: upsert a series' gates JSON. The table's CHECK and foreign key
/// reject bad input.
///
/// # Errors
/// `Error::Sqlite` on write failure or a rejected value.
pub fn set_series_gates(
    c: &Connection,
    series_id: i64,
    patch: &str,
    now: i64,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO series_gates (series_id, gates_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(series_id) DO UPDATE SET gates_json = excluded.gates_json,
                                              updated_at = excluded.updated_at",
        params![series_id, patch, now],
    )?;
    Ok(())
}

/// Ports `ClearSeriesGates`: delete a series' gates.
///
/// # Errors
/// `Error::NotFound` when the series had none; `Error::Sqlite` on failure.
pub fn clear_series_gates(c: &Connection, series_id: i64) -> Result<(), Error> {
    match c.execute("DELETE FROM series_gates WHERE series_id = ?1", [series_id])? {
        0 => Err(Error::NotFound),
        _ => Ok(()),
    }
}

/// Ports `ListReplacements`: the replacement requests of the given series (all when
/// empty), ordered by series and episode.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_replacements(c: &Connection, series_ids: &[i64]) -> Result<Vec<Replacement>, Error> {
    let mut q = String::from(
        "SELECT series_id, episode, old_file_id, old_path, infohash, requested_at, requested_by
         FROM episode_replacements",
    );
    if !series_ids.is_empty() {
        q.push_str(" WHERE series_id IN (?");
        q.push_str(&", ?".repeat(series_ids.len() - 1));
        q.push(')');
    }
    q.push_str(" ORDER BY series_id, episode");
    let mut st = c.prepare(&q)?;
    let rows = st.query_map(params_from_iter(series_ids), |r| {
        Ok(Replacement {
            series_id: r.get(0)?,
            episode: r.get(1)?,
            old_file_id: r.get(2)?,
            old_path: r.get(3)?,
            info_hash: r.get(4)?,
            requested_at: r.get(5)?,
            requested_by: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ports `EpisodeFirstSeen`: per episode, when a single-episode release of the series was
/// first published.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn episode_first_seen(c: &Connection, series_id: i64) -> Result<BTreeMap<u32, i64>, Error> {
    let mut st = c.prepare(
        "SELECT ep_from, MIN(pub_date) FROM releases
         WHERE series_id = ?1 AND ep_from IS NOT NULL AND ep_from = ep_to AND is_batch = 0
               AND remake = 0 AND pub_date IS NOT NULL
         GROUP BY ep_from",
    )?;
    let rows = st.query_map([series_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ports `MaxReleaseEpisode`: the highest episode any non-remake release of the series
/// covers; 0 when there is none.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn max_release_episode(c: &Connection, series_id: i64) -> Result<u32, Error> {
    let n: Option<u32> = c.query_row(
        "SELECT MAX(ep_to) FROM releases WHERE series_id = ?1 AND remake = 0",
        [series_id],
        |r| r.get(0),
    )?;
    Ok(n.unwrap_or(0))
}
