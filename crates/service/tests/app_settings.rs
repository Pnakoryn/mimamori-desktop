//! The app's folders, the desktop's own settings and the library folders (step 10):
//! `paths::Dirs`, `app_settings` and `store::{add_library_root, remove_library_root,
//! set_download_root}`.

use std::path::{Path, PathBuf};

use mimamori_core::rules::{Preferences, SETTING_RANKING};
use mimamori_service::app_settings::{
    self, AppSettings, PlayerKind, PlayerSetting, SETTING_NOTIFY, SETTING_PLAYER_ARGS,
    SETTING_PLAYER_KIND, SETTING_PLAYER_PATH, SETTING_SETUP_DONE, SETTING_SOURCES, SETTING_TRAY,
    SourceKind,
};
use mimamori_service::paths::Dirs;
use mimamori_service::rules;
use mimamori_service::store::{self, Store};
use serde_json::json;

const T0: i64 = 1_792_411_200;

/// A fresh, empty folder for one test.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-appset-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// An absolute path on every OS, never created.
fn abs(name: &str) -> PathBuf {
    std::env::temp_dir().join("mimamori-roots").join(name)
}

#[test]
fn dirs_under_a_root() {
    let root = temp_dir("dirs");
    let d = Dirs::under(&root);
    assert_eq!(d.config, root.join("config"));
    assert_eq!(d.data, root.join("data"));
    assert_eq!(d.cache, root.join("cache"));
    assert_eq!(d.db(), root.join("data").join("mimamori.db"));
    assert_eq!(d.backups(), root.join("data").join("backups"));
    assert_eq!(d.torrents(), root.join("data").join("torrents"));
    assert_eq!(d.covers(), root.join("cache").join("covers"));
    d.create_all().expect("create");
    for p in [
        d.config.clone(),
        d.data.clone(),
        d.cache.clone(),
        d.backups(),
        d.torrents(),
        d.covers(),
    ] {
        assert!(p.is_dir(), "{} made", p.display());
    }
    d.create_all().expect("twice is fine");
}

#[test]
fn defaults_on_a_fresh_database() {
    let st = Store::open_in_memory().expect("store");
    assert_eq!(
        AppSettings::read(st.conn()),
        AppSettings {
            player: None,
            sources: vec![SourceKind::Nyaa, SourceKind::SubsPlease],
            resolution: "1080p".to_owned(),
            notify: true,
            tray: true,
            setup_done: false,
            update_check: true,
        }
    );
}

#[test]
fn values_of_the_wrong_type_read_as_defaults() {
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    for (k, v) in [
        (SETTING_PLAYER_KIND, json!("vlc")),
        (SETTING_SOURCES, json!("nyaa")),
        (SETTING_NOTIFY, json!("yes")),
        (SETTING_TRAY, json!(1)),
        (SETTING_SETUP_DONE, json!(null)),
    ] {
        store::set_setting(c, k, &v, T0).expect("set");
    }
    let s = AppSettings::read(c);
    assert_eq!(s.player, None, "an unknown player kind is no player");
    assert_eq!(s.sources, vec![SourceKind::Nyaa, SourceKind::SubsPlease]);
    assert!(s.notify && s.tray && !s.setup_done);
}

#[test]
fn unknown_sources_are_skipped_and_the_order_is_fixed() {
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    let v = json!(["subsplease", "tokyotosho", "subsplease"]);
    store::set_setting(c, SETTING_SOURCES, &v, T0).expect("set");
    assert_eq!(AppSettings::read(c).sources, vec![SourceKind::SubsPlease]);
    store::set_setting(c, SETTING_SOURCES, &json!(["subsplease", "nyaa"]), T0).expect("set");
    assert_eq!(
        AppSettings::read(c).sources,
        vec![SourceKind::Nyaa, SourceKind::SubsPlease]
    );
    store::set_setting(c, SETTING_SOURCES, &json!([]), T0).expect("set");
    assert_eq!(
        AppSettings::read(c).sources,
        vec![SourceKind::Nyaa, SourceKind::SubsPlease],
        "an empty list reads as both"
    );
}

#[test]
fn setters_round_trip() {
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    let p = PlayerSetting {
        kind: PlayerKind::Mpc,
        path: r"C:\Program Files\MPC-HC\mpc-hc64.exe".to_owned(),
        args: "--fullscreen  --volume=50".to_owned(),
    };
    app_settings::set_player(c, Some(&p), T0).expect("player");
    app_settings::set_sources(c, &[SourceKind::SubsPlease], T0).expect("sources");
    app_settings::set_notify(c, false, T0).expect("notify");
    app_settings::set_tray(c, false, T0).expect("tray");
    app_settings::set_setup_done(c, true, T0).expect("setup");
    let s = AppSettings::read(c);
    assert_eq!(s.player.as_ref(), Some(&p));
    assert_eq!(p.args_list(), vec!["--fullscreen", "--volume=50"]);
    assert_eq!(s.sources, vec![SourceKind::SubsPlease]);
    assert!(!s.notify && !s.tray && s.setup_done);
    assert_eq!(
        store::get_setting(c, SETTING_PLAYER_KIND).expect("read"),
        Some(json!("mpc"))
    );
    assert_eq!(
        store::get_setting(c, SETTING_SOURCES).expect("read"),
        Some(json!(["subsplease"]))
    );

    app_settings::set_player(c, None, T0).expect("no player");
    assert_eq!(AppSettings::read(c).player, None);
    for k in [
        SETTING_PLAYER_KIND,
        SETTING_PLAYER_PATH,
        SETTING_PLAYER_ARGS,
    ] {
        assert_eq!(store::get_setting(c, k).expect("read"), None, "{k} deleted");
    }
    app_settings::set_player(c, None, T0).expect("no player twice is fine");
}

