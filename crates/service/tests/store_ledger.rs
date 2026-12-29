//! The store-backed ledger (#38, port step 5, packet p2) against the Go oracle
//! `testdata/go-oracle/store_ledger.json`: `Allowed` over every (from, to, actor), and
//! `Load`, `ApplyEpisodeTransitions`, `Set`, `Request`, `Unskip`, `Skip` and `Block` on a
//! seeded store, comparing the return value and every table after the call.
//!
//! Errors: a refused transition (`ledger: transition not allowed: ...`) and a stale one
//! (`store: episode state changed: ...`) compare by their exact text and variant; any other
//! Go error (a foreign key the call breaks) only has to be an error. Either way the tables
//! must be unchanged, as Go left them.

mod common;

use mimamori_core::ledger::{EpisodeRecord, EpisodeState, allowed};
use mimamori_service::ledger::{self, Transition};
use mimamori_service::store::{Error, Store};
use serde_json::{Value, json};

const ORACLE: &str = "store_ledger.json";

/// The 9 states by name, from the existing `as_str` (so decoding does not depend on the port).
fn state_named(s: &str) -> EpisodeState {
    *EpisodeState::ALL
        .iter()
        .find(|st| st.as_str() == s)
        .unwrap_or_else(|| panic!("unknown state {s:?}"))
}

/// `""` is an episode without a row.
fn from_state(v: &Value) -> Option<EpisodeState> {
    let s = v.as_str().expect("state");
    (!s.is_empty()).then(|| state_named(s))
}

fn i64_of(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("integer: {v}"))
}

fn u32_of(v: &Value) -> u32 {
    u32::try_from(i64_of(v)).unwrap_or_else(|_| panic!("episode out of range: {v}"))
}

fn str_of(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("string: {v}"))
        .to_owned()
}

fn transition(v: &Value) -> Transition {
    Transition {
        series_id: i64_of(&v["series_id"]),
        episode: u32_of(&v["episode"]),
        from: from_state(&v["from"]),
        to: state_named(v["to"].as_str().expect("to")),
        actor: str_of(&v["actor"]),
        reason: str_of(&v["reason"]),
        download_id: v["download_id"].as_i64(),
        local_file_id: v["local_file_id"].as_i64(),
        local_path: str_of(&v["local_path"]),
        at: i64_of(&v["at"]),
    }
}

fn transition_json(t: &Transition) -> Value {
    json!({
        "series_id": t.series_id,
        "episode": t.episode,
        "from": t.from.map_or("", EpisodeState::as_str),
        "to": t.to.as_str(),
        "actor": t.actor,
        "reason": t.reason,
        "download_id": t.download_id,
        "local_file_id": t.local_file_id,
        "local_path": t.local_path,
        "at": t.at,
    })
}

fn record_json(r: &EpisodeRecord) -> Value {
    json!({
        "series_id": r.series_id,
        "episode": r.episode,
        "state": r.state.map_or("", EpisodeState::as_str),
        "download_id": r.download_id,
        "local_file_id": r.local_file_id,
        "local_path": r.local_path,
        "actor": r.actor,
        "reason": r.reason,
        "updated_at": r.updated_at,
    })
}

/// One decoded call of the oracle.
enum Call {
    Load(Vec<i64>),
    Apply(Vec<Transition>),
    /// `set` (with `to` and `actor`) or one of its wrappers.
    Set {
        func: String,
        series_id: i64,
        episodes: Vec<u32>,
        to: Option<EpisodeState>,
        actor: String,
        reason: String,
        now: i64,
    },
}

fn decode(case: &Value) -> Call {
    let c = &case["call"];
    let func = c["fn"].as_str().expect("fn");
    match func {
        "load" => Call::Load(
            c["series_ids"]
                .as_array()
                .expect("series_ids")
                .iter()
                .map(i64_of)
                .collect(),
        ),
        "apply" => Call::Apply(
            c["transitions"]
                .as_array()
                .expect("transitions")
                .iter()
                .map(transition)
                .collect(),
        ),
        "set" | "request" | "unskip" | "skip" | "block" => Call::Set {
            func: func.to_owned(),
            series_id: i64_of(&c["series_id"]),
            episodes: c["episodes"]
                .as_array()
                .expect("episodes")
                .iter()
                .map(u32_of)
                .collect(),
            to: (func == "set").then(|| state_named(c["to"].as_str().expect("to"))),
            actor: c["actor"].as_str().unwrap_or_default().to_owned(),
            reason: str_of(&c["reason"]),
            now: i64_of(&c["now"]),
        },
        other => panic!("{}: unknown fn {other}", case["name"]),
    }
}

