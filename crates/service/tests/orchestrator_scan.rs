//! The scan step's library parts of the pipeline (#109, step 9): the library-only adds after a
//! scan, the scan of chosen series and the sync hooks.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::engine_fake::FakeEngine;
use common::list_fake::{FakeList, FakeMeta};
use common::source_fake::FakeSource;
use mimamori_core::gates;
use mimamori_core::rules::Preferences;
use mimamori_service::diskguard::Free;
use mimamori_service::follow::Service;
use mimamori_service::listsync::{List, ListService, Mapping, MediaLookup, Syncer};
use mimamori_service::orchestrator::{self, Deps, Kind, Orchestrator, SyncHooks};
use mimamori_service::planner;
use mimamori_service::source::Capabilities;
use mimamori_service::store::Store;
use serde_json::{Map, Value, json};

const NOW: u64 = 1_764_417_600;

/// The catalog of Go's library cases reduced to "Mob Psycho 100 II" (series 101338), whose
/// sequel 140439 is outside the catalog, and one library root holding `files`.
fn store(name: &str, files: &[&str]) -> Store {
    let oracle = common::oracle("store_library.json");
    let base = &oracle["base"];
    let pick = |table: &str, key: &str| -> Value {
        Value::Array(
            base[table]
                .as_array()
                .expect("table")
                .iter()
                .filter(|r| r[key] == 101_338 || r[key] == 21_507)
                .cloned()
                .map(|mut r| {
                    if r.get("updated_at").is_some() {
                        r["updated_at"] = json!(0); // Go fills it from the wall clock
                    }
                    r
                })
                .collect(),
        )
    };
    let mut seed = Map::new();
    seed.insert("series".into(), pick("series", "id"));
    seed.insert("series_titles".into(), pick("series_titles", "series_id"));
    seed.insert(
        "series_relations".into(),
        pick("series_relations", "series_id"),
    );
    let st = common::seeded_state(seed, &json!(name));
    let dir = std::env::temp_dir().join(format!("mimamori-scan-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for f in files {
        let p = dir.join(f);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        std::fs::write(p, b"").expect("file");
    }
    std::fs::create_dir_all(&dir).expect("root");
    st.conn()
        .execute(
            "INSERT INTO library_roots (id, path, added_at) VALUES (1, ?1, 0)
             ON CONFLICT(id) DO UPDATE SET path = excluded.path",
            [dir.display().to_string()],
        )
        .expect("root");
    st
}

fn deps<'a>(eng: &'a FakeEngine, src: &'a FakeSource, follow: Option<&'a Service<'a>>) -> Deps<'a> {
    let now: mimamori_service::anilist::Now = Arc::new(|| Duration::from_secs(NOW));
    let free: Free = Arc::new(|_: &std::path::Path| Ok(1 << 50));
    Deps {
        engine: eng,
        source: Some(src),
        airing: Vec::new(),
        schedule: None,
        list: None,
        follow,
        hooks: None,
        relations: None,
        preferences: Preferences::default(),
        gates: gates::Config::default(),
        planner: planner::Options {
            now: now.clone(),
            ..planner::Options::default()
        },
        free,
        now,
    }
}

fn source() -> FakeSource {
    FakeSource::new(
        "nyaa",
        Capabilities::default(),
        std::collections::BTreeMap::new(),
        std::collections::BTreeMap::new(),
    )
}

fn scan_summary(r: &orchestrator::RunResult) -> String {
    r.stats
        .steps
        .iter()
        .find(|s| s.name == "scan")
        .expect("scan step")
        .summary
        .clone()
}

#[test]
fn an_unknown_file_suggesting_a_library_only_series_adds_it_and_scans_again() {
    let mut st = store(
        "adds",
        &["Mob Psycho 100 II/Mob Psycho 100 II - S03E01.mkv"],
    );
    let media = json!({
        "cover": "", "episodes": 12, "format": "TV",
        "id": {"namespace": "anilist", "id": "140439"},
        "ids": [{"namespace": "anilist", "id": "140439"}],
        "next_airing": null, "relations": [], "status": "FINISHED",
        "titles": [{"kind": "romaji", "text": "Mob Psycho 100 III"}], "year": 2022
    });
    let list = FakeList::from_call(&json!({"entries": [], "known": [media.clone()]}));
    let meta = FakeMeta::from_call(&json!({"media": [media]}));
    let syncer = Syncer::new(
        Some(List {
            service: &list as &dyn ListService,
            statuses: vec!["CURRENT".to_owned()],
        }),
        Some(&meta as &dyn MediaLookup),
        Mapping::default(),
    );
    let follow = Service {
        lists: Some(&syncer),
        base: gates::Config::default(),
    };
    let (eng, src) = (FakeEngine::new(), source());
    let mut o = Orchestrator::new(deps(&eng, &src, Some(&follow)));
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Scan));
    assert_eq!(r.error, None, "{:?}", r.stats);
    let sum = scan_summary(&r);
    assert!(
        sum.ends_with(", added 1 library-only series (Mob Psycho 100 III)"),
        "{sum}"
    );
    let n: i64 = st
        .conn()
        .query_row("SELECT COUNT(*) FROM series WHERE id = 140439", [], |r| {
            r.get(0)
        })
        .expect("count");
    assert_eq!(n, 1, "the series is in the catalog");
    assert!(r.stats.errors.is_empty(), "{:?}", r.stats.errors);
}

