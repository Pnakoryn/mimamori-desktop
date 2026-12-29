//! The built-in engine's pure rules (#109, step 9), ported from mimamori v0.1.0
//! `internal/client/embedded/rules.go` (`stallDue`, `queueLocked`, `seedingDoneLocked`) and
//! `engine.go` (`mayDownloadLocked`). Every row of `testdata/go-oracle/engine_rules.json` must
//! give what Go gives: `stall_due`, `queue` (through `held`), `admit` (through
//! `may_download`), `seeding_done` and `constants`.
//!
//! Intended differences from Go: none. The queue rows' "running"/"held" lists hold only the
//! torrents that wait for data (not stopped, not completed, not refused); the caller picks
//! those, as the managed engine does, so the test does the same filtering.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use mimamori_core::engine::{
    self, CONNECTED_STALL_FACTOR, DEFAULT_MAX_ACTIVE, DEFAULT_SEED_RATIO, DEFAULT_SEED_TIME,
    FINISHED_EVERY, SAVE_EVERY, STALL_AFTER, SeedLimits, Slot,
};
use serde::Deserialize;
use serde_json::Value;

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/go-oracle/engine_rules.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("engine_rules.json")
}

/// The rows of a section, decoded; at least `at_least` of them.
fn rows<T: for<'de> Deserialize<'de>>(o: &Value, section: &str, at_least: usize) -> Vec<T> {
    let r = o[section]
        .as_array()
        .unwrap_or_else(|| panic!("no section {section}"));
    assert!(
        r.len() >= at_least,
        "section {section}: {} rows, want at least {at_least}",
        r.len()
    );
    r.iter()
        .map(|v| {
            serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{section}: {e}: {v}"))
        })
        .collect()
}

