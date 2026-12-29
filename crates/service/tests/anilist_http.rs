//! The `AniList` client, ported from mimamori v0.1.0 (`internal/anilist`: `client.go`,
//! `limiter.go`, `viewer.go`, `list.go`, `listprovider.go`, `metadataprovider.go`,
//! `season.go`, `write.go`). Every case of `testdata/go-oracle/anilist_http.json` replays a
//! script of replies from a fake server; the Rust client must send the same requests, ask
//! for the same waits and give the same results and error texts as Go did.
//!
//! - Requests are compared field by field: method, path, the `Authorization`,
//!   `Content-Type` and `Accept` headers, the query text exactly (it is a constant copied from
//!   Go; normalising whitespace would need a GraphQL tokenizer to be safe, and an exact copy
//!   costs nothing), and the variables as JSON values (`null` when there are none).
//! - Waits are the durations the client hands its sleep, zero ones left out; the fake clock
//!   starts at the case's `start_unix` and each sleep moves it on.
//! - Results are compared after reading Go's JSON into the Rust types.
//!
//! Intended differences from Go, and only these (`GO_ONLY`): the desktop keeps a bare token
//! in its own secrets file, so the two cases with an `OAuth` JSON record as the token are
//! skipped. The desktop has one client: `lookup`, `search` and `season` never send the token
//! (Go's metadata adapter has none); the list calls fail without one before any request.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mimamori_core::anilist as core_anilist;
use mimamori_core::metadata::{self, ExternalId};
use mimamori_service::anilist::{Client, Date, EntryUpdate, Now, Options, Sleep};
use serde_json::Value;

#[path = "common/fake_http.rs"]
mod fake_http;

use fake_http::{Reply, Request, Server};

/// Cases whose token only Go's `OAuth`-record handling reads.
const GO_ONLY: [&str; 2] = [
    "account: token is an OAuth record",
    "account: unreadable OAuth record",
];

fn oracle() -> Vec<Value> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/go-oracle/anilist_http.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let cases: Vec<Value> = serde_json::from_str(&s).expect("anilist_http.json");
    assert!(
        cases.len() >= 108,
        "{} cases, want at least 108",
        cases.len()
    );
    cases
}

fn from<T: serde::de::DeserializeOwned>(v: &Value, what: &str) -> T {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{what} {v}: {e}"))
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str()
        .unwrap_or_else(|| panic!("{k} is not a string in {v}"))
}

/// The date part of an RFC 3339 time the generator wrote at noon UTC (Go sends the local
/// date; the generator ran with `TZ=UTC`).
fn date(v: &Value) -> Option<Date> {
    let t = v.as_str()?;
    let n = |r: std::ops::Range<usize>| t[r].parse::<i64>().expect("date digits");
    Some(Date {
        year: n(0..4),
        month: n(5..7),
        day: n(8..10),
    })
}

/// The fake clock and sleep: each sleep is recorded (zero ones left out) and moves the clock.
fn clock(start_unix: u64) -> (Now, Sleep, Arc<Mutex<Vec<u64>>>) {
    let now = Arc::new(Mutex::new(Duration::from_secs(start_unix)));
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let read = Arc::clone(&now);
    let now_fn: Now = Arc::new(move || *read.lock().expect("clock"));
    let (advance, log) = (Arc::clone(&now), Arc::clone(&sleeps));
    let sleep_fn: Sleep = Arc::new(move |d: Duration| {
        if !d.is_zero() {
            log.lock()
                .expect("sleeps")
                .push(u64::try_from(d.as_nanos()).expect("sleep fits u64"));
            *advance.lock().expect("clock") += d;
        }
        Box::pin(async {})
    });
    (now_fn, sleep_fn, sleeps)
}

/// Whether a successful Rust result equals Go's; false when Go failed (the error texts then
/// differ, and that assert names the case).
fn check<T: serde::de::DeserializeOwned + PartialEq>(got: &T, want: &Value, c: &str) -> bool {
    s(want, "error").is_empty() && *got == from::<T>(&want["result"], c)
}

