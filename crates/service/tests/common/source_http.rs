//! Replays a case of `testdata/go-oracle/source_http.json` (#95, step 8) against a source
//! client, as Go's generator (`source_http_oracle_test.go`) ran it: a scripted fake server
//! (`fake_http.rs`) reached through a fixed host name, a fake clock that moves only by sleeps
//! and `advance` calls, and a fake `source::Store` that records every call. It returns every
//! difference from the case as one line each: results and error texts, requests, waits,
//! store calls and unused replies.
//!
//! - Go's default User-Agent, `mimamori/dev` (`"mimamori/" + version.Version` in a build
//!   without a version), is the desktop's `source::USER_AGENT`.
//! - An error text from Go's `encoding/xml` or `encoding/json` (it names Go types and line
//!   numbers) matches a `source::Error::Parse` with the same prefix: `nyaa: parse feed: `,
//!   `subsplease: parse feed: ` or `subsplease: schedule: `. Every other text is exact, and
//!   `subsplease: schedule: response has no schedule` is mimamori's own, so it is exact too.
//! - `pub_date` is left out of the compared JSON: it is `pub_unix` as RFC 3339.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mimamori_service::source::{self, Cancel, Error, Now, Query, Release, Sleep};
use mimamori_service::store;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::fake_http::{Reply, Request, Server};

/// Go's default User-Agent in the oracle.
pub const GO_USER_AGENT: &str = "mimamori/dev";

/// Error prefixes whose rest is Go's `encoding/xml` or `encoding/json` text.
pub const GO_LIBRARY_PREFIXES: [&str; 3] = [
    "nyaa: parse feed: ",
    "subsplease: parse feed: ",
    "subsplease: schedule: ",
];

/// mimamori's own text under a Go-library prefix: compared exactly.
pub const OWN_TEXTS: [&str; 1] = ["subsplease: schedule: response has no schedule"];

/// Reads `testdata/go-oracle/<name>`.
pub fn oracle(name: &str) -> Value {
    let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/go-oracle")
        .join(name);
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

pub fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str()
        .unwrap_or_else(|| panic!("{k} is not a string in {v}"))
}

pub fn int(v: &Value, k: &str) -> i64 {
    v[k].as_i64()
        .unwrap_or_else(|| panic!("{k} is not an integer in {v}"))
}

/// A Go `time.Duration` in nanoseconds; zero or negative is zero (the options' "default").
pub fn dur(ns: i64) -> Duration {
    u64::try_from(ns).map_or(Duration::ZERO, Duration::from_nanos)
}

/// Go's `CacheTTL`: negative disables the cache (`None`), zero is the default.
pub fn cache_ttl(ns: i64) -> Option<Duration> {
    (ns >= 0).then(|| dur(ns))
}

/// Go's `MaxRetries`: zero is the default (`None`), negative disables retries.
pub fn max_retries(n: i64) -> Option<u32> {
    match n {
        0 => None,
        n if n < 0 => Some(0),
        n => Some(u32::try_from(n).expect("max_retries")),
    }
}

/// Go's resolved `CacheTTL` and `MaxRetries` in Rust's terms.
pub fn resolved_cache_ttl(ns: i64) -> Option<Duration> {
    (ns > 0).then(|| dur(ns))
}

pub fn resolved_retries(n: i64) -> u32 {
    u32::try_from(n.max(0)).expect("max_retries")
}

/// The user agent Go sent or resolved, in the desktop's terms.
pub fn user_agent(go: &str) -> String {
    if go == GO_USER_AGENT {
        source::USER_AGENT.to_owned()
    } else {
        go.to_owned()
    }
}

/// A query of the oracle (`args` of a call, or `query` of a `search_url` row).
pub fn query(v: &Value) -> Query {
    Query {
        text: s(v, "text").to_owned(),
        category: s(v, "category").to_owned(),
        filter: int(v, "filter"),
        user: s(v, "user").to_owned(),
        season: v["season"].as_i64().unwrap_or(0),
        episode: v["episode"].as_i64().unwrap_or(0),
    }
}

/// A release in the oracle's shape, without `pub_date`.
pub fn release_json(r: &Release) -> Value {
    json!({
        "source": r.source, "info_hash": r.info_hash, "title": r.title, "link": r.link,
        "view_url": r.view_url, "category": r.category, "size": r.size, "seeders": r.seeders,
        "leechers": r.leechers, "downloads": r.downloads, "trusted": r.trusted,
        "remake": r.remake, "pub_unix": r.pub_date,
    })
}

pub fn releases_json(rs: &[Release]) -> Value {
    Value::Array(rs.iter().map(release_json).collect())
}

