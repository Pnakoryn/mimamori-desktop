//! Seeding and loading the rules engine from the store, ported from mimamori's
//! `internal/rules/defaults.go` (`docs/decisions/2026-12-17-38-rules-store.md`).

use std::collections::BTreeMap;

use mimamori_core::rules::{
    BlockedRelease, Engine, GroupLock, GroupPriority, Preferences, Ranking, SETTING_RANKING,
    StoredRule, default_ranking, default_rules,
};
use rusqlite::Connection;
use serde_json::Value;

use crate::store::{
    Error, Store, blocked_releases, create_rule, get_setting, group_locks, list_group_priority,
    list_rules, replace_group_priority, set_setting, set_setting_raw,
};

/// The setting that records the defaults were seeded.
pub const SETTING_SEEDED: &str = "rules.seeded";

/// What `load` builds the engine from.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    pub rules: Vec<StoredRule>,
    pub groups: Vec<GroupPriority>,
    pub ranking: Ranking,
    pub locks: BTreeMap<i64, GroupLock>,
    pub blocked: BTreeMap<i64, BTreeMap<String, BlockedRelease>>,
}

/// Write the default rules, group list and ranking once per database. Returns whether it
/// seeded. Does not validate the preferences.
///
/// # Errors
/// `Error::Json` when `rules.seeded` is not a boolean or null; a store error otherwise.
pub fn seed(st: &mut Store, prefs: &Preferences, now: i64) -> Result<bool, Error> {
    let ranking = serde_json::to_string(&default_ranking(&prefs.resolution))?;
    seed_with(st, prefs, &ranking, now)
}

/// `seed` as Go's services run it, from the config's preferences: there an empty
/// resolution list is the config's nil list, which Go writes as `"resolutions":null` (read
/// back the same as `[]`). The manual search seeds this way (#95).
///
/// # Errors
/// As `seed`.
pub fn seed_from_config(st: &mut Store, prefs: &Preferences, now: i64) -> Result<bool, Error> {
    let mut ranking = serde_json::to_string(&default_ranking(&prefs.resolution))?;
    if prefs.resolution.is_empty() {
        // The criteria come first and are names: the only match is the field itself.
        ranking = ranking.replacen("\"resolutions\":[]", "\"resolutions\":null", 1);
    }
    seed_with(st, prefs, &ranking, now)
}

fn seed_with(st: &mut Store, prefs: &Preferences, ranking: &str, now: i64) -> Result<bool, Error> {
    st.transaction(|c| {
        let seeded: Option<bool> = match get_setting(c, SETTING_SEEDED)? {
            Some(v) => serde_json::from_value(v)?,
            None => None,
        };
        if seeded == Some(true) {
            return Ok(false);
        }
        for r in default_rules() {
            create_rule(c, &r)?;
        }
        replace_group_priority(c, 0, &prefs.groups)?;
        set_setting_raw(c, SETTING_RANKING, ranking, now)?;
        set_setting(c, SETTING_SEEDED, &Value::Bool(true), now)?;
        Ok(true)
    })
}

/// Read everything the engine is built from, without validating it.
///
/// # Errors
/// A store error, or `Error::Json` when `rules.ranking` does not decode.
pub fn read(c: &Connection, prefs: &Preferences) -> Result<Stored, Error> {
    let ranking = match get_setting(c, SETTING_RANKING)? {
        None => default_ranking(&prefs.resolution),
        Some(Value::Null) => Ranking::default(),
        Some(v) => {
            // serde's derive also reads a struct from a JSON array; Go does not.
            serde_json::from_value::<BTreeMap<String, Value>>(v.clone())?;
            serde_json::from_value(v)?
        }
    };
    Ok(Stored {
        rules: list_rules(c)?,
        groups: list_group_priority(c)?,
        ranking,
        locks: group_locks(c)?,
        blocked: blocked_releases(c)?,
    })
}

/// Build the engine from the store.
///
/// # Errors
/// A read error, or `Error::Rules` when a rule or the ranking does not compile or validate.
pub fn load(c: &Connection, prefs: &Preferences) -> Result<Engine, Error> {
    let s = read(c, prefs)?;
    Ok(Engine::new(&s.rules, &s.groups, &s.ranking)?
        .with_group_locks(s.locks)
        .with_blocked(s.blocked))
}
