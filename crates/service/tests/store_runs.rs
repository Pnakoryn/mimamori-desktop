//! The step-9 schema and the run history (#109, P4a), ported from mimamori v0.1.0
//! `internal/store` (`decisions.go`: `StartRun`, `FinishRun`, `SaveDecisions`,
//! `PruneDecisions`; `runs.go`: `ListRuns`, `LastRunStart`, `InterruptRuns`, `PruneRuns`).
//! There is no oracle file for these: the expectations below are Go's SQL. The last tests
//! pin the schema (`runs` without `dry_run`, `approvals` without the release's columns,
//! `engine_torrents`) and the Go-state translation the step-9 oracle tests rely on
//! (`common::to_desktop` folds Go's approvals rows into `releases`).

mod common;

use mimamori_core::rules::Verdict;
use mimamori_service::planner::Decision;
use mimamori_service::store::{
    self, Run, Store, finish_run, interrupt_runs, last_run_start, list_runs, prune_decisions,
    prune_runs, save_decisions, start_run,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

fn open() -> Store {
    let st = Store::open_in_memory().expect("open");
    st.conn()
        .execute_batch(
            "INSERT INTO series (id, title_romaji, updated_at) VALUES (7, 'Show', 0), (8, 'Other', 0);",
        )
        .expect("seed series");
    st
}

fn decision(run_id: i64, hash: &str, series_id: Option<i64>, verdict: Verdict) -> Decision {
    Decision {
        run_id,
        info_hash: hash.to_owned(),
        series_id,
        verdict,
        reasons: vec![format!("reason of {hash}")],
    }
}

/// `(run_id, infohash, series_id, verdict, reasons_json)` of every decision, by run and hash.
fn decisions(c: &Connection) -> Vec<(i64, String, Option<i64>, String, String)> {
    let mut st = c
        .prepare(
            "SELECT run_id, infohash, series_id, verdict, reasons_json FROM decisions ORDER BY run_id, infohash",
        )
        .expect("prepare");
    st.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .expect("query")
    .collect::<Result<_, _>>()
    .expect("rows")
}

fn columns(c: &Connection, table: &str) -> Vec<String> {
    let mut st = c
        .prepare(&format!(
            "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
        ))
        .expect("prepare");
    st.query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

#[test]
fn start_and_finish_a_run() {
    let st = open();
    let c = st.conn();
    let a = start_run(c, "run", 1000).expect("start");
    let b = start_run(c, "track", 1010).expect("start");
    assert!(b > a, "ids grow: {a} then {b}");
    finish_run(c, a, 1005, r#"{"steps":[]}"#, "").expect("finish");
    finish_run(c, b, 1020, "{}", "boom").expect("finish");
    assert_eq!(
        list_runs(c, 0).expect("list"),
        vec![
            Run {
                id: b,
                kind: "track".into(),
                started_at: 1010,
                finished_at: Some(1020),
                stats_json: "{}".into(),
                error: "boom".into(),
            },
            Run {
                id: a,
                kind: "run".into(),
                started_at: 1000,
                finished_at: Some(1005),
                stats_json: r#"{"steps":[]}"#.into(),
                error: String::new(),
            },
        ]
    );
    assert!(matches!(
        finish_run(c, 99, 1, "{}", ""),
        Err(store::Error::NotFound)
    ));
}

#[test]
fn a_started_run_has_defaults() {
    let st = open();
    let c = st.conn();
    let id = start_run(c, "sync", 42).expect("start");
    let runs = list_runs(c, 0).expect("list");
    assert_eq!(
        runs,
        vec![Run {
            id,
            kind: "sync".into(),
            started_at: 42,
            finished_at: None,
            stats_json: "{}".into(),
            error: String::new(),
        }]
    );
}

#[test]
fn list_runs_newest_first_with_a_limit() {
    let st = open();
    let c = st.conn();
    let ids: Vec<i64> = (0..5)
        .map(|i| start_run(c, "feeds", 100 + i).expect("start"))
        .collect();
    let got: Vec<i64> = list_runs(c, 2)
        .expect("list")
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(got, vec![ids[4], ids[3]]);
    assert_eq!(list_runs(c, 0).expect("list").len(), 5, "0 means all");
}

#[test]
fn last_run_start_counts_finished_runs_of_the_kinds() {
    let st = open();
    let c = st.conn();
    assert_eq!(last_run_start(c, &["run"]).expect("last"), None);
    let a = start_run(c, "run", 100).expect("start");
    let b = start_run(c, "sync", 200).expect("start");
    let _running = start_run(c, "run", 300).expect("start");
    finish_run(c, a, 110, "{}", "").expect("finish");
    finish_run(c, b, 210, "{}", "failed").expect("finish");
    assert_eq!(last_run_start(c, &["run"]).expect("last"), Some(100));
    assert_eq!(
        last_run_start(c, &["run", "sync"]).expect("last"),
        Some(200),
        "a failed run counts: it finished"
    );
    assert_eq!(last_run_start(c, &["feeds"]).expect("last"), None);
    assert_eq!(last_run_start(c, &[]).expect("last"), None, "no kinds");
}

#[test]
fn interrupt_finishes_every_open_run() {
    let st = open();
    let c = st.conn();
    let a = start_run(c, "run", 100).expect("start");
    let b = start_run(c, "track", 200).expect("start");
    let done = start_run(c, "sync", 300).expect("start");
    finish_run(c, done, 310, "{}", "").expect("finish");
    assert_eq!(interrupt_runs(c, 500, "interrupted").expect("interrupt"), 2);
    let runs = list_runs(c, 0).expect("list");
    for r in &runs {
        if r.id == a || r.id == b {
            assert_eq!(
                (r.finished_at, r.error.as_str()),
                (Some(500), "interrupted")
            );
        } else {
            assert_eq!((r.finished_at, r.error.as_str()), (Some(310), ""));
        }
    }
    assert_eq!(interrupt_runs(c, 600, "again").expect("interrupt"), 0);
}

#[test]
fn prune_runs_deletes_old_finished_runs_and_their_decisions() {
    let st = open();
    let c = st.conn();
    let old = start_run(c, "run", 100).expect("start");
    let old_open = start_run(c, "run", 110).expect("start");
    let new = start_run(c, "run", 500).expect("start");
    finish_run(c, old, 120, "{}", "").expect("finish");
    finish_run(c, new, 510, "{}", "").expect("finish");
    save_decisions(
        c,
        &[
            decision(old, "aa", Some(7), Verdict::Picked),
            decision(new, "bb", Some(7), Verdict::Picked),
        ],
    )
    .expect("save");
    assert_eq!(prune_runs(c, 500).expect("prune"), 1);
    let left: Vec<i64> = list_runs(c, 0)
        .expect("list")
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(left, vec![new, old_open], "an unfinished run stays");
    let hashes: Vec<String> = decisions(c).into_iter().map(|d| d.1).collect();
    assert_eq!(hashes, vec!["bb"], "the pruned run's decisions go with it");
}

#[test]
fn save_decisions_replaces_a_run_s_decision_about_a_release() {
    let st = open();
    let c = st.conn();
    let run = start_run(c, "run", 100).expect("start");
    save_decisions(
        c,
        &[
            decision(run, "aa", Some(7), Verdict::Rejected),
            decision(run, "bb", None, Verdict::Skipped),
        ],
    )
    .expect("save");
    let mut again = decision(run, "aa", Some(8), Verdict::Picked);
    again.reasons = Vec::new();
    save_decisions(c, &[again]).expect("save again");
    assert_eq!(
        decisions(c),
        vec![
            (run, "aa".into(), Some(8), "picked".into(), "[]".into()),
            (
                run,
                "bb".into(),
                None,
                "skipped".into(),
                r#"["reason of bb"]"#.into()
            ),
        ]
    );
}

#[test]
fn prune_decisions_keeps_each_series_latest_run() {
    let st = open();
    let c = st.conn();
    let r1 = start_run(c, "run", 100).expect("start");
    let r2 = start_run(c, "run", 200).expect("start");
    let r3 = start_run(c, "run", 900).expect("start");
    save_decisions(
        c,
        &[
            // Series 7: r1 and r2 are old, r2 is its latest run: r1's goes.
            decision(r1, "a1", Some(7), Verdict::Picked),
            decision(r2, "a2", Some(7), Verdict::Picked),
            // Series 8: only r1, its latest run: kept although old.
            decision(r1, "b1", Some(8), Verdict::Rejected),
            // No series: old ones always go.
            decision(r1, "n1", None, Verdict::Skipped),
            // A recent run is never pruned.
            decision(r3, "n3", None, Verdict::Skipped),
        ],
    )
    .expect("save");
    assert_eq!(prune_decisions(c, 500).expect("prune"), 2);
    let left: Vec<String> = decisions(c).into_iter().map(|d| d.1).collect();
    assert_eq!(left, vec!["b1", "a2", "n3"]);
    assert_eq!(prune_decisions(c, 500).expect("prune"), 0);
}

#[test]
fn prune_decisions_works_in_batches() {
    let st = open();
    let c = st.conn();
    let old = start_run(c, "run", 100).expect("start");
    let ds: Vec<Decision> = (0..12_001)
        .map(|i| decision(old, &format!("h{i:05}"), None, Verdict::Skipped))
        .collect();
    save_decisions(c, &ds).expect("save");
    assert_eq!(prune_decisions(c, 500).expect("prune"), 12_001);
    assert!(decisions(c).is_empty());
}

#[test]
fn schema_runs_approvals_and_engine_torrents() {
    let st = open();
    let c = st.conn();
    assert_eq!(
        columns(c, "runs"),
        [
            "id",
            "kind",
            "started_at",
            "finished_at",
            "stats_json",
            "error"
        ]
    );
    assert_eq!(
        columns(c, "approvals"),
        [
            "id",
            "series_id",
            "infohash",
            "episodes",
            "ep_from",
            "ep_to",
            "reasons",
            "run_id",
            "status",
            "created_at",
            "expires_at",
            "decided_at",
            "decided_by",
            "note"
        ]
    );
    assert_eq!(
        columns(c, "engine_torrents"),
        [
            "infohash",
            "series_id",
            "name",
            "link",
            "torrent",
            "save_path",
            "stopped",
            "seeded",
            "uploaded",
            "added_at",
            "completed_at"
        ]
    );
    assert!(common::TABLES.contains(&"engine_torrents"));
    // The engine row of a deleted series keeps its torrent.
    c.execute_batch(
        "INSERT INTO engine_torrents (infohash, series_id, save_path, added_at) VALUES ('aa', 7, '/x', 1);
         DELETE FROM series WHERE id = 7;",
    )
    .expect("engine row");
    let series: Option<i64> = c
        .query_row(
            "SELECT series_id FROM engine_torrents WHERE infohash = 'aa'",
            [],
            |r| r.get(0),
        )
        .expect("row");
    assert_eq!(series, None);
}

/// A Go approvals row (mimamori v0.1.0 columns) as the step-9 oracles hold it.
fn go_approval(id: i64, hash: &str, title: &str) -> Value {
    json!({
        "id": id, "series_id": 8, "infohash": hash, "title": title,
        "link": format!("https://nyaa.si/download/{hash}.torrent"), "view_url": "https://nyaa.si/view/1",
        "source": "nyaa", "grp": "Grp", "size": 1234, "seeders": 5, "batch": 1,
        "episodes": "[1,2]", "ep_from": 1, "ep_to": 2, "reasons": "[\"r\"]", "run_id": null,
        "status": "pending", "created_at": 100, "expires_at": 200, "decided_at": null,
        "decided_by": "", "note": "", "upgrade": "", "created_by": "run",
    })
}

#[test]
fn go_state_folds_approvals_into_releases() {
    let mut state: Map<String, Value> = Map::new();
    state.insert(
        "approvals".into(),
        json!([
            go_approval(1, "aa", "[Grp] Show - 01"),
            go_approval(2, "BB", "[Grp] Show - 02")
        ]),
    );
    state.insert(
        "releases".into(),
        json!([common::release_row(&common::Release {
            info_hash: "bb",
            title: "kept as it is",
            link: "",
            view_url: "",
            source: "nyaa",
            group: "",
            size: 0,
            seeders: 0,
            batch: false,
        })]),
    );
    state.insert(
        "runs".into(),
        json!([{"id": 1, "kind": "run", "started_at": 1, "finished_at": null, "dry_run": 0, "stats_json": "{}", "error": ""}]),
    );
    common::to_desktop(&mut state);
    let a = state["approvals"][0].as_object().expect("approval");
    let mut keys: Vec<&str> = a.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "created_at",
            "decided_at",
            "decided_by",
            "ep_from",
            "ep_to",
            "episodes",
            "expires_at",
            "id",
            "infohash",
            "note",
            "reasons",
            "run_id",
            "series_id",
            "status"
        ]
    );
    assert!(state["runs"][0].get("dry_run").is_none());
    let rels = state["releases"].as_array().expect("releases");
    assert_eq!(
        rels.len(),
        2,
        "BB has a release already (any case): {rels:?}"
    );
    let aa = rels.iter().find(|r| r["infohash"] == "aa").expect("aa");
    assert_eq!(aa["title"], "[Grp] Show - 01");
    assert_eq!(aa["link"], "https://nyaa.si/download/aa.torrent");
    assert_eq!(aa["is_batch"], 1);
    assert_eq!(aa["parsed_json"], r#"{"Group":"Grp"}"#);
    // The translated state is a valid store.
    let mut st = open();
    let mut seed = state.clone();
    seed.remove("library_roots");
    common::seed_into(&mut st, seed, &json!("fold"));
    let n: i64 = st
        .conn()
        .query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
        .expect("count");
    assert_eq!(n, 2);
}
