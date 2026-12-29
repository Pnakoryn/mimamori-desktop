//! Track (#109, step 9), ported from mimamori v0.1.0 `internal/dispatch/track.go` (`Track`,
//! `update`, `sameRow`) and `lockGroup` of `dispatch.go`: every `track` case of
//! `testdata/go-oracle/store_dispatch.json` must give Go's report (adopted, completed, stalled,
//! failed, vanished, errors, ledger transitions) or Go's error, rescan the series Go rescanned,
//! make Go's client calls, leave Go's torrents and every table as Go left them; and `go_minutes`
//! must print Go's `Duration.Round(time.Minute).String()`.
//!
//! The rescanner is a fake that records the series it is asked for and fails with the case's
//! `rescan_error` when that is set (the generator's `odScanner`). The world of a case and the
//! allowed differences from Go (`GO_ONLY`) are in `dispatch_world/mod.rs`.

mod common;
mod dispatch_world;

use mimamori_service::dispatch::{self, Dispatcher, Rescanner};
use mimamori_service::store::{self, Store};
use serde_json::{Value, json};

use dispatch_world::{World, check, check_world, ledger_json, str_of};

/// Records the series it rescans; fails every rescan with `err` when it is not empty.
struct FakeRescanner {
    err: String,
    scanned: Vec<i64>,
}

impl Rescanner for FakeRescanner {
    fn scan_series(&mut self, _st: &mut Store, series_id: i64) -> Result<(), store::Error> {
        if !self.err.is_empty() {
            return Err(store::Error::Other(self.err.clone()));
        }
        self.scanned.push(series_id);
        Ok(())
    }
}

#[test]
fn go_minutes_prints_go_durations() {
    for (secs, want) in [
        (0, "0s"),
        (29, "0s"),
        (30, "1m0s"),
        (89, "1m0s"),
        (90, "2m0s"),
        (300, "5m0s"),
        (3_599, "1h0m0s"),
        (3_661, "1h1m0s"),
        (21_600, "6h0m0s"),
        (21_629, "6h0m0s"),
        (36_180, "10h3m0s"),
        (691_200, "192h0m0s"),
    ] {
        assert_eq!(dispatch::go_minutes(secs), want, "go_minutes({secs})");
    }
}

#[test]
fn track_matches_go() {
    let file = common::oracle("store_dispatch.json");
    let cases = dispatch_world::cases_of(&file, "track");
    assert!(cases.len() >= 612, "track: {} cases", cases.len());
    let base = dispatch_world::base_dir("track");
    // Every case is read and its world built before the first call.
    let worlds: Vec<(&Value, World, FakeRescanner)> = cases
        .iter()
        .enumerate()
        .map(|(i, &case)| {
            let w = World::new(case, &base.join(i.to_string()));
            let r = FakeRescanner {
                err: str_of(&case["call"]["rescan_error"]),
                scanned: Vec::new(),
            };
            (case, w, r)
        })
        .collect();
    let mut bad = Vec::new();
    for (case, mut w, mut rescan) in worlds {
        let d = Dispatcher {
            engine: &w.engine,
            guard: w.guard.as_ref(),
            opts: w.opts.clone(),
        };
        let res = d.track(&mut w.st, Some(&mut rescan));
        let want = &case["want"];
        match res {
            Ok(rep) => {
                check(&mut bad, case, "error", &json!(""), &want["error"]);
                let got = json!({
                    "adopted": rep.adopted, "completed": rep.completed, "stalled": rep.stalled,
                    "failed": rep.failed, "vanished": rep.vanished, "errors": rep.errors,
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
        check(
            &mut bad,
            case,
            "rescanned",
            &json!(rescan.scanned),
            &want["rescanned"],
        );
        check_world(&mut bad, case, &w);
    }
    let _ = std::fs::remove_dir_all(&base);
    common::assert_none("track", &bad, cases.len());
}
