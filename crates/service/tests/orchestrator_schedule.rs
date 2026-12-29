//! The `SubsPlease` schedule bind and the followed rule (#109, step 9), ported from mimamori
//! v0.1.0 `internal/orchestrator/schedule.go` (`bindSchedule`) and `followed.go`
//! (`followedFunc`). Every case of the `schedule_bind` and `followed` sections of
//! `testdata/go-oracle/store_orchestrator.json` must give Go's summary or error, call the
//! schedule source as often as Go did, and leave every table as Go left it.
//!
//! The engine is built as the generator built it: `recognition::Engine` with the embedded
//! anime-relations table when `call.relations` is `"embedded"` (none when null), then
//! `Editor::reload` from the store. The gates are `Config::default()` with the patch
//! `call.base` (JSON text, null: none) laid over, as the config file's gates.
//!
//! Intended differences from Go, and only these:
//! - An error whose Go text holds `json: ` (a stored `wanted.gates` that does not decode) is
//!   matched as any error: the rest is `encoding/json`'s. Every other error text is exact.
//! - Go finds the schedule source among the airing sources; Rust takes it as an argument
//!   (`call.schedule` null: `None`).
//! - The cases in `GO_ONLY`: Go's `CacheGet` checks a marker's expiry against the wall clock
//!   (`store/kv.go:79-80`), the port against the injected `now`.

mod common;

use std::cell::Cell;
use std::sync::Arc;

use mimamori_core::gates::{self, Config};
use mimamori_core::recognition;
use mimamori_core::relations::Table;
use mimamori_service::orchestrator::followed::followed;
use mimamori_service::orchestrator::schedule::{ScheduleSource, bind_schedule};
use mimamori_service::recognition::Editor;
use mimamori_service::source::{self, subsplease::ScheduleEntry};
use mimamori_service::store::{self, Store};
use serde_json::{Value, json};

const BIND_CASES: usize = 165;
const FOLLOWED_CASES: usize = 71;

/// Bind cases whose Go result depends on Go's wall clock: (case, the port's result, its
/// schedule calls). The tables stay as Go left them.
/// - `TestScheduleBindsFixture/again`: the bound marker the first bind wrote expires at
///   `call.now` + 6 h (1792432800), which had passed when the generator ran, so Go's
///   wall-clock `CacheGet` (`store/kv.go:79-80`) missed it and bound again. Against the
///   injected `now` the marker is live.
const GO_ONLY: [(&str, &str, usize); 1] = [(
    "TestScheduleBindsFixture/again",
    "subsplease schedule: bound less than 6h ago",
    0,
)];

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

fn section<'a>(file: &'a Value, name: &str) -> &'a [Value] {
    file[name]
        .as_array()
        .unwrap_or_else(|| panic!("no section {name}"))
}

fn now(case: &Value) -> i64 {
    case["call"]["now"].as_i64().expect("call.now")
}

/// `Config::default()` with `call.base` laid over.
fn base(case: &Value) -> Config {
    let patch = match &case["call"]["base"] {
        Value::Null => None,
        Value::String(s) => {
            gates::parse_patch(s).unwrap_or_else(|e| panic!("{}: base: {e}", case["name"]))
        }
        other => panic!("{}: base {other}", case["name"]),
    };
    Config::default()
        .apply(patch.as_ref())
        .unwrap_or_else(|e| panic!("{}: base: {}", case["name"], e.error))
}

/// `call.schedule`: `None` for null (no schedule source).
fn entries(case: &Value) -> Option<Vec<ScheduleEntry>> {
    let rows = case["call"]["schedule"].as_array()?;
    Some(
        rows.iter()
            .map(|e| {
                let day = e["weekday"].as_str().expect("weekday");
                ScheduleEntry {
                    title: e["title"].as_str().expect("title").to_owned(),
                    page: e["page"].as_str().expect("page").to_owned(),
                    weekday: u8::try_from(
                        WEEKDAYS
                            .iter()
                            .position(|d| *d == day)
                            .unwrap_or_else(|| panic!("weekday {day}")),
                    )
                    .expect("weekday number"),
                    time: e["time"].as_str().expect("time").to_owned(),
                }
            })
            .collect(),
    )
}

/// The fake schedule: `call.schedule`, or `call.schedule_error` as the source's error.
struct FakeSchedule {
    entries: Vec<ScheduleEntry>,
    err: String,
    calls: Cell<usize>,
}

impl ScheduleSource for FakeSchedule {
    fn schedule(&self) -> Result<Vec<ScheduleEntry>, source::Error> {
        self.calls.set(self.calls.get() + 1);
        if self.err.is_empty() {
            Ok(self.entries.clone())
        } else {
            Err(source::Error::Parse(self.err.clone()))
        }
    }
}

fn engine(st: &mut Store, case: &Value) -> recognition::Engine {
    let relations = match case["call"]["relations"].as_str() {
        None => None,
        Some("embedded") => Some(Arc::new(Table::embedded().expect("embedded relations"))),
        Some(other) => panic!("{}: relations {other}", case["name"]),
    };
    let mut eng = recognition::Engine::new(
        recognition::Options {
            relations,
            ..recognition::Options::default()
        },
        &[],
    );
    Editor {
        store: st,
        engine: Some(&mut eng),
    }
    .reload()
    .unwrap_or_else(|e| panic!("{}: reload: {e}", case["name"]));
    eng
}

