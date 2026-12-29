//! The offline edit queue (#68, decision 3): a list edit changes the local entry at once and
//! is queued; `flush` sends the queue when `AniList` is reachable. The newer change wins by
//! `AniList`'s `updatedAt`; a local edit that loses, or one `AniList` refuses, is dropped with
//! a notice. Rules: `docs/decisions/2026-12-17-68-offline-queue.md`.

use mimamori_core::metadata::ExternalId;
use rusqlite::{Connection, OptionalExtension, params};

use super::{ACCOUNT, Edit, Entry, Error, ListService, NAMESPACE, NotFound, db};
use crate::anilist::{self, FullUpdate};
use crate::store::{self, Store};

/// A queued edit of one list entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub series_id: i64,
    /// The entry's ID at the list.
    pub id: ExternalId,
    /// The merged fields of every queued edit of the entry.
    pub edit: Edit,
    /// The entry's `AniList` `updatedAt` when it was first edited; `None`: no entry yet.
    pub base_updated_at: Option<i64>,
    /// The last edit's time, Unix seconds.
    pub queued_at: i64,
}

/// Why a queued edit was dropped.
#[derive(Debug, Clone, PartialEq)]
pub enum Dropped {
    /// `AniList` changed the entry after the edit.
    Newer { remote_updated_at: i64 },
    /// The entry was removed on `AniList`.
    Removed,
    /// `AniList` turned the edit down; its text.
    Refused(String),
}

/// A dropped edit, for the UI to name.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub series_id: i64,
    pub id: ExternalId,
    pub edit: Edit,
    pub reason: Dropped,
}

/// What a flush did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Flushed {
    /// Edits `AniList` accepted.
    pub sent: usize,
    /// Edits dropped.
    pub notices: Vec<Notice>,
    /// Edits left queued after a failure, for the next flush.
    pub kept: usize,
}

fn refuse(text: impl Into<String>) -> Error {
    Error::Refused(text.into())
}

/// Applies `edit` to the series' list entry at once and queues it for `AniList`, merged with
/// an edit already queued (a field set here replaces the queued one).
///
/// # Errors
/// `Refused` for an empty or invalid edit, a series without an `AniList` ID, or a new entry
/// without a status; nothing is written then. `Store` on a database failure.
pub fn queue_edit(st: &mut Store, series_id: i64, edit: &Edit, now: i64) -> Result<(), Error> {
    if *edit == Edit::default() {
        return Err(refuse("an empty edit changes nothing"));
    }
    anilist::check_update(&FullUpdate {
        status: edit.status.clone(),
        progress: edit.progress,
        score: edit.score,
        repeat: edit.repeat_count,
        notes: edit.notes.clone(),
        started_at: edit.started_at.clone(),
        completed_at: edit.completed_at.clone(),
    })
    .map_err(|e| refuse(e.to_string()))?;
    st.transaction_with(|c| {
        let Some(id) = anilist_id(c, series_id)? else {
            return Err(refuse(format!("series {series_id} has no AniList ID")));
        };
        let (exists, base) = local_entry(c, series_id)?;
        if !exists && edit.status.is_none() {
            return Err(refuse("a new list entry needs a status"));
        }
        apply_locally(c, series_id, edit, exists, now)?;
        enqueue(c, series_id, &id, edit, base, now)?;
        Ok(())
    })
}

/// The series' `AniList` ID, its own entry first.
fn anilist_id(c: &Connection, series_id: i64) -> Result<Option<ExternalId>, store::Error> {
    Ok(c.query_row(
        "SELECT external_id FROM external_ids WHERE series_id = ?1 AND namespace = ?2
         ORDER BY entry DESC, external_id LIMIT 1",
        params![series_id, NAMESPACE],
        |r| r.get::<_, String>(0),
    )
    .optional()?
    .map(|id| ExternalId {
        namespace: NAMESPACE.to_owned(),
        id,
    }))
}

/// Whether the series has a list entry, and its `list_updated_at`.
fn local_entry(c: &Connection, series_id: i64) -> Result<(bool, Option<i64>), store::Error> {
    Ok(c.query_row(
        "SELECT list_updated_at FROM series_list_entries WHERE series_id = ?1 AND instance = ?2",
        params![series_id, ACCOUNT],
        |r| r.get(0),
    )
    .optional()?
    .map_or((false, None), |u| (true, u)))
}

/// Writes the set fields of `edit` into the local entry (created when missing) and the
/// series' list state; `list_updated_at` stays.
fn apply_locally(
    c: &Connection,
    series_id: i64,
    edit: &Edit,
    exists: bool,
    now: i64,
) -> Result<(), store::Error> {
    if !exists {
        c.execute(
            "INSERT INTO series_list_entries (series_id, instance, status, updated_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![series_id, ACCOUNT, edit.status, now],
        )?;
    }
    c.execute(
        "UPDATE series_list_entries SET status = COALESCE(?3, status),
            progress = COALESCE(?4, progress), score = COALESCE(?5, score),
            repeat_count = COALESCE(?6, repeat_count), started_at = COALESCE(?7, started_at),
            completed_at = COALESCE(?8, completed_at), notes = COALESCE(?9, notes),
            updated_at = ?10
         WHERE series_id = ?1 AND instance = ?2",
        params![
            series_id,
            ACCOUNT,
            edit.status,
            edit.progress,
            edit.score,
            edit.repeat_count,
            edit.started_at,
            edit.completed_at,
            edit.notes,
            now
        ],
    )?;
    if edit.status.is_some() || edit.progress.is_some() {
        c.execute(
            "UPDATE series SET list_status = COALESCE(?1, list_status),
                progress = COALESCE(?2, progress), updated_at = ?3 WHERE id = ?4",
            params![edit.status, edit.progress, now, series_id],
        )?;
    }
    Ok(())
}

