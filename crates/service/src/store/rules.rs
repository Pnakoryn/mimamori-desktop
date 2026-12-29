//! The store reads and writes `rules::seed` and `rules::read` use: rules, group priority
//! lists, group locks, blocked releases and raw settings.

use std::collections::BTreeMap;

use mimamori_core::rules::{
    BlockedRelease, GroupLock, GroupPriority, LockOrigin, RuleCondition, StoredRule,
};
use rusqlite::{Connection, OptionalExtension, params};

use super::Error;

/// Insert a rule (its ID is ignored) and return the new ID.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn create_rule(c: &Connection, r: &StoredRule) -> Result<i64, Error> {
    c.execute(
        "INSERT INTO rules (name, enabled, priority, action, match, scope_series_json, conditions_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            r.name,
            r.enabled,
            r.priority,
            r.action,
            r.match_mode,
            serde_json::to_string(&r.scope)?,
            serde_json::to_string(&r.conditions)?,
        ],
    )?;
    Ok(c.last_insert_rowid())
}

/// Every rule, enabled or not, highest priority first.
///
/// # Errors
/// `Error::Json` when a scope or conditions column is not a JSON list; `Error::Sqlite` on
/// query failure.
pub fn list_rules(c: &Connection) -> Result<Vec<StoredRule>, Error> {
    let mut st = c.prepare(
        "SELECT id, name, enabled, priority, action, match, scope_series_json, conditions_json
         FROM rules ORDER BY priority DESC, id",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            StoredRule {
                id: r.get(0)?,
                name: r.get(1)?,
                enabled: r.get(2)?,
                priority: r.get(3)?,
                action: r.get(4)?,
                match_mode: r.get(5)?,
                ..StoredRule::default()
            },
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (mut rule, scope, conds) = row?;
        if let Some(s) = scope {
            rule.scope = serde_json::from_str::<Option<Vec<i64>>>(&s)?.unwrap_or_default();
        }
        if let Some(s) = conds {
            rule.conditions =
                serde_json::from_str::<Option<Vec<RuleCondition>>>(&s)?.unwrap_or_default();
        }
        out.push(rule);
    }
    Ok(out)
}

/// Replace the group priority list of a series (0 is the global list); the first of a
/// repeated name keeps its rank.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn replace_group_priority(
    c: &Connection,
    series_id: i64,
    groups: &[String],
) -> Result<(), Error> {
    c.execute(
        "DELETE FROM group_priority WHERE scope_series_id = ?1",
        [series_id],
    )?;
    let mut st = c.prepare(
        "INSERT OR IGNORE INTO group_priority (group_name, rank, scope_series_id)
         VALUES (?1, ?2, ?3)",
    )?;
    for (i, g) in groups.iter().enumerate() {
        st.execute(params![
            g,
            i64::try_from(i + 1).unwrap_or(i64::MAX),
            series_id
        ])?;
    }
    Ok(())
}

/// Every group priority entry, by series then rank.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_group_priority(c: &Connection) -> Result<Vec<GroupPriority>, Error> {
    let mut st = c.prepare(
        "SELECT group_name, rank, scope_series_id FROM group_priority
         ORDER BY scope_series_id, rank, group_name",
    )?;
    let rows = st.query_map([], |r| {
        Ok(GroupPriority {
            group: r.get(0)?,
            rank: r.get(1)?,
            series_id: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Every group lock by series ID, `unlocked` rows included.
///
/// # Errors
/// `Error::Sqlite` on query failure or a row with an unknown origin.
pub fn group_locks(c: &Connection) -> Result<BTreeMap<i64, GroupLock>, Error> {
    let mut st = c.prepare("SELECT series_id, group_name, origin FROM series_group_lock")?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (id, group, origin) = row?;
        out.insert(id, lock_of(group, &origin)?);
    }
    Ok(out)
}

fn lock_of(group: String, origin: &str) -> Result<GroupLock, Error> {
    let origin = LockOrigin::parse(origin).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            format!("unknown lock origin {origin:?}").into(),
        )
    })?;
    Ok(GroupLock { group, origin })
}

/// The group lock of one series, an `unlocked` row included; `None` without a row.
///
/// # Errors
/// `Error::Sqlite` on query failure or a row with an unknown origin.
pub fn group_lock(c: &Connection, series_id: i64) -> Result<Option<GroupLock>, Error> {
    let row: Option<(String, String)> = c
        .query_row(
            "SELECT group_name, origin FROM series_group_lock WHERE series_id = ?1",
            [series_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(group, origin)| lock_of(group, &origin))
        .transpose()
}

/// Lock a series to a group unless it has a lock row (an `unlocked` one counts); whether it
/// inserted.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn lock_group_if_unset(
    c: &Connection,
    series_id: i64,
    group: &str,
    origin: LockOrigin,
    now: i64,
) -> Result<bool, Error> {
    let n = c.execute(
        "INSERT INTO series_group_lock (series_id, group_name, origin, updated_at)
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(series_id) DO NOTHING",
        params![series_id, group, origin.as_str(), now],
    )?;
    Ok(n > 0)
}

/// The distinct, sorted groups of the series' releases covering an episode (`""` when none
/// was parsed).
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn episode_groups(c: &Connection, series_id: i64, ep: u32) -> Result<Vec<String>, Error> {
    let mut st = c.prepare(
        "SELECT DISTINCT COALESCE(json_extract(parsed_json, '$.Group'), '') FROM releases
         WHERE series_id = ?1 AND ep_from <= ?2 AND COALESCE(ep_to, ep_from) >= ?2 ORDER BY 1",
    )?;
    let rows = st.query_map(params![series_id, ep], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Block a release for a series; the hash is lower-cased and a second block keeps the first.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn block_release(
    c: &Connection,
    series_id: i64,
    info_hash: &str,
    title: &str,
    now: i64,
    by: &str,
) -> Result<(), Error> {
    c.execute(
        "INSERT OR IGNORE INTO blocked_releases (series_id, infohash, title, blocked_at, blocked_by)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![series_id, info_hash.to_lowercase(), title, now, by],
    )?;
    Ok(())
}

/// Series ID to (last aired episode, its air time) for the series with both set.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn last_aired(c: &Connection) -> Result<BTreeMap<i64, (u32, i64)>, Error> {
    let mut st = c.prepare(
        "SELECT id, last_aired_ep, last_aired_at FROM series
         WHERE last_aired_ep IS NOT NULL AND last_aired_at IS NOT NULL",
    )?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Every blocked release by series ID, then by infohash as stored.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn blocked_releases(
    c: &Connection,
) -> Result<BTreeMap<i64, BTreeMap<String, BlockedRelease>>, Error> {
    let mut st = c.prepare(
        "SELECT series_id, infohash, title, blocked_at, blocked_by FROM blocked_releases",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            BlockedRelease {
                title: r.get(2)?,
                blocked_at: r.get(3)?,
                blocked_by: r.get(4)?,
            },
        ))
    })?;
    let mut out: BTreeMap<i64, BTreeMap<String, BlockedRelease>> = BTreeMap::new();
    for row in rows {
        let (id, hash, b) = row?;
        out.entry(id).or_default().insert(hash, b);
    }
    Ok(out)
}

/// Write a setting (upsert) from JSON text, stored unchanged.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn set_setting_raw(c: &Connection, key: &str, json: &str, now: i64) -> Result<(), Error> {
    c.execute(
        "INSERT INTO settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json,
                                        updated_at = excluded.updated_at",
        params![key, json, now],
    )?;
    Ok(())
}
