//! Setup's library folder (#198): going back and choosing another replaces the one it added,
//! and never one that was there before or one with files placed by hand.

mod common;

use std::path::Path;

use common::absolute;
use common::engine_contract::temp_dir;
use mimamori_service::store::{self, Store};

fn roots(st: &Store) -> Vec<String> {
    let mut all: Vec<_> = store::list_library_roots(st.conn())
        .expect("roots")
        .into_iter()
        .map(|r| r.path)
        .collect();
    all.sort();
    all
}

fn choose(st: &Store, path: &str, before: Option<i64>) -> Option<i64> {
    let got = store::choose_library(st.conn(), Path::new(path), before, 0).expect("choose");
    let root = store::download_root(st.conn()).expect("root").expect("set");
    assert_eq!(root.path, path);
    got
}

#[test]
fn another_folder_replaces_the_new_one_only() {
    let st = Store::open(&temp_dir("choose").join("t.db")).expect("store");
    let first = choose(&st, &absolute("/a"), None);
    assert!(first.is_some());
    // The same folder again stays this setup's own.
    assert_eq!(choose(&st, &absolute("/a"), first), first);
    let second = choose(&st, &absolute("/b"), first);
    assert!(second.is_some());
    assert_eq!(roots(&st), [absolute("/b")]);
    // A folder around the one it replaces is no nesting error.
    let sub = choose(&st, &absolute("/b/sub"), second);
    assert_eq!(roots(&st), [absolute("/b/sub")]);

    // A folder from before this setup is kept, and is not the setup's to replace.
    store::add_library_root(st.conn(), Path::new(&absolute("/old")), 0).expect("old");
    assert_eq!(choose(&st, &absolute("/old"), sub), None);
    choose(&st, &absolute("/new"), None);
    assert_eq!(roots(&st), [absolute("/new"), absolute("/old")]);
}

#[test]
fn a_folder_that_cannot_be_added_leaves_the_earlier_one() {
    let st = Store::open(&temp_dir("choose-nested").join("t.db")).expect("store");
    store::add_library_root(st.conn(), Path::new(&absolute("/old")), 0)
        .expect("a root from before");
    let first = choose(&st, &absolute("/a"), None);
    assert!(store::choose_library(st.conn(), Path::new(&absolute("/old/sub")), first, 0).is_err());
    assert_eq!(roots(&st), [absolute("/a"), absolute("/old")]);
    let root = store::download_root(st.conn()).expect("root").expect("set");
    assert_eq!(root.path, absolute("/a"));
}
