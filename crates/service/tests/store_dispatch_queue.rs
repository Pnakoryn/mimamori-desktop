//! Grab and Approve (#109, step 9), ported from mimamori v0.1.0 `internal/dispatch/queue.go`
//! (`Grab`, `Approve`, `addNow`): every `grab` and `approve` case of
//! `testdata/go-oracle/store_dispatch.json` must give Go's entry or Go's error, make Go's client
//! calls and leave Go's torrents and every table as Go left them.
//!
//! On an error Go's entry is not compared: the desktop returns the error alone ("nothing was
//! recorded", Go's contract), and the tables and calls still are. The world of a case and the
//! allowed differences from Go (`GO_ONLY`) are in `dispatch_world/mod.rs`.

mod common;
mod dispatch_world;

use mimamori_service::dispatch::{Dispatcher, Entry, Error};
use mimamori_service::store::{Approval, ApprovalStatus, Store};
use serde_json::{Value, json};

use dispatch_world::{
    World, check, check_world, entry_json, i64_of, opt_u32, str_of, strings, u32s,
};

/// Go's `store.Approval` as the generator writes it (`odApprovalJSON`); the fields it leaves
/// out are empty.
fn approval(v: &Value) -> Approval {
    Approval {
        id: i64_of(&v["id"]),
        series_id: i64_of(&v["series_id"]),
        info_hash: str_of(&v["infohash"]),
        title: str_of(&v["title"]),
        link: str_of(&v["link"]),
        view_url: String::new(),
        source: str_of(&v["source"]),
        group: String::new(),
        size: 0,
        seeders: 0,
        batch: v["batch"].as_bool().expect("batch"),
        episodes: u32s(&v["episodes"]),
        ep_from: opt_u32(&v["ep_from"]),
        ep_to: opt_u32(&v["ep_to"]),
        reasons: strings(&v["reasons"]),
        run_id: None,
        status: ApprovalStatus::Pending,
        created_at: 0,
        expires_at: 0,
        decided_at: None,
        decided_by: String::new(),
        note: String::new(),
    }
}

/// Runs `call` on every case of `fun` and compares it with Go.
fn run(
    fun: &str,
    at_least: usize,
    call: impl Fn(&Dispatcher<'_>, &mut Store, &Value) -> Result<Entry, Error>,
) {
    let file = common::oracle("store_dispatch.json");
    let cases = dispatch_world::cases_of(&file, fun);
    assert!(cases.len() >= at_least, "{fun}: {} cases", cases.len());
    let base = dispatch_world::base_dir(fun);
    // Every case is read and its world built before the first call.
    let worlds: Vec<(&Value, World)> = cases
        .iter()
        .enumerate()
        .map(|(i, &case)| (case, World::new(case, &base.join(i.to_string()))))
        .collect();
    let mut bad = Vec::new();
    for (case, mut w) in worlds {
        let d = Dispatcher {
            engine: &w.engine,
            guard: w.guard.as_ref(),
            opts: w.opts.clone(),
        };
        let res = call(&d, &mut w.st, case);
        let want = &case["want"];
        match res {
            Ok(e) => {
                check(&mut bad, case, "error", &json!(""), &want["error"]);
                check(
                    &mut bad,
                    case,
                    "entry",
                    &entry_json(&e, &w.root),
                    &want["result"],
                );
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
    common::assert_none(fun, &bad, cases.len());
}

#[test]
fn grab_matches_go() {
    run("grab", 400, |d, st, case| {
        let p = dispatch_world::pick(&case["call"]["pick"]);
        let run_id = i64_of(&case["call"]["run_id"]);
        d.grab(st, run_id, &p)
    });
}

#[test]
fn approve_matches_go() {
    run("approve", 193, |d, st, case| {
        let a = approval(&case["call"]["approval"]);
        d.approve(st, &a)
    });
}
