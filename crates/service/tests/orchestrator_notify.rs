//! The notifications a run produces (#109, step 9), ported from mimamori v0.1.0
//! `internal/orchestrator/notify.go` (`runner.notify`, `notifyGroupWait`, `notifyApprovals`,
//! `notifyDownloads`, `notifyUnidentified`). Every case of the `notify` section of
//! `testdata/go-oracle/store_orchestrator.json` must give Go's events in Go's order and leave
//! every table as Go left it.
//!
//! `notify::events` returns every event of the run before delivery: no kind switched off, no
//! repeat dropped, and each ok, degraded or failed step as one `Problem` event (key
//! `step.<name>`, title `the <name> step`, message the step's error, empty when ok). Delivery,
//! the kind switches, repeat suppression and the problem/recovered state are step 10's. This
//! test lays the library's `orchestrator::deliver::Deliver`, a port of Go's `notify.Manager` (`Emit`, `Problem`, the `kv_cache`
//! rows `notify:<kind>:<key>` and `problem.<key>` read and written at `call.now`), over the
//! events, with `call.enabled` as the kinds that are on, and compares what it sends with
//! `want.events`.
//!
//! Intended differences from Go, and only these:
//! - The unidentified-files key is the first 8 bytes of the SHA-256 of the sorted paths
//!   joined by newlines, hex (Go: SHA-1). The test computes both and translates Go's keys
//!   (events and `kv_cache`) to the SHA-256 ones (`GO_ONLY`).
//! - Go's runner checks whether a kind is on before it reads the store for it; Rust makes
//!   every event and leaves the switch to delivery. Warnings (Go logs them) are not compared.
//! - No dry run and no `AniList` token expiry (decision 2026-12-13-6-ask-mode-default; step 10).

mod common;

use std::collections::BTreeSet;

use mimamori_core::gates::Config;
use mimamori_service::dispatch::{Action, Entry, Report, TrackReport};
use mimamori_service::library::{Problem, ProblemKind};
use mimamori_service::orchestrator::deliver::Deliver;
use mimamori_service::orchestrator::notify::{Event, EventKind, events};
use mimamori_service::orchestrator::{Kind, RunResult, Stats, Step};
use mimamori_service::planner::{Attention, GaveUp, Plan};
use mimamori_service::store::Store;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const CASES: usize = 349;

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 1] = ["the unidentified-files key is a SHA-256 prefix, not SHA-1"];

const KINDS: [(EventKind, &str); 10] = [
    (EventKind::Added, "added"),
    (EventKind::Completed, "completed"),
    (EventKind::Stalled, "stalled"),
    (EventKind::Failed, "failed"),
    (EventKind::Attention, "attention"),
    (EventKind::Unidentified, "unidentified"),
    (EventKind::Approval, "approval"),
    (EventKind::DiskSpace, "disk_space"),
    (EventKind::GroupWait, "group_wait"),
    (EventKind::Problem, "problem"),
];

fn kind_name(k: EventKind) -> &'static str {
    KINDS
        .iter()
        .find(|(x, _)| *x == k)
        .map(|(_, n)| *n)
        .expect("kind")
}

fn kind_of(s: &str) -> EventKind {
    KINDS
        .iter()
        .find(|(_, n)| *n == s)
        .map_or_else(|| panic!("kind {s}"), |(k, _)| *k)
}

fn str_of(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

fn i64_of(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(str_of)
        .collect()
}

fn u32s(v: &Value) -> Vec<u32> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(|n| u32::try_from(i64_of(n)).expect("episode"))
        .collect()
}

fn action(s: &str) -> Action {
    match s {
        "added" => Action::Added,
        "adopted" => Action::Adopted,
        "skipped" => Action::Skipped,
        "queued" => Action::Queued,
        "paused" => Action::Paused,
        "failed" => Action::Failed,
        other => panic!("action {other}"),
    }
}

fn problem_kind(s: &str) -> ProblemKind {
    match s {
        "root" => ProblemKind::Root,
        "folder" => ProblemKind::Folder,
        "mass_removal" => ProblemKind::MassRemoval,
        "unreadable" => ProblemKind::Unreadable,
        other => panic!("problem kind {other}"),
    }
}