/// Runs one call and returns its result (in the oracle's terms) and error text.
async fn run(client: &Client, call: &Value, want: &Value, c: &str) -> (bool, String) {
    let a = &call["args"];
    let op = s(call, "op");
    let (same, err) = match op {
        "do" => match client.query(s(a, "query"), a.get("variables")).await {
            Ok(v) => (check(&v, want, c), String::new()),
            Err(e) => (true, e.to_string()),
        },
        "rate_limit" => {
            let r = &want["result"];
            let w = if r["known"].as_bool().expect("known") {
                r["remaining"].as_i64()
            } else {
                None
            };
            (client.rate_limit() == w, String::new())
        }
        "viewer" => match client.viewer().await {
            Ok(u) => (check(&u, want, c), String::new()),
            Err(e) => (true, e.to_string()),
        },
        "media_by_ids" => {
            let ids: Vec<i64> = from(&a["ids"], c);
            match client.media_by_ids(&ids).await {
                Ok(ms) => {
                    let got: Vec<metadata::Media> = ms.iter().map(core_anilist::to_media).collect();
                    (check(&got, want, c), String::new())
                }
                Err(e) => (true, e.to_string()),
            }
        }
        "account" => match client.account().await {
            Ok(acc) => (check(&acc, want, c), String::new()),
            Err(e) => (true, e.to_string()),
        },
        "list" => match client.list(&from::<Vec<String>>(&a["statuses"], c)).await {
            Ok(es) => (check(&es, want, c), String::new()),
            Err(e) => (true, e.to_string()),
        },
        "lookup" => match client.lookup(&from::<Vec<ExternalId>>(&a["ids"], c)).await {
            Ok(ms) => (check(&ms, want, c), String::new()),
            Err(e) => (true, e.to_string()),
        },
        "search" => match client.search(s(a, "query")).await {
            Ok(ms) => (check(&ms, want, c), String::new()),
            Err(e) => (true, e.to_string()),
        },
        "season" => {
            let year = a["year"].as_i64().expect("year");
            match client.season(s(a, "season"), year).await {
                Ok(es) => (check(&es, want, c), String::new()),
                Err(e) => (true, e.to_string()),
            }
        }
        "save_entry" => {
            let u = EntryUpdate {
                status: s(a, "status").to_owned(),
                progress: a["progress"].as_i64(),
                score: a["score"].as_f64(),
                started_at: date(&a["started_at"]),
                completed_at: date(&a["completed_at"]),
            };
            match client.save_entry(&from(&a["id"], c), &u).await {
                Ok(e) => (check(&e, want, c), String::new()),
                Err(e) => (true, e.to_string()),
            }
        }
        "delete_entry" => match client.delete_entry(&from(&a["id"], c)).await {
            Ok(()) => (true, String::new()),
            Err(e) => (true, e.to_string()),
        },
        "set_progress" => {
            let progress = a["progress"].as_i64().expect("progress");
            match client
                .set_progress(&from(&a["id"], c), progress, s(a, "status"))
                .await
            {
                Ok(()) => (true, String::new()),
                Err(e) => (true, e.to_string()),
            }
        }
        other => panic!("{c}: unknown op {other}"),
    };
    (same, err)
}

#[tokio::test(flavor = "current_thread")]
async fn exchanges() {
    for case in oracle() {
        let c = s(&case, "case");
        if GO_ONLY.contains(&c) {
            continue;
        }
        let replies: Vec<Reply> = from(&case["replies"], c);
        let script_len = replies.len();
        let server = Server::start(replies);
        let (now, sleep, sleeps) = clock(case["start_unix"].as_u64().expect("start_unix"));
        let token = s(&case, "token");
        let client = Client::new(Options {
            url: server.url().to_owned(),
            token: (!token.is_empty()).then(|| token.to_owned()),
            now,
            sleep,
        });
        let calls = case["calls"].as_array().expect("calls");
        let results = case["results"].as_array().expect("results");
        assert_eq!(calls.len(), results.len(), "{c}: calls and results");
        for (i, (call, want)) in calls.iter().zip(results).enumerate() {
            let (same, err) = run(&client, call, want, c).await;
            assert_eq!(err, s(want, "error"), "{c}: call {i} error");
            assert!(same, "{c}: call {i} result, want {}", want["result"]);
        }
        let (requests, unused) = server.finish(script_len);
        let want: Vec<Request> = from(&case["requests"], c);
        assert_eq!(requests.len(), want.len(), "{c}: request count");
        for (i, (got, want)) in requests.iter().zip(&want).enumerate() {
            assert_eq!(got, want, "{c}: request {i}");
        }
        let want_sleeps: Vec<u64> = from(&case["sleeps_ns"], c);
        assert_eq!(*sleeps.lock().expect("sleeps"), want_sleeps, "{c}: waits");
        assert_eq!(
            unused,
            usize::try_from(case["unused_replies"].as_u64().expect("unused")).expect("usize"),
            "{c}: unused replies"
        );
    }
}
