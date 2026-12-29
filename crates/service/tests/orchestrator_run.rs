//! Port step 9 (#109): the pipeline (`mimamori_service::orchestrator`), ported from
//! mimamori v0.1.0 `internal/orchestrator/orchestrator.go` (`OptionsFor`, `Run`, `run`,
//! `steps`, `step`). `options_for` is checked against `store_orchestrator.json`'s
//! `options_for` rows; the rest against fakes: the steps a kind runs and their order, the
//! step texts, a series run without series, the quiet track run, the recorded run row.
//!
//! Intended differences from Go, and only these (`GO_ONLY`):
//! - No dry run, no plan kind: Go's `plan` row, `dry_run` and the unknown kinds (`nope`, `""`,
//!   which `Kind::parse` refuses) are not compared.
//! - The engine is always there: track runs in ask mode too (Go skipped it when nothing
//!   approved was in flight).
//! - Single flight: no `ErrBusy` (the scheduler thread owns the orchestrator).

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use common::engine_fake::{Call, FakeEngine, Op};
use common::source_fake::FakeSource;
use mimamori_core::gates;
use mimamori_core::rules::Preferences;
use mimamori_service::diskguard::Free;
use mimamori_service::orchestrator::{
    self, Deps, Kind, Orchestrator, RunResult, STATUS_DEGRADED, STATUS_FAILED, STATUS_OK, Stats,
};
use mimamori_service::planner;
use mimamori_service::source::Capabilities;
use mimamori_service::store::{self, Store};
use serde_json::Value;

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 3] = [
    "no dry run, no plan kind; unknown kinds do not parse",
    "the engine is always there: track runs in ask mode too",
    "single flight: no ErrBusy",
];

const NOW: u64 = 1_764_417_600;

fn now() -> mimamori_service::anilist::Now {
    Arc::new(|| Duration::from_secs(NOW))
}

fn mode(n: i64) -> planner::Mode {
    match n {
        0 | 3 => planner::Mode::All,
        1 => planner::Mode::Feeds,
        2 => planner::Mode::Backfill,
        other => panic!("unknown planner mode {other}"),
    }
}

#[test]
fn options_for_matches_go() {
    assert_eq!(GO_ONLY.len(), 3);
    let file = common::oracle("store_orchestrator.json");
    let rows = file["options_for"].as_array().expect("options_for");
    assert_eq!(rows.len(), 10);
    let mut checked = 0;
    for r in rows {
        let name = r["kind"].as_str().expect("kind");
        let w = &r["want"];
        let flag = |k: &str| w[k].as_bool().unwrap_or_else(|| panic!("{name}: {k}"));
        let Some(kind) = Kind::parse(name) else {
            assert!(["plan", "nope", ""].contains(&name), "{name:?} must parse");
            continue;
        };
        assert!(!flag("dry_run"), "{name}: dry run");
        let want = orchestrator::Options {
            kind,
            sync: flag("sync"),
            scan: flag("scan"),
            full_scan: flag("full_scan"),
            track: flag("track"),
            search: flag("search"),
            mode: mode(w["mode"].as_i64().expect("mode")),
            force_feeds: flag("force_feeds"),
            ignore_backoff: flag("ignore_backoff"),
            save_state: flag("save_state"),
            plan_only: false,
            series_ids: Vec::new(),
        };
        assert_eq!(orchestrator::options_for(kind), want, "{name}");
        checked += 1;
    }
    assert_eq!(checked, 7, "every desktop kind");
}

/// An empty in-memory store with one library root in a fresh folder.
fn store_with_root(name: &str) -> (Store, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "mimamori-orchestrator-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the root");
    let st = Store::open_in_memory().expect("open");
    st.conn()
        .execute(
            "INSERT INTO library_roots (id, path, added_at) VALUES (1, ?1, 0)",
            [dir.display().to_string()],
        )
        .expect("add the root");
    (st, dir)
}