/// Merges `edit` into the entry's queued edit; the first edit's base stays.
fn enqueue(
    c: &Connection,
    series_id: i64,
    id: &ExternalId,
    edit: &Edit,
    base: Option<i64>,
    now: i64,
) -> Result<(), store::Error> {
    c.execute(
        "INSERT INTO list_edit_queue (series_id, instance, namespace, external_id, status,
            progress, score, repeat_count, started_at, completed_at, notes, base_updated_at,
            queued_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT (series_id, instance) DO UPDATE SET
            namespace = excluded.namespace, external_id = excluded.external_id,
            status = COALESCE(excluded.status, status),
            progress = COALESCE(excluded.progress, progress),
            score = COALESCE(excluded.score, score),
            repeat_count = COALESCE(excluded.repeat_count, repeat_count),
            started_at = COALESCE(excluded.started_at, started_at),
            completed_at = COALESCE(excluded.completed_at, completed_at),
            notes = COALESCE(excluded.notes, notes),
            queued_at = excluded.queued_at",
        params![
            series_id,
            ACCOUNT,
            id.namespace,
            id.id,
            edit.status,
            edit.progress,
            edit.score,
            edit.repeat_count,
            edit.started_at,
            edit.completed_at,
            edit.notes,
            base,
            now
        ],
    )?;
    Ok(())
}

/// The queued edits, oldest first (then by series).
///
/// # Errors
/// `Store` on a database failure.
pub fn pending(c: &Connection) -> Result<Vec<Pending>, Error> {
    let mut q = c
        .prepare(
            "SELECT series_id, namespace, external_id, status, progress, score, repeat_count,
                started_at, completed_at, notes, base_updated_at, queued_at
             FROM list_edit_queue WHERE instance = ?1 ORDER BY queued_at, series_id",
        )
        .map_err(store::Error::from)?;
    let rows = q
        .query_map([ACCOUNT], |r| {
            Ok(Pending {
                series_id: r.get(0)?,
                id: ExternalId {
                    namespace: r.get(1)?,
                    id: r.get(2)?,
                },
                edit: Edit {
                    status: r.get(3)?,
                    progress: r.get(4)?,
                    score: r.get(5)?,
                    repeat_count: r.get(6)?,
                    started_at: r.get(7)?,
                    completed_at: r.get(8)?,
                    notes: r.get(9)?,
                },
                base_updated_at: r.get(10)?,
                queued_at: r.get(11)?,
            })
        })
        .map_err(store::Error::from)?;
    Ok(rows.collect::<Result<_, _>>().map_err(store::Error::from)?)
}

fn dequeue(c: &Connection, series_id: i64) -> Result<(), store::Error> {
    c.execute(
        "DELETE FROM list_edit_queue WHERE series_id = ?1 AND instance = ?2",
        params![series_id, ACCOUNT],
    )?;
    Ok(())
}

/// Writes `AniList`'s entry as the local one, with the series' list state.
fn write_entry(c: &Connection, series_id: i64, e: &Entry, now: i64) -> Result<(), store::Error> {
    db::set_list_entry(c, series_id, ACCOUNT, e, now)?;
    db::set_series_list_state(c, series_id, &e.status, e.progress, now)
}

/// Sends the queued edits, oldest first, after one read of the whole list. An edit whose
/// entry `AniList` changed after it (`updatedAt` later than the edit) or removed is dropped
/// with a notice and the local entry takes `AniList`'s state; an edit `AniList` refuses as
/// not found is dropped with a notice. Any other failure stops the flush and keeps the rest
/// queued. Each edit's local writes and its queue row commit together.
///
/// # Errors
/// `List` when the list cannot be read (nothing changes); `Store` on a database failure.
pub fn flush(st: &mut Store, service: &dyn ListService, now: i64) -> Result<Flushed, Error> {
    let queued = pending(st.conn())?;
    let mut out = Flushed::default();
    if queued.is_empty() {
        return Ok(out);
    }
    let remote = service.list(&[]).map_err(Error::List)?;
    for (i, p) in queued.iter().enumerate() {
        let theirs = remote.iter().find(|e| e.id == p.id);
        let reason = match theirs {
            None if p.base_updated_at.is_some() => {
                st.transaction(|c| {
                    db::delete_list_entry(c, p.series_id, ACCOUNT)?;
                    dequeue(c, p.series_id)
                })?;
                Dropped::Removed
            }
            Some(e) if e.updated_at.is_some_and(|u| u > p.queued_at) => {
                st.transaction(|c| {
                    write_entry(c, p.series_id, e, now)?;
                    dequeue(c, p.series_id)
                })?;
                Dropped::Newer {
                    remote_updated_at: e.updated_at.unwrap_or_default(),
                }
            }
            _ => match service.save_edit(&p.id, &p.edit) {
                Ok(e) => {
                    st.transaction(|c| {
                        write_entry(c, p.series_id, &e, now)?;
                        dequeue(c, p.series_id)
                    })?;
                    out.sent += 1;
                    continue;
                }
                Err(e) if e.is::<NotFound>() => {
                    st.transaction(|c| dequeue(c, p.series_id))?;
                    Dropped::Refused(e.to_string())
                }
                Err(_) => {
                    out.kept = queued.len() - i;
                    break;
                }
            },
        };
        out.notices.push(Notice {
            series_id: p.series_id,
            id: p.id.clone(),
            edit: p.edit.clone(),
            reason,
        });
    }
    Ok(out)
}
