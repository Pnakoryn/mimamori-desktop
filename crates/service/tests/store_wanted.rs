//! The store-backed wanted calculation (#38, packet p5b), ported from mimamori v0.1.0
//! `internal/wanted/calculator.go`: `Grace`, `GlobalPatch`, `GlobalGates` and the
//! `Calculator` (`All`, `Of`, `Series`, `Wanted`). Every case of
//! `testdata/go-oracle/store_wanted.json` whose `call.fn` is one of [`CALLS`] must give what
//! Go gave and leave every table as Go left it (the store reads are `store_wanted_reads.rs`).
//!
//! The Go store had no ID conflicts, so no series was held: the Rust calculator holds none
//! (`HeldSeries` waits for step 7).
//!
//! Intended differences from Go, and only these:
//! - Errors match by kind (`want.error_kind`): `not_found` is `Error::NotFound`; `exact` the
//!   text; `prefix` starts with `want.error_prefix` (a gate patch decode error: the rest is
//!   serde's); `any` any error (a stored setting that is not JSON or not a string or object).
//! - `grace` returns whole seconds: Go's duration truncated toward zero.
//! - Go reads the clock; Rust takes `now` (the case's `call.now`).

mod common;

use std::cell::RefCell;
use std::error::Error as StdError;

use mimamori_core::gates::{Config, Name};
use mimamori_core::wanted::{self, Exclusion, Report, Series, UpperBound};
use mimamori_service::client::{TAG, Torrent, TorrentLister, TorrentState};
use mimamori_service::store::Error;
use mimamori_service::wanted::{Calculator, global_gates, global_patch, grace};
use rusqlite::Connection;
use serde_json::{Value, json};

/// The functions this test covers, with the number of oracle cases of each.
const CALLS: [(&str, usize); 7] = [
    ("grace", 34),
    ("global_patch", 27),
    ("global_gates", 28),
    ("all", 89),
    ("of", 25),
    ("series", 44),
    ("wanted", 27),
];

/// The fake download client: the torrents of the case, or its error; records the tags it
/// was asked for.
struct Fake {
    torrents: Vec<Torrent>,
    error: Option<String>,
    tags: RefCell<Vec<String>>,
}

impl TorrentLister for Fake {
    fn list(&self, tag: &str) -> Result<Vec<Torrent>, Box<dyn StdError + Send + Sync>> {
        self.tags.borrow_mut().push(tag.to_owned());
        match &self.error {
            Some(e) => Err(e.clone().into()),
            None => Ok(self.torrents.clone()),
        }
    }
}

enum Fn {
    Grace,
    GlobalPatch,
    GlobalGates,
    All,
    Of(Vec<Series>),
    Series(i64),
    Wanted,
}

/// One decoded call.
struct Call {
    f: Fn,
    now: i64,
    base: Config,
    client: Option<Fake>,
}

fn i64_of(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn opt_u32(v: &Value) -> Option<u32> {
    v.as_u64().map(|n| u32::try_from(n).expect("u32"))
}

fn config(v: &Value) -> Config {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("config {v}: {e}"))
}

fn series(v: &Value) -> Series {
    let s = |k: &str| v[k].as_str().expect(k).to_owned();
    Series {
        id: i64_of(&v["id"]),
        format: s("format"),
        airing_status: s("airing_status"),
        episodes: opt_u32(&v["episodes"]),
        next_airing_ep: opt_u32(&v["next_airing_ep"]),
        next_airing_at: v["next_airing_at"].as_i64(),
        list_status: s("list_status"),
        progress: opt_u32(&v["progress"]).expect("progress"),
        monitored: v["monitored"].as_bool().expect("monitored"),
    }
}

fn torrent_state(s: &str) -> TorrentState {
    match s {
        "queued" => TorrentState::Queued,
        "downloading" => TorrentState::Downloading,
        "completed" => TorrentState::Completed,
        "stalled" => TorrentState::Stalled,
        "failed" => TorrentState::Failed,
        other => panic!("unknown torrent state {other}"),
    }
}

fn fake(v: &Value) -> Option<Fake> {
    if v.is_null() {
        return None;
    }
    Some(Fake {
        torrents: v["torrents"]
            .as_array()
            .expect("torrents")
            .iter()
            .map(|t| Torrent {
                hash: t["hash"].as_str().expect("hash").to_owned(),
                state: torrent_state(t["state"].as_str().expect("state")),
            })
            .collect(),
        error: v["error"].as_str().map(str::to_owned),
        tags: RefCell::new(Vec::new()),
    })
}

fn decode(case: &Value) -> Call {
    let call = &case["call"];
    let base = call.get("base").map_or_else(Config::default, config);
    let f = match call["fn"].as_str().expect("fn") {
        "grace" => Fn::Grace,
        "global_patch" => Fn::GlobalPatch,
        "global_gates" => Fn::GlobalGates,
        "all" => Fn::All,
        "of" => Fn::Of(
            call["series"]
                .as_array()
                .expect("series")
                .iter()
                .map(series)
                .collect(),
        ),
        "series" => Fn::Series(i64_of(&call["id"])),
        "wanted" => Fn::Wanted,
        other => panic!("{}: not a calculator call: {other}", case["name"]),
    };
    Call {
        f,
        now: call.get("now").map_or(0, i64_of),
        base,
        client: call.get("client").and_then(fake),
    }
}

