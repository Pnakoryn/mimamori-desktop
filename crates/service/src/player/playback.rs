//! What a player verdict changes (step 10): the stored playback of an episode (resume point,
//! played ranges), the episode ledger, and the `AniList` entry through the offline queue.

use mimamori_core::ledger::{ACTOR_USER, EpisodeState};
use mimamori_core::watch::{Ranges, Verdict};
use rusqlite::{Connection, OptionalExtension, params};

use crate::ledger;
use crate::listsync::{ACCOUNT, Edit, Error, queue};
use crate::store::{self, Store};

/// The ledger reason of an episode marked watched by a verdict.
pub const WATCHED_REASON: &str = "watched in the player";

/// Where the player left an episode.
#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub played: Ranges,
    pub watched_at: Option<i64>,
}

/// What [`record`] changed besides the playback row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recorded {
    /// The ledger moved the episode to watched.
    pub ledger: bool,
    /// The list edit that was queued.
    pub list: Option<Edit>,
    /// Why the list edit was refused (not an error: no `AniList` ID, say).
    pub list_refused: Option<String>,
}

/// The stored playback of an episode.
///
/// # Errors
/// `store::Error` on a database failure or malformed stored ranges.
pub fn load(c: &Connection, series_id: i64, ep: u32) -> Result<Option<Stored>, store::Error> {
    let row = c
        .query_row(
            "SELECT position, duration, ranges_json, watched_at FROM playback
             WHERE series_id = ?1 AND episode = ?2",
            params![series_id, ep],
            |r| {
                Ok((
                    r.get::<_, Option<f64>>(0)?,
                    r.get::<_, Option<f64>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((position, duration, json, watched_at)) = row else {
        return Ok(None);
    };
    let pairs: Vec<(f64, f64)> = serde_json::from_str(&json)?;
    Ok(Some(Stored {
        position,
        duration,
        played: Ranges::from_pairs(&pairs),
        watched_at,
    }))
}

/// The finish date for `now`: `YYYY-MM-DD`, UTC.
#[must_use]
pub fn finish_date(now: i64) -> String {
    mimamori_core::rules::utc_date(now)
}

/// Stores the verdict's playback; when it says watched, marks the episode in the ledger and
/// queues the list progress (forward only).
///
/// # Errors
/// Any failure but a refused list edit, which comes back in [`Recorded::list_refused`].
pub fn record(
    st: &mut Store,
    series_id: i64,
    ep: u32,
    v: &Verdict,
    now: i64,
) -> Result<Recorded, Error> {
    let ranges = serde_json::to_string(v.played.pairs()).map_err(store::Error::from)?;
    st.conn()
        .execute(
            "INSERT INTO playback (series_id, episode, position, duration, ranges_json, watched_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(series_id, episode) DO UPDATE SET
                 position = excluded.position,
                 duration = COALESCE(excluded.duration, playback.duration),
                 ranges_json = excluded.ranges_json,
                 watched_at = COALESCE(playback.watched_at, excluded.watched_at),
                 updated_at = excluded.updated_at",
            params![
                series_id,
                ep,
                v.resume_at,
                v.duration,
                ranges,
                v.watched.then_some(now),
                now
            ],
        )
        .map_err(store::Error::from)?;
    if !v.watched {
        return Ok(Recorded::default());
    }

    let moved = ledger::set(
        st,
        series_id,
        &[ep],
        EpisodeState::Watched,
        ACTOR_USER,
        WATCHED_REASON,
        now,
    )?;
    let mut out = Recorded {
        ledger: !moved.is_empty(),
        ..Recorded::default()
    };

    let Some(edit) = list_edit(st.conn(), series_id, ep, now)? else {
        return Ok(out);
    };
    match queue::queue_edit(st, series_id, &edit, now) {
        Ok(()) => out.list = Some(edit),
        Err(Error::Refused(m)) => out.list_refused = Some(m),
        Err(e) => return Err(e),
    }
    Ok(out)
}

/// The edit that moves the list entry forward to episode `ep`, if any.
fn list_edit(c: &Connection, series_id: i64, ep: u32, now: i64) -> Result<Option<Edit>, Error> {
    let entry: Option<(String, i64, i64, Option<String>)> = c
        .query_row(
            "SELECT status, progress, repeat_count, started_at FROM series_list_entries
             WHERE series_id = ?1 AND instance = ?2",
            params![series_id, ACCOUNT],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(store::Error::from)?;
    let episodes: Option<i64> = c
        .query_row(
            "SELECT episodes FROM series WHERE id = ?1",
            [series_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(store::Error::from)?
        .flatten();
    let last = episodes.is_some_and(|n| n > 0 && n == i64::from(ep));
    let today = finish_date(now);
    let progress = i64::from(ep);

    if let (true, Some((status, _, repeats, _))) = (last, &entry)
        && status == "REPEATING"
    {
        return Ok(Some(Edit {
            progress: Some(progress),
            status: Some("COMPLETED".to_owned()),
            completed_at: Some(today),
            repeat_count: Some(repeats + 1),
            ..Edit::default()
        }));
    }
    if entry.as_ref().is_some_and(|e| e.1 >= progress) {
        return Ok(None);
    }

    let mut edit = Edit {
        progress: Some(progress),
        ..Edit::default()
    };
    let status = entry.as_ref().map(|e| e.0.as_str());
    let first_watch = matches!(status, None | Some("PLANNING"));
    if last && status != Some("COMPLETED") {
        edit.status = Some("COMPLETED".to_owned());
        edit.completed_at = Some(today.clone());
    } else if first_watch {
        edit.status = Some("CURRENT".to_owned());
    }
    let unstarted = entry
        .as_ref()
        .is_none_or(|e| e.3.as_deref().is_none_or(str::is_empty));
    if edit.status.is_some() && first_watch && unstarted {
        edit.started_at = Some(today);
    }
    Ok(Some(edit))
}
