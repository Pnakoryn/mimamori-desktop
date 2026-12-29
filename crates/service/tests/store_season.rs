//! The season page's list (#68, step 7), ported from mimamori v0.1.0
//! `internal/season/season.go` `Get`: one `AniList` season from `kv_cache` when fetched
//! within 24 h, else from the lister (then cached), split into sequels of watched shows and
//! the rest over `series` and `external_ids`. Every case of
//! `testdata/go-oracle/store_season.json` must give what Go gave, call the lister as often as
//! Go did and leave every table as Go left it.
//!
//! Intended differences from Go, and only these:
//! - Go checks the cache's expiry against the wall clock; Rust against `now` (`call.now`).
//!   The oracle's seeded expiries are far from both, and the ones Go wrote are pinned to
//!   `call.now + 86400`.
//! - The cached value is the desktop's JSON (`{"fetched_at", "entries": [{"media",
//!   "start_unix"}]}`), not Go's default struct encoding; `common::to_desktop` translates
//!   Go's (`translate_season_cache`), and JSON values compare by meaning.
//! - Times are Unix seconds: `fetched_at` is the row's `fetched_at_unix`, an entry's start
//!   its `start_unix` (`None` for Go's zero time).

mod common;

use std::cell::RefCell;

use mimamori_core::metadata::{Media, SeasonEntry};
use mimamori_core::season::Season;
use mimamori_service::season::{Entry, SeasonResult, get};
use mimamori_service::store::Error;
use serde::Deserialize;
use serde_json::{Map, Value};