/// Go's error text against ours; `json: ` texts match any error.
fn error_differs(want: &str, got: Option<&str>) -> bool {
    match got {
        None => !want.is_empty(),
        Some(_) if want.contains("json: ") => false,
        Some(g) => g != want,
    }
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_orchestrator.json");
    let binds = section(&file, "schedule_bind");
    assert_eq!(binds.len(), BIND_CASES, "schedule_bind cases");
    for (n, _, _) in GO_ONLY {
        assert!(
            binds.iter().any(|c| c["name"] == n),
            "GO_ONLY case {n} is not in the oracle"
        );
    }
    for case in binds {
        let name = &case["name"];
        assert_eq!(case["call"]["fn"], "schedule_bind", "{name}: fn");
        let _ = (now(case), base(case), entries(case));
        assert!(case["call"]["schedule_error"].is_string(), "{name}");
        assert!(case["want"]["schedule_calls"].is_u64(), "{name}");
        assert!(
            case["want"]["result"].is_string()
                == case["want"]["error"].as_str().expect("error").is_empty(),
            "{name}: a result or an error"
        );
        let mut st = common::seeded(case);
        let _ = engine(&mut st, case);
        for t in common::TABLES {
            let _ = common::want_rows(case, t, &[]);
        }
        // Go's state after the call loads too.
        let mut after = case["seed"].as_object().cloned().unwrap_or_default();
        if let Some(changed) = case["want"]["tables"].as_object() {
            after.extend(changed.clone());
        }
        let _ = common::seeded_state(after, &case["name"]);
    }
    let fol = section(&file, "followed");
    assert_eq!(fol.len(), FOLLOWED_CASES, "followed cases");
    for case in fol {
        let name = &case["name"];
        assert_eq!(case["call"]["fn"], "followed", "{name}: fn");
        let _ = base(case);
        if let Some(rows) = case["want"]["result"].as_array() {
            for r in rows {
                assert!(
                    r["series_id"].is_i64() && r["followed"].is_boolean(),
                    "{name}"
                );
            }
        } else {
            assert_ne!(case["want"]["error"], "", "{name}: a result or an error");
        }
        let st = common::seeded(case);
        let rows = store::list_series_rows(st.conn()).expect("series");
        if let Some(want) = case["want"]["result"].as_array() {
            assert_eq!(rows.len(), want.len(), "{name}: one result per series");
        }
    }
}

#[test]
fn schedule_bind_matches_go() {
    let file = common::oracle("store_orchestrator.json");
    let mut bad = Vec::new();
    for case in section(&file, "schedule_bind") {
        let name = &case["name"];
        let mut st = common::seeded(case);
        let eng = engine(&mut st, case);
        let gates = base(case);
        let fake = entries(case).map(|entries| FakeSchedule {
            entries,
            err: case["call"]["schedule_error"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
            calls: Cell::new(0),
        });
        let src = fake.as_ref().map(|f| f as &dyn ScheduleSource);
        let got = bind_schedule(&mut st, src, Some(&eng), &gates, now(case));
        let want_err = case["want"]["error"].as_str().expect("error");
        let go_only = GO_ONLY.iter().find(|(n, _, _)| name == n);
        let (want_result, want_calls) = match go_only {
            Some((_, result, calls)) => (json!(result), json!(calls)),
            None => (
                case["want"]["result"].clone(),
                case["want"]["schedule_calls"].clone(),
            ),
        };
        match &got {
            Ok(msg) => {
                if want_result != json!(msg) {
                    bad.push(format!(
                        "{name}: result {msg:?}, want {want_result} (error {want_err:?})"
                    ));
                }
            }
            Err(e) => {
                if error_differs(want_err, Some(e)) {
                    bad.push(format!("{name}: error {e:?}, want {want_err:?}"));
                }
            }
        }
        let calls = fake.as_ref().map_or(0, |f| f.calls.get());
        if json!(calls) != want_calls {
            bad.push(format!("{name}: {calls} schedule calls, want {want_calls}"));
        }
        bad.extend(common::compare_tables(st.conn(), case, &[]));
    }
    common::assert_none("schedule_bind", &bad, BIND_CASES);
}

#[test]
fn followed_matches_go() {
    let file = common::oracle("store_orchestrator.json");
    let mut bad = Vec::new();
    for case in section(&file, "followed") {
        let name = &case["name"];
        let st = common::seeded(case);
        let want_err = case["want"]["error"].as_str().expect("error");
        match followed(st.conn(), &base(case)) {
            Ok(is_followed) => {
                if !want_err.is_empty() {
                    bad.push(format!("{name}: no error, want {want_err:?}"));
                    continue;
                }
                let got: Vec<Value> = store::list_series_rows(st.conn())
                    .expect("series")
                    .iter()
                    .map(|s| json!({"series_id": s.id, "followed": is_followed(s)}))
                    .collect();
                if json!(got) != case["want"]["result"] {
                    bad.push(format!(
                        "{name}: got {}, want {}",
                        json!(got),
                        case["want"]["result"]
                    ));
                }
            }
            Err(e) => {
                let e = e.to_string();
                if error_differs(want_err, Some(&e)) {
                    bad.push(format!("{name}: error {e:?}, want {want_err:?}"));
                }
            }
        }
        bad.extend(common::compare_tables(st.conn(), case, &[]));
    }
    common::assert_none("followed", &bad, FOLLOWED_CASES);
}
