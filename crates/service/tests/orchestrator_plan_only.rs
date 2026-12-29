//! The pipeline (#109) beyond the pinned frame: a plan-only run makes no engine call, and a
//! stored setting that does not read falls back to the defaults with a run error.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use common::engine_fake::FakeEngine;
use common::source_fake::FakeSource;
use mimamori_core::gates;
use mimamori_core::rules::Preferences;
use mimamori_service::diskguard::Free;
use mimamori_service::orchestrator::{
    self, Deps, Kind, Orchestrator, RunResult, STATUS_DEGRADED, STATUS_OK, STATUS_SKIPPED,
};
use mimamori_service::planner;
use mimamori_service::source::Capabilities;
use mimamori_service::store::{self, Store};
use serde_json::json;

const NOW: u64 = 1_764_417_600;

fn now() -> mimamori_service::anilist::Now {
    Arc::new(|| Duration::from_secs(NOW))
}

fn store_with_root(name: &str) -> (Store, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "mimamori-orchestrator-extra-{}-{name}",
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

fn steps(r: &RunResult) -> Vec<(&str, &str)> {
    r.stats
        .steps
        .iter()
        .map(|s| (s.name.as_str(), s.status.as_str()))
        .collect()
}

#[test]
fn a_plan_only_run_makes_no_engine_call() {
    let (mut st, _dir) = store_with_root("plan-only");
    let eng = FakeEngine::new();
    let src = source();
    let mut o = Orchestrator::new(deps(&eng, &src));
    let opts = orchestrator::Options {
        plan_only: true,
        ..orchestrator::options_for(Kind::Run)
    };
    let r = o.run(&mut st, &opts);
    assert_eq!(r.error, None, "{:?}", r.stats.steps);
    assert_eq!(
        steps(&r),
        [
            ("sync", STATUS_DEGRADED),
            ("catalog", STATUS_OK),
            ("scan", STATUS_OK),
            ("track", STATUS_SKIPPED),
            ("wanted", STATUS_OK),
            ("plan", STATUS_OK),
            ("dispatch", STATUS_SKIPPED),
        ]
    );
    assert!(r.plan.is_some());
    assert!(r.track.is_none() && r.dispatch.is_none());
    assert!(eng.calls().is_empty(), "no engine call: {:?}", eng.calls());
}

#[test]
fn a_bad_setting_falls_back_to_the_defaults() {
    let (mut st, _dir) = store_with_root("settings");
    store::set_setting(st.conn(), "downloads.mode", &json!("sometimes"), 0).expect("set");
    let eng = FakeEngine::new();
    let src = source();
    let mut o = Orchestrator::new(deps(&eng, &src));
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Scan));
    assert_eq!(r.error, None);
    assert!(r.queue, "the default is ask mode");
    assert_eq!(r.stats.errors.len(), 1, "{:?}", r.stats.errors);
    assert!(
        r.stats.errors[0].starts_with("settings: "),
        "{:?}",
        r.stats.errors
    );
    assert_eq!(steps(&r), [("catalog", STATUS_OK), ("scan", STATUS_OK)]);
    assert!(r.run_id > 0);
}
