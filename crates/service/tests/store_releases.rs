//! The `releases` table (#95, step 8), ported from mimamori v0.1.0 `internal/store`
//! (`releases.go`: `UpsertRelease`, `GetRelease`; `planner.go`: `SetReleaseMatch`,
//! `ListRecentReleases`; `kv.go`: `CacheGet`, `CacheSet`), and `source::ConnStore`, the
//! sources' store over it. There is no oracle file: the expectations below are Go's SQL.

use std::time::Duration;

use mimamori_service::source::{self, ConnStore, Store as _};
use mimamori_service::store::{
    self, Release, ReleaseMatch, Store, get_release, list_recent_releases, set_release_match,
    upsert_release,
};
use rusqlite::{Connection, params};

const H1: &str = "8d73c713cef468641ad825c0356b3c4072b47804";
const H2: &str = "bc25231f657d115e61e68d0e124d3ff5ec101f69";
const H3: &str = "1deb1dd172a50228eb8a94a9535c6d092976ee44";
const H4: &str = "0000000000000000000000000000000000000000";

fn rel(hash: &str, title: &str) -> Release {
    Release {
        info_hash: hash.into(),
        source: "nyaa".into(),
        title: title.into(),
        link: format!("https://nyaa.si/download/{title}.torrent"),
        view_url: format!("https://nyaa.si/view/{title}"),
        size: 1_073_741_824,
        seeders: 42,
        leechers: 3,
        trusted: true,
        remake: false,
        pub_date: Some(1_780_074_337),
        first_seen: 0,
        last_seen: 0,
    }
}

fn open() -> Store {
    let st = Store::open_in_memory().expect("open");
    st.conn()
        .execute_batch(
            "INSERT INTO series (id, title_romaji, updated_at) VALUES (7, 'Show', 0), (8, 'Other', 0), (9, 'Third', 0);",
        )
        .expect("seed series");
    st
}

/// The recognition columns of a release, as stored.
#[allow(clippy::type_complexity)]
fn match_columns(
    c: &Connection,
    hash: &str,
) -> (Option<i64>, Option<i64>, Option<i64>, bool, f64, String) {
    c.query_row(
        "SELECT series_id, ep_from, ep_to, is_batch, confidence, parsed_json FROM releases WHERE infohash = ?1",
        [hash],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )
    .expect("match columns")
}

#[test]
fn upsert_inserts_then_refreshes_and_keeps_first_seen() {
    let st = open();
    let c = st.conn();
    assert_eq!(get_release(c, H1).expect("get"), None, "unknown hash");

    upsert_release(c, &rel(H1, "a"), 1_000).expect("insert");
    let got = get_release(c, H1).expect("get").expect("stored");
    assert_eq!(
        got,
        Release {
            first_seen: 1_000,
            last_seen: 1_000,
            ..rel(H1, "a")
        }
    );

    // Recognition results survive a refresh.
    let m = ReleaseMatch {
        series_id: Some(7),
        ep_from: Some(1),
        ep_to: Some(12),
        is_batch: true,
        confidence: 0.75,
        parsed_json: r#"{"title":"a"}"#.into(),
    };
    set_release_match(c, H1, &m).expect("match");

    // Every volatile field is replaced, also by empty or zero values; first_seen stays.
    let newer = Release {
        source: "subsplease".into(),
        title: "b".into(),
        link: String::new(),
        view_url: String::new(),
        size: 0,
        seeders: 0,
        leechers: 0,
        trusted: false,
        remake: true,
        pub_date: None,
        first_seen: 5,
        last_seen: 6,
        ..rel(H1, "b")
    };
    upsert_release(c, &newer, 2_000).expect("refresh");
    let got = get_release(c, H1).expect("get").expect("stored");
    assert_eq!(
        got,
        Release {
            first_seen: 1_000,
            last_seen: 2_000,
            ..newer
        }
    );
    assert_eq!(
        match_columns(c, H1),
        (
            Some(7),
            Some(1),
            Some(12),
            true,
            0.75,
            r#"{"title":"a"}"#.to_owned()
        ),
        "a refresh keeps the recognition columns"
    );
}

#[test]
fn set_release_match_writes_every_column() {
    let st = open();
    let c = st.conn();
    upsert_release(c, &rel(H1, "a"), 1_000).expect("insert");
    assert_eq!(
        match_columns(c, H1),
        (None, None, None, false, 0.0, "{}".to_owned()),
        "a new release is not identified"
    );

    set_release_match(
        c,
        H1,
        &ReleaseMatch {
            series_id: Some(8),
            ep_from: Some(3),
            ep_to: Some(3),
            is_batch: false,
            confidence: 1.0,
            parsed_json: r#"{"episode":3}"#.into(),
        },
    )
    .expect("match");
    assert_eq!(
        match_columns(c, H1),
        (
            Some(8),
            Some(3),
            Some(3),
            false,
            1.0,
            r#"{"episode":3}"#.to_owned()
        )
    );

    // Not identified: every column is written, the JSON text as the caller gives it.
    set_release_match(
        c,
        H1,
        &ReleaseMatch {
            confidence: 0.25,
            parsed_json: "{}".into(),
            ..ReleaseMatch::default()
        },
    )
    .expect("clear");
    assert_eq!(
        match_columns(c, H1),
        (None, None, None, false, 0.25, "{}".to_owned())
    );

    // Go's mustAffect: no row is ErrNotFound.
    assert!(
        matches!(
            set_release_match(c, H2, &ReleaseMatch::default()),
            Err(store::Error::NotFound)
        ),
        "an unknown hash is NotFound"
    );
}