fn source() -> FakeSource {
    let caps = Capabilities {
        text_search: true,
        latest_feed: true,
        category: true,
        filter: true,
        info_hash: true,
        seeders: true,
        ..Capabilities::default()
    };
    FakeSource::new("nyaa", caps, BTreeMap::new(), BTreeMap::new())
}

fn deps<'a>(eng: &'a FakeEngine, src: &'a FakeSource) -> Deps<'a> {
    let free: Free = Arc::new(|_: &std::path::Path| Ok(1 << 50));
    Deps {
        engine: eng,
        source: Some(src),
        airing: Vec::new(),
        schedule: None,
        list: None,
        follow: None,
        hooks: None,
        relations: None,
        preferences: Preferences::default(),
        gates: gates::Config::default(),
        planner: planner::Options {
            now: now(),
            ..planner::Options::default()
        },
        free,
        now: now(),
    }
}

fn names(r: &RunResult) -> Vec<&str> {
    r.stats.steps.iter().map(|s| s.name.as_str()).collect()
}

fn statuses(r: &RunResult) -> Vec<&str> {
    r.stats.steps.iter().map(|s| s.status.as_str()).collect()
}

/// The run row of `r`, checked against the result: kind, times, error and the stats JSON.
fn check_row(st: &Store, r: &RunResult) {
    let runs = store::list_runs(st.conn(), 100).expect("runs");
    let row = runs
        .iter()
        .find(|x| x.id == r.run_id)
        .unwrap_or_else(|| panic!("no runs row {}", r.run_id));
    assert_eq!(row.kind, r.kind.as_str());
    assert_eq!(row.started_at, r.started);
    assert_eq!(row.finished_at, Some(r.finished));
    assert_eq!(row.error, r.error.clone().unwrap_or_default());
    let stats: Stats = serde_json::from_str(&row.stats_json).expect("stats_json");
    assert_eq!(stats, r.stats);
}

#[test]
fn a_series_run_needs_series() {
    let (mut st, _dir) = store_with_root("series");
    let eng = FakeEngine::new();
    let src = source();
    let mut o = Orchestrator::new(deps(&eng, &src));
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Series));
    assert_eq!(
        r.error.as_deref(),
        Some("orchestrator: a series run needs the series to search")
    );
    assert_eq!(r.kind, Kind::Series);
    assert_eq!(r.run_id, 0);
    assert!(r.stats.steps.is_empty());
    assert!(store::list_runs(st.conn(), 100).expect("runs").is_empty());
    assert!(eng.calls().is_empty());
    assert!(src.calls().is_empty());
}

#[test]
fn a_quiet_track_run_leaves_no_row_and_keeps_the_catalog() {
    let (mut st, _dir) = store_with_root("quiet");
    let eng = FakeEngine::new();
    let src = source();
    let mut o = Orchestrator::new(deps(&eng, &src));
    let opts = orchestrator::options_for(Kind::Track);
    let r = o.run(&mut st, &opts);
    assert_eq!(r.error, None);
    assert_eq!(names(&r), ["catalog", "track"]);
    assert_eq!(statuses(&r), [STATUS_OK, STATUS_OK]);
    assert_eq!(r.run_id, 0, "a quiet track run is not recorded");
    assert_eq!((r.started, r.finished), (1_764_417_600, 1_764_417_600));
    assert!(store::list_runs(st.conn(), 100).expect("runs").is_empty());
    assert_eq!(eng.take_calls(), [Call::List]);
    // Also a quiet run fills its events: one (ok) step event per step.
    let keys: Vec<&str> = r.events.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["step.catalog", "step.track"]);
    assert!(r.events.iter().all(|e| e.message.is_empty()));
    // The recognition engine is kept: the next track run needs no catalog step.
    let again = o.run(&mut st, &opts);
    assert_eq!(names(&again), ["track"]);
    assert_eq!(again.run_id, 0);
    assert_eq!(eng.take_calls(), [Call::List]);
}

