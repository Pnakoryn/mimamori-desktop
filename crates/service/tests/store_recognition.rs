//! Recognition's store glue (#38, packet 6) against the Go oracle
//! `testdata/go-oracle/store_recognition.json` (mimamori v0.1.0 `internal/recognition`
//! `LoadCatalog`, `LoadOverrides` and the `Editor`).
//!
//! A case seeds a store, builds the Editor (with an engine loaded by `reload` when
//! `call.engine` is set, as the service does at start-up), runs `call.before` (SQL another
//! writer ran after the engine was loaded), makes the call, then compares the result or
//! error, every table, and how the engine identifies `call.probes` afterwards.

mod common;

use std::sync::{Arc, OnceLock};

use common::{assert_none, cases, compare_tables, masked, norm, oracle, seeded};
use mimamori_core::recognition::{
    Engine, Match, Options, PinKind, Series, TitleKind, normalize_info_hash, normalize_prefix,
    validate_pattern,
};
use mimamori_core::relations::Table;
use mimamori_service::recognition::{Editor, list_aliases, load_catalog, load_overrides};
use mimamori_service::store::{Error, Store};
use serde_json::{Value, json};

/// The time the Rust side passes as `now` (Go read the wall clock; `pins.created_at` is masked).
const NOW: i64 = 1_800_000_000;

/// Cases in the oracle file; a regenerated file must update this.
const CASES: usize = 310;

fn file() -> &'static Value {
    static F: OnceLock<Value> = OnceLock::new();
    F.get_or_init(|| oracle("store_recognition.json"))
}

fn table() -> Arc<Table> {
    static T: OnceLock<Arc<Table>> = OnceLock::new();
    T.get_or_init(|| Arc::new(Table::embedded().expect("embedded relations")))
        .clone()
}

/// One call of the oracle.
#[derive(Debug)]
enum Op {
    LoadCatalog,
    LoadOverrides,
    ListAliases(i64),
    Reload,
    AddAlias(i64, String),
    RemoveAlias(i64, String),
    AddPin(PinKind, String, i64),
    RemovePin(PinKind, String),
    AddIgnore(i64, String),
    RemoveIgnore(i64, String),
    AddQuery(i64, String),
    RemoveQuery(i64, String),
}

struct Decoded {
    op: Op,
    engine: bool,
    before: Vec<String>,
    /// (release name, info hash).
    probes: Vec<(String, String)>,
}

fn name(case: &Value) -> &str {
    case["name"].as_str().expect("name")
}

fn decode(case: &Value) -> Decoded {
    let c = &case["call"];
    let n = name(case);
    let sid = || {
        c["series_id"]
            .as_i64()
            .unwrap_or_else(|| panic!("{n}: series_id"))
    };
    let s = |k: &str| {
        c[k].as_str()
            .unwrap_or_else(|| panic!("{n}: {k}"))
            .to_owned()
    };
    let kind = || match c["kind"].as_str() {
        Some("infohash") => PinKind::InfoHash,
        Some("prefix") => PinKind::Prefix,
        other => panic!("{n}: pin kind {other:?}"),
    };
    let op = match c["fn"].as_str().unwrap_or_else(|| panic!("{n}: fn")) {
        "load_catalog" => Op::LoadCatalog,
        "load_overrides" => Op::LoadOverrides,
        "list_aliases" => Op::ListAliases(sid()),
        "reload" => Op::Reload,
        "add_alias" => Op::AddAlias(sid(), s("text")),
        "remove_alias" => Op::RemoveAlias(sid(), s("text")),
        "add_pin" => Op::AddPin(kind(), s("key"), sid()),
        "remove_pin" => Op::RemovePin(kind(), s("key")),
        "add_ignore" => Op::AddIgnore(sid(), s("pattern")),
        "remove_ignore" => Op::RemoveIgnore(sid(), s("pattern")),
        "add_query" => Op::AddQuery(sid(), s("query")),
        "remove_query" => Op::RemoveQuery(sid(), s("query")),
        other => panic!("{n}: unknown fn {other}"),
    };
    let strings = |v: &Value| -> Vec<String> {
        v.as_array().map_or_else(Vec::new, |a| {
            a.iter()
                .map(|x| x.as_str().expect("string").to_owned())
                .collect()
        })
    };
    let probes = c["probes"].as_array().map_or_else(Vec::new, |a| {
        a.iter()
            .map(|p| {
                (
                    p["name"].as_str().expect("probe name").to_owned(),
                    p["hash"].as_str().expect("probe hash").to_owned(),
                )
            })
            .collect()
    });
    let engine = c["engine"]
        .as_bool()
        .unwrap_or_else(|| panic!("{n}: engine"));
    assert_eq!(engine, !probes.is_empty(), "{n}: probes go with an engine");
    Decoded {
        op,
        engine,
        before: strings(&c["before"]),
        probes,
    }
}

