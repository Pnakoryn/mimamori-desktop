//! The screens' reads (step 10): `views::{up_next, episodes, episode_file, pending_asks,
//! sidebar_counts, list_rows, list_counts, series_page}` over one fixed library.
//!
//! The fixture (`world`), root 1 at `<tmp>/lib`:
//! - 1 Frieren: CURRENT, progress 2 of 28, FINISHED. Files: ep 1, ep 3, ep 4 twice (v1 is the
//!   ledger's file, v2 is newer). Ledger: 4 on disk (v1), 6 downloading (download at 50 %),
//!   7 skipped, 8 watched. Asks: ep 9 pending, ep 10 pending but past its expiry.
//! - 2 Bocchi: CURRENT, progress 0, RELEASING, 12 episodes, next is ep 5 at `AIRS_AT`; file ep 2.
//! - 3 Planned: PLANNING, file ep 1.
//! - 4 Rewatch: REPEATING, progress 0, file ep 1.

use std::path::{Path, PathBuf};

use mimamori_service::store::Store;
use mimamori_service::views::{
    self, AskItem, Counts, EpisodeState, ListTab, PickSummary, UpNextItem,
};
use rusqlite::Connection;

const NOW: i64 = 1_792_411_200;
const AIRS_AT: i64 = 1_800_000_000;
const HASH9: &str = "9999999999999999999999999999999999999999";
const HASH10: &str = "1010101010101010101010101010101010101010";

fn root() -> PathBuf {
    std::env::temp_dir().join("mimamori-views").join("lib")
}

fn covers() -> PathBuf {
    std::env::temp_dir().join("mimamori-views").join("covers")
}

fn file(rel: &str) -> PathBuf {
    rel.split('/').fold(root(), |p, part| p.join(part))
}

fn series(
    c: &Connection,
    id: i64,
    romaji: &str,
    status: &str,
    progress: i64,
    airing: &str,
    eps: i64,
) {
    c.execute(
        "INSERT INTO series (id, title_romaji, list_status, progress, airing_status, episodes,
                             format, season_year, cover_file, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'TV', 2023, ?7, 0)",
        rusqlite::params![
            id,
            romaji,
            status,
            progress,
            airing,
            eps,
            format!("{id}.jpg")
        ],
    )
    .expect("series");
}

fn local(c: &Connection, id: i64, series_id: i64, rel: &str, ep: f64, version: i64, mtime: i64) {
    c.execute(
        "INSERT INTO local_files (id, series_id, root_id, path, ep_from, ep_to, version, mtime,
                                  status, scanned_at)
         VALUES (?1, ?2, 1, ?3, ?4, ?4, ?5, ?6, 'present', 0)",
        rusqlite::params![id, series_id, rel, ep, version, mtime],
    )
    .expect("file");
}

fn world() -> Store {
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    c.execute(
        "INSERT INTO library_roots (id, path, added_at) VALUES (1, ?1, 0)",
        [root().display().to_string()],
    )
    .expect("root");
    series(c, 1, "Sousou no Frieren", "CURRENT", 2, "FINISHED", 28);
    series(c, 2, "Bocchi the Rock!", "CURRENT", 0, "RELEASING", 12);
    c.execute(
        "UPDATE series SET next_airing_ep = 5, next_airing_at = ?1 WHERE id = 2",
        [AIRS_AT],
    )
    .expect("airing");
    series(c, 3, "Planned", "PLANNING", 0, "FINISHED", 12);
    series(c, 4, "Rewatch", "REPEATING", 0, "FINISHED", 12);

    local(c, 11, 1, "Frieren/01.mkv", 1.0, 1, 100);
    local(c, 13, 1, "Frieren/03.mkv", 3.0, 1, 300);
    local(c, 14, 1, "Frieren/04.mkv", 4.0, 1, 400);
    local(c, 15, 1, "Frieren/04v2.mkv", 4.0, 2, 450);
    local(c, 22, 2, "Bocchi/02.mkv", 2.0, 1, 200);
    local(c, 31, 3, "Planned/01.mkv", 1.0, 1, 500);
    local(c, 41, 4, "Rewatch/01.mkv", 1.0, 1, 50);

    c.execute(
        "INSERT INTO downloads (id, infohash, series_id, ep_from, ep_to, state, added_at, progress)
         VALUES (1, 'dl6', 1, 6, 6, 'downloading', 0, 0.5)",
        [],
    )
    .expect("download");
    c.execute_batch(
        "INSERT INTO episode_state (series_id, episode, state, local_file_id, download_id, actor, updated_at) VALUES
            (1, 4, 'on_disk', 14, NULL, 'library', 0),
            (1, 6, 'downloading', NULL, 1, 'dispatch', 0),
            (1, 7, 'skipped', NULL, NULL, 'user', 0),
            (1, 8, 'watched', NULL, NULL, 'user', 0);",
    )
    .expect("ledger");
    c.execute_batch(&format!(
        "INSERT INTO releases (infohash, source, title, size, seeders, first_seen, last_seen) VALUES
            ('{HASH9}', 'nyaa', '[SubsPlease] Sousou no Frieren - 09 (1080p).mkv', 1400000000, 321, 0, 0),
            ('{HASH10}', 'nyaa', '[SubsPlease] Sousou no Frieren - 10 (1080p).mkv', 1400000000, 300, 0, 0);
         INSERT INTO approvals (id, series_id, infohash, episodes, ep_from, ep_to, reasons, status, created_at, expires_at) VALUES
            (1, 1, '{HASH9}', '[9]', 9, 9, '[\"group SubsPlease is first in your list\",\"1080p\"]', 'pending', 0, {}),
            (2, 1, '{HASH10}', '[10]', 10, 10, '[]', 'pending', 0, {});",
        NOW + 3600,
        NOW - 1
    ))
    .expect("asks");
    c.execute(
        "INSERT INTO series_list_entries (series_id, instance, status, progress, score, notes, updated_at)
         VALUES (1, 'anilist', 'CURRENT', 2, 8.5, 'great', 0)",
        [],
    )
    .expect("entry");
    c.execute(
        "INSERT INTO library_folders (root_id, path, series_id, method, scanned_at, own)
         VALUES (1, 'Frieren', 1, 'auto', 0, 1)",
        [],
    )
    .expect("folder");
    c.execute(
        "INSERT INTO kv_cache (key, value, expires_at) VALUES ('studio:1', 'Madhouse', NULL)",
        [],
    )
    .expect("studio");
    st
}

