//! The store reads of the wanted calculation (#38, packet p5a), ported from mimamori v0.1.0:
//! `internal/store` (`wanted.go`, `library.go`, `replacements.go`) and the inventory and
//! attention of `internal/library`. Every case of `testdata/go-oracle/store_wanted.json`
//! whose `call.fn` is one of [`READS`] must give what Go gave, and leave every table as Go
//! left it (the calculator cases are `store_wanted.rs`).
//!
//! Intended differences from Go, and only these:
//! - Errors match by kind (`want.error_kind`): `not_found` is `Error::NotFound`; `exact` the
//!   text; `any` any error (a JSON decode or SQLite constraint text is serde's or SQLite's).
//! - `series_gates.updated_at` is the `now` the caller passes (Go reads the clock); masked.

mod common;

use std::collections::BTreeMap;

use mimamori_core::library::{self, LibraryFolder, LocalFile};
use mimamori_service::store::{
    self, Download, Error, Replacement, clear_series_gates, episode_first_seen, list_downloads,
    list_library_folders, list_local_files, list_replacements, list_series_gates,
    max_release_episode, set_series_gates,
};
use rusqlite::Connection;
use serde_json::{Value, json};

/// The functions this test covers, with the number of oracle cases of each.
const READS: [(&str, usize); 11] = [
    ("list_local_files", 10),
    ("list_library_folders", 11),
    ("list_downloads", 11),
    ("list_series_gates", 9),
    ("set_series_gates", 13),
    ("clear_series_gates", 10),
    ("list_replacements", 11),
    ("episode_first_seen", 10),
    ("max_release_episode", 11),
    ("inventory", 11),
    ("attention", 10),
];

/// One decoded call.
enum Call {
    LocalFiles,
    Folders,
    Downloads,
    SeriesGates,
    SetSeriesGates {
        series_id: i64,
        patch: String,
        now: i64,
    },
    ClearSeriesGates(i64),
    Replacements(Vec<i64>),
    FirstSeen(i64),
    MaxRelease(i64),
    Inventory,
    Attention,
}

