//! Search, studios and the covers getter (step 10): `browse::{search, studios,
//! cached_studio}`, `anilist::Client::studios` and `http::BlockingGet`, against closures and the
//! scripted `fake_http` server; nothing reaches the internet.

#[path = "common/fake_http.rs"]
mod fake_http;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;

use fake_http::{Reply, Server};
use mimamori_core::metadata::{ExternalId, Media, Title};
use mimamori_service::anilist::{Client, Options};
use mimamori_service::browse::{self, SEARCH_TTL, STUDIO_TTL};
use mimamori_service::covers;
use mimamori_service::http::BlockingGet;
use mimamori_service::source;
use mimamori_service::store::Store;

const T0: i64 = 1_792_411_200;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-browse-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn media(id: i64, romaji: &str, english: &str) -> Media {
    let mut titles = vec![Title {
        text: romaji.to_owned(),
        kind: "romaji".to_owned(),
    }];
    if !english.is_empty() {
        titles.push(Title {
            text: english.to_owned(),
            kind: "english".to_owned(),
        });
    }
    let ext = ExternalId {
        namespace: "anilist".to_owned(),
        id: id.to_string(),
    };
    Media {
        id: ext.clone(),
        ids: vec![ext],
        titles,
        format: "TV".to_owned(),
        status: "FINISHED".to_owned(),
        episodes: 12,
        year: 2023,
        cover: format!("https://s4.anilist.co/file/anilistcdn/media/anime/cover/large/{id}.jpg"),
        ..Media::default()
    }
}

#[test]
fn a_search_is_kept_ten_minutes() {
    let dir = temp_dir("search");
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    c.execute(
        "INSERT INTO series (id, list_status, updated_at) VALUES (154587, 'CURRENT', 0)",
        [],
    )
    .expect("series");
    let anilist = covers::anilist_dir(&dir);
    std::fs::create_dir_all(&anilist).expect("covers dir");
    std::fs::write(anilist.join("154587.jpg"), b"jpg").expect("cover");

    let calls = Cell::new(0);
    let mut searcher = |q: &str| {
        calls.set(calls.get() + 1);
        assert_eq!(q, "frieren", "the query is trimmed");
        Ok(vec![
            media(
                154_587,
                "Sousou no Frieren",
                "Frieren: Beyond Journey's End",
            ),
            media(999, "Other", ""),
        ])
    };
    let looked = Cell::new(0);
    let mut lookup = |ids: &[i64]| {
        looked.set(looked.get() + 1);
        assert_eq!(ids, [154_587, 999]);
        Ok(BTreeMap::from([(154_587, "Madhouse".to_owned())]))
    };
    let hits =
        browse::search(c, &dir, &mut searcher, &mut lookup, " frieren ", T0).expect("search");
    assert_eq!(hits.len(), 2);
    let f = &hits[0];
    assert_eq!(f.anilist_id, 154_587);
    assert_eq!(
        (f.romaji.as_str(), f.english.as_str()),
        ("Sousou no Frieren", "Frieren: Beyond Journey's End")
    );
    assert_eq!((f.format.as_str(), f.episodes, f.year), ("TV", 12, 2023));
    assert_eq!(f.studio, "Madhouse");
    assert_eq!(f.list_status.as_deref(), Some("CURRENT"));
    assert_eq!(f.cover, Some(anilist.join("154587.jpg")));
    assert_eq!(hits[1].list_status, None);
    assert_eq!(hits[1].studio, "", "no main studio");
    assert_eq!(hits[1].cover, None);

    // Within ten minutes, any spelling of the same query: from the cache, studios too.
    let again = browse::search(
        c,
        &dir,
        &mut searcher,
        &mut lookup,
        "FRIEREN",
        T0 + SEARCH_TTL - 1,
    )
    .expect("cached");
    assert_eq!(again, hits);
    assert_eq!((calls.get(), looked.get()), (1, 1));
    browse::search(
        c,
        &dir,
        &mut searcher,
        &mut lookup,
        "frieren",
        T0 + SEARCH_TTL,
    )
    .expect("again");
    assert_eq!(calls.get(), 2, "searched again after ten minutes");
    assert_eq!(looked.get(), 1, "the studios are kept longer");
}

