//! The managed engine's tick (#109, step 9), ported from mimamori v0.1.0
//! `internal/client/embedded/rules.go` (`tick`, `stallLocked`, `queueLocked`,
//! `seedingDoneLocked`, `finishSeeding`) and `adapter.go` (`finishedFrom`), over `FakeEngine`.
//! The `queue` and `seeding_done` rows of `testdata/go-oracle/engine_rules.json` run through
//! `tick`: the held torrents are the paused ones, and a torrent done seeding is stopped.
//!
//! Intended differences from Go, and only these (`GO_ONLY`):
//! - The stall action is `pause` then `resume` of the inner engine (Go: `AddPeers` and
//!   `ModifyTrackers`); librqbit has no public way to add peers or re-announce.
//! - The stall's quiet time counts from the last growth of verified bytes (`have_bytes`), not
//!   of bytes read.
//! - Seeding never deletes files: `Remove` removes the torrent without its files.

mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use common::engine_fake::{Call, FakeEngine, status};
use mimamori_service::anilist::Now;
use mimamori_service::engine::managed::{
    EngineSettings, ManagedEngine, ManagedOptions, SeedAction,
};
use mimamori_service::engine::{CLIENT_STATE_REFUSED, State, TorrentEngine, TorrentStatus};
use mimamori_service::store::{self, EngineTorrent, Store};
use serde::Deserialize;

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 3] = [
    "stall action: pause then resume instead of AddPeers/ModifyTrackers",
    "stall quiet time: from the last growth of have_bytes, not of bytes read",
    "seeding: Remove keeps the files",
];

const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const T0: i64 = 1_792_411_200;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-tick-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// A clock the test moves (Unix seconds).
fn clock(at: i64) -> (Arc<AtomicI64>, Now) {
    let t = Arc::new(AtomicI64::new(at));
    let read = Arc::clone(&t);
    let now: Now = Arc::new(move || {
        Duration::from_secs(u64::try_from(read.load(Ordering::SeqCst)).expect("clock"))
    });
    (t, now)
}

struct Env {
    fake: Arc<FakeEngine>,
    eng: Arc<ManagedEngine>,
    /// The test's own connection to the engine's database file (`None`: in memory).
    view: Option<Store>,
    clock: Arc<AtomicI64>,
}

impl Env {
    fn at(&self, t: i64) {
        self.clock.store(t, Ordering::SeqCst);
    }

    fn tick_at(&self, t: i64) {
        self.at(t);
        self.eng.tick().expect("tick");
    }

    fn row(&self, hash: &str) -> Option<EngineTorrent> {
        let view = self.view.as_ref().expect("a file store");
        store::list_engine_torrents(view.conn())
            .expect("rows")
            .into_iter()
            .find(|r| r.info_hash == hash)
    }

    fn listed(&self, hash: &str) -> Option<TorrentStatus> {
        self.eng
            .list()
            .expect("list")
            .into_iter()
            .find(|s| s.hash == hash)
    }
}

fn seed_store(st: &Store, rows: &[EngineTorrent], downloads: &[(&str, &str)]) {
    st.conn()
        .execute("INSERT INTO series (id, updated_at) VALUES (7, 0)", [])
        .expect("series 7");
    for r in rows {
        store::upsert_engine_torrent(st.conn(), r).expect("seed row");
    }
    for (hash, state) in downloads {
        st.conn()
            .execute(
                "INSERT INTO downloads (infohash, series_id, state, added_at, save_path)
                 VALUES (?1, 7, ?2, 0, '/library/Show')",
                [hash, state],
            )
            .expect("seed download");
    }
}

