//! The `engine_torrents` store functions (#109), with Go's `embedded.go` semantics: the hash is
//! stored lower-case, an update keeps `added_at`, the list is ordered by `added_at, infohash`.

use mimamori_service::store::{
    EngineTorrent, Store, delete_engine_torrent, list_engine_torrents, upsert_engine_torrent,
};

fn row(hash: &str, added_at: i64) -> EngineTorrent {
    EngineTorrent {
        info_hash: hash.to_owned(),
        name: "n".to_owned(),
        added_at,
        ..EngineTorrent::default()
    }
}

fn hashes(st: &Store) -> Vec<String> {
    list_engine_torrents(st.conn())
        .expect("list")
        .into_iter()
        .map(|t| t.info_hash)
        .collect()
}

#[test]
fn list_orders_by_added_at_then_hash() {
    let st = Store::open_in_memory().expect("open");
    for (h, at) in [("cc", 5), ("bb", 9), ("aa", 9), ("dd", 1)] {
        upsert_engine_torrent(st.conn(), &row(h, at)).expect("upsert");
    }
    assert_eq!(hashes(&st), ["dd", "cc", "aa", "bb"]);
}

#[test]
fn upsert_updates_columns_but_keeps_added_at() {
    let st = Store::open_in_memory().expect("open");
    upsert_engine_torrent(st.conn(), &row("aa", 5)).expect("insert");
    let mut again = row("aa", 99);
    again.name = "renamed".to_owned();
    again.stopped = true;
    upsert_engine_torrent(st.conn(), &again).expect("update");
    let rows = list_engine_torrents(st.conn()).expect("list");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].added_at, rows[0].name.as_str(), rows[0].stopped),
        (5, "renamed", true)
    );
}

#[test]
fn hashes_are_lower_cased_on_upsert_and_delete() {
    let st = Store::open_in_memory().expect("open");
    upsert_engine_torrent(st.conn(), &row("ABCDEF", 1)).expect("upsert");
    assert_eq!(hashes(&st), ["abcdef"]);
    // The same hash in another case is the same row.
    upsert_engine_torrent(st.conn(), &row("AbCdEf", 2)).expect("upsert again");
    assert_eq!(hashes(&st), ["abcdef"]);
    delete_engine_torrent(st.conn(), "ABCDEF").expect("delete");
    assert!(hashes(&st).is_empty());
}
