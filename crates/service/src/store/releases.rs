//! The `releases` table, ported from mimamori v0.1.0 `internal/store` (`releases.go`:
//! `UpsertRelease`, `GetRelease`; `planner.go`: `SetReleaseMatch`, `ListRecentReleases`).

use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use super::Error;

/// Go's `store.Release`: a torrent seen on a source, keyed by info hash. Times are Unix
/// seconds; `pub_date` is `None` when the source gave none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Release {
    pub info_hash: String,
    pub source: String,
    pub title: String,
    pub link: String,
    pub view_url: String,
    pub size: i64,
    pub seeders: i64,
    pub leechers: i64,
    pub trusted: bool,
    pub remake: bool,
    pub pub_date: Option<i64>,
    pub first_seen: i64,
    pub last_seen: i64,
}

/// Go's `store.ReleaseMatch`. `parsed_json` is the parse as JSON text, written as given: the
/// planner passes Go's `json.Marshal` of `release.Info`, `"{}"` for none.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReleaseMatch {
    pub series_id: Option<i64>,
    pub ep_from: Option<i64>,
    pub ep_to: Option<i64>,
    pub is_batch: bool,
    pub confidence: f64,
    pub parsed_json: String,
}

const COLUMNS: &str = "infohash, source, title, link, view_url, size, seeders, leechers, \
                       trusted, remake, pub_date, first_seen, last_seen";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Release> {
    Ok(Release {
        info_hash: r.get(0)?,
        source: r.get(1)?,
        title: r.get(2)?,
        link: r.get(3)?,
        view_url: r.get(4)?,
        size: r.get(5)?,
        seeders: r.get(6)?,
        leechers: r.get(7)?,
        trusted: r.get(8)?,
        remake: r.get(9)?,
        pub_date: r.get(10)?,
        first_seen: r.get(11)?,
        last_seen: r.get(12)?,
    })
}

/// Insert `r`, or refresh source, title, link, `view_url`, size, seeders, leechers, trusted,
/// remake, `pub_date` and `last_seen`; `first_seen` and the recognition columns stay.
/// `r.first_seen` and `r.last_seen` are ignored: both are `now` on insert.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn upsert_release(c: &Connection, r: &Release, now: i64) -> Result<(), Error> {
    c.execute(
        "INSERT INTO releases
            (infohash, source, title, link, view_url, size, seeders, leechers, trusted, remake,
             pub_date, first_seen, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
         ON CONFLICT(infohash) DO UPDATE SET
            source = excluded.source, title = excluded.title, link = excluded.link,
            view_url = excluded.view_url, size = excluded.size, seeders = excluded.seeders,
            leechers = excluded.leechers, trusted = excluded.trusted, remake = excluded.remake,
            pub_date = excluded.pub_date, last_seen = excluded.last_seen",
        params![
            r.info_hash,
            r.source,
            r.title,
            r.link,
            r.view_url,
            r.size,
            r.seeders,
            r.leechers,
            r.trusted,
            r.remake,
            r.pub_date,
            now
        ],
    )?;
    Ok(())
}

/// The release with the given info hash; `None` when there is none.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn get_release(c: &Connection, info_hash: &str) -> Result<Option<Release>, Error> {
    Ok(c.query_row(
        &format!("SELECT {COLUMNS} FROM releases WHERE infohash = ?1"),
        [info_hash],
        from_row,
    )
    .optional()?)
}

/// Writes `series_id`, `ep_from`, `ep_to`, `is_batch`, confidence and `parsed_json`.
///
/// # Errors
/// `Error::NotFound` when no row has the hash (Go's `mustAffect`); `Error::Sqlite` on
/// failure.
pub fn set_release_match(c: &Connection, info_hash: &str, m: &ReleaseMatch) -> Result<(), Error> {
    let n = c.execute(
        "UPDATE releases SET series_id = ?1, ep_from = ?2, ep_to = ?3, is_batch = ?4,
            confidence = ?5, parsed_json = ?6 WHERE infohash = ?7",
        params![
            m.series_id,
            m.ep_from,
            m.ep_to,
            m.is_batch,
            m.confidence,
            m.parsed_json,
            info_hash
        ],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// The releases identified as one of `series_ids` with `last_seen >= since`, newest first
/// (`ORDER BY last_seen DESC, infohash`); empty `series_ids` is an empty list without a
/// query.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_recent_releases(
    c: &Connection,
    series_ids: &[i64],
    since: i64,
) -> Result<Vec<Release>, Error> {
    if series_ids.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; series_ids.len()].join(",");
    let mut stmt = c.prepare(&format!(
        "SELECT {COLUMNS} FROM releases WHERE series_id IN ({marks}) AND last_seen >= ? \
         ORDER BY last_seen DESC, infohash"
    ))?;
    let args = series_ids.iter().copied().chain(std::iter::once(since));
    let rows = stmt.query_map(params_from_iter(args), from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}
