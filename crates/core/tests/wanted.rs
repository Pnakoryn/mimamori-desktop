//! Wanted episodes, ported from mimamori v0.1.0 (`internal/wanted/wanted.go`, and
//! `SeriesGates` of `calculator.go`). Every row of `testdata/go-oracle/wanted.json` must give
//! what mimamori's Go code gives (its README says how the file was made). The store-backed
//! calculator is not part of this port.
//!
//! Intended differences from Go: the ones `gates.rs` lists for patches (decode errors by
//! prefix; patches Go's decoder accepts and serde rejects are errors), and `format_ranges`
//! takes no negative episodes.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mimamori_core::gates::{self, Config, Name};
use mimamori_core::ledger::{EpisodeRecord, EpisodeState};
use mimamori_core::wanted::{
    self, Archived, Exclusion, Input, Policy, Reason, Report, Series, UpperBound,
};
use serde_json::Value;

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/wanted.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("wanted.json")
}

fn rows<'a>(o: &'a Value, section: &str) -> &'a Vec<Value> {
    let r = o[section]
        .as_array()
        .unwrap_or_else(|| panic!("no section {section}"));
    assert!(!r.is_empty(), "section {section} is empty");
    r
}

const GO_ZERO_TIME: &str = "0001-01-01T00:00:00Z";

/// Unix seconds of an RFC 3339 UTC time as the oracle writes it (`2026-10-11T12:00:00Z`).
fn unix(s: &str) -> i64 {
    let b = s.as_bytes();
    assert!(s.len() == 20 && b[19] == b'Z', "unexpected time {s}");
    let num = |r: std::ops::Range<usize>| s[r].parse::<i64>().expect("time digits");
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + num(11..13) * 3600 + num(14..16) * 60 + num(17..19)
}

/// `None` for JSON null and for Go's zero time.
fn opt_unix(v: &Value) -> Option<i64> {
    v.as_str().filter(|s| *s != GO_ZERO_TIME).map(unix)
}

fn u(v: &Value) -> u32 {
    u32::try_from(v.as_u64().unwrap_or_else(|| panic!("not a count: {v}"))).expect("u32")
}

fn eps(v: &Value) -> Vec<u32> {
    v.as_array().expect("episode list").iter().map(u).collect()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("string list")
        .iter()
        .map(|s| s.as_str().expect("string").to_owned())
        .collect()
}

fn config(v: &Value) -> Config {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("config {v}: {e}"))
}

fn state(s: &str) -> Option<EpisodeState> {
    Some(match s {
        "wanted" => EpisodeState::Wanted,
        "downloading" => EpisodeState::Downloading,
        "on_disk" => EpisodeState::OnDisk,
        "upgrading" => EpisodeState::Upgrading,
        "acquired_removed" => EpisodeState::AcquiredRemoved,
        "watched" => EpisodeState::Watched,
        "skipped" => EpisodeState::Skipped,
        "blocked" => EpisodeState::Blocked,
        "unavailable" => EpisodeState::Unavailable,
        _ => return None,
    })
}

fn ledger(v: &Value) -> BTreeMap<u32, EpisodeRecord> {
    v.as_array()
        .expect("ledger")
        .iter()
        .map(|e| {
            let r = &e["record"];
            let s = |k: &str| r[k].as_str().expect("string").to_owned();
            let rec = EpisodeRecord {
                series_id: r["series_id"].as_i64().expect("series_id"),
                episode: u(&r["episode"]),
                state: state(r["state"].as_str().expect("state")),
                download_id: r["download_id"].as_i64(),
                local_file_id: r["local_file_id"].as_i64(),
                local_path: s("local_path"),
                actor: s("actor"),
                reason: s("reason"),
                updated_at: unix(r["updated_at"].as_str().expect("updated_at")),
            };
            (u(&e["key"]), rec)
        })
        .collect()
}

