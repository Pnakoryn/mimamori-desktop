//! Runs the plan cases of `testdata/go-oracle/store_planner.json` (#95): seed a store, build the
//! engines from it as the desktop does, plan with the case's fake sources, save, and list what
//! differs from Go: the plan (with `Plan::decisions(1)`), the queries each source received and
//! every table. Shared by `store_planner_feeds.rs` and `store_planner.rs`.
//!
//! Intended differences from Go, and only these (`GO_ONLY`):
//! - Go map order: where a skipped batch overlaps several picked batches, Go names one of them
//!   in map order; the file names the lowest candidate index and lists the others in
//!   `want.ambiguous`. Any of them is accepted.
//! - Go reads the clock; Rust takes `Options::now` (pinned to `call.now`).
//! - The desktop leaves out the fallback source, indexers, quality upgrades and replacements
//!   (#95): `call.options` has `fallback` null, `indexers` empty and `upgrades` false, and
//!   every pick's `upgrade` is null.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use mimamori_core::gates::{self, Name, RunCapsGate};
use mimamori_core::planner::info_json;
use mimamori_core::recognition::{self, Match};
use mimamori_core::relations::Table;
use mimamori_core::rules::{self, Preferences};
use mimamori_core::wanted::{Exclusion, Policy, Reason, Report};
use mimamori_service::planner::{Mode, Options, Plan, Planner, Request};
use mimamori_service::recognition::Editor;
use mimamori_service::source::Source;
use mimamori_service::store::Store;
use serde_json::{Value, json};

use super::source_fake::{FakeSource, num, query_json, release_json};

pub const GO_ONLY: [&str; 3] = [
    "the batch an overlap reason names, in Go's map order (want.ambiguous)",
    "the clock is Options::now, pinned to call.now",
    "no fallback, indexers, upgrades or replacements (#95)",
];

fn str_of(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

fn u32s(v: &Value) -> Vec<u32> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(num)
        .collect()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(str_of)
        .collect()
}

/// The call's `request.mode`: 0 and 3 are both stages.
pub fn mode(case: &Value) -> Mode {
    match case["call"]["request"]["mode"].as_u64() {
        Some(0 | 3) => Mode::All,
        Some(1) => Mode::Feeds,
        Some(2) => Mode::Backfill,
        m => panic!("{}: mode {m:?}", case["name"]),
    }
}

/// A `wanted.Result` of the request as the desktop's `Report`; the fields Go's result does not
/// have keep their defaults.
pub fn report(v: &Value) -> Report {
    let excluded = v["excluded"]
        .as_array()
        .expect("excluded")
        .iter()
        .map(|e| {
            let reason = e["reason"].as_str().expect("reason");
            let gate = e["gate"].as_str().expect("gate");
            Exclusion {
                episode: num(&e["episode"]),
                reason: Reason::parse(reason).unwrap_or_else(|| panic!("reason {reason}")),
                gate: (!gate.is_empty())
                    .then(|| Name::parse(gate).unwrap_or_else(|| panic!("gate {gate}"))),
                detail: str_of(&e["detail"]),
                at: None,
            }
        })
        .collect();
    Report {
        series_id: num(&v["series_id"]),
        policy: Policy::AllMissing,
        gates: gates::Config::default(),
        expected: Vec::new(),
        wanted: u32s(&v["wanted"]),
        excluded,
        uncertain_upper_bound: false,
        upper_bound: None,
        notes: Vec::new(),
        attention: strings(&v["attention"]),
        requested: u32s(&v["requested"]),
        replace: u32s(&v["replace"]),
    }
}

pub fn request(case: &Value) -> Request {
    let r = &case["call"]["request"];
    Request {
        wanted: r["wanted"]
            .as_array()
            .expect("wanted")
            .iter()
            .map(report)
            .collect(),
        mode: mode(case),
        force_feeds: r["force_feeds"].as_bool().expect("force_feeds"),
        ignore_backoff: r["ignore_backoff"].as_bool().expect("ignore_backoff"),
    }
}

