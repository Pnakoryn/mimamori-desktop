//! What a service thread owns (step 10): `app::wiring::Wiring` builds the sources, the
//! `AniList` service and the orchestrator's `Deps` from the settings, the secrets file and
//! the folders. Nothing here touches the network: building a client sends no request.

mod common;

use std::path::PathBuf;

use common::engine_fake::FakeEngine;
use mimamori_service::app::wiring::Wiring;
use mimamori_service::app_settings::{self, SourceKind};
use mimamori_service::login;
use mimamori_service::paths::Dirs;
use mimamori_service::secrets;
use mimamori_service::store::Store;

const T0: i64 = 1_792_411_200;

/// Fresh folders and their database.
fn env(name: &str) -> (Dirs, Store) {
    let root: PathBuf =
        std::env::temp_dir().join(format!("mimamori-wiring-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dirs = Dirs::under(&root);
    dirs.create_all().expect("dirs");
    let st = Store::open(&dirs.db()).expect("store");
    (dirs, st)
}

#[test]
fn offline_has_no_sources_and_no_list() {
    let (dirs, st) = env("offline");
    secrets::set(&dirs.config, login::SECRET_TOKEN, "token").expect("token");
    let w = Wiring::build(st.conn(), &dirs, true).expect("build");
    assert!(w.source().is_none());
    assert!(w.airing().is_empty());
    assert!(w.schedule().is_none());
    assert!(w.list().is_none(), "offline ignores the token");
    assert!(w.manual().source.is_none());
    let fake = FakeEngine::new();
    w.with_deps(&fake, |d| {
        assert!(d.source.is_none() && d.list.is_none() && d.follow.is_none());
        assert!(d.relations.is_some(), "the embedded anime-relations");
    });
}

#[test]
fn both_sources_by_default() {
    let (dirs, st) = env("default");
    let w = Wiring::build(st.conn(), &dirs, false).expect("build");
    assert_eq!(
        w.source().map(|s| s.name().to_owned()).as_deref(),
        Some("nyaa")
    );
    let airing: Vec<&str> = w.airing().iter().map(|s| s.name()).collect();
    assert_eq!(airing, vec!["subsplease"]);
    assert!(w.schedule().is_some());
    assert!(w.list().is_none(), "no token, no list");
    assert!(w.browse().is_some(), "search and seasons need no token");
    assert_eq!(
        w.manual().source.map(|s| s.name().to_owned()).as_deref(),
        Some("nyaa")
    );
    let fake = FakeEngine::new();
    w.with_deps(&fake, |d| {
        assert_eq!(
            d.source.map(|s| s.name().to_owned()).as_deref(),
            Some("nyaa")
        );
        assert_eq!(d.airing.len(), 1);
        assert!(d.schedule.is_some());
        assert!(d.list.is_none() && d.follow.is_none());
    });
}

#[test]
fn the_enabled_sources_decide() {
    let (dirs, st) = env("sources");
    app_settings::set_sources(st.conn(), &[SourceKind::Nyaa], T0).expect("nyaa");
    let w = Wiring::build(st.conn(), &dirs, false).expect("build");
    assert_eq!(
        w.source().map(|s| s.name().to_owned()).as_deref(),
        Some("nyaa")
    );
    assert!(w.airing().is_empty() && w.schedule().is_none());

    app_settings::set_sources(st.conn(), &[SourceKind::SubsPlease], T0).expect("subsplease");
    let w = Wiring::build(st.conn(), &dirs, false).expect("build");
    assert_eq!(
        w.source().map(|s| s.name().to_owned()).as_deref(),
        Some("subsplease"),
        "SubsPlease is searched when nyaa.si is off"
    );
    assert_eq!(w.airing().len(), 1);
    assert!(w.nyaa().is_some(), "the search by hand keeps nyaa.si");
}

#[test]
fn a_stored_token_gives_the_list_and_follow() {
    let (dirs, st) = env("token");
    secrets::set(&dirs.config, login::SECRET_TOKEN, "token").expect("token");
    let w = Wiring::build(st.conn(), &dirs, false).expect("build");
    assert!(w.list().is_some());
    let fake = FakeEngine::new();
    w.with_deps(&fake, |d| {
        assert!(d.list.is_some() && d.follow.is_some());
    });
    w.with_follow(|syncer, follow| assert!(syncer.is_some() && follow.is_some()));
}