/// Starts a managed engine at `T0` over `fake` with `rows` (and `downloads` rows: hash, state)
/// on a database file the test can read (`file`) or in memory.
fn start(
    name: &str,
    file: bool,
    settings: EngineSettings,
    rows: &[EngineTorrent],
    downloads: &[(&str, &str)],
    fake: FakeEngine,
) -> Env {
    let (clock, now) = clock(T0);
    let (st, view) = if file {
        let path = temp_dir(name).join("mimamori.db");
        let view = Store::open(&path).expect("open view");
        seed_store(&view, rows, downloads);
        (Store::open(&path).expect("open engine store"), Some(view))
    } else {
        let st = Store::open_in_memory().expect("store");
        seed_store(&st, rows, downloads);
        (st, None)
    };
    let fake = Arc::new(fake);
    let inner: Arc<dyn TorrentEngine> = fake.clone();
    let (eng, errors) =
        ManagedEngine::start(inner, st, ManagedOptions { settings, now }).expect("start");
    assert!(errors.is_empty(), "{name}: start: {errors:?}");
    Env {
        fake,
        eng: Arc::new(eng),
        view,
        clock,
    }
}

fn row(hash: &str, added_at: i64) -> EngineTorrent {
    EngineTorrent {
        info_hash: hash.to_owned(),
        series_id: None,
        name: String::new(),
        link: format!("magnet:?xt=urn:btih:{hash}"),
        torrent: None,
        save_path: "/library/Show".to_owned(),
        stopped: false,
        seeded: false,
        uploaded: 0,
        added_at,
        completed_at: None,
    }
}

/// An inner torrent that downloads: `Downloading`, metadata known.
fn downloading(hash: &str) -> TorrentStatus {
    let mut s = status(hash, hash, "/library/Show", None);
    (s.state, s.client_state) = (State::Downloading, "downloading".to_owned());
    s.total_bytes = 1000;
    s
}

/// An inner torrent with every piece: `Completed`, seeding.
fn complete(hash: &str, total: u64) -> TorrentStatus {
    let mut s = status(hash, hash, "/library/Show", None);
    (s.state, s.client_state, s.progress) = (State::Completed, "seeding".to_owned(), 1.0);
    (s.have_bytes, s.total_bytes) = (total, total);
    s
}

fn forever() -> EngineSettings {
    EngineSettings {
        seed_ratio: 0.0,
        seed_time: 0,
        ..EngineSettings::default()
    }
}

fn nudges(calls: &[Call], hash: &str) -> usize {
    calls
        .windows(2)
        .filter(|w| w[0] == Call::Pause(hash.to_owned()) && w[1] == Call::Resume(hash.to_owned()))
        .count()
}

// ---- totals ----

#[test]
fn totals_fold_the_live_counter_and_save_every_30_seconds() {
    let mut a = row(HASH_A, T0 - 100);
    a.uploaded = 1000;
    let fake = FakeEngine::new();
    fake.set(downloading(HASH_A));
    let env = start("totals", true, forever(), &[a], &[], fake);
    env.fake.update(HASH_A, |s| s.uploaded = 100);
    env.tick_at(T0);
    assert_eq!(env.listed(HASH_A).expect("listed").uploaded, 1100);
    assert_eq!(
        env.row(HASH_A).expect("row").uploaded,
        1100,
        "first change: saved at once"
    );
    env.fake.update(HASH_A, |s| s.uploaded = 150);
    env.tick_at(T0 + 10);
    assert_eq!(env.listed(HASH_A).expect("listed").uploaded, 1150);
    assert_eq!(
        env.row(HASH_A).expect("row").uploaded,
        1100,
        "saved at most every 30 s"
    );
    env.fake.update(HASH_A, |s| s.uploaded = 160);
    env.tick_at(T0 + 30);
    assert_eq!(env.row(HASH_A).expect("row").uploaded, 1160);
    // The counter went down: the torrent started again; count the new one whole.
    env.fake.update(HASH_A, |s| s.uploaded = 20);
    env.tick_at(T0 + 31);
    assert_eq!(env.listed(HASH_A).expect("listed").uploaded, 1180);
}

#[test]
fn completion_is_saved_at_once() {
    let fake = FakeEngine::new();
    fake.set(downloading(HASH_A));
    let env = start(
        "complete",
        true,
        forever(),
        &[row(HASH_A, T0 - 5)],
        &[],
        fake,
    );
    env.tick_at(T0);
    assert_eq!(env.row(HASH_A).expect("row").completed_at, None);
    env.fake.set(complete(HASH_A, 1000));
    env.tick_at(T0 + 3);
    assert_eq!(env.row(HASH_A).expect("row").completed_at, Some(T0 + 3));
    // Losing a piece later does not reset it.
    env.fake.set(downloading(HASH_A));
    env.tick_at(T0 + 4);
    env.fake.set(complete(HASH_A, 1000));
    env.tick_at(T0 + 5);
    assert_eq!(env.row(HASH_A).expect("row").completed_at, Some(T0 + 3));
}