/// The desktop's defaults (#95) in the shape of `call.options`, with the five options a case
/// may override taken from the case.
pub fn options_json(o: &Options, call: &Value) -> Value {
    let c = &call["options"];
    json!({"feed_interval": o.feed_interval, "category": o.category, "filter": o.filter,
        "query_budget": c["query_budget"], "queries_per_series": c["queries_per_series"],
        "batch_min_coverage": o.batch_min_coverage,
        "batch_max_group_rank": c["batch_max_group_rank"],
        "backoff_base": o.backoff_base, "backoff_max": o.backoff_max,
        "result_cap": c["result_cap"], "known_age": o.known_age, "run_caps": c["run_caps"],
        "upgrades": false, "fallback": null, "indexers": []})
}

/// `Options::default()` with the case's overrides and its clock. Panics when an option the
/// case does not override differs from the desktop's default.
pub fn options(case: &Value) -> Options {
    let call = &case["call"];
    let c = &call["options"];
    let now = u64::try_from(call["now"].as_i64().expect("now")).expect("now");
    let o = Options {
        query_budget: num(&c["query_budget"]),
        queries_per_series: num(&c["queries_per_series"]),
        result_cap: num(&c["result_cap"]),
        batch_max_group_rank: num(&c["batch_max_group_rank"]),
        run_caps: serde_json::from_value::<RunCapsGate>(c["run_caps"].clone())
            .unwrap_or_else(|e| panic!("{}: run_caps: {e}", case["name"])),
        now: Arc::new(move || Duration::from_secs(now)),
        ..Options::default()
    };
    assert_eq!(
        super::norm(&options_json(&o, call)),
        super::norm(c),
        "{}: the options Go ran with are not the desktop's defaults",
        case["name"]
    );
    o
}

pub fn prefs(call: &Value) -> Preferences {
    Preferences {
        groups: strings(&call["prefs"]["groups"]),
        resolution: strings(&call["prefs"]["resolution"]),
    }
}

fn relations() -> Arc<Table> {
    static T: OnceLock<Arc<Table>> = OnceLock::new();
    T.get_or_init(|| Arc::new(Table::embedded().expect("embedded relations")))
        .clone()
}

/// The engines built from the store as the desktop does: recognition with the case's
/// relations (`"embedded"` or null) and `Editor::reload`, the rules with `rules::load` and the
/// case's preferences.
pub fn engines(st: &mut Store, call: &Value) -> (recognition::Engine, rules::Engine) {
    let rel = match call["relations"].as_str() {
        Some("embedded") => Some(relations()),
        None => None,
        Some(other) => panic!("relations {other}"),
    };
    let mut eng = recognition::Engine::new(
        recognition::Options {
            relations: rel,
            ..recognition::Options::default()
        },
        &[],
    );
    Editor {
        store: st,
        engine: Some(&mut eng),
    }
    .reload()
    .expect("reload the recognition engine");
    let rl = mimamori_service::rules::load(st.conn(), &prefs(call)).expect("load the rules");
    (eng, rl)
}

/// A fresh database file for one case, seeded with its rows; the fake sources open it again.
pub struct TempDb {
    pub dir: PathBuf,
    pub path: PathBuf,
}

