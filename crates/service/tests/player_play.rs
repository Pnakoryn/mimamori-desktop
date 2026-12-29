//! The play flow (step 10): which player the settings name, where it is, and what one "Play"
//! does: launch the episode's file at its stored resume point, follow the player's events in a
//! thread with its own database connection, record each verdict (`player::playback::record`)
//! and send a `PlayerUpdate`. A fake player stands in for mpv and MPC: the test sends its
//! events.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use mimamori_core::watch::{EndReason, Ranges, Verdict};
use mimamori_service::player::{
    self, Kind, LaunchRequest, PlayError, Player, PlayerEvent, Session, playback,
};
use mimamori_service::store::{Store, set_setting};
use rusqlite::OptionalExtension;
use serde_json::json;

const NOW: i64 = 1_797_854_400;

/// A fresh, empty folder for one test.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-play-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Records the launch request and hands out the session the test feeds.
struct Fake {
    req: Mutex<Option<LaunchRequest>>,
    events: Mutex<Option<Receiver<PlayerEvent>>>,
    fail: bool,
}

impl Fake {
    fn new() -> (Fake, Sender<PlayerEvent>) {
        let (tx, rx) = mpsc::channel();
        let f = Fake {
            req: Mutex::new(None),
            events: Mutex::new(Some(rx)),
            fail: false,
        };
        (f, tx)
    }
}

impl Player for Fake {
    fn launch(&self, req: LaunchRequest) -> std::io::Result<Session> {
        if self.fail {
            return Err(std::io::Error::other("no such program"));
        }
        *self.req.lock().expect("lock") = Some(req);
        let rx = self
            .events
            .lock()
            .expect("lock")
            .take()
            .expect("one launch");
        Ok(Session::new(rx, || Ok(())))
    }
}

/// A file database with series 1 (12 episodes, `AniList` id 1, CURRENT at 3).
fn world(dir: &Path) -> (Store, PathBuf) {
    let db = dir.join("mimamori.db");
    let st = Store::open(&db).expect("store");
    let c = st.conn();
    c.execute(
        "INSERT INTO series (id, episodes, updated_at) VALUES (1, 12, 1)",
        [],
    )
    .expect("series");
    c.execute(
        "INSERT INTO external_ids (namespace, external_id, series_id, source, entry, updated_at)
         VALUES ('anilist', '1', 1, 'list:anilist', 1, 1)",
        [],
    )
    .expect("external id");
    c.execute(
        "INSERT INTO series_list_entries (series_id, instance, status, progress, updated_at)
         VALUES (1, 'anilist', 'CURRENT', 3, 1)",
        [],
    )
    .expect("entry");
    (st, db)
}

fn updates(rx: &Receiver<(i64, u32, bool)>, n: usize) -> Vec<(i64, u32, bool)> {
    (0..n)
        .map(|_| rx.recv_timeout(Duration::from_secs(10)).expect("an update"))
        .collect()
}

