//! The manual grab (#109, step 9): `ManualService::grab`, ported from mimamori v0.1.0
//! `internal/manual/manual.go` (`Grab`, `GrabWith`, `grab`, `askAgain`, `finish`). No Go
//! oracle covers it (`store_manual.json` stops at the preview); e2e scenario 36 runs it end to
//! end. These tests pin Go's rules over a kept search, `FakeEngine` and a real dispatcher:
//! the release must be in the series' last search and grabbable, held episodes need confirm,
//! low space refuses before anything is recorded, the grab is added at once even in ask mode
//! (the user's choice is the approval), it gets a run row of its own with a `picked` decision
//! and Go's stats, and held episodes it covers are requested again.
//!
//! Intended differences from Go, and only these (`GO_ONLY`):
//! - No dry run, no token grabs (`GrabOptions.Queue`, `GrabQueued`), no preview-mode check
//!   (`ErrModeChanged`), no `ErrNoClient`: the engine is always there.
//! - The low-space text names no Go config key.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::engine_fake::{Call, FakeEngine};
use common::source_fake::FakeSource;
use mimamori_core::recognition::{Level, normalize};
use mimamori_core::rules::Preferences;
use mimamori_service::diskguard::{Free, Guard};
use mimamori_service::dispatch::{
    self, Action, DEFAULT_APPROVAL_EXPIRY, DEFAULT_FOLDER_TEMPLATE, DEFAULT_STALL_TIMEOUT,
    Dispatcher,
};
use mimamori_service::ledger;
use mimamori_service::manual::{self, GrabOptions, ManualService};
use mimamori_service::planner;
use mimamori_service::planner::manual::StoredSearch;
use mimamori_service::source::{Capabilities, Release};
use mimamori_service::store::{self, DownloadState, Store};
use serde_json::{Value, json};

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 2] = [
    "no dry run, token grabs, preview-mode check or missing client",
    "the low-space text names no Go config key",
];

const NOW: i64 = 1_764_417_600;
const SERIES: i64 = 130_003;
const H10: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const H12: &str = "cccccccccccccccccccccccccccccccccccccccc";
const HX: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const T10: &str = "[SubsPlease] Bocchi the Rock! - 10 (1080p) [AAAA1234].mkv";
const T12: &str = "[SubsPlease] Bocchi the Rock! - 12 (1080p) [CCCC1234].mkv";
const TX: &str = "Hitori Bocchi Special";

fn now() -> mimamori_service::anilist::Now {
    Arc::new(|| Duration::from_secs(NOW.unsigned_abs()))
}

fn release(hash: &str, title: &str) -> Release {
    Release {
        source: "nyaa".to_owned(),
        info_hash: hash.to_owned(),
        title: title.to_owned(),
        link: format!("https://nyaa.si/download/{hash}.torrent"),
        size: 1 << 30,
        seeders: 50,
        pub_date: Some(NOW - 3600),
        ..Release::default()
    }
}

/// A store with one library root in a fresh folder, Bocchi the Rock! (12 episodes) and its
/// last search kept: episodes 10 and 12 and a release recognition cannot place.
fn world(name: &str) -> (Store, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mimamori-grab-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the root");
    let st = Store::open_in_memory().expect("open");
    st.conn()
        .execute(
            "INSERT INTO library_roots (id, path, added_at) VALUES (1, ?1, 0)",
            [dir.display().to_string()],
        )
        .expect("add the root");
    st.conn()
        .execute(
            "INSERT INTO series (id, title_romaji, format, airing_status, episodes, monitored,
                 updated_at)
             VALUES (?1, 'Bocchi the Rock!', 'TV', 'FINISHED', 12, 1, 0)",
            [SERIES],
        )
        .expect("add the series");
    st.conn()
        .execute(
            "INSERT INTO series_titles (series_id, title, kind, normalized, provider)
             VALUES (?1, 'Bocchi the Rock!', 'main', ?2, 'anilist')",
            rusqlite::params![SERIES, normalize("Bocchi the Rock!", Level::Full)],
        )
        .expect("add its title");
    let ss = StoredSearch {
        series_id: SERIES,
        at: Some(NOW),
        text: String::new(),
        queries: Vec::new(),
        errors: Vec::new(),
        releases: vec![release(H10, T10), release(H12, T12), release(HX, TX)],
        sources: None,
    };
    store::cache_set(
        st.conn(),
        &manual::cache_key(SERIES),
        ss.to_json().as_bytes(),
        Some(NOW + manual::STORED_TTL),
    )
    .expect("keep the search");
    (st, dir)
}

fn source() -> FakeSource {
    let caps = Capabilities {
        text_search: true,
        info_hash: true,
        seeders: true,
        ..Capabilities::default()
    };
    FakeSource::new("nyaa", caps, BTreeMap::new(), BTreeMap::new())
}

fn service(src: &FakeSource) -> ManualService<'_> {
    ManualService {
        source: Some(src),
        relations: None,
        preferences: Preferences::default(),
        options: planner::Options {
            now: now(),
            ..planner::Options::default()
        },
    }
}

