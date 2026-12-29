//! Download writes, ported from mimamori v0.1.0 `internal/store` (`wanted.go`:
//! `UpsertDownload`; `ledger.go`: `RedownloadDownload`; `embedded.go`: `DownloadStateOf`).

use rusqlite::{Connection, OptionalExtension, params};

use super::wanted::bad_column;
use super::{Download, DownloadState, Error};

fn episodes_text(d: &Download) -> Result<Option<String>, Error> {
    Ok(d.episodes.as_ref().map(serde_json::to_string).transpose()?)
}

/// Insert a download, or update the row of the same info hash: every column but `id` and
/// `added_at`; `episodes: None` keeps the stored episodes.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn upsert_download(c: &Connection, d: &Download) -> Result<(), Error> {
    c.execute(
        "INSERT INTO downloads (infohash, series_id, ep_from, ep_to, episodes, client_id, save_path,
                                state, added_at, finished_at, error, stalled_since, progress)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(infohash) DO UPDATE SET
            series_id = excluded.series_id,
            ep_from = excluded.ep_from,
            ep_to = excluded.ep_to,
            episodes = COALESCE(excluded.episodes, downloads.episodes),
            client_id = excluded.client_id,
            save_path = excluded.save_path,
            state = excluded.state,
            finished_at = excluded.finished_at,
            error = excluded.error,
            stalled_since = excluded.stalled_since,
            progress = excluded.progress",
        params![
            d.info_hash,
            d.series_id,
            d.ep_from,
            d.ep_to,
            episodes_text(d)?,
            d.client_id,
            d.save_path,
            d.state.as_str(),
            d.added_at,
            d.finished_at,
            d.error,
            d.stalled_since,
            d.progress,
        ],
    )?;
    Ok(())
}

/// Add a download again: reset its finish time, stall timer, error and progress, and set the
/// rest as given (`episodes: None` writes NULL).
///
/// # Errors
/// `Error::NotFound` when no row has the info hash; `Error::Sqlite` on write failure.
pub fn redownload_download(c: &Connection, d: &Download) -> Result<(), Error> {
    let n = c.execute(
        "UPDATE downloads SET series_id = ?1, ep_from = ?2, ep_to = ?3, episodes = ?4,
                client_id = ?5, save_path = ?6, state = ?7, added_at = ?8,
                finished_at = NULL, stalled_since = NULL, error = '', progress = 0
         WHERE infohash = ?9",
        params![
            d.series_id,
            d.ep_from,
            d.ep_to,
            episodes_text(d)?,
            d.client_id,
            d.save_path,
            d.state.as_str(),
            d.added_at,
            d.info_hash,
        ],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// The state and save path of the download with this info hash (lower-cased); `None` without
/// a row.
///
/// # Errors
/// `Error::Sqlite` on query failure or an unknown state text.
pub fn download_state_of(
    c: &Connection,
    info_hash: &str,
) -> Result<Option<(DownloadState, String)>, Error> {
    let row: Option<(String, String)> = c
        .query_row(
            "SELECT state, save_path FROM downloads WHERE infohash = ?1",
            [info_hash.to_lowercase()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(state, path)| {
        DownloadState::parse(&state)
            .map(|s| (s, path))
            .ok_or_else(|| Error::Sqlite(bad_column(0, "state", &state)))
    })
    .transpose()
}
