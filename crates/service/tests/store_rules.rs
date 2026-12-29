//! The store-backed part of the rules port (#38, packet p4): `rules::seed`, `rules::read` and
//! `rules::load` against mimamori v0.1.0's `Seed` and `Load` over the same store rows
//! (`testdata/go-oracle/store_rules.json`, written by `store_rules_oracle_test.go`).
//!
//! - A seed case runs `seed` on the seeded store with the case's preferences and `now`, then
//!   compares the return value and every table. Go's errors there are JSON decode errors of
//!   `rules.seeded`: only that Rust errors is checked (and that nothing was written).
//! - A load case runs `read`, compares it with what Go's `Load` read (`want.result.read`),
//!   then runs `load` and evaluates the fixed candidate set (`candidates`: the title parsed
//!   with `release::parse`, an exact match on the parsed episodes) and compares the
//!   decisions. `read` is null where Go failed to read the store or read a name Rust cannot
//!   hold (an unknown criterion or policy, a negative bit depth): `read` and `load` must then
//!   fail. A load error is compared by its text when `want.error_exact`, else only that
//!   Rust errors (a JSON decode error, or a regexp error whose text is the regex crate's).
//!   `load` writes nothing.
//!
//! `settings.updated_at` is masked: Go takes it from the clock.

mod common;

use std::collections::BTreeMap;

use mimamori_core::recognition::{Match, Method};
use mimamori_core::release::parse;
use mimamori_core::rules::{
    BlockedRelease, Candidate, Criterion, Decision, GroupLock, GroupPriority, LockOrigin,
    MediaConfig, MediaPrefs, Policy, Preferences, Ranking, Release, RuleCondition, StoredRule,
};
use mimamori_service::rules::{self, Stored};
use serde_json::{Value, json};

const FILE: &str = "store_rules.json";

fn s(v: &Value) -> String {
    v.as_str().expect("string").to_owned()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .map_or_else(Vec::new, |a| a.iter().map(s).collect())
}

fn int(v: &Value) -> i64 {
    v.as_i64().expect("integer")
}

fn prefs(v: &Value) -> Preferences {
    Preferences {
        groups: strs(&v["groups"]),
        resolution: strs(&v["resolution"]),
    }
}

fn candidates(file: &Value) -> Vec<Candidate> {
    file["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(|c| {
            let info = parse(c["title"].as_str().expect("title"));
            let matched = Match {
                series_id: int(&c["series_id"]),
                episodes: info.episodes,
                confidence: c["confidence"].as_f64().expect("confidence"),
                method: Method::Exact,
                identified: c["identified"].as_bool().expect("identified"),
                ..Match::default()
            };
            Candidate {
                release: Release {
                    source: "nyaa".to_owned(),
                    info_hash: s(&c["info_hash"]),
                    title: s(&c["title"]),
                    size: c["size"].as_u64().expect("size"),
                    seeders: u32::try_from(int(&c["seeders"])).expect("seeders"),
                    trusted: c["trusted"].as_bool().expect("trusted"),
                    remake: c["remake"].as_bool().expect("remake"),
                    ..Release::default()
                },
                info,
                matched,
                ..Candidate::default()
            }
        })
        .collect()
}

fn stored_rule(v: &Value) -> StoredRule {
    StoredRule {
        id: int(&v["id"]),
        name: s(&v["name"]),
        enabled: v["enabled"].as_bool().expect("enabled"),
        priority: i32::try_from(int(&v["priority"])).expect("priority"),
        action: s(&v["action"]),
        match_mode: s(&v["match"]),
        scope: v["scope"]
            .as_array()
            .expect("scope")
            .iter()
            .map(int)
            .collect(),
        conditions: v["conditions"]
            .as_array()
            .expect("conditions")
            .iter()
            .map(|c| RuleCondition {
                field: s(&c["field"]),
                op: s(&c["op"]),
                value: s(&c["value"]),
            })
            .collect(),
    }
}

/// Go's policy: absent or empty is `None`; the oracle holds no name Rust lacks in `read`.
fn policy(v: &Value) -> Option<Policy> {
    match v.as_str() {
        None | Some("") => None,
        Some(name) => Some(Policy::parse(name).expect("policy")),
    }
}

/// Go's `MediaPrefs` as `json.Marshal` writes it: empty policies left out, lists null when
/// nil.
fn media_prefs(v: &Value) -> MediaPrefs {
    MediaPrefs {
        sub: policy(&v["sub"]),
        dual: policy(&v["dual"]),
        dub: policy(&v["dub"]),
        hardsub: policy(&v["hardsub"]),
        cinema: policy(&v["cinema"]),
        codecs: v["codecs"].as_array().map(|a| a.iter().map(s).collect()),
        bit_depths: v["bit_depths"].as_array().map(|a| {
            a.iter()
                .map(|d| u32::try_from(int(d)).expect("bit depth"))
                .collect()
        }),
        sources: v["sources"].as_array().map(|a| a.iter().map(s).collect()),
    }
}

/// Go's `Ranking` as `json.Marshal` writes it: `media` left out when nil, series keys as
/// decimal strings.
fn ranking(v: &Value) -> Ranking {
    let media = match &v["media"] {
        Value::Null => None,
        m => Some(MediaConfig {
            global: media_prefs(&m["global"]),
            series: m["series"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, p)| (k.parse().expect("series id"), media_prefs(p)))
                .collect(),
        }),
    };
    Ranking {
        criteria: v["criteria"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| Criterion::parse(c.as_str().expect("criterion")).expect("criterion"))
            .collect(),
        resolutions: strs(&v["resolutions"]),
        media,
    }
}

