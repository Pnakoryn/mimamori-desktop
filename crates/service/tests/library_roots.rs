//! Several library roots (#51): the store reads carry each row's root, `own` and
//! `ignore_kind`; attention stays within a root; a series with its own folder can be deleted.

use mimamori_core::library::{FileStatus, IgnoreKind, find_attention};
use mimamori_service::store::{Store, list_library_folders, list_local_files};
use rusqlite::Connection;

fn store() -> Store {
    let st = Store::open_in_memory().expect("open");
    st.conn()
        .execute_batch(
            "INSERT INTO library_roots (id, path, added_at) VALUES (1, '/a', 0), (2, '/b', 0);
             INSERT INTO series (id, title_romaji, updated_at) VALUES (7, 'Show', 0), (8, 'Other', 0);",
        )
        .expect("seed");
    st
}

fn folder(
    c: &Connection,
    root: i64,
    path: &str,
    series: Option<i64>,
    suggestion: Option<i64>,
    own: bool,
) {
    c.execute(
        "INSERT INTO library_folders (root_id, path, series_id, confidence, method, suggestion,
                                      scanned_at, own)
         VALUES (?1, ?2, ?3, 0.9, ?4, ?5, 0, ?6)",
        rusqlite::params![
            root,
            path,
            series,
            if series.is_some() { "auto" } else { "none" },
            suggestion,
            own
        ],
    )
    .expect("folder");
}

fn unknown_file(c: &Connection, root: i64, path: &str) {
    c.execute(
        "INSERT INTO local_files (root_id, path, scanned_at, status) VALUES (?1, ?2, 0, 'unknown')",
        rusqlite::params![root, path],
    )
    .expect("file");
}

#[test]
fn reads_carry_root_own_and_ignore_kind() {
    let st = store();
    let c = st.conn();
    folder(c, 2, "Show", Some(7), None, true);
    folder(c, 1, "Show", None, None, false);
    c.execute_batch(
        "INSERT INTO local_files (root_id, path, scanned_at, status, ignore_kind)
         VALUES (2, 'Show/NCOP.mkv', 0, 'ignored', 'not_episode'),
                (1, 'Show/01.mkv', 0, 'unknown', '');",
    )
    .expect("files");

    let folders = list_library_folders(c).expect("folders");
    let got: Vec<(i64, &str, bool)> = folders
        .iter()
        .map(|f| (f.root_id, f.path.as_str(), f.own))
        .collect();
    assert_eq!(got, [(1, "Show", false), (2, "Show", true)]);

    let files = list_local_files(c).expect("files");
    let got: Vec<(i64, &str, FileStatus, IgnoreKind)> = files
        .iter()
        .map(|f| (f.root_id, f.path.as_str(), f.status, f.ignore_kind))
        .collect();
    assert_eq!(
        got,
        [
            (1, "Show/01.mkv", FileStatus::Unknown, IgnoreKind::None),
            (
                2,
                "Show/NCOP.mkv",
                FileStatus::Ignored,
                IgnoreKind::NotEpisode
            ),
        ]
    );
}

#[test]
fn unknown_ignore_kind_is_an_error() {
    let st = store();
    // The CHECK keeps a bad kind out of the table; a renamed kind in the code would still
    // fail the read rather than pass as None.
    let err = st
        .conn()
        .execute(
            "INSERT INTO local_files (root_id, path, scanned_at, status, ignore_kind)
             VALUES (1, 'x.mkv', 0, 'ignored', 'nope')",
            [],
        )
        .expect_err("check");
    assert!(err.to_string().contains("CHECK"), "{err}");
    for k in [
        "",
        "extras",
        "not_episode",
        "special",
        "hardlink",
        "override_extra",
        "override_ignore",
    ] {
        let kind = IgnoreKind::parse(k).unwrap_or_else(|| panic!("{k:?}"));
        assert_eq!(kind.as_str(), k);
    }
}

#[test]
fn attention_stays_within_a_root() {
    let st = store();
    let c = st.conn();
    // Root 1's "Show" is mapped; root 2's "Show" is unmapped with a guess of 7. Only the
    // file under root 2 needs attention, and it is reported once.
    folder(c, 1, "Show", Some(8), None, false);
    folder(c, 2, "Show", None, Some(7), false);
    unknown_file(c, 1, "Show/01.mkv");
    unknown_file(c, 2, "Show/01.mkv");
    unknown_file(c, 2, "Show/02.mkv");

    let att = find_attention(
        &list_library_folders(c).unwrap(),
        &list_local_files(c).unwrap(),
    );
    assert_eq!(att.len(), 1, "{att:?}");
    assert_eq!(
        att[&7],
        [
            "2 unplaced files in \"Show\" may be episodes of this series; map the folder to its series"
        ]
    );
}

#[test]
fn places_of_two_roots_stay_apart() {
    let st = store();
    let c = st.conn();
    folder(c, 1, "Show", None, Some(7), false);
    folder(c, 2, "Show", None, Some(7), false);
    unknown_file(c, 1, "Show/01.mkv");
    unknown_file(c, 2, "Show/01.mkv");

    let att = find_attention(
        &list_library_folders(c).unwrap(),
        &list_local_files(c).unwrap(),
    );
    let one =
        "1 unplaced file in \"Show\" may be episodes of this series; map the folder to its series";
    assert_eq!(att[&7], [one, one]);
}

#[test]
fn deleting_a_series_keeps_its_folder_rows() {
    let st = store();
    let c = st.conn();
    folder(c, 1, "Show", Some(7), None, true);
    c.execute("DELETE FROM series WHERE id = 7", [])
        .expect("delete series");
    let folders = list_library_folders(c).expect("folders");
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].series_id, None);
}

#[test]
fn one_own_folder_per_series() {
    let st = store();
    let c = st.conn();
    folder(c, 1, "Show", Some(7), None, true);
    folder(c, 2, "Show", Some(7), None, false);
    let err = c
        .execute("UPDATE library_folders SET own = 1 WHERE root_id = 2", [])
        .expect_err("second own folder");
    assert!(err.to_string().contains("UNIQUE"), "{err}");
}

#[test]
fn removing_a_root_removes_its_rows() {
    let st = store();
    let c = st.conn();
    folder(c, 2, "Show", Some(7), None, true);
    unknown_file(c, 2, "Show/01.mkv");
    unknown_file(c, 1, "Show/01.mkv");
    c.execute("DELETE FROM library_roots WHERE id = 2", [])
        .expect("delete root");
    assert_eq!(list_library_folders(c).unwrap().len(), 0);
    let files = list_local_files(c).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].root_id, 1);
}