#[test]
fn list_recent_releases_orders_by_last_seen_then_hash() {
    let st = open();
    let c = st.conn();
    for (hash, series, seen) in [
        (H1, Some(7), 1_000),
        (H2, Some(7), 3_000),
        (H3, Some(8), 3_000),
        (H4, Some(9), 3_000),
    ] {
        upsert_release(c, &rel(hash, hash), seen).expect("insert");
        set_release_match(
            c,
            hash,
            &ReleaseMatch {
                series_id: series,
                ..ReleaseMatch::default()
            },
        )
        .expect("match");
    }
    let unmatched = "ffffffffffffffffffffffffffffffffffffffff";
    upsert_release(c, &rel(unmatched, "u"), 5_000).expect("insert");

    let hashes = |ids: &[i64], since: i64| -> Vec<String> {
        list_recent_releases(c, ids, since)
            .expect("list")
            .into_iter()
            .map(|r| r.info_hash)
            .collect()
    };
    // last_seen DESC, then infohash ascending; only the asked series; since is inclusive.
    assert_eq!(hashes(&[7, 8], 0), [H3, H2, H1]);
    assert_eq!(hashes(&[8, 7], 1_000), [H3, H2, H1]);
    assert_eq!(hashes(&[7, 8], 1_001), [H3, H2]);
    assert_eq!(hashes(&[7, 8, 9], 3_000), [H4, H3, H2]);
    assert_eq!(hashes(&[7], 3_001), Vec::<String>::new());
    assert_eq!(hashes(&[], 0), Vec::<String>::new(), "no series, no query");
    assert_eq!(hashes(&[42], 0), Vec::<String>::new());

    let first = list_recent_releases(c, &[7], 0).expect("list").remove(0);
    assert_eq!(
        first,
        Release {
            first_seen: 3_000,
            last_seen: 3_000,
            ..rel(H2, H2)
        },
        "every field is read back"
    );
}

#[test]
fn conn_store_reads_and_writes_through_the_store() {
    let cs = ConnStore::new(open());
    // The cache: a ttl of zero never expires; an entry is live while expires_at > now.
    assert_eq!(cs.cache_get("k", 100).expect("get"), None);
    cs.cache_set("k", b"v", Duration::from_secs(600), 100)
        .expect("set");
    assert_eq!(cs.cache_get("k", 699).expect("get"), Some(b"v".to_vec()));
    assert_eq!(cs.cache_get("k", 700).expect("get"), None, "expired");
    cs.cache_set("k", b"w", Duration::from_millis(90_500), 100)
        .expect("set");
    let expires: Option<i64> = cs.with(|c| {
        c.query_row("SELECT expires_at FROM kv_cache WHERE key = 'k'", [], |r| {
            r.get(0)
        })
        .expect("expires_at")
    });
    assert_eq!(expires, Some(190), "Unix(now + ttl), cut to seconds");
    cs.cache_set("n", b"", Duration::ZERO, 100).expect("set");
    assert_eq!(cs.cache_get("n", i64::MAX).expect("get"), Some(Vec::new()));

    // Releases.
    assert_eq!(cs.get_release(H1).expect("get"), None);
    cs.upsert_release(&rel(H1, "a"), 1_000).expect("upsert");
    cs.upsert_release(&rel(H1, "b"), 2_000).expect("upsert");
    let got = cs.get_release(H1).expect("get").expect("stored");
    assert_eq!(
        got,
        Release {
            first_seen: 1_000,
            last_seen: 2_000,
            ..rel(H1, "b")
        }
    );
    let n: i64 = cs.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM releases WHERE infohash = ?1",
            params![H1],
            |r| r.get(0),
        )
        .expect("count")
    });
    assert_eq!(n, 1);
}

#[test]
fn source_and_stored_releases_convert_like_go() {
    let r = source::Release {
        source: "nyaa".into(),
        info_hash: H1.into(),
        title: "t".into(),
        link: "l".into(),
        view_url: "v".into(),
        category: "1_2".into(),
        size: 5,
        seeders: 6,
        leechers: 7,
        downloads: 8,
        trusted: true,
        remake: true,
        pub_date: Some(9),
    };
    // Go's persist: the store has no category or downloads; first and last seen are the
    // store's.
    assert_eq!(
        r.to_stored(),
        Release {
            info_hash: H1.into(),
            source: "nyaa".into(),
            title: "t".into(),
            link: "l".into(),
            view_url: "v".into(),
            size: 5,
            seeders: 6,
            leechers: 7,
            trusted: true,
            remake: true,
            pub_date: Some(9),
            first_seen: 0,
            last_seen: 0,
        }
    );
    // Go's fromStore: category and downloads are empty.
    let back = source::Release::from_stored(&Release {
        first_seen: 1,
        last_seen: 2,
        ..r.to_stored()
    });
    assert_eq!(
        back,
        source::Release {
            category: String::new(),
            downloads: 0,
            ..r
        }
    );
}