#[test]
fn an_empty_query_searches_nothing_and_a_failure_is_an_error() {
    let dir = temp_dir("empty");
    let st = Store::open_in_memory().expect("store");
    let mut searcher = |_: &str| -> Result<Vec<Media>, String> { Err("anilist: 500".to_owned()) };
    let mut lookup = |_: &[i64]| -> Result<BTreeMap<i64, String>, String> { Ok(BTreeMap::new()) };
    let none =
        browse::search(st.conn(), &dir, &mut searcher, &mut lookup, "  ", T0).expect("empty");
    assert!(none.is_empty());
    let err =
        browse::search(st.conn(), &dir, &mut searcher, &mut lookup, "x", T0).expect_err("fails");
    assert!(err.to_string().contains("anilist: 500"), "{err}");
}

#[test]
fn studios_are_cached_and_a_failed_lookup_is_not() {
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    let mut failing =
        |_: &[i64]| -> Result<BTreeMap<i64, String>, String> { Err("down".to_owned()) };
    let got = browse::studios(c, &mut failing, &[1, 2], T0).expect("degrades");
    assert!(got.is_empty());
    assert_eq!(browse::cached_studio(c, 1, T0).expect("read"), None);

    let mut ok = |ids: &[i64]| -> Result<BTreeMap<i64, String>, String> {
        assert_eq!(ids, [1, 2]);
        Ok(BTreeMap::from([(1, "MAPPA".to_owned())]))
    };
    let got = browse::studios(c, &mut ok, &[1, 2], T0).expect("studios");
    assert_eq!(got.get(&1).map(String::as_str), Some("MAPPA"));
    assert_eq!(
        browse::cached_studio(c, 1, T0 + STUDIO_TTL - 1)
            .expect("read")
            .as_deref(),
        Some("MAPPA")
    );
    assert_eq!(
        browse::cached_studio(c, 2, T0).expect("read"),
        None,
        "none is kept as none"
    );
    let mut never = |_: &[i64]| -> Result<BTreeMap<i64, String>, String> { panic!("cached") };
    browse::studios(c, &mut never, &[1, 2], T0 + 60).expect("from the cache");
    assert_eq!(
        browse::cached_studio(c, 1, T0 + STUDIO_TTL).expect("read"),
        None,
        "expired"
    );
}

#[tokio::test]
async fn the_main_studio_query() {
    let server = Server::start(vec![Reply {
        status: 200,
        headers: BTreeMap::from([("Content-Type".to_owned(), "application/json".to_owned())]),
        body: r#"{"data":{"Page":{"media":[{"id":1,"studios":{"nodes":[{"name":"MAPPA"}]}},{"id":2,"studios":{"nodes":[]}}]}}}"#.to_owned(),
        ..Reply::default()
    }]);
    let client = Client::new(Options {
        url: server.url().to_owned(),
        ..Options::production(None)
    });
    let got = client.studios(&[1, 2]).await.expect("studios");
    assert_eq!(got, BTreeMap::from([(1, "MAPPA".to_owned())]));
    let (reqs, unused) = server.finish(1);
    assert_eq!(unused, 0);
    assert!(
        reqs[0]
            .query
            .contains("studios(isMain: true) { nodes { name } }"),
        "{}",
        reqs[0].query
    );
    assert_eq!(reqs[0].variables["ids"], serde_json::json!([1, 2]));
}

#[test]
fn the_cover_getter_reads_the_reply_and_follows_no_redirect() {
    let server = Server::start(vec![
        Reply {
            status: 200,
            headers: BTreeMap::from([("Content-Type".to_owned(), "image/jpeg".to_owned())]),
            body: "jpeg bytes".to_owned(),
            ..Reply::default()
        },
        Reply {
            status: 302,
            headers: BTreeMap::from([("Location".to_owned(), "/elsewhere".to_owned())]),
            ..Reply::default()
        },
    ]);
    let get = BlockingGet::with(source::http_client().no_proxy()).expect("getter");
    let mut r = get.get(&format!("{}/a.jpg", server.url())).expect("get");
    assert_eq!((r.status, r.content_type.as_str()), (200, "image/jpeg"));
    let mut body = String::new();
    r.body.read_to_string(&mut body).expect("body");
    assert_eq!(body, "jpeg bytes");
    let r = get.get(&format!("{}/b.jpg", server.url())).expect("get");
    assert_eq!(r.status, 302, "not followed");
    let (_, unused) = server.finish(2);
    assert_eq!(unused, 0, "two requests, no third");
}