fn exclusion(e: &Exclusion) -> Value {
    json!({
        "episode": e.episode,
        "reason": e.reason.as_str(),
        "gate": e.gate.map_or("", Name::as_str),
        "detail": e.detail,
        "at": e.at,
    })
}

fn report(r: &Report) -> Value {
    json!({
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
    })
}

fn reports(rs: &[Report]) -> Value {
    Value::from_iter(rs.iter().map(report))
}

/// Go's configs compare as Rust writes them (the same JSON, Rust's field order).
fn go_config(v: &Value) -> Value {
    serde_json::to_value(config(v)).expect("config")
}

fn go_result(fn_name: &str, v: &Value) -> Value {
    match fn_name {
        "global_gates" if !v.is_null() => go_config(v),
        "grace" if !v.is_null() => json!(i64_of(&v["nanos"]) / 1_000_000_000),
        "all" | "of" | "wanted" if v.is_array() => Value::from_iter(
            v.as_array()
                .expect("reports")
                .iter()
                .map(|r| go_result("series", r)),
        ),
        "series" if !v.is_null() => {
            let mut r = v.clone();
            r["gates"] = go_config(&v["gates"]);
            r
        }
        _ => v.clone(),
    }
}

fn run(c: &Connection, call: &Call) -> Result<Value, Error> {
    let calculator = Calculator::new(
        call.base.clone(),
        call.client.as_ref().map(|f| f as &dyn TorrentLister),
    );
    Ok(match &call.f {
        Fn::Grace => json!(grace(c)?),
        Fn::GlobalPatch => global_patch(c)?.map_or(Value::Null, Value::Object),
        Fn::GlobalGates => serde_json::to_value(global_gates(c, &call.base)?).expect("config"),
        Fn::All => reports(&calculator.all(c, call.now)?),
        Fn::Of(list) => reports(&calculator.of(c, list, call.now)?),
        Fn::Series(id) => report(&calculator.series(c, *id, call.now)?),
        Fn::Wanted => reports(&calculator.wanted(c, call.now)?),
    })
}

/// `None` when `got` is the outcome the case wants, else what differs.
fn check(case: &Value, call: &Call, got: Result<Value, Error>) -> Option<String> {
    let want = &case["want"];
    let name = &case["name"];
    let fn_name = case["call"]["fn"].as_str().expect("fn");
    let tags: Vec<String> = call
        .client
        .as_ref()
        .map_or_else(Vec::new, |f| f.tags.borrow().clone());
    let want_tags: Vec<String> = want
        .get("client_tags")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| {
            a.iter()
                .map(|t| t.as_str().expect("tag").to_owned())
                .collect()
        });
    if tags != want_tags {
        return Some(format!(
            "{name}: client asked with {tags:?}, want {want_tags:?}"
        ));
    }
    match (got, want["error_kind"].as_str()) {
        (Ok(v), None) => {
            let w = go_result(fn_name, &want["result"]);
            (common::norm(&v) != common::norm(&w))
                .then(|| format!("{name}: result\n  got  {v}\n  want {w}"))
        }
        (Ok(v), Some(_)) => Some(format!("{name}: got {v}, want error {}", want["error"])),
        (Err(e), None) => Some(format!("{name}: unexpected error {e}")),
        (Err(e), Some(kind)) => {
            let text = want["error"].as_str().expect("error");
            let ok = match kind {
                "not_found" => matches!(e, Error::NotFound),
                "exact" => e.to_string() == text,
                "prefix" => e
                    .to_string()
                    .starts_with(want["error_prefix"].as_str().expect("error_prefix")),
                "any" => true,
                other => panic!("{name}: unknown error kind {other}"),
            };
            (!ok).then(|| format!("{name}: error {e:?} ({e}), want {kind} {text:?}"))
        }
    }
}

fn calc_cases(file: &Value) -> Vec<&Value> {
    let names: Vec<&str> = CALLS.iter().map(|(n, _)| *n).collect();
    common::cases(file)
        .iter()
        .filter(|c| names.contains(&c["call"]["fn"].as_str().expect("fn")))
        .collect()
}

#[test]
fn every_calculator_case_decodes() {
    let file = common::oracle("store_wanted.json");
    let cases = calc_cases(&file);
    for (fn_name, n) in CALLS {
        let got = cases.iter().filter(|c| c["call"]["fn"] == fn_name).count();
        assert_eq!(got, n, "cases of {fn_name}");
    }
    for case in &cases {
        let _ = decode(case);
        let _ = common::seeded(case);
        let _ = go_result(
            case["call"]["fn"].as_str().expect("fn"),
            &case["want"]["result"],
        );
    }
}

#[test]
fn calculator_matches_go() {
    let file = common::oracle("store_wanted.json");
    let masked = common::masked(&file);
    let cases = calc_cases(&file);
    let calls: Vec<Call> = cases.iter().map(|c| decode(c)).collect();
    let mut bad = Vec::new();
    for (case, call) in cases.iter().zip(&calls) {
        let st = common::seeded(case);
        let got = run(st.conn(), call);
        bad.extend(check(case, call, got));
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("wanted calculator", &bad, cases.len());
}

#[test]
fn the_client_is_asked_for_mimamori_torrents() {
    assert_eq!(TAG, "mimamori");
}

#[test]
fn default_grace_is_two_days() {
    let st = mimamori_service::store::Store::open_in_memory().expect("open");
    assert_eq!(grace(st.conn()).expect("grace"), wanted::DEFAULT_GRACE);
}
