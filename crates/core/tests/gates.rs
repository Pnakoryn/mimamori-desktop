//! Download gates, ported from mimamori v0.1.0 (`internal/gates`: `gates.go`, `config.go`,
//! `presets.go`). Every row of `testdata/go-oracle/gates.json` must give what mimamori's Go
//! code gives (its README says how the file was made).
//!
//! Intended differences from Go, and only these:
//! - Decode errors (malformed JSON, a wrong type, an unknown field) must start with the same
//!   prefix as Go's (`gates: not a JSON object: `, else `gates: `); the rest of the text is
//!   serde's, not Go's. Every other error text is Go's exactly.
//! - A patch Go's `encoding/json` accepts but serde rejects is an error in Rust: a key with an
//!   upper-case letter (Go matches field names case-insensitively), a whole number written as
//!   a float (`3.0`), a null inside a list. `apply` rejects such a patch with a decode error
//!   and returns the base config, whatever Go did with it. See `go_only`.
//! - Patches are compared as JSON values with numbers as f64, not as text; a `statuses` of
//!   `null` from `diff` equals `[]` (a Rust `Vec` has no nil).
//! - Episodes are `u32`: oracle rows with a negative episode are skipped.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mimamori_core::gates::{self, Config, Facts, Name, Outcome, Patch, RunCapsGate, Series, Veto};
use mimamori_core::ledger::{EpisodeRecord, EpisodeState};
use serde::Deserialize;
use serde_json::Value;

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/gates.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("gates.json")
}

fn rows<'a>(o: &'a Value, section: &str) -> &'a Vec<Value> {
    let r = o[section]
        .as_array()
        .unwrap_or_else(|| panic!("no section {section}"));
    assert!(!r.is_empty(), "section {section} is empty");
    r
}

/// Unix seconds of an RFC 3339 UTC time as the oracle writes it (`2026-10-11T12:00:00Z`).
fn unix(s: &str) -> i64 {
    let b = s.as_bytes();
    assert!(s.len() == 20 && b[19] == b'Z', "unexpected time {s}");
    let num = |r: std::ops::Range<usize>| s[r].parse::<i64>().expect("time digits");
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    // Days from civil (Howard Hinnant).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + num(11..13) * 3600 + num(14..16) * 60 + num(17..19)
}

fn opt_unix(v: &Value) -> Option<i64> {
    v.as_str().map(unix)
}

