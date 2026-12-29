//! The series reads and show-mapping writes of the show mapping, ported from mimamori v0.1.0
//! `internal/store` (`series.go`, `relations.go`, `anilist_media.go`).

use mimamori_core::layout::{Series, ShowMapping};
use rusqlite::{Connection, params};

use super::Error;

/// One `series_relations` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relation {
    pub series_id: i64,
    pub namespace: String,
    pub related_id: String,
    pub relation_type: String,
}

/// One `anilist_media` row. `prequels` are the `AniList` ids of its PREQUEL entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AniListMedia {
    pub anilist_id: i64,
    pub format: String,
    pub season_year: Option<i64>,
    pub title_romaji: String,
    pub title_english: String,
    pub title_native: String,
    pub prequels: Vec<i64>,
    /// Unix seconds.
    pub fetched_at: i64,
}

/// Every series, by id, with the columns the show mapping reads.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_series(c: &Connection) -> Result<Vec<Series>, Error> {
    let mut st = c.prepare(
        "SELECT id, title_romaji, title_english, title_native, format, episodes, season_year,
                show_title, show_season, show_ep_offset, show_source
         FROM series ORDER BY id",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Series {
            id: r.get(0)?,
            title_romaji: r.get(1)?,
            title_english: r.get(2)?,
            title_native: r.get(3)?,
            format: r.get(4)?,
            episodes: r.get(5)?,
            season_year: r.get(6)?,
            show: ShowMapping {
                title: r.get(7)?,
                season: r.get(8)?,
                ep_offset: r.get(9)?,
                source: r.get(10)?,
            },
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Stores the show mapping of a series; `m.source` says who set it.
///
/// # Errors
/// `Error::NotFound` when no series has the id; `Error::Sqlite` on write failure.
pub fn set_show_mapping(c: &Connection, id: i64, m: &ShowMapping) -> Result<(), Error> {
    let n = c.execute(
        "UPDATE series SET show_title = ?1, show_season = ?2, show_ep_offset = ?3,
                show_source = ?4 WHERE id = ?5",
        params![m.title, m.season, m.ep_offset, m.source, id],
    )?;
    if n == 0 { Err(Error::NotFound) } else { Ok(()) }
}

/// Stores a derived show mapping unless the series is mapped by hand; true when a row was
/// written (also when the values equal the stored ones).
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn set_show_mapping_auto(c: &Connection, id: i64, m: &ShowMapping) -> Result<bool, Error> {
    let n = c.execute(
        "UPDATE series SET show_title = ?1, show_season = ?2, show_ep_offset = ?3,
                show_source = 'auto' WHERE id = ?4 AND show_source != 'manual'",
        params![m.title, m.season, m.ep_offset, id],
    )?;
    Ok(n > 0)
}

/// Drops a derived show mapping (`show_source` back to ''); a mapping set by hand stays.
/// True when a row was written.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn clear_show_mapping_auto(c: &Connection, id: i64) -> Result<bool, Error> {
    let n = c.execute(
        "UPDATE series SET show_title = '', show_season = NULL, show_ep_offset = 0,
                show_source = '' WHERE id = ?1 AND show_source = 'auto'",
        [id],
    )?;
    Ok(n > 0)
}

/// Every relation.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_all_relations(c: &Connection) -> Result<Vec<Relation>, Error> {
    let mut st = c.prepare(
        "SELECT series_id, namespace, related_id, relation_type FROM series_relations
         ORDER BY series_id, namespace, related_id, relation_type",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Relation {
            series_id: r.get(0)?,
            namespace: r.get(1)?,
            related_id: r.get(2)?,
            relation_type: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Every cached `AniList` entry, by `AniList` id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_anilist_media(c: &Connection) -> Result<Vec<AniListMedia>, Error> {
    let mut st = c.prepare(
        "SELECT anilist_id, format, season_year, title_romaji, title_english, title_native,
                prequels, fetched_at FROM anilist_media ORDER BY anilist_id",
    )?;
    let rows = st.query_map([], |r| {
        let prequels: String = r.get(6)?;
        Ok(AniListMedia {
            anilist_id: r.get(0)?,
            format: r.get(1)?,
            season_year: r.get(2)?,
            title_romaji: r.get(3)?,
            title_english: r.get(4)?,
            title_native: r.get(5)?,
            prequels: prequels.split(',').filter_map(|f| f.parse().ok()).collect(),
            fetched_at: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Stores `AniList` entries (upsert), each fetched at `now`; the rows' own `fetched_at` is
/// ignored.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn upsert_anilist_media(c: &Connection, rows: &[AniListMedia], now: i64) -> Result<(), Error> {
    let mut st = c.prepare(
        "INSERT INTO anilist_media (anilist_id, format, season_year, title_romaji, title_english,
                title_native, prequels, fetched_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(anilist_id) DO UPDATE SET format = excluded.format,
             season_year = excluded.season_year, title_romaji = excluded.title_romaji,
             title_english = excluded.title_english, title_native = excluded.title_native,
             prequels = excluded.prequels, fetched_at = excluded.fetched_at",
    )?;
    for m in rows {
        let prequels: Vec<String> = m.prequels.iter().map(ToString::to_string).collect();
        st.execute(params![
            m.anilist_id,
            m.format,
            m.season_year,
            m.title_romaji,
            m.title_english,
            m.title_native,
            prequels.join(","),
            now
        ])?;
    }
    Ok(())
}

/// The `parsed_json` of every present local file that belongs to a series, as `(series id,
/// json)`.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_present_file_parsed(c: &Connection) -> Result<Vec<(i64, String)>, Error> {
    let mut st = c.prepare(
        "SELECT series_id, parsed_json FROM local_files
         WHERE status = 'present' AND series_id IS NOT NULL ORDER BY id",
    )?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}
