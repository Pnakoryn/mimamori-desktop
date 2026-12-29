//! Shared by the store oracle tests (#38): load a `testdata/go-oracle/store_*.json` file, seed a
//! fresh store with a case's rows, and compare every table after a call with what Go wrote.
//!
//! A case is `{"name", "seed": {table: [row]}, "call": {...}, "want": {..., "tables": {table:
//! [row]}}}`; `want.tables` holds every table the Go call changed, with all its rows after the
//! call. A file's top-level `"masked"` lists `table.column`s that Go fills from the wall clock;
//! they are compared as null. A seed may also hold `SEQ_KEY`: Go's AUTOINCREMENT counters,
//! which `seed_into` restores after the rows.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use mimamori_service::store::Store;
use rusqlite::Connection;
use rusqlite::types::{Value as Sql, ValueRef};
use serde_json::{Map, Value};

pub mod e2e;
pub mod engine_contract;
pub mod engine_fake;
pub mod library;
pub mod list_fake;
pub mod planner;
pub mod source_fake;

/// The tables of schema v1 the oracle covers (all but `schema_migrations`).
pub const TABLES: [&str; 35] = [
    "library_roots",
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
    "list_edit_queue",
    "local_files",
    "pins",
    "releases",
    "rules",
    "runs",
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

/// Reads `testdata/go-oracle/<name>`.
pub fn oracle(name: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/go-oracle")
        .join(name);
    let raw = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The cases of an oracle file.
pub fn cases(file: &Value) -> &[Value] {
    file["cases"].as_array().expect("cases")
}

/// The masked `table.column`s of an oracle file.
pub fn masked(file: &Value) -> Vec<String> {
    file["masked"].as_array().map_or_else(Vec::new, |a| {
        a.iter()
            .map(|m| m.as_str().expect("masked entry").to_owned())
            .collect()
    })
}

/// The library root every Go row is placed under: Go has one `library_root`.
pub const ROOT_ID: i64 = 1;

/// The root's path in a translated store; a test that scans files uses its own.
pub const ROOT_PATH: &str = "/library";

/// The `ignore_kind` of an ignored Go row, read from the start of its reason as Go's code
/// does (`library.go` `unchanged`, `links.go`); `""` for other reasons.
pub fn ignore_kind(reason: &str) -> &'static str {
    const KINDS: [(&str, &str); 6] = [
        ("in the extras folder", "extras"),
        ("not an episode (", "not_episode"),
        ("a special of ", "special"),
        ("hard link of ", "hardlink"),
        ("kept as an extra by hand", "override_extra"),
        ("ignored by hand", "override_ignore"),
    ];
    KINDS
        .iter()
        .find(|(prefix, _)| reason.starts_with(prefix))
        .map_or("", |(_, kind)| kind)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Go's RFC 3339 time text (`2006-01-02T15:04:05Z`, `…05.123+02:00`: Go's `time.Time` in a
/// TEXT column or in JSON) as Unix seconds; a fraction is dropped.
pub fn rfc3339(s: &str) -> i64 {
    let bad = || panic!("translate: {s:?} is not an RFC 3339 time");
    let n = |r: std::ops::Range<usize>| -> i64 {
        s.get(r).and_then(|t| t.parse().ok()).unwrap_or_else(bad)
    };
    if s.len() < 20 || s.as_bytes()[10] != b'T' {
        bad();
    }
    let local = days_from_civil(n(0..4), n(5..7), n(8..10)) * 86_400
        + n(11..13) * 3600
        + n(14..16) * 60
        + n(17..19);
    let zone = s[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone {
        "Z" => 0,
        z if z.len() == 6 && (z.starts_with('+') || z.starts_with('-')) => {
            let mins = z[1..3].parse::<i64>().unwrap_or_else(|_| bad()) * 60
                + z[4..6].parse::<i64>().unwrap_or_else(|_| bad());
            if z.starts_with('-') {
                -mins * 60
            } else {
                mins * 60
            }
        }
        _ => bad(),
    };
    local - offset
}

/// Go's zero `time.Time` as Unix seconds (`time.Time{}.Unix()`).
pub const GO_ZERO_TIME: i64 = -62_135_596_800;

/// Like `rfc3339`, but `None` for text Go's `time.Time` JSON decoding rejects.
fn try_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let shape = b.len() >= 20
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b'T'
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19);
    let zone = s
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let zoned = zone == "Z"
        || (zone.len() == 6
            && (zone.starts_with('+') || zone.starts_with('-'))
            && zone.as_bytes()[3] == b':');
    (shape && zoned).then(|| rfc3339(s))
}

/// A Go `time.Time` JSON value as Unix seconds, `None` for Go's zero time or null.
fn go_unix(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_str)
        .and_then(try_rfc3339)
        .filter(|&t| t != GO_ZERO_TIME)
}