fn i64_of(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn decode(case: &Value) -> Call {
    let call = &case["call"];
    match call["fn"].as_str().expect("fn") {
        "list_local_files" => Call::LocalFiles,
        "list_library_folders" => Call::Folders,
        "list_downloads" => Call::Downloads,
        "list_series_gates" => Call::SeriesGates,
        "set_series_gates" => Call::SetSeriesGates {
            series_id: i64_of(&call["series_id"]),
            patch: call["patch"].as_str().expect("patch").to_owned(),
            now: i64_of(&call["now"]),
        },
        "clear_series_gates" => Call::ClearSeriesGates(i64_of(&call["series_id"])),
        "list_replacements" => Call::Replacements(
            call["series_ids"]
                .as_array()
                .expect("series_ids")
                .iter()
                .map(i64_of)
                .collect(),
        ),
        "episode_first_seen" => Call::FirstSeen(i64_of(&call["series_id"])),
        "max_release_episode" => Call::MaxRelease(i64_of(&call["series_id"])),
        "inventory" => Call::Inventory,
        "attention" => Call::Attention,
        other => panic!("{}: not a read: {other}", case["name"]),
    }
}

fn file_json(f: &LocalFile) -> Value {
    json!({
        "id": f.id, "path": f.path, "series_id": f.series_id, "size": f.size, "mtime": f.mtime,
        "ep_from": f.ep_from, "ep_to": f.ep_to, "group": f.group, "resolution": f.resolution,
        "version": f.version, "parsed_json": f.parsed_json, "status": f.status.as_str(),
        "confidence": f.confidence, "method": f.method, "reason": f.reason,
        "folder_series_id": f.folder_series_id, "suggestion": f.suggestion,
        "scanned_at": f.scanned_at, "context": f.context,
    })
}

fn folder_json(f: &LibraryFolder) -> Value {
    json!({
        "path": f.path, "series_id": f.series_id, "confidence": f.confidence, "method": f.method,
        "suggestion": f.suggestion, "candidates": f.candidates, "notes": f.notes,
        "scanned_at": f.scanned_at,
    })
}

fn download_json(d: &Download) -> Value {
    json!({
        "id": d.id, "info_hash": d.info_hash, "series_id": d.series_id, "ep_from": d.ep_from,
        "ep_to": d.ep_to, "episodes": d.episodes, "client_id": d.client_id,
        "save_path": d.save_path, "state": d.state.as_str(), "added_at": d.added_at,
        "finished_at": d.finished_at, "stalled_since": d.stalled_since, "error": d.error,
        "progress": d.progress,
    })
}

fn replacement_json(x: &Replacement) -> Value {
    json!({
        "series_id": x.series_id, "episode": x.episode, "old_file_id": x.old_file_id,
        "old_path": x.old_path, "info_hash": x.info_hash, "requested_at": x.requested_at,
        "requested_by": x.requested_by,
    })
}

fn keyed<K: ToString, V: Clone + Into<Value>>(m: &BTreeMap<K, V>) -> Value {
    Value::Object(
        m.iter()
            .map(|(k, v)| (k.to_string(), v.clone().into()))
            .collect(),
    )
}

fn run(c: &Connection, call: &Call) -> Result<Value, Error> {
    Ok(match call {
        Call::LocalFiles => Value::from_iter(list_local_files(c)?.iter().map(file_json)),
        Call::Folders => Value::from_iter(list_library_folders(c)?.iter().map(folder_json)),
        Call::Downloads => Value::from_iter(list_downloads(c)?.iter().map(download_json)),
        Call::SeriesGates => keyed(&list_series_gates(c)?),
        Call::SetSeriesGates {
            series_id,
            patch,
            now,
        } => {
            set_series_gates(c, *series_id, patch, *now)?;
            Value::Null
        }
        Call::ClearSeriesGates(id) => {
            clear_series_gates(c, *id)?;
            Value::Null
        }
        Call::Replacements(ids) => {
            Value::from_iter(list_replacements(c, ids)?.iter().map(replacement_json))
        }
        Call::FirstSeen(id) => keyed(&episode_first_seen(c, *id)?),
        Call::MaxRelease(id) => json!(max_release_episode(c, *id)?),
        Call::Inventory => keyed(&library::build_inventory(&list_local_files(c)?)),
        Call::Attention => {
            let files = list_local_files(c)?;
            let folders = list_library_folders(c)?;
            keyed(&library::find_attention(&folders, &files))
        }
    })
}

/// `None` when `got` is the outcome the case wants, else what differs.
fn check(case: &Value, got: Result<Value, Error>) -> Option<String> {
    let want = &case["want"];
    let name = &case["name"];
    match (got, want["error_kind"].as_str()) {
        (Ok(v), None) => (common::norm(&v) != common::norm(&want["result"]))
            .then(|| format!("{name}: result\n  got  {v}\n  want {}", want["result"])),
        (Ok(v), Some(_)) => Some(format!("{name}: got {v}, want error {}", want["error"])),
        (Err(e), None) => Some(format!("{name}: unexpected error {e}")),
        (Err(e), Some(kind)) => {
            let text = want["error"].as_str().expect("error");
            let ok = match kind {
                "not_found" => matches!(e, Error::NotFound),
                "exact" => e.to_string() == text,
                "any" => true,
                other => panic!("{name}: unknown error kind {other}"),
            };
            (!ok).then(|| format!("{name}: error {e:?} ({e}), want {kind} {text:?}"))
        }
    }
}

fn read_cases(file: &Value) -> Vec<&Value> {
    let names: Vec<&str> = READS.iter().map(|(n, _)| *n).collect();
    common::cases(file)
        .iter()
        .filter(|c| names.contains(&c["call"]["fn"].as_str().expect("fn")))
        .collect()
}

#[test]
fn every_read_case_decodes() {
    let file = common::oracle("store_wanted.json");
    let cases = read_cases(&file);
    for (fn_name, n) in READS {
        let got = cases.iter().filter(|c| c["call"]["fn"] == fn_name).count();
        assert_eq!(got, n, "cases of {fn_name}");
    }
    for case in &cases {
        let _ = decode(case);
        let _ = common::seeded(case);
    }
}

#[test]
fn reads_match_go() {
    let file = common::oracle("store_wanted.json");
    let masked = common::masked(&file);
    let cases = read_cases(&file);
    let calls: Vec<Call> = cases.iter().map(|c| decode(c)).collect();
    let mut bad = Vec::new();
    for (case, call) in cases.iter().zip(&calls) {
        let mut st = common::seeded(case);
        // A write runs in a transaction like Go's single statement; a failed one leaves nothing.
        let got = st.transaction(|tx| run(tx, call));
        bad.extend(check(case, got));
        bad.extend(common::compare_tables(st.conn(), case, &masked));
    }
    common::assert_none("store wanted reads", &bad, cases.len());
}

#[test]
fn clear_series_gates_twice_is_not_found() {
    let mut st = store::Store::open_in_memory().expect("open");
    st.conn()
        .execute("INSERT INTO series (id, updated_at) VALUES (1, 1)", [])
        .expect("series");
    st.transaction(|c| set_series_gates(c, 1, r#"{"list_progress":{"enabled":true}}"#, 7))
        .expect("set");
    let m = list_series_gates(st.conn()).expect("list");
    assert_eq!(
        m.get(&1).map(String::as_str),
        Some(r#"{"list_progress":{"enabled":true}}"#)
    );
    let at: i64 = st
        .conn()
        .query_row(
            "SELECT updated_at FROM series_gates WHERE series_id = 1",
            [],
            |r| r.get(0),
        )
        .expect("updated_at");
    assert_eq!(at, 7, "updated_at is the now passed in");
    clear_series_gates(st.conn(), 1).expect("clear");
    assert!(matches!(
        clear_series_gates(st.conn(), 1),
        Err(Error::NotFound)
    ));
}
