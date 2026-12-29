//! The store side of the cross-provider ID mapping (#68, step 7), ported from mimamori v0.1.0
//! `internal/idmap/mapper.go`: `Mapper::new`, `resolve`, `resolve_looked`, `find` and
//! `expand` over `external_ids`, `id_conflicts`, `external_id_rejections` and `series`. Every
//! case of `testdata/go-oracle/store_idmap.json` must give what Go gave and leave every table
//! as Go left it.
//!
//! Every call runs in its own transaction, as Go's tests do (`Store::WithTx`); a failing call
//! rolls back. Go reads the wall clock; Rust takes `now` (`call.now`), and the oracle pins
//! the clock columns Go wrote to it, so nothing is masked.
//!
//! Intended differences from Go: none. Errors match Go's text exactly.

mod common;

use mimamori_core::idmap::{Db, parse_tsv, relations_db};
use mimamori_core::metadata::ExternalId;
use mimamori_core::relations::Table;
use mimamori_service::idmap::{IdConflict, Mapper, Outcome};
use mimamori_service::store::Error;
use serde::Deserialize;
use serde_json::Value;

/// The calls with the number of oracle cases of each.
const CALLS: [(&str, usize); 4] = [
    ("resolve", 283),
    ("resolve_looked", 67),
    ("find", 59),
    ("expand", 38),
];

/// Cases whose call fails (all `exact`).
const ERRORS: usize = 3;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    #[serde(rename = "fn")]
    func: String,
    primary: String,
    own: Vec<String>,
    source: String,
    offline: Option<String>,
    relations: Option<String>,
    now: i64,
    media: Option<String>,
    ids: Option<Vec<String>>,
    looked_source: Option<String>,
}

#[derive(Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
struct ConflictRow {
    id: i64,
    kind: String,
    namespace: String,
    external_id: String,
    series_id: i64,
    other_series_id: i64,
    other_id: String,
    source: String,
    hold: bool,
    detail: String,
    status: String,
    resolution: String,
    created_at: i64,
    updated_at: i64,
}