/// Go's default JSON of a `provider.ExternalID` (`{"Namespace","ID"}`) in the desktop shape.
fn translate_id(v: &Value) -> Value {
    serde_json::json!({"namespace": v["Namespace"].as_str().unwrap_or(""), "id": v["ID"].as_str().unwrap_or("")})
}

fn go_array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Go's default JSON of a `metadata.Media` in the desktop shape: the shape of
/// `metadata.json`'s media (`next_airing.at_unix`), which `mimamori_core::metadata::Media`
/// serialises to.
fn translate_media(m: &Value) -> Value {
    let next = m.get("NextAiring").filter(|n| !n.is_null()).map_or(
        Value::Null,
        |n| serde_json::json!({"episode": n["Episode"], "at_unix": go_unix(n.get("At"))}),
    );
    serde_json::json!({
        "id": translate_id(&m["ID"]),
        "ids": go_array(m, "IDs").iter().map(translate_id).collect::<Vec<_>>(),
        "titles": go_array(m, "Titles").iter()
            .map(|t| serde_json::json!({"text": t["Text"], "kind": t["Kind"]}))
            .collect::<Vec<_>>(),
        "format": m["Format"].as_str().unwrap_or(""),
        "status": m["Status"].as_str().unwrap_or(""),
        "episodes": m["Episodes"].as_i64().unwrap_or(0),
        "next_airing": next,
        "year": m["Year"].as_i64().unwrap_or(0),
        "relations": go_array(m, "Relations").iter()
            .map(|r| serde_json::json!({"type": r["Type"], "target": translate_id(&r["Target"])}))
            .collect::<Vec<_>>(),
        "cover": m["Cover"].as_str().unwrap_or(""),
    })
}

/// A season's `kv_cache` entry (`season:<year>-<name>`, Go's `cached` struct with default
/// JSON names) in the desktop shape `{"fetched_at", "entries": [{"media", "start_unix"}]}`.
/// `None` (kept as it is) for a value Go's `json.Unmarshal` rejects, so the port rejects it
/// too; JSON `null` and `{}` decode in Go to the zero time and no entries.
fn translate_season_cache(v: &Value) -> Option<Value> {
    let empty = Map::new();
    let o = match v {
        Value::Null => &empty,
        Value::Object(o) => o,
        _ => return None,
    };
    let fetched_at = match o.get("FetchedAt") {
        None | Some(Value::Null) => GO_ZERO_TIME,
        Some(t) => try_rfc3339(t.as_str()?)?,
    };
    let entries = match o.get("Entries") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|e| {
                serde_json::json!({"media": translate_media(&e["Media"]), "start_unix": go_unix(e.get("Start"))})
            })
            .collect(),
        Some(_) => return None,
    };
    Some(serde_json::json!({"fetched_at": fetched_at, "entries": entries}))
}

/// The scan's `kv_cache` entries in the desktop shape: `at` as Unix seconds, each problem with
/// its `root_id` (`docs/decisions/2026-12-17-51-library-roots.md`); a season's entry: see
/// `translate_season_cache`.
fn translate_cache_value(key: &str, raw: &str) -> Option<String> {
    let mut v: Value = serde_json::from_str(raw).ok()?;
    if key.starts_with("season:") {
        return translate_season_cache(&v).map(|s| s.to_string());
    }
    let at = |o: &mut Map<String, Value>| {
        if let Some(t) = o.get("at").and_then(Value::as_str) {
            let secs = rfc3339(t);
            o.insert("at".into(), Value::from(secs));
        }
    };
    match key {
        "library:problems" => {
            for p in v.as_array_mut()? {
                let o = p.as_object_mut()?;
                at(o);
                o.entry("root_id").or_insert(Value::from(ROOT_ID));
            }
        }
        "library:scan" => at(v.as_object_mut()?),
        _ => return None,
    }
    Some(v.to_string())
}

fn rows_mut<'a>(state: &'a mut Map<String, Value>, table: &str) -> Vec<&'a mut Map<String, Value>> {
    state
        .get_mut(table)
        .and_then(Value::as_array_mut)
        .map_or_else(Vec::new, |rows| {
            rows.iter_mut()
                .map(|r| r.as_object_mut().expect("row"))
                .collect()
        })
}

