//! Manual search (#95, step 8), ported from mimamori v0.1.0 `internal/planner` `manual.go`
//! (`Search`, `Judge`, `SelectHits`, `ManualPick`, the `StoredSearch` JSON) and `internal/manual`
//! (`Service.Search` and `Last` with the `kv_cache` entry `manual:search:<id>`, and the hit
//! filter of `Grabber.Plan`: `wantsAny`, `plannedOf`, `selected`). Every case of
//! `testdata/go-oracle/store_manual.json` must give Go's result or error, send the fake source
//! Go's queries and leave every table as Go left it.
//!
//! By `call.fn`:
//! - `search`, `judge`, `select_hits`: a `Planner` built from the seed as the generator builds
//!   it: recognition without relations and `Editor::reload`, `rules::load` with
//!   `call.preferences`, no `rules::seed`. `judge` also checks `manual_pick` of every hit.
//! - `stored_json`: `StoredSearch::to_json` writes Go's bytes, and `from_json` reads them back.
//! - `service_search`, `service_last`: a `ManualService` with the desktop's options
//!   (`Options::default()`), no relations (Go's service had none) and `call.config.preferences`.
//! - `plan_filter`: `Grabber.Plan` up to the preview, composed here as the generator does from
//!   `ManualService::{last, search, selected}`, `wants_any` and `planned_of`.
//!
//! Intended differences from Go (`GO_ONLY`), and only these:
//! - The desktop has no fallback source (#95): the 45 cases whose fallback
//!   (`call.sources[1]`, another name than the primary's) received a query are skipped.
//! - Go reads the clock; Rust takes `Options::now`, pinned to `call.now`.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::planner::TempDb;
use common::source_fake::{num, query_json, release, release_json};
use mimamori_core::library::format_ranges;
use mimamori_core::planner::DownloadState;
use mimamori_core::recognition::{self, Match};
use mimamori_core::release::{Episodes, Info};
use mimamori_core::rules::{self, Preferences, Verdict};
use mimamori_service::manual::{self, ManualService, planned_of, wants_any};
use mimamori_service::planner::manual::{Hit, ManualResult, StoredSearch, manual_pick};
use mimamori_service::planner::{Options, Pick, Planner, Purpose, QueryLog};
use mimamori_service::recognition::Editor;
use mimamori_service::source::{Capabilities, Error as SourceError, Query, Release, Source};
use mimamori_service::store::{self, Store};
use serde_json::{Map, Value, json};

const GO_ONLY: [&str; 2] = [
    "no fallback source (#95): cases whose fallback source received a query are skipped",
    "the clock is Options::now, pinned to call.now",
];

/// The functions of the file, with their number of cases (the skipped ones included).
const CALLS: [(&str, usize); 7] = [
    ("search", 60),
    ("judge", 72),
    ("select_hits", 205),
    ("stored_json", 45),
    ("service_search", 204),
    ("service_last", 66),
    ("plan_filter", 106),
];

/// Go's `ErrNotGrabbable` (the grab's error; `Grabber.Plan` returns it for a named release).
const NOT_GRABBABLE: &str = "manual: the release is not identified as this series, or its \
                             episodes are unknown; pin it to the series first";

fn fn_of(case: &Value) -> &str {
    case["call"]["fn"].as_str().expect("fn")
}

fn text(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(text)
        .collect()
}

fn u32s(v: &Value) -> Vec<u32> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(num)
        .collect()
}

/// A list that Go writes as null when it is nil.
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// The case's fallback source (`call.sources[1]`, not named as the primary) received a query.
fn fallback_asked(case: &Value) -> bool {
    let srcs = list(&case["call"]["sources"]);
    srcs.len() > 1
        && srcs[0]["name"] != srcs[1]["name"]
        && !list(&case["want"]["source_calls"][text(&srcs[1]["name"])]).is_empty()
}

fn clock(now: i64) -> mimamori_service::anilist::Now {
    let secs = u64::try_from(now).expect("now");
    Arc::new(move || Duration::from_secs(secs))
}

