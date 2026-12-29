//! The scheduler (#109, step 9), ported from mimamori v0.1.0
//! `internal/orchestrator/scheduler.go` (`Scheduler.Run`). Every kept case of the `scheduler`
//! section of `testdata/go-oracle/store_orchestrator.json` must run Go's jobs in Go's order at
//! Go's times, publish Go's next due times after each job, and leave `runs` and `decisions` as
//! Go left them (`interrupt_runs`, `prune_runs`, `prune_decisions`).
//!
//! Go ran the scheduler in a `testing/synctest` bubble: a fake clock from 2000-01-01 and every
//! duration in milliseconds. Here the clock is a shared millisecond counter: `Scheduler::now`
//! reads it, the fake runner moves it by `call.runner.took[kind]`, and the fake `Waiter` moves
//! it by each timeout it is given (`Wake::Elapsed`). Go's `AfterRun` cancelled the context
//! once `call.stop` was reached (`{kind, count}`, `{jobs}`, or 500 jobs): here `after_run`
//! records the job and the waiter answers `Command::Stop` from then on, so the scheduler
//! stops at its next wait, which is the zero-timeout poll right after `after_run` (before the
//! prune of a sync, as in Go).
//!
//! Intended differences from Go, and only these (`GO_ONLY`; the cases are skipped):
//! - Single flight is structural: no `ErrBusy`, so a case where a job answered "busy" is
//!   skipped (Go postponed the job by `min(every, 1m)`).
//! - Feeds run at every start (owner decision 5): a case whose history made Go resume the
//!   feeds job later than the start is skipped.

mod common;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use mimamori_service::orchestrator::scheduler::{
    ChannelWaiter, Command, Runner, Schedule, Scheduler, Waiter, Wake,
};
use mimamori_service::orchestrator::{Kind, Options, RunResult, Stats};
use mimamori_service::store::Store;
use serde_json::{Map, Value, json};

const CASES: usize = 166;

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 2] = [
    "busy: no ErrBusy, runs never overlap",
    "feeds are due at start whatever the history says",
];

/// Go's cap on jobs in one case (the generator stopped there).
const MAX_JOBS: usize = 500;

const KINDS: [(Kind, &str); 4] = [
    (Kind::Sync, "sync"),
    (Kind::Feeds, "feeds"),
    (Kind::Backfill, "backfill"),
    (Kind::Track, "track"),
];

fn kind_name(k: Kind) -> &'static str {
    KINDS
        .iter()
        .find(|(x, _)| *x == k)
        .map_or_else(|| panic!("job of kind {k:?}"), |(_, n)| *n)
}

fn kind_of(s: &str) -> Kind {
    KINDS
        .iter()
        .find(|(_, n)| *n == s)
        .map_or_else(|| panic!("kind {s}"), |(k, _)| *k)
}

fn ms(v: &Value) -> u64 {
    v.as_u64()
        .unwrap_or_else(|| panic!("not milliseconds: {v}"))
}

fn schedule(v: &Value) -> Schedule {
    let d = |k: &str| Duration::from_millis(ms(&v[k]));
    Schedule {
        sync: d("sync"),
        feeds: d("feeds"),
        backfill: d("backfill"),
        track: d("track"),
    }
}

/// The shared fake clock: milliseconds since the bubble's start.
#[derive(Clone)]
struct Clock {
    start: Duration,
    ms: Arc<AtomicU64>,
}

impl Clock {
    fn offset(&self) -> u64 {
        self.ms.load(Ordering::SeqCst)
    }
    fn advance(&self, d: Duration) {
        let n = u64::try_from(d.as_millis()).expect("ms");
        self.ms.fetch_add(n, Ordering::SeqCst);
    }
    fn now(&self) -> Duration {
        self.start + Duration::from_millis(self.offset())
    }
}

/// Go's `ooRunner`: takes `took[kind]` and answers `results[n]`.
struct FakeRunner {
    clock: Clock,
    took: BTreeMap<String, u64>,
    results: Vec<String>,
    n: usize,
}