/// Translates Go's tables (mimamori v0.1.0) into the desktop schema (#51), in place:
/// - `library_roots` holds the one root `ROOT_ID`; `local_files`, `library_folders` and
///   `file_overrides` rows get `root_id = ROOT_ID`.
/// - `local_files.ignore_kind` comes from the reason of an ignored row (`ignore_kind`).
/// - `series.folder_path`/`folder_locked` become `library_folders.own` (and `method =
///   'manual'` when locked) on the row at that path, which is added when Go had none.
/// - `file_overrides.created_at` and `anilist_media.fetched_at` text becomes Unix seconds.
/// - The scan's and the season page's `kv_cache` JSON (`library:problems`, `library:scan`,
///   `season:*`): see `translate_cache_value`.
/// - `series_list_entries` rows get the entry fields Go does not keep (#68) at their defaults:
///   `score` 0, `repeat_count` 0, `started_at`, `completed_at` and `notes` empty,
///   `list_updated_at` null.
///
/// - `runs.dry_run` goes (no dry run, #109).
/// - `approvals` keeps the pick's own fields; the release it names (title, link, view URL,
///   source, group, size, seeders, batch flag) becomes a `releases` row of that hash
///   (`release_row`) unless the state has one; `upgrade` and `created_by` go (#109).
///
/// An unlocked `folder_path` on a folder row mapped to another series, or to none, is a stale
/// claim Go's `MapFolder` and scan leave behind; it is dropped, as the desktop row loses `own`
/// when its series changes. Panics on a folder path claimed by two series.
pub fn to_desktop(state: &mut Map<String, Value>) {
    fold_approvals(state);
    state.insert(
        "library_roots".into(),
        serde_json::json!([{"id": ROOT_ID, "path": ROOT_PATH, "added_at": 0}]),
    );
    for table in ["local_files", "library_folders", "file_overrides"] {
        for r in rows_mut(state, table) {
            r.entry("root_id").or_insert(Value::from(ROOT_ID));
        }
    }
    for r in rows_mut(state, "local_files") {
        let kind = if r["status"] == "ignored" {
            ignore_kind(r["reason"].as_str().unwrap_or(""))
        } else {
            ""
        };
        r.entry("ignore_kind").or_insert(Value::from(kind));
    }
    for (table, col) in [
        ("file_overrides", "created_at"),
        ("anilist_media", "fetched_at"),
    ] {
        for r in rows_mut(state, table) {
            if let Some(t) = r[col].as_str() {
                let secs = rfc3339(t);
                r.insert(col.into(), Value::from(secs));
            }
        }
    }
    for r in rows_mut(state, "library_folders") {
        r.entry("own").or_insert(Value::from(0));
    }
    for r in rows_mut(state, "series_list_entries") {
        for (col, default) in [
            ("score", Value::from(0)),
            ("repeat_count", Value::from(0)),
            ("started_at", Value::from("")),
            ("completed_at", Value::from("")),
            ("notes", Value::from("")),
            ("list_updated_at", Value::Null),
        ] {
            r.entry(col).or_insert(default);
        }
    }
    for r in rows_mut(state, "kv_cache") {
        let key = r["key"].as_str().unwrap_or("").to_owned();
        if let Some(v) = r["value"]
            .as_str()
            .and_then(|raw| translate_cache_value(&key, raw))
        {
            r.insert("value".into(), Value::from(v));
        }
    }
    let mut own: Vec<(i64, String, bool)> = Vec::new();
    for r in rows_mut(state, "series") {
        let path = r.remove("folder_path");
        let locked = r
            .remove("folder_locked")
            .is_some_and(|v| v == 1 || v == true);
        if let Some(Value::String(p)) = path {
            // Go writes it relative to library_root (EnsureFolder, MapFolder, the scan's
            // claims) but reads an absolute one too; oracle generators write relative ones.
            // A `:` inside a name ("Re:Zero") is fine; a drive prefix ("C:") is not.
            let drive = p.as_bytes().get(1) == Some(&b':')
                && p.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
            assert!(
                !p.starts_with('/') && !drive,
                "translate: folder_path {p:?} is not relative to the root"
            );
            own.push((r["id"].as_i64().expect("series id"), p, locked));
        }
    }
    for (id, path, locked) in own {
        let mut folders = rows_mut(state, "library_folders");
        if let Some(f) = folders.iter_mut().find(|f| f["path"] == path.as_str()) {
            // Go's MapFolder and scan remap a folder and leave another series' unlocked
            // folder_path on it; the desktop row loses `own` when its series changes.
            if !locked && f["series_id"] != id {
                continue;
            }
            assert!(
                f["own"] != 1,
                "translate: folder {path:?} is the folder of two series"
            );
            if locked {
                f.insert("series_id".into(), Value::from(id));
                f.insert("confidence".into(), Value::from(1));
                f.insert("method".into(), Value::from("manual"));
            }
            f.insert("own".into(), Value::from(1));
            continue;
        }
        drop(folders);
        let row = serde_json::json!({
            "root_id": ROOT_ID, "path": path, "series_id": id, "confidence": 1,
            "method": if locked { "manual" } else { "created" }, "suggestion": null,
            "notes": "", "scanned_at": 0, "candidates": "", "own": 1,
        });
        state
            .entry("library_folders")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("library_folders rows")
            .push(row);
    }
}