fn kind_name(k: TitleKind) -> &'static str {
    match k {
        TitleKind::Main => "main",
        TitleKind::Synonym => "synonym",
        TitleKind::User => "user",
        TitleKind::Folder => "folder",
    }
}

/// A catalog in the oracle's shape.
fn catalog_json(cat: &[Series]) -> Value {
    Value::Array(
        cat.iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "anilist_id": s.anilist_id,
                    "format": s.format,
                    "status": s.status,
                    "episodes": s.episodes,
                    "next_airing_ep": s.next_airing_ep,
                    "year": s.year,
                    "titles": s.titles.iter()
                        .map(|t| json!({"text": t.text, "kind": kind_name(t.kind)}))
                        .collect::<Vec<_>>(),
                    "sequels": s.sequels,
                    "prequels": s.prequels,
                    "parents": s.parents,
                })
            })
            .collect(),
    )
}

fn pin_kind_name(k: PinKind) -> &'static str {
    match k {
        PinKind::InfoHash => "infohash",
        PinKind::Prefix => "prefix",
    }
}

/// The probe summary of the oracle (`identify.json`'s fields).
fn probe_mismatch(m: &Match, want: &Value) -> Option<String> {
    let eps = m.episodes.as_ref().map(|e| json!([e.first, e.last]));
    let got = json!({
        "series_id": m.series_id,
        "identified": m.identified,
        "method": m.method.to_string(),
        "ignored": m.ignored,
        "redirected": m.redirected,
        "episodes": eps,
        "tied": m.tied,
    });
    let mut w = want.clone();
    let conf = w
        .as_object_mut()
        .and_then(|o| o.remove("confidence"))
        .and_then(|v| v.as_f64())
        .expect("confidence");
    if norm(&got) != norm(&w) || (m.confidence - conf).abs() > 1e-6 {
        return Some(format!(
            "got {got} confidence {:.9}, want {want}",
            m.confidence
        ));
    }
    None
}

/// Compares a call's error with Go's: the exact text for a validation error
/// (`Error::Invalid`), up to the pattern for an invalid ignore pattern (Go's and Rust's
/// regex messages differ), the variant for "not found" (Go's `RemoveAlias` wraps it in a
/// sentence).
fn error_mismatch<T>(case: &Value, got: &Result<T, Error>) -> Option<String> {
    let want = &case["want"];
    match (want["error"].as_str(), got) {
        (None, Ok(_)) => None,
        (None, Err(e)) => Some(format!("unexpected error {e:?}")),
        (Some(w), Ok(_)) => Some(format!("no error, want {w:?}")),
        (Some(w), Err(e)) => {
            let ok = match want["error_kind"].as_str() {
                Some("not_found") => matches!(e, Error::NotFound),
                Some("invalid") => matches!(e, Error::Invalid(_)) && e.to_string() == w,
                Some("invalid_pattern") => {
                    let prefix = want["error_prefix"].as_str().expect("error_prefix");
                    matches!(e, Error::Invalid(_)) && e.to_string().starts_with(prefix)
                }
                other => panic!("{}: error_kind {other:?}", name(case)),
            };
            (!ok).then(|| format!("error {e:?} ({e}), want {w:?}"))
        }
    }
}

fn result_mismatch(case: &Value, got: &Value) -> Option<String> {
    let want = &case["want"]["result"];
    (norm(got) != norm(want)).then(|| format!("result\n  got  {got}\n  want {want}"))
}