/// A dispatcher in ask mode: a manual grab still adds at once.
fn dispatcher<'a>(eng: &'a FakeEngine, guard: Option<&'a Guard>) -> Dispatcher<'a> {
    Dispatcher {
        engine: eng,
        guard,
        opts: dispatch::Options {
            queue: true,
            approval_expiry: DEFAULT_APPROVAL_EXPIRY,
            stall_timeout: DEFAULT_STALL_TIMEOUT,
            folder_template: DEFAULT_FOLDER_TEMPLATE.to_owned(),
            now: now(),
        },
    }
}

/// The world is what the tests assume: checked through the (step-8) judge of the last search.
fn check_world(st: &mut Store, svc: &ManualService<'_>) {
    let res = svc.last(st, SERIES).expect("the kept search");
    let hit = |h: &str| {
        res.hits
            .iter()
            .find(|x| x.release.info_hash == h)
            .unwrap_or_else(|| panic!("no hit {h}"))
    };
    assert!(hit(H10).grabbable(), "episode 10 is grabbable");
    assert_eq!(hit(H10).episodes, [10]);
    assert!(hit(H12).grabbable(), "episode 12 is grabbable");
    assert!(!hit(HX).grabbable(), "the special is not identified");
}

fn adds(calls: &[Call]) -> Vec<&mimamori_service::engine::AddRequest> {
    calls
        .iter()
        .filter_map(|c| match c {
            Call::Add(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn run_rows(st: &Store) -> Vec<store::Run> {
    store::list_runs(st.conn(), 100).expect("runs")
}

fn decisions(st: &Store) -> Vec<(i64, String, Option<i64>, String)> {
    let mut q = st
        .conn()
        .prepare("SELECT run_id, infohash, series_id, verdict FROM decisions ORDER BY run_id")
        .expect("prepare");
    q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn history(st: &Store, ep: u32) -> Vec<(String, String, String, String)> {
    let mut q = st
        .conn()
        .prepare(
            "SELECT from_state, to_state, actor, reason FROM episode_history
             WHERE series_id = ?1 AND episode = ?2 ORDER BY id",
        )
        .expect("prepare");
    q.query_map([SERIES, i64::from(ep)], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })
    .expect("query")
    .collect::<Result<_, _>>()
    .expect("rows")
}

fn stats(run: &store::Run) -> Value {
    serde_json::from_str(&run.stats_json).expect("stats_json")
}

#[test]
fn a_grab_adds_at_once_in_ask_mode_with_a_run_of_its_own() {
    assert_eq!(GO_ONLY.len(), 2);
    let (mut st, dir) = world("add");
    let src = source();
    let svc = service(&src);
    check_world(&mut st, &svc);
    let eng = FakeEngine::new();
    let d = dispatcher(&eng, None);
    let g = svc
        .grab(
            &mut st,
            &d,
            SERIES,
            &H10.to_uppercase(),
            &GrabOptions::default(),
        )
        .expect("grab");
    assert_eq!(g.entry.action, Action::Added);
    assert_eq!(g.entry.info_hash.to_lowercase(), H10);
    assert_eq!(g.entry.series_id, SERIES);
    assert_eq!(g.hit.release.info_hash, H10);
    assert!(g.requested.is_empty());
    assert!(g.run_id > 0);

    let calls = eng.calls();
    let added = adds(&calls);
    assert_eq!(added.len(), 1, "one add: {calls:?}");
    assert_eq!(added[0].info_hash.to_lowercase(), H10);
    assert_eq!(added[0].series_id, Some(SERIES));
    assert!(!added[0].paused);
    assert!(
        added[0].save_path.starts_with(&dir),
        "{:?}",
        added[0].save_path
    );

    let dls = store::list_downloads(st.conn()).expect("downloads");
    assert_eq!(dls.len(), 1);
    assert_eq!(dls[0].info_hash.to_lowercase(), H10);
    assert_eq!(dls[0].series_id, Some(SERIES));
    assert_eq!(dls[0].state, DownloadState::Queued);
    assert_eq!(store::count_pending_approvals(st.conn()).expect("count"), 0);

    let runs = run_rows(&st);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, g.run_id);
    assert_eq!(runs[0].kind, "manual");
    assert_eq!(runs[0].started_at, NOW);
    assert_eq!(runs[0].finished_at, Some(NOW));
    assert_eq!(runs[0].error, "");
    assert_eq!(
        stats(&runs[0]),
        json!({"steps": [{"name": "grab", "status": "ok", "summary": format!("added: {T10}")}],
            "added": 1, "adopted": 0, "dispatch_failed": 0, "releases_seen": 0})
    );
    assert_eq!(
        decisions(&st),
        [(g.run_id, H10.to_owned(), Some(SERIES), "picked".to_owned())]
    );
}

#[test]
fn a_second_grab_adds_nothing() {
    let (mut st, _dir) = world("again");
    let src = source();
    let svc = service(&src);
    let eng = FakeEngine::new();
    let d = dispatcher(&eng, None);
    svc.grab(&mut st, &d, SERIES, H10, &GrabOptions::default())
        .expect("first grab");
    eng.take_calls();
    let g = svc
        .grab(&mut st, &d, SERIES, H10, &GrabOptions::default())
        .expect("second grab");
    assert_ne!(g.entry.action, Action::Added);
    assert!(adds(&eng.calls()).is_empty(), "no second add");
    assert!(g.requested.is_empty());
    assert_eq!(
        store::list_downloads(st.conn()).expect("downloads").len(),
        1
    );
}

#[test]
fn a_release_outside_the_last_search_is_refused() {
    let (mut st, _dir) = world("nosearch");
    let src = source();
    let svc = service(&src);
    let eng = FakeEngine::new();
    let d = dispatcher(&eng, None);
    let hash = "ffffffffffffffffffffffffffffffffffffffff";
    let err = svc
        .grab(&mut st, &d, SERIES, hash, &GrabOptions::default())
        .expect_err("not in the search");
    assert!(matches!(err, manual::Error::NoSearch), "{err:?}");
    assert_eq!(
        err.to_string(),
        "manual: no recent search holds this release; search again"
    );
    // No search kept at all: the same.
    st.conn()
        .execute("DELETE FROM kv_cache", [])
        .expect("forget the search");
    let err = svc
        .grab(&mut st, &d, SERIES, H10, &GrabOptions::default())
        .expect_err("no search");
    assert!(matches!(err, manual::Error::NoSearch), "{err:?}");
    assert!(eng.calls().is_empty());
    assert!(run_rows(&st).is_empty());
}

#[test]
fn an_unidentified_release_is_not_grabbable() {
    let (mut st, _dir) = world("unidentified");
    let src = source();
    let svc = service(&src);
    let eng = FakeEngine::new();
    let d = dispatcher(&eng, None);
    let err = svc
        .grab(&mut st, &d, SERIES, HX, &GrabOptions::default())
        .expect_err("not grabbable");
    assert!(matches!(err, manual::Error::NotGrabbable), "{err:?}");
    assert_eq!(
        err.to_string(),
        "manual: the release is not identified as this series, or its episodes are unknown; \
         pin it to the series first"
    );
    assert!(eng.calls().is_empty());
    assert!(run_rows(&st).is_empty());
}

#[test]
fn held_episodes_need_confirm_and_are_requested_again() {
    let (mut st, _dir) = world("held");
    let src = source();
    let svc = service(&src);
    ledger::skip(&mut st, SERIES, &[12], "", NOW - 60).expect("skip 12");
    let res = svc.last(&mut st, SERIES).expect("search");
    let hit = res
        .hits
        .iter()
        .find(|h| h.release.info_hash == H12)
        .expect("hit 12");
    assert!(!hit.held.is_empty(), "episode 12 is held");

    let eng = FakeEngine::new();
    let d = dispatcher(&eng, None);
    let err = svc
        .grab(&mut st, &d, SERIES, H12, &GrabOptions::default())
        .expect_err("needs confirm");
    assert!(matches!(err, manual::Error::NeedsConfirm), "{err:?}");
    assert_eq!(
        err.to_string(),
        "confirmation required: the release covers episodes you skipped or blocked"
    );
    assert!(eng.calls().is_empty());
    assert!(run_rows(&st).is_empty());

    let g = svc
        .grab(
            &mut st,
            &d,
            SERIES,
            H12,
            &GrabOptions {
                confirm: true,
                episodes: Vec::new(),
            },
        )
        .expect("confirmed grab");
    assert_eq!(g.entry.action, Action::Added);
    assert_eq!(g.requested, [12]);
    assert_eq!(adds(&eng.calls()).len(), 1);
    let h = history(&st, 12);
    assert!(
        h.contains(&(
            "skipped".to_owned(),
            "wanted".to_owned(),
            "user".to_owned(),
            format!("grabbed manually: {T12}")
        )),
        "{h:?}"
    );
    let state: String = st
        .conn()
        .query_row(
            "SELECT state FROM episode_state WHERE series_id = ?1 AND episode = 12",
            [SERIES],
            |r| r.get(0),
        )
        .expect("state of 12");
    assert_eq!(state, "downloading", "the reconcile after the request");
}

#[test]
fn low_space_refuses_before_anything_is_recorded() {
    let (mut st, dir) = world("low");
    let src = source();
    let svc = service(&src);
    let free: Free = Arc::new(|_: &Path| Ok(0));
    let guard = Guard {
        min: 5 << 30,
        dirs: vec![dir],
        free,
    };
    let eng = FakeEngine::new();
    let d = dispatcher(&eng, Some(&guard));
    let err = svc
        .grab(&mut st, &d, SERIES, H10, &GrabOptions::default())
        .expect_err("low space");
    let reason = guard.status(st.conn()).reason();
    assert!(
        matches!(&err, manual::Error::LowSpace(r) if *r == reason),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        format!("manual: free space is low; downloads are paused until it recovers ({reason})")
    );
    assert!(eng.calls().is_empty());
    assert!(run_rows(&st).is_empty());
    assert!(
        store::list_downloads(st.conn())
            .expect("downloads")
            .is_empty()
    );
}