/// `runs.dry_run` goes; each Go approvals row's release becomes a `releases` row (`to_desktop`).
fn fold_approvals(state: &mut Map<String, Value>) {
    for r in rows_mut(state, "runs") {
        r.remove("dry_run");
    }
    let mut releases = Vec::new();
    for r in rows_mut(state, "approvals") {
        let mut take = |col: &str| r.remove(col).unwrap_or(Value::Null);
        let (title, link, view_url, source, grp, size, seeders, batch) = (
            take("title"),
            take("link"),
            take("view_url"),
            take("source"),
            take("grp"),
            take("size"),
            take("seeders"),
            take("batch"),
        );
        take("upgrade");
        take("created_by");
        if let Some(title) = title.as_str() {
            releases.push(release_row(&Release {
                info_hash: r["infohash"].as_str().unwrap_or(""),
                title,
                link: link.as_str().unwrap_or(""),
                view_url: view_url.as_str().unwrap_or(""),
                source: source.as_str().unwrap_or(""),
                group: grp.as_str().unwrap_or(""),
                size: size.as_i64().unwrap_or(0),
                seeders: seeders.as_i64().unwrap_or(0),
                batch: batch == 1 || batch == true,
            }));
        }
    }
    add_releases(state, releases);
}

/// A release as Go's approvals row (or a plan's pick) carries it.
#[derive(Clone, Copy, Debug)]
pub struct Release<'a> {
    pub info_hash: &'a str,
    pub title: &'a str,
    pub link: &'a str,
    pub view_url: &'a str,
    pub source: &'a str,
    pub group: &'a str,
    pub size: i64,
    pub seeders: i64,
    pub batch: bool,
}

/// The `releases` row the desktop reads an approval's release from (#109): the fields Go's
/// approvals row held, `parsed_json` holding only the group (`{"Group": ...}`, the key
/// `planner::info_json` writes), the rest at their defaults; `first_seen`/`last_seen` 0.
pub fn release_row(r: &Release<'_>) -> Value {
    serde_json::json!({
        "infohash": r.info_hash, "source": r.source, "title": r.title, "link": r.link,
        "view_url": r.view_url, "size": r.size, "seeders": r.seeders, "leechers": 0,
        "trusted": 0, "remake": 0, "pub_date": null,
        "parsed_json": serde_json::json!({"Group": r.group}).to_string(),
        "series_id": null, "ep_from": null, "ep_to": null, "is_batch": i64::from(r.batch),
        "confidence": 0, "first_seen": 0, "last_seen": 0,
    })
}

/// Adds `rows` to the state's `releases`, skipping a hash (any case) it holds already.
pub fn add_releases(state: &mut Map<String, Value>, rows: Vec<Value>) {
    let list = state
        .entry("releases")
        .or_insert_with(|| Value::Array(Vec::new()));
    if list.is_null() {
        *list = Value::Array(Vec::new());
    }
    let list = list.as_array_mut().expect("releases rows");
    for row in rows {
        let hash = row["infohash"].as_str().unwrap_or("").to_lowercase();
        if !list
            .iter()
            .any(|r| r["infohash"].as_str().unwrap_or("").to_lowercase() == hash)
        {
            list.push(row);
        }
    }
}

/// `case` with `rows` added to its seed's `releases` (`add_releases`): a plan's picks name
/// releases Go's dispatch never stored, which the desktop reads an approval's release from.
pub fn with_releases(case: &Value, rows: Vec<Value>) -> Value {
    let mut case = case.clone();
    let seed = case
        .as_object_mut()
        .expect("case")
        .entry("seed")
        .or_insert_with(|| Value::Object(Map::new()));
    if seed.is_null() {
        *seed = Value::Object(Map::new());
    }
    add_releases(seed.as_object_mut().expect("seed"), rows);
    case
}

