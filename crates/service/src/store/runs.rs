//! The run history and the planner's decisions (mimamori v0.1.0 `decisions.go` and `runs.go`).

use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use super::Error;
use crate::planner::Decision;

/// One row of `runs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub id: i64,
    pub kind: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub stats_json: String,
    pub error: String,
}

/// Record a run's start and return its ID.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn start_run(c: &Connection, kind: &str, now: i64) -> Result<i64, Error> {
    c.execute(
        "INSERT INTO runs (kind, started_at) VALUES (?1, ?2)",
        params![kind, now],
    )?;
    Ok(c.last_insert_rowid())
}

/// Record a run's end, its stats and its error.
///
/// # Errors
/// `Error::NotFound` when no run has the ID; `Error::Sqlite` on write failure.
pub fn finish_run(
    c: &Connection,
    id: i64,
    now: i64,
    stats_json: &str,
    error: &str,
) -> Result<(), Error> {
    let n = c.execute(
        "UPDATE runs SET finished_at = ?1, stats_json = ?2, error = ?3 WHERE id = ?4",
        params![now, stats_json, error, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Store the decisions, replacing a run's earlier decision about the same release. Call it in
/// a transaction for a batch.
///
/// # Errors
/// `Error::Json` when the reasons do not serialise; `Error::Sqlite` on write failure.
pub fn save_decisions(c: &Connection, ds: &[Decision]) -> Result<(), Error> {
    let mut st = c.prepare_cached(
        "INSERT INTO decisions (run_id, infohash, series_id, verdict, reasons_json)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(run_id, infohash) DO UPDATE SET series_id = excluded.series_id,
             verdict = excluded.verdict, reasons_json = excluded.reasons_json",
    )?;
    for d in ds {
        st.execute(params![
            d.run_id,
            d.info_hash,
            d.series_id,
            d.verdict.as_str(),
            serde_json::to_string(&d.reasons)?,
        ])?;
    }
    Ok(())
}

/// Delete the decisions of runs started before `before`, keeping each series' latest run's
/// decisions. Works in batches of 5000; returns the number deleted.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn prune_decisions(c: &Connection, before: i64) -> Result<usize, Error> {
    const BATCH: usize = 5000;
    let mut total = 0;
    loop {
        let n = c.execute(
            "DELETE FROM decisions WHERE rowid IN (
                SELECT d.rowid FROM runs JOIN decisions d ON d.run_id = runs.id
                WHERE runs.started_at < ?1
                  AND (d.series_id IS NULL
                       OR d.run_id < (SELECT MAX(x.run_id) FROM decisions x WHERE x.series_id = d.series_id))
                LIMIT 5000)",
            params![before],
        )?;
        total += n;
        if n < BATCH {
            return Ok(total);
        }
    }
}

/// The runs, newest first; `limit` 0 means all.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_runs(c: &Connection, limit: usize) -> Result<Vec<Run>, Error> {
    let mut sql = String::from(
        "SELECT id, kind, started_at, finished_at, stats_json, error FROM runs ORDER BY id DESC",
    );
    if limit > 0 {
        sql.push_str(" LIMIT ?1");
    }
    let mut st = c.prepare(&sql)?;
    let map = |r: &rusqlite::Row<'_>| {
        Ok(Run {
            id: r.get(0)?,
            kind: r.get(1)?,
            started_at: r.get(2)?,
            finished_at: r.get(3)?,
            stats_json: r.get(4)?,
            error: r.get(5)?,
        })
    };
    let rows = if limit > 0 {
        st.query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], map)?
            .collect::<Result<_, _>>()?
    } else {
        st.query_map([], map)?.collect::<Result<_, _>>()?
    };
    Ok(rows)
}

/// The start time of the latest finished run of any of the kinds; `None` for none.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn last_run_start(c: &Connection, kinds: &[&str]) -> Result<Option<i64>, Error> {
    if kinds.is_empty() {
        return Ok(None);
    }
    let marks = vec!["?"; kinds.len()].join(", ");
    let sql = format!(
        "SELECT MAX(started_at) FROM runs WHERE finished_at IS NOT NULL AND kind IN ({marks})"
    );
    let v: Option<Option<i64>> = c
        .query_row(&sql, params_from_iter(kinds), |r| r.get(0))
        .optional()?;
    Ok(v.flatten())
}

/// Finish every unfinished run with `msg` as its error (a crash left them open); returns how
/// many.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn interrupt_runs(c: &Connection, now: i64, msg: &str) -> Result<usize, Error> {
    Ok(c.execute(
        "UPDATE runs SET finished_at = ?1, error = ?2 WHERE finished_at IS NULL",
        params![now, msg],
    )?)
}

/// Delete the finished runs started before `before` (their decisions go with them); returns
/// how many.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn prune_runs(c: &Connection, before: i64) -> Result<usize, Error> {
    Ok(c.execute(
        "DELETE FROM runs WHERE finished_at IS NOT NULL AND started_at < ?1",
        params![before],
    )?)
}