fn first_seen(v: &Value) -> BTreeMap<u32, i64> {
    v.as_array()
        .expect("first_seen")
        .iter()
        .map(|e| (u(&e["episode"]), unix(e["at"].as_str().expect("at"))))
        .collect()
}

fn input(v: &Value) -> Input {
    let s = &v["series"];
    let st = |k: &str| s[k].as_str().expect("string").to_owned();
    Input {
        series: Series {
            id: s["id"].as_i64().expect("id"),
            format: st("format"),
            airing_status: st("airing_status"),
            episodes: s["episodes"].as_u64().map(|_| u(&s["episodes"])),
            next_airing_ep: s["next_airing_ep"]
                .as_u64()
                .map(|_| u(&s["next_airing_ep"])),
            next_airing_at: opt_unix(&s["next_airing_at"]),
            list_status: st("list_status"),
            progress: u(&s["progress"]),
            monitored: s["monitored"].as_bool().expect("monitored"),
        },
        gates: config(&v["gates"]),
        local: eps(&v["local"]),
        in_flight: eps(&v["in_flight"]),
        archived: v["archived"]
            .as_array()
            .expect("archived")
            .iter()
            .map(|a| Archived {
                episode: u(&a["episode"]),
                at: opt_unix(&a["at"]),
            })
            .collect(),
        max_seen: u(&v["max_seen"]),
        now: unix(v["now"].as_str().expect("now")),
        grace: v["grace"].as_i64().expect("grace seconds"),
        attention: strs(&v["attention"]),
        ledger: ledger(&v["ledger"]),
        requested: eps(&v["requested"]),
        replace: eps(&v["replace"]),
        first_seen: first_seen(&v["first_seen"]),
    }
}

fn exclusion(e: &Exclusion) -> Value {
    serde_json::json!({
        "episode": e.episode,
        "reason": e.reason.as_str(),
        "gate": e.gate.map_or("", Name::as_str),
        "detail": e.detail,
        "at": e.at,
    })
}

fn go_exclusion(v: &Value) -> Value {
    let mut v = v.clone();
    v["at"] = opt_unix(&v["at"]).map_or(Value::Null, Value::from);
    v
}

fn report_json(r: &Report) -> Value {
    let excluded_by: serde_json::Map<String, Value> = Reason::ALL
        .iter()
        .filter_map(|&reason| {
            let e = r.excluded_by(reason);
            (!e.is_empty()).then(|| (reason.as_str().to_owned(), Value::from(e)))
        })
        .collect();
    serde_json::json!({
        "series_id": r.series_id,
        "policy": r.policy.as_str(),
        "gates": serde_json::to_value(&r.gates).expect("gates"),
        "expected": r.expected,
        "wanted": r.wanted,
        "excluded": r.excluded.iter().map(exclusion).collect::<Vec<_>>(),
        "uncertain_upper_bound": r.uncertain_upper_bound,
        "upper_bound": r.upper_bound.map_or("", UpperBound::as_str),
        "notes": r.notes,
        "attention": r.attention,
        "requested": r.requested,
        "replace": r.replace,
        "wanted_ranges": r.wanted_ranges(),
        "excluded_by": excluded_by,
        "gated": r.gated().into_iter().map(exclusion).collect::<Vec<_>>(),
    })
}

fn go_report(v: &Value) -> Value {
    let mut v = v.clone();
    for k in ["excluded", "gated"] {
        let list: Vec<Value> = v[k].as_array().expect(k).iter().map(go_exclusion).collect();
        v[k] = Value::Array(list);
    }
    // Configs compare as Rust writes them (numbers and lists are the same JSON).
    v["gates"] = serde_json::to_value(config(&v["gates"])).expect("gates");
    v
}

#[test]
fn compute() {
    let o = oracle();
    for r in rows(&o, "compute") {
        let got = report_json(&wanted::compute(&input(&r["input"])));
        let want = go_report(&r["result"]);
        assert!(
            got == want,
            "{}\ninput: {}\n want: {want}\n  got: {got}",
            r["case"],
            r["input"]
        );
    }
}

