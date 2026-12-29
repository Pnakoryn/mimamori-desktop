//! The librqbit adapter (#109, P2a): the engine contract, a transfer between two engines over
//! loopback and the status mapping of a seeding torrent. No internet:
//! no DHT, no trackers, no local service discovery, no `UPnP`; the leecher learns the seeder's
//! address through `LibrqbitOptions::peers`.

mod common;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::engine_contract::{self, TestTorrent, make_torrent, temp_dir};
use mimamori_service::engine::librqbit::{LibrqbitEngine, LibrqbitOptions};
use mimamori_service::engine::{Limits, State, TorrentEngine, TorrentStatus};

/// An engine for tests: loopback, nothing that reaches the internet, nothing kept.
fn options(data_dir: &Path, peers: Vec<SocketAddr>) -> LibrqbitOptions {
    LibrqbitOptions {
        data_dir: data_dir.to_path_buf(),
        listen: "127.0.0.1:0".parse().expect("addr"),
        upnp: false,
        dht: false,
        trackers: false,
        local_discovery: false,
        persistence: false,
        limits: Limits::default(),
        peers,
    }
}

/// Polls `engine` every 50 ms until the torrent of `hash` satisfies `ok`, at most `secs`.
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

/// The folder a torrent made by `make_torrent` sits in: its save path for seeding.
fn source_folder(t: &TestTorrent) -> PathBuf {
    t.source.parent().expect("source folder").to_path_buf()
}

/// Starts a seeder of `t` from its source files and waits until it seeds.
fn seeder(dir: &Path, t: &TestTorrent) -> LibrqbitEngine {
    let seeder = LibrqbitEngine::start(options(&dir.join("seeder"), Vec::new())).expect("seeder");
    let mut req = t.add(&source_folder(t), None);
    req.reuse_files = true;
    seeder.add(&req).expect("seeder add over its files");
    let s = wait_for(&seeder, &t.hash, 20, "the seeder verifies its files", |s| {
        s.state == State::Completed
    });
    assert_eq!(s.client_state, "seeding");
    assert!(!s.stopped);
    assert!(
        (s.progress - 1.0).abs() < f64::EPSILON,
        "progress {}",
        s.progress
    );
    assert_eq!(s.have_bytes, s.total_bytes);
    seeder
}

#[test]
fn contract_on_librqbit() {
    let dir = temp_dir("librqbit-contract");
    let torrents = engine_contract::torrents(&dir);
    let engine = LibrqbitEngine::start(options(&dir.join("engine"), Vec::new())).expect("start");
    assert!(
        engine.listen_addr().is_some_and(|a| a.port() != 0),
        "listening on a bound port"
    );
    engine_contract::run(&engine, &dir, &torrents);
}

#[test]
fn loopback_transfer() {
    let dir = temp_dir("librqbit-loopback");
    let t = make_torrent(
        &dir,
        "Loopback Batch",
        &[("01.mkv", 300_000), ("extras/02.mkv", 123_457)],
        1,
    );
    let seeder = seeder(&dir, &t);
    let addr = seeder.listen_addr().expect("seeder address");

    let leecher =
        LibrqbitEngine::start(options(&dir.join("leecher"), vec![addr])).expect("leecher");
    let save = dir.join("library").join("Loopback");
    std::fs::create_dir_all(&save).expect("save folder");
    leecher.add(&t.add(&save, Some(42))).expect("leecher add");
    let done = wait_for(&leecher, &t.hash, 20, "the leecher completes", |s| {
        s.state == State::Completed
    });
    assert!((done.progress - 1.0).abs() < f64::EPSILON);
    assert_eq!(done.series_id, Some(42));
    assert_eq!(done.name, t.name);
    assert_eq!(done.save_path, save.display().to_string());
    assert_eq!(done.content_path, save.join(&t.name).display().to_string());
    assert_eq!(done.have_bytes, 423_457);
    assert_eq!(done.total_bytes, 423_457);
    for (target, (file, _)) in t.targets(&save).iter().zip(&t.files) {
        assert_eq!(
            std::fs::read(target).expect("downloaded file"),
            std::fs::read(t.source.join(file)).expect("source file"),
            "{file}: identical bytes"
        );
    }

    // The seeder counted what it uploaded since it started; a pause and resume starts the
    // count again (the managed engine keeps the totals).
    let up = wait_for(&seeder, &t.hash, 5, "the seeder counts uploads", |s| {
        s.uploaded >= 423_457
    });
    assert!(up.uploaded >= 423_457, "uploaded {}", up.uploaded);
    seeder.pause(&t.hash).expect("pause the seeder");
    let paused = wait_for(&seeder, &t.hash, 5, "paused", |s| s.stopped);
    assert_eq!(paused.state, State::Completed);
    assert_eq!(paused.client_state, "complete");
    seeder.resume(&t.hash).expect("resume the seeder");
    let resumed = wait_for(&seeder, &t.hash, 10, "seeding again", |s| {
        !s.stopped && s.client_state == "seeding"
    });
    assert_eq!(resumed.uploaded, 0, "the count starts again after resume");

    // Removing with files deletes the download and the folders it left empty.
    leecher.remove(&t.hash, true).expect("remove with files");
    assert!(!save.join(&t.name).exists(), "the torrent's folder is gone");
    assert!(save.exists(), "the save path stays");
    leecher.close().expect("close leecher");
    seeder.close().expect("close seeder");
}