// ---- stall nudge ----

#[test]
fn a_torrent_without_peers_is_nudged_after_a_minute() {
    let fake = FakeEngine::new();
    fake.set(downloading(HASH_A));
    let env = start(
        "stall-none",
        false,
        forever(),
        &[row(HASH_A, T0)],
        &[],
        fake,
    );
    env.tick_at(T0);
    env.fake.take_calls();
    env.tick_at(T0 + 59);
    assert_eq!(nudges(&env.fake.take_calls(), HASH_A), 0);
    env.tick_at(T0 + 60);
    assert_eq!(
        nudges(&env.fake.take_calls(), HASH_A),
        1,
        "pause, then resume"
    );
    env.tick_at(T0 + 61);
    env.tick_at(T0 + 119);
    assert_eq!(
        nudges(&env.fake.take_calls(), HASH_A),
        0,
        "a minute since the last nudge"
    );
    env.tick_at(T0 + 120);
    assert_eq!(nudges(&env.fake.take_calls(), HASH_A), 1);
    assert!(!env.fake.get(HASH_A).expect("inner").stopped);
}

#[test]
fn a_torrent_with_silent_peers_waits_five_times_as_long() {
    let fake = FakeEngine::new();
    let mut a = downloading(HASH_A);
    a.peers = 3;
    fake.set(a);
    let env = start(
        "stall-peers",
        false,
        forever(),
        &[row(HASH_A, T0)],
        &[],
        fake,
    );
    // Data keeps coming: never nudged.
    for i in 0..10 {
        env.fake.update(HASH_A, |s| s.have_bytes = 100 * (i + 1));
        env.tick_at(T0 + i64::try_from(i).expect("i") * 100);
    }
    assert_eq!(nudges(&env.fake.take_calls(), HASH_A), 0);
    // Quiet from T0 + 900 on.
    env.tick_at(T0 + 900 + 299);
    assert_eq!(nudges(&env.fake.take_calls(), HASH_A), 0);
    env.tick_at(T0 + 900 + 300);
    assert_eq!(nudges(&env.fake.take_calls(), HASH_A), 1);
}

#[test]
fn stopped_held_complete_and_metadata_torrents_are_not_nudged() {
    let fake = FakeEngine::new();
    let mut stopped = row(HASH_A, T0);
    stopped.stopped = true;
    let mut a = downloading(HASH_A);
    a.stopped = true;
    fake.set(a);
    let mut meta = status(HASH_B, HASH_B, "/library/Show", None);
    meta.client_state = "metadata".to_owned();
    fake.set(meta);
    let env = start(
        "stall-skip",
        false,
        forever(),
        &[stopped, row(HASH_B, T0)],
        &[],
        fake,
    );
    env.tick_at(T0);
    env.tick_at(T0 + 600);
    let calls = env.fake.take_calls();
    assert_eq!(
        nudges(&calls, HASH_A) + nudges(&calls, HASH_B),
        0,
        "{calls:?}"
    );
}

// ---- queue ----

#[test]
fn the_queue_holds_past_max_active_and_releases_in_order() {
    let fake = FakeEngine::new();
    fake.set(downloading(HASH_A));
    fake.set(downloading(HASH_B));
    let s = EngineSettings {
        max_active: 1,
        ..forever()
    };
    let env = start(
        "queue",
        false,
        s,
        &[row(HASH_B, T0 - 10), row(HASH_A, T0 - 5)],
        &[],
        fake,
    );
    env.tick_at(T0);
    // b was added first: a waits.
    assert!(env.fake.get(HASH_A).expect("a").stopped);
    assert!(!env.fake.get(HASH_B).expect("b").stopped);
    let a = env.listed(HASH_A).expect("a listed");
    assert_eq!(
        (a.state, a.client_state.as_str(), a.stopped),
        (State::Queued, "queued", false)
    );
    // b completes: a gets the slot.
    env.fake.set(complete(HASH_B, 1000));
    env.tick_at(T0 + 1);
    assert!(!env.fake.get(HASH_A).expect("a").stopped);
    assert_ne!(env.listed(HASH_A).expect("a listed").client_state, "queued");
    // No limit: nothing held.
    env.fake.set(downloading(HASH_B));
    env.eng.set_settings(forever()).expect("settings");
    env.tick_at(T0 + 2);
    assert!(!env.fake.get(HASH_A).expect("a").stopped);
}