#[test]
fn reasons_round_trip() {
    for &r in Reason::ALL {
        assert_eq!(Reason::parse(r.as_str()), Some(r));
    }
    let gate_reasons = [
        "list_status",
        "format",
        "list_progress",
        "air_date",
        "look_ahead",
    ];
    for g in gate_reasons {
        let n = Name::parse(g).expect("gate");
        assert_eq!(Reason::parse(g).map(Reason::as_str), Some(n.as_str()));
    }
}

#[test]
fn wanted_ranges() {
    let o = oracle();
    let mut checked = 0;
    for r in rows(&o, "wanted_ranges") {
        let w = r["wanted"].as_array().expect("wanted");
        if w.iter().any(|e| e.as_i64().is_some_and(|n| n < 0)) {
            continue; // episodes are u32 in Rust
        }
        assert_eq!(
            wanted::format_ranges(&eps(&r["wanted"])),
            r["result"],
            "{r}"
        );
        checked += 1;
    }
    assert!(checked >= 10, "only {checked} rows checked");
}

/// Patches Go's decoder accepts and serde rejects (see `gates.rs`).
fn go_only(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.is_f64(),
        Value::Array(a) => a.iter().any(|x| x.is_null() || go_only(x)),
        Value::Object(m) => m
            .iter()
            .any(|(k, x)| k.chars().any(|c| c.is_ascii_uppercase()) || go_only(x)),
        _ => false,
    }
}

#[test]
fn series_gates() {
    let o = oracle();
    for r in rows(&o, "series_gates") {
        let what = format!("{} {}", r["case"], r);
        let global = config(&r["global"]);
        let raw = r["raw"].as_str();
        let go_err = r["error"].as_str().expect("error");
        let got = wanted::series_gates(&global, raw);
        let go_only_raw = raw
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .is_some_and(|v| v.is_object() && go_only(&v));
        if go_only_raw {
            let e = got.expect_err("Go-only patch must be rejected");
            assert!(e.error.to_string().starts_with("gates: "), "{what}");
            assert_eq!(e.config, global, "{what}");
            continue;
        }
        match got {
            Ok(c) => {
                assert_eq!(go_err, "", "{what}: want an error");
                assert_eq!(c, config(&r["result"]), "{what}");
            }
            Err(e) => {
                let msg = e.error.to_string();
                if go_err.contains("JSON") || go_err.contains("json") {
                    let prefix = if go_err.starts_with("gates: not a JSON object: ") {
                        "gates: not a JSON object: "
                    } else {
                        "gates: "
                    };
                    assert!(msg.starts_with(prefix), "{what}: got {msg:?}");
                } else {
                    assert_eq!(msg, go_err, "{what}");
                }
                assert_eq!(e.config, config(&r["result"]), "{what}");
            }
        }
    }
}

#[test]
fn policies() {
    let o = oracle();
    for r in rows(&o, "policy_preset") {
        let base = config(&r["base"]);
        let s = r["policy"].as_str().expect("policy");
        let want = config(&r["result"]);
        if let Some(p) = Policy::parse(s) {
            assert_eq!(p.as_str(), s);
            assert_eq!(p.valid(), r["valid"], "{r}");
            assert_eq!(p.preset(&base), want, "{r}");
        } else {
            assert!(!r["valid"].as_bool().expect("valid"), "{s} must parse");
            assert_eq!(base, want, "unknown policy {s} leaves the base: {r}");
        }
    }
    for r in rows(&o, "preset_of") {
        assert_eq!(
            wanted::preset_of(&config(&r["config"])).as_str(),
            r["result"],
            "{r}"
        );
        assert_eq!(
            wanted::preset_of(&config(&r["config"])).as_str(),
            gates::preset_of(&config(&r["config"])),
            "{r}"
        );
    }
}
