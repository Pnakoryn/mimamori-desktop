//! The `SubsPlease` schedule bind (Go `bindSchedule`, mimamori v0.1.0
//! `internal/orchestrator/schedule.go`): the series the weekly schedule covers are locked to
//! `SubsPlease`, at most once per [`subsplease::SCHEDULE_TTL`].

use std::collections::BTreeMap;

use mimamori_core::gates;
use mimamori_core::recognition;
use mimamori_core::rules::LockOrigin;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::followed::followed;
use crate::source::{self, subsplease};
use crate::store::{self, Store};

/// The marker of a bind within the last [`subsplease::SCHEDULE_TTL`].
pub const BOUND_KEY: &str = "subsplease:schedule:bound";
/// The schedule titles the last bind could not match to a followed series (JSON array).
pub const UNMATCHED_KEY: &str = "subsplease:schedule:unmatched";
/// The weekday and time of the series the last bind matched (JSON object by series id).
pub const TIMES_KEY: &str = "subsplease:schedule:times";

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// A source of the weekly airing schedule (`SubsPlease`).
pub trait ScheduleSource {
    /// The weekly schedule.
    ///
    /// # Errors
    /// The source's failure.
    fn schedule(&self) -> Result<Vec<subsplease::ScheduleEntry>, source::Error>;
}

impl ScheduleSource for subsplease::Service {
    fn schedule(&self) -> Result<Vec<subsplease::ScheduleEntry>, source::Error> {
        subsplease::Service::schedule(self)
    }
}

/// The weekday (`"Monday"`) and UTC time a followed series airs on `SubsPlease`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleTime {
    pub weekday: String,
    pub time: String,
}

/// The titles the last bind could not match (Go `ScheduleUnmatched`); empty before any bind.
///
/// # Errors
/// A store failure or a stored value that does not decode.
pub fn schedule_unmatched(c: &Connection, now: i64) -> Result<Vec<String>, store::Error> {
    match store::cache_get(c, UNMATCHED_KEY, now)? {
        Some(b) => Ok(serde_json::from_slice::<Option<Vec<String>>>(&b)?.unwrap_or_default()),
        None => Ok(Vec::new()),
    }
}

/// The schedule times of the series the last bind matched, by series id (Go
/// `ScheduleTimes`); empty before any bind. Keys that are not ids are left out.
///
/// # Errors
/// A store failure or a stored value that does not decode.
pub fn schedule_times(
    c: &Connection,
    now: i64,
) -> Result<BTreeMap<i64, ScheduleTime>, store::Error> {
    let Some(b) = store::cache_get(c, TIMES_KEY, now)? else {
        return Ok(BTreeMap::new());
    };
    let raw: Option<BTreeMap<String, ScheduleTime>> = serde_json::from_slice(&b)?;
    Ok(raw
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| k.parse().ok().map(|id| (id, v)))
        .collect())
}

/// Locks the series the schedule covers to `SubsPlease` (Go `bindSchedule`). Only a confident
/// recognition match to a followed series binds, and only a series without a lock row; the
/// other titles go to the unmatched list. Ok is the step's summary, Err its error text.
///
/// # Errors
/// No source or engine, a schedule failure, a gate or store failure.
pub fn bind_schedule(
    st: &mut Store,
    src: Option<&dyn ScheduleSource>,
    eng: Option<&recognition::Engine>,
    gates: &gates::Config,
    now: i64,
) -> Result<String, String> {
    let (Some(src), Some(eng)) = (src, eng) else {
        return Err("no schedule source".to_owned());
    };
    let c = st.conn();
    let s = |e: store::Error| e.to_string();
    if store::cache_get(c, BOUND_KEY, now).map_err(s)?.is_some() {
        return Ok("subsplease schedule: bound less than 6h ago".to_owned());
    }
    let entries = src.schedule().map_err(|e| e.to_string())?;
    let all = store::list_series_rows(c).map_err(s)?;
    let is_followed = followed(c, gates).map_err(s)?;
    let followed: BTreeMap<i64, bool> = all.iter().map(|r| (r.id, is_followed(r))).collect();
    let (mut matched, mut locked) = (0usize, 0usize);
    let mut unmatched: Vec<&str> = Vec::new();
    let mut times: BTreeMap<String, ScheduleTime> = BTreeMap::new();
    for e in &entries {
        let m = eng.identify_title(&e.title);
        if !m.identified
            || m.confidence < eng.threshold()
            || m.series_id <= 0
            || !followed.get(&m.series_id).copied().unwrap_or(false)
        {
            unmatched.push(&e.title);
            continue;
        }
        matched += 1;
        times.insert(
            m.series_id.to_string(),
            ScheduleTime {
                weekday: WEEKDAYS
                    .get(usize::from(e.weekday))
                    .copied()
                    .unwrap_or_default()
                    .to_owned(),
                time: e.time.clone(),
            },
        );
        if store::lock_group_if_unset(c, m.series_id, "SubsPlease", LockOrigin::Schedule, now)
            .map_err(s)?
        {
            locked += 1;
        }
    }
    let json = |v: serde_json::Result<Vec<u8>>| v.map_err(|e| format!("json: {e}"));
    store::cache_set(
        c,
        UNMATCHED_KEY,
        &json(serde_json::to_vec(&unmatched))?,
        None,
    )
    .map_err(s)?;
    store::cache_set(c, TIMES_KEY, &json(serde_json::to_vec(&times))?, None).map_err(s)?;
    let ttl = i64::try_from(subsplease::SCHEDULE_TTL.as_secs()).unwrap_or(i64::MAX);
    store::cache_set(c, BOUND_KEY, b"1", Some(now.saturating_add(ttl))).map_err(s)?;
    Ok(format!(
        "subsplease schedule: {} entries, {matched} matched, {locked} locked, {} unmatched",
        entries.len(),
        unmatched.len()
    ))
}