#[test]
fn play_resumes_follows_and_records() {
    let dir = temp_dir("resume");
    let (mut st, db) = world(&dir);
    let file = dir.join("Show - 04.mkv");
    let earlier = Verdict {
        path: file.clone(),
        entry: None,
        duration: Some(1420.0),
        played: Ranges::from_pairs(&[(0.0, 300.0)]),
        max_played: 300.0,
        resume_at: Some(300.0),
        seeks: 0,
        end: Some(EndReason::Quit),
        watched: false,
    };
    playback::record(&mut st, 1, 4, &earlier, NOW).expect("earlier session");

    let (fake, tx) = Fake::new();
    let (utx, urx) = mpsc::channel();
    let started = player::play_with(
        &mut st,
        &db,
        &fake,
        vec!["--fs".to_owned()],
        1,
        4,
        &file,
        move |u| {
            let _ = utx.send((u.series_id, u.ep, u.watched));
        },
    )
    .expect("play");
    assert_eq!(started.series_id, 1);
    assert_eq!(started.ep, 4);
    assert_eq!(started.path, file);
    assert_eq!(started.resume_at, Some(300.0));
    assert_eq!(started.warning, None);
    assert_eq!(
        fake.req.lock().expect("lock").clone(),
        Some(LaunchRequest {
            files: vec![file.clone()],
            start: Some(300.0),
            extra_args: vec!["--fs".to_owned()],
        })
    );

    // The player resumes at 300 s; with the stored 0-300 s, 85 % of 1420 s (1207 s) is
    // reached with everything played.
    tx.send(PlayerEvent::FileStarted {
        path: file.clone(),
        entry: Some(1),
    })
    .expect("send");
    tx.send(PlayerEvent::Duration(1420.0)).expect("send");
    tx.send(PlayerEvent::Seek).expect("send");
    for p in 300..=1210 {
        tx.send(PlayerEvent::Position(f64::from(p))).expect("send");
    }
    tx.send(PlayerEvent::FileEnded {
        entry: Some(1),
        reason: EndReason::Quit,
    })
    .expect("send");
    tx.send(PlayerEvent::Exited { code: Some(0) })
        .expect("send");
    assert_eq!(
        updates(&urx, 2),
        [(1, 4, true), (1, 4, true)],
        "watched, then the file's end"
    );

    let st = Store::open(&db).expect("reopen");
    let state: Option<String> = st
        .conn()
        .query_row(
            "SELECT state FROM episode_state WHERE series_id = 1 AND episode = 4",
            [],
            |r| r.get(0),
        )
        .optional()
        .expect("ledger");
    assert_eq!(state.as_deref(), Some("watched"));
    let progress: i64 = st
        .conn()
        .query_row(
            "SELECT progress FROM list_edit_queue WHERE series_id = 1",
            [],
            |r| r.get(0),
        )
        .expect("queued");
    assert_eq!(progress, 4);
    let s = playback::load(st.conn(), 1, 4).expect("load").expect("row");
    assert_eq!(s.position, None, "watched: the next play starts over");
    assert_eq!(s.played, Ranges::from_pairs(&[(0.0, 1210.0)]));
}

/// MPC-HC reports the long form of a short Windows path; a link gives a file two names here.
#[cfg(unix)]
#[test]
fn another_name_of_the_launched_file_is_recorded() {
    let dir = temp_dir("alias");
    let (mut st, db) = world(&dir);
    let real = dir.join("real");
    fs::create_dir(&real).expect("folder");
    fs::write(real.join("Show - 04.mkv"), b"").expect("file");
    std::os::unix::fs::symlink(&real, dir.join("link")).expect("link");
    let launched = dir.join("link/Show - 04.mkv");
    let earlier = Verdict {
        path: launched.clone(),
        entry: None,
        duration: Some(100.0),
        played: Ranges::from_pairs(&[(0.0, 40.0)]),
        max_played: 40.0,
        resume_at: Some(40.0),
        seeks: 0,
        end: Some(EndReason::Quit),
        watched: false,
    };
    playback::record(&mut st, 1, 4, &earlier, NOW).expect("earlier session");
    let (fake, tx) = Fake::new();
    let (utx, urx) = mpsc::channel();
    player::play_with(&mut st, &db, &fake, Vec::new(), 1, 4, &launched, move |u| {
        let _ = utx.send((u.series_id, u.ep, u.watched));
    })
    .expect("play");
    tx.send(PlayerEvent::FileStarted {
        path: real.join("Show - 04.mkv"),
        entry: None,
    })
    .expect("send");
    tx.send(PlayerEvent::Duration(100.0)).expect("send");
    for p in 40..=50 {
        tx.send(PlayerEvent::Position(f64::from(p))).expect("send");
    }
    tx.send(PlayerEvent::Exited { code: Some(0) })
        .expect("send");
    assert_eq!(updates(&urx, 1), [(1, 4, false)]);
    let s = playback::load(st.conn(), 1, 4).expect("load").expect("row");
    assert_eq!(s.position, Some(50.0));
    assert_eq!(
        s.played,
        Ranges::from_pairs(&[(0.0, 50.0)]),
        "both sessions"
    );
}

