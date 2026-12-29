//! The store reads and writes of the planner (#95), ported from mimamori v0.1.0
//! `internal/store` (`planner.go`: `SearchState`, `SaveSearchState`, `ListSearchStates`;
//! `series.go`: `ListSeries`; `titles.go`: `ListTitles`; `overrides.go`: `ListSeriesQueries`;
//! `ledger.go`: `ListEpisodeHistory`; `wanted.go`: `CountDownloadsSince`).

use std::collections::BTreeMap;

use mimamori_core::ledger::EpisodeState;
use mimamori_core::planner::EpisodeEvent;
use mimamori_core::recognition::Title;
use rusqlite::{Connection, OptionalExtension, params};

use super::Error;
use super::wanted::bad_column;

/// Go's `store.SearchState`: the backfill search state of one series. Times are Unix
/// seconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchState {
    pub series_id: i64,
    /// The targeted searches in a row that found nothing usable.
    pub attempts: u32,
    pub last_search_at: i64,
    /// When the next targeted search may run.
    pub next_search_at: i64,
    /// The wanted episodes at the last search; new ones reset the backoff.
    pub wanted: Vec<u32>,
    pub note: String,
}

impl SearchState {
    /// Whether an episode of `wanted` was not wanted at the last search (a new episode aired).
    #[must_use]
    pub fn new_wanted(&self, wanted: &[u32]) -> bool {
        wanted.iter().any(|e| !self.wanted.contains(e))
    }

    /// Whether the backoff holds the targeted search of a series with these wanted episodes
    /// at `now`.
    #[must_use]
    pub fn backs_off(&self, wanted: &[u32], now: i64) -> bool {
        now < self.next_search_at && !self.new_wanted(wanted)
    }
}

/// The `series` columns the planner reads (Go's `store.Series`, in part).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeriesRow {
    pub id: i64,
    pub title_romaji: String,
    pub title_english: String,
    pub title_native: String,
    pub format: String,
    pub airing_status: String,
    pub episodes: Option<u32>,
    pub list_status: String,
    pub progress: u32,
    pub monitored: bool,
}

/// Every series, by id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_series_rows(c: &Connection) -> Result<Vec<SeriesRow>, Error> {
    let mut st = c.prepare(&format!("SELECT {SERIES_COLS} FROM series ORDER BY id"))?;
    let rows = st.query_map([], scan_series_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// One series by id (Go's `GetSeries`).
///
/// # Errors
/// `Error::NotFound` when there is no such series; `Error::Sqlite` on query failure.
pub fn get_series_row(c: &Connection, id: i64) -> Result<SeriesRow, Error> {
    c.query_row(
        &format!("SELECT {SERIES_COLS} FROM series WHERE id = ?1"),
        [id],
        scan_series_row,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

const SERIES_COLS: &str = "id, title_romaji, title_english, title_native, format, airing_status, \
                           episodes, list_status, progress, monitored";

fn scan_series_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SeriesRow> {
    Ok(SeriesRow {
        id: r.get(0)?,
        title_romaji: r.get(1)?,
        title_english: r.get(2)?,
        title_native: r.get(3)?,
        format: r.get(4)?,
        airing_status: r.get(5)?,
        episodes: r
            .get::<_, Option<i64>>(6)?
            .and_then(|n| u32::try_from(n).ok()),
        list_status: r.get(7)?,
        progress: u32::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
        monitored: r.get(9)?,
    })
}

/// The search state of every series that has one, by series id.
///
/// # Errors
/// `Error::Sqlite` on query failure; `Error::Json` for a `wanted_json` that is not a list of
/// episodes.
pub fn list_search_states(c: &Connection) -> Result<BTreeMap<i64, SearchState>, Error> {
    let mut st = c.prepare(
        "SELECT series_id, attempts, last_search_at, next_search_at, wanted_json, note
         FROM search_state",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            SearchState {
                series_id: r.get(0)?,
                attempts: u32::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                last_search_at: r.get(2)?,
                next_search_at: r.get(3)?,
                wanted: Vec::new(),
                note: r.get(5)?,
            },
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (mut s, wanted) = row?;
        s.wanted = serde_json::from_str::<Option<Vec<u32>>>(&wanted)?.unwrap_or_default();
        out.insert(s.series_id, s);
    }
    Ok(out)
}

/// Inserts or replaces the state of `st.series_id`.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn save_search_state(c: &Connection, st: &SearchState) -> Result<(), Error> {
    let wanted = serde_json::to_string(&st.wanted)?;
    c.execute(
        "INSERT INTO search_state
            (series_id, attempts, last_search_at, next_search_at, wanted_json, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(series_id) DO UPDATE SET attempts = excluded.attempts,
            last_search_at = excluded.last_search_at, next_search_at = excluded.next_search_at,
            wanted_json = excluded.wanted_json, note = excluded.note",
        params![
            st.series_id,
            st.attempts,
            st.last_search_at,
            st.next_search_at,
            wanted,
            st.note
        ],
    )?;
    Ok(())
}

/// The titles of one series, ordered by title.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_titles(c: &Connection, series_id: i64) -> Result<Vec<Title>, Error> {
    let mut st =
        c.prepare("SELECT title, kind FROM series_titles WHERE series_id = ?1 ORDER BY title")?;
    let rows = st.query_map([series_id], |r| {
        let kind: String = r.get(1)?;
        Ok(Title {
            text: r.get(0)?,
            kind: crate::recognition::title_kind(&kind),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The extra search queries of one series, ordered by query.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_series_queries(c: &Connection, series_id: i64) -> Result<Vec<String>, Error> {
    let mut st =
        c.prepare("SELECT query FROM series_queries WHERE series_id = ?1 ORDER BY query")?;
    let rows = st.query_map([series_id], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The episode history of one series. Like Go's `ListEpisodeHistory(id, 0, 0)` it reads by id
/// descending and returns the events oldest first.
///
/// # Errors
/// `Error::Sqlite` on query failure or an unknown state.
pub fn list_episode_history(c: &Connection, series_id: i64) -> Result<Vec<EpisodeEvent>, Error> {
    let mut st = c.prepare(
        "SELECT episode, to_state, actor, at FROM episode_history WHERE series_id = ?1
         ORDER BY id DESC",
    )?;
    let rows = st.query_map([series_id], |r| {
        let to: String = r.get(1)?;
        Ok(EpisodeEvent {
            episode: u32::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
            to: EpisodeState::parse(&to).ok_or_else(|| bad_column(1, "to_state", &to))?,
            actor: r.get(2)?,
            at: r.get(3)?,
        })
    })?;
    let mut out = rows.collect::<Result<Vec<_>, _>>()?;
    out.reverse();
    Ok(out)
}

/// The downloads added at or after `since` (any state).
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn count_downloads_since(c: &Connection, since: i64) -> Result<i64, Error> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM downloads WHERE added_at >= ?1",
        [since],
        |r| r.get(0),
    )?)
}
