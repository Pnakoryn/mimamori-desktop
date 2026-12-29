//! The franchise walk (#68, step 7), ported from mimamori v0.1.0
//! `internal/franchise/franchise.go` `Resolve`: the PREQUEL edges from the catalog's
//! `series_relations` and the cached `anilist_media` rows are followed round by round (at
//! most 20 rounds and 200 ids), fetching every `AniList` id that is neither a catalog series
//! nor cached, and the answers are stored in `anilist_media`. Every case of
//! `testdata/go-oracle/store_franchise.json` must fetch the ids Go fetched, in the same
//! batches, return Go's count and error and leave every table as Go left it.
//!
//! Intended differences from Go, and only these:
//! - Go reads the wall clock for `fetched_at`; Rust takes `now` (`call.now`; the oracle pins
//!   Go's values to it) and stores Unix seconds (`to_desktop` translates Go's RFC 3339 text).
//! - The fetch returns `Err((media, error))` where Go returns both: `media` is what came back
//!   with the error (`call.partial`).

mod common;

use std::collections::BTreeMap;

use mimamori_core::anilist::Media;
use mimamori_service::franchise::{MAX_IDS, MAX_ROUNDS, resolve};
use serde::Deserialize;
use serde_json::{Map, Value};

/// Oracle cases, and of them the ones that end in an error and that fetch nothing.
const CASES: usize = 213;
const ERRORS: usize = 16;
const NO_FETCH: usize = 59;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    #[serde(rename = "fn")]
    func: String,
    now: i64,
    media: Vec<Media>,
    errors: Vec<Option<String>>,
    partial: bool,
    unasked: Option<Media>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Want {
    result: usize,
    error: Option<String>,
    asked: Vec<Vec<i64>>,
    tables: Map<String, Value>,
}

fn decode(case: &Value) -> (Call, Want) {
    let name = &case["name"];
    let call: Call = serde_json::from_value(case["call"].clone())
        .unwrap_or_else(|e| panic!("{name}: call: {e}"));
    let want: Want = serde_json::from_value(case["want"].clone())
        .unwrap_or_else(|e| panic!("{name}: want: {e}"));
    assert_eq!(call.func, "resolve", "{name}: fn");
    assert!(want.asked.len() <= MAX_ROUNDS, "{name}: rounds");
    assert!(
        want.asked.iter().map(Vec::len).sum::<usize>() <= MAX_IDS,
        "{name}: ids"
    );
    (call, want)
}

/// The fake fetch's answers to `ids`: the case's media among them, then the unasked one; the
/// n-th call fails with `errors[n]` when set, carrying what it knows when `partial`.
fn answer(
    call: &Call,
    known: &BTreeMap<i64, Media>,
    n: usize,
    ids: &[i64],
) -> Result<Vec<Media>, (Vec<Media>, String)> {
    let failure = call.errors.get(n).cloned().flatten();
    if let (Some(e), false) = (&failure, call.partial) {
        return Err((Vec::new(), e.clone()));
    }
    let mut out: Vec<Media> = ids.iter().filter_map(|id| known.get(id).cloned()).collect();
    out.extend(call.unasked.clone());
    match failure {
        Some(e) => Err((out, e)),
        None => Ok(out),
    }
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_franchise.json");
    let cases = common::cases(&file);
    assert_eq!(cases.len(), CASES, "cases");
    assert_eq!(
        common::masked(&file),
        Vec::<String>::new(),
        "nothing is masked"
    );
    let (mut errors, mut none) = (0, 0);
    for case in cases {
        let (_, want) = decode(case);
        errors += usize::from(want.error.is_some());
        none += usize::from(want.asked.is_empty());
        let _ = common::seeded(case);
        assert!(
            want.tables.keys().all(|t| t == "anilist_media"),
            "{}: tables {:?}",
            case["name"],
            want.tables.keys()
        );
    }
    assert_eq!(
        (errors, none),
        (ERRORS, NO_FETCH),
        "errors, cases without a fetch"
    );
}

#[test]
fn resolve_matches_go() {
    let file = common::oracle("store_franchise.json");
    let masked = common::masked(&file);
    let cases = common::cases(&file);
    let mut bad = Vec::new();
    for case in cases {
        let name = &case["name"];
        let (call, want) = decode(case);
        let known: BTreeMap<i64, Media> = call.media.iter().map(|m| (m.id, m.clone())).collect();
        let st = common::seeded(case);
        let mut asked: Vec<Vec<i64>> = Vec::new();
        let mut fetch = |ids: &[i64]| {
            asked.push(ids.to_vec());
            answer(&call, &known, asked.len() - 1, ids)
        };
        let (n, res) = resolve(st.conn(), call.now, &mut fetch);
        if asked != want.asked {
            bad.push(format!("{name}: asked {asked:?}, want {:?}", want.asked));
        }
        if n != want.result {
            bad.push(format!("{name}: fetched {n}, want {}", want.result));
        }
        match (res, &want.error) {
            (Ok(()), None) => {}
            (Err(e), Some(text)) if e.to_string() == *text => {}
            (got, text) => bad.push(format!("{name}: {got:?}, want error {text:?}")),
        }
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("franchise resolve", &bad, cases.len());
}