/// `call.result` as the run's result.
fn run_result(case: &Value) -> RunResult {
    let call = &case["call"];
    let r = &call["result"];
    let steps = r["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|s| Step {
            name: str_of(&s["name"]),
            status: str_of(&s["status"]),
            millis: 0,
            summary: String::new(),
            error: str_of(&s["error"]),
        })
        .collect();
    let dispatch = r["dispatch"].as_object().map(|d| Report {
        entries: d["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|e| {
                let err = str_of(&e["error"]);
                let approval = i64_of(&e["approval_id"]);
                Entry {
                    series_id: i64_of(&e["series_id"]),
                    series_title: str_of(&e["series_title"]),
                    title: str_of(&e["release_title"]),
                    info_hash: String::new(),
                    action: action(e["action"].as_str().expect("action")),
                    save_path: String::new(),
                    err: (!err.is_empty()).then_some(err),
                    approval_id: (approval != 0).then_some(approval),
                }
            })
            .collect(),
        paused: String::new(),
        ledger: Vec::new(),
    });
    let track = r["track"].as_object().map(|t| TrackReport {
        completed: strings(&t["completed"]),
        stalled: strings(&t["stalled"]),
        failed: strings(&t["failed"]),
        ..TrackReport::default()
    });
    let plan = r["plan"].as_object().map(|p| {
        let mut plan = Plan::default();
        plan.attention = p["attention"]
            .as_array()
            .expect("attention")
            .iter()
            .map(|a| Attention {
                series_id: i64_of(&a["series_id"]),
                series_title: str_of(&a["series_title"]),
                episodes: u32s(&a["episodes"]),
                reasons: strings(&a["reasons"]),
            })
            .collect();
        plan.gave_up = p["gave_up"]
            .as_array()
            .expect("gave_up")
            .iter()
            .map(|g| GaveUp {
                series_id: i64_of(&g["series_id"]),
                series_title: str_of(&g["series_title"]),
                episodes: u32s(&g["episodes"]),
            })
            .collect();
        plan
    });
    let now = i64_of(&call["now"]);
    RunResult {
        run_id: 1,
        kind: Kind::Run,
        queue: call["queue"].as_bool().expect("queue"),
        started: now,
        finished: now,
        stats: Stats {
            steps,
            ..Stats::default()
        },
        error: None,
        sync: None,
        plan,
        dispatch,
        track,
        events: Vec::new(),
    }
}

/// `call.problems`: the scan's library problems (the one root).
fn problems(case: &Value) -> Vec<Problem> {
    let now = i64_of(&case["call"]["now"]);
    case["call"]["problems"]
        .as_array()
        .expect("problems")
        .iter()
        .map(|p| Problem {
            kind: problem_kind(p["kind"].as_str().expect("kind")),
            root_id: common::ROOT_ID,
            series_id: i64_of(&p["series_id"]),
            message: str_of(&p["message"]),
            files: Vec::new(),
            at: now,
        })
        .collect()
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// SHA-1 (FIPS 180-4), only to recognise Go's unidentified-files keys in the oracle.
#[allow(clippy::many_single_char_names)] // the standard's names
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut msg = data.to_vec();
    let bits = u64::try_from(data.len()).expect("length") * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5A82_7999),
                20..40 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// Go's key and ours of the case's unidentified files (`None` without any).
fn unidentified_keys(case: &Value) -> Option<(String, String)> {
    let mut paths = strings(&case["call"]["unknown"]);
    if paths.is_empty() {
        return None;
    }
    paths.sort();
    let joined = paths.join("\n");
    Some((
        hex(&sha1(joined.as_bytes())[..8]),
        hex(&Sha256::digest(joined.as_bytes())[..8]),
    ))
}

/// The case with Go's unidentified-files key replaced by ours in `want.events` and in the
/// `kv_cache` keys of the seed and `want.tables`.
fn translated(case: &Value) -> Value {
    let Some((go, ours)) = unidentified_keys(case) else {
        return case.clone();
    };
    let go_key = format!("notify:unidentified:{go}");
    let our_key = format!("notify:unidentified:{ours}");
    let mut case = case.clone();
    let rename = |rows: Option<&mut Vec<Value>>| {
        for r in rows.into_iter().flatten() {
            if r["key"] == go_key.as_str() {
                r["key"] = json!(our_key);
            }
        }
    };
    // `get_mut`, not `[]`: indexing a missing key would insert a null table.
    rename(
        case.get_mut("seed")
            .and_then(|s| s.get_mut("kv_cache"))
            .and_then(Value::as_array_mut),
    );
    rename(
        case.get_mut("want")
            .and_then(|w| w.get_mut("tables"))
            .and_then(|t| t.get_mut("kv_cache"))
            .and_then(Value::as_array_mut),
    );
    if let Some(evs) = case["want"]["events"].as_array_mut() {
        for e in evs {
            if e["kind"] == "unidentified" && e["key"] == go.as_str() {
                e["key"] = json!(ours);
            }
        }
    }
    case
}

/// What the library's delivery (`Deliver`, a port of Go's `notify.Manager`) sends of `evs` / with the kinds of `enabled` on.
fn deliver(st: &Store, enabled: &BTreeSet<EventKind>, now: i64, evs: Vec<Event>) -> Vec<Event> {
    Deliver::with_kinds(enabled.clone()).filter_all(st, evs, now)
}