fn eps(v: &Value) -> Vec<u32> {
    v.as_array()
        .expect("episode list")
        .iter()
        .map(|e| u32::try_from(e.as_u64().expect("episode")).expect("u32"))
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

/// The oracle's `ledger` list (`[{key, record}]`) as the ledger map, keyed by `key`.
fn ledger(v: &Value) -> BTreeMap<u32, EpisodeRecord> {
    v.as_array()
        .expect("ledger")
        .iter()
        .map(|e| {
            let r = &e["record"];
            let s = |k: &str| r[k].as_str().expect("string").to_owned();
            let rec = EpisodeRecord {
                series_id: r["series_id"].as_i64().expect("series_id"),
                episode: u32::try_from(r["episode"].as_u64().expect("episode")).expect("u32"),
                state: state(r["state"].as_str().expect("state")),
                download_id: r["download_id"].as_i64(),
                local_file_id: r["local_file_id"].as_i64(),
                local_path: s("local_path"),
                actor: s("actor"),
                reason: s("reason"),
                updated_at: unix(r["updated_at"].as_str().expect("updated_at")),
            };
            (
                u32::try_from(e["key"].as_u64().expect("key")).expect("u32"),
                rec,
            )
        })
        .collect()
}

/// The oracle's `first_seen` list (`[{episode, at}]`) as a map. Negative episodes (only in
/// the grid) are dropped: no `u32` episode can look them up.
fn first_seen(v: &Value) -> BTreeMap<u32, i64> {
    v.as_array()
        .expect("first_seen")
        .iter()
        .filter_map(|e| {
            let ep = e["episode"].as_u64()?;
            Some((
                u32::try_from(ep).expect("u32"),
                unix(e["at"].as_str().expect("at")),
            ))
        })
        .collect()
}

fn series(v: &Value) -> Series {
    let s = |k: &str| v[k].as_str().expect("string").to_owned();
    Series {
        id: v["id"].as_i64().expect("id"),
        format: s("format"),
        airing_status: s("airing_status"),
        list_status: s("list_status"),
        progress: u32::try_from(v["progress"].as_u64().expect("progress")).expect("u32"),
        next_airing_ep: v["next_airing_ep"]
            .as_u64()
            .map(|n| u32::try_from(n).expect("u32")),
        next_airing_at: opt_unix(&v["next_airing_at"]),
    }
}

#[derive(Deserialize, Debug, PartialEq)]
struct GoVeto {
    episode: u32,
    gate: String,
    code: String,
    detail: String,
}

fn veto(v: &Veto) -> GoVeto {
    GoVeto {
        episode: v.episode,
        gate: v.gate.as_str().to_owned(),
        code: v.code.clone(),
        detail: v.detail.clone(),
    }
}

/// A patch as JSON with every number as f64, and (for `diff`) a null `statuses` as `[]`.
fn norm(v: &Value, null_statuses: bool) -> Value {
    match v {
        Value::Number(n) => Value::from(n.as_f64().expect("number")),
        Value::Array(a) => Value::Array(a.iter().map(|x| norm(x, null_statuses)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| {
                    let x = if null_statuses && k == "statuses" && x.is_null() {
                        Value::Array(vec![])
                    } else {
                        norm(x, null_statuses)
                    };
                    (k.clone(), x)
                })
                .collect(),
        ),
        _ => v.clone(),
    }
}

/// The Go patch of a row: `null` for no patch, else Go's JSON text.
fn go_patch(v: &Value) -> Option<Value> {
    v.as_str()
        .map(|s| serde_json::from_str(s).unwrap_or_else(|e| panic!("go patch {s}: {e}")))
}

fn rust_patch(p: Option<&Patch>, null_statuses: bool) -> Option<Value> {
    p.map(|m| norm(&Value::Object(m.clone()), null_statuses))
}

fn assert_patch(what: &str, go: &Value, rust: Option<&Patch>, null_statuses: bool) {
    let want = go_patch(go).map(|v| norm(&v, null_statuses));
    assert_eq!(rust_patch(rust, null_statuses), want, "{what}");
}

/// Patches Go's decoder accepts and serde rejects (see the module comment).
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

fn raw_go_only(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw).is_ok_and(|v| v.is_object() && go_only(&v))
}

/// A decode error matches Go's by prefix, anything else exactly.
fn assert_error(what: &str, go: &str, rust: &str) {
    for prefix in ["gates: not a JSON object: ", "gates: "] {
        if go.starts_with(prefix) && (go.contains("json") || go.contains("JSON")) {
            assert!(
                rust.starts_with(prefix),
                "{what}: want prefix {prefix:?}, got {rust:?}"
            );
            return;
        }
    }
    assert_eq!(rust, go, "{what}");
}

fn name(s: &str) -> Option<Name> {
    Name::parse(s)
}

#[test]
fn names() {
    let o = oracle();
    for r in rows(&o, "names") {
        let s = r["name"].as_str().expect("name");
        let Some(n) = name(s) else {
            assert!(!r["valid"].as_bool().expect("valid"), "{s} must parse");
            assert_eq!(r["describe"], "", "{s}");
            continue;
        };
        assert_eq!(n.as_str(), s);
        assert_eq!(n.valid(), r["valid"].as_bool().expect("valid"), "{s} valid");
        assert_eq!(n.title(), r["title"], "{s} title");
        assert_eq!(n.describe(), r["describe"], "{s} describe");
    }
    let chain: Vec<&str> = Name::CHAIN.iter().map(|n| n.as_str()).collect();
    assert_eq!(
        chain,
        [
            "ledger",
            "list_status",
            "format",
            "list_progress",
            "air_date",
            "look_ahead"
        ]
    );
}