impl Runner for FakeRunner {
    fn run(&mut self, _st: &mut Store, opts: &Options) -> RunResult {
        let res = self
            .results
            .get(self.n)
            .cloned()
            .unwrap_or_else(|| "ok".into());
        self.n += 1;
        let took = self.took.get(kind_name(opts.kind)).copied().unwrap_or(0);
        let started = i64::try_from(self.clock.now().as_secs()).expect("secs");
        self.clock.advance(Duration::from_millis(took));
        assert_ne!(res, "busy", "busy cases are skipped");
        RunResult {
            run_id: 0,
            kind: opts.kind,
            queue: false,
            started,
            finished: i64::try_from(self.clock.now().as_secs()).expect("secs"),
            stats: Stats::default(),
            error: res.strip_prefix("error: ").map(str::to_owned),
            sync: None,
            plan: None,
            dispatch: None,
            track: None,
            events: Vec::new(),
        }
    }
}

/// The fake waiter: time passes by each timeout; once `stop` is set it answers `Stop`.
struct FakeWaiter {
    clock: Clock,
    stop: Rc<Cell<bool>>,
    waits: usize,
}

impl Waiter for FakeWaiter {
    fn wait(&mut self, timeout: Duration) -> Wake {
        self.waits += 1;
        assert!(self.waits < 1_000_000, "the scheduler waits for ever");
        if self.stop.get() {
            return Wake::Command(Command::Stop);
        }
        self.clock.advance(timeout);
        Wake::Elapsed
    }
}