/// Go's whole store after the call (the seed overlaid with `want.tables`), translated.
pub fn want_state(case: &Value) -> Map<String, Value> {
    let mut state = case["seed"].as_object().cloned().unwrap_or_default();
    state.remove(SEQ_KEY);
    if let Some(changed) = case["want"]["tables"].as_object() {
        for (t, rows) in changed {
            state.insert(t.clone(), rows.clone());
        }
    }
    to_desktop(&mut state);
    state
}

fn sql_value(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Sql::Real(n.as_f64().expect("number")), Sql::Integer),
        Value::String(s) => Sql::Text(s.clone()),
        other => Sql::Text(other.to_string()),
    }
}

/// A fresh in-memory store holding a case's seed rows. Foreign keys are checked at commit,
/// so the table order does not matter.
pub fn seeded(case: &Value) -> Store {
    let seed = case["seed"].as_object().cloned().unwrap_or_default();
    seeded_state(seed, &case["name"])
}

/// A fresh in-memory store holding Go's tables `state`, translated (`to_desktop`).
pub fn seeded_state(seed: Map<String, Value>, name: &Value) -> Store {
    let mut st = Store::open_in_memory().expect("open");
    seed_into(&mut st, seed, name);
    st
}

/// The seed key holding Go's `sqlite_sequence` rows (`{name, seq}`): the AUTOINCREMENT
/// counters, which an upsert or a deleted row leaves above the largest id (#120).
pub const SEQ_KEY: &str = "sqlite_sequence";

/// Inserts Go's tables `seed`, translated (`to_desktop`), into `st`, then sets the
/// AUTOINCREMENT counters the seed carries under `SEQ_KEY` (a seed without it leaves them
/// where the inserted rows put them).
pub fn seed_into(st: &mut Store, mut seed: Map<String, Value>, name: &Value) {
    let seq = seed.remove(SEQ_KEY);
    to_desktop(&mut seed);
    st.transaction(|tx| {
        tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        for (table, rows) in &seed {
            for row in rows.as_array().expect("seed rows") {
                insert(tx, table, row.as_object().expect("seed row"));
            }
        }
        let seq = seq.as_ref().map_or(&[][..], |s| {
            s.as_array().expect("sqlite_sequence rows").as_slice()
        });
        for row in seq {
            let (table, n) = (
                row["name"].as_str().expect("sqlite_sequence name"),
                row["seq"].as_i64().expect("sqlite_sequence seq"),
            );
            let set = tx.execute(
                "UPDATE sqlite_sequence SET seq = ?2 WHERE name = ?1",
                rusqlite::params![table, n],
            )?;
            if set == 0 {
                tx.execute(
                    "INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)",
                    rusqlite::params![table, n],
                )?;
            }
        }
        Ok(())
    })
    .unwrap_or_else(|e| panic!("{name}: seed: {e}"));
}

/// The `SEQ_KEY` rows of the store, `{name, seq}` sorted by name, numbers as f64.
pub fn dump_seq(c: &Connection) -> Vec<Value> {
    let mut stmt = c
        .prepare("SELECT name, seq FROM sqlite_sequence ORDER BY name")
        .expect("prepare sqlite_sequence");
    stmt.query_map([], |r| {
        Ok(normalize(&serde_json::json!({
            "name": r.get::<_, String>(0)?,
            "seq": r.get::<_, i64>(1)?,
        })))
    })
    .expect("query sqlite_sequence")
    .collect::<Result<_, _>>()
    .expect("sqlite_sequence rows")
}

fn insert(c: &Connection, table: &str, row: &Map<String, Value>) {
    let cols: Vec<&str> = row.keys().map(String::as_str).collect();
    let marks: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({})",
        cols.join(", "),
        marks.join(", ")
    );
    let vals: Vec<Sql> = row.values().map(sql_value).collect();
    c.execute(&sql, rusqlite::params_from_iter(vals))
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// One value as JSON, with every number as f64, so `3` (Go) and `3.0` (a REAL column) agree.
fn json_value(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        #[allow(clippy::cast_precision_loss)]
        ValueRef::Integer(i) => Value::from(i as f64),
        ValueRef::Real(f) => Value::from(f),
        ValueRef::Text(t) | ValueRef::Blob(t) => {
            Value::from(String::from_utf8_lossy(t).into_owned())
        }
    }
}

