//! "Play" with a real player, as a person uses it: play an episode, close the player's window,
//! play again from there, watch to the end. `player_mpv.rs` and `player_mpc.rs` replay what the
//! players are documented to send; this shows that they do. On Windows
//! `scripts/players-windows.ps1` runs it for mpv and MPC-HC. By hand:
//!
//! `PLAYER=mpv PLAYER_PATH=/usr/bin/mpv PLAYER_ARGS=--vo=null cargo test -p mimamori-service
//! --test player_real -- --ignored`

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use mimamori_service::player::{self, Kind, PlayStarted, PlayerConfig, playback};
use mimamori_service::store::Store;

/// The clip's length in seconds.
const LENGTH: f64 = 30.0;
/// How long the first session plays.
const FIRST: Duration = Duration::from_secs(10);

/// Series 1 with episode 4 on the user's list.
fn world(dir: &Path) -> (Store, PathBuf) {
    let db = dir.join("mimamori.db");
    let st = Store::open(&db).expect("store");
    st.conn()
        .execute_batch(
            "INSERT INTO series (id, episodes, updated_at) VALUES (1, 12, 1);
             INSERT INTO external_ids (namespace, external_id, series_id, source, entry, updated_at)
             VALUES ('anilist', '1', 1, 'list:anilist', 1, 1);
             INSERT INTO series_list_entries (series_id, instance, status, progress, updated_at)
             VALUES (1, 'anilist', 'CURRENT', 3, 1);",
        )
        .expect("seed");
    (st, db)
}

/// Asks the player this test started to close, as its window's close button does.
fn close_window(program: &Path) {
    let name = program.file_name().expect("a file name");
    let status = if cfg!(windows) {
        Command::new("taskkill").arg("/IM").arg(name).status()
    } else {
        Command::new("pkill")
            .args(["-TERM", "-P", &std::process::id().to_string(), "-x"])
            .arg(name)
            .status()
    };
    assert!(status.expect("run").success(), "the player was not running");
}

fn play(
    st: &mut Store,
    db: &Path,
    cfg: &PlayerConfig,
    file: &Path,
) -> (PlayStarted, Receiver<bool>) {
    let (tx, rx) = mpsc::channel();
    let started = player::play_with(
        st,
        db,
        player::adapter(cfg).as_ref(),
        cfg.args.clone(),
        1,
        4,
        file,
        move |u| {
            let _ = tx.send(u.watched);
        },
    )
    .expect("the player starts");
    println!("started: {started:?}");
    (started, rx)
}

#[test]
#[ignore = "needs a real player; see the top of the file"]
fn a_real_player_resumes_and_marks_the_episode_watched() {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let cfg = PlayerConfig {
        kind: Kind::parse(&var("PLAYER")).expect("PLAYER is mpv or mpc"),
        program: PathBuf::from(var("PLAYER_PATH")),
        args: var("PLAYER_ARGS")
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
    };
    let dir = std::env::temp_dir().join(format!("mimamori-real-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("folder");
    // A name with what release names hold: quotes, ampersands, brackets, Japanese.
    let file = dir.join("[Grp] Rock & Roll's 葬送のフリーレン - 04 (1080p).mkv");
    let clip = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/player/clip.mkv"
    );
    std::fs::copy(clip, &file).expect("copy the clip");
    let (mut st, db) = world(&dir);

    let (started, updates) = play(&mut st, &db, &cfg, &file);
    assert_eq!(started.resume_at, None);
    thread::sleep(FIRST);
    close_window(&cfg.program);
    let watched = updates.recv_timeout(Duration::from_secs(15));
    assert_eq!(watched, Ok(false), "closed early: recorded, not watched");
    let stored = playback::load(st.conn(), 1, 4)
        .expect("load")
        .expect("a row");
    println!("after closing: {stored:?}");
    let at = stored.position.expect("a resume point");
    assert!(
        (2.0..=FIRST.as_secs_f64() + 2.0).contains(&at),
        "resume at {at}"
    );
    let length = stored.duration.expect("a length");
    assert!((length - LENGTH).abs() < 0.5, "length {length}");

    let (started, updates) = play(&mut st, &db, &cfg, &file);
    assert_eq!(started.resume_at, Some(at));
    let left = Duration::from_secs_f64(LENGTH - at);
    let watched = updates.recv_timeout(left + Duration::from_secs(15));
    assert_eq!(watched, Ok(true), "played to the end: watched");
    let stored = playback::load(st.conn(), 1, 4)
        .expect("load")
        .expect("a row");
    println!("after the end: {stored:?}");
    let first = stored.played.pairs().first().copied();
    assert!(
        first.is_some_and(|(from, _)| from < 3.0),
        "both sessions count"
    );
    let (state, progress): (String, i64) = st
        .conn()
        .query_row(
            "SELECT (SELECT state FROM episode_state WHERE series_id = 1 AND episode = 4),
                    (SELECT progress FROM list_edit_queue WHERE series_id = 1)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("the ledger and the list edit");
    assert_eq!((state.as_str(), progress), ("watched", 4));

    // The rest of the clip. At its end mpv leaves by itself; MPC-HC pauses and stays open.
    if cfg.kind == Kind::Mpc {
        thread::sleep(Duration::from_secs(6));
        close_window(&cfg.program);
    }
    let ended = updates.recv_timeout(Duration::from_secs(15));
    assert_eq!(ended, Ok(true), "the end of the session is seen");
    let stored = playback::load(st.conn(), 1, 4)
        .expect("load")
        .expect("a row");
    println!("after the session: {stored:?}");
    assert_eq!(stored.position, None, "the next play starts over");
}