#[test]
fn up_next_has_the_watching_series_with_their_next_episode_on_disk() {
    let st = world();
    let got = views::up_next(st.conn(), &covers(), NOW).expect("up next");
    assert_eq!(
        got,
        vec![
            UpNextItem {
                series_id: 1,
                title: "Sousou no Frieren".to_owned(),
                cover: Some(covers().join("1.jpg")),
                next_ep: 3,
                on_disk: 2,
            },
            UpNextItem {
                series_id: 4,
                title: "Rewatch".to_owned(),
                cover: Some(covers().join("4.jpg")),
                next_ep: 1,
                on_disk: 1,
            },
        ],
        "newest next file first (mtime 300, then 50); Bocchi's ep 1 is not on disk; Planned is not watching"
    );
}

#[test]
fn the_episode_rows_of_a_finished_series() {
    let st = world();
    let rows = views::episodes(st.conn(), 1, NOW).expect("episodes");
    assert_eq!(rows.len(), 28);
    let state = |ep: u32| rows[usize::try_from(ep - 1).expect("ep")].state.clone();
    assert_eq!(
        state(1),
        EpisodeState::Watched,
        "watched wins over the file"
    );
    assert_eq!(state(2), EpisodeState::Watched);
    assert_eq!(
        state(3),
        EpisodeState::OnDisk {
            path: file("Frieren/03.mkv")
        }
    );
    assert_eq!(
        state(4),
        EpisodeState::OnDisk {
            path: file("Frieren/04.mkv")
        },
        "the ledger's file, not the newer version"
    );
    assert_eq!(state(5), EpisodeState::Released { pick: None });
    assert_eq!(state(6), EpisodeState::Downloading { progress: 0.5 });
    assert_eq!(state(7), EpisodeState::NotWanted);
    assert_eq!(
        state(8),
        EpisodeState::Watched,
        "marked watched in the ledger"
    );
    assert_eq!(
        state(9),
        EpisodeState::Released {
            pick: Some(PickSummary {
                approval_id: 1,
                title: "[SubsPlease] Sousou no Frieren - 09 (1080p).mkv".to_owned(),
                size: 1_400_000_000,
                seeders: 321,
                reasons: vec![
                    "group SubsPlease is first in your list".to_owned(),
                    "1080p".to_owned()
                ],
                infohash: HASH9.to_owned(),
            })
        }
    );
    assert_eq!(
        state(10),
        EpisodeState::Released { pick: None },
        "the ask expired"
    );
    assert_eq!(state(28), EpisodeState::Released { pick: None });
}

#[test]
fn the_episode_rows_of_an_airing_series() {
    let st = world();
    let rows = views::episodes(st.conn(), 2, NOW).expect("episodes");
    let states: Vec<EpisodeState> = rows.into_iter().map(|r| r.state).collect();
    let mut want = vec![
        EpisodeState::Released { pick: None },
        EpisodeState::OnDisk {
            path: file("Bocchi/02.mkv"),
        },
        EpisodeState::Released { pick: None },
        EpisodeState::Released { pick: None },
        EpisodeState::Airs { at: AIRS_AT },
    ];
    want.extend(std::iter::repeat_n(EpisodeState::Unknown, 7));
    assert_eq!(
        states, want,
        "released up to the episode before the next airing"
    );
    assert!(
        views::episodes(st.conn(), 999, NOW)
            .expect("none")
            .is_empty()
    );
}

