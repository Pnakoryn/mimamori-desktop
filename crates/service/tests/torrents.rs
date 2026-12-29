//! Torrents added by hand (#199): the search query, the hash of a magnet and a file, the add
//! into the library folder and what refuses it.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::engine_contract::{make_torrent, temp_dir};
use common::engine_fake::{Call, FakeEngine};
use common::source_fake::FakeSource;
use mimamori_service::diskguard::Guard;
use mimamori_service::engine::Source;
use mimamori_service::source::{Capabilities, Release};
use mimamori_service::store::{self, Store};
use mimamori_service::torrents::{self, Category, Pick};

const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A store with `dir` as the library folder.
fn library(dir: &Path) -> Store {
    let st = Store::open(&dir.join("t.db")).expect("store");
    let root = dir.join("Anime");
    std::fs::create_dir_all(&root).expect("root");
    store::add_library_root(st.conn(), &root, 0).expect("add root");
    st
}

fn magnet() -> Pick {
    Pick::Magnet(format!("  magnet:?xt=urn:btih:{HASH}&dn=Some+show \n"))
}

#[test]
fn the_search_asks_the_category_and_drops_what_has_no_hash() {
    let rel = |hash: &str| Release {
        info_hash: hash.into(),
        title: "[G] Show - 01".into(),
        ..Release::default()
    };
    let src = FakeSource::new(
        "nyaa",
        Capabilities::default(),
        BTreeMap::from([("show".to_owned(), vec![rel(HASH), rel("")])]),
        BTreeMap::new(),
    );
    let got = torrents::search(&src, " show ", Category::Raw).expect("search");
    assert_eq!(got, vec![rel(HASH)]);
    let calls = src.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        (calls[0].text.as_str(), calls[0].category.as_str()),
        ("show", "1_4")
    );
}

#[test]
fn a_magnet_goes_into_the_library_folder_without_a_series() {
    let dir = temp_dir("hand-magnet");
    let st = library(&dir);
    let eng = FakeEngine::new();
    assert_eq!(
        torrents::add(st.conn(), &eng, None, magnet()),
        Ok(HASH.to_owned())
    );
    let adds: Vec<_> = eng
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Add(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(adds.len(), 1);
    assert_eq!(adds[0].save_path, dir.join("Anime"));
    assert_eq!(adds[0].series_id, None);
    assert_eq!(
        adds[0].source,
        Source::Link(format!("magnet:?xt=urn:btih:{HASH}&dn=Some+show"))
    );
    // The same torrent again changes nothing.
    assert_eq!(
        torrents::add(st.conn(), &eng, None, magnet()),
        Err("This torrent is already in Downloads.".to_owned())
    );
    assert_eq!(eng.torrents().len(), 1);
}

#[test]
fn a_torrent_file_is_added_under_its_own_hash() {
    let dir = temp_dir("hand-file");
    let st = library(&dir);
    let t = make_torrent(&dir, "show.mkv", &[("show.mkv", 40_000)], 3);
    let eng = FakeEngine::new();
    assert_eq!(torrents::file_hash(&t.bytes), Ok(t.hash.clone()));
    assert_eq!(
        torrents::add(st.conn(), &eng, None, Pick::File(t.bytes)),
        Ok(t.hash)
    );
}

#[test]
fn what_is_no_torrent_is_refused_before_the_engine() {
    let dir = temp_dir("hand-bad");
    let st = library(&dir);
    let eng = FakeEngine::new();
    for (pick, want) in [
        (
            Pick::Magnet("https://nyaa.si/view/1".into()),
            "This is not a magnet link with a torrent hash.",
        ),
        (
            Pick::Magnet("magnet:?dn=no+hash".into()),
            "This is not a magnet link with a torrent hash.",
        ),
        (
            Pick::File(b"<html>not a torrent</html>".to_vec()),
            "This is not a .torrent file the app can read.",
        ),
    ] {
        assert_eq!(
            torrents::add(st.conn(), &eng, None, pick),
            Err(want.to_owned())
        );
    }
    assert!(eng.calls().is_empty());
}

#[test]
fn no_library_folder_or_no_space_adds_nothing() {
    let dir = temp_dir("hand-refused");
    let st = Store::open(&dir.join("t.db")).expect("store");
    let eng = FakeEngine::new();
    assert_eq!(
        torrents::add(st.conn(), &eng, None, magnet()),
        Err("Choose a library folder in Settings first.".to_owned())
    );
    let root = dir.join("Anime");
    store::add_library_root(st.conn(), &root, 0).expect("root");
    let guard = Guard {
        min: 1_000,
        dirs: vec![PathBuf::from(&root)],
        free: Arc::new(|_| Ok(10)),
    };
    let err = torrents::add(st.conn(), &eng, Some(&guard), magnet()).expect_err("low space");
    assert!(err.starts_with("Not added: "), "{err}");
    assert!(eng.torrents().is_empty());
}
