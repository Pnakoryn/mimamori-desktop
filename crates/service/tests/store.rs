//! The store foundation (#38): open, migrations, pragmas, settings, cache and transactions.
//!
//! Schema v1 is `crates/service/migrations/0001_init.sql` (mimamori v0.1.0's schema minus the
//! server-only and later-step tables, `docs/decisions/2026-12-17-38-store-schema.md`).

use std::fs;
use std::path::PathBuf;

use mimamori_service::store::{
    Error, MIGRATIONS, Store, cache_get, cache_purge, cache_set, delete_setting, get_setting,
    set_setting,
};
use rusqlite::Connection;
use serde_json::{Value, json};

/// The 36 tables of schema v1 plus the migration bookkeeping, sorted.
const TABLES: [&str; 37] = [
    "anilist_media",
    "approvals",
    "blocked_releases",
    "decisions",
    "downloads",
    "engine_torrents",
    "episode_history",
    "episode_keep",
    "episode_replacements",
    "episode_state",
    "external_id_rejections",
    "external_ids",
    "file_overrides",
    "group_priority",
    "id_conflicts",
    "ignore_patterns",
    "kv_cache",
    "library_folders",
    "library_roots",
    "list_edit_queue",
    "local_files",
    "pins",
    "playback",
    "releases",
    "rules",
    "runs",
    "schema_migrations",
    "search_state",
    "series",
    "series_gates",
    "series_group_lock",
    "series_list_entries",
    "series_queries",
    "series_relations",
    "series_titles",
    "settings",
    "upgrades",
];

/// A fresh, empty directory for one test.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-store-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn tables(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .expect("prepare");
    stmt.query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).expect(sql)
}

fn add_series(conn: &Connection, id: i64) {
    conn.execute("INSERT INTO series (id, updated_at) VALUES (?1, 1)", [id])
        .expect("insert series");
}

#[test]
fn migrations_are_numbered_from_one() {
    for (i, m) in MIGRATIONS.iter().enumerate() {
        assert_eq!(
            m.version as usize,
            i + 1,
            "migration {} is out of order",
            m.name
        );
    }
    assert_eq!(MIGRATIONS[0].name, "init");
    assert!(MIGRATIONS[0].sql.contains("CREATE TABLE series ("));
}