/// Runs a call; the result as the oracle writes it (`null` for `apply`).
fn run(st: &mut Store, call: &Call) -> Result<Value, Error> {
    let ts = match call {
        Call::Load(ids) => {
            let m = ledger::load(st.conn(), ids)?;
            let mut out = Vec::new();
            for (sid, eps) in &m {
                for (ep, r) in eps {
                    assert_eq!((r.series_id, r.episode), (*sid, *ep), "load keys");
                    out.push(record_json(r));
                }
            }
            return Ok(Value::Array(out));
        }
        Call::Apply(ts) => {
            ledger::apply_transitions(st, ts)?;
            return Ok(Value::Null);
        }
        Call::Set {
            func,
            series_id,
            episodes,
            to,
            actor,
            reason,
            now,
        } => match func.as_str() {
            "set" => ledger::set(
                st,
                *series_id,
                episodes,
                to.expect("set has a target"),
                actor,
                reason,
                *now,
            )?,
            "request" => ledger::request(st, *series_id, episodes, reason, *now)?,
            "unskip" => ledger::unskip(st, *series_id, episodes, reason, *now)?,
            "skip" => ledger::skip(st, *series_id, episodes, reason, *now)?,
            "block" => ledger::block(st, *series_id, episodes, reason, *now)?,
            other => unreachable!("{other}"),
        },
    };
    Ok(Value::Array(ts.iter().map(transition_json).collect()))
}

/// A mismatch between the error Rust returned and the one Go did, if any.
fn error_mismatch(name: &Value, got: &Error, want: &str) -> Option<String> {
    let text = got.to_string();
    let ok = if want.starts_with("ledger: transition not allowed: ") {
        matches!(got, Error::NotAllowed(_)) && text == want
    } else if want.starts_with("store: episode state changed: ") {
        matches!(got, Error::StaleTransition(_)) && text == want
    } else {
        // Another store error (a broken foreign key): its text is SQLite's, not compared.
        !matches!(got, Error::NotAllowed(_) | Error::StaleTransition(_))
    };
    (!ok).then(|| format!("{name}: error\n  got  {text} ({got:?})\n  want {want}"))
}

#[test]
fn allowed_matches_go() {
    let file = common::oracle(ORACLE);
    let rows = file["allowed"].as_array().expect("allowed");
    assert_eq!(rows.len(), 10 * 9 * 8, "every (from, to, actor)");
    let mut bad = Vec::new();
    for r in rows {
        let from = from_state(&r["from"]);
        let to = state_named(r["to"].as_str().expect("to"));
        let actor = r["actor"].as_str().expect("actor");
        let want = r["want"].as_bool().expect("want");
        if allowed(from, to, actor) != want {
            bad.push(format!("allowed({from:?}, {to:?}, {actor:?}) != {want}"));
        }
    }
    common::assert_none("allowed", &bad, rows.len());
}

#[test]
fn state_names_round_trip() {
    for s in EpisodeState::ALL {
        assert_eq!(EpisodeState::parse(s.as_str()), Some(s));
    }
    assert_eq!(EpisodeState::parse(""), None);
    assert_eq!(EpisodeState::parse("gone"), None);
    assert_eq!(EpisodeState::parse("On_Disk"), None);
}

/// Every case's input fits the Rust types (no negative episode, known states and calls).
#[test]
fn every_case_decodes() {
    let file = common::oracle(ORACLE);
    let cases = common::cases(&file);
    let (mut load, mut apply, mut set) = (0, 0, 0);
    for case in cases {
        match decode(case) {
            Call::Load(_) => load += 1,
            Call::Apply(_) => apply += 1,
            Call::Set { .. } => set += 1,
        }
        let _ = common::seeded(case);
    }
    assert_eq!(cases.len(), 393);
    assert_eq!((load, apply, set), (48, 109, 236));
}

#[test]
fn ledger_calls_match_go() {
    let file = common::oracle(ORACLE);
    let masked = common::masked(&file);
    let cases = common::cases(&file);
    let calls: Vec<Call> = cases.iter().map(decode).collect();
    let mut bad = Vec::new();
    for (case, call) in cases.iter().zip(&calls) {
        let mut st = common::seeded(case);
        let want_err = case["want"]["error"].as_str().unwrap_or_default();
        match run(&mut st, call) {
            Ok(got) => {
                if !want_err.is_empty() {
                    bad.push(format!(
                        "{}: got {got}, want error {want_err}",
                        case["name"]
                    ));
                } else if common::norm(&got) != common::norm(&case["want"]["result"]) {
                    bad.push(format!(
                        "{}: result\n  got  {got}\n  want {}",
                        case["name"], case["want"]["result"]
                    ));
                }
            }
            Err(e) if want_err.is_empty() => {
                bad.push(format!("{}: unexpected error {e}", case["name"]));
            }
            Err(e) => bad.extend(error_mismatch(&case["name"], &e, want_err)),
        }
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("ledger calls", &bad, cases.len());
}
