//! The list sync with one `AniList` account (#68, step 7), ported from mimamori v0.1.0
//! `internal/listsync`: `apply`, and the `Syncer`'s `sync`, `follow`, `unfollow`,
//! `add_to_catalog`, `write_target` and `score_format`, plus `merge_states` with at most one
//! state. Every case of `testdata/go-oracle/store_listsync.json` must give Go's result and
//! exact error text, send the fake account the same calls in the same order, leave its list
//! and every table as Go left them, with the same number of rows.
//!
//! Intended differences from Go, and only these:
//! - Go reads the clock; Rust takes `now` (`call.now`; `score_format` steps carry their own).
//!   Wall-clock columns (`masked`) compare as null.
//! - One account: no `account` argument, no follow target, and the progress rule does not
//!   reach `apply` (with one state `MergeStates` returns it as it is).
//! - Errors are `listsync::Error`; `want.refused`, `list_site`, `not_found` and `empty_list`
//!   are its `Refused`, `ListSite`, `is_not_found()` and `EmptyList`.

mod common;

use common::list_fake::{self, FakeList, FakeMeta, entry_json, ext_id, flag, strings};
use mimamori_core::idmap;
use mimamori_service::listsync::{
    self, Batch, Error, FollowRequest, List, ListService, Mapping, MediaLookup, State, SyncResult,
    Syncer, UnfollowRequest, apply, merge_states,
};
use mimamori_service::store::Store;
use serde_json::{Value, json};

/// The functions this test covers, with the number of oracle cases of each.
const CALLS: [(&str, usize); 8] = [
    ("apply", 139),
    ("sync", 47),
    ("follow", 118),
    ("unfollow", 113),
    ("add_to_catalog", 57),
    ("write_target", 3),
    ("score_format", 3),
    ("merge_states", 66),
];

fn fn_of(case: &Value) -> &str {
    case["call"]["fn"].as_str().expect("fn")
}