fn stored(v: &Value) -> Stored {
    let by_series = |v: &Value| -> Vec<(i64, Value)> {
        v.as_object()
            .expect("map")
            .iter()
            .map(|(k, x)| (k.parse().expect("series id"), x.clone()))
            .collect()
    };
    Stored {
        rules: v["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .map(stored_rule)
            .collect(),
        groups: v["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .map(|g| GroupPriority {
                group: s(&g["group"]),
                rank: i32::try_from(int(&g["rank"])).expect("rank"),
                series_id: int(&g["series_id"]),
            })
            .collect(),
        ranking: ranking(&v["ranking"]),
        locks: by_series(&v["locks"])
            .into_iter()
            .map(|(id, l)| {
                let lock = GroupLock {
                    group: s(&l["group"]),
                    origin: LockOrigin::parse(l["origin"].as_str().expect("origin"))
                        .expect("origin"),
                };
                (id, lock)
            })
            .collect(),
        blocked: by_series(&v["blocked"])
            .into_iter()
            .map(|(id, m)| {
                let inner: BTreeMap<String, BlockedRelease> = m
                    .as_object()
                    .expect("blocked map")
                    .iter()
                    .map(|(h, b)| {
                        let br = BlockedRelease {
                            title: s(&b["title"]),
                            blocked_at: int(&b["blocked_at"]),
                            blocked_by: s(&b["blocked_by"]),
                        };
                        (h.clone(), br)
                    })
                    .collect();
                (id, inner)
            })
            .collect(),
    }
}

fn decisions_json(ds: &[Decision]) -> Value {
    Value::Array(
        ds.iter()
            .map(|d| {
                json!({"accepted": d.accepted, "rank": d.rank, "of": d.of, "reasons": d.reasons})
            })
            .collect(),
    )
}

fn now(case: &Value) -> i64 {
    int(&case["call"]["now"])
}

fn of_fn<'a>(file: &'a Value, f: &str) -> Vec<&'a Value> {
    common::cases(file)
        .iter()
        .filter(|c| c["call"]["fn"] == f)
        .collect()
}

/// Every case's inputs and expectations decode into the Rust types before anything runs.
#[test]
fn every_case_decodes() {
    let file = common::oracle(FILE);
    assert_eq!(candidates(&file).len(), 15);
    let (mut seeds, mut loads, mut unreadable, mut errors) = (0, 0, 0, 0);
    for case in common::cases(&file) {
        let _ = prefs(&case["call"]["prefs"]);
        let _ = now(case);
        let want = &case["want"];
        match case["call"]["fn"].as_str() {
            Some("seed") => {
                seeds += 1;
                assert!(want["result"].is_boolean(), "{}", case["name"]);
            }
            Some("load") => {
                loads += 1;
                let read = &want["result"]["read"];
                if read.is_null() {
                    unreadable += 1;
                    assert_ne!(
                        want["error"], "",
                        "{}: unreadable but Go loaded",
                        case["name"]
                    );
                } else {
                    let _ = stored(read);
                }
                if want["error"] == "" {
                    assert_eq!(
                        want["result"]["decisions"]
                            .as_array()
                            .expect("decisions")
                            .len(),
                        15,
                        "{}",
                        case["name"]
                    );
                } else {
                    errors += 1;
                }
            }
            other => panic!("{}: unknown fn {other:?}", case["name"]),
        }
    }
    assert_eq!((seeds, loads, unreadable, errors), (103, 285, 14, 44));
}

#[test]
fn seed_matches_go() {
    let file = common::oracle(FILE);
    let masked = common::masked(&file);
    let mut bad = Vec::new();
    let cases = of_fn(&file, "seed");
    for case in &cases {
        let name = &case["name"];
        let mut st = common::seeded(case);
        let got = rules::seed(&mut st, &prefs(&case["call"]["prefs"]), now(case));
        let want = &case["want"];
        match (&got, want["error"].as_str().expect("error")) {
            (Ok(seeded), "") if json!(seeded) == want["result"] => {}
            (Err(_), e) if !e.is_empty() => {}
            _ => bad.push(format!(
                "{name}: got {got:?}, want {} / error {}",
                want["result"], want["error"]
            )),
        }
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("seed", &bad, cases.len());
}

#[test]
fn load_matches_go() {
    let file = common::oracle(FILE);
    let masked = common::masked(&file);
    let cands = candidates(&file);
    let mut bad = Vec::new();
    let cases = of_fn(&file, "load");
    for case in &cases {
        let name = &case["name"];
        let st = common::seeded(case);
        let p = prefs(&case["call"]["prefs"]);
        let want = &case["want"];
        let want_read = &want["result"]["read"];
        match (rules::read(st.conn(), &p), want_read.is_null()) {
            (Ok(got), false) => {
                let w = stored(want_read);
                if got != w {
                    bad.push(format!("{name}: read\n  got  {got:?}\n  want {w:?}"));
                }
            }
            (Err(_), true) => {}
            (got, _) => bad.push(format!("{name}: read got {got:?}, want {want_read}")),
        }
        let want_err = want["error"].as_str().expect("error");
        match rules::load(st.conn(), &p) {
            Ok(e) if want_err.is_empty() => {
                let got = decisions_json(&e.evaluate(&cands));
                let w = common::norm(&want["result"]["decisions"]);
                if common::norm(&got) != w {
                    bad.push(format!("{name}: decisions\n  got  {got}\n  want {w}"));
                }
            }
            Ok(_) => bad.push(format!("{name}: load succeeded, want error {want_err}")),
            Err(e) if want_err.is_empty() => bad.push(format!("{name}: load error {e}")),
            Err(e) => {
                if want["error_exact"] == true && e.to_string() != want_err {
                    bad.push(format!("{name}: load error\n  got  {e}\n  want {want_err}"));
                }
            }
        }
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("load", &bad, cases.len());
}
