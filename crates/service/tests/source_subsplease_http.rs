//! `SubsPlease` over HTTP (#95, step 8), ported from mimamori v0.1.0
//! `internal/source/subsplease` (`Search` of the latest feed and `Schedule`: the caches, the
//! rate limiter the two share, retries and backoff, protection pages, keeping another
//! source's stored row). Every `SubsPlease` case of `testdata/go-oracle/source_http.json`
//! replays its script (`common/source_http.rs` runs it): the client must send the same
//! requests, ask for the same waits, make the same store calls and give the same results and
//! error texts as Go did. A cancelled call is one whose `Cancel` is set before the call.
//! There are no intended differences from Go.

#[path = "common/fake_http.rs"]
mod fake_http;
#[path = "common/source_http.rs"]
mod source_http;

use mimamori_service::source::subsplease::{self, Client, Options, ScheduleEntry};
use mimamori_service::source::{Query, Source as _};
use serde_json::{Value, json};
use source_http::{
    Call, Env, Run, assert_none, cache_ttl, dur, int, max_retries, oracle, releases_json, s, strip,
};

/// The `SubsPlease` cases of `source_http.json`.
const CASES: usize = 44;

/// A string option that Go leaves out when it is empty.
fn opt<'a>(o: &'a Value, k: &str) -> &'a str {
    o.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn options(case: &Value, env: Env) -> Options {
    let o = &case["options"];
    Options {
        base_url: s(o, "base_url").to_owned(),
        resolution: opt(o, "resolution").to_owned(),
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

fn schedule_json(es: &[ScheduleEntry]) -> Value {
    Value::Array(
        es.iter()
            .map(
                |e| json!({"title": e.title, "page": e.page, "weekday": e.weekday, "time": e.time}),
            )
            .collect(),
    )
}

fn cases(file: &Value) -> Vec<&Value> {
    file.as_array()
        .expect("cases")
        .iter()
        .filter(|c| s(c, "source") == "subsplease")
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn exchanges_match_go() {
    let file = oracle("source_http.json");
    let cases = cases(&file);
    assert_eq!(cases.len(), CASES, "SubsPlease cases");
    let mut bad = Vec::new();
    for case in &cases {
        let run = Run::start(case, "subsplease.test");
        let name = run.name().to_owned();
        let client =
            Client::new(options(case, run.env())).unwrap_or_else(|e| panic!("{name}: {e}"));
        let client = &client;
        bad.extend(
            run.finish(
                |call| {
                    Box::pin(async move {
                        match call {
                            Call::Search(q) => client.search(&q).await.map(|r| releases_json(&r)),
                            Call::Schedule => client.schedule().await.map(|e| schedule_json(&e)),
                        }
                    })
                },
                None,
            )
            .await,
        );
    }
    assert_none("SubsPlease over HTTP", &bad, cases.len());
}

/// `subsplease::Service` is the blocking `Source` the planner calls, with the schedule.
#[test]
fn service_is_a_source() {
    let file = oracle("source_http.json");
    let all = cases(&file);
    let find = |name: &str| {
        *all.iter()
            .find(|c| s(c, "case") == name)
            .unwrap_or_else(|| panic!("case {name}"))
    };

    let case = find("subsplease contract: results (latest feed)");
    let run = Run::start(case, "subsplease.test");
    let client = Client::new(options(case, run.env())).expect("client");
    let svc = subsplease::Service::new(client.clone()).expect("runtime");
    assert_eq!(svc.name(), "subsplease");
    assert_eq!(svc.capabilities(), client.capabilities());
    let got = svc.search(&Query::default()).expect("search");
    assert_eq!(
        releases_json(&got),
        strip(&case["results"][0]["result"]),
        "the service's releases"
    );

    let case = find("schedule: no store");
    let run = Run::start(case, "subsplease.test");
    let svc = subsplease::Service::new(Client::new(options(case, run.env())).expect("client"))
        .expect("runtime");
    let got = svc.schedule().expect("schedule");
    assert_eq!(
        schedule_json(&got),
        case["results"][0]["result"],
        "the service's schedule"
    );
}
