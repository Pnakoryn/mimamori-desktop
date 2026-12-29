//! The store writes and reads of the list sync, ported from mimamori v0.1.0 `internal/store`
//! (`UpsertSeries`, `SetSeriesListState`, `SetSeriesMonitored`, `ReplaceTitles`,
//! `ReplaceSynonymsOf`, `ReplaceRelations` and the list entries of `series.go`). Go reads the
//! clock; these take `now`.

use mimamori_core::metadata::GO_ZERO_UNIX;
use mimamori_core::recognition::{Level, normalize};
use rusqlite::{Connection, OptionalExtension, params};

use super::Entry;
use crate::store::Error;

/// What `Apply` reads of a stored series.
pub(super) struct SeriesState {
    pub id: i64,
    pub list_status: String,
    pub progress: i64,
    pub monitored: bool,
}

/// Every series by id (`ListSeries`, the columns Apply reads).
pub(super) fn list_series(c: &Connection) -> Result<Vec<SeriesState>, Error> {
    let mut st =
        c.prepare("SELECT id, list_status, progress, monitored FROM series ORDER BY id")?;
    let rows = st.query_map([], |r| {
        Ok(SeriesState {
            id: r.get(0)?,
            list_status: r.get(1)?,
            progress: r.get(2)?,
            monitored: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Whether the series is monitored; `NotFound` when there is no such series.
pub(super) fn series_monitored(c: &Connection, id: i64) -> Result<bool, Error> {
    c.query_row("SELECT monitored FROM series WHERE id = ?1", [id], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or(Error::NotFound)
}

fn must_affect(n: usize) -> Result<(), Error> {
    if n == 0 { Err(Error::NotFound) } else { Ok(()) }
}

/// `SetSeriesListState`.
pub(super) fn set_series_list_state(
    c: &Connection,
    id: i64,
    status: &str,
    progress: i64,
    now: i64,
) -> Result<(), Error> {
    must_affect(c.execute(
        "UPDATE series SET list_status = ?1, progress = ?2, updated_at = ?3 WHERE id = ?4",
        params![status, progress, now, id],
    )?)
}

/// `SetSeriesMonitored`: monitoring also marks the series tracked.
pub(super) fn set_series_monitored(c: &Connection, id: i64, monitored: bool) -> Result<(), Error> {
    must_affect(c.execute(
        "UPDATE series SET monitored = ?1, tracked = tracked OR ?1 WHERE id = ?2",
        params![monitored, id],
    )?)
}

/// `UpsertSeries` of an entry with media: a new row is monitored; an existing one keeps its
/// user-owned fields, moves its old next airing to the last aired one when it changed and
/// drops the fetched cover file when the cover URL changed.
pub(super) fn upsert_series(
    c: &Connection,
    id: i64,
    e: &Entry,
    titles: [&str; 3],
    now: i64,
) -> Result<(), Error> {
    let m = &e.media;
    let episodes = (m.episodes > 0).then_some(m.episodes);
    let year = (m.year > 0).then_some(m.year);
    let cover = (!m.cover.is_empty()).then_some(m.cover.as_str());
    let next_ep = m.next_airing.map(|n| n.episode);
    let next_at = m.next_airing.map(|n| n.at.unwrap_or(GO_ZERO_UNIX));
    c.execute(
        "INSERT INTO series (id, title_romaji, title_english, title_native, format,
            airing_status, episodes, next_airing_ep, next_airing_at, season_year, list_status,
            progress, monitored, updated_at, last_aired_ep, last_aired_at, cover_url)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, NULL, NULL, ?14)
         ON CONFLICT(id) DO UPDATE SET
            last_aired_ep = CASE WHEN series.next_airing_ep IS NOT NULL
                AND series.next_airing_ep IS NOT excluded.next_airing_ep
                THEN series.next_airing_ep ELSE series.last_aired_ep END,
            last_aired_at = CASE WHEN series.next_airing_ep IS NOT NULL
                AND series.next_airing_ep IS NOT excluded.next_airing_ep
                THEN series.next_airing_at ELSE series.last_aired_at END,
            cover_file = CASE WHEN series.cover_url IS NOT excluded.cover_url THEN NULL
                ELSE series.cover_file END,
            cover_url = excluded.cover_url,
            title_romaji = excluded.title_romaji,
            title_english = excluded.title_english, title_native = excluded.title_native,
            format = excluded.format, airing_status = excluded.airing_status,
            episodes = excluded.episodes, next_airing_ep = excluded.next_airing_ep,
            next_airing_at = excluded.next_airing_at, season_year = excluded.season_year,
            list_status = excluded.list_status, progress = excluded.progress,
            updated_at = excluded.updated_at",
        params![
            id, titles[0], titles[1], titles[2], m.format, m.status, episodes, next_ep, next_at,
            year, e.status, e.progress, now, cover
        ],
    )?;
    Ok(())
}

/// Trimmed, de-duplicated, non-empty titles (Go's `titles`), each with its normalized form.
pub(super) fn clean_titles<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for n in names {
        let n = n.trim();
        if n.is_empty() || out.iter().any(|(t, _)| t == n) {
            continue;
        }
        out.push((n.to_owned(), normalize(n, Level::Full)));
    }
    out
}

/// `ReplaceTitles` of the main kind: a user or folder row with the same text stays.
pub(super) fn replace_main_titles(
    c: &Connection,
    id: i64,
    titles: &[(String, String)],
    provider: &str,
) -> Result<(), Error> {
    c.execute(
        "DELETE FROM series_titles WHERE series_id = ?1 AND kind = 'main'",
        [id],
    )?;
    for (t, n) in titles {
        c.execute(
            "INSERT INTO series_titles (series_id, title, kind, normalized, provider)
             VALUES (?1, ?2, 'main', ?3, ?4)
             ON CONFLICT(series_id, title) DO UPDATE SET kind = excluded.kind,
                normalized = excluded.normalized, provider = excluded.provider
             WHERE series_titles.kind NOT IN ('user', 'folder')",
            params![id, t, n, provider],
        )?;
    }
    Ok(())
}

/// `ReplaceSynonymsOf`: the provider's synonyms of the series become `titles`; a title of
/// another kind stays as it is.
pub(super) fn replace_synonyms_of(
    c: &Connection,
    id: i64,
    provider: &str,
    titles: &[(String, String)],
) -> Result<(), Error> {
    c.execute(
        "DELETE FROM series_titles WHERE series_id = ?1 AND kind = 'synonym' AND provider = ?2",
        params![id, provider],
    )?;
    for (t, n) in titles {
        c.execute(
            "INSERT INTO series_titles (series_id, title, kind, normalized, provider)
             VALUES (?1, ?2, 'synonym', ?3, ?4)
             ON CONFLICT(series_id, title) DO UPDATE SET provider = excluded.provider
             WHERE series_titles.kind = 'synonym'",
            params![id, t, n, provider],
        )?;
    }
    Ok(())
}

/// `ReplaceRelations`: (namespace, related id, type).
pub(super) fn replace_relations(
    c: &Connection,
    id: i64,
    rels: &[(&str, &str, &str)],
) -> Result<(), Error> {
    c.execute("DELETE FROM series_relations WHERE series_id = ?1", [id])?;
    for (ns, related, kind) in rels {
        c.execute(
            "INSERT OR IGNORE INTO series_relations (series_id, namespace, related_id,
                relation_type) VALUES (?1, ?2, ?3, ?4)",
            params![id, ns, related, kind],
        )?;
    }
    Ok(())
}

/// `SetListEntry`: the instance's entry of a series, with the desktop's extra fields.
pub(super) fn set_list_entry(
    c: &Connection,
    series_id: i64,
    instance: &str,
    e: &Entry,
    now: i64,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO series_list_entries (series_id, instance, status, progress, score,
            repeat_count, started_at, completed_at, notes, list_updated_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (series_id, instance) DO UPDATE SET status = excluded.status,
            progress = excluded.progress, score = excluded.score,
            repeat_count = excluded.repeat_count, started_at = excluded.started_at,
            completed_at = excluded.completed_at, notes = excluded.notes,
            list_updated_at = excluded.list_updated_at, updated_at = excluded.updated_at",
        params![
            series_id,
            instance,
            e.status,
            e.progress,
            e.score,
            e.repeat_count,
            e.started_at,
            e.completed_at,
            e.notes,
            e.updated_at,
            now
        ],
    )?;
    Ok(())
}

/// `ReplaceListEntries`: every row goes, then each of `entries` is written.
pub(super) fn replace_list_entries(
    c: &Connection,
    entries: &[(i64, &str, &Entry)],
    now: i64,
) -> Result<(), Error> {
    c.execute("DELETE FROM series_list_entries", [])?;
    for (sid, instance, e) in entries {
        set_list_entry(c, *sid, instance, e, now)?;
    }
    Ok(())
}

/// `DeleteListEntry`; none is not an error.
pub(super) fn delete_list_entry(
    c: &Connection,
    series_id: i64,
    instance: &str,
) -> Result<(), Error> {
    c.execute(
        "DELETE FROM series_list_entries WHERE series_id = ?1 AND instance = ?2",
        params![series_id, instance],
    )?;
    Ok(())
}

/// `ListEntriesOf`: (instance, status, progress) by instance.
pub(super) fn list_entries_of(
    c: &Connection,
    series_id: i64,
) -> Result<Vec<(String, String, i64)>, Error> {
    let mut st = c.prepare(
        "SELECT instance, status, progress FROM series_list_entries WHERE series_id = ?1
         ORDER BY instance",
    )?;
    let rows = st.query_map([series_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn entry(n: i64) -> Entry {
        Entry {
            status: format!("S{n}"),
            progress: n + 1,
            #[allow(clippy::cast_precision_loss)]
            score: n as f64 + 0.5,
            repeat_count: n + 2,
            started_at: format!("{}", n + 3),
            completed_at: format!("{}", n + 4),
            notes: format!("notes {n}"),
            updated_at: Some(n + 5),
            ..Entry::default()
        }
    }

    /// Every column of the row, as text.
    fn row(c: &Connection) -> Vec<String> {
        c.query_row(
            "SELECT status, progress, score, repeat_count, started_at, completed_at, notes,
                    list_updated_at, updated_at FROM series_list_entries",
            [],
            |r| {
                (0..9)
                    .map(|i| {
                        Ok(match r.get::<_, rusqlite::types::Value>(i)? {
                            rusqlite::types::Value::Integer(n) => n.to_string(),
                            rusqlite::types::Value::Real(f) => f.to_string(),
                            rusqlite::types::Value::Text(t) => t,
                            other => format!("{other:?}"),
                        })
                    })
                    .collect()
            },
        )
        .expect("one row")
    }

    #[test]
    fn an_entry_keeps_every_field_in_its_column() {
        let db = std::env::temp_dir().join(format!("mimamori-entry-{}.db", std::process::id()));
        let st = Store::open(&db).expect("store");
        let c = st.conn();
        c.execute(
            "INSERT INTO series (id, title_romaji, updated_at) VALUES (1, 'Show', 0)",
            [],
        )
        .expect("series");
        set_list_entry(c, 1, "anilist", &entry(10), 99).expect("insert");
        let want = [
            "S10", "11", "10.5", "12", "13", "14", "notes 10", "15", "99",
        ];
        assert_eq!(row(c), want);
        set_list_entry(c, 1, "anilist", &entry(20), 100).expect("update");
        let want = [
            "S20", "21", "20.5", "22", "23", "24", "notes 20", "25", "100",
        ];
        assert_eq!(row(c), want);
        drop(st);
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{end}", db.display()));
        }
    }
}