#[derive(Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
struct OutcomeRow {
    series_id: i64,
    created: bool,
    conflicts: Vec<ConflictRow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Want {
    result: Value,
    error: Option<String>,
    error_kind: Option<String>,
    tables: serde_json::Map<String, Value>,
}

/// "namespace:id", split at the first colon (":5" has an empty namespace).
fn ext(s: &str) -> ExternalId {
    let (namespace, id) = s.split_once(':').expect("namespace:id");
    ExternalId {
        namespace: namespace.to_owned(),
        id: id.to_owned(),
    }
}

fn exts(ss: &[String]) -> Vec<ExternalId> {
    ss.iter().map(|s| ext(s)).collect()
}

/// What a call returned, in the oracle's shape.
#[derive(PartialEq, Eq, Debug)]
enum Got {
    Outcome(OutcomeRow),
    Find(i64),
    Expand(Vec<String>),
}

/// Go's result of a call that succeeded.
fn want_result(func: &str, v: &Value, name: &Value) -> Got {
    match func {
        "resolve" | "resolve_looked" => Got::Outcome(
            serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{name}: outcome: {e}")),
        ),
        "find" => Got::Find(v.as_i64().unwrap_or_else(|| panic!("{name}: find result"))),
        "expand" => Got::Expand(
            serde_json::from_value(v.clone())
                .unwrap_or_else(|e| panic!("{name}: expand result: {e}")),
        ),
        other => panic!("{name}: unknown fn {other}"),
    }
}

fn decode(case: &Value) -> (Call, Want) {
    let name = &case["name"];
    let call: Call = serde_json::from_value(case["call"].clone())
        .unwrap_or_else(|e| panic!("{name}: call: {e}"));
    let want: Want = serde_json::from_value(case["want"].clone())
        .unwrap_or_else(|e| panic!("{name}: want: {e}"));
    if want.error.is_none() {
        let _ = want_result(&call.func, &want.result, name);
    } else {
        assert!(want.result.is_null(), "{name}: a result with an error");
    }
    (call, want)
}

fn conflict_row(c: &IdConflict) -> ConflictRow {
    ConflictRow {
        id: c.id,
        kind: c.kind.clone(),
        namespace: c.namespace.clone(),
        external_id: c.external_id.clone(),
        series_id: c.series_id,
        other_series_id: c.other_series_id,
        other_id: c.other_id.clone(),
        source: c.source.clone(),
        hold: c.hold,
        detail: c.detail.clone(),
        status: c.status.clone(),
        resolution: c.resolution.clone(),
        created_at: c.created_at,
        updated_at: c.updated_at,
    }
}

fn outcome(o: &Outcome) -> Got {
    Got::Outcome(OutcomeRow {
        series_id: o.series_id,
        created: o.created,
        conflicts: o.conflicts.iter().map(conflict_row).collect(),
    })
}

fn databases(call: &Call, name: &Value) -> (Option<Db>, Option<Db>) {
    let offline = call
        .offline
        .as_deref()
        .map(|t| parse_tsv(t).unwrap_or_else(|e| panic!("{name}: offline: {e}")));
    let rel = call.relations.as_deref().map(|t| {
        relations_db(&Table::parse(t).unwrap_or_else(|e| panic!("{name}: relations: {e}")))
    });
    (offline, rel)
}

/// Runs the call in a transaction of `st`.
fn run(st: &mut mimamori_service::store::Store, call: &Call, name: &Value) -> Result<Got, Error> {
    let (offline, rel) = databases(call, name);
    let primary = ext(&call.primary);
    let own = exts(&call.own);
    st.transaction(|c| {
        let m = Mapper::new(c, offline.as_ref(), rel.as_ref(), call.now)?;
        Ok(match call.func.as_str() {
            "resolve" => outcome(&m.resolve(&primary, &own, &call.source)?),
            "resolve_looked" => outcome(&m.resolve_looked(
                &primary,
                &own,
                &call.source,
                &ext(call.media.as_deref().expect("media")),
                &exts(call.ids.as_deref().expect("ids")),
                call.looked_source.as_deref().expect("looked_source"),
            )?),
            "find" => Got::Find(m.find(&primary, &own, &call.source)?),
            "expand" => Got::Expand(
                m.expand(&primary, &own)
                    .iter()
                    .map(|e| format!("{}:{}", e.namespace, e.id))
                    .collect(),
            ),
            other => panic!("{name}: unknown fn {other}"),
        })
    })
}

fn check(name: &Value, call: &Call, want: &Want, got: Result<Got, Error>) -> Option<String> {
    match (got, &want.error) {
        (Ok(v), None) => {
            let w = want_result(&call.func, &want.result, name);
            (v != w).then(|| format!("{name}: result\n  got  {v:?}\n  want {w:?}"))
        }
        (Ok(v), Some(e)) => Some(format!("{name}: got {v:?}, want error {e:?}")),
        (Err(e), None) => Some(format!("{name}: unexpected error {e}")),
        (Err(e), Some(text)) => {
            assert_eq!(want.error_kind.as_deref(), Some("exact"), "{name}: kind");
            (e.to_string() != *text).then(|| format!("{name}: error {e:?} ({e}), want {text:?}"))
        }
    }
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_idmap.json");
    let cases = common::cases(&file);
    assert_eq!(
        common::masked(&file),
        Vec::<String>::new(),
        "nothing is masked"
    );
    for (func, n) in CALLS {
        let got = cases.iter().filter(|c| c["call"]["fn"] == func).count();
        assert_eq!(got, n, "cases of {func}");
    }
    assert_eq!(cases.len(), CALLS.iter().map(|(_, n)| n).sum::<usize>());
    let mut errors = 0;
    for case in cases {
        let (call, want) = decode(case);
        errors += usize::from(want.error.is_some());
        assert!(!call.func.is_empty(), "{}: fn", case["name"]);
        let _ = common::seeded(case);
        assert!(
            want.tables
                .keys()
                .all(|t| common::TABLES.contains(&t.as_str())),
            "{}: tables {:?}",
            case["name"],
            want.tables.keys()
        );
    }
    assert_eq!(errors, ERRORS, "failing cases");
}

#[test]
fn mapper_matches_go() {
    let file = common::oracle("store_idmap.json");
    let masked = common::masked(&file);
    let cases = common::cases(&file);
    let mut bad = Vec::new();
    for case in cases {
        let name = &case["name"];
        let (call, want) = decode(case);
        let mut st = common::seeded(case);
        let got = run(&mut st, &call, name);
        bad.extend(check(name, &call, &want, got));
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("idmap mapper", &bad, cases.len());
}
