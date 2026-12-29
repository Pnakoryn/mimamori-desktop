//! The daily copy of the database (step 10, owner's decision: `VACUUM INTO`
//! `<data>/backups/mimamori-YYYY-MM-DD.db`, the newest 7 kept, no restore screen).

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::engine_fake::FakeEngine;
use mimamori_service::app::{Handle, StartOptions};
use mimamori_service::backup::{self, KEEP};
use mimamori_service::engine::TorrentEngine;
use mimamori_service::paths::Dirs;
use mimamori_service::store::{self, Store};
use serde_json::json;

/// 2026-10-19 12:00 UTC.
const T0: i64 = 1_792_411_200;
const DAY: i64 = 86_400;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-backup-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn names(dir: &PathBuf) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn one_copy_a_day_that_opens() {
    let tmp = temp_dir("daily");
    let st = Store::open(&tmp.join("mimamori.db")).expect("store");
    store::set_setting(st.conn(), "app.tray", &json!(false), T0).expect("setting");
    let dir = tmp.join("backups");
    assert_eq!(backup::file_name(T0), "mimamori-2026-10-19.db");
    let made = backup::run_if_due(st.conn(), &dir, T0).expect("backup");
    assert_eq!(made, Some(dir.join("mimamori-2026-10-19.db")));
    assert_eq!(
        backup::run_if_due(st.conn(), &dir, T0 + 3600).expect("again"),
        None,
        "once a day (UTC)"
    );
    let copy = Store::open(&dir.join("mimamori-2026-10-19.db")).expect("the copy opens");
    assert_eq!(
        store::get_setting(copy.conn(), "app.tray").expect("read"),
        Some(json!(false))
    );
    assert!(
        backup::run_if_due(st.conn(), &dir, T0 + DAY)
            .expect("next day")
            .is_some()
    );
}

#[test]
fn the_newest_seven_are_kept_and_other_files_left_alone() {
    let tmp = temp_dir("prune");
    let st = Store::open_in_memory().expect("store");
    let dir = tmp.join("backups");
    std::fs::create_dir_all(&dir).expect("dir");
    for d in 1..=9 {
        std::fs::write(dir.join(format!("mimamori-2026-10-{d:02}.db")), b"old").expect("old");
    }
    for other in [
        "notes.txt",
        "mimamori-before-update.db",
        "mimamori-2026-1-1.db",
    ] {
        std::fs::write(dir.join(other), b"keep").expect("other");
    }
    backup::run_if_due(st.conn(), &dir, T0).expect("backup");
    let mut want: Vec<String> = (4..=9)
        .map(|d| format!("mimamori-2026-10-{d:02}.db"))
        .collect();
    want.extend(
        [
            "mimamori-2026-10-19.db",
            "mimamori-2026-1-1.db",
            "mimamori-before-update.db",
            "notes.txt",
        ]
        .map(str::to_owned),
    );
    want.sort();
    assert_eq!(names(&dir), want);
    assert_eq!(KEEP, 7);
}

#[test]
fn a_folder_that_cannot_be_made_is_an_error() {
    let tmp = temp_dir("error");
    let st = Store::open_in_memory().expect("store");
    let blocker = tmp.join("backups");
    std::fs::write(&blocker, b"a file where the folder goes").expect("file");
    assert!(backup::run_if_due(st.conn(), &blocker, T0).is_err());
}

#[test]
fn the_service_makes_todays_copy_at_start() {
    let root = temp_dir("service");
    let dirs = Dirs::under(&root);
    let fake: Arc<dyn TorrentEngine> = Arc::new(FakeEngine::new());
    let (h, _ev) = Handle::start(
        dirs.clone(),
        StartOptions {
            engine: Some(fake),
            offline: true,
        },
    )
    .expect("start");
    let today = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let want = dirs
        .backups()
        .join(backup::file_name(i64::try_from(today).expect("now")));
    let mut found = false;
    for _ in 0..50 {
        if want.exists() {
            found = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    h.shutdown();
    assert!(found, "{} made", want.display());
}