fn report(what: &str, bad: &[String], checked: usize) {
    assert!(
        bad.is_empty(),
        "{what}: {} of {checked} rows differ; first ones:\n{}",
        bad.len(),
        bad.iter().take(8).cloned().collect::<Vec<_>>().join("\n")
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StallRow {
    case: String,
    peers: u32,
    quiet_ns: u64,
    /// `i64::MAX`: never acted.
    since_action_ns: u64,
    stall_after_ns: u64,
    act: bool,
    close_conns: bool,
}

/// Go's "never acted" (`math.MaxInt64` nanoseconds).
const NEVER: u64 = 9_223_372_036_854_775_807;

#[test]
fn stall_due_matches_go() {
    let rows: Vec<StallRow> = rows(&oracle(), "stall_due", 1000);
    let mut bad = Vec::new();
    for r in &rows {
        let since = (r.since_action_ns != NEVER).then(|| Duration::from_nanos(r.since_action_ns));
        let got = engine::stall_due(
            r.peers,
            Duration::from_nanos(r.quiet_ns),
            since,
            Duration::from_nanos(r.stall_after_ns),
        );
        if got != (r.act, r.close_conns) {
            bad.push(format!(
                "{}: got {got:?}, want ({}, {})",
                r.case, r.act, r.close_conns
            ));
        }
    }
    report("stall_due", &bad, rows.len());
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // the oracle's row shape
struct QueueTorrent {
    hash: String,
    added_at: i64,
    stopped: bool,
    completed: bool,
    refused: bool,
    /// The queue rows' flag before the pass; the pass's result does not depend on it.
    #[serde(default)]
    #[allow(dead_code)]
    queued_before: bool,
    /// The admit rows' current flag: a held torrent takes no download slot.
    #[serde(default)]
    queued: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueWant {
    queued: BTreeMap<String, bool>,
    running: Vec<String>,
    held: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueRow {
    case: String,
    max_active: u32,
    torrents: Vec<QueueTorrent>,
    want: QueueWant,
}

/// The torrents that wait for data, as the managed engine passes them to `held`.
fn waiting(ts: &[QueueTorrent]) -> Vec<(i64, &str)> {
    ts.iter()
        .filter(|t| !t.stopped && !t.completed && !t.refused)
        .map(|t| (t.added_at, t.hash.as_str()))
        .collect()
}

#[test]
fn queue_holds_what_go_holds() {
    let rows: Vec<QueueRow> = rows(&oracle(), "queue", 300);
    let mut bad = Vec::new();
    for r in &rows {
        let held = engine::held(&waiting(&r.torrents), r.max_active);
        let want_held: BTreeSet<String> = r.want.held.iter().cloned().collect();
        if held != want_held {
            bad.push(format!("{}: held {held:?}, want {want_held:?}", r.case));
            continue;
        }
        for t in &r.torrents {
            let want = r.want.queued.get(&t.hash).copied();
            if want != Some(held.contains(&t.hash)) {
                bad.push(format!(
                    "{}: {} queued {}, want {want:?}",
                    r.case,
                    t.hash,
                    held.contains(&t.hash)
                ));
            }
        }
        let running: BTreeSet<&str> = waiting(&r.torrents)
            .into_iter()
            .map(|(_, h)| h)
            .filter(|h| !held.contains(*h))
            .collect();
        let want_running: BTreeSet<&str> = r.want.running.iter().map(String::as_str).collect();
        if running != want_running {
            bad.push(format!(
                "{}: running {running:?}, want {want_running:?}",
                r.case
            ));
        }
    }
    report("queue", &bad, rows.len());
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdmitWant {
    may_download: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdmitRow {
    case: String,
    max_active: u32,
    torrents: Vec<QueueTorrent>,
    want: AdmitWant,
}

#[test]
fn admit_matches_go() {
    let rows: Vec<AdmitRow> = rows(&oracle(), "admit", 200);
    let mut bad = Vec::new();
    for r in &rows {
        let others: Vec<Slot> = r
            .torrents
            .iter()
            .map(|t| Slot {
                stopped: t.stopped,
                held: t.queued,
                completed: t.completed,
                refused: t.refused,
            })
            .collect();
        let got = engine::may_download(&others, r.max_active);
        if got != r.want.may_download {
            bad.push(format!(
                "{}: got {got}, want {}",
                r.case, r.want.may_download
            ));
        }
    }
    report("admit", &bad, rows.len());
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeedRow {
    case: String,
    length: u64,
    uploaded: u64,
    completed_at: i64,
    now: i64,
    ratio: f64,
    seed_time_s: i64,
    want: bool,
}

#[test]
fn seeding_done_matches_go() {
    let rows: Vec<SeedRow> = rows(&oracle(), "seeding_done", 700);
    let mut bad = Vec::new();
    for r in &rows {
        let l = SeedLimits {
            ratio: r.ratio,
            seed_time: r.seed_time_s,
        };
        let got = engine::seeding_done(&l, r.uploaded, r.length, r.completed_at, r.now);
        if got != r.want {
            bad.push(format!("{}: got {got}, want {}", r.case, r.want));
        }
    }
    report("seeding_done", &bad, rows.len());
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Constants {
    case: String,
    connected_stall_factor: u32,
    default_max_active: u32,
    default_ratio: f64,
    default_seed_action: String,
    default_seed_time_s: i64,
    finished_every_ticks: i64,
    save_every_s: i64,
}

#[test]
fn constants_match_go() {
    let rows: Vec<Constants> = rows(&oracle(), "constants", 1);
    let c = &rows[0];
    assert_eq!(c.case, "constants");
    assert_eq!(CONNECTED_STALL_FACTOR, c.connected_stall_factor);
    assert_eq!(DEFAULT_MAX_ACTIVE, c.default_max_active);
    assert!((DEFAULT_SEED_RATIO - c.default_ratio).abs() < f64::EPSILON);
    assert_eq!(DEFAULT_SEED_TIME, c.default_seed_time_s);
    // Go asks every 30 ticks of one second; the desktop asks every 30 seconds.
    assert_eq!(FINISHED_EVERY, c.finished_every_ticks);
    assert_eq!(SAVE_EVERY, c.save_every_s);
    // The default seed action lives with the settings (`mimamori_service`), checked there.
    assert_eq!(c.default_seed_action, "remove");
    assert_eq!(STALL_AFTER, Duration::from_secs(60));
}

#[test]
fn uploaded_delta_counts_a_restart_whole() {
    assert_eq!(engine::uploaded_delta(0, 0), 0);
    assert_eq!(engine::uploaded_delta(0, 500), 500);
    assert_eq!(engine::uploaded_delta(500, 800), 300);
    assert_eq!(engine::uploaded_delta(800, 800), 0);
    // The counter went down: the torrent started again (resume, restart); count it whole.
    assert_eq!(engine::uploaded_delta(800, 100), 100);
    assert_eq!(engine::uploaded_delta(800, 0), 0);
}

#[test]
fn held_edges() {
    // 0 is no limit.
    assert!(engine::held(&[(1, "a"), (2, "b")], 0).is_empty());
    // Order is added_at, then hash; everything past max_active is held.
    let h = engine::held(&[(2, "a"), (1, "c"), (1, "b")], 2);
    assert_eq!(h, BTreeSet::from(["a".to_owned()]));
    assert!(engine::held(&[], 3).is_empty());
}