#[test]
fn a_held_torrent_found_complete_seeds() {
    let fake = FakeEngine::new();
    fake.set(downloading(HASH_A));
    fake.set(downloading(HASH_B));
    let s = EngineSettings {
        max_active: 1,
        ..forever()
    };
    let rows = [row(HASH_B, T0 - 10), row(HASH_A, T0 - 5)];
    let env = start("held-complete", false, s, &rows, &[], fake);
    env.tick_at(T0);
    assert!(env.fake.get(HASH_A).expect("a").stopped, "a waits");
    // The check of the files already there finds a complete; b still downloads.
    env.fake.set(TorrentStatus {
        stopped: true,
        ..complete(HASH_A, 1000)
    });
    env.tick_at(T0 + 1);
    assert!(!env.fake.get(HASH_A).expect("a").stopped, "a seeds");
    assert_ne!(env.listed(HASH_A).expect("a listed").client_state, "queued");
}

// ---- seeding ----

#[test]
fn done_seeding_removes_without_files_once_dispatch_is_done() {
    let mut a = row(HASH_A, T0 - 100);
    (a.completed_at, a.uploaded) = (Some(T0 - 50), 1000);
    let fake = FakeEngine::new();
    fake.set(complete(HASH_A, 1000));
    let s = EngineSettings {
        seed_ratio: 1.0,
        seed_time: 0,
        seed_action: SeedAction::Remove,
        ..EngineSettings::default()
    };
    let env = start(
        "seed-remove",
        true,
        s,
        &[a],
        &[(HASH_A, "downloading")],
        fake,
    );
    env.tick_at(T0);
    assert!(
        env.fake.get(HASH_A).is_some(),
        "the dispatcher is not done with it"
    );
    // Done now, but asked at most every 30 seconds.
    let view = env.view.as_ref().expect("view");
    view.conn()
        .execute("UPDATE downloads SET state = 'completed'", [])
        .expect("complete download");
    env.tick_at(T0 + 29);
    assert!(env.fake.get(HASH_A).is_some());
    env.tick_at(T0 + 30);
    assert!(env.fake.get(HASH_A).is_none());
    assert!(env.fake.calls().contains(&Call::Remove {
        hash: HASH_A.to_owned(),
        delete_files: false
    }));
    assert!(env.row(HASH_A).is_none());
    assert!(env.listed(HASH_A).is_none());
}

#[test]
fn done_seeding_with_stop_pauses_and_marks_seeded() {
    let mut a = row(HASH_A, T0 - 100);
    a.completed_at = Some(T0 - 3600);
    let fake = FakeEngine::new();
    fake.set(complete(HASH_A, 1000));
    let s = EngineSettings {
        seed_ratio: 0.0,
        seed_time: 3600,
        seed_action: SeedAction::Stop,
        ..EngineSettings::default()
    };
    let env = start("seed-stop", true, s, &[a], &[], fake);
    env.tick_at(T0);
    assert!(env.row(HASH_A).expect("row").seeded);
    assert!(env.fake.get(HASH_A).expect("inner").stopped);
    assert!(env.listed(HASH_A).expect("listed").stopped);
    assert!(
        !env.row(HASH_A).expect("row").stopped,
        "not stopped by the owner"
    );
}