/// A stored release in the oracle's shape, without `pub_date`.
pub fn stored_json(r: &store::Release) -> Value {
    json!({
        "info_hash": r.info_hash, "source": r.source, "title": r.title, "link": r.link,
        "view_url": r.view_url, "size": r.size, "seeders": r.seeders, "leechers": r.leechers,
        "trusted": r.trusted, "remake": r.remake, "pub_unix": r.pub_date,
    })
}

/// A stored release of the oracle.
pub fn stored(v: &Value) -> store::Release {
    let b = |k: &str| v[k].as_bool().unwrap_or_else(|| panic!("{k} in {v}"));
    store::Release {
        info_hash: s(v, "info_hash").to_owned(),
        source: s(v, "source").to_owned(),
        title: s(v, "title").to_owned(),
        link: s(v, "link").to_owned(),
        view_url: s(v, "view_url").to_owned(),
        size: int(v, "size"),
        seeders: int(v, "seeders"),
        leechers: int(v, "leechers"),
        trusted: b("trusted"),
        remake: b("remake"),
        pub_date: v["pub_unix"].as_i64(),
        first_seen: 0,
        last_seen: 0,
    }
}

/// The value without its `pub_date` keys, at any depth.
pub fn strip(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| k.as_str() != "pub_date")
                .map(|(k, v)| (k.clone(), strip(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(strip).collect()),
        other => other.clone(),
    }
}

/// Whether a Rust error is the one Go reported (see the module comment).
pub fn same_error(got: &Error, want: &str) -> bool {
    let text = got.to_string();
    if OWN_TEXTS.contains(&want) {
        return text == want;
    }
    match GO_LIBRARY_PREFIXES.iter().find(|p| want.starts_with(*p)) {
        Some(p) => {
            matches!(got, Error::Parse(_)) && text.starts_with(p) && !OWN_TEXTS.contains(&&*text)
        }
        None => text == want,
    }
}

/// The fake clock: it starts at the case's `start_unix` and moves by positive sleeps (which
/// it records) and by `advance` calls.
pub struct Clock {
    now: Arc<Mutex<Duration>>,
    sleeps: Arc<Mutex<Vec<u64>>>,
}