#[test]
fn the_file_to_play() {
    let st = world();
    let c = st.conn();
    assert_eq!(
        views::episode_file(c, 1, 3).expect("3"),
        Some(file("Frieren/03.mkv"))
    );
    assert_eq!(
        views::episode_file(c, 1, 4).expect("4"),
        Some(file("Frieren/04.mkv"))
    );
    assert_eq!(
        views::episode_file(c, 1, 1).expect("1"),
        Some(file("Frieren/01.mkv"))
    );
    assert_eq!(views::episode_file(c, 1, 5).expect("5"), None);
    c.execute(
        "DELETE FROM episode_state WHERE series_id = 1 AND episode = 4",
        [],
    )
    .expect("forget");
    assert_eq!(
        views::episode_file(c, 1, 4).expect("4"),
        Some(file("Frieren/04v2.mkv")),
        "without a ledger file: the highest version"
    );
}

#[test]
fn the_asks_and_the_sidebar() {
    let st = world();
    let asks = views::pending_asks(st.conn(), &covers(), NOW).expect("asks");
    assert_eq!(
        asks,
        vec![AskItem {
            approval_id: 1,
            series_id: 1,
            series_title: "Sousou no Frieren".to_owned(),
            ep_from: Some(9),
            ep_to: Some(9),
            release_title: "[SubsPlease] Sousou no Frieren - 09 (1080p).mkv".to_owned(),
            why: vec![
                "group SubsPlease is first in your list".to_owned(),
                "1080p".to_owned()
            ],
            size: 1_400_000_000,
            cover: Some(covers().join("1.jpg")),
        }]
    );
    assert_eq!(
        views::sidebar_counts(st.conn(), NOW).expect("counts"),
        Counts {
            up_next: 3,
            downloads: 1
        },
        "two series to watch and one ask; one running download"
    );
}

#[test]
fn the_list_tabs() {
    let st = world();
    let c = st.conn();
    let rows = views::list_rows(c, &covers(), ListTab::Watching).expect("watching");
    let ids: Vec<i64> = rows.iter().map(|r| r.series_id).collect();
    assert_eq!(ids, vec![2, 4, 1], "by title: Bocchi, Rewatch, Sousou");
    let f = &rows[2];
    assert_eq!((f.progress, f.episodes, f.new_on_disk), (2, Some(28), 2));
    assert!((f.score - 8.5).abs() < 1e-9);
    assert_eq!((f.format.as_str(), f.season), ("TV", Some(2023)));
    assert_eq!(rows[0].score, 0.0, "no list entry: no score");
    let planned = views::list_rows(c, &covers(), ListTab::Planning).expect("planning");
    assert_eq!(planned.len(), 1);
    assert_eq!(planned[0].new_on_disk, 1);
    assert_eq!(
        views::list_counts(c).expect("counts"),
        vec![
            (ListTab::Watching, 3),
            (ListTab::Planning, 1),
            (ListTab::Completed, 0),
            (ListTab::Paused, 0),
            (ListTab::Dropped, 0),
        ]
    );
}

#[test]
fn the_series_names() {
    let st = world();
    st.conn()
        .execute_batch(
            "UPDATE series SET title_english = 'Frieren', title_native = '葬送のフリーレン' WHERE id = 1;
             INSERT INTO series_titles (series_id, title, kind, normalized) VALUES
                (1, 'Sousou no Frieren', 'main', ''),
                (1, 'Frieren at the Funeral', 'synonym', '');
             UPDATE series SET list_status = '' WHERE id = 2;",
        )
        .expect("titles");
    let all = views::series_names(st.conn()).expect("names");
    let ids: Vec<i64> = all.iter().map(|s| s.series_id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4], "on the list or not");
    assert_eq!(all[0].title, "Sousou no Frieren");
    assert_eq!(
        all[0].others,
        ["Frieren", "Frieren at the Funeral", "葬送のフリーレン"]
    );
    assert_eq!(all[0].list_status, "CURRENT");
    assert!(all[1].others.is_empty() && all[1].list_status.is_empty());
}

#[test]
fn the_series_page() {
    let st = world();
    let p = views::series_page(st.conn(), &covers(), 1, NOW)
        .expect("page")
        .expect("series 1");
    assert_eq!(p.title, "Sousou no Frieren");
    assert_eq!(
        (p.format.as_str(), p.episodes, p.season_year),
        ("TV", Some(28), Some(2023))
    );
    assert_eq!(p.studio.as_deref(), Some("Madhouse"));
    assert_eq!(p.cover, Some(covers().join("1.jpg")));
    let e = p.entry.expect("entry");
    assert_eq!(
        (e.status.as_str(), e.progress, e.notes.as_str()),
        ("CURRENT", 2, "great")
    );
    assert!((e.score - 8.5).abs() < 1e-9);
    assert_eq!(p.folder, Some(file("Frieren")));
    let b = views::series_page(st.conn(), Path::new("/c"), 2, NOW)
        .expect("page")
        .expect("series 2");
    assert_eq!((b.studio, b.entry, b.folder), (None, None, None));
    assert!(
        views::series_page(st.conn(), &covers(), 999, NOW)
            .expect("page")
            .is_none()
    );
}
