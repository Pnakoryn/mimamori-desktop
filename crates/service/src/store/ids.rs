//! External IDs, ID conflicts and rejections, ported from mimamori v0.1.0
//! `internal/store/ids.go` (and `UpsertSeries` of `series.go` as far as the mapping needs it).
//! Go reads the wall clock; these take `now` (Unix seconds).

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::Error;

/// Where internal series ids start for series without a free `AniList` id.
pub const FIRST_ALLOCATED_ID: i64 = 1_000_000_000;

/// One `external_ids` row: an ID at a list or metadata site mapped onto a series. `source`
/// says where the mapping came from (`mimamori_core::idmap` names them); `entry` marks the
/// series' own entry at a list, as opposed to a cross reference.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalId {
    pub namespace: String,
    pub id: String,
    pub series_id: i64,
    pub source: String,
    pub entry: bool,
    /// Unix seconds.
    pub updated_at: i64,
}

const EXTERNAL_ID_COLS: &str = "namespace, external_id, series_id, source, entry, updated_at";

fn external_id(r: &Row<'_>) -> rusqlite::Result<ExternalId> {
    Ok(ExternalId {
        namespace: r.get(0)?,
        id: r.get(1)?,
        series_id: r.get(2)?,
        source: r.get(3)?,
        entry: r.get(4)?,
        updated_at: r.get(5)?,
    })
}

/// Every external id, by series, namespace and id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_external_ids(c: &Connection) -> Result<Vec<ExternalId>, Error> {
    let mut st = c.prepare(&format!(
        "SELECT {EXTERNAL_ID_COLS} FROM external_ids ORDER BY series_id, namespace, external_id"
    ))?;
    Ok(st.query_map([], external_id)?.collect::<Result<_, _>>()?)
}

/// The external ids of one series, by namespace and id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn external_ids_of(c: &Connection, series_id: i64) -> Result<Vec<ExternalId>, Error> {
    let mut st = c.prepare(&format!(
        "SELECT {EXTERNAL_ID_COLS} FROM external_ids WHERE series_id = ?1
         ORDER BY namespace, external_id"
    ))?;
    Ok(st
        .query_map([series_id], external_id)?
        .collect::<Result<_, _>>()?)
}

/// The mapping of an external id.
///
/// # Errors
/// `Error::NotFound` when it is not mapped; `Error::Sqlite` on query failure.
pub fn get_external_id(c: &Connection, namespace: &str, id: &str) -> Result<ExternalId, Error> {
    c.query_row(
        &format!(
            "SELECT {EXTERNAL_ID_COLS} FROM external_ids WHERE namespace = ?1 AND external_id = ?2"
        ),
        params![namespace, id],
        external_id,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

/// Maps `e` onto `e.series_id` (moving it if it was mapped elsewhere) with its source and
/// entry flag; `updated_at` is set to `now`.
///
/// # Errors
/// `store: incomplete external ID ns:id` when the namespace, id or series is missing;
/// `Error::Sqlite` on write failure.
pub fn put_external_id(c: &Connection, e: &ExternalId, now: i64) -> Result<(), Error> {
    if e.namespace.is_empty() || e.id.is_empty() || e.series_id == 0 {
        return Err(Error::Other(format!(
            "store: incomplete external ID {}:{}",
            e.namespace, e.id
        )));
    }
    c.execute(
        &format!(
            "INSERT INTO external_ids ({EXTERNAL_ID_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(namespace, external_id) DO UPDATE SET series_id = excluded.series_id,
                source = excluded.source, entry = excluded.entry, updated_at = excluded.updated_at"
        ),
        params![e.namespace, e.id, e.series_id, e.source, e.entry, now],
    )?;
    Ok(())
}

/// Removes a mapping.
///
/// # Errors
/// `Error::NotFound` when it is not mapped; `Error::Sqlite` on write failure.
pub fn delete_external_id(c: &Connection, namespace: &str, id: &str) -> Result<(), Error> {
    let n = c.execute(
        "DELETE FROM external_ids WHERE namespace = ?1 AND external_id = ?2",
        params![namespace, id],
    )?;
    if n == 0 { Err(Error::NotFound) } else { Ok(()) }
}

/// The id for a new series: `anilist_id` when it is one (0 < id < `FIRST_ALLOCATED_ID`) and
/// no series has it, otherwise the next id from `FIRST_ALLOCATED_ID` on.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn new_series_id(c: &Connection, anilist_id: i64) -> Result<i64, Error> {
    if anilist_id > 0 && anilist_id < FIRST_ALLOCATED_ID {
        let n: i64 = c.query_row(
            "SELECT COUNT(*) FROM series WHERE id = ?1",
            [anilist_id],
            |r| r.get(0),
        )?;
        if n == 0 {
            return Ok(anilist_id);
        }
    }
    let top: Option<i64> = c.query_row(
        "SELECT MAX(id) FROM series WHERE id >= ?1",
        [FIRST_ALLOCATED_ID],
        |r| r.get(0),
    )?;
    Ok(top.map_or(FIRST_ALLOCATED_ID, |t| t + 1))
}

/// Go's `UpsertSeries` for a series known only by its id, as the mapping creates it: a new
/// row is blank and monitored; an existing one keeps its fields. `updated_at` is set to `now`.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn upsert_series(c: &Connection, id: i64, now: i64) -> Result<(), Error> {
    c.execute(
        "INSERT INTO series (id, monitored, updated_at) VALUES (?1, 1, ?2)
         ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at",
        params![id, now],
    )?;
    Ok(())
}