#[test]
fn config_queries() {
    let o = oracle();
    for r in rows(&o, "config") {
        let what = format!("{} {}", r["case"], r["config"]);
        let c = config(&r["config"]);
        let err = c
            .validate()
            .err()
            .map_or_else(String::new, |e| e.to_string());
        assert_eq!(
            err,
            r["validate_error"].as_str().expect("validate_error"),
            "{what}"
        );
        for (k, want) in r["enabled"].as_object().expect("enabled") {
            let got = name(k).is_some_and(|n| c.enabled(n));
            assert_eq!(got, want.as_bool().expect("bool"), "{what} enabled {k}");
        }
        let chain: Vec<&str> = Config::chain().iter().map(|n| n.as_str()).collect();
        let want: Vec<&str> = r["chain"]
            .as_array()
            .expect("chain")
            .iter()
            .map(|v| v.as_str().expect("str"))
            .collect();
        assert_eq!(chain, want, "{what}");
        assert_eq!(c.downloads_nothing(), r["downloads_nothing"], "{what}");
        assert_eq!(c.summary(), r["summary"], "{what}");
        assert_eq!(gates::preset_of(&c), r["preset_of"], "{what}");
        assert_eq!(
            gates::download_preset_of(&c),
            r["download_preset_of"],
            "{what}"
        );
        assert_eq!(
            gates::other_gates_customised(&c),
            r["other_gates_customised"],
            "{what}"
        );
    }
    let default: Config = config(&rows(&o, "config")[0]["config"]);
    assert_eq!(rows(&o, "config")[0]["case"], "default");
    assert_eq!(
        Config::default(),
        default,
        "Config::default() is Go's Default()"
    );
}

#[test]
fn evaluate() {
    let o = oracle();
    for r in rows(&o, "evaluate") {
        let f = &r["facts"];
        let facts = Facts {
            series: series(&f["series"]),
            now: unix(f["now"].as_str().expect("now")),
            ledger: ledger(&f["ledger"]),
            on_disk: eps(&f["on_disk"]),
            in_flight: eps(&f["in_flight"]),
            requested: eps(&f["requested"]),
            first_seen: first_seen(&f["first_seen"]),
        };
        let Outcome { allowed, vetoes } = config(&r["config"]).evaluate(&facts, &eps(&r["eps"]));
        let what = format!("{} {}", r["case"], r);
        assert_eq!(allowed, eps(&r["result"]["allowed"]), "allowed: {what}");
        let want: Vec<GoVeto> =
            serde_json::from_value(r["result"]["vetoes"].clone()).expect("vetoes");
        assert_eq!(
            vetoes.iter().map(veto).collect::<Vec<_>>(),
            want,
            "vetoes: {what}"
        );
    }
}

#[test]
fn aired_at() {
    let o = oracle();
    let mut checked = 0;
    for r in rows(&o, "aired_at") {
        // Episodes are u32 in Rust; the grid's negative episodes have no Rust input.
        let Some(ep) = r["ep"].as_u64() else {
            assert!(r["ep"].as_i64().is_some_and(|n| n < 0), "{r}");
            continue;
        };
        let ep = u32::try_from(ep).expect("u32");
        checked += 1;
        let got = gates::aired_at(&series(&r["series"]), ep, &first_seen(&r["first_seen"]));
        let want = if r["ok"].as_bool().expect("ok") {
            opt_unix(&r["at"])
        } else {
            None
        };
        assert_eq!(got, want, "{r}");
    }
    assert!(checked >= 100, "only {checked} aired_at rows checked");
}

#[test]
fn allowance() {
    let o = oracle();
    for r in rows(&o, "allowance") {
        let caps: RunCapsGate = serde_json::from_value(r["run_caps"].clone()).expect("run_caps");
        let added = i32::try_from(r["added_last_day"].as_i64().expect("added")).expect("i32");
        let (n, reason) = caps.allowance(added);
        let want = r["n"].as_i64().expect("n");
        let want = (want >= 0).then(|| u32::try_from(want).expect("u32"));
        assert_eq!(n, want, "{r}");
        assert_eq!(reason, r["reason"], "{r}");
    }
}

#[test]
fn parse_patch() {
    let o = oracle();
    for r in rows(&o, "parse_patch") {
        let input = r["input"].as_str().expect("input");
        let go_err = r["error"].as_str().expect("error");
        match gates::parse_patch(input) {
            Err(e) => assert_error(&format!("{input:?}"), go_err, &e.to_string()),
            Ok(p) => {
                assert_eq!(go_err, "", "{input:?} must fail");
                // Go's `null` patch is `{}` as JSON; `json` is that text.
                let want = norm(
                    &serde_json::from_str(r["json"].as_str().expect("json")).expect("json"),
                    false,
                );
                let got = norm(&Value::Object(p.clone().unwrap_or_default()), false);
                assert_eq!(got, want, "{input:?}");
                assert_patch(&format!("{input:?}"), &r["patch"], p.as_ref(), false);
            }
        }
    }
}