fn event_json(e: &Event) -> Value {
    json!({"kind": kind_name(e.kind), "title": e.title, "message": e.message, "key": e.key, "repeat": e.repeat})
}

fn enabled(case: &Value) -> BTreeSet<EventKind> {
    case["call"]["enabled"]
        .as_array()
        .expect("enabled")
        .iter()
        .map(|k| kind_of(k.as_str().expect("kind")))
        .collect()
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_orchestrator.json");
    let cases = file["notify"].as_array().expect("notify");
    assert_eq!(cases.len(), CASES, "cases");
    assert_eq!(GO_ONLY.len(), 1);
    // The SHA-1 is right: Go's key of one file "a" (`sha1("a")`).
    assert_eq!(hex(&sha1(b"a")), "86f7e437faa5a7fce15d1ddcb9eaeaea377667b8");
    let mut translated_keys = 0;
    for case in cases {
        let name = &case["name"];
        assert_eq!(case["call"]["fn"], "notify", "{name}: fn");
        assert_eq!(case["want"]["error"], "", "{name}: Go never fails here");
        let _ = (run_result(case), problems(case), enabled(case));
        for e in case["want"]["events"].as_array().expect("events") {
            let _ = kind_of(e["kind"].as_str().expect("kind"));
            let _ = (
                str_of(&e["title"]),
                str_of(&e["message"]),
                str_of(&e["key"]),
            );
            let _ = i64_of(&e["repeat"]);
            if e["kind"] == "unidentified" {
                let (go, _) = unidentified_keys(case).expect("unknown files");
                assert_eq!(
                    e["key"],
                    go.as_str(),
                    "{name}: Go's key is the SHA-1 prefix"
                );
                translated_keys += 1;
            }
        }
        let case = translated(case);
        let st = common::seeded(&case);
        for t in common::TABLES {
            let _ = common::dump(st.conn(), t, &[]);
            let _ = common::want_rows(&case, t, &[]);
        }
        // Go's state after the call loads too.
        let mut after = case["seed"].as_object().cloned().unwrap_or_default();
        if let Some(changed) = case["want"]["tables"].as_object() {
            after.extend(changed.clone());
        }
        let _ = common::seeded_state(after, &case["name"]);
    }
    assert!(translated_keys > 0, "some unidentified events");
}

#[test]
fn notify_matches_go() {
    let file = common::oracle("store_orchestrator.json");
    let mut bad = Vec::new();
    for case in file["notify"].as_array().expect("notify") {
        let case = translated(case);
        let name = &case["name"];
        let now = i64_of(&case["call"]["now"]);
        let st = common::seeded(&case);
        let res = run_result(&case);
        let unknown = strings(&case["call"]["unknown"]);
        let (evs, _warnings) = events(
            st.conn(),
            &res,
            &problems(&case),
            &unknown,
            None,
            &Config::default(),
            now,
        );
        let sent: Vec<Value> = deliver(&st, &enabled(&case), now, evs)
            .iter()
            .map(event_json)
            .collect();
        if json!(sent) != case["want"]["events"] {
            bad.push(format!(
                "{name}: events\n  got  {}\n  want {}",
                json!(sent),
                case["want"]["events"]
            ));
        }
        bad.extend(common::compare_tables(st.conn(), &case, &[]));
    }
    common::assert_none("notify", &bad, CASES);
}

#[test]
fn a_disk_crossing_comes_first() {
    let st = Store::open_in_memory().expect("store");
    let res = RunResult {
        run_id: 1,
        kind: Kind::Run,
        queue: false,
        started: 0,
        finished: 0,
        stats: Stats::default(),
        error: None,
        sync: None,
        plan: None,
        dispatch: None,
        track: None,
        events: Vec::new(),
    };
    let crossing = mimamori_service::diskguard::Crossing {
        low: true,
        title: "Low disk space".to_owned(),
        message: "text".to_owned(),
    };
    let unknown = vec!["b.mkv".to_owned(), "a.mkv".to_owned()];
    let (evs, _) = events(
        st.conn(),
        &res,
        &[],
        &unknown,
        Some(&crossing),
        &Config::default(),
        1000,
    );
    assert_eq!(evs.len(), 2, "the crossing and the unidentified files");
    assert_eq!(evs[0].kind, EventKind::DiskSpace);
    assert_eq!(evs[0].title, crossing.title);
    assert_eq!(evs[0].message, crossing.message);
    assert_eq!(evs[1].kind, EventKind::Unidentified);
    assert_eq!(
        evs[1].key,
        hex(&Sha256::digest(b"a.mkv\nb.mkv")[..8]),
        "sorted paths, SHA-256 prefix"
    );
    assert_eq!(evs[1].title, "2 unidentified files in the library");
    assert_eq!(evs[1].message, "a.mkv\nb.mkv");
    assert_eq!(evs[1].repeat, 7 * 86_400);
}
