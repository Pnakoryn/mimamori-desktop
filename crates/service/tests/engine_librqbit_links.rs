//! The librqbit adapter (#109, P2b): links resolve in the background (a pending entry, then
//! the torrent; a failure or a refusal is a listed entry), and a persistent engine lists its
//! torrents again after a restart without an add. Loopback only, as `engine_librqbit.rs`.

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use common::engine_contract::{TestTorrent, make_torrent, temp_dir};
use common::engine_fake::refusal_text;
use mimamori_service::engine::librqbit::{LibrqbitEngine, LibrqbitOptions};
use mimamori_service::engine::{
    AddRequest, CLIENT_STATE_REFUSED, Error, Limits, Source, State, TorrentEngine, TorrentStatus,
};

fn options(data_dir: &Path, peers: Vec<SocketAddr>, persistence: bool) -> LibrqbitOptions {
    LibrqbitOptions {
        data_dir: data_dir.to_path_buf(),
        listen: "127.0.0.1:0".parse().expect("addr"),
        upnp: false,
        dht: false,
        trackers: false,
        local_discovery: false,
        persistence,
        limits: Limits::default(),
        peers,
    }
}

fn wait_for(
    engine: &dyn TorrentEngine,
    hash: &str,
    secs: u64,
    what: &str,
    ok: impl Fn(&TorrentStatus) -> bool,
) -> TorrentStatus {
    let start = Instant::now();
    loop {
        let t = engine
            .list()
            .expect("list")
            .into_iter()
            .find(|t| t.hash == hash);
        if let Some(t) = &t
            && ok(t)
        {
            return t.clone();
        }
        assert!(
            start.elapsed() < Duration::from_secs(secs),
            "{what}: not within {secs} s; last seen {t:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn magnet(t: &TestTorrent) -> AddRequest {
    AddRequest {
        info_hash: t.hash.clone(),
        source: Source::Link(format!("magnet:?xt=urn:btih:{}&dn=Show", t.hash)),
        save_path: Path::new("/").to_path_buf(),
        series_id: Some(3),
        paused: false,
        reuse_files: false,
    }
}

/// A seeder of `t` from its source files, seeding.
fn seeder(dir: &Path, t: &TestTorrent) -> LibrqbitEngine {
    let seeder =
        LibrqbitEngine::start(options(&dir.join("seeder"), Vec::new(), false)).expect("seeder");
    let mut req = t.add(t.source.parent().expect("source folder"), None);
    req.reuse_files = true;
    seeder.add(&req).expect("seeder add");
    wait_for(&seeder, &t.hash, 20, "the seeder seeds", |s| {
        s.state == State::Completed && s.client_state == "seeding"
    });
    seeder
}

#[test]
fn a_magnet_resolves_from_a_peer_in_the_background() {
    let dir = temp_dir("librqbit-magnet");
    let t = make_torrent(
        &dir,
        "Magnet Batch",
        &[("01.mkv", 200_000), ("02.mkv", 99_999)],
        2,
    );
    let seeder = seeder(&dir, &t);
    let leecher = LibrqbitEngine::start(options(
        &dir.join("leecher"),
        vec![seeder.listen_addr().expect("seeder address")],
        false,
    ))
    .expect("leecher");
    let save = dir.join("library").join("Magnet");
    std::fs::create_dir_all(&save).expect("save folder");
    let mut req = magnet(&t);
    req.save_path.clone_from(&save);
    let start = Instant::now();
    leecher.add(&req).expect("magnet add");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "a link add does not wait for the metadata"
    );
    let first = leecher
        .list()
        .expect("list")
        .into_iter()
        .find(|s| s.hash == t.hash)
        .expect("listed when add returns");
    assert_eq!(first.series_id, Some(3));
    assert!(!first.refused(), "{first:?}");
    assert_ne!(first.state, State::Failed, "{first:?}");
    let done = wait_for(&leecher, &t.hash, 20, "the magnet completes", |s| {
        s.state == State::Completed
    });
    assert_eq!(done.name, t.name, "the name comes with the metadata");
    assert_eq!(done.series_id, Some(3));
    assert_eq!(done.content_path, save.join(&t.name).display().to_string());
    for (target, (file, _)) in t.targets(&save).iter().zip(&t.files) {
        assert_eq!(
            std::fs::read(target).expect("downloaded"),
            std::fs::read(t.source.join(file)).expect("source"),
            "{file}: identical bytes"
        );
    }
    leecher.close().expect("close");
    seeder.close().expect("close");
}

#[test]
fn a_link_refusal_is_listed_after_the_metadata() {
    let dir = temp_dir("librqbit-refusal");
    let t = make_torrent(&dir, "Refused - 01.mkv", &[("Refused - 01.mkv", 64_000)], 3);
    let seeder = seeder(&dir, &t);
    let leecher = LibrqbitEngine::start(options(
        &dir.join("leecher"),
        vec![seeder.listen_addr().expect("seeder address")],
        false,
    ))
    .expect("leecher");
    let save = dir.join("library").join("Refused");
    std::fs::create_dir_all(&save).expect("save folder");
    let in_the_way = save.join(&t.name);
    std::fs::write(&in_the_way, b"the owner's file").expect("write");
    let mut req = magnet(&t);
    req.save_path.clone_from(&save);
    leecher
        .add(&req)
        .expect("a link add returns before the refusal");
    let refused = wait_for(&leecher, &t.hash, 20, "the refusal is listed", |s| {
        s.refused()
    });
    assert_eq!(refused.state, State::Failed);
    assert_eq!(refused.client_state, CLIENT_STATE_REFUSED);
    assert_eq!(
        refused.error,
        refusal_text(&in_the_way.display().to_string())
    );
    assert_eq!(
        refused.file_in_the_way(),
        Some(in_the_way.display().to_string().as_str())
    );
    assert_eq!(
        std::fs::read(&in_the_way).expect("read"),
        b"the owner's file",
        "nothing is written over the owner's file"
    );

    // Adding again is a new try: with the file gone it downloads.
    std::fs::remove_file(&in_the_way).expect("remove the owner's file");
    leecher.add(&req).expect("a new try");
    wait_for(&leecher, &t.hash, 20, "the new try completes", |s| {
        s.state == State::Completed
    });
    leecher.close().expect("close");
    seeder.close().expect("close");
}

#[test]
fn link_failures_and_mismatches() {
    let dir = temp_dir("librqbit-link-fail");
    let t = make_torrent(&dir, "Lonely - 01.mkv", &[("Lonely - 01.mkv", 10_000)], 4);
    // No DHT, no trackers, no peers: the metadata cannot be found.
    let engine =
        LibrqbitEngine::start(options(&dir.join("engine"), Vec::new(), false)).expect("start");
    let save = dir.join("library");
    std::fs::create_dir_all(&save).expect("save folder");
    let mut req = magnet(&t);
    req.save_path.clone_from(&save);
    engine
        .add(&req)
        .expect("a link add returns before it fails");
    let failed = wait_for(&engine, &t.hash, 10, "the failure is listed", |s| {
        s.state == State::Failed
    });
    assert_eq!(failed.client_state, "error");
    assert!(!failed.error.is_empty(), "the failure's text");
    assert!(!failed.refused());

    // A paused link add is listed stopped while it waits, and stays stopped when it fails.
    let other = make_torrent(&dir, "Paused - 01.mkv", &[("Paused - 01.mkv", 10_000)], 5);
    let mut paused = magnet(&other);
    paused.save_path.clone_from(&save);
    paused.paused = true;
    engine.add(&paused).expect("paused link add");
    let listed = engine
        .list()
        .expect("list")
        .into_iter()
        .find(|s| s.hash == other.hash)
        .expect("listed when add returns");
    assert!(listed.stopped, "{listed:?}");
    let failed = wait_for(&engine, &other.hash, 10, "the paused failure", |s| {
        s.state == State::Failed
    });
    assert!(
        failed.stopped,
        "a paused add that failed stays stopped: {failed:?}"
    );
    assert_eq!(failed.client_state, "error");

    // A magnet that names another hash than the release's.
    let mut wrong = magnet(&t);
    wrong.save_path.clone_from(&save);
    wrong.info_hash.clone_from(&other.hash);
    assert_eq!(
        engine.add(&wrong),
        Err(Error::HashMismatch {
            got: t.hash.clone(),
            want: other.hash.clone()
        })
    );
    let mut nothing = magnet(&t);
    nothing.save_path.clone_from(&save);
    nothing.source = Source::Link(String::new());
    assert_eq!(
        engine.add(&nothing),
        Err(Error::Invalid(
            "engine: the add names no torrent".to_owned()
        ))
    );
    engine.close().expect("close");
}

#[test]
fn a_persistent_engine_lists_its_torrents_after_a_restart() {
    let dir = temp_dir("librqbit-persist");
    let seeding = make_torrent(
        &dir,
        "Kept Batch",
        &[("01.mkv", 50_000), ("02.mkv", 50_000)],
        6,
    );
    let stopped = make_torrent(&dir, "Stopped - 01.mkv", &[("Stopped - 01.mkv", 30_000)], 7);
    let data = dir.join("engine");
    {
        let engine = LibrqbitEngine::start(options(&data, Vec::new(), true)).expect("start");
        for t in [&seeding, &stopped] {
            let mut req = t.add(t.source.parent().expect("source folder"), Some(1));
            req.reuse_files = true;
            engine.add(&req).expect("add");
            wait_for(&engine, &t.hash, 20, "verified", |s| {
                s.state == State::Completed
            });
        }
        engine.pause(&stopped.hash).expect("pause");
        engine.close().expect("close");
    }
    assert!(
        data.join("session").is_dir(),
        "the session lives in data_dir/session"
    );

    let engine = LibrqbitEngine::start(options(&data, Vec::new(), true)).expect("restart");
    let kept = wait_for(&engine, &seeding.hash, 20, "restored and seeding", |s| {
        s.state == State::Completed && !s.stopped
    });
    assert_eq!(kept.name, seeding.name);
    assert_eq!(
        kept.save_path,
        seeding
            .source
            .parent()
            .expect("source folder")
            .display()
            .to_string()
    );
    let paused = wait_for(&engine, &stopped.hash, 20, "restored paused", |s| {
        s.state == State::Completed
    });
    assert!(paused.stopped, "a paused torrent stays paused: {paused:?}");
    assert_eq!(paused.client_state, "complete");
    engine.close().expect("close");
}
