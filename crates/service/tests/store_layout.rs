//! The show mapping (#51, packet layout), ported from mimamori v0.1.0
//! `internal/layout/mapping.go`: `Derive`, `Franchise` and `SanitizeName`. Every case of
//! `testdata/go-oracle/store_layout.json` must give what Go gave and leave every table as Go
//! left it; every `sanitize` row must match.
//!
//! A case derives twice: `want.result` is the first count, `want.again` the second (0
//! throughout), and `want.tables` the tables after both. `want.franchise` is `franchise` for
//! each `call.franchise` id after both.
//!
//! Intended differences from Go, and only these:
//! - A franchise error matches by kind: `not_found` is `Error::NotFound`.

mod common;

use mimamori_core::layout::sanitize_name;
use mimamori_service::layout::{derive, franchise};
use mimamori_service::store::Error;
use serde_json::{Value, json};

#[test]
fn sanitize_name_matches_go() {
    let file = common::oracle("store_layout.json");
    let rows = file["sanitize"].as_array().expect("sanitize");
    assert!(rows.len() > 2000, "{} rows", rows.len());
    let bad: Vec<String> = rows
        .iter()
        .filter_map(|r| {
            let (input, want) = (r["in"].as_str()?, r["out"].as_str()?);
            let got = sanitize_name(input);
            (got != want).then(|| format!("{input:?}: got {got:?} want {want:?}"))
        })
        .collect();
    common::assert_none("sanitize_name", &bad, rows.len());
}

fn franchise_json(c: &rusqlite::Connection, id: i64) -> Value {
    match franchise(c, id) {
        Ok(ids) => json!({"series_id": id, "ids": ids, "error": null}),
        Err(Error::NotFound) => json!({"series_id": id, "ids": [], "error_kind": "not_found"}),
        Err(e) => json!({"series_id": id, "error": e.to_string()}),
    }
}

fn want_franchise(w: &Value) -> Value {
    match w["error_kind"].as_str() {
        Some(kind) => json!({"series_id": w["series_id"], "ids": [], "error_kind": kind}),
        None => json!({"series_id": w["series_id"], "ids": w["ids"], "error": null}),
    }
}

#[test]
fn derive_and_franchise_match_go() {
    let file = common::oracle("store_layout.json");
    let masked = common::masked(&file);
    let cases = common::cases(&file);
    assert!(cases.len() >= 340, "{} cases", cases.len());
    let mut bad = Vec::new();
    for case in cases {
        let name = &case["name"];
        let st = common::seeded(case);
        let c = st.conn();
        let first = derive(c).map_err(|e| e.to_string());
        let again = derive(c).map_err(|e| e.to_string());
        let want = &case["want"];
        let want_first = want["error"].as_str().map_or_else(
            || Ok(want["result"].as_u64().expect("result")),
            |e| Err(e.to_owned()),
        );
        if first.as_ref().map(|&n| n as u64) != want_first.as_ref().map(|&n| n) {
            bad.push(format!("{name}: derive: got {first:?} want {want_first:?}"));
        }
        if again != Ok(0) {
            bad.push(format!("{name}: second derive: got {again:?} want Ok(0)"));
        }
        let wants = want["franchise"].as_array().map_or(&[][..], Vec::as_slice);
        for w in wants {
            let id = w["series_id"].as_i64().expect("series_id");
            let got = franchise_json(c, id);
            let want = want_franchise(w);
            if got != want {
                bad.push(format!("{name}: franchise {id}: got {got} want {want}"));
            }
        }
        bad.extend(common::compare_tables(c, case, &masked));
    }
    common::assert_none("derive", &bad, cases.len());
}
