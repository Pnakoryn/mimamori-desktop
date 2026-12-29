//! The ledger's `Reconcile` (#38, port step 5, packet p3) against the Go oracle
//! `testdata/go-oracle/store_ledger_reconcile.json`: on a seeded store (series, library
//! files, downloads, releases, upgrades and ledger rows), the transitions it returns and every
//! table after the call, including the relinks it writes without returning them. Each grid
//! world is reconciled twice (`.../02 again`): one pass moves an episode at most one or two
//! steps, so the second pass may still change something, as in Go.

mod common;

use mimamori_core::ledger::EpisodeState;
use mimamori_service::ledger::{self, Transition};
use serde_json::{Value, json};

const ORACLE: &str = "store_ledger_reconcile.json";

fn transition_json(t: &Transition) -> Value {
    json!({
        "series_id": t.series_id,
        "episode": t.episode,
        "from": t.from.map_or("", EpisodeState::as_str),
        "to": t.to.as_str(),
        "actor": t.actor,
        "reason": t.reason,
        "download_id": t.download_id,
        "local_file_id": t.local_file_id,
        "local_path": t.local_path,
        "at": t.at,
    })
}

fn now_of(case: &Value) -> i64 {
    assert_eq!(case["call"]["fn"], "reconcile", "{}", case["name"]);
    case["call"]["now"].as_i64().expect("now")
}

/// Every case seeds and has a `now`; none expects an error.
#[test]
fn every_case_decodes() {
    let file = common::oracle(ORACLE);
    let cases = common::cases(&file);
    for case in cases {
        let _ = now_of(case);
        assert_eq!(case["want"]["error"], "", "{}", case["name"]);
        let _ = common::seeded(case);
    }
    assert_eq!(cases.len(), 395);
}

#[test]
fn reconcile_matches_go() {
    let file = common::oracle(ORACLE);
    let masked = common::masked(&file);
    let cases = common::cases(&file);
    let mut bad = Vec::new();
    for case in cases {
        let now = now_of(case);
        let mut st = common::seeded(case);
        match ledger::reconcile(&mut st, now) {
            Ok(ts) => {
                let got = Value::Array(ts.iter().map(transition_json).collect());
                if common::norm(&got) != common::norm(&case["want"]["result"]) {
                    bad.push(format!(
                        "{}: result\n  got  {got}\n  want {}",
                        case["name"], case["want"]["result"]
                    ));
                }
            }
            Err(e) => bad.push(format!("{}: unexpected error {e}", case["name"])),
        }
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("reconcile", &bad, cases.len());
}