#[test]
fn a_failed_track_step_degrades_and_is_recorded() {
    let (mut st, _dir) = store_with_root("track-fails");
    let eng = FakeEngine::new();
    eng.fail(Op::List, Some("connection refused".to_owned()));
    let src = source();
    let mut o = Orchestrator::new(deps(&eng, &src));
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Track));
    assert_eq!(r.error, None, "a degraded step does not end the run");
    assert_eq!(names(&r), ["catalog", "track"]);
    assert_eq!(statuses(&r), [STATUS_OK, STATUS_DEGRADED]);
    assert_eq!(
        r.stats.steps[1].error,
        "dispatch: list client: connection refused"
    );
    assert!(r.run_id > 0, "an eventful track run is recorded");
    let track = r
        .events
        .iter()
        .find(|e| e.key == "step.track")
        .expect("event");
    assert_eq!(track.title, "the track step");
    assert_eq!(track.message, "dispatch: list client: connection refused");
    check_row(&st, &r);
}

#[test]
fn a_sync_without_a_list_degrades() {
    let (mut st, _dir) = store_with_root("sync");
    let eng = FakeEngine::new();
    let src = source();
    let mut o = Orchestrator::new(deps(&eng, &src));
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Sync));
    assert_eq!(r.error, None);
    assert_eq!(names(&r), ["sync"]);
    assert_eq!(statuses(&r), [STATUS_DEGRADED]);
    assert_eq!(
        r.stats.steps[0].error,
        "no list configured; using the stored catalog"
    );
    assert!(r.run_id > 0);
    check_row(&st, &r);
    assert!(
        eng.calls().is_empty(),
        "a sync run does not touch the engine"
    );
}

#[test]
fn a_full_run_runs_every_step_in_order() {
    let (mut st, _dir) = store_with_root("full");
    let eng = FakeEngine::new();
    let src = source();
    let mut o = Orchestrator::new(deps(&eng, &src));
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Run));
    assert_eq!(r.error, None, "{:?}", r.stats.steps);
    assert_eq!(
        names(&r),
        [
            "sync", "catalog", "scan", "track", "wanted", "plan", "dispatch"
        ]
    );
    assert_eq!(
        statuses(&r),
        [
            STATUS_DEGRADED,
            STATUS_OK,
            STATUS_OK,
            STATUS_OK,
            STATUS_OK,
            STATUS_OK,
            STATUS_OK
        ]
    );
    assert!(r.queue, "ask mode is the default (downloads.mode \"ask\")");
    assert_eq!(r.kind, Kind::Run);
    assert!(r.plan.is_some() && r.dispatch.is_some() && r.track.is_some());
    assert!(
        !eng.calls().iter().any(|c| matches!(c, Call::Add(_))),
        "nothing is wanted, nothing is added"
    );
    check_row(&st, &r);
}

#[test]
fn a_failed_must_step_ends_the_run() {
    let (mut st, _dir) = store_with_root("must");
    st.conn()
        .execute_batch("DROP TABLE series_titles")
        .expect("break the catalog");
    let eng = FakeEngine::new();
    let src = source();
    let mut o = Orchestrator::new(deps(&eng, &src));
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Scan));
    assert_eq!(names(&r), ["catalog"], "the run stops at the failed step");
    assert_eq!(statuses(&r), [STATUS_FAILED]);
    let step = &r.stats.steps[0];
    assert!(!step.error.is_empty());
    assert_eq!(
        r.error.as_deref(),
        Some(format!("catalog: {}", step.error).as_str())
    );
    assert!(r.run_id > 0);
    check_row(&st, &r);
    let row: Value =
        serde_json::from_str(&store::list_runs(st.conn(), 1).expect("runs")[0].stats_json)
            .expect("stats_json");
    assert_eq!(row["steps"][0]["status"], "failed");
}
