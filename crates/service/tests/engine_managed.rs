//! The managed engine (#109, step 9): the `engine_torrents` rows, the engine settings and the
//! delegation to the inner engine, ported from mimamori v0.1.0
//! `internal/client/embedded` (`adapter.go` settings, `engine.go` `restore`, `Add`,
//! `setStopped`, `removeLocked`, `mayDownloadLocked`) and `internal/store/embedded.go`. The
//! inner engine is `FakeEngine`; the tick (totals, stall nudge, queue, seeding) is
//! `engine_tick.rs`.
//!
//! Intended differences from Go: the settings are the desktop's keys (`engine.*`), read from
//! the settings table; proxy, bind, encryption and category settings are gone; tags become
//! `series_id`; kept files become `reuse_files` (every re-add after a restart reuses files).

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use common::absolute;
use common::engine_fake::{Call, FakeEngine, Op, status};
use mimamori_service::anilist::Now;
use mimamori_service::engine::librqbit::LibrqbitOptions;
use mimamori_service::engine::managed::{
    EngineSettings, ManagedEngine, ManagedOptions, SETTING_DHT, SETTING_DOWNLOAD_LIMIT,
    SETTING_LISTEN_PORT, SETTING_MAX_ACTIVE, SETTING_SEED_ACTION, SETTING_SEED_RATIO,
    SETTING_SEED_TIME, SETTING_UPLOAD_LIMIT, SETTING_UPNP, SeedAction,
};
use mimamori_service::engine::{AddRequest, Error, Limits, Source, State, TorrentEngine};
use mimamori_service::store::{self, EngineTorrent, Store};

const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HASH_C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const HASH_X: &str = "dddddddddddddddddddddddddddddddddddddddd";
const T0: i64 = 1_792_411_200;

/// A fresh, empty folder for one test.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-managed-{}-{name}", std::process::id()));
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

/// The test's view of the engine's database file and the engine's own connection.
struct Env {
    fake: Arc<FakeEngine>,
    eng: ManagedEngine,
    view: Store,
    errors: Vec<String>,
}

fn rows(view: &Store) -> Vec<EngineTorrent> {
    store::list_engine_torrents(view.conn()).expect("list rows")
}

fn row(view: &Store, hash: &str) -> Option<EngineTorrent> {
    rows(view).into_iter().find(|r| r.info_hash == hash)
}

/// Starts a managed engine over `fake` on a database file holding `seed` rows.
fn start(name: &str, settings: EngineSettings, seed: &[EngineTorrent], fake: FakeEngine) -> Env {
    let dir = temp_dir(name);
    let path = dir.join("mimamori.db");
    let view = Store::open(&path).expect("open view");
    view.conn()
        .execute("INSERT INTO series (id, updated_at) VALUES (7, 0)", [])
        .expect("series 7");
    for r in seed {
        store::upsert_engine_torrent(view.conn(), r).expect("seed row");
    }
    let fake = Arc::new(fake);
    let inner: Arc<dyn TorrentEngine> = fake.clone();
    let (_, now) = clock(T0);
    let (eng, errors) = ManagedEngine::start(
        inner,
        Store::open(&path).expect("open engine store"),
        ManagedOptions { settings, now },
    )
    .expect("start");
    Env {
        fake,
        eng,
        view,
        errors,
    }
}

fn engine_row(hash: &str, added_at: i64) -> EngineTorrent {
    EngineTorrent {
        info_hash: hash.to_owned(),
        series_id: None,
        name: format!("name {}", &hash[..4]),
        link: format!("magnet:?xt=urn:btih:{hash}"),
        torrent: None,
        save_path: absolute("/library/Show"),
        stopped: false,
        seeded: false,
        uploaded: 0,
        added_at,
        completed_at: None,
    }
}

fn magnet_add(hash: &str) -> AddRequest {
    AddRequest {
        info_hash: hash.to_owned(),
        source: Source::Link(format!(
            "magnet:?xt=urn:btih:{hash}&dn=%5BGrp%5D%20Show%20-%2001"
        )),
        save_path: PathBuf::from(absolute("/library/Show")),
        series_id: None,
        paused: false,
        reuse_files: false,
    }
}