// ---- the oracle's rows through tick ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // the oracle's row shape
struct QueueTorrent {
    hash: String,
    added_at: i64,
    stopped: bool,
    completed: bool,
    refused: bool,
    /// The flag before the pass; the end state does not depend on it.
    #[allow(dead_code)]
    queued_before: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueWant {
    held: Vec<String>,
    running: Vec<String>,
    #[allow(dead_code)]
    queued: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueRow {
    case: String,
    max_active: u32,
    torrents: Vec<QueueTorrent>,
    want: QueueWant,
}

#[test]
fn oracle_queue_rows_hold_through_tick() {
    let o = common::oracle("engine_rules.json");
    let rows: Vec<QueueRow> = serde_json::from_value(o["queue"].clone()).expect("queue rows");
    assert!(rows.len() >= 300);
    let mut bad = Vec::new();
    for r in &rows {
        let fake = FakeEngine::new();
        let mut seed = Vec::new();
        for t in &r.torrents {
            let mut e = row(&t.hash, t.added_at);
            e.stopped = t.stopped;
            let mut s = if t.completed {
                e.completed_at = Some(t.added_at);
                complete(&t.hash, 1000)
            } else {
                downloading(&t.hash)
            };
            if t.refused {
                (s.state, s.client_state) = (State::Failed, CLIENT_STATE_REFUSED.to_owned());
                s.error = format!(
                    "/library/Show/{} already exists; the torrent would write over it",
                    t.hash
                );
            }
            s.stopped = t.stopped;
            fake.set(s);
            seed.push(e);
        }
        let s = EngineSettings {
            max_active: r.max_active,
            ..forever()
        };
        let env = start(&r.case, false, s, &seed, &[], fake);
        env.tick_at(T0);
        let held: BTreeSet<&str> = r.want.held.iter().map(String::as_str).collect();
        for h in r.want.held.iter().chain(&r.want.running) {
            let paused = env.fake.get(h).expect("inner").stopped;
            let want = held.contains(h.as_str());
            if paused != want {
                bad.push(format!("{}: {h} paused {paused}, want held {want}", r.case));
            }
            let listed = env.listed(h).expect("listed");
            if (listed.client_state == "queued") != want {
                bad.push(format!(
                    "{}: {h} listed {:?}, want held {want}",
                    r.case, listed.client_state
                ));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.iter().take(8).cloned().collect::<Vec<_>>().join("\n")
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeedRow {
    case: String,
    length: u64,
    uploaded: i64,
    completed_at: i64,
    now: i64,
    ratio: f64,
    seed_time_s: i64,
    want: bool,
}

#[test]
fn oracle_seeding_rows_stop_through_tick() {
    let o = common::oracle("engine_rules.json");
    let rows: Vec<SeedRow> =
        serde_json::from_value(o["seeding_done"].clone()).expect("seeding rows");
    assert!(rows.len() >= 700);
    let mut bad = Vec::new();
    for r in &rows {
        let mut e = row(HASH_A, r.completed_at - 1);
        (e.completed_at, e.uploaded) = (Some(r.completed_at), r.uploaded);
        let fake = FakeEngine::new();
        fake.set(complete(HASH_A, r.length));
        let s = EngineSettings {
            seed_ratio: r.ratio,
            seed_time: r.seed_time_s,
            seed_action: SeedAction::Stop,
            ..EngineSettings::default()
        };
        let env = start(&r.case, false, s, &[e], &[], fake);
        env.tick_at(r.now);
        let stopped = env.fake.get(HASH_A).expect("inner").stopped;
        let listed = env.listed(HASH_A).expect("listed").stopped;
        if (stopped, listed) != (r.want, r.want) {
            bad.push(format!(
                "{}: inner stopped {stopped}, listed stopped {listed}, want {}",
                r.case, r.want
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.iter().take(8).cloned().collect::<Vec<_>>().join("\n")
    );
    assert_eq!(GO_ONLY.len(), 3);
}

// ---- the ticker ----

#[test]
fn the_ticker_ticks_until_dropped() {
    let fake = FakeEngine::new();
    fake.set(downloading(HASH_A));
    let env = start("ticker", false, forever(), &[row(HASH_A, T0)], &[], fake);
    env.fake.take_calls();
    let ticker = env.eng.spawn_ticker(Duration::from_millis(10));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !env.fake.calls().contains(&Call::List) {
        assert!(Instant::now() < deadline, "the ticker never ticked");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(ticker);
    env.fake.take_calls();
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        env.fake.calls().is_empty(),
        "ticks after the ticker was dropped"
    );
}