fn i64_of(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn sync_result(r: &SyncResult) -> Value {
    json!({
        "added": r.added, "updated": r.updated, "unmonitored": r.unmonitored, "merged": r.merged,
        "unresolved": r.unresolved, "conflicts": r.conflicts,
        "mapping_warning": r.mapping_warning, "string": r.to_string(),
    })
}

fn batches(v: &Value) -> Vec<Batch> {
    v.as_array().map_or_else(Vec::new, |a| {
        a.iter()
            .map(|b| Batch {
                instance: b["instance"].as_str().expect("instance").to_owned(),
                entries: list_fake::entries(&b["entries"]),
                monitored: strings(&b["monitored"]),
            })
            .collect()
    })
}

/// What one call gave and what the fakes received.
struct Outcome {
    got: Result<Value, Error>,
    calls: Vec<Value>,
    list_after: Vec<Value>,
    metadata_calls: Option<Vec<Value>>,
}

fn run(st: &mut Store, case: &Value, offline: &idmap::Db) -> Outcome {
    let call = &case["call"];
    let now = call["now"].as_i64().unwrap_or(0);
    let mapping = match call["mapping"].as_str() {
        Some("embedded") => Mapping {
            offline: Some(offline),
            relations: None,
        },
        _ => Mapping::default(),
    };
    let fake = (!call["list"].is_null()).then(|| FakeList::from_call(&call["list"]));
    let meta = (!call["metadata"].is_null()).then(|| FakeMeta::from_call(&call["metadata"]));
    let syncer = Syncer::new(
        fake.as_ref().map(|f| List {
            service: f as &dyn ListService,
            statuses: strings(&call["list"]["statuses"]),
        }),
        meta.as_ref().map(|m| m as &dyn MediaLookup),
        mapping,
    );
    let req = &call["request"];
    let got = match fn_of(case) {
        "apply" => apply(st, &mapping, &batches(&call["batches"]), now).map(|r| sync_result(&r)),
        "sync" => syncer.sync(st, now).map(|r| sync_result(&r)),
        "follow" => syncer
            .follow(
                st,
                &FollowRequest {
                    id: ext_id(&req["id"]),
                    series_id: i64_of(&req["series_id"]),
                    status: req["status"].as_str().expect("status").to_owned(),
                },
                now,
            )
            .map(|r| {
                json!({"account": r.account, "entry": entry_json(&r.entry),
                    "series_id": r.series_id, "added": r.added})
            }),
        "unfollow" => syncer
            .unfollow(
                st,
                &UnfollowRequest {
                    series_id: i64_of(&req["series_id"]),
                    how: req["how"].as_str().expect("how").to_owned(),
                    confirm: req["confirm"].as_bool().expect("confirm"),
                },
                now,
            )
            .map(|r| {
                json!({"account": r.account, "status": r.status, "wanted_by": r.wanted_by,
                    "monitored": r.monitored})
            }),
        "add_to_catalog" => syncer
            .add_to_catalog(st, &ext_id(&call["id"]), now)
            .map(|r| json!({"series_id": r.series_id, "added": r.added})),
        "write_target" => syncer.write_target().map(|_| {
            // Go returns the list and its writer; one account: its name.
            json!({"name": listsync::ACCOUNT, "writer": true})
        }),
        "score_format" => Ok(score_format_steps(&syncer, call)),
        "merge_states" => {
            let states: Vec<State> = call["states"]
                .as_array()
                .expect("states")
                .iter()
                .map(|s| State {
                    instance: s["instance"].as_str().expect("instance").to_owned(),
                    status: s["status"].as_str().expect("status").to_owned(),
                    progress: i64_of(&s["progress"]),
                })
                .collect();
            let (merged, progress) = merge_states(&states, call["rule"].as_str().expect("rule"));
            Ok(json!({"status": merged, "progress": progress}))
        }
        other => panic!("{}: unknown fn {other}", case["name"]),
    };
    Outcome {
        got,
        calls: fake.as_ref().map_or_else(Vec::new, FakeList::calls),
        list_after: fake.as_ref().map_or_else(Vec::new, FakeList::after),
        metadata_calls: meta.as_ref().map(FakeMeta::calls),
    }
}

/// `ScoreFormat` over the case's steps with one `Syncer`: each step a fresh account of the
/// same name, so the cache is the syncer's.
fn score_format_steps(syncer: &Syncer<'_>, call: &Value) -> Value {
    let steps = call["steps"].as_array().expect("steps");
    Value::from_iter(steps.iter().map(|s| {
        let fake = FakeList::viewer_only(
            s["score_format"].as_str().expect("score_format"),
            s["unauthorized"].as_bool().expect("unauthorized"),
        );
        let got = syncer.score_format(&fake, i64_of(&s["now"]));
        let mut out =
            json!({"format": got.as_deref().unwrap_or(""), "viewer_calls": fake.viewer_calls()});
        if let Err(e) = got {
            out["error"] = Value::from(e.to_string());
        }
        out
    }))
}

/// What differs from the case's outcome (empty when nothing does).
fn check(case: &Value, out: Outcome) -> Vec<String> {
    let want = &case["want"];
    let name = &case["name"];
    let mut bad = Vec::new();
    let want_calls = want["calls"].as_array().expect("calls");
    if common::norm(&Value::from(out.calls.clone()))
        != common::norm(&Value::from(want_calls.clone()))
    {
        bad.push(format!(
            "{name}: the account received {:?}, want {want_calls:?}",
            out.calls
        ));
    }
    if common::norm(&Value::from(out.list_after.clone())) != common::norm(&want["list_after"]) {
        bad.push(format!(
            "{name}: the list afterwards is {:?}, want {}",
            out.list_after, want["list_after"]
        ));
    }
    let want_meta = want.get("metadata_calls").cloned();
    if out.metadata_calls.map(Value::from) != want_meta {
        bad.push(format!(
            "{name}: metadata lookups differ, want {want_meta:?}"
        ));
    }
    match out.got {
        Ok(v) if want["error"].is_null() => {
            if common::norm(&v) != common::norm(&want["result"]) {
                bad.push(format!(
                    "{name}: result\n  got  {v}\n  want {}",
                    want["result"]
                ));
            }
        }
        Ok(v) => bad.push(format!("{name}: got {v}, want error {}", want["error"])),
        Err(e) if want["error"].is_null() => bad.push(format!("{name}: unexpected error {e}")),
        Err(e) => {
            let text = want["error"].as_str().expect("error");
            if e.to_string() != text {
                bad.push(format!("{name}: error {e:?} ({e}), want {text:?}"));
            }
            let kinds = [
                ("refused", matches!(e, Error::Refused(_))),
                ("list_site", matches!(e, Error::ListSite(_))),
                ("not_found", e.is_not_found()),
                ("empty_list", matches!(e, Error::EmptyList(_))),
            ];
            for (kind, got) in kinds {
                if got != flag(want, kind) {
                    bad.push(format!("{name}: {kind} is {got} for {e:?}"));
                }
            }
        }
    }
    bad
}

/// Every table has as many rows as Go left in it.
fn row_counts(st: &Store, case: &Value, masked: &[String]) -> Vec<String> {
    common::TABLES
        .iter()
        .filter_map(|t| {
            let got = common::dump(st.conn(), t, masked).len();
            let want = common::want_rows(case, t, masked).len();
            (got != want).then(|| format!("{}: {t} has {got} rows, want {want}", case["name"]))
        })
        .collect()
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_listsync.json");
    let cases = common::cases(&file);
    let masked = common::masked(&file);
    for (fn_name, n) in CALLS {
        let got = cases.iter().filter(|c| fn_of(c) == fn_name).count();
        assert_eq!(got, n, "cases of {fn_name}");
    }
    assert_eq!(
        cases.len(),
        CALLS.iter().map(|(_, n)| n).sum::<usize>(),
        "every case is of a covered fn"
    );
    for case in cases {
        let call = &case["call"];
        let name = &case["name"];
        let _ = batches(&call["batches"]);
        if !call["list"].is_null() {
            let _ = FakeList::from_call(&call["list"]);
        }
        if !call["metadata"].is_null() {
            let _ = FakeMeta::from_call(&call["metadata"]);
        }
        if let Some(r) = case["want"]["result"].get("entry") {
            let _ = list_fake::entry(r);
        }
        let st = common::seeded(case);
        let mut seed = case["seed"].as_object().cloned().unwrap_or_default();
        common::to_desktop(&mut seed);
        for t in common::TABLES {
            let rows = seed.get(t).and_then(Value::as_array).map_or(0, Vec::len);
            let seeded = common::dump(st.conn(), t, &masked).len();
            assert_eq!(seeded, rows, "{name}: seeded rows of {t}");
            let _ = common::want_rows(case, t, &masked);
        }
    }
}

#[test]
fn listsync_matches_go() {
    let file = common::oracle("store_listsync.json");
    let masked = common::masked(&file);
    let offline = idmap::embedded_offline().expect("the embedded offline ids parse");
    let cases = common::cases(&file);
    let mut bad = Vec::new();
    for case in cases {
        let mut st = common::seeded(case);
        let out = run(&mut st, case, &offline);
        bad.extend(check(case, out));
        bad.extend(common::compare_tables(st.conn(), case, &masked));
        bad.extend(row_counts(&st, case, &masked));
    }
    common::assert_none("listsync", &bad, cases.len());
}

#[test]
fn the_sync_asks_for_every_status() {
    assert_eq!(
        listsync::STATUSES,
        [
            "CURRENT",
            "PLANNING",
            "COMPLETED",
            "DROPPED",
            "PAUSED",
            "REPEATING"
        ]
    );
}