fn adds(calls: &[Call]) -> Vec<AddRequest> {
    calls
        .iter()
        .filter_map(|c| match c {
            Call::Add(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn settings(max_active: u32) -> EngineSettings {
    EngineSettings {
        max_active,
        ..EngineSettings::default()
    }
}

// ---- settings ----

#[test]
fn production_options_follow_the_settings() {
    let s = EngineSettings {
        listen_port: 51_413,
        upnp: false,
        dht: false,
        download_limit: 1_000,
        upload_limit: 2_000,
        ..EngineSettings::default()
    };
    let dir = PathBuf::from("/data/engine");
    let o = LibrqbitOptions::production(dir.clone(), &s);
    assert_eq!(
        o,
        LibrqbitOptions {
            data_dir: dir,
            listen: "[::]:51413".parse().expect("addr"),
            upnp: false,
            dht: false,
            trackers: true,
            local_discovery: true,
            persistence: true,
            limits: Limits {
                download_bps: 1_000,
                upload_bps: 2_000,
            },
            peers: Vec::new(),
        }
    );
    assert_eq!(s.limits(), o.limits);
    let d = LibrqbitOptions::production(PathBuf::from("/x"), &EngineSettings::default());
    assert_eq!(d.listen, "[::]:6881".parse().expect("addr"));
    assert!(d.upnp && d.dht);
}

#[test]
fn settings_defaults_are_the_desktops() {
    let st = Store::open_in_memory().expect("store");
    let want = EngineSettings {
        max_active: 5,
        seed_ratio: 1.0,
        seed_time: 604_800,
        seed_action: SeedAction::Remove,
        listen_port: 6881,
        upnp: true,
        dht: true,
        download_limit: 0,
        upload_limit: 0,
    };
    assert_eq!(EngineSettings::read(st.conn()).expect("read"), want);
    assert_eq!(EngineSettings::default(), want);
    // Go's defaults (engine_rules.json "constants"), seed action included.
    let c = &common::oracle("engine_rules.json")["constants"][0];
    assert_eq!(
        i64::from(want.max_active),
        c["default_max_active"].as_i64().expect("max")
    );
    assert_eq!(
        want.seed_time,
        c["default_seed_time_s"].as_i64().expect("time")
    );
    assert_eq!(
        SeedAction::Remove.as_str(),
        c["default_seed_action"].as_str().expect("action")
    );
    assert_eq!(SeedAction::parse("stop"), Some(SeedAction::Stop));
    assert_eq!(SeedAction::parse("remove"), Some(SeedAction::Remove));
    assert_eq!(SeedAction::parse("pause"), None);
    // A null value is the default.
    store::set_setting_raw(st.conn(), SETTING_MAX_ACTIVE, "null", 0).expect("set");
    assert_eq!(EngineSettings::read(st.conn()).expect("read"), want);
}

#[test]
fn settings_read_every_key() {
    let st = Store::open_in_memory().expect("store");
    for (k, v) in [
        (SETTING_MAX_ACTIVE, "0"),
        (SETTING_SEED_RATIO, "2.5"),
        (SETTING_SEED_TIME, "0"),
        (SETTING_SEED_ACTION, "\"stop\""),
        (SETTING_LISTEN_PORT, "51413"),
        (SETTING_UPNP, "false"),
        (SETTING_DHT, "false"),
        (SETTING_DOWNLOAD_LIMIT, "1048576"),
        (SETTING_UPLOAD_LIMIT, "65536"),
    ] {
        store::set_setting_raw(st.conn(), k, v, 0).expect("set");
    }
    let s = EngineSettings::read(st.conn()).expect("read");
    assert_eq!(
        s,
        EngineSettings {
            max_active: 0,
            seed_ratio: 2.5,
            seed_time: 0,
            seed_action: SeedAction::Stop,
            listen_port: 51413,
            upnp: false,
            dht: false,
            download_limit: 1_048_576,
            upload_limit: 65_536,
        }
    );
    assert_eq!(
        s.limits(),
        Limits {
            download_bps: 1_048_576,
            upload_bps: 65_536
        }
    );
    // A whole-number ratio is a ratio.
    store::set_setting_raw(st.conn(), SETTING_SEED_RATIO, "1", 0).expect("set");
    assert!((EngineSettings::read(st.conn()).expect("read").seed_ratio - 1.0).abs() < 1e-12);
}

#[test]
fn settings_reject_wrong_types_and_ranges() {
    for (k, v) in [
        (SETTING_MAX_ACTIVE, "\"5\""),
        (SETTING_MAX_ACTIVE, "2.5"),
        (SETTING_SEED_RATIO, "\"1\""),
        (SETTING_SEED_TIME, "\"7d\""),
        (SETTING_SEED_ACTION, "3"),
        (SETTING_LISTEN_PORT, "true"),
        (SETTING_UPNP, "\"yes\""),
        (SETTING_DHT, "1"),
        (SETTING_DOWNLOAD_LIMIT, "\"1 MiB\""),
    ] {
        let st = Store::open_in_memory().expect("store");
        store::set_setting_raw(st.conn(), k, v, 0).expect("set");
        match EngineSettings::read(st.conn()) {
            Err(store::Error::Json(_)) => {}
            other => panic!("{k} = {v}: {other:?}, want store::Error::Json"),
        }
    }
    for (k, v, text) in [
        (
            SETTING_MAX_ACTIVE,
            "-1",
            "engine.max_active: must be 0 (no limit) or more",
        ),
        (
            SETTING_SEED_RATIO,
            "-0.5",
            "engine.seed_ratio: must be 0 (no limit) or more",
        ),
        (
            SETTING_SEED_TIME,
            "-1",
            "engine.seed_time: must be 0 (no limit) or more",
        ),
        (
            SETTING_DOWNLOAD_LIMIT,
            "-1",
            "engine.download_limit: must be 0 (no limit) or more",
        ),
        (
            SETTING_UPLOAD_LIMIT,
            "-1",
            "engine.upload_limit: must be 0 (no limit) or more",
        ),
        (
            SETTING_LISTEN_PORT,
            "70000",
            "engine.listen_port: 70000 is not a port",
        ),
        (
            SETTING_LISTEN_PORT,
            "-1",
            "engine.listen_port: -1 is not a port",
        ),
        (
            SETTING_SEED_ACTION,
            "\"pause\"",
            "engine.seed_action: \"pause\" is not stop or remove",
        ),
    ] {
        let st = Store::open_in_memory().expect("store");
        store::set_setting_raw(st.conn(), k, v, 0).expect("set");
        match EngineSettings::read(st.conn()) {
            Err(store::Error::Invalid(m)) => assert_eq!(m, text, "{k} = {v}"),
            other => panic!("{k} = {v}: {other:?}, want Invalid({text:?})"),
        }
    }
}

// ---- add, list ----

#[test]
fn add_writes_the_row_then_adds() {
    let env = start("add", settings(5), &[], FakeEngine::new());
    let mut req = magnet_add(HASH_A);
    req.series_id = Some(7);
    env.eng.add(&req).expect("add");
    let r = row(&env.view, HASH_A).expect("row");
    assert_eq!(r.series_id, Some(7));
    assert_eq!(r.name, "[Grp] Show - 01", "the magnet's dn, decoded");
    assert_eq!(
        r.link,
        format!("magnet:?xt=urn:btih:{HASH_A}&dn=%5BGrp%5D%20Show%20-%2001")
    );
    assert_eq!(r.torrent, None);
    assert_eq!(r.save_path, absolute("/library/Show"));
    assert!(!r.stopped && !r.seeded);
    assert_eq!((r.uploaded, r.added_at, r.completed_at), (0, T0, None));
    assert_eq!(adds(&env.fake.calls()), vec![req]);
    let listed = env.eng.list().expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].hash, HASH_A);
    assert_eq!(listed[0].series_id, Some(7));
    assert!(!listed[0].stopped);

    // A .torrent: the file is kept, no link; a paused add is stopped.
    // The fake needs no bencode: an unregistered file is the request's hash.
    let bytes = b"d4:infod4:name4:showee".to_vec();
    let file = AddRequest {
        info_hash: HASH_B.to_owned(),
        source: Source::File(bytes.clone()),
        save_path: PathBuf::from(absolute("/library/Show")),
        series_id: None,
        paused: true,
        reuse_files: false,
    };
    env.eng.add(&file).expect("add file");
    let r = row(&env.view, HASH_B).expect("row b");
    assert_eq!(r.torrent, Some(bytes));
    assert_eq!(r.link, "");
    assert!(r.stopped);
    let b = env
        .eng
        .list()
        .expect("list")
        .into_iter()
        .find(|s| s.hash == HASH_B)
        .expect("b listed");
    assert!(b.stopped);
}

#[test]
fn add_failure_leaves_no_row() {
    let env = start("add-fails", settings(5), &[], FakeEngine::new());
    env.fake.fail(Op::Add, Some("boom".to_owned()));
    match env.eng.add(&magnet_add(HASH_A)) {
        Err(Error::Failed(m)) => assert_eq!(m, "boom"),
        other => panic!("add: {other:?}"),
    }
    assert!(rows(&env.view).is_empty());
    assert!(env.eng.list().expect("list").is_empty());
}

#[test]
fn add_again_keeps_the_row_and_adopts_the_series() {
    let env = start("add-again", settings(5), &[], FakeEngine::new());
    env.eng.add(&magnet_add(HASH_A)).expect("add");
    let first = row(&env.view, HASH_A).expect("row");
    let mut again = magnet_add(HASH_A);
    again.series_id = Some(7);
    env.eng.add(&again).expect("add again");
    let r = row(&env.view, HASH_A).expect("row");
    assert_eq!(r.series_id, Some(7));
    assert_eq!(r.added_at, first.added_at);
    assert_eq!(rows(&env.view).len(), 1);
}

#[test]
fn a_full_queue_adds_paused_and_lists_queued() {
    let env = start("queue-add", settings(1), &[], FakeEngine::new());
    env.eng.add(&magnet_add(HASH_A)).expect("add a");
    env.eng.add(&magnet_add(HASH_B)).expect("add b");
    let reqs = adds(&env.fake.calls());
    assert_eq!(reqs.len(), 2);
    assert!(!reqs[0].paused, "a takes the one slot");
    assert!(reqs[1].paused, "b is held: added paused");
    let b = row(&env.view, HASH_B).expect("row b");
    assert!(!b.stopped, "held is not stopped by the owner");
    let listed = env.eng.list().expect("list");
    let b = listed.iter().find(|s| s.hash == HASH_B).expect("b listed");
    assert_eq!(
        (b.state, b.client_state.as_str(), b.stopped),
        (State::Queued, "queued", false)
    );
    assert!(!env.fake.get(HASH_A).expect("inner a").stopped);
}

#[test]
fn a_row_the_start_could_not_restore_is_added_into_the_queue() {
    let mut b = engine_row(HASH_B, T0 - 30);
    b.link = String::new(); // neither file nor link: the start cannot add it
    let a = engine_row(HASH_A, T0 - 40);
    let env = start("queue-restore", settings(1), &[a, b], FakeEngine::new());
    assert_eq!(env.errors.len(), 1, "{:?}", env.errors);
    env.eng.add(&magnet_add(HASH_B)).expect("add b");
    let reqs = adds(&env.fake.calls());
    assert!(reqs.last().expect("an add").paused, "a has the one slot");
    let listed = env.eng.list().expect("list");
    let b = listed.iter().find(|s| s.hash == HASH_B).expect("b listed");
    assert_eq!((b.state, b.stopped), (State::Queued, false));
}

#[test]
fn list_shows_only_rows_with_their_totals() {
    let mut a = engine_row(HASH_A, T0 - 10);
    a.uploaded = 1000;
    a.series_id = Some(7);
    let mut c = engine_row(HASH_C, T0 - 5);
    c.seeded = true;
    c.completed_at = Some(T0 - 5);
    let fake = FakeEngine::new();
    let mut sa = status(HASH_A, "a", &absolute("/library/Show"), None);
    sa.uploaded = 50;
    fake.set(sa);
    let mut sc = status(HASH_C, "c", &absolute("/library/Show"), None);
    (sc.state, sc.progress, sc.stopped) = (State::Completed, 1.0, true);
    fake.set(sc);
    let env = start("list", settings(5), &[a, c], fake);
    // An inner torrent without a row appearing later is not ours.
    env.fake.set(status(HASH_X, "x", "/elsewhere", None));
    let listed = env.eng.list().expect("list");
    let hashes: Vec<&str> = listed.iter().map(|s| s.hash.as_str()).collect();
    assert_eq!(hashes, vec![HASH_A, HASH_C]);
    // The row's series and total (the tick folds the live counter in, not list).
    assert_eq!(listed[0].series_id, Some(7));
    assert_eq!(listed[0].uploaded, 1000);
    // Seeded is listed stopped.
    assert!(listed[1].stopped);
}

// ---- pause, resume, remove ----

#[test]
fn pause_and_resume_set_the_row() {
    let env = start("pause", settings(5), &[], FakeEngine::new());
    env.eng.add(&magnet_add(HASH_A)).expect("add");
    env.fake.take_calls();
    env.eng.pause(HASH_A).expect("pause");
    assert!(row(&env.view, HASH_A).expect("row").stopped);
    assert!(env.fake.get(HASH_A).expect("inner").stopped);
    assert!(env.eng.list().expect("list")[0].stopped);
    env.eng.resume(HASH_A).expect("resume");
    assert!(!row(&env.view, HASH_A).expect("row").stopped);
    assert!(!env.fake.get(HASH_A).expect("inner").stopped);
    let calls = env.fake.take_calls();
    assert!(calls.contains(&Call::Pause(HASH_A.to_owned())));
    assert!(calls.contains(&Call::Resume(HASH_A.to_owned())));
    // Without a row: not found, also when the inner engine has it.
    env.fake.set(status(HASH_X, "x", "/elsewhere", None));
    assert!(matches!(env.eng.pause(HASH_X), Err(Error::NotFound(_))));
    assert!(matches!(env.eng.resume(HASH_B), Err(Error::NotFound(_))));
}

#[test]
fn resume_into_a_full_queue_stays_held() {
    let env = start("resume-held", settings(1), &[], FakeEngine::new());
    let mut b = magnet_add(HASH_B);
    b.paused = true;
    env.eng.add(&b).expect("add b stopped");
    env.eng.add(&magnet_add(HASH_A)).expect("add a");
    env.fake.take_calls();
    env.eng.resume(HASH_B).expect("resume b");
    assert!(!row(&env.view, HASH_B).expect("row").stopped);
    assert!(
        !env.fake
            .take_calls()
            .contains(&Call::Resume(HASH_B.to_owned())),
        "b waits for a slot: the inner torrent stays paused"
    );
    assert!(env.fake.get(HASH_B).expect("inner b").stopped);
    let listed = env.eng.list().expect("list");
    let lb = listed.iter().find(|s| s.hash == HASH_B).expect("b listed");
    assert_eq!(
        (lb.state, lb.client_state.as_str(), lb.stopped),
        (State::Queued, "queued", false)
    );
}

#[test]
fn remove_drops_the_torrent_then_the_row() {
    let env = start("remove", settings(5), &[], FakeEngine::new());
    env.eng.add(&magnet_add(HASH_A)).expect("add");
    env.eng.add(&magnet_add(HASH_B)).expect("add b");
    env.fake.take_calls();
    env.eng.remove(HASH_A, true).expect("remove");
    assert!(env.fake.take_calls().contains(&Call::Remove {
        hash: HASH_A.to_owned(),
        delete_files: true
    }));
    assert!(row(&env.view, HASH_A).is_none());
    assert!(env.fake.get(HASH_A).is_none());
    // Unknown: Ok.
    env.eng.remove(HASH_C, false).expect("remove unknown");
    // A failed inner remove keeps the row.
    env.fake.fail(Op::Remove, Some("busy".to_owned()));
    assert!(env.eng.remove(HASH_B, false).is_err());
    assert!(row(&env.view, HASH_B).is_some());
}

// ---- start (Go's restore), settings, close ----

#[test]
fn start_restores_rows_and_drops_strangers() {
    let torrent = b"d4:infod4:name1:aee".to_vec();
    let mut a = engine_row(HASH_A, T0 - 40);
    (a.torrent, a.link, a.stopped) = (Some(torrent.clone()), String::new(), true);
    let b = engine_row(HASH_B, T0 - 30);
    let mut c = engine_row(HASH_C, T0 - 20);
    c.link = String::new(); // neither file nor link: cannot be added again
    let fake = FakeEngine::new();
    fake.set(status(HASH_X, "x", "/elsewhere", None));
    let s = EngineSettings {
        download_limit: 100,
        upload_limit: 50,
        ..EngineSettings::default()
    };
    let env = start("restore", s, &[a, b.clone(), c], fake);
    let calls = env.fake.calls();
    assert!(calls.contains(&Call::Remove {
        hash: HASH_X.to_owned(),
        delete_files: false
    }));
    assert!(calls.contains(&Call::SetLimits(Limits {
        download_bps: 100,
        upload_bps: 50
    })));
    let reqs = adds(&calls);
    let ra = reqs
        .iter()
        .find(|r| r.info_hash == HASH_A)
        .expect("a added again");
    assert_eq!(ra.source, Source::File(torrent));
    assert!(ra.paused && ra.reuse_files);
    let rb = reqs
        .iter()
        .find(|r| r.info_hash == HASH_B)
        .expect("b added again");
    assert_eq!(rb.source, Source::Link(b.link.clone()));
    assert!(!rb.paused && rb.reuse_files);
    assert_eq!(rb.save_path, PathBuf::from(absolute("/library/Show")));
    // c failed: reported, its row kept; the others started.
    assert_eq!(env.errors.len(), 1, "{:?}", env.errors);
    assert!(env.errors[0].contains(HASH_C), "{:?}", env.errors);
    assert!(row(&env.view, HASH_C).is_some());
    let listed: Vec<String> = env
        .eng
        .list()
        .expect("list")
        .into_iter()
        .map(|s| s.hash)
        .collect();
    assert!(listed.contains(&HASH_A.to_owned()) && listed.contains(&HASH_B.to_owned()));
    assert!(!listed.contains(&HASH_X.to_owned()));
}

#[test]
fn set_settings_applies_the_limits() {
    let env = start("settings", settings(5), &[], FakeEngine::new());
    env.fake.take_calls();
    let s = EngineSettings {
        download_limit: 7,
        upload_limit: 9,
        ..EngineSettings::default()
    };
    env.eng.set_settings(s).expect("set settings");
    let want = Limits {
        download_bps: 7,
        upload_bps: 9,
    };
    assert!(env.fake.take_calls().contains(&Call::SetLimits(want)));
    assert_eq!(env.fake.limits(), want);
}

#[test]
fn close_shuts_the_inner_engine() {
    let env = start("close", settings(5), &[], FakeEngine::new());
    env.eng.close().expect("close");
    assert!(env.fake.closed());
    assert!(matches!(env.eng.list(), Err(Error::Closed)));
    assert!(matches!(
        env.eng.add(&magnet_add(HASH_A)),
        Err(Error::Closed)
    ));
    env.eng.close().expect("close twice");
}