/// One `id_conflicts` row: a mapping claim (by `source`) that puts `namespace:external_id`
/// with `series_id` and does not fit. `kind` "taken": the ID is mapped to `other_series_id`;
/// "differs": `series_id` has `other_id` in the namespace (`other_series_id` is 0). `hold`
/// marks a possible duplicate: while the conflict is open neither series is planned.
/// `status` is "open", "resolved" or "dismissed".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IdConflict {
    pub id: i64,
    pub kind: String,
    pub namespace: String,
    pub external_id: String,
    pub series_id: i64,
    pub other_series_id: i64,
    pub other_id: String,
    pub source: String,
    pub hold: bool,
    pub detail: String,
    pub status: String,
    pub resolution: String,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds.
    pub updated_at: i64,
}

impl IdConflict {
    /// The series the conflict concerns (one or two).
    #[must_use]
    pub fn series(&self) -> Vec<i64> {
        if self.other_series_id != 0 && self.other_series_id != self.series_id {
            vec![self.series_id, self.other_series_id]
        } else {
            vec![self.series_id]
        }
    }
}

const CONFLICT_COLS: &str = "id, kind, namespace, external_id, series_id, other_series_id,
    other_id, source, hold, detail, status, resolution, created_at, updated_at";

fn conflict(r: &Row<'_>) -> rusqlite::Result<IdConflict> {
    Ok(IdConflict {
        id: r.get(0)?,
        kind: r.get(1)?,
        namespace: r.get(2)?,
        external_id: r.get(3)?,
        series_id: r.get(4)?,
        other_series_id: r.get(5)?,
        other_id: r.get(6)?,
        source: r.get(7)?,
        hold: r.get(8)?,
        detail: r.get(9)?,
        status: r.get(10)?,
        resolution: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

/// Stores a conflict (`id`, `status`, `resolution` and the times of `x` are ignored), or
/// refreshes the same one (kind, ID, both series) when it is known: its `other_id`, source,
/// hold and detail are rewritten, a resolved one opens again, a dismissed one stays
/// dismissed. Returns the stored row.
///
/// # Errors
/// `Error::Sqlite` on failure.
pub fn record_id_conflict(c: &Connection, x: &IdConflict, now: i64) -> Result<IdConflict, Error> {
    c.execute(
        "INSERT INTO id_conflicts (kind, namespace, external_id, series_id, other_series_id,
            other_id, source, hold, detail, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'open', ?10, ?10)
         ON CONFLICT(kind, namespace, external_id, series_id, other_series_id) DO UPDATE SET
            other_id = excluded.other_id, source = excluded.source, hold = excluded.hold,
            detail = excluded.detail, updated_at = excluded.updated_at,
            status = CASE status WHEN 'resolved' THEN 'open' ELSE status END,
            resolution = CASE status WHEN 'resolved' THEN '' ELSE resolution END",
        params![
            x.kind,
            x.namespace,
            x.external_id,
            x.series_id,
            x.other_series_id,
            x.other_id,
            x.source,
            x.hold,
            x.detail,
            now
        ],
    )?;
    Ok(c.query_row(
        &format!(
            "SELECT {CONFLICT_COLS} FROM id_conflicts WHERE kind = ?1 AND namespace = ?2
             AND external_id = ?3 AND series_id = ?4 AND other_series_id = ?5"
        ),
        params![
            x.kind,
            x.namespace,
            x.external_id,
            x.series_id,
            x.other_series_id
        ],
        conflict,
    )?)
}

/// The conflicts with `status` ("" = all), oldest first.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_id_conflicts(c: &Connection, status: &str) -> Result<Vec<IdConflict>, Error> {
    let mut st = c.prepare(&format!(
        "SELECT {CONFLICT_COLS} FROM id_conflicts WHERE ?1 = '' OR status = ?1 ORDER BY id"
    ))?;
    Ok(st
        .query_map([status], conflict)?
        .collect::<Result<_, _>>()?)
}

/// Closes (or reopens) a conflict with a note on what was done.
///
/// # Errors
/// `Error::NotFound` when no conflict has the id; `Error::Sqlite` on write failure.
pub fn set_id_conflict_status(
    c: &Connection,
    id: i64,
    status: &str,
    resolution: &str,
    now: i64,
) -> Result<(), Error> {
    let n = c.execute(
        "UPDATE id_conflicts SET status = ?1, resolution = ?2, updated_at = ?3 WHERE id = ?4",
        params![status, resolution, now, id],
    )?;
    if n == 0 { Err(Error::NotFound) } else { Ok(()) }
}

/// The series that open holding conflicts keep from being planned, with a reason each.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn held_series(c: &Connection) -> Result<BTreeMap<i64, Vec<String>>, Error> {
    let mut out: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for x in list_id_conflicts(c, "open")?.into_iter().filter(|x| x.hold) {
        for sid in x.series() {
            out.entry(sid).or_default().push(format!(
                "ID conflict #{}: {}; merge the series or keep them apart",
                x.id, x.detail
            ));
        }
    }
    Ok(out)
}

/// Records that an external id does not belong to a series: the mapping never puts it back
/// there.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn reject_external_id(
    c: &Connection,
    namespace: &str,
    id: &str,
    series_id: i64,
    now: i64,
) -> Result<(), Error> {
    c.execute(
        "INSERT OR IGNORE INTO external_id_rejections (namespace, external_id, series_id, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![namespace, id, series_id, now],
    )?;
    Ok(())
}

/// An external id the user detached from a series.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rejection {
    pub namespace: String,
    pub id: String,
    pub series_id: i64,
}

/// Every rejected mapping, by series, namespace and id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_rejections(c: &Connection) -> Result<Vec<Rejection>, Error> {
    let mut st = c.prepare(
        "SELECT namespace, external_id, series_id FROM external_id_rejections
         ORDER BY series_id, namespace, external_id",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Rejection {
            namespace: r.get(0)?,
            id: r.get(1)?,
            series_id: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}