pub fn normalize(v: &Value) -> Value {
    match v {
        Value::Number(n) => Value::from(n.as_f64().expect("number")),
        Value::Bool(b) => Value::from(if *b { 1.0 } else { 0.0 }),
        Value::Array(a) => Value::Array(a.iter().map(normalize).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (k.clone(), normalize(v))).collect())
        }
        other => other.clone(),
    }
}

/// A `kv_cache.value` holding JSON is compared by meaning: re-serialised with sorted keys.
fn canonical_cache(table: &str, rows: &mut [Value]) {
    if table != "kv_cache" {
        return;
    }
    for r in rows.iter_mut() {
        if let Some(o) = r.as_object_mut()
            && let Some(v) = o
                .get("value")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        {
            o.insert("value".into(), Value::from(v.to_string()));
        }
    }
}

pub fn mask_rows(table: &str, rows: &mut [Value], masked: &[String]) {
    canonical_cache(table, rows);
    for m in masked {
        if let Some((t, col)) = m.split_once('.')
            && t == table
        {
            for r in rows.iter_mut() {
                if let Some(o) = r.as_object_mut()
                    && o.contains_key(col)
                {
                    o.insert(col.to_owned(), Value::Null);
                }
            }
        }
    }
}

pub fn sorted(mut rows: Vec<Value>) -> Vec<Value> {
    rows.sort_by_cached_key(Value::to_string);
    rows
}

/// Every row of `table`, numbers as f64, masked columns null, sorted by JSON text.
pub fn dump(c: &Connection, table: &str, masked: &[String]) -> Vec<Value> {
    let mut stmt = c
        .prepare(&format!("SELECT * FROM {table}"))
        .expect("prepare dump");
    let cols: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let mut rows: Vec<Value> = stmt
        .query_map([], |r| {
            let mut o = Map::new();
            for (i, col) in cols.iter().enumerate() {
                o.insert(col.clone(), json_value(r.get_ref(i)?));
            }
            Ok(Value::Object(o))
        })
        .expect("query dump")
        .collect::<Result<_, _>>()
        .expect("rows");
    mask_rows(table, &mut rows, masked);
    sorted(rows)
}

/// The rows Go had in `table` after the call (`want_state`), normalised like `dump`.
pub fn want_rows(case: &Value, table: &str, masked: &[String]) -> Vec<Value> {
    let state = want_state(case);
    let mut rows: Vec<Value> = state
        .get(table)
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| a.iter().map(normalize).collect());
    mask_rows(table, &mut rows, masked);
    sorted(rows)
}

/// Compares every table of the store with what Go had after the call. Returns the mismatches
/// as `table: got … want …` lines (empty when all agree), so a test can report many cases.
pub fn compare_tables(c: &Connection, case: &Value, masked: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for table in TABLES {
        let got = dump(c, table, masked);
        let want = want_rows(case, table, masked);
        if got != want {
            out.push(format!(
                "{}: table {table}:\n  got  {}\n  want {}",
                case["name"],
                Value::Array(got),
                Value::Array(want)
            ));
        }
    }
    out
}

/// Asserts no mismatches, printing the first few.
pub fn assert_none(what: &str, mismatches: &[String], checked: usize) {
    let shown: BTreeMap<usize, &String> = mismatches.iter().take(5).enumerate().collect();
    assert!(
        mismatches.is_empty(),
        "{what}: {} of {checked} cases differ; first ones:\n{}",
        mismatches.len(),
        shown
            .values()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// `s` with the folder `root` written as Go's `go`, and on Windows with `/` below it.
pub fn go_text(s: &str, root: &str, go: &str) -> String {
    // The path inside a JSON text: its separators are written twice.
    let escaped = root.replace('\\', r"\\");
    if cfg!(windows) && s.contains(&escaped) {
        return s.replace(&escaped, go).replace(r"\\", "/");
    }
    if !s.contains(root) {
        return s.to_owned();
    }
    let s = s.replace(root, go);
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s
    }
}

/// `/x` as an absolute path of this system: `C:/x` on Windows, where `/x` is not absolute.
pub fn absolute(p: &str) -> String {
    if cfg!(windows) {
        format!("C:{p}")
    } else {
        p.to_owned()
    }
}

/// The case's want normalised (numbers as f64), for comparing a call's return value.
pub fn norm(v: &Value) -> Value {
    normalize(v)
}