#[test]
fn open_creates_schema_v1() {
    let dir = temp_dir("create");
    let path = dir.join("mimamori.db");
    let st = Store::open(&path).expect("open");
    assert!(path.exists());
    assert_eq!(st.schema_version().expect("version"), 1);
    assert_eq!(tables(st.conn()), TABLES);
    let names: Vec<String> = {
        let mut stmt = st
            .conn()
            .prepare("SELECT name FROM schema_migrations ORDER BY version")
            .expect("prepare");
        stmt.query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };
    assert_eq!(names, ["init"]);
    drop(st);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn open_in_memory_has_the_same_schema() {
    let st = Store::open_in_memory().expect("open");
    assert_eq!(st.schema_version().expect("version"), 1);
    assert_eq!(tables(st.conn()), TABLES);
}

#[test]
fn reopen_applies_nothing_twice() {
    let dir = temp_dir("reopen");
    let path = dir.join("mimamori.db");
    {
        let st = Store::open(&path).expect("first open");
        set_setting(st.conn(), "rules.seeded", &json!(true), 10).expect("set");
    }
    let st = Store::open(&path).expect("second open");
    assert_eq!(st.schema_version().expect("version"), 1);
    assert_eq!(
        count(st.conn(), "SELECT COUNT(*) FROM schema_migrations"),
        1
    );
    assert_eq!(
        get_setting(st.conn(), "rules.seeded").expect("get"),
        Some(json!(true))
    );
    drop(st);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pragmas_match_mimamori() {
    let dir = temp_dir("pragmas");
    let st = Store::open(&dir.join("mimamori.db")).expect("open");
    let c = st.conn();
    let mode: String = c
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .expect("journal_mode");
    assert_eq!(mode, "wal");
    assert_eq!(count(c, "PRAGMA foreign_keys"), 1);
    assert_eq!(count(c, "PRAGMA busy_timeout"), 5000);
    assert_eq!(count(c, "PRAGMA synchronous"), 1, "NORMAL");
    drop(st);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn foreign_keys_are_enforced() {
    let st = Store::open_in_memory().expect("open");
    let c = st.conn();
    assert!(
        c.execute(
            "INSERT INTO series_gates (series_id, gates_json, updated_at) VALUES (7, '{}', 1)",
            []
        )
        .is_err(),
        "a gate row for a missing series must be refused"
    );
    add_series(c, 7);
    c.execute(
        "INSERT INTO series_gates (series_id, gates_json, updated_at) VALUES (7, '{}', 1)",
        [],
    )
    .expect("gate row");
    c.execute(
        "INSERT INTO downloads (infohash, series_id, state, added_at) VALUES ('h1', 7, 'queued', 1)",
        [],
    )
        .expect("download row");
    c.execute("DELETE FROM series WHERE id = 7", [])
        .expect("delete series");
    assert_eq!(
        count(c, "SELECT COUNT(*) FROM series_gates"),
        0,
        "ON DELETE CASCADE"
    );
    assert_eq!(
        count(c, "SELECT COUNT(*) FROM downloads WHERE series_id IS NULL"),
        1,
        "ON DELETE SET NULL"
    );
}

#[test]
fn check_constraints_hold() {
    let st = Store::open_in_memory().expect("open");
    let c = st.conn();
    add_series(c, 1);
    assert!(
        c.execute(
            "INSERT INTO series_gates (series_id, gates_json, updated_at) VALUES (1, '[]', 1)",
            []
        )
        .is_err(),
        "gates_json must be a JSON object"
    );
    assert!(
        c.execute(
            "INSERT INTO series_group_lock (series_id, group_name, origin, updated_at) VALUES (1, 'SubsPlease', 'unlocked', 1)",
            [],
        )
        .is_err(),
        "an unlocked row has no group"
    );
    assert!(
        c.execute(
            "INSERT INTO episode_state (series_id, episode, state, updated_at) VALUES (1, 1, 'lost', 1)",
            [],
        )
        .is_err(),
        "episode_state.state is an enum"
    );
}

#[test]
fn settings_round_trip() {
    let st = Store::open_in_memory().expect("open");
    let c = st.conn();
    assert_eq!(get_setting(c, "wanted.gates").expect("get"), None);

    let patch = json!({"aired": {"enabled": false}, "run_caps": null});
    set_setting(c, "wanted.gates", &patch, 100).expect("set");
    assert_eq!(get_setting(c, "wanted.gates").expect("get"), Some(patch));
    let (raw, at): (String, i64) = c
        .query_row(
            "SELECT value_json, updated_at FROM settings WHERE key = 'wanted.gates'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("row");
    assert_eq!(
        serde_json::from_str::<Value>(&raw).expect("stored JSON"),
        json!({"aired": {"enabled": false}, "run_caps": null}),
        "nulls are kept"
    );
    assert_eq!(at, 100);

    set_setting(c, "wanted.gates", &json!("24h"), 200).expect("overwrite");
    assert_eq!(
        get_setting(c, "wanted.gates").expect("get"),
        Some(json!("24h"))
    );
    assert_eq!(
        count(
            c,
            "SELECT updated_at FROM settings WHERE key = 'wanted.gates'"
        ),
        200
    );

    delete_setting(c, "wanted.gates").expect("delete");
    assert_eq!(get_setting(c, "wanted.gates").expect("get"), None);
    assert!(
        matches!(delete_setting(c, "wanted.gates"), Err(Error::NotFound)),
        "deleting a missing key is NotFound, as Go's mustAffect"
    );
}

#[test]
fn a_setting_that_is_not_json_is_an_error() {
    let st = Store::open_in_memory().expect("open");
    let c = st.conn();
    c.execute(
        "INSERT INTO settings (key, value_json, updated_at) VALUES ('rules.ranking', '{not json', 1)",
        [],
    )
    .expect("raw insert");
    assert!(matches!(
        get_setting(c, "rules.ranking"),
        Err(Error::Json(_))
    ));
}

#[test]
fn cache_expires() {
    let st = Store::open_in_memory().expect("open");
    let c = st.conn();
    assert_eq!(cache_get(c, "k", 0).expect("get"), None);
    cache_set(c, "k", b"v1", Some(200)).expect("set");
    assert_eq!(cache_get(c, "k", 199).expect("get"), Some(b"v1".to_vec()));
    assert_eq!(
        cache_get(c, "k", 200).expect("get"),
        None,
        "expires_at <= now is expired"
    );
    cache_set(c, "k", b"v2", None).expect("overwrite");
    assert_eq!(
        cache_get(c, "k", i64::MAX).expect("get"),
        Some(b"v2".to_vec()),
        "None never expires"
    );

    cache_set(c, "old", b"x", Some(50)).expect("set");
    cache_set(c, "new", b"y", Some(500)).expect("set");
    assert_eq!(cache_purge(c, 100).expect("purge"), 1);
    assert_eq!(
        count(c, "SELECT COUNT(*) FROM kv_cache"),
        2,
        "k and new are left"
    );
}

#[test]
fn transaction_commits_or_rolls_back() {
    let mut st = Store::open_in_memory().expect("open");
    let n = st
        .transaction(|tx| {
            set_setting(tx, "a", &json!(1), 1)?;
            set_setting(tx, "b", &json!(2), 1)?;
            Ok(2)
        })
        .expect("commit");
    assert_eq!(n, 2);
    assert_eq!(get_setting(st.conn(), "b").expect("get"), Some(json!(2)));

    let err = st
        .transaction(|tx| -> Result<(), Error> {
            set_setting(tx, "c", &json!(3), 1)?;
            delete_setting(tx, "missing")
        })
        .expect_err("the closure fails");
    assert!(matches!(err, Error::NotFound));
    assert_eq!(
        get_setting(st.conn(), "c").expect("get"),
        None,
        "rolled back"
    );
}

#[test]
fn errors_convert_from_sqlite() {
    let st = Store::open_in_memory().expect("open");
    let e: Error = st
        .conn()
        .execute("INSERT INTO nope VALUES (1)", [])
        .map_err(Error::from)
        .expect_err("no such table");
    assert!(matches!(e, Error::Sqlite(_)));
    assert!(
        e.to_string().contains("no such table: nope"),
        "the message carries SQLite's: {e}"
    );
}