#[test]
fn no_source_is_refused() {
    let st = Store::open_in_memory().expect("store");
    let err = app_settings::set_sources(st.conn(), &[], T0).expect_err("empty");
    assert!(matches!(err, store::Error::Invalid(_)), "{err}");
    assert_eq!(
        store::get_setting(st.conn(), SETTING_SOURCES).expect("read"),
        None
    );
}

#[test]
fn the_resolution_is_the_rankings_first() {
    let mut st = Store::open_in_memory().expect("store");
    app_settings::set_resolution(&mut st, "720p", T0).expect("720p");
    assert_eq!(AppSettings::read(st.conn()).resolution, "720p");
    // Preferences::default() lists 1080p, 720p (crates/core/src/rules/preset.rs, `impl Default
    // for Preferences`); the chosen one moves to the front, the others keep their order.
    let ranking = rules::read(st.conn(), &Preferences::default())
        .expect("read")
        .ranking;
    assert_eq!(ranking.resolutions, vec!["720p", "1080p"]);
    assert!(!ranking.criteria.is_empty(), "the seeded criteria stay");
    // The rules were seeded first, so a later seed changes nothing.
    assert!(!rules::seed_from_config(&mut st, &Preferences::default(), T0).expect("seed"));
    assert_eq!(AppSettings::read(st.conn()).resolution, "720p");

    app_settings::set_resolution(&mut st, "480p", T0).expect("480p");
    let ranking = rules::read(st.conn(), &Preferences::default())
        .expect("read")
        .ranking;
    assert_eq!(ranking.resolutions, vec!["480p", "720p", "1080p"]);

    let err = app_settings::set_resolution(&mut st, "4k", T0).expect_err("4k");
    assert!(matches!(err, store::Error::Invalid(_)), "{err}");
    assert_eq!(AppSettings::read(st.conn()).resolution, "480p");
    assert!(
        store::get_setting(st.conn(), SETTING_RANKING)
            .expect("read")
            .is_some()
    );
}

fn roots(st: &Store) -> Vec<(i64, String)> {
    store::list_library_roots(st.conn())
        .expect("roots")
        .into_iter()
        .map(|r| (r.id, r.path))
        .collect()
}

#[test]
fn library_folders_add_and_remove() {
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    let a = store::add_library_root(c, &abs("a"), T0).expect("a");
    let b = store::add_library_root(c, &abs("b"), T0).expect("b");
    assert_ne!(a, b);
    assert_eq!(
        store::add_library_root(c, &abs("a"), T0).expect("a again"),
        a,
        "the same folder twice is the same row"
    );
    assert_eq!(
        roots(&st),
        vec![
            (a, abs("a").display().to_string()),
            (b, abs("b").display().to_string())
        ]
    );
    assert_eq!(
        store::download_root(c).expect("root").map(|r| r.id),
        Some(a)
    );
    store::set_download_root(c, b, T0).expect("b downloads");
    assert_eq!(
        store::download_root(c).expect("root").map(|r| r.id),
        Some(b)
    );
    assert!(matches!(
        store::set_download_root(c, 999, T0),
        Err(store::Error::NotFound)
    ));

    store::remove_library_root(c, b).expect("remove b");
    assert_eq!(roots(&st).len(), 1);
    assert_eq!(
        store::get_setting(c, "library.download_root").expect("read"),
        None,
        "the removed folder is no longer the download folder"
    );
    assert_eq!(
        store::download_root(c).expect("root").map(|r| r.id),
        Some(a)
    );
    assert!(matches!(
        store::remove_library_root(c, b),
        Err(store::Error::NotFound)
    ));
}

#[test]
fn removing_a_folder_forgets_its_files() {
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    let a = store::add_library_root(c, &abs("a"), T0).expect("a");
    c.execute(
        "INSERT INTO local_files (root_id, path, scanned_at) VALUES (?1, 'Show/01.mkv', 0)",
        [a],
    )
    .expect("file");
    store::remove_library_root(c, a).expect("remove");
    assert!(store::list_local_files(c).expect("files").is_empty());
}

#[test]
fn relative_and_nested_folders_are_refused() {
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    for bad in [Path::new("Anime"), Path::new("")] {
        let err = store::add_library_root(c, bad, T0).expect_err("relative");
        assert!(matches!(err, store::Error::Invalid(_)), "{err}");
    }
    store::add_library_root(c, &abs("lib"), T0).expect("lib");
    for bad in [abs("lib").join("Show"), abs("")] {
        let err = store::add_library_root(c, &bad, T0).expect_err("nested");
        assert!(
            matches!(err, store::Error::Invalid(_)),
            "{}: {err}",
            bad.display()
        );
    }
    assert_eq!(roots(&st).len(), 1, "nothing added");
    store::add_library_root(c, &abs("library"), T0).expect("a sibling with a longer name");
}
