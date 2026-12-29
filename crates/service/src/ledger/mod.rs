//! The store-backed episode ledger, ported from mimamori's `internal/ledger` and
//! `internal/store/ledger.go`: reading the rows, applying transitions and the user's moves.

use std::collections::{BTreeMap, BTreeSet};

use mimamori_core::ledger::{
    ACTOR_UNDO, ACTOR_USER, EpisodeRecord, EpisodeState, allowed, is_request,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::store::{Error, Store};

mod reconcile;

pub use reconcile::{VANISHED_ERROR, reconcile};

/// One planned change of an episode's state (Go's `store.EpisodeTransition`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    pub series_id: i64,
    pub episode: u32,
    /// The state the episode must be in now; `None`: it has no row.
    pub from: Option<EpisodeState>,
    pub to: EpisodeState,
    pub actor: String,
    pub reason: String,
    pub download_id: Option<i64>,
    pub local_file_id: Option<i64>,
    pub local_path: String,
    /// Unix seconds.
    pub at: i64,
}

fn name(s: Option<EpisodeState>) -> &'static str {
    s.map_or("", EpisodeState::as_str)
}

/// The `episode_state` rows of `series_ids` (all rows when empty), by series and episode.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_episode_states(
    c: &Connection,
    series_ids: &[i64],
) -> Result<Vec<EpisodeRecord>, Error> {
    let mut sql = String::from(
        "SELECT series_id, episode, state, download_id, local_file_id, local_path, actor,
                reason, updated_at FROM episode_state",
    );
    if !series_ids.is_empty() {
        let marks = vec!["?"; series_ids.len()].join(",");
        sql.push_str(" WHERE series_id IN (");
        sql.push_str(&marks);
        sql.push(')');
    }
    sql.push_str(" ORDER BY series_id, episode");
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(series_ids), |r| {
        let state: String = r.get(2)?;
        Ok(EpisodeRecord {
            series_id: r.get(0)?,
            episode: r.get(1)?,
            state: EpisodeState::parse(&state),
            download_id: r.get(3)?,
            local_file_id: r.get(4)?,
            local_path: r.get(5)?,
            actor: r.get(6)?,
            reason: r.get(7)?,
            updated_at: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The ledger rows of `series_ids` (all when empty), by series then episode.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn load(
    c: &Connection,
    series_ids: &[i64],
) -> Result<BTreeMap<i64, BTreeMap<u32, EpisodeRecord>>, Error> {
    let mut out: BTreeMap<i64, BTreeMap<u32, EpisodeRecord>> = BTreeMap::new();
    for r in list_episode_states(c, series_ids)? {
        out.entry(r.series_id).or_default().insert(r.episode, r);
    }
    Ok(out)
}

/// Apply `ts` in order on the caller's transaction, each checked against the state the
/// previous one left.
///
/// # Errors
/// `Error::StaleTransition` when an episode is not in its transition's `from` state;
/// `Error::Sqlite` on write failure (an unknown series or download).
pub fn apply_transitions_tx(c: &Connection, ts: &[Transition]) -> Result<(), Error> {
    for t in ts {
        let cur: Option<String> = c
            .query_row(
                "SELECT state FROM episode_state WHERE series_id = ?1 AND episode = ?2",
                params![t.series_id, t.episode],
                |r| r.get(0),
            )
            .optional()?;
        let cur = cur.unwrap_or_default();
        if cur != name(t.from) {
            return Err(Error::StaleTransition(format!(
                "series {} episode {} is \"{cur}\", not \"{}\"",
                t.series_id,
                t.episode,
                name(t.from)
            )));
        }
        if t.from == Some(t.to) && t.actor.is_empty() {
            c.execute(
                "UPDATE episode_state SET download_id = ?1, local_file_id = ?2, local_path = ?3
                 WHERE series_id = ?4 AND episode = ?5",
                params![
                    t.download_id,
                    t.local_file_id,
                    t.local_path,
                    t.series_id,
                    t.episode
                ],
            )?;
            continue;
        }
        c.execute(
            "INSERT INTO episode_state
                 (series_id, episode, state, download_id, local_file_id, local_path, actor,
                  reason, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(series_id, episode) DO UPDATE SET
                 state = excluded.state, download_id = excluded.download_id,
                 local_file_id = excluded.local_file_id, local_path = excluded.local_path,
                 actor = excluded.actor, reason = excluded.reason,
                 updated_at = excluded.updated_at",
            params![
                t.series_id,
                t.episode,
                t.to.as_str(),
                t.download_id,
                t.local_file_id,
                t.local_path,
                t.actor,
                t.reason,
                t.at
            ],
        )?;
        c.execute(
            "INSERT INTO episode_history
                 (series_id, episode, from_state, to_state, actor, reason, download_id,
                  local_file_id, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                t.series_id,
                t.episode,
                name(t.from),
                t.to.as_str(),
                t.actor,
                t.reason,
                t.download_id,
                t.local_file_id,
                t.at
            ],
        )?;
    }
    Ok(())
}

/// Apply `ts` in one transaction: a stale or failing transition leaves nothing applied.
///
/// # Errors
/// As [`apply_transitions_tx`].
pub fn apply_transitions(st: &mut Store, ts: &[Transition]) -> Result<(), Error> {
    if ts.is_empty() {
        return Ok(());
    }
    st.transaction(|c| apply_transitions_tx(c, ts))
}

/// Move `episodes` of a series to `to` as `actor`, all or nothing. Returns the transitions
/// made (an episode already in `to` makes none, except a plain wanted episode a person now
/// requests).
///
/// # Errors
/// `Error::NotAllowed` when a move is refused; `Error::Sqlite` on read or write failure.
pub fn set(
    st: &mut Store,
    series_id: i64,
    episodes: &[u32],
    to: EpisodeState,
    actor: &str,
    reason: &str,
    now: i64,
) -> Result<Vec<Transition>, Error> {
    st.transaction(|c| set_tx(c, series_id, episodes, to, actor, reason, now))
}

/// `set` inside the caller's transaction (it writes through `c`, commits nothing).
///
/// # Errors
/// As `set`.
pub fn set_tx(
    c: &Connection,
    series_id: i64,
    episodes: &[u32],
    to: EpisodeState,
    actor: &str,
    reason: &str,
    now: i64,
) -> Result<Vec<Transition>, Error> {
    let rows = load(c, &[series_id])?;
    let rows = rows.get(&series_id);
    let mut seen = BTreeSet::new();
    let mut ts = Vec::new();
    for &ep in episodes {
        if !seen.insert(ep) {
            continue;
        }
        let rec = rows.and_then(|m| m.get(&ep));
        let from = rec.and_then(|r| r.state);
        if from == Some(to) {
            let remark = to == EpisodeState::Wanted
                && rec.is_some_and(|r| {
                    let mut as_actor = r.clone();
                    actor.clone_into(&mut as_actor.actor);
                    !is_request(r) && is_request(&as_actor)
                });
            if !remark {
                continue;
            }
        } else if !allowed(from, to, actor) {
            let f = from.map_or("(none)", EpisodeState::as_str);
            return Err(Error::NotAllowed(format!(
                "episode {ep} {f} -> {} by {actor}",
                to.as_str()
            )));
        }
        ts.push(Transition {
            series_id,
            episode: ep,
            from,
            to,
            actor: actor.to_owned(),
            reason: reason.to_owned(),
            download_id: rec.and_then(|r| r.download_id),
            local_file_id: rec.and_then(|r| r.local_file_id),
            local_path: rec.map_or_else(String::new, |r| r.local_path.clone()),
            at: now,
        });
    }
    apply_transitions_tx(c, &ts)?;
    Ok(ts)
}

fn or_default<'a>(reason: &'a str, default: &'a str) -> &'a str {
    if reason.is_empty() { default } else { reason }
}

/// Request `episodes` again (wanted, by the user).
///
/// # Errors
/// As [`set`].
pub fn request(
    st: &mut Store,
    series_id: i64,
    episodes: &[u32],
    reason: &str,
    now: i64,
) -> Result<Vec<Transition>, Error> {
    let reason = or_default(reason, "requested again");
    set(
        st,
        series_id,
        episodes,
        EpisodeState::Wanted,
        ACTOR_USER,
        reason,
        now,
    )
}

/// Undo a skip of `episodes` (wanted again, but not a request).
///
/// # Errors
/// As [`set`].
pub fn unskip(
    st: &mut Store,
    series_id: i64,
    episodes: &[u32],
    reason: &str,
    now: i64,
) -> Result<Vec<Transition>, Error> {
    let reason = or_default(reason, "skip undone");
    set(
        st,
        series_id,
        episodes,
        EpisodeState::Wanted,
        ACTOR_UNDO,
        reason,
        now,
    )
}

/// Skip `episodes`.
///
/// # Errors
/// As [`set`].
pub fn skip(
    st: &mut Store,
    series_id: i64,
    episodes: &[u32],
    reason: &str,
    now: i64,
) -> Result<Vec<Transition>, Error> {
    let reason = or_default(reason, "skipped");
    set(
        st,
        series_id,
        episodes,
        EpisodeState::Skipped,
        ACTOR_USER,
        reason,
        now,
    )
}

/// Block `episodes`.
///
/// # Errors
/// As [`set`].
pub fn block(
    st: &mut Store,
    series_id: i64,
    episodes: &[u32],
    reason: &str,
    now: i64,
) -> Result<Vec<Transition>, Error> {
    let reason = or_default(reason, "blocked");
    set(
        st,
        series_id,
        episodes,
        EpisodeState::Blocked,
        ACTOR_USER,
        reason,
        now,
    )
}