fn parse(v: &Value) -> Option<Patch> {
    v.as_str()
        .and_then(|s| gates::parse_patch(s).unwrap_or_else(|e| panic!("{s}: {e}")))
}

#[test]
fn apply() {
    let o = oracle();
    for r in rows(&o, "apply") {
        let what = format!("{} {}", r["case"], r);
        let base = config(&r["base"]);
        let patch = parse(&r["patch"]);
        let go_err = r["error"].as_str().expect("error");
        let got = base.apply(patch.as_ref());
        if patch
            .as_ref()
            .is_some_and(|p| go_only(&Value::Object(p.clone())))
        {
            let e = got.expect_err("Go-only patch must be rejected");
            assert!(e.error.to_string().starts_with("gates: "), "{what}");
            assert_eq!(e.config, base, "{what}");
            continue;
        }
        match got {
            Ok(c) => {
                assert_eq!(go_err, "", "{what}: want an error");
                assert_eq!(c, config(&r["result"]), "{what}");
            }
            Err(e) => {
                assert_error(&what, go_err, &e.error.to_string());
                assert_eq!(e.config, config(&r["result"]), "{what}");
            }
        }
        let check = gates::check_series(patch.as_ref())
            .err()
            .map_or_else(String::new, |e| e.to_string());
        assert_eq!(check, r["check_series_error"], "{what}");
    }
}

#[test]
fn merge() {
    let o = oracle();
    for r in rows(&o, "merge") {
        let got = gates::merge(parse(&r["a"]).as_ref(), parse(&r["b"]).as_ref());
        assert_patch(&r.to_string(), &r["result"], got.as_ref(), false);
    }
}

#[test]
fn diff() {
    let o = oracle();
    for r in rows(&o, "diff") {
        let got = gates::diff(&config(&r["base"]), &config(&r["config"]));
        assert_patch(&r.to_string(), &r["result"], got.as_ref(), true);
    }
}

#[test]
fn presets() {
    let o = oracle();
    for r in rows(&o, "preset_patch") {
        let n = r["name"].as_str().expect("name");
        match gates::preset_patch(n) {
            Ok(p) => assert_patch(n, &r["patch"], Some(&p), false),
            Err(e) => assert_eq!(e.to_string(), r["error"], "{n}"),
        }
    }
    for r in rows(&o, "series_choice_patch") {
        let n = r["name"].as_str().expect("name");
        match gates::series_choice_patch(n) {
            Ok(p) => assert_patch(n, &r["patch"], Some(&p), false),
            Err(e) => assert_eq!(e.to_string(), r["error"], "{n}"),
        }
    }
    for r in rows(&o, "series_choice_of") {
        assert_eq!(
            gates::series_choice_of(parse(&r["patch"]).as_ref()),
            r["result"],
            "{r}"
        );
    }
    for r in rows(&o, "download_preset") {
        let what = format!("{} {}", r["case"], r);
        let c = config(&r["config"]);
        match gates::apply_download_preset(&c, r["name"].as_str().expect("name")) {
            Ok(got) => {
                assert_eq!(r["error"], "", "{what}: want an error");
                assert_eq!(got, config(&r["result"]), "{what}");
            }
            Err(e) => {
                assert_eq!(e.error.to_string(), r["error"], "{what}");
                assert_eq!(e.config, config(&r["result"]), "{what}");
            }
        }
    }
}

/// A patch serde cannot read the way Go does is rejected, never half applied.
#[test]
fn go_only_patches_are_rejected() {
    let base = Config::default();
    for raw in [
        r#"{"LOOK_AHEAD":{"Max":2}}"#,
        r#"{"air_date":{"days":3.0}}"#,
        r#"{"list_status":{"statuses":["CURRENT",null]}}"#,
    ] {
        assert!(raw_go_only(raw), "{raw}");
        let p = gates::parse_patch(raw).expect("parses").expect("some");
        let e = base.apply(Some(&p)).expect_err(raw);
        assert!(
            e.error.to_string().starts_with("gates: "),
            "{raw}: {}",
            e.error
        );
        assert_eq!(e.config, base, "{raw}");
    }
}
