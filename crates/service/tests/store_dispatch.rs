//! Dispatch (#109, step 9), ported from mimamori v0.1.0 `internal/dispatch` (`dispatch.go`,
//! the `enqueue` of `queue.go`): every `dispatch` case of `testdata/go-oracle/store_dispatch.json`
//! must give Go's report (entries, the paused reason, ledger transitions) or Go's error, make
//! Go's client calls, leave Go's torrents and every table as Go left them; and the pure
//! sections `magnet`, `episode_range` and `overlaps` must give Go's values; `Options::read`
//! reads the settings with their defaults.
//!
//! The world of a case (store, fake engine, disk guard, options) and the comparisons are in
//! `dispatch_world/mod.rs`, with the allowed differences from Go (`GO_ONLY`).

mod common;
mod dispatch_world;

use std::sync::Arc;
use std::time::Duration;

use mimamori_service::anilist::Now;
use mimamori_service::dispatch::{self, Dispatcher, Options};
use mimamori_service::planner::Plan;
use mimamori_service::store::{self, Store};
use serde_json::{Value, json};

use dispatch_world::{World, check, check_world, entry_json, ledger_json, str_of};

#[test]
fn magnet_matches_go() {
    let file = common::oracle("store_dispatch.json");
    let rows = file["magnet"].as_array().expect("magnet");
    assert!(rows.len() >= 74, "magnet: {} rows", rows.len());
    let rows: Vec<(String, String, String)> = rows
        .iter()
        .map(|r| (str_of(&r["hash"]), str_of(&r["title"]), str_of(&r["want"])))
        .collect();
    let bad: Vec<String> = rows
        .iter()
        .filter_map(|(hash, title, want)| {
            let got = dispatch::magnet(hash, title);
            (&got != want)
                .then(|| format!("magnet({hash:?}, {title:?}):\n  got  {got}\n  want {want}"))
        })
        .collect();
    common::assert_none("magnet", &bad, rows.len());
}

#[test]
fn episode_range_matches_go() {
    let file = common::oracle("store_dispatch.json");
    let rows = file["episode_range"].as_array().expect("episode_range");
    assert!(rows.len() >= 120, "episode_range: {} rows", rows.len());
    let rows: Vec<_> = rows
        .iter()
        .map(|r| {
            let want = r["want"]
                .as_array()
                .map(|a| (dispatch_world::u32_of(&a[0]), dispatch_world::u32_of(&a[1])));
            (
                dispatch_world::pick(&r["pick"]),
                want,
                r["pick"].to_string(),
            )
        })
        .collect();
    let bad: Vec<String> = rows
        .iter()
        .filter_map(|(p, want, text)| {
            let got = match dispatch::episode_range(p) {
                (Some(a), Some(b)) => Some((a, b)),
                (None, None) => None,
                other => return Some(format!("episode_range({text}): half a range {other:?}")),
            };
            (got != *want)
                .then(|| format!("episode_range({text}):\n  got  {got:?}\n  want {want:?}"))
        })
        .collect();
    common::assert_none("episode_range", &bad, rows.len());
}

#[test]
fn dispatch_matches_go() {
    let file = common::oracle("store_dispatch.json");
    let cases = dispatch_world::cases_of(&file, "dispatch");
    assert!(cases.len() >= 835, "dispatch: {} cases", cases.len());
    let base = dispatch_world::base_dir("dispatch");
    // Every case is read and its world built before the first call.
    let worlds: Vec<(&Value, World, Plan, i64)> = cases
        .iter()
        .enumerate()
        .map(|(i, &case)| {
            let w = World::new(case, &base.join(i.to_string()));
            let mut plan = Plan::default();
            plan.picks = case["call"]["picks"]
                .as_array()
                .expect("picks")
                .iter()
                .map(dispatch_world::pick)
                .collect();
            let run_id = dispatch_world::i64_of(&case["call"]["run_id"]);
            (case, w, plan, run_id)
        })
        .collect();
    let mut bad = Vec::new();
    for (case, mut w, plan, run_id) in worlds {
        let d = Dispatcher {
            engine: &w.engine,
            guard: w.guard.as_ref(),
            opts: w.opts.clone(),
        };
        let res = d.dispatch(&mut w.st, run_id, &plan);
        let want = &case["want"];
        match res {
            Ok(rep) => {
                check(&mut bad, case, "error", &json!(""), &want["error"]);
                let got = json!({
                    "paused": rep.paused,
                    "entries": rep.entries.iter().map(|e| entry_json(e, &w.root)).collect::<Vec<_>>(),
                    "ledger": ledger_json(&rep.ledger),
                });
                check(&mut bad, case, "result", &got, &want["result"]);
            }
            Err(e) => check(
                &mut bad,
                case,
                "error",
                &json!(e.to_string()),
                &want["error"],
            ),
        }
        check_world(&mut bad, case, &w);
    }
    let _ = std::fs::remove_dir_all(&base);
    common::assert_none("dispatch", &bad, cases.len());
}