impl TempDb {
    pub fn new(case: &Value) -> (TempDb, Store) {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mimamori-planner-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("mimamori.db");
        let mut st = Store::open(&path).expect("open");
        let seed = case["seed"].as_object().cloned().unwrap_or_default();
        super::seed_into(&mut st, seed, &case["name"]);
        (TempDb { dir, path }, st)
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn match_json(m: &Match) -> Value {
    json!({"identified": m.identified, "series_id": m.series_id, "method": m.method.to_string(),
        "episodes": m.episodes.map(|e| [e.first, e.last]),
        "confidence": (m.confidence * 1e9).round() / 1e9, "title": m.title,
        "redirected": m.redirected, "ignored": m.ignored, "tied": m.tied})
}

/// A plan in the oracle's shape (`poPlanJSON`), its decisions with run id 1.
pub fn plan_json(p: &Plan) -> Value {
    let picks: Vec<Value> = p
        .picks
        .iter()
        .map(|pk| {
            let info: Value = serde_json::from_str(&info_json(&pk.info)).expect("info json");
            json!({"series_id": pk.series_id, "series_title": pk.series_title,
                "episodes": pk.episodes, "batch": pk.batch, "release": release_json(&pk.release),
                "info": info, "match": match_json(&pk.matched), "reasons": pk.reasons,
                "upgrade": null})
        })
        .collect();
    let decisions: Vec<Value> = p
        .decisions(1)
        .iter()
        .map(|d| {
            json!({"run_id": d.run_id, "infohash": d.info_hash, "series_id": d.series_id,
                "verdict": d.verdict.as_str(), "reasons": d.reasons})
        })
        .collect();
    let unresolved: Vec<Value> = p
        .unresolved
        .iter()
        .map(|u| {
            json!({"series_id": u.series_id, "series_title": u.series_title,
                "episodes": u.episodes, "reason": u.reason})
        })
        .collect();
    let attention: Vec<Value> = p
        .attention
        .iter()
        .map(|a| {
            json!({"series_id": a.series_id, "series_title": a.series_title,
                "episodes": a.episodes, "reasons": a.reasons})
        })
        .collect();
    let held: Vec<Value> = p
        .held
        .iter()
        .map(|h| {
            json!({"series_id": h.series_id, "series_title": h.series_title,
                "episodes": h.episodes, "gate": h.gate.as_str(), "reason": h.reason,
                "release": h.release})
        })
        .collect();
    let gave_up: Vec<Value> = p
        .gave_up
        .iter()
        .map(|g| {
            json!({"series_id": g.series_id, "series_title": g.series_title,
                "episodes": g.episodes})
        })
        .collect();
    let queries: Vec<Value> = p
        .queries
        .iter()
        .map(|q| {
            json!({"purpose": q.purpose.as_str(), "series_id": q.series_id,
                "query": query_json(&q.query), "source": q.source, "fallback": q.fallback,
                "results": q.results, "truncated": q.truncated, "err": q.err})
        })
        .collect();
    let states: Vec<Value> = p
        .states
        .iter()
        .map(|s| {
            json!({"series_id": s.series_id, "attempts": s.attempts,
                "last_search_at": s.last_search_at, "next_search_at": s.next_search_at,
                "wanted": s.wanted, "note": s.note})
        })
        .collect();
    json!({"at": p.at, "picks": picks, "decisions": decisions, "unresolved": unresolved,
        "attention": attention, "held": held, "gave_up": gave_up, "queries": queries,
        "budget": p.budget, "feeds_polled": p.feeds_polled, "states": states,
        "errors": p.errors})
}

/// Rewrites a decision reason that names another of the overlapping batches `want.ambiguous`
/// lists to the text the file holds, so the comparison accepts any of them.
pub fn accept_ambiguous(case: &Value, got: &mut Value) {
    for a in case["want"]["ambiguous"].as_array().expect("ambiguous") {
        let d = usize::try_from(a["decision"].as_u64().expect("decision")).expect("decision");
        let r = usize::try_from(a["reason"].as_u64().expect("reason")).expect("reason");
        let want = &case["want"]["result"]["decisions"][d]["reasons"][r];
        let Some(want_text) = want.as_str() else {
            continue;
        };
        let titles = strings(&a["titles"]);
        let first = gates::quote(&titles[0]);
        let ok: Vec<String> = titles
            .iter()
            .map(|t| want_text.replacen(&first, &gates::quote(t), 1))
            .collect();
        let slot = &mut got["decisions"][d]["reasons"][r];
        if slot.as_str().is_some_and(|g| ok.iter().any(|o| o == g)) {
            *slot = want.clone();
        }
    }
}

/// Plans and saves one case; returns what differs from Go (empty when nothing does).
pub fn check(case: &Value, masked: &[String]) -> Vec<String> {
    let name = &case["name"];
    let call = &case["call"];
    let (db, mut st) = TempDb::new(case);
    let now: i64 = call["now"].as_i64().expect("now");
    let (ident, rl) = engines(&mut st, call);
    let primary = FakeSource::from_planner(&call["sources"]["primary"]).with_store(&db.path, now);
    let airing: Vec<FakeSource> = call["sources"]["airing"]
        .as_array()
        .expect("airing")
        .iter()
        .map(|a| FakeSource::from_planner(a).with_store(&db.path, now))
        .collect();
    let pl = Planner::new(
        &primary,
        airing.iter().map(|a| a as &dyn Source).collect(),
        &ident,
        &rl,
        options(case),
    );
    let mut bad = Vec::new();
    let want = &case["want"];
    let out = pl
        .plan(st.conn(), &request(case))
        .and_then(|p| pl.save(st.conn(), &p).map(|()| p));
    match (out, want["error"].as_str().unwrap_or("")) {
        (Ok(p), "") => {
            let mut got = plan_json(&p);
            accept_ambiguous(case, &mut got);
            if super::norm(&got) != super::norm(&want["result"]) {
                bad.push(format!(
                    "{name}: plan\n  got  {got}\n  want {}",
                    want["result"]
                ));
            }
        }
        (Ok(_), e) => bad.push(format!("{name}: no error, want {e:?}")),
        (Err(e), "") => bad.push(format!("{name}: unexpected error {e}")),
        (Err(e), w) => {
            if e.to_string() != w {
                bad.push(format!("{name}: error {e}, want {w:?}"));
            }
        }
    }
    let calls = json!({
        "primary": primary.calls().iter().map(query_json).collect::<Vec<_>>(),
        "airing": airing
            .iter()
            .map(|a| a.calls().iter().map(query_json).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
    });
    if super::norm(&calls) != super::norm(&want["calls"]) {
        bad.push(format!(
            "{name}: queries sent\n  got  {calls}\n  want {}",
            want["calls"]
        ));
    }
    bad.extend(super::compare_tables(st.conn(), case, masked));
    bad
}

/// Runs every case `pick` selects (at least `at_least` of them) and fails with the first
/// differences.
pub fn run(what: &str, pick: impl Fn(&Value) -> bool, at_least: usize) {
    let file = super::oracle("store_planner.json");
    let masked = super::masked(&file);
    let cases: Vec<&Value> = super::cases(&file).iter().filter(|c| pick(c)).collect();
    assert!(
        cases.len() >= at_least,
        "{what}: {} cases, want at least {at_least}",
        cases.len()
    );
    let mut bad = Vec::new();
    for case in &cases {
        bad.extend(check(case, &masked));
    }
    super::assert_none(
        &format!("{what} (allowed differences: {GO_ONLY:?})"),
        &bad,
        cases.len(),
    );
}

/// Every case decodes: request, options, sources and seed (no planning).
pub fn decode_all(pick: impl Fn(&Value) -> bool) -> usize {
    let file = super::oracle("store_planner.json");
    let mut n = 0;
    for case in super::cases(&file).iter().filter(|c| pick(c)) {
        let call = &case["call"];
        assert_eq!(call["fn"], "plan", "{}", case["name"]);
        let _ = request(case);
        let _ = prefs(call);
        let _ = FakeSource::from_planner(&call["sources"]["primary"]);
        for a in call["sources"]["airing"].as_array().expect("airing") {
            let _ = FakeSource::from_planner(a);
        }
        let _ = TempDb::new(case);
        n += 1;
    }
    n
}