#[test]
fn another_file_in_the_player_is_not_recorded() {
    let dir = temp_dir("other");
    let (mut st, db) = world(&dir);
    let file = dir.join("Show - 05.mkv");
    let (fake, tx) = Fake::new();
    let (utx, urx) = mpsc::channel();
    let started = player::play_with(&mut st, &db, &fake, Vec::new(), 1, 5, &file, move |u| {
        let _ = utx.send((u.series_id, u.ep, u.watched));
    })
    .expect("play");
    assert_eq!(started.resume_at, None, "nothing stored: from the start");
    tx.send(PlayerEvent::FileStarted {
        path: dir.join("Other - 01.mkv"),
        entry: Some(1),
    })
    .expect("send");
    tx.send(PlayerEvent::Duration(60.0)).expect("send");
    for p in 0..=59 {
        tx.send(PlayerEvent::Position(f64::from(p))).expect("send");
    }
    tx.send(PlayerEvent::Exited { code: Some(0) })
        .expect("send");
    assert!(
        urx.recv_timeout(Duration::from_millis(500)).is_err(),
        "no update for a file the app did not launch"
    );
    let rows: i64 = Store::open(&db)
        .expect("reopen")
        .conn()
        .query_row("SELECT COUNT(*) FROM playback", [], |r| r.get(0))
        .expect("count");
    assert_eq!(rows, 0);
}

#[test]
fn a_failed_launch_is_an_error() {
    let dir = temp_dir("fail");
    let (mut st, db) = world(&dir);
    let (mut fake, _tx) = Fake::new();
    fake.fail = true;
    let err = player::play_with(
        &mut st,
        &db,
        &fake,
        Vec::new(),
        1,
        4,
        &dir.join("Show - 04.mkv"),
        |_| {},
    )
    .expect_err("launch fails");
    assert!(matches!(err, PlayError::Launch(_)));
    assert_eq!(err.to_string(), "the player did not start: no such program");
}

#[test]
fn kinds() {
    assert_eq!(Kind::parse("mpv"), Some(Kind::Mpv));
    assert_eq!(Kind::parse("mpc"), Some(Kind::Mpc));
    assert_eq!(Kind::parse("vlc"), None);
    assert_eq!(Kind::parse(""), None);
    assert_eq!(Kind::Mpv.as_str(), "mpv");
    assert_eq!(Kind::Mpc.as_str(), "mpc");
}

#[test]
fn the_configured_player() {
    let dir = temp_dir("config");
    let bin = dir.join("bin");
    let exe = Kind::Mpv.program_names()[0];
    fs::create_dir_all(&bin).expect("bin");
    fs::write(bin.join(exe), b"").expect("fake mpv");
    let path_var = Some(bin.as_os_str());
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();

    let err = player::configured_in(c, path_var, &[]).expect_err("nothing set");
    assert!(matches!(err, PlayError::NoPlayer));
    assert_eq!(
        err.to_string(),
        "no player is set up: choose mpv or MPC in Settings"
    );
    set_setting(c, "player.kind", &json!("vlc"), 1).expect("set");
    assert!(matches!(
        player::configured_in(c, path_var, &[]),
        Err(PlayError::NoPlayer)
    ));

    set_setting(c, "player.kind", &json!("mpv"), 1).expect("set");
    set_setting(c, "player.args", &json!("  --fs   --volume=50 "), 1).expect("set");
    let cfg = player::configured_in(c, path_var, &[]).expect("found on PATH");
    assert_eq!(cfg.kind, Kind::Mpv);
    assert_eq!(cfg.program, bin.join(exe));
    assert_eq!(cfg.args, ["--fs", "--volume=50"]);
    let err = player::configured_in(c, None, &[]).expect_err("not on PATH");
    assert_eq!(
        err.to_string(),
        "mpv was not found: set its path in Settings"
    );
    let cfg = player::configured_in(c, None, std::slice::from_ref(&bin)).expect("extra dir");
    assert_eq!(cfg.program, bin.join(exe));

    let own = dir.join("my-mpv");
    set_setting(c, "player.path", &json!(own.to_str().expect("utf-8")), 1).expect("set");
    let err = player::configured_in(c, path_var, &[]).expect_err("a set path is not searched");
    assert_eq!(
        err.to_string(),
        format!("{} was not found: set its path in Settings", own.display())
    );
    fs::write(&own, b"").expect("own mpv");
    let cfg = player::configured_in(c, None, &[]).expect("own path");
    assert_eq!(cfg.program, own);
    assert!(player::find_in(Kind::Mpv, "", Some(bin.as_os_str()), &[]).is_some());
    // MPC runs on Windows only; none is in the folder there.
    assert_eq!(
        player::find_in(Kind::Mpc, "", Some(bin.as_os_str()), &[]),
        None
    );
}
