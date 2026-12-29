//! Download writes (#109, P4b), ported from mimamori v0.1.0 `internal/store`
//! (`wanted.go`: `UpsertDownload`; `ledger.go`: `RedownloadDownload`; `embedded.go`:
//! `DownloadStateOf`). There is no oracle file for these: the expectations below are Go's
//! SQL. The dispatch and track oracles exercise them again through dispatch.

use mimamori_service::store::{
    self, Download, DownloadState, Store, download_state_of, list_downloads, redownload_download,
    upsert_download,
};
use rusqlite::Connection;

fn open() -> Store {
    let st = Store::open_in_memory().expect("open");
    st.conn()
        .execute_batch(
            "INSERT INTO series (id, title_romaji, updated_at) VALUES (7, 'Show', 0), (8, 'Other', 0);",
        )
        .expect("seed series");
    st
}

fn dl(hash: &str) -> Download {
    Download {
        id: 0,
        info_hash: hash.to_owned(),
        series_id: Some(7),
        ep_from: Some(1),
        ep_to: Some(3),
        episodes: Some(vec![1, 2, 3]),
        client_id: hash.to_owned(),
        save_path: "/library/Show".to_owned(),
        state: DownloadState::Queued,
        added_at: 1000,
        finished_at: None,
        stalled_since: None,
        error: String::new(),
        progress: 0.0,
    }
}

/// The stored `episodes` text (NULL as `None`).
fn episodes_text(c: &Connection, hash: &str) -> Option<String> {
    c.query_row(
        "SELECT episodes FROM downloads WHERE infohash = ?1",
        [hash],
        |r| r.get(0),
    )
    .expect("episodes")
}

#[test]
fn upsert_inserts_then_updates_all_but_id_and_added_at() {
    let st = open();
    let c = st.conn();
    upsert_download(c, &dl("aa")).expect("insert");
    upsert_download(c, &dl("bb")).expect("insert");
    let mut d = dl("aa");
    d.id = 99; // ignored
    d.series_id = Some(8);
    d.ep_from = Some(2);
    d.ep_to = Some(2);
    d.episodes = Some(vec![2]);
    d.client_id = "client".into();
    d.save_path = "/library/Other".into();
    d.state = DownloadState::Completed;
    d.added_at = 5000; // kept from the insert
    d.finished_at = Some(6000);
    d.stalled_since = Some(5500);
    d.error = "err".into();
    d.progress = 1.0;
    upsert_download(c, &d).expect("update");
    let got = list_downloads(c).expect("list");
    assert_eq!(got.len(), 2);
    let a = &got[0];
    assert_eq!(a.id, 1, "the row keeps its id");
    assert_eq!(a.info_hash, "aa");
    assert_eq!(a.series_id, Some(8));
    assert_eq!((a.ep_from, a.ep_to), (Some(2), Some(2)));
    assert_eq!(a.client_id, "client");
    assert_eq!(a.save_path, "/library/Other");
    assert_eq!(a.state, DownloadState::Completed);
    assert_eq!(a.added_at, 1000, "added_at is not updated");
    assert_eq!(a.finished_at, Some(6000));
    assert_eq!(a.stalled_since, Some(5500));
    assert_eq!(a.error, "err");
    assert!((a.progress - 1.0).abs() < f64::EPSILON);
    assert_eq!(episodes_text(c, "aa").as_deref(), Some("[2]"));
    assert_eq!(got[1].id, 2);
}

#[test]
fn upsert_without_episodes_keeps_the_stored_ones() {
    let st = open();
    let c = st.conn();
    upsert_download(c, &dl("aa")).expect("insert");
    let mut d = dl("aa");
    d.episodes = None;
    d.state = DownloadState::Downloading;
    upsert_download(c, &d).expect("update");
    assert_eq!(episodes_text(c, "aa").as_deref(), Some("[1,2,3]"));
    let mut fresh = dl("bb");
    fresh.episodes = None;
    upsert_download(c, &fresh).expect("insert");
    assert_eq!(episodes_text(c, "bb"), None, "None is stored as NULL");
    let mut empty = dl("cc");
    empty.episodes = Some(Vec::new());
    upsert_download(c, &empty).expect("insert");
    assert_eq!(episodes_text(c, "cc").as_deref(), Some("[]"));
}

#[test]
fn upsert_clears_nullable_columns() {
    let st = open();
    let c = st.conn();
    let mut d = dl("aa");
    d.finished_at = Some(10);
    d.stalled_since = Some(20);
    upsert_download(c, &d).expect("insert");
    d.series_id = None;
    d.ep_from = None;
    d.ep_to = None;
    d.finished_at = None;
    d.stalled_since = None;
    upsert_download(c, &d).expect("update");
    let a = &list_downloads(c).expect("list")[0];
    assert_eq!(
        (
            a.series_id,
            a.ep_from,
            a.ep_to,
            a.finished_at,
            a.stalled_since
        ),
        (None, None, None, None, None)
    );
}

#[test]
fn redownload_resets_the_row() {
    let st = open();
    let c = st.conn();
    let mut d = dl("aa");
    d.state = DownloadState::Failed;
    d.finished_at = Some(1500);
    d.stalled_since = Some(1400);
    d.error = "stalled: no progress for 6h0m0s".into();
    d.progress = 0.4;
    upsert_download(c, &d).expect("insert");
    let mut again = dl("aa");
    again.series_id = Some(8);
    again.ep_from = Some(4);
    again.ep_to = Some(5);
    again.episodes = None;
    again.client_id = "again".into();
    again.save_path = "/library/Other".into();
    again.state = DownloadState::Queued;
    again.added_at = 3000;
    // These are reset whatever the argument says.
    again.finished_at = Some(1);
    again.stalled_since = Some(1);
    again.error = "ignored".into();
    again.progress = 0.9;
    redownload_download(c, &again).expect("redownload");
    let a = &list_downloads(c).expect("list")[0];
    assert_eq!(a.id, 1);
    assert_eq!(a.series_id, Some(8));
    assert_eq!((a.ep_from, a.ep_to), (Some(4), Some(5)));
    assert_eq!(a.client_id, "again");
    assert_eq!(a.save_path, "/library/Other");
    assert_eq!(a.state, DownloadState::Queued);
    assert_eq!(a.added_at, 3000, "added again now");
    assert_eq!((a.finished_at, a.stalled_since), (None, None));
    assert_eq!(a.error, "");
    assert!(a.progress.abs() < f64::EPSILON);
    assert_eq!(
        episodes_text(c, "aa"),
        None,
        "the episodes asked for this time: None is NULL here, unlike upsert"
    );
    assert!(matches!(
        redownload_download(c, &dl("zz")),
        Err(store::Error::NotFound)
    ));
}

#[test]
fn download_state_of_lower_cases_the_hash() {
    let st = open();
    let c = st.conn();
    let mut d = dl("abcdef");
    d.state = DownloadState::Stalled;
    d.save_path = "/library/Show One".into();
    upsert_download(c, &d).expect("insert");
    assert_eq!(
        download_state_of(c, "ABCDEF").expect("state"),
        Some((DownloadState::Stalled, "/library/Show One".to_owned()))
    );
    assert_eq!(
        download_state_of(c, "abcdef").expect("state").map(|s| s.0),
        Some(DownloadState::Stalled)
    );
    assert_eq!(download_state_of(c, "other").expect("state"), None);
    // Go lower-cases the argument only: a row stored in upper case is not found.
    upsert_download(c, &dl("UPPER")).expect("insert");
    assert_eq!(download_state_of(c, "UPPER").expect("state"), None);
}