/// Whether Go resumed the feeds job from the history (due after the start).
fn feeds_resumed(case: &Value) -> bool {
    let start_ms = ms(&case["call"]["start_unix"]) * 1000;
    let every = ms(&case["call"]["schedule"]["feeds"]);
    case["seed"]["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == "feeds" || r["kind"] == "run")
        .filter_map(|r| r["started_at"].as_i64())
        .max()
        .is_some_and(|last| u64::try_from(last).expect("start") * 1000 + every > start_ms)
}

fn busy(case: &Value) -> bool {
    case["want"]["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .any(|j| j["result"] == "busy")
}

/// What the scheduler did in one case: `want.jobs` and its tables.
fn run_case(case: &Value) -> (Vec<Value>, Store) {
    let call = &case["call"];
    let clock = Clock {
        start: Duration::from_secs(ms(&call["start_unix"])),
        ms: Arc::new(AtomicU64::new(0)),
    };
    let mut st = common::seeded(case);
    let mut runner = FakeRunner {
        clock: clock.clone(),
        took: call["runner"]["took"]
            .as_object()
            .expect("took")
            .iter()
            .map(|(k, v)| (k.clone(), ms(v)))
            .collect(),
        results: call["runner"]["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|r| r.as_str().expect("result").to_owned())
            .collect(),
        n: 0,
    };
    let base = schedule(&call["schedule"]);
    let stop = Rc::new(Cell::new(false));
    let jobs = Rc::new(RefCell::new(Vec::new()));
    let now_clock = clock.clone();
    let mut s = Scheduler::new(&mut runner, base, Arc::new(move || now_clock.now()));
    s.tune_every = Duration::from_millis(ms(&call["tune_every"]));
    if let Some(tunes) = call["tune"].as_array() {
        let tunes: Vec<(u64, Schedule)> = tunes
            .iter()
            .map(|t| (ms(&t["at"]), schedule(&t["schedule"])))
            .collect();
        let c = clock.clone();
        s.tune = Some(Box::new(move |_| {
            let mut sc = base;
            for (at, x) in &tunes {
                if c.offset() >= *at {
                    sc = *x;
                }
            }
            sc
        }));
    }
    if let Some(at) = call["ready_at"].as_u64() {
        let c = clock.clone();
        s.ready = Some(Box::new(move |_| c.offset() >= at));
    }
    let next = s.next.clone();
    let (stop_kind, stop_count, stop_jobs) = (
        call["stop"]["kind"].as_str().map(kind_of),
        call["stop"]["count"].as_u64().unwrap_or(0),
        call["stop"]["jobs"].as_u64().unwrap_or(0),
    );
    {
        let (jobs, stop, clock) = (Rc::clone(&jobs), Rc::clone(&stop), clock.clone());
        let mut count: BTreeMap<Kind, u64> = BTreeMap::new();
        let took = call["runner"]["took"].clone();
        s.after_run = Some(Box::new(move |k: Kind, res: &RunResult| {
            let end = clock.offset();
            let took = took[kind_name(k)].as_u64().unwrap_or(0);
            *count.entry(k).or_default() += 1;
            let mut due = Map::new();
            for (kk, at) in next.get() {
                // A retuned job may be due before the start: a signed offset.
                let off = i128::try_from(at.as_millis()).expect("ms")
                    - i128::try_from(clock.start.as_millis()).expect("ms");
                due.insert(
                    kind_name(kk).to_owned(),
                    json!(i64::try_from(off).expect("ms")),
                );
            }
            let result = res
                .error
                .as_ref()
                .map_or_else(|| "ok".to_owned(), |e| format!("error: {e}"));
            let mut jobs = jobs.borrow_mut();
            jobs.push(
                json!({"kind": kind_name(k), "start": end - took, "end": end,
                "result": result, "next": due}),
            );
            let n = u64::try_from(jobs.len()).expect("jobs");
            if stop_kind.is_some_and(|sk| count.get(&sk).copied().unwrap_or(0) >= stop_count)
                || (stop_jobs > 0 && n >= stop_jobs)
                || jobs.len() >= MAX_JOBS
            {
                stop.set(true);
            }
        }));
    }
    let mut waiter = FakeWaiter {
        clock,
        stop,
        waits: 0,
    };
    s.run(&mut st, &mut waiter)
        .unwrap_or_else(|e| panic!("{}: run: {e}", case["name"]));
    drop(s);
    let jobs = jobs.borrow().clone();
    (jobs, st)
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_orchestrator.json");
    let cases = file["scheduler"].as_array().expect("scheduler");
    assert_eq!(cases.len(), CASES, "cases");
    assert_eq!(GO_ONLY.len(), 2);
    let mut kept = 0;
    for case in cases {
        let name = &case["name"];
        let call = &case["call"];
        assert_eq!(call["fn"], "scheduler", "{name}: fn");
        assert_eq!(case["want"]["error"], "", "{name}: Go never fails here");
        let _ = schedule(&call["schedule"]);
        for t in call["tune"].as_array().into_iter().flatten() {
            let _ = (ms(&t["at"]), schedule(&t["schedule"]));
        }
        let _ = ms(&call["tune_every"]);
        assert!(
            call["ready_at"].is_null() || call["ready_at"].is_u64(),
            "{name}"
        );
        for (k, v) in call["runner"]["took"].as_object().expect("took") {
            let _ = (kind_of(k), ms(v));
        }
        for j in case["want"]["jobs"].as_array().expect("jobs") {
            let _ = (
                kind_of(j["kind"].as_str().expect("kind")),
                ms(&j["start"]),
                ms(&j["end"]),
            );
            for (k, v) in j["next"].as_object().expect("next") {
                let _ = kind_of(k);
                assert!(v.is_i64(), "{name}: next {v}");
            }
        }
        if !busy(case) && !feeds_resumed(case) {
            kept += 1;
        }
        let st = common::seeded(case);
        for t in common::TABLES {
            let _ = common::dump(st.conn(), t, &[]);
            let _ = common::want_rows(case, t, &[]);
        }
        // Go's state after the call loads too.
        let mut after = case["seed"].as_object().cloned().unwrap_or_default();
        if let Some(changed) = case["want"]["tables"].as_object() {
            after.extend(changed.clone());
        }
        let _ = common::seeded_state(after, &case["name"]);
    }
    assert_eq!(kept, 81, "cases compared");
}

#[test]
fn scheduler_matches_go() {
    let file = common::oracle("store_orchestrator.json");
    let mut bad = Vec::new();
    let mut checked = 0;
    for case in file["scheduler"].as_array().expect("scheduler") {
        if busy(case) || feeds_resumed(case) {
            continue; // GO_ONLY
        }
        checked += 1;
        let name = &case["name"];
        let (jobs, st) = run_case(case);
        let want = case["want"]["jobs"].as_array().expect("jobs");
        if jobs.len() != want.len() {
            bad.push(format!("{name}: {} jobs, want {}", jobs.len(), want.len()));
        }
        if let Some(i) = jobs.iter().zip(want).position(|(g, w)| g != w) {
            bad.push(format!(
                "{name}: job {i}\n  got  {}\n  want {}",
                jobs[i], want[i]
            ));
        }
        bad.extend(common::compare_tables(st.conn(), case, &[]));
    }
    common::assert_none("scheduler", &bad, checked);
}

/// A runner that records the options it ran with and takes no time.
struct Recorder(Rc<RefCell<Vec<Options>>>);

impl Runner for Recorder {
    fn run(&mut self, _st: &mut Store, opts: &Options) -> RunResult {
        self.0.borrow_mut().push(opts.clone());
        RunResult {
            run_id: 0,
            kind: opts.kind,
            queue: false,
            started: 0,
            finished: 0,
            stats: Stats::default(),
            error: None,
            sync: None,
            plan: None,
            dispatch: None,
            track: None,
            events: Vec::new(),
        }
    }
}

/// A waiter that answers the scripted wakes, then `Stop`; it moves no clock.
struct Script(Vec<Wake>);

impl Waiter for Script {
    fn wait(&mut self, _timeout: Duration) -> Wake {
        if self.0.is_empty() {
            Wake::Command(Command::Stop)
        } else {
            self.0.remove(0)
        }
    }
}

const HOUR: Duration = Duration::from_secs(3600);

/// A store whose history has sync, backfill and feeds run half an hour before `now`: with
/// hourly jobs only the feeds (owner decision 5) and the track are due at start.
fn quiet_store(now: i64) -> Store {
    let st = Store::open_in_memory().expect("store");
    for kind in ["sync", "backfill", "feeds"] {
        let id = mimamori_service::store::start_run(st.conn(), kind, now - 1800).expect("start");
        mimamori_service::store::finish_run(st.conn(), id, now - 1800, "{}", "").expect("finish");
    }
    st
}

#[test]
fn check_now_runs_a_full_run_next_and_counts_as_sync_backfill_and_feeds() {
    let now = 1_800_000_000;
    let mut st = quiet_store(now);
    let ran = Rc::new(RefCell::new(Vec::new()));
    let mut runner = Recorder(Rc::clone(&ran));
    let sched = Schedule {
        sync: HOUR,
        feeds: HOUR,
        backfill: HOUR,
        track: HOUR,
    };
    let secs = u64::try_from(now).expect("now");
    let mut s = Scheduler::new(
        &mut runner,
        sched,
        Arc::new(move || Duration::from_secs(secs)),
    );
    let next = s.next.clone();
    let seen = Rc::new(RefCell::new(Vec::new()));
    {
        let seen = Rc::clone(&seen);
        s.after_run = Some(Box::new(move |k, _| {
            seen.borrow_mut().push((k, next.get()));
        }));
    }
    // Feeds are due at start (owner decision 5) and push the track an interval on; sync and
    // backfill are due in half an hour. Then the owner presses "Check now".
    let mut w = Script(vec![Wake::Command(Command::CheckNow)]);
    s.run(&mut st, &mut w).expect("run");
    drop(s);
    let kinds: Vec<Kind> = ran.borrow().iter().map(|o| o.kind).collect();
    assert_eq!(
        kinds,
        [Kind::Feeds, Kind::Run],
        "feeds at start, then the full run"
    );
    let seen = seen.borrow();
    let (k, due) = &seen[1];
    assert_eq!(*k, Kind::Run);
    assert_eq!(
        seen[0].1.get(&Kind::Sync),
        Some(&(Duration::from_secs(secs) + HOUR / 2)),
        "before: sync due half an hour on"
    );
    let at = Duration::from_secs(secs) + HOUR;
    for job in [Kind::Sync, Kind::Backfill, Kind::Feeds, Kind::Track] {
        assert_eq!(
            due.get(&job),
            Some(&at),
            "{job:?} is due an interval after the run"
        );
    }
}

#[test]
fn a_run_command_runs_that_kind_for_the_series_and_moves_no_job() {
    let now = 1_800_000_000;
    let mut st = quiet_store(now);
    let ran = Rc::new(RefCell::new(Vec::new()));
    let mut runner = Recorder(Rc::clone(&ran));
    let sched = Schedule {
        sync: HOUR,
        feeds: HOUR,
        backfill: HOUR,
        track: HOUR,
    };
    let secs = u64::try_from(now).expect("now");
    let mut s = Scheduler::new(
        &mut runner,
        sched,
        Arc::new(move || Duration::from_secs(secs)),
    );
    let next = s.next.clone();
    let mut w = Script(vec![Wake::Command(Command::Run {
        kind: Kind::Series,
        series_ids: vec![7],
    })]);
    s.run(&mut st, &mut w).expect("run");
    drop(s);
    let ran = ran.borrow();
    assert_eq!(ran.len(), 2, "feeds at start, then the series run");
    assert_eq!(ran[1].kind, Kind::Series);
    assert_eq!(ran[1].series_ids, [7]);
    let due = next.get();
    let at = Duration::from_secs(secs) + HOUR / 2;
    assert_eq!(
        due.get(&Kind::Sync),
        Some(&at),
        "sync stays due an hour after its last run"
    );
    assert_eq!(due.get(&Kind::Backfill), Some(&at), "so does the backfill");
}

#[test]
fn the_channel_waiter_passes_commands_and_stops_when_closed() {
    let (tx, rx) = mpsc::channel();
    let mut w = ChannelWaiter(rx);
    assert_eq!(w.wait(Duration::ZERO), Wake::Elapsed);
    tx.send(Command::CheckNow).expect("send");
    assert_eq!(
        w.wait(Duration::from_secs(5)),
        Wake::Command(Command::CheckNow)
    );
    drop(tx);
    assert_eq!(w.wait(Duration::from_secs(5)), Wake::Command(Command::Stop));
}

#[test]
fn stop_at_start_runs_nothing_but_marks_interrupted_runs() {
    let st0 = Store::open_in_memory().expect("store");
    let id = mimamori_service::store::start_run(st0.conn(), "sync", 100).expect("start");
    let mut st = st0;
    let ran = Rc::new(RefCell::new(Vec::new()));
    let mut runner = Recorder(Rc::clone(&ran));
    let sched = Schedule {
        sync: HOUR,
        feeds: HOUR,
        backfill: HOUR,
        track: HOUR,
    };
    let mut s = Scheduler::new(&mut runner, sched, Arc::new(|| Duration::from_secs(5000)));
    s.ready = Some(Box::new(|_| false));
    let mut w = Script(Vec::new());
    s.run(&mut st, &mut w).expect("run");
    drop(s);
    assert!(ran.borrow().is_empty(), "not ready: nothing runs");
    let runs = mimamori_service::store::list_runs(st.conn(), 0).expect("runs");
    let r = runs.iter().find(|r| r.id == id).expect("the run");
    assert_eq!(r.finished_at, Some(5000));
    assert_eq!(r.error, "interrupted: the process ended during the run");
}