#[test]
fn overlaps_matches_go() {
    let file = common::oracle("store_dispatch.json");
    let rows = file["overlaps"].as_array().expect("overlaps");
    assert!(rows.len() >= 150, "overlaps: {} rows", rows.len());
    let rows: Vec<(Vec<u32>, Vec<u32>, bool)> = rows
        .iter()
        .map(|r| {
            (
                dispatch_world::u32s(&r["a"]),
                dispatch_world::u32s(&r["b"]),
                r["want"].as_bool().expect("want"),
            )
        })
        .collect();
    let bad: Vec<String> = rows
        .iter()
        .filter_map(|(a, b, want)| {
            let got = dispatch::overlaps(a, b);
            (got != *want).then(|| format!("overlaps({a:?}, {b:?}): got {got}, want {want}"))
        })
        .collect();
    common::assert_none("overlaps", &bad, rows.len());
}

#[test]
fn options_read_defaults_and_checks() {
    const AT: u64 = 1_792_411_201;
    let now: Now = Arc::new(|| Duration::from_secs(AT));
    let st = Store::open_in_memory().expect("open");
    let c = st.conn();
    let o = Options::read(c, now.clone()).expect("defaults");
    assert!(o.queue, "downloads.mode defaults to ask");
    assert_eq!(o.approval_expiry, dispatch::DEFAULT_APPROVAL_EXPIRY);
    assert_eq!(o.stall_timeout, dispatch::DEFAULT_STALL_TIMEOUT);
    assert_eq!(o.folder_template, dispatch::DEFAULT_FOLDER_TEMPLATE);
    assert_eq!(o.folder_template, "{title_romaji}");
    assert_eq!((o.now)(), Duration::from_secs(AT));
    let set = |key: &str, json: &str| {
        store::set_setting_raw(c, key, json, 0).expect("set");
    };
    set(dispatch::SETTING_MODE, "\"auto\"");
    set(dispatch::SETTING_STALL_TIMEOUT, "3600");
    set(dispatch::SETTING_APPROVAL_EXPIRY, "86400");
    let o = Options::read(c, now.clone()).expect("stored");
    assert!(!o.queue);
    assert_eq!((o.stall_timeout, o.approval_expiry), (3600, 86_400));
    set(dispatch::SETTING_MODE, "null");
    set(dispatch::SETTING_STALL_TIMEOUT, "null");
    let o = Options::read(c, now.clone()).expect("null is the default");
    assert!(o.queue);
    assert_eq!(o.stall_timeout, dispatch::DEFAULT_STALL_TIMEOUT);
    for (key, json, text) in [
        (
            dispatch::SETTING_MODE,
            "\"approve\"",
            "downloads.mode: must be \"ask\" or \"auto\"",
        ),
        (
            dispatch::SETTING_STALL_TIMEOUT,
            "0",
            "downloads.stall_timeout: must be more than 0 seconds",
        ),
        (
            dispatch::SETTING_APPROVAL_EXPIRY,
            "-5",
            "approval.expiry: must be more than 0 seconds",
        ),
    ] {
        set(key, json);
        match Options::read(c, now.clone()) {
            Err(store::Error::Invalid(t)) => assert_eq!(t, text, "{key} = {json}"),
            Err(e) => panic!("{key} = {json}: {e:?}, want Invalid"),
            Ok(_) => panic!("{key} = {json}: read, want Invalid"),
        }
        st.conn()
            .execute("DELETE FROM settings WHERE key = ?1", [key])
            .expect("clear");
    }
    for (key, json) in [
        (dispatch::SETTING_MODE, "5"),
        (dispatch::SETTING_STALL_TIMEOUT, "\"6h\""),
        (dispatch::SETTING_APPROVAL_EXPIRY, "1.5"),
    ] {
        set(key, json);
        assert!(
            matches!(Options::read(c, now.clone()), Err(store::Error::Json(_))),
            "{key} = {json}: want Json"
        );
        st.conn()
            .execute("DELETE FROM settings WHERE key = ?1", [key])
            .expect("clear");
    }
}
