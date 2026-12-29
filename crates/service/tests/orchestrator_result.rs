//! Port step 9 (#109): a run's result (`mimamori_service::orchestrator::result`), ported from
//! mimamori v0.1.0 `internal/orchestrator/result.go`. The expected texts were produced by Go
//! (`Step.MarshalJSON`, `json.Marshal(Stats)`, `Result.WriteSteps` with its tabwriter) for the
//! same values.
//!
//! Intended differences from Go, and only these (`GO_ONLY`):
//! - No dry run and no plan kind: `WriteSteps` never prints ", dry run"; `Kind::parse("plan")`
//!   is `None`.
//! - Stats JSON has no `would_add`, `archived`, `upgraded`, `upgrades_failed`; an empty step
//!   list is `[]` (Go's nil slice wrote `null`).

use mimamori_service::orchestrator::{
    Kind, RunResult, STATUS_DEGRADED, STATUS_FAILED, STATUS_OK, STATUS_SKIPPED, Stats, Step,
};

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 2] = [
    "no dry run and no plan kind",
    "stats JSON without would_add, archived, upgraded, upgrades_failed; steps [] not null",
];

fn step(name: &str, status: &str, millis: i64, summary: &str, error: &str) -> Step {
    Step {
        name: name.to_owned(),
        status: status.to_owned(),
        millis,
        summary: summary.to_owned(),
        error: error.to_owned(),
    }
}

fn result(run_id: i64, kind: Kind, queue: bool, stats: Stats) -> RunResult {
    RunResult {
        run_id,
        kind,
        queue,
        started: 1_764_417_600,
        finished: 1_764_417_660,
        stats,
        error: None,
        sync: None,
        plan: None,
        dispatch: None,
        track: None,
        events: Vec::new(),
    }
}

