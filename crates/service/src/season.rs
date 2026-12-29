//! The season page's list, ported from mimamori v0.1.0 `internal/season/season.go` `Get`: one
//! `AniList` season from `kv_cache` when fetched within 24 h, else from the lister (then
//! cached), split into sequels of watched shows and the rest.

use std::collections::BTreeMap;

use mimamori_core::layout::display_title;
use mimamori_core::metadata::{GO_ZERO_UNIX, SeasonEntry};
use mimamori_core::season::{Season, watched};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::store::{Error, cache_get, cache_set, list_external_ids, list_series};

pub const CACHE_TTL: i64 = 86_400;

/// The season lister: (name, year) to the season's entries, or an error text.
pub type Lister<'a> = dyn FnMut(&str, i64) -> Result<Vec<SeasonEntry>, String> + 'a;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub entry: SeasonEntry,
    /// The catalog series of the entry; 0 when it has none.
    pub series_id: i64,
    /// The series has a list status, watched or not.
    pub on_list: bool,
    /// The title of the watched series this entry is the sequel of; empty when none.
    pub sequel_of: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonResult {
    pub season: Season,
    pub sequels: Vec<Entry>,
    pub others: Vec<Entry>,
    pub fetched_at: i64,
}

/// What Go's `json.Unmarshal` accepts: `null` and `{}` are the zero time and no entries.
fn read_cache(raw: &[u8]) -> Option<(i64, Vec<SeasonEntry>)> {
    let v: Value = serde_json::from_slice(raw).ok()?;
    let empty = serde_json::Map::new();
    let o = match &v {
        Value::Null => &empty,
        Value::Object(o) => o,
        _ => return None,
    };
    // A value in Go's own shape (`FetchedAt`, `Entries`) is one the port did not translate:
    // Go's decoder rejected it.
    if o.keys().any(|k| k != "fetched_at" && k != "entries") {
        return None;
    }
    let fetched_at = match o.get("fetched_at") {
        None | Some(Value::Null) => GO_ZERO_UNIX,
        Some(t) => t.as_i64()?,
    };
    let entries = match o.get("entries") {
        None | Some(Value::Null) => Vec::new(),
        Some(e) => serde_json::from_value(e.clone()).ok()?,
    };
    Some((fetched_at, entries))
}

/// The season from `kv_cache` (`season:<slug>`) when not expired at `now`, else from `lister`
/// (name, year), cached until `now + CACHE_TTL`.
///
/// # Errors
/// An unknown season name, the lister's text, or a store failure.
pub fn get(
    c: &Connection,
    lister: &mut Lister<'_>,
    s: &Season,
    now: i64,
) -> Result<SeasonResult, Error> {
    s.check().map_err(Error::Other)?;
    let key = format!("season:{}", s.slug());
    let cached = cache_get(c, &key, now)?.and_then(|raw| read_cache(&raw));
    let (fetched_at, entries) = if let Some(hit) = cached {
        hit
    } else {
        let entries = lister(&s.name, s.year).map_err(Error::Other)?;
        let value = json!({"fetched_at": now, "entries": entries});
        cache_set(c, &key, value.to_string().as_bytes(), Some(now + CACHE_TTL))?;
        (now, entries)
    };
    let (sequels, others) = classify(c, entries)?;
    Ok(SeasonResult {
        season: s.clone(),
        sequels,
        others,
        fetched_at,
    })
}

fn classify(c: &Connection, entries: Vec<SeasonEntry>) -> Result<(Vec<Entry>, Vec<Entry>), Error> {
    let series: BTreeMap<i64, _> = list_series(c)?.into_iter().map(|s| (s.id, s)).collect();
    let status: BTreeMap<i64, String> = {
        let mut st = c.prepare("SELECT id, list_status FROM series")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let by_anilist: BTreeMap<String, i64> = list_external_ids(c)?
        .into_iter()
        .filter(|e| e.namespace == "anilist")
        .map(|e| (e.id, e.series_id))
        .collect();
    let (mut sequels, mut others) = (Vec::new(), Vec::new());
    for entry in entries {
        let series_id = by_anilist.get(&entry.media.id.id).copied().unwrap_or(0);
        let on_list = status.get(&series_id).is_some_and(|s| !s.is_empty());
        let sequel_of = entry
            .media
            .relations
            .iter()
            .filter(|r| r.kind == "PREQUEL" && r.target.namespace == "anilist")
            .filter_map(|r| by_anilist.get(&r.target.id))
            .find(|id| status.get(id).is_some_and(|s| watched(s)))
            .and_then(|id| series.get(id))
            .map_or_else(String::new, |p| {
                display_title(p.id, &p.title_romaji, &p.title_english, &p.title_native)
            });
        let sequel = !sequel_of.is_empty();
        let e = Entry {
            entry,
            series_id,
            on_list,
            sequel_of,
        };
        if sequel { &mut sequels } else { &mut others }.push(e);
    }
    Ok((sequels, others))
}
