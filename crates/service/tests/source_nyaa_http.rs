//! nyaa.si over HTTP (#95, step 8), ported from mimamori v0.1.0 `internal/source/nyaa`
//! (`Search`: the cache, the rate limiter, retries and backoff, protection pages, persisting
//! to the store). Every nyaa case of `testdata/go-oracle/source_http.json` replays its
//! script (`common/source_http.rs` runs it): the client must send the same requests, ask for
//! the same waits, make the same store calls and give the same results and error texts as
//! Go did. A cancelled call is one whose `Cancel` is set before the call.
//!
//! Intended differences from Go, and only these (`GO_ONLY_SLEEPS`, pinned to the Rust
//! waits): a `Retry-After` second count past Go's `Duration` range wraps in Go; Rust keeps
//! the seconds, so the backoff is the two-minute cap at once.

#[path = "common/fake_http.rs"]
mod fake_http;
#[path = "common/source_http.rs"]
mod source_http;

use mimamori_service::source::nyaa::{self, Client, Options};
use mimamori_service::source::{Query, Source as _};
use serde_json::Value;
use source_http::{
    Call, Env, Run, assert_none, cache_ttl, dur, int, max_retries, oracle, releases_json, s, strip,
};

/// The nyaa cases of `source_http.json`.
const CASES: usize = 67;

/// Cases whose waits differ from Go's on purpose, with the Rust waits.
const GO_ONLY_SLEEPS: [(&str, &[u64]); 1] = [(
    "nyaa: Retry-After that overflows a Duration",
    &[120_000_000_000, 120_000_000_000],
)];

fn options(case: &Value, env: Env) -> Options {
    let o = &case["options"];
    Options {
        base_url: s(o, "base_url").to_owned(),
        min_interval: dur(int(o, "min_interval_ns")),
        cache_ttl: cache_ttl(int(o, "cache_ttl_ns")),
        max_retries: max_retries(int(o, "max_retries")),
        backoff: dur(int(o, "backoff_ns")),
        user_agent: s(o, "user_agent").to_owned(),
        http: Some(env.http),
        store: env.store,
        now: env.now,
        sleep: env.sleep,
        cancel: env.cancel,
    }
}

fn cases(file: &Value) -> Vec<&Value> {
    file.as_array()
        .expect("cases")
        .iter()
        .filter(|c| s(c, "source") == "nyaa")
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn exchanges_match_go() {
    let file = oracle("source_http.json");
    let cases = cases(&file);
    assert_eq!(cases.len(), CASES, "nyaa cases");
    for (name, _) in GO_ONLY_SLEEPS {
        assert!(
            cases.iter().any(|c| s(c, "case") == name),
            "GO_ONLY_SLEEPS names a missing case: {name}"
        );
    }
    let mut bad = Vec::new();
    for case in &cases {
        let run = Run::start(case, "nyaa.test");
        let name = run.name().to_owned();
        let client =
            Client::new(options(case, run.env())).unwrap_or_else(|e| panic!("{name}: {e}"));
        let sleeps = GO_ONLY_SLEEPS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| *s);
        let client = &client;
        bad.extend(
            run.finish(
                |call| {
                    Box::pin(async move {
                        match call {
                            Call::Search(q) => client.search(&q).await.map(|r| releases_json(&r)),
                            Call::Schedule => panic!("nyaa has no schedule"),
                        }
                    })
                },
                sleeps,
            )
            .await,
        );
    }
    assert_none("nyaa over HTTP", &bad, cases.len());
}

/// `nyaa::Service` is the blocking `Source` the planner calls: the same search, its name and
/// its capabilities.
#[test]
fn service_is_a_source() {
    let file = oracle("source_http.json");
    let case = cases(&file)
        .into_iter()
        .find(|c| s(c, "case") == "nyaa contract: results")
        .expect("the contract case");
    let run = Run::start(case, "nyaa.test");
    let client = Client::new(options(case, run.env())).expect("client");
    let svc = nyaa::Service::new(client.clone()).expect("runtime");
    assert_eq!(svc.name(), "nyaa");
    assert_eq!(svc.capabilities(), client.capabilities());
    let call = &case["calls"][0]["args"];
    let q = Query {
        text: s(call, "text").to_owned(),
        category: s(call, "category").to_owned(),
        filter: int(call, "filter"),
        user: s(call, "user").to_owned(),
        ..Query::default()
    };
    let got = svc.search(&q).expect("search");
    assert_eq!(
        releases_json(&got),
        strip(&case["results"][0]["result"]),
        "the service's releases"
    );
}