impl Clock {
    pub fn new(start_unix: i64) -> Clock {
        Clock {
            now: Arc::new(Mutex::new(Duration::from_secs(
                u64::try_from(start_unix).expect("start_unix"),
            ))),
            sleeps: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn now_fn(&self) -> Now {
        let now = Arc::clone(&self.now);
        Arc::new(move || *now.lock().expect("clock"))
    }

    pub fn sleep_fn(&self) -> Sleep {
        let (now, sleeps) = (Arc::clone(&self.now), Arc::clone(&self.sleeps));
        Arc::new(move |d: Duration| {
            if !d.is_zero() {
                sleeps
                    .lock()
                    .expect("sleeps")
                    .push(u64::try_from(d.as_nanos()).expect("sleep fits u64"));
                *now.lock().expect("clock") += d;
            }
            Box::pin(async {})
        })
    }

    pub fn advance(&self, ns: i64) {
        *self.now.lock().expect("clock") += dur(ns);
    }

    pub fn sleeps(&self) -> Vec<u64> {
        self.sleeps.lock().expect("sleeps").clone()
    }
}

/// The fake store of Go's generator: a cache entry hits while it has no expiry or expires
/// after `now`; a miss and an unknown release record `store: not found`; `fail` makes every
/// call of an op fail with its text.
/// A cache entry: the value and its expiry (Unix seconds; `None` never expires).
type Entry = (Vec<u8>, Option<i64>);

pub struct FakeStore {
    cache: Mutex<HashMap<String, Entry>>,
    releases: Mutex<HashMap<String, store::Release>>,
    fail: BTreeMap<String, String>,
    calls: Mutex<Vec<Value>>,
}

impl FakeStore {
    pub fn from_seed(seed: &Value) -> FakeStore {
        let cache = seed["cache"]
            .as_array()
            .expect("cache")
            .iter()
            .map(|e| {
                (
                    s(e, "key").to_owned(),
                    (
                        s(e, "value").as_bytes().to_vec(),
                        e["expires_unix"].as_i64(),
                    ),
                )
            })
            .collect();
        let releases = seed["releases"]
            .as_array()
            .expect("releases")
            .iter()
            .map(|r| (s(r, "info_hash").to_owned(), stored(r)))
            .collect();
        let fail = seed["fail"]
            .as_object()
            .expect("fail")
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().expect("fail text").to_owned()))
            .collect();
        FakeStore {
            cache: Mutex::new(cache),
            releases: Mutex::new(releases),
            fail,
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<Value> {
        self.calls.lock().expect("calls").clone()
    }

    fn record(&self, call: Value) {
        self.calls.lock().expect("calls").push(call);
    }

    fn failure(&self, op: &str) -> Option<String> {
        self.fail.get(op).cloned()
    }
}

const NOT_FOUND: &str = "store: not found";

impl source::Store for FakeStore {
    fn cache_get(&self, key: &str, now: i64) -> Result<Option<Vec<u8>>, Error> {
        if let Some(text) = self.failure("cache_get") {
            self.record(json!({"op": "cache_get", "key": key, "now_unix": now, "hit": false, "error": text}));
            return Err(Error::Store(text));
        }
        let hit = self
            .cache
            .lock()
            .expect("cache")
            .get(key)
            .filter(|(_, exp)| exp.is_none_or(|e| e > now))
            .map(|(v, _)| v.clone());
        let error = if hit.is_some() { "" } else { NOT_FOUND };
        self.record(json!({"op": "cache_get", "key": key, "now_unix": now, "hit": hit.is_some(), "error": error}));
        Ok(hit)
    }

    fn cache_set(&self, key: &str, value: &[u8], ttl: Duration, now: i64) -> Result<(), Error> {
        let sum = Sha256::digest(value)
            .iter()
            .fold(String::new(), |mut out, b| {
                let _ = write!(out, "{b:02x}");
                out
            });
        let failure = self.failure("cache_set");
        self.record(json!({
            "op": "cache_set", "key": key, "ttl_ns": u64::try_from(ttl.as_nanos()).expect("ttl"),
            "now_unix": now, "value_len": value.len(), "value_sha256": sum,
            "error": failure.clone().unwrap_or_default(),
        }));
        if let Some(text) = failure {
            return Err(Error::Store(text));
        }
        let expires =
            (!ttl.is_zero()).then(|| now + i64::try_from(ttl.as_secs()).expect("ttl seconds"));
        self.cache
            .lock()
            .expect("cache")
            .insert(key.to_owned(), (value.to_vec(), expires));
        Ok(())
    }

    fn get_release(&self, info_hash: &str) -> Result<Option<store::Release>, Error> {
        if let Some(text) = self.failure("get_release") {
            self.record(
                json!({"op": "get_release", "info_hash": info_hash, "found": false, "error": text}),
            );
            return Err(Error::Store(text));
        }
        let got = self
            .releases
            .lock()
            .expect("releases")
            .get(info_hash)
            .cloned();
        let error = if got.is_some() { "" } else { NOT_FOUND };
        self.record(json!({"op": "get_release", "info_hash": info_hash, "found": got.is_some(), "error": error}));
        Ok(got)
    }

    fn upsert_release(&self, r: &store::Release, now: i64) -> Result<(), Error> {
        let failure = self.failure("upsert_release");
        self.record(json!({
            "op": "upsert_release", "release": stored_json(r), "now_unix": now,
            "error": failure.clone().unwrap_or_default(),
        }));
        if let Some(text) = failure {
            return Err(Error::Store(text));
        }
        self.releases
            .lock()
            .expect("releases")
            .insert(r.info_hash.clone(), r.clone());
        Ok(())
    }
}

/// What a client is built from: the fake clock, the fake store (when the case has one), the
/// cancel flag the runner sets for a cancelled call, and an HTTP client that sends the
/// case's host to the fake server.
pub struct Env {
    pub now: Now,
    pub sleep: Sleep,
    pub store: Option<Arc<dyn source::Store>>,
    pub cancel: Cancel,
    pub http: reqwest::Client,
}

/// One call of a case.
pub enum Call {
    Search(Query),
    Schedule,
}

/// A call's result in the oracle's shape (`releases_json`, or the schedule entries).
pub type Outcome<'a> = Pin<Box<dyn Future<Output = Result<Value, Error>> + 'a>>;

/// A case in progress: start it, build the client from `env()`, then `finish` it.
pub struct Run<'a> {
    case: &'a Value,
    name: &'a str,
    server: Server,
    script_len: usize,
    clock: Clock,
    store: Option<Arc<FakeStore>>,
    cancel: Cancel,
    http: reqwest::Client,
}

impl<'a> Run<'a> {
    /// Starts the fake server with the case's replies; `host` (`nyaa.test`,
    /// `subsplease.test`) resolves to it.
    pub fn start(case: &'a Value, host: &str) -> Run<'a> {
        let name = s(case, "case");
        let replies: Vec<Reply> = serde_json::from_value(case["replies"].clone())
            .unwrap_or_else(|e| panic!("{name}: replies: {e}"));
        let script_len = replies.len();
        let server = Server::start(replies);
        // The fake server is reached by resolving the host; an environment proxy would not.
        let http = source::http_client()
            .no_proxy()
            .resolve(host, server.addr())
            .build()
            .expect("HTTP client");
        let store =
            (!case["store"].is_null()).then(|| Arc::new(FakeStore::from_seed(&case["store"])));
        Run {
            case,
            name,
            server,
            script_len,
            clock: Clock::new(int(case, "start_unix")),
            store,
            cancel: Cancel::new(),
            http,
        }
    }

    pub fn name(&self) -> &str {
        self.name
    }

    pub fn env(&self) -> Env {
        Env {
            now: self.clock.now_fn(),
            sleep: self.clock.sleep_fn(),
            store: self
                .store
                .as_ref()
                .map(|s| Arc::clone(s) as Arc<dyn source::Store>),
            cancel: self.cancel.clone(),
            http: self.http.clone(),
        }
    }

    /// Runs the case's calls through `call` and returns every difference from Go.
    /// `sleeps` replaces the case's waits where the test names an intended difference.
    pub async fn finish<'c>(
        self,
        call: impl Fn(Call) -> Outcome<'c>,
        sleeps: Option<&[u64]>,
    ) -> Vec<String> {
        let (c, name) = (self.case, self.name);
        let mut bad = Vec::new();
        let results = c["results"].as_array().expect("results");
        let mut k = 0;
        for step in c["calls"].as_array().expect("calls") {
            let op = s(step, "op");
            let what = match op {
                "advance" => {
                    self.clock.advance(int(step, "ns"));
                    continue;
                }
                "search" => Call::Search(query(&step["args"])),
                "schedule" => Call::Schedule,
                other => panic!("{name}: unknown op {other}"),
            };
            if step["cancelled"].as_bool() == Some(true) {
                self.cancel.cancel();
            }
            let got = call(what).await;
            self.cancel.reset();
            let want = &results[k];
            let want_err = s(want, "error");
            match got {
                Ok(v) if want_err.is_empty() => {
                    if strip(&v) != strip(&want["result"]) {
                        bad.push(format!(
                            "{name}: call {k} result\n  got  {v}\n  want {}",
                            strip(&want["result"])
                        ));
                    }
                }
                Ok(v) => bad.push(format!("{name}: call {k} got {v}, want error {want_err:?}")),
                Err(e) if want_err.is_empty() => {
                    bad.push(format!("{name}: call {k} unexpected error {e:?} ({e})"));
                }
                Err(e) => {
                    if !same_error(&e, want_err) {
                        bad.push(format!(
                            "{name}: call {k} error {e:?} ({e}), want {want_err:?}"
                        ));
                    }
                }
            }
            k += 1;
        }
        assert_eq!(k, results.len(), "{name}: calls and results");

        // finish joins the server thread: off the runtime, so that the client's connection
        // tasks can still run and close a connection whose body it stopped reading.
        let (server, script_len) = (self.server, self.script_len);
        let (requests, unused) = tokio::task::spawn_blocking(move || server.finish(script_len))
            .await
            .expect("fake server");
        let mut want_requests: Vec<Request> = serde_json::from_value(c["requests"].clone())
            .unwrap_or_else(|e| panic!("{name}: requests: {e}"));
        for r in &mut want_requests {
            if let Some(ua) = r.headers.get_mut("User-Agent") {
                *ua = user_agent(ua);
            }
        }
        if requests != want_requests {
            bad.push(format!(
                "{name}: requests\n  got  {requests:?}\n  want {want_requests:?}"
            ));
        }
        let want_unused = usize::try_from(int(c, "unused_replies")).expect("unused_replies");
        if unused != want_unused {
            bad.push(format!(
                "{name}: {unused} unused replies, want {want_unused}"
            ));
        }

        let want_sleeps: Vec<u64> = match sleeps {
            Some(s) => s.to_vec(),
            None => serde_json::from_value(c["sleeps_ns"].clone()).expect("sleeps_ns"),
        };
        if self.clock.sleeps() != want_sleeps {
            bad.push(format!(
                "{name}: waits {:?}, want {want_sleeps:?}",
                self.clock.sleeps()
            ));
        }

        let got_calls = Value::Array(self.store.as_ref().map_or_else(Vec::new, |s| s.calls()));
        let want_calls = strip(&c["store_calls"]);
        if strip(&got_calls) != want_calls {
            bad.push(format!(
                "{name}: store calls\n  got  {got_calls}\n  want {want_calls}"
            ));
        }
        bad
    }
}

/// Fails with every mismatch, one per line (the first 40).
pub fn assert_none(what: &str, bad: &[String], checked: usize) {
    assert!(
        bad.is_empty(),
        "{what}: {} mismatches in {checked} cases:\n{}",
        bad.len(),
        bad.iter().take(40).cloned().collect::<Vec<_>>().join("\n")
    );
}
