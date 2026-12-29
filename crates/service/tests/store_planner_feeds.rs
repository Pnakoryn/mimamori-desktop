//! One planning pass without backfill (#95, step 8), ported from mimamori v0.1.0
//! `internal/planner` `Planner.Plan` then `Save`: the known releases, the airing feeds, the
//! uploader and category feeds, the final selection with its decisions, held and unresolved
//! episodes, run caps and the saved feed stamp. Every case of `testdata/go-oracle/
//! store_planner.json` whose request is feeds only (`request.mode` 1) must give Go's plan, send
//! each fake source Go's queries and leave every table as Go left it. The backfill stage and the
//! other cases are `store_planner.rs`.
//!
//! Also here: the series' search titles read from the store (`planner::search_titles`), which
//! backfill and manual search use: for every series of every case's seed, the store reads give
//! the inputs of a `search_titles` row of the file, and the result is that row's `want`.
//!
//! The allowed differences from Go are `common::planner::GO_ONLY`; nothing else may differ.

mod common;

use std::collections::BTreeMap;

use common::planner;
use mimamori_core::gates::RunCapsGate;
use mimamori_core::recognition::TitleKind;
use mimamori_service::planner::{self as pass, Mode, Options};
use mimamori_service::store;
use serde_json::{Value, json};

fn feeds_only(case: &Value) -> bool {
    planner::mode(case) == Mode::Feeds
}

#[test]
fn desktop_defaults() {
    let o = Options::default();
    assert_eq!(o.feed_interval, 900, "feed interval, seconds");
    assert_eq!(o.category, "1_2");
    assert_eq!(o.filter, 0);
    assert_eq!(o.query_budget, 20);
    assert_eq!(o.queries_per_series, 4);
    assert!((o.batch_min_coverage - 0.7).abs() < f64::EPSILON);
    assert_eq!(o.batch_max_group_rank, 0);
    assert_eq!(o.backoff_base, 6 * 3600);
    assert_eq!(o.backoff_max, 72 * 3600);
    assert_eq!(o.result_cap, 75);
    assert_eq!(o.known_age, 72 * 3600);
    assert_eq!(o.manual_queries, 6);
    assert_eq!(
        o.run_caps,
        RunCapsGate {
            enabled: false,
            per_run: 0,
            per_day: 0
        }
    );
}

#[test]
fn every_case_decodes() {
    let n = planner::decode_all(|_| true);
    assert_eq!(n, 471, "plan cases");
}

#[test]
fn feeds_only_plans_match_go() {
    planner::run("feeds-only plans", feeds_only, 72);
}

fn kind_name(k: TitleKind) -> &'static str {
    match k {
        TitleKind::Main => "main",
        TitleKind::Synonym => "synonym",
        TitleKind::User => "user",
        TitleKind::Folder => "folder",
    }
}

#[test]
fn search_titles_reads_the_store() {
    let file = common::oracle("store_planner.json");
    let rows: BTreeMap<String, Value> = file["search_titles"]
        .as_array()
        .expect("search_titles")
        .iter()
        .map(|r| {
            let key =
                json!({"series": r["series"], "queries": r["queries"], "titles": r["titles"]});
            (key.to_string(), r["want"].clone())
        })
        .collect();
    let mut bad = Vec::new();
    let mut checked = 0;
    for case in common::cases(&file) {
        let st = common::seeded(case);
        let c = st.conn();
        for s in store::list_series_rows(c).expect("list series") {
            let queries = store::list_series_queries(c, s.id).expect("queries");
            let titles: Vec<Value> = store::list_titles(c, s.id)
                .expect("titles")
                .iter()
                .map(|t| json!({"kind": kind_name(t.kind), "title": t.text}))
                .collect();
            let key = json!({
                "series": {"id": s.id, "title_english": s.title_english,
                    "title_native": s.title_native, "title_romaji": s.title_romaji},
                "queries": queries,
                "titles": titles,
            });
            let Some(want) = rows.get(&key.to_string()) else {
                bad.push(format!("{}: no search_titles row for {key}", case["name"]));
                continue;
            };
            let got = pass::search_titles(c, &s).expect("search titles");
            if json!(got) != *want {
                bad.push(format!(
                    "{}: series {}: got {got:?}, want {want}",
                    case["name"], s.id
                ));
            }
            checked += 1;
        }
    }
    common::assert_none("search titles", &bad, checked);
    assert!(checked >= 1300, "only {checked} series checked");
}