#[test]
fn a_scan_of_chosen_series_scans_only_those() {
    let mut st = store(
        "chosen",
        &[
            "Mob Psycho 100 II/Mob Psycho 100 II - 01.mkv",
            "Mob Psycho 100/Mob Psycho 100 - 01.mkv",
        ],
    );
    let (eng, src) = (FakeEngine::new(), source());
    let mut o = Orchestrator::new(deps(&eng, &src, None));
    // The full scan maps the folders; a later file in each is then found by a scan of one.
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Scan));
    assert_eq!(r.stats.files_scanned, 2, "{}", scan_summary(&r));
    let root: String = st
        .conn()
        .query_row("SELECT path FROM library_roots WHERE id = 1", [], |r| {
            r.get(0)
        })
        .expect("root");
    for f in [
        "Mob Psycho 100 II/Mob Psycho 100 II - 02.mkv",
        "Mob Psycho 100/Mob Psycho 100 - 02.mkv",
    ] {
        std::fs::write(std::path::Path::new(&root).join(f), b"").expect("file");
    }
    let mut opts = orchestrator::options_for(Kind::Scan);
    opts.series_ids = vec![101_338];
    let r = o.run(&mut st, &opts);
    assert_eq!(r.error, None);
    assert_eq!(scan_summary(&r), "2 files, 2 present, 0 unknown");
    let n = mimamori_service::store::list_local_files(st.conn())
        .expect("files")
        .len();
    assert_eq!(n, 3, "only the chosen series' new file was added");
}

struct Hooks;
impl SyncHooks for Hooks {
    fn after_sync(&self, _: &mut Store, _: i64) -> Vec<String> {
        vec!["covers failed".to_owned()]
    }
}

#[test]
fn hooks_run_after_a_successful_sync_and_never_fail_it() {
    let mut st = Store::open_in_memory().expect("open");
    let list = FakeList::from_call(&json!({"entries": []}));
    let syncer = Syncer::new(
        Some(List {
            service: &list as &dyn ListService,
            statuses: vec!["CURRENT".to_owned()],
        }),
        None,
        Mapping::default(),
    );
    let (eng, src) = (FakeEngine::new(), source());
    let mut d = deps(&eng, &src, None);
    d.list = Some(&syncer);
    d.hooks = Some(&Hooks);
    let mut o = Orchestrator::new(d);
    let r = o.run(&mut st, &orchestrator::options_for(Kind::Sync));
    assert_eq!(r.error, None);
    assert_eq!(r.stats.steps[0].status, "ok", "{:?}", r.stats.steps[0]);
    assert!(r.stats.errors.is_empty(), "warnings stay out of the errors");
}