fn prefs(v: &Value) -> Preferences {
    Preferences {
        groups: strings(&v["groups"]),
        resolution: strings(&v["resolution"]),
    }
}

// ---- the fake source ----

/// A source of `store_manual.json` (`mmSource`): it records every query, fails with
/// `errors[text]` (Go's `ErrBlocked` text as `Error::Blocked`), else answers `answers[text]`
/// or, for a text not there, `any`. Before answering it stores every release it returns as
/// it is (source name, hash case, empty hash) at `now`, through its own connection.
struct Fake {
    name: String,
    answers: BTreeMap<String, Vec<Release>>,
    any: Vec<Release>,
    errors: BTreeMap<String, String>,
    store: Option<Mutex<Store>>,
    now: i64,
    calls: Mutex<Vec<Query>>,
}

impl Fake {
    fn new(v: &Value, db: &Path, now: i64) -> Fake {
        let rels = |a: &Value| list(a).iter().map(release).collect::<Vec<_>>();
        Fake {
            name: text(&v["name"]),
            answers: v["answers"]
                .as_object()
                .expect("answers")
                .iter()
                .map(|(k, a)| (k.clone(), rels(a)))
                .collect(),
            any: rels(&v["any"]),
            errors: v["errors"]
                .as_object()
                .expect("errors")
                .iter()
                .map(|(k, e)| (k.clone(), text(e)))
                .collect(),
            store: Some(Mutex::new(
                Store::open(db).expect("open the fake's connection"),
            )),
            now,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// A source that is never asked (the planner needs one).
    fn idle() -> Fake {
        Fake {
            name: "idle".into(),
            answers: BTreeMap::new(),
            any: Vec::new(),
            errors: BTreeMap::new(),
            store: None,
            now: 0,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<Query> {
        self.calls.lock().expect("calls").clone()
    }
}

impl Source for Fake {
    fn name(&self) -> &str {
        &self.name
    }

    fn search(&self, q: &Query) -> Result<Vec<Release>, SourceError> {
        self.calls.lock().expect("calls").push(q.clone());
        if let Some(msg) = self.errors.get(&q.text) {
            return Err(if *msg == SourceError::Blocked.to_string() {
                SourceError::Blocked
            } else {
                SourceError::Http(msg.clone())
            });
        }
        let rels = self.answers.get(&q.text).unwrap_or(&self.any).clone();
        if let Some(st) = &self.store {
            let st = st.lock().expect("store");
            for r in &rels {
                store::upsert_release(st.conn(), &r.to_stored(), self.now)
                    .map_err(|e| SourceError::Store(e.to_string()))?;
            }
        }
        Ok(rels)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
}

// ---- the oracle's shapes ----

fn rel_out(r: &Release) -> Value {
    let mut v = release_json(r);
    let o = v.as_object_mut().expect("release");
    let hash = o.remove("infohash").expect("infohash");
    o.insert("info_hash".into(), hash);
    v
}

fn query_out(q: &Query) -> Value {
    let mut v = query_json(q);
    v.as_object_mut().expect("query").remove("key");
    v
}

fn query_in(v: &Value) -> Query {
    Query {
        text: text(&v["text"]),
        category: text(&v["category"]),
        filter: num(&v["filter"]),
        user: text(&v["user"]),
        season: num(&v["season"]),
        episode: num(&v["episode"]),
    }
}

fn purpose(s: &str) -> Purpose {
    [
        Purpose::Airing,
        Purpose::Feed,
        Purpose::Category,
        Purpose::Backfill,
        Purpose::Manual,
    ]
    .into_iter()
    .find(|p| p.as_str() == s)
    .unwrap_or_else(|| panic!("purpose {s}"))
}

fn log_out(l: &QueryLog) -> Value {
    json!({"purpose": l.purpose.as_str(), "series_id": l.series_id, "query": query_out(&l.query),
        "source": l.source, "fallback": l.fallback, "results": l.results,
        "truncated": l.truncated, "err": l.err})
}

fn log_in(v: &Value) -> QueryLog {
    QueryLog {
        purpose: purpose(v["purpose"].as_str().expect("purpose")),
        series_id: num(&v["series_id"]),
        query: query_in(&v["query"]),
        source: text(&v["source"]),
        fallback: v["fallback"].as_bool().expect("fallback"),
        results: num(&v["results"]),
        truncated: v["truncated"].as_bool().expect("truncated"),
        err: text(&v["err"]),
    }
}

/// `at` as the oracle's `at_unix`: Go's zero time is `None`.
fn at_unix(at: Option<i64>) -> i64 {
    at.unwrap_or(common::GO_ZERO_TIME)
}

/// A value without its `at` text: `at_unix` holds the same time (both are Go's `At`, UTC).
fn without_at(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("at");
    }
    v
}

/// An empty list as Go's nil slice (null).
fn nil_if_empty(v: Vec<Value>) -> Value {
    if v.is_empty() {
        Value::Null
    } else {
        Value::Array(v)
    }
}

/// A `StoredSearch` in the oracle's shape (`mmStored`, without `at`).
fn stored_out(ss: &StoredSearch) -> Value {
    json!({"series_id": ss.series_id, "at_unix": at_unix(ss.at), "text": ss.text,
        "queries": nil_if_empty(ss.queries.iter().map(log_out).collect()),
        "errors": nil_if_empty(ss.errors.iter().map(|e| json!(e)).collect()),
        "releases": nil_if_empty(ss.releases.iter().map(rel_out).collect()),
        "sources": ss.sources})
}

/// The oracle's `mmStored` as a `StoredSearch`.
fn stored_in(v: &Value) -> StoredSearch {
    let at: i64 = num(&v["at_unix"]);
    StoredSearch {
        series_id: num(&v["series_id"]),
        at: (at != common::GO_ZERO_TIME).then_some(at),
        text: text(&v["text"]),
        queries: list(&v["queries"]).iter().map(log_in).collect(),
        errors: list(&v["errors"]).iter().map(text).collect(),
        releases: list(&v["releases"]).iter().map(release).collect(),
        sources: v["sources"].as_object().map(|o| {
            o.iter()
                .map(|(k, s)| (k.clone(), strings(s)))
                .collect::<BTreeMap<_, _>>()
        }),
    }
}

fn eps_out(e: Option<Episodes>) -> Value {
    json!(e.map(|e| [e.first, e.last]))
}

fn info_out(i: &Info) -> Value {
    json!({"title": i.title, "alt_titles": i.alt_titles, "group": i.group, "season": i.season,
        "s00": i.s00, "part": i.part, "episodes": eps_out(i.episodes),
        "episode_title": i.episode_title, "episode_alt": i.episode_alt, "version": i.version,
        "resolution": i.resolution, "video_terms": i.video_terms, "audio": i.audio.to_string(),
        "dub_language": i.dub_language, "subs": i.subs.to_string(), "codec": i.codec.to_string(),
        "bit_depth": i.bit_depth, "source": i.source.to_string(), "recording": i.recording,
        "type": i.kind.to_string(), "year": i.year, "checksum": i.checksum,
        "extension": i.extension, "is_batch": i.is_batch})
}

fn round9(f: f64) -> f64 {
    (f * 1e9).round() / 1e9
}

fn match_out(m: &Match) -> Value {
    let alts: Vec<Value> = m
        .alternatives
        .iter()
        .map(|a| {
            json!({"series_id": a.series_id, "confidence": round9(a.confidence),
                "method": a.method.to_string(), "title": a.title})
        })
        .collect();
    json!({"series_id": m.series_id, "episodes": eps_out(m.episodes),
        "confidence": round9(m.confidence), "method": m.method.to_string(), "title": m.title,
        "redirected": m.redirected, "ignored": m.ignored, "identified": m.identified,
        "notes": m.notes, "alternatives": alts, "tied": m.tied})
}

fn hit_out(h: &Hit) -> Value {
    let held: Vec<Value> = h
        .held
        .iter()
        .map(|e| json!({"episode": e.episode, "state": e.state.as_str(), "reason": e.reason}))
        .collect();
    json!({"release": rel_out(&h.release), "info": info_out(&h.info),
        "match": match_out(&h.matched), "sources": h.sources, "relation": h.relation.as_str(),
        "other_id": h.other_id, "other_title": h.other_title, "accepted": h.accepted,
        "rank": h.rank, "of": h.of, "verdict": h.verdict.as_str(), "reasons": h.reasons,
        "episodes": h.episodes, "name_episodes": h.name_episodes, "batch": h.batch,
        "have": h.have, "held": held, "tracked": h.tracked.map_or("", DownloadState::as_str),
        "not_locked_group": h.not_locked_group, "grabbable": h.grabbable()})
}

/// A `ManualResult` in the oracle's shape (`mmResult`, without `at`).
fn result_out(r: &ManualResult) -> Value {
    json!({"series_id": r.series_id, "series_title": r.series_title, "at_unix": at_unix(r.at),
        "text": r.text, "queries": r.queries.iter().map(log_out).collect::<Vec<_>>(),
        "errors": r.errors, "hits": r.hits.iter().map(hit_out).collect::<Vec<_>>()})
}

fn pick_out(p: &Pick) -> Value {
    json!({"series_id": p.series_id, "series_title": p.series_title, "episodes": p.episodes,
        "batch": p.batch, "release": rel_out(&p.release), "info": info_out(&p.info),
        "match": match_out(&p.matched), "reasons": p.reasons})
}

// ---- the calls ----

/// The engines of the planner-level calls: recognition without relations, reloaded from the
/// store; the rules loaded with `prefs`, not seeded.
fn engines(st: &mut Store, prefs: &Preferences) -> (recognition::Engine, rules::Engine) {
    let mut eng = recognition::Engine::new(recognition::Options::default(), &[]);
    Editor {
        store: st,
        engine: Some(&mut eng),
    }
    .reload()
    .expect("reload the recognition engine");
    let rl = mimamori_service::rules::load(st.conn(), prefs).expect("load the rules");
    (eng, rl)
}

/// The planner options of a planner-level call: the desktop's, with the case's non-zero
/// `call.options` (Go's `defaults()` gives zero values the same defaults) and its clock.
fn planner_options(call: &Value) -> Options {
    let o = &call["options"];
    let mut opts = Options {
        now: clock(call["now"].as_i64().expect("now")),
        ..Options::default()
    };
    let n = |k: &str| o.get(k).map_or(0, num::<usize>);
    if n("manual_queries") > 0 {
        opts.manual_queries = n("manual_queries");
    }
    if n("result_cap") > 0 {
        opts.result_cap = n("result_cap");
    }
    if let Some(c) = o["category"].as_str().filter(|c| !c.is_empty()) {
        c.clone_into(&mut opts.category);
    }
    if !o["filter"].is_null() {
        opts.filter = num(&o["filter"]);
    }
    opts
}

fn service<'a>(call: &Value, fake: Option<&'a Fake>) -> ManualService<'a> {
    let cfg = &call["config"];
    let source = if cfg["no_source"].as_bool().unwrap_or(false) {
        None
    } else {
        fake.map(|f| f as &dyn Source)
    };
    ManualService {
        source,
        relations: None,
        preferences: prefs(&cfg["preferences"]),
        options: Options {
            now: clock(call["now"].as_i64().expect("now")),
            ..Options::default()
        },
    }
}

/// What one call returned: Go's result (or error text), and `ManualPick` of every hit for
/// `judge`.
struct Got {
    result: Result<Value, String>,
    picks: Option<Value>,
}

fn got(result: Result<Value, String>) -> Got {
    Got {
        result,
        picks: None,
    }
}

fn judge(pl: &Planner<'_>, c: &rusqlite::Connection, call: &Value) -> Got {
    match pl.judge(c, &stored_in(&call["stored"])) {
        Ok(res) => {
            let picks: Vec<Value> = res
                .hits
                .iter()
                .map(|h| pick_out(&manual_pick(&res.series_title, res.series_id, h)))
                .collect();
            Got {
                result: Ok(result_out(&res)),
                picks: Some(Value::Array(picks)),
            }
        }
        Err(e) => got(Err(e.to_string())),
    }
}

fn select_hits(pl: &Planner<'_>, c: &rusqlite::Connection, call: &Value) -> Got {
    let ss = stored_in(&call["stored"]);
    let res = match pl.judge(c, &ss) {
        Ok(res) => res,
        Err(e) => return got(Err(e.to_string())),
    };
    let hits: Vec<&Hit> = strings(&call["hits"])
        .iter()
        .filter_map(|h| res.hits.iter().find(|x| x.release.info_hash == *h))
        .collect();
    got(pl
        .select_hits(c, ss.series_id, &hits, &u32s(&call["wanted"]))
        .map(|keep| json!(keep))
        .map_err(|e| e.to_string()))
}

fn episodes_phrase(asked: &[u32]) -> String {
    if asked.is_empty() {
        "the wanted episodes".to_owned()
    } else {
        format!("episodes {}", format_ranges(asked))
    }
}

/// `Grabber.Plan` up to the preview it stores (the generator's `planFilter`).
fn plan_filter(st: &mut Store, svc: &ManualService<'_>, call: &Value) -> Result<Value, String> {
    let id: i64 = num(&call["series_id"]);
    let asked = u32s(&call["asked"]);
    let rows = store::list_series_rows(st.conn()).map_err(|e| e.to_string())?;
    if !rows.iter().any(|s| s.id == id) {
        return Err("store: not found".to_owned()); // Go's store.ErrNotFound from GetSeries
    }
    let (res, searched) = match svc.last(st, id) {
        Err(manual::Error::NoSearch) => (svc.search(st, id, "").map_err(|e| e.to_string())?, true),
        r => (r.map_err(|e| e.to_string())?, false),
    };
    let hash = text(&call["info_hash"]).trim().to_lowercase();
    let mut all = Vec::new();
    let mut hits: Vec<&Hit> = Vec::new();
    for x in &res.hits {
        all.push(
            json!({"info_hash": x.release.info_hash, "wants_any": wants_any(x, &asked),
            "planned": planned_of(&x.episodes, &asked)}),
        );
        let take = if hash.is_empty() {
            x.verdict == Verdict::Picked && x.grabbable() && wants_any(x, &asked)
        } else {
            x.release.info_hash == hash
        };
        if take {
            hits.push(x);
        }
    }
    if hash.is_empty() && hits.len() > 1 {
        hits = svc
            .selected(st, id, hits, &asked)
            .map_err(|e| e.to_string())?;
    }
    if !hash.is_empty() && hits.is_empty() {
        return Err(manual::Error::NoSearch.to_string());
    }
    if !hash.is_empty() && !hits[0].grabbable() {
        return Err(NOT_GRABBABLE.to_owned());
    }
    let mut kept = Vec::new();
    let mut covered = BTreeSet::new();
    let mut needs_confirm = false;
    for x in &hits {
        let mut eps = x.episodes.clone();
        let mut rel = String::new();
        let planned = planned_of(&x.episodes, &asked);
        if !planned.is_empty() && planned.len() < x.episodes.len() {
            rel = format_ranges(&x.episodes);
            eps = planned;
        }
        let held: Vec<u32> = x.held.iter().map(|h| h.episode).collect();
        kept.push(
            json!({"info_hash": x.release.info_hash, "ranges": format_ranges(&eps),
            "episodes": eps, "release": rel, "held": held}),
        );
        covered.extend(x.episodes.iter().copied());
        needs_confirm = needs_confirm || !x.held.is_empty();
    }
    let uncovered: Vec<u32> = asked
        .iter()
        .copied()
        .filter(|e| !covered.contains(e))
        .collect();
    if kept.is_empty() {
        return Err(format!(
            "no release of the last search covers {}; nothing to plan",
            episodes_phrase(&asked)
        ));
    }
    Ok(
        json!({"searched": searched, "hits": all, "kept": kept, "uncovered": uncovered,
        "needs_confirm": needs_confirm}),
    )
}

/// `stored_json`: Go's bytes from `to_json`, the same bytes after `from_json` of Go's text,
/// and Go's text read back as the case's search.
fn check_stored_json(case: &Value) -> Vec<String> {
    let name = &case["name"];
    let ss = stored_in(&case["call"]["stored"]);
    let want = text(&case["want"]["result"]["json"]);
    assert_eq!(
        case["want"]["result"]["round_trip"], true,
        "{name}: round_trip"
    );
    let mut bad = Vec::new();
    let got = ss.to_json();
    if got != want {
        bad.push(format!("{name}: to_json\n  got  {got}\n  want {want}"));
    }
    match StoredSearch::from_json(want.as_bytes()) {
        Some(back) if back == ss => {
            let again = back.to_json();
            if again != want {
                bad.push(format!("{name}: round trip\n  got  {again}\n  want {want}"));
            }
        }
        Some(back) => bad.push(format!(
            "{name}: from_json\n  got  {}\n  want {}",
            stored_out(&back),
            stored_out(&ss)
        )),
        None => bad.push(format!("{name}: from_json refused Go's text")),
    }
    bad
}

/// The queries each source of the call received, by name (`want.source_calls`): the fake
/// stands for `call.sources[0]`; the others are never asked.
fn source_calls(case: &Value, fake: Option<&Fake>) -> Value {
    let mut out = Map::new();
    for (i, s) in list(&case["call"]["sources"]).iter().enumerate() {
        let calls: Vec<Value> = match (i, fake) {
            (0, Some(f)) => f.calls().iter().map(query_out).collect(),
            _ => Vec::new(),
        };
        out.entry(text(&s["name"]))
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("calls")
            .extend(calls);
    }
    Value::Object(out)
}

/// Runs one case; returns what differs from Go (empty when nothing does).
fn check(case: &Value, masked: &[String]) -> Vec<String> {
    if fn_of(case) == "stored_json" {
        return check_stored_json(case);
    }
    let name = &case["name"];
    let call = &case["call"];
    let want = &case["want"];
    let now = call["now"].as_i64().expect("now");
    let (db, mut st) = TempDb::new(case);
    let fake = list(&call["sources"])
        .first()
        .map(|s| Fake::new(s, &db.path, now));
    let idle = Fake::idle();
    let out = match fn_of(case) {
        "search" | "judge" | "select_hits" => {
            let (ident, rl) = engines(&mut st, &prefs(&call["preferences"]));
            let src: &dyn Source = fake.as_ref().map_or(&idle, |f| f);
            let pl = Planner::new(src, Vec::new(), &ident, &rl, planner_options(call));
            match fn_of(case) {
                "search" => got(pl
                    .search(st.conn(), num(&call["series_id"]), &text(&call["text"]))
                    .map(|ss| stored_out(&ss))
                    .map_err(|e| e.to_string())),
                "judge" => judge(&pl, st.conn(), call),
                _ => select_hits(&pl, st.conn(), call),
            }
        }
        "service_search" => got(service(call, fake.as_ref())
            .search(&mut st, num(&call["series_id"]), &text(&call["text"]))
            .map(|r| result_out(&r))
            .map_err(|e| e.to_string())),
        "service_last" => got(service(call, fake.as_ref())
            .last(&mut st, num(&call["series_id"]))
            .map(|r| result_out(&r))
            .map_err(|e| e.to_string())),
        "plan_filter" => got(plan_filter(&mut st, &service(call, fake.as_ref()), call)),
        f => panic!("{name}: fn {f}"),
    };
    let mut bad = Vec::new();
    match (out.result, want.get("error").and_then(Value::as_str)) {
        (Ok(g), None) => {
            if common::norm(&g) != common::norm(&without_at(&want["result"])) {
                bad.push(format!(
                    "{name}: result\n  got  {g}\n  want {}",
                    want["result"]
                ));
            }
        }
        (Ok(_), Some(e)) => bad.push(format!("{name}: no error, want {e:?}")),
        (Err(e), None) => bad.push(format!("{name}: unexpected error {e}")),
        (Err(e), Some(w)) => {
            if e != w {
                bad.push(format!("{name}: error {e:?}, want {w:?}"));
            }
        }
    }
    if let Some(p) = out.picks {
        let w = want.get("picks").cloned().unwrap_or_else(|| json!([]));
        if common::norm(&p) != common::norm(&w) {
            bad.push(format!("{name}: picks\n  got  {p}\n  want {w}"));
        }
    }
    if let Some(w) = want.get("source_calls") {
        let g = source_calls(case, fake.as_ref());
        if common::norm(&g) != common::norm(w) {
            bad.push(format!("{name}: queries sent\n  got  {g}\n  want {w}"));
        }
    }
    bad.extend(common::compare_tables(st.conn(), case, masked));
    bad
}

fn run(f: &str, at_least: usize) {
    let file = common::oracle("store_manual.json");
    let masked = common::masked(&file);
    let all: Vec<&Value> = common::cases(&file)
        .iter()
        .filter(|c| fn_of(c) == f)
        .collect();
    assert!(
        all.len() >= at_least,
        "{f}: {} cases, want at least {at_least}",
        all.len()
    );
    let cases: Vec<&Value> = all.into_iter().filter(|c| !fallback_asked(c)).collect();
    let mut bad = Vec::new();
    for case in &cases {
        bad.extend(check(case, &masked));
    }
    common::assert_none(
        &format!("{f} (allowed differences: {GO_ONLY:?})"),
        &bad,
        cases.len(),
    );
}

#[test]
fn the_file_holds_every_call() {
    let file = common::oracle("store_manual.json");
    assert_eq!(
        common::masked(&file),
        Vec::<String>::new(),
        "nothing is masked"
    );
    let mut by_fn: BTreeMap<&str, usize> = BTreeMap::new();
    for c in common::cases(&file) {
        *by_fn.entry(fn_of(c)).or_default() += 1;
    }
    let want: BTreeMap<&str, usize> = CALLS.into_iter().collect();
    assert_eq!(by_fn, want, "cases by fn");
    let skipped = common::cases(&file)
        .iter()
        .filter(|c| fallback_asked(c))
        .count();
    assert_eq!(skipped, 45, "cases skipped: the fallback was asked");
}

/// Every case's inputs decode, its seed loads into a file database, and every stored search
/// of a call reads back into the oracle's shape unchanged (no planner runs).
#[test]
fn every_case_decodes() {
    let file = common::oracle("store_manual.json");
    let mut bad = Vec::new();
    for case in common::cases(&file) {
        let call = &case["call"];
        if fn_of(case) != "stored_json" {
            let (db, _st) = TempDb::new(case);
            for s in list(&call["sources"]) {
                let _ = Fake::new(s, &db.path, 0);
            }
        }
        for p in [&call["preferences"], &call["config"]["preferences"]] {
            if !p.is_null() {
                let _ = prefs(p);
            }
        }
        for k in ["asked", "wanted"] {
            if !call[k].is_null() {
                let _ = u32s(&call[k]);
            }
        }
        let stored = &call["stored"];
        if !stored.is_null() {
            let back = stored_out(&stored_in(stored));
            if common::norm(&back) != common::norm(&without_at(stored)) {
                bad.push(format!(
                    "{}: stored\n  got  {back}\n  want {stored}",
                    case["name"]
                ));
            }
        }
    }
    common::assert_none("decoding", &bad, common::cases(&file).len());
}

#[test]
fn search_matches_go() {
    run("search", 60);
}

#[test]
fn judge_matches_go() {
    run("judge", 72);
}

#[test]
fn select_hits_matches_go() {
    run("select_hits", 205);
}

#[test]
fn stored_json_matches_go() {
    run("stored_json", 45);
}

#[test]
fn service_search_matches_go() {
    run("service_search", 204);
}

#[test]
fn service_last_matches_go() {
    run("service_last", 66);
}

#[test]
fn plan_filter_matches_go() {
    run("plan_filter", 106);
}
