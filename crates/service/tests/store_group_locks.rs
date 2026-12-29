//! Group locks, blocked releases and the last aired episode (#109, P4b), ported from
//! mimamori v0.1.0 `internal/store` (`grouplock.go`: `GroupLock`, `LockGroupIfUnset`,
//! `EpisodeGroups`; `blocked.go`: `BlockRelease`; the `series.last_aired_ep`/`last_aired_at`
//! columns Go's group-wait notice reads). There is no oracle file for these: the
//! expectations below are Go's SQL.

use std::collections::BTreeMap;

use mimamori_core::rules::{GroupLock, LockOrigin};
use mimamori_service::store::{
    Store, block_release, blocked_releases, episode_groups, group_lock, group_locks, last_aired,
    lock_group_if_unset,
};
use rusqlite::{Connection, params};

fn open() -> Store {
    let st = Store::open_in_memory().expect("open");
    st.conn()
        .execute_batch(
            "INSERT INTO series (id, title_romaji, updated_at) VALUES (7, 'Show', 0), (8, 'Other', 0), (9, 'Third', 0);",
        )
        .expect("seed series");
    st
}

fn lock_row(c: &Connection, series: i64) -> Option<(String, String, i64)> {
    c.query_row(
        "SELECT group_name, origin, updated_at FROM series_group_lock WHERE series_id = ?1",
        [series],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .ok()
}

/// A release of `series` covering `from..=to` (`to` NULL: one episode) with a parsed group.
fn release(
    c: &Connection,
    hash: &str,
    series: i64,
    from: i64,
    to: Option<i64>,
    group: Option<&str>,
) {
    let parsed = group.map_or_else(|| "{}".to_owned(), |g| format!(r#"{{"Group":"{g}"}}"#));
    c.execute(
        "INSERT INTO releases (infohash, source, title, parsed_json, series_id, ep_from, ep_to, first_seen, last_seen)
         VALUES (?1, 'nyaa', ?1, ?2, ?3, ?4, ?5, 0, 0)",
        params![hash, parsed, series, from, to],
    )
    .expect("insert release");
}

#[test]
fn lock_only_a_series_without_a_row() {
    let st = open();
    let c = st.conn();
    assert_eq!(group_lock(c, 7).expect("lock"), None);
    assert!(lock_group_if_unset(c, 7, "SubsPlease", LockOrigin::Schedule, 100).expect("lock"));
    assert_eq!(
        group_lock(c, 7).expect("lock"),
        Some(GroupLock {
            group: "SubsPlease".into(),
            origin: LockOrigin::Schedule
        })
    );
    assert_eq!(
        lock_row(c, 7),
        Some(("SubsPlease".into(), "schedule".into(), 100))
    );
    assert!(
        !lock_group_if_unset(c, 7, "Erai-raws", LockOrigin::Download, 200).expect("lock"),
        "a lock row stays"
    );
    assert_eq!(
        lock_row(c, 7),
        Some(("SubsPlease".into(), "schedule".into(), 100))
    );
    // An 'unlocked' row is a row: nothing infers or downloads a lock over it.
    c.execute(
        "INSERT INTO series_group_lock (series_id, group_name, origin, updated_at) VALUES (8, '', 'unlocked', 50)",
        [],
    )
    .expect("unlocked row");
    assert!(!lock_group_if_unset(c, 8, "Grp", LockOrigin::Inferred, 300).expect("lock"));
    assert_eq!(
        group_lock(c, 8).expect("lock"),
        Some(GroupLock {
            group: String::new(),
            origin: LockOrigin::Unlocked
        })
    );
    assert_eq!(group_locks(c).expect("locks").len(), 2);
}

#[test]
fn every_origin_is_stored_by_name() {
    let st = open();
    let c = st.conn();
    for (series, origin, name) in [
        (7, LockOrigin::Download, "download"),
        (8, LockOrigin::Inferred, "inferred"),
        (9, LockOrigin::Manual, "manual"),
    ] {
        assert!(lock_group_if_unset(c, series, "Grp", origin, 1).expect("lock"));
        assert_eq!(lock_row(c, series).map(|r| r.1), Some(name.to_owned()));
    }
}

#[test]
fn a_lock_row_with_an_unknown_origin_is_an_error() {
    let st = open();
    let c = st.conn();
    c.execute_batch(
        "PRAGMA ignore_check_constraints = ON;
         INSERT INTO series_group_lock (series_id, group_name, origin, updated_at) VALUES (7, 'Grp', 'bogus', 1);
         PRAGMA ignore_check_constraints = OFF;",
    )
    .expect("bad row");
    assert!(group_lock(c, 7).is_err(), "fails closed");
    assert_eq!(group_lock(c, 8).expect("lock"), None);
}

#[test]
fn episode_groups_of_the_releases_covering_an_episode() {
    let st = open();
    let c = st.conn();
    release(c, "a", 7, 3, None, Some("SubsPlease"));
    release(c, "b", 7, 1, Some(12), Some("Erai-raws"));
    release(c, "c", 7, 3, Some(3), Some("SubsPlease"));
    release(c, "d", 7, 4, Some(4), Some("Other"));
    release(c, "e", 7, 2, Some(5), None);
    release(c, "f", 8, 3, None, Some("Elsewhere"));
    assert_eq!(
        episode_groups(c, 7, 3).expect("groups"),
        vec!["", "Erai-raws", "SubsPlease"],
        "distinct, sorted; no group parsed is \"\"; a NULL ep_to is one episode"
    );
    assert_eq!(
        episode_groups(c, 7, 13).expect("groups"),
        Vec::<String>::new()
    );
    assert_eq!(episode_groups(c, 8, 3).expect("groups"), vec!["Elsewhere"]);
}

#[test]
fn block_release_keeps_the_first_row_and_lower_cases_the_hash() {
    let st = open();
    let c = st.conn();
    block_release(c, 7, "ABCDEF", "[Grp] Show - 01", 100, "user").expect("block");
    block_release(c, 7, "abcdef", "again", 200, "link").expect("block again");
    block_release(c, 8, "ABCDEF", "[Grp] Other - 01", 300, "user").expect("block");
    let blocked = blocked_releases(c).expect("blocked");
    let first = &blocked[&7]["abcdef"];
    assert_eq!(
        (
            first.title.as_str(),
            first.blocked_at,
            first.blocked_by.as_str()
        ),
        ("[Grp] Show - 01", 100, "user")
    );
    assert_eq!(blocked[&7].len(), 1);
    assert_eq!(blocked[&8]["abcdef"].title, "[Grp] Other - 01");
}

#[test]
fn last_aired_of_series_with_both_columns() {
    let st = open();
    let c = st.conn();
    c.execute_batch(
        "UPDATE series SET last_aired_ep = 5, last_aired_at = 1000 WHERE id = 7;
         UPDATE series SET last_aired_ep = 3 WHERE id = 8;
         UPDATE series SET last_aired_at = 2000 WHERE id = 9;",
    )
    .expect("aired");
    assert_eq!(
        last_aired(c).expect("aired"),
        BTreeMap::from([(7, (5, 1000))])
    );
}
