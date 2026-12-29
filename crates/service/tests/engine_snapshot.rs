//! The Downloads screen's view of the managed engine (step 10): `ManagedEngine::snapshot`,
//! `pause_all` and `resume_all`, over the step-9 `FakeEngine`.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use common::engine_fake::FakeEngine;
use mimamori_service::anilist::Now;
use mimamori_service::engine::managed::{
    EngineSettings, ManagedEngine, ManagedOptions, RowState, Snapshot, TorrentRow,
};
use mimamori_service::engine::{State, TorrentEngine};
use mimamori_service::store::{self, EngineTorrent, Store};

const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HASH_C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const HASH_D: &str = "dddddddddddddddddddddddddddddddddddddddd";
const T0: i64 = 1_792_411_200;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-snap-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn row(hash: &str, added_at: i64) -> EngineTorrent {
    EngineTorrent {
        info_hash: hash.to_owned(),
        series_id: Some(7),
        name: format!("name {}", &hash[..4]),
        link: format!("magnet:?xt=urn:btih:{hash}"),
        torrent: None,
        save_path: std::env::temp_dir().join("Show").display().to_string(),
        stopped: false,
        seeded: false,
        uploaded: 0,
        added_at,
        completed_at: None,
    }
}

/// A managed engine at `T0` over a fake, on a database holding A (downloading), B (finished an
/// hour ago, 300 bytes uploaded), C (paused by the owner) and D (failed).
fn start(name: &str) -> (Arc<FakeEngine>, ManagedEngine) {
    let path = temp_dir(name).join("mimamori.db");
    let view = Store::open(&path).expect("open view");
    view.conn()
        .execute("INSERT INTO series (id, updated_at) VALUES (7, 0)", [])
        .expect("series 7");
    let b = EngineTorrent {
        uploaded: 300,
        completed_at: Some(T0 - 3600),
        ..row(HASH_B, 200)
    };
    let c = EngineTorrent {
        stopped: true,
        ..row(HASH_C, 300)
    };
    for r in [row(HASH_A, 100), b, c, row(HASH_D, 400)] {
        store::upsert_engine_torrent(view.conn(), &r).expect("seed row");
    }
    let fake = Arc::new(FakeEngine::new());
    let inner: Arc<dyn TorrentEngine> = fake.clone();
    let now: Now = Arc::new(|| Duration::from_secs(u64::try_from(T0).expect("T0")));
    let settings = EngineSettings {
        seed_ratio: 1.5,
        seed_time: 86_400,
        download_limit: 5000,
        upload_limit: 0,
        ..EngineSettings::default()
    };
    let (eng, errors) = ManagedEngine::start(
        inner,
        Store::open(&path).expect("open engine store"),
        ManagedOptions { settings, now },
    )
    .expect("start");
    assert!(errors.is_empty(), "{errors:?}");
    fake.update(HASH_A, |t| {
        t.state = State::Downloading;
        "downloading".clone_into(&mut t.client_state);
        t.progress = 0.25;
        t.have_bytes = 50;
        t.total_bytes = 200;
        t.down_bps = 1000;
        t.up_bps = 10;
    });
    fake.update(HASH_B, |t| {
        t.state = State::Completed;
        "seeding".clone_into(&mut t.client_state);
        t.progress = 1.0;
        t.have_bytes = 200;
        t.total_bytes = 200;
        t.up_bps = 20;
    });
    fake.update(HASH_C, |t| t.state = State::Downloading);
    fake.update(HASH_D, |t| {
        t.state = State::Failed;
        "error".clone_into(&mut t.client_state);
        "boom".clone_into(&mut t.error);
    });
    (fake, eng)
}

fn by_hash<'a>(s: &'a Snapshot, hash: &str) -> &'a TorrentRow {
    s.rows
        .iter()
        .find(|r| r.infohash == hash)
        .unwrap_or_else(|| panic!("no row {hash}"))
}

#[test]
fn rows_states_ratio_and_totals() {
    let (_fake, eng) = start("rows");
    let s = eng.snapshot();
    assert_eq!(s.error, None);
    let order: Vec<&str> = s.rows.iter().map(|r| r.infohash.as_str()).collect();
    assert_eq!(order, vec![HASH_A, HASH_B, HASH_C, HASH_D], "by added_at");

    let a = by_hash(&s, HASH_A);
    assert_eq!(a.state, RowState::Downloading);
    assert_eq!(a.name, "name aaaa", "the row's name");
    assert_eq!(a.series_id, Some(7));
    assert!(!a.finished);
    assert!((a.progress - 0.25).abs() < 1e-9);
    assert_eq!((a.have_bytes, a.total_bytes), (50, 200));
    assert_eq!((a.down_bps, a.up_bps), (1000, 10));
    assert!(a.ratio.abs() < 1e-9);
    assert_eq!(a.seeded_secs, 0);

    let b = by_hash(&s, HASH_B);
    assert_eq!(b.state, RowState::Seeding);
    assert!(b.finished);
    // 300 uploaded / 200 total (core::engine::seeding_done's ratio).
    assert!((b.ratio - 1.5).abs() < 1e-9, "{}", b.ratio);
    assert!((b.seed_ratio_limit - 1.5).abs() < 1e-9);
    assert_eq!(b.seeded_secs, 3600);
    assert_eq!(b.seed_time_limit_secs, 86_400);

    assert_eq!(by_hash(&s, HASH_C).state, RowState::Paused);
    assert_eq!(
        by_hash(&s, HASH_D).state,
        RowState::Error("boom".to_owned())
    );

    assert_eq!((s.down_bps, s.up_bps), (1000, 30));
    assert_eq!(s.down_limit, Some(5000));
    assert_eq!(s.up_limit, None, "0 is no limit");
    assert!(!s.paused_all);
}

#[test]
fn a_held_torrent_is_queued() {
    let (fake, eng) = start("queued");
    fake.update(HASH_A, |t| t.state = State::Queued);
    assert_eq!(by_hash(&eng.snapshot(), HASH_A).state, RowState::Queued);
}

#[test]
fn pause_all_then_resume_all() {
    let (fake, eng) = start("pause");
    eng.pause_all().expect("pause all");
    let s = eng.snapshot();
    assert!(s.paused_all);
    for h in [HASH_A, HASH_B, HASH_C] {
        assert_eq!(by_hash(&s, h).state, RowState::Paused, "{h}");
    }
    assert_eq!(
        by_hash(&s, HASH_D).state,
        RowState::Error("boom".to_owned()),
        "an error shows over a pause"
    );
    assert!(fake.get(HASH_A).expect("A").stopped, "paused in the engine");

    eng.resume_all().expect("resume all");
    let s = eng.snapshot();
    assert!(!s.paused_all);
    assert_eq!(by_hash(&s, HASH_A).state, RowState::Downloading);
    assert_eq!(
        by_hash(&s, HASH_C).state,
        RowState::Downloading,
        "resume all also resumes what the owner paused one by one"
    );
}

#[test]
fn a_closed_engine_has_no_rows() {
    let (_fake, eng) = start("closed");
    eng.close().expect("close");
    let s = eng.snapshot();
    assert!(s.rows.is_empty());
    assert!(s.error.is_some());
    assert!(eng.pause_all().is_err());
}