/// Oracle cases, of them failing ones and ones served from the cache.
const CASES: usize = 258;
const ERRORS: usize = 14;
const NO_LISTER_CALL: usize = 54;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryRow {
    media: Media,
    start: Option<String>,
    start_unix: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lister {
    entries: Vec<EntryRow>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    #[serde(rename = "fn")]
    func: String,
    season: Season,
    now: i64,
    lister: Lister,
}

#[derive(Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
struct ResultEntry {
    media: Media,
    start: Option<String>,
    start_unix: Option<i64>,
    series_id: i64,
    on_list: bool,
    sequel_of: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultRow {
    season: Season,
    sequels: Vec<ResultEntry>,
    others: Vec<ResultEntry>,
    fetched_at: String,
    fetched_at_unix: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Want {
    result: Option<ResultRow>,
    error: Option<String>,
    lister_calls: usize,
    tables: Map<String, Value>,
}

/// The desktop's cached season (`kv_cache` value of `season:<year>-<name>`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cached {
    fetched_at: i64,
    entries: Vec<SeasonEntry>,
}

/// A cache hit's translated seed holds what Go served: the cached entries, in order, are
/// the result's sequels and others, and its time is the result's.
fn check_hit(case: &Value, call: &Call, r: &ResultRow) {
    let name = &case["name"];
    let key = format!("season:{}", call.season.slug());
    let mut seed = case["seed"].as_object().cloned().unwrap_or_default();
    common::to_desktop(&mut seed);
    let raw = seed["kv_cache"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["key"] == key.as_str()))
        .and_then(|row| row["value"].as_str())
        .unwrap_or_else(|| panic!("{name}: no cached {key}"));
    let cached: Cached =
        serde_json::from_str(raw).unwrap_or_else(|e| panic!("{name}: cached {raw}: {e}"));
    assert_eq!(cached.fetched_at, r.fetched_at_unix, "{name}: fetched_at");
    let mut ids: Vec<&str> = r
        .sequels
        .iter()
        .chain(&r.others)
        .map(|e| e.media.id.id.as_str())
        .collect();
    let mut cached_ids: Vec<&str> = cached
        .entries
        .iter()
        .map(|e| e.media.id.id.as_str())
        .collect();
    ids.sort_unstable();
    cached_ids.sort_unstable();
    assert_eq!(cached_ids, ids, "{name}: cached entries");
}

fn decode(case: &Value) -> (Call, Want) {
    let name = &case["name"];
    let call: Call = serde_json::from_value(case["call"].clone())
        .unwrap_or_else(|e| panic!("{name}: call: {e}"));
    let want: Want = serde_json::from_value(case["want"].clone())
        .unwrap_or_else(|e| panic!("{name}: want: {e}"));
    assert_eq!(call.func, "get", "{name}: fn");
    assert_eq!(
        want.result.is_some(),
        want.error.is_none(),
        "{name}: a result or an error"
    );
    for e in &call.lister.entries {
        assert_eq!(e.start.is_some(), e.start_unix.is_some(), "{name}: start");
    }
    if let Some(r) = &want.result {
        assert!(r.fetched_at.ends_with('Z'), "{name}: fetched_at in UTC");
        for e in r.sequels.iter().chain(&r.others) {
            assert_eq!(e.start.is_some(), e.start_unix.is_some(), "{name}: start");
        }
    }
    (call, want)
}

/// The fields of a Rust entry that the oracle's `ResultEntry` holds, the RFC 3339 `start`
/// taken from Go's row (Rust keeps Unix seconds only).
fn same_entries(got: &[Entry], want: &[ResultEntry]) -> bool {
    got.len() == want.len()
        && got.iter().zip(want).all(|(g, w)| {
            g.entry.media == w.media
                && g.entry.start == w.start_unix
                && g.series_id == w.series_id
                && g.on_list == w.on_list
                && g.sequel_of == w.sequel_of
        })
}

fn check(name: &Value, want: &Want, got: Result<SeasonResult, Error>, calls: usize) -> Vec<String> {
    let mut bad = Vec::new();
    if calls != want.lister_calls {
        bad.push(format!(
            "{name}: lister called {calls} times, want {}",
            want.lister_calls
        ));
    }
    match (got, &want.result, &want.error) {
        (Ok(r), Some(w), None) => {
            if r.season != w.season || r.fetched_at != w.fetched_at_unix {
                bad.push(format!(
                    "{name}: season {:?} fetched at {}, want {:?} at {}",
                    r.season, r.fetched_at, w.season, w.fetched_at_unix
                ));
            }
            if !same_entries(&r.sequels, &w.sequels) || !same_entries(&r.others, &w.others) {
                bad.push(format!(
                    "{name}: sequels {:?}, others {:?}; want {:?}, {:?}",
                    r.sequels
                        .iter()
                        .map(|e| &e.entry.media.id.id)
                        .collect::<Vec<_>>(),
                    r.others
                        .iter()
                        .map(|e| &e.entry.media.id.id)
                        .collect::<Vec<_>>(),
                    w.sequels.iter().map(|e| &e.media.id.id).collect::<Vec<_>>(),
                    w.others.iter().map(|e| &e.media.id.id).collect::<Vec<_>>()
                ));
            }
        }
        (Err(e), None, Some(text)) => {
            if e.to_string() != *text {
                bad.push(format!("{name}: error {e:?} ({e}), want {text:?}"));
            }
        }
        (Ok(r), _, Some(text)) => {
            bad.push(format!("{name}: got {:?}, want error {text:?}", r.season));
        }
        (Err(e), _, _) => bad.push(format!("{name}: unexpected error {e}")),
        (Ok(_), None, None) => unreachable!("decode checks a result or an error"),
    }
    bad
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_season.json");
    let cases = common::cases(&file);
    assert_eq!(cases.len(), CASES, "cases");
    assert_eq!(
        common::masked(&file),
        Vec::<String>::new(),
        "nothing is masked"
    );
    let (mut errors, mut cached) = (0, 0);
    for case in cases {
        let (call, want) = decode(case);
        errors += usize::from(want.error.is_some());
        cached += usize::from(want.lister_calls == 0);
        if let (0, Some(r)) = (want.lister_calls, &want.result) {
            check_hit(case, &call, r);
        }
        let _ = common::seeded(case);
        let state = common::want_state(case);
        assert!(
            want.tables.keys().all(|t| t == "kv_cache") && state.contains_key("library_roots"),
            "{}: tables {:?}",
            case["name"],
            want.tables.keys()
        );
    }
    assert_eq!(
        (errors, cached),
        (ERRORS, NO_LISTER_CALL),
        "errors, cache hits"
    );
}

#[test]
fn get_matches_go() {
    let file = common::oracle("store_season.json");
    let masked = common::masked(&file);
    let cases = common::cases(&file);
    let mut bad = Vec::new();
    for case in cases {
        let name = &case["name"];
        let (call, want) = decode(case);
        let st = common::seeded(case);
        let asked = RefCell::new(Vec::new());
        let entries: Vec<SeasonEntry> = call
            .lister
            .entries
            .iter()
            .map(|e| SeasonEntry {
                media: e.media.clone(),
                start: e.start_unix,
            })
            .collect();
        let mut lister = |season: &str, year: i64| {
            asked.borrow_mut().push((season.to_owned(), year));
            match &call.lister.error {
                Some(e) => Err(e.clone()),
                None => Ok(entries.clone()),
            }
        };
        let got = get(st.conn(), &mut lister, &call.season, call.now);
        let asked = asked.into_inner();
        if asked
            .iter()
            .any(|(n, y)| *n != call.season.name || *y != call.season.year)
        {
            bad.push(format!("{name}: lister asked for {asked:?}"));
        }
        bad.extend(check(name, &want, got, asked.len()));
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("season get", &bad, cases.len());
}