#[test]
fn statuses_and_kinds_are_gos() {
    assert_eq!(GO_ONLY.len(), 2);
    assert_eq!(
        [STATUS_OK, STATUS_DEGRADED, STATUS_FAILED, STATUS_SKIPPED],
        ["ok", "degraded", "failed", "skipped"]
    );
    let kinds = [
        (Kind::Run, "run"),
        (Kind::Sync, "sync"),
        (Kind::Feeds, "feeds"),
        (Kind::Backfill, "backfill"),
        (Kind::Track, "track"),
        (Kind::Scan, "scan"),
        (Kind::Series, "series"),
    ];
    for (k, name) in kinds {
        assert_eq!(k.as_str(), name);
        assert_eq!(Kind::parse(name), Some(k), "{name}");
    }
    for bad in ["plan", "", "Run", "nope"] {
        assert_eq!(Kind::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn step_json_is_gos() {
    let steps = vec![
        step("sync", "ok", 1234, "added 1, updated 2, unmonitored 0", ""),
        step("scan", "degraded", 0, "", "library: no root"),
        step("plan", "failed", 3_723_004, "3 queries", "source: blocked"),
    ];
    let got = serde_json::to_string(&steps).expect("json");
    assert_eq!(
        got,
        r#"[{"name":"sync","status":"ok","summary":"added 1, updated 2, unmonitored 0","ms":1234},{"name":"scan","status":"degraded","error":"library: no root","ms":0},{"name":"plan","status":"failed","summary":"3 queries","error":"source: blocked","ms":3723004}]"#
    );
    let back: Vec<Step> = serde_json::from_str(&got).expect("read back");
    assert_eq!(back, steps);
}

#[test]
fn stats_json_is_gos() {
    let zero = Stats::default();
    assert_eq!(
        serde_json::to_string(&zero).expect("json"),
        r#"{"steps":[],"series_added":0,"series_updated":0,"series_unmonitored":0,"files_scanned":0,"files_present":0,"files_unknown":0,"series_wanted":0,"episodes_wanted":0,"queries":0,"releases_seen":0,"candidates":0,"picks":0,"unresolved":0,"added":0,"adopted":0,"dispatch_failed":0,"completed":0,"stalled":0,"failed":0,"vanished":0,"track_adopted":0}"#
    );
    let full = Stats {
        steps: vec![step("sync", "ok", 3, "", "")],
        series_added: 1,
        series_updated: 2,
        series_unmonitored: 3,
        files_scanned: 4,
        files_present: 5,
        files_unknown: 6,
        series_wanted: 7,
        episodes_wanted: 8,
        series_attention: 9,
        library_problems: 10,
        episodes_held: 11,
        queries: 12,
        releases_seen: 13,
        candidates: 14,
        picks: 15,
        unresolved: 16,
        picks_capped: 17,
        added: 18,
        adopted: 19,
        dispatch_failed: 20,
        queued: 21,
        approvals_pending: 22,
        approvals_expired: 23,
        completed: 24,
        stalled: 25,
        failed: 26,
        vanished: 27,
        track_adopted: 28,
        ledger_changes: 29,
        errors: vec!["e".to_owned()],
    };
    let text = serde_json::to_string(&full).expect("json");
    assert_eq!(
        text,
        r#"{"steps":[{"name":"sync","status":"ok","ms":3}],"series_added":1,"series_updated":2,"series_unmonitored":3,"files_scanned":4,"files_present":5,"files_unknown":6,"series_wanted":7,"episodes_wanted":8,"series_attention":9,"library_problems":10,"episodes_held":11,"queries":12,"releases_seen":13,"candidates":14,"picks":15,"unresolved":16,"picks_capped":17,"added":18,"adopted":19,"dispatch_failed":20,"queued":21,"approvals_pending":22,"approvals_expired":23,"completed":24,"stalled":25,"failed":26,"vanished":27,"track_adopted":28,"ledger_changes":29,"errors":["e"]}"#
    );
    let back: Stats = serde_json::from_str(&text).expect("read back");
    assert_eq!(back, full);
    let sparse: Stats = serde_json::from_str(r#"{"steps":[],"added":2}"#).expect("missing keys");
    assert_eq!(sparse.added, 2);
    assert_eq!(sparse.queued, 0);
}

#[test]
fn write_steps_is_gos() {
    assert_eq!(
        result(0, Kind::Track, false, Stats::default()).write_steps(),
        "Run 0 (track)\n"
    );
    let stats = Stats {
        steps: vec![
            step("sync", "ok", 1234, "added 1, updated 2, unmonitored 0", ""),
            step("catalog", "ok", 5, "12 series", ""),
            step("scan", "degraded", 0, "", "library: no root"),
            step("track", "skipped", 0, "nothing in flight", ""),
            step("wanted", "ok", 61_500, "", ""),
            step("plan", "failed", 3_723_004, "3 queries", "source: blocked"),
        ],
        errors: vec![
            "nyaa: status 503".to_owned(),
            "pick \"x\": add failed".to_owned(),
        ],
        ..Stats::default()
    };
    assert_eq!(
        result(7, Kind::Run, false, stats).write_steps(),
        "Run 7 (run)\n  sync     ok        1.234s      added 1, updated 2, unmonitored 0\n  catalog  ok        5ms         12 series\n  scan     degraded  0s          library: no root\n  track    skipped               nothing in flight\n  wanted   ok        1m1.5s      \n  plan     failed    1h2m3.004s  source: blocked; 3 queries\n  ! nyaa: status 503\n  ! pick \"x\": add failed\n"
    );
    let stats = Stats {
        steps: vec![
            step("dispatch", "ok", 999, "queued 2 for approval", ""),
            step("a-very-long-step-name", "degraded", 120_000, "", "boom; "),
        ],
        ..Stats::default()
    };
    assert_eq!(
        result(42, Kind::Feeds, true, stats).write_steps(),
        "Run 42 (feeds, approve mode)\n  dispatch               ok        999ms  queued 2 for approval\n  a-very-long-step-name  degraded  2m0s   boom; \n"
    );
    // The tabwriter counts characters, not bytes.
    let stats = Stats {
        steps: vec![
            step("präfix", "ok", 1, "x", ""),
            step("plan", "skipped", 0, "", ""),
        ],
        ..Stats::default()
    };
    assert_eq!(
        result(3, Kind::Series, false, stats).write_steps(),
        "Run 3 (series)\n  präfix  ok       1ms  x\n  plan    skipped       \n"
    );
}

#[test]
fn durations_print_as_gos() {
    let cases = [
        (0, "0s"),
        (1, "1ms"),
        (999, "999ms"),
        (1000, "1s"),
        (1001, "1.001s"),
        (59_999, "59.999s"),
        (60_000, "1m0s"),
        (61_500, "1m1.5s"),
        (3_600_000, "1h0m0s"),
        (3_723_004, "1h2m3.004s"),
        (86_400_000, "24h0m0s"),
    ];
    for (ms, want) in cases {
        let stats = Stats {
            steps: vec![step("s", "ok", ms, "", "")],
            ..Stats::default()
        };
        let text = result(1, Kind::Scan, false, stats).write_steps();
        let line = text.lines().nth(1).expect("step line");
        assert_eq!(line, format!("  s  ok  {want}  "), "{ms} ms");
    }
}

#[test]
fn eventful_is_gos() {
    assert!(!result(0, Kind::Track, false, Stats::default()).eventful());
    let quiet = Stats {
        steps: vec![
            step("catalog", "ok", 1, "", ""),
            step("track", "skipped", 0, "", ""),
        ],
        added: 3,
        queued: 2,
        ..Stats::default()
    };
    assert!(!result(0, Kind::Track, false, quiet.clone()).eventful());
    let counted: [fn(&mut Stats); 6] = [
        |s| s.completed = 1,
        |s| s.stalled = 1,
        |s| s.failed = 1,
        |s| s.vanished = 1,
        |s| s.track_adopted = 1,
        |s| s.errors.push("x".to_owned()),
    ];
    for (i, set) in counted.iter().enumerate() {
        let mut s = quiet.clone();
        set(&mut s);
        assert!(result(0, Kind::Track, false, s).eventful(), "change {i}");
    }
    for status in [STATUS_DEGRADED, STATUS_FAILED] {
        let mut s = quiet.clone();
        s.steps.push(step("track", status, 1, "", "e"));
        assert!(result(0, Kind::Track, false, s).eventful(), "{status}");
    }
}