/// Runs one case; returns its mismatches.
fn run(case: &Value, mask: &[String]) -> Vec<String> {
    let d = decode(case);
    let n = name(case);
    let mut st: Store = seeded(case);
    let mut engine = d.engine.then(|| {
        Engine::new(
            Options {
                relations: Some(table()),
                ..Options::default()
            },
            &[],
        )
    });
    if let Some(e) = engine.as_mut() {
        Editor {
            store: &mut st,
            engine: Some(e),
        }
        .reload()
        .unwrap_or_else(|err| panic!("{n}: initial reload: {err}"));
    }
    for sql in &d.before {
        st.conn()
            .execute_batch(sql)
            .unwrap_or_else(|err| panic!("{n}: {sql}: {err}"));
    }
    let mut out = Vec::new();
    let mut note = |m: Option<String>| {
        if let Some(m) = m {
            out.push(format!("{n}: {m}"));
        }
    };
    match &d.op {
        Op::LoadCatalog => {
            let r = load_catalog(st.conn());
            note(error_mismatch(case, &r));
            if let Ok(cat) = &r {
                note(result_mismatch(case, &catalog_json(cat)));
            }
        }
        Op::LoadOverrides => {
            let r = load_overrides(st.conn());
            note(error_mismatch(case, &r));
            if let Ok(o) = &r {
                let got = json!({
                    "pins": o.pins.iter()
                        .map(|p| json!({"kind": pin_kind_name(p.kind), "key": p.key, "series_id": p.series_id}))
                        .collect::<Vec<_>>(),
                    "ignores": o.ignores.iter()
                        .map(|i| json!({"series_id": i.series_id, "pattern": i.pattern}))
                        .collect::<Vec<_>>(),
                });
                note(result_mismatch(case, &got));
            }
        }
        Op::ListAliases(sid) => {
            let r = list_aliases(st.conn(), *sid);
            note(error_mismatch(case, &r));
            if let Ok(a) = &r {
                note(result_mismatch(case, &json!(a)));
            }
        }
        op => {
            let mut ed = Editor {
                store: &mut st,
                engine: engine.as_mut(),
            };
            let r = match op {
                Op::Reload => ed.reload(),
                Op::AddAlias(sid, t) => ed.add_alias(*sid, t),
                Op::RemoveAlias(sid, t) => ed.remove_alias(*sid, t),
                Op::AddPin(k, key, sid) => ed.add_pin(*k, key, *sid, NOW),
                Op::RemovePin(k, key) => ed.remove_pin(*k, key),
                Op::AddIgnore(sid, p) => ed.add_ignore(*sid, p),
                Op::RemoveIgnore(sid, p) => ed.remove_ignore(*sid, p),
                Op::AddQuery(sid, q) => ed.add_query(*sid, q),
                Op::RemoveQuery(sid, q) => ed.remove_query(*sid, q),
                Op::LoadCatalog | Op::LoadOverrides | Op::ListAliases(_) => unreachable!(),
            };
            note(error_mismatch(case, &r));
        }
    }
    out.extend(compare_tables(st.conn(), case, mask));
    if let Some(e) = &engine {
        let want = case["want"]["probes"].as_array().expect("want.probes");
        assert_eq!(want.len(), d.probes.len(), "{n}: probes");
        for ((pname, hash), w) in d.probes.iter().zip(want) {
            if let Some(m) = probe_mismatch(&e.identify_release(pname, hash), w) {
                out.push(format!("{n}: probe {pname:?} {hash:?}: {m}"));
            }
        }
    }
    out
}

/// Runs every case whose call is one of `fns`.
fn run_fns(fns: &[&str]) {
    let f = file();
    let mask = masked(f);
    let mut checked = 0;
    let mut mismatches = Vec::new();
    for case in cases(f) {
        if fns.contains(&case["call"]["fn"].as_str().expect("fn")) {
            checked += 1;
            mismatches.extend(run(case, &mask));
        }
    }
    assert!(checked > 0, "no cases for {fns:?}");
    assert_none(&fns.join(", "), &mismatches, checked);
}

/// Every case decodes, seeds and runs its `before` SQL, and the oracle's facts about
/// mimamori-core's validation hold (pin keys, ignore patterns), so a case the Rust types or
/// core cannot represent shows up here rather than in the implementation.
#[test]
fn every_case_decodes() {
    let f = file();
    assert_eq!(cases(f).len(), CASES, "case count");
    assert_eq!(masked(f), vec!["pins.created_at".to_owned()]);
    for case in cases(f) {
        let n = name(case);
        let d = decode(case);
        let st = seeded(case);
        for sql in &d.before {
            st.conn()
                .execute_batch(sql)
                .unwrap_or_else(|e| panic!("{n}: {sql}: {e}"));
        }
        let c = &case["call"];
        if let Op::AddPin(k, key, _) | Op::RemovePin(k, key) = &d.op {
            let got = match k {
                PinKind::InfoHash => normalize_info_hash(key),
                PinKind::Prefix => normalize_prefix(key),
            };
            let want = &c["key_check"];
            match (&got, want["ok"].as_str(), want["err"].as_str()) {
                (Ok(key), Some(go), None) => assert_eq!(key, go, "{n}: pin key"),
                (Err(msg), None, Some(go)) => assert_eq!(msg, go, "{n}: pin key error"),
                _ => panic!("{n}: pin key {got:?}, Go {want}"),
            }
        }
        if let Op::AddIgnore(_, p) = &d.op {
            let valid = c["pattern_valid"].as_bool().expect("pattern_valid");
            assert_eq!(validate_pattern(p).is_ok(), valid, "{n}: pattern {p:?}");
        }
        assert!(
            case["want"]["error"].is_null() || case["want"]["error_kind"].is_string(),
            "{n}: error without kind"
        );
    }
    let _ = table();
}

#[test]
fn load_catalog_matches_go() {
    run_fns(&["load_catalog"]);
}

#[test]
fn load_overrides_and_list_aliases_match_go() {
    run_fns(&["load_overrides", "list_aliases"]);
}

#[test]
fn reload_matches_go() {
    run_fns(&["reload"]);
}

#[test]
fn aliases_match_go() {
    run_fns(&["add_alias", "remove_alias"]);
}

#[test]
fn pins_match_go() {
    run_fns(&["add_pin", "remove_pin"]);
}

#[test]
fn ignores_and_queries_match_go() {
    run_fns(&["add_ignore", "remove_ignore", "add_query", "remove_query"]);
}
