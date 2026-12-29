//! The scheduler: runs the jobs of the background service (sync, backfill, feeds, track) on
//! their intervals, one at a time, and the owner's commands ("Check now", a series run) in
//! between. Ported from mimamori v0.1.0 `internal/orchestrator/scheduler.go` (`Scheduler.Run`).
//!
//! Single flight is structural: the thread that calls [`Scheduler::run`] owns the runner, so
//! a command waits on the channel until the current run ends (no `ErrBusy`). Dropped from Go:
//! audit pruning, `VACUUM` and logging. Feeds are due at every start, whatever the history
//! says (owner decision 5 of #109).

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rusqlite::Connection;

use super::{Kind, Options, Orchestrator, RunResult, options_for};
use crate::anilist::Now;
use crate::planner::DEFAULT_FEED_INTERVAL;
use crate::store::{self, Store};

/// How often a waiting scheduler asks `tune` for the intervals (Go `TuneEvery`).
pub const TUNE_EVERY: Duration = Duration::from_secs(30);
/// How often a scheduler that is not ready asks `ready` again (Go `ReadyEvery`).
pub const READY_EVERY: Duration = Duration::from_secs(10);
/// How long finished runs are kept (Go `RunRetention`).
pub const RUN_RETENTION: Duration = Duration::from_hours(30 * 24);
/// How long the decisions of older runs are kept (Go `DecisionRetention`).
pub const DECISION_RETENTION: Duration = Duration::from_hours(2 * 24);

/// The setting of the list sync interval, whole seconds.
pub const SETTING_SYNC: &str = "schedule.anilist_sync";
/// The setting of the feed check interval, whole seconds.
pub const SETTING_FEEDS: &str = "schedule.feeds";
/// The setting of the backfill interval, whole seconds.
pub const SETTING_BACKFILL: &str = "schedule.backfill";
/// The setting of the download tracking interval, whole seconds.
pub const SETTING_TRACK: &str = "schedule.track";
/// The default list sync interval in seconds.
pub const DEFAULT_SYNC: i64 = 3600;
/// The default feed check interval in seconds.
pub const DEFAULT_FEEDS: i64 = DEFAULT_FEED_INTERVAL;
/// The default backfill interval in seconds.
pub const DEFAULT_BACKFILL: i64 = 21_600;
/// The default tracking interval in seconds.
pub const DEFAULT_TRACK: i64 = 60;

/// The job intervals (Go `Schedule`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub sync: Duration,
    pub feeds: Duration,
    pub backfill: Duration,
    pub track: Duration,
}

fn secs(n: i64) -> Duration {
    Duration::from_secs(u64::try_from(n).unwrap_or(0))
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule {
            sync: secs(DEFAULT_SYNC),
            feeds: secs(DEFAULT_FEEDS),
            backfill: secs(DEFAULT_BACKFILL),
            track: secs(DEFAULT_TRACK),
        }
    }
}

impl Schedule {
    /// The intervals stored in the settings. A missing or unreadable key, a value that is not
    /// an integer, or one that is not positive gives that interval's default.
    #[must_use]
    pub fn read(c: &Connection) -> Schedule {
        let get = |key: &str, default: i64| {
            let n = store::get_setting(c, key)
                .ok()
                .flatten()
                .and_then(|v| v.as_i64())
                .filter(|n| *n > 0)
                .unwrap_or(default);
            secs(n)
        };
        Schedule {
            sync: get(SETTING_SYNC, DEFAULT_SYNC),
            feeds: get(SETTING_FEEDS, DEFAULT_FEEDS),
            backfill: get(SETTING_BACKFILL, DEFAULT_BACKFILL),
            track: get(SETTING_TRACK, DEFAULT_TRACK),
        }
    }

    fn every(&self, k: Kind) -> Duration {
        match k {
            Kind::Sync => self.sync,
            Kind::Feeds => self.feeds,
            Kind::Backfill => self.backfill,
            Kind::Track => self.track,
            // Run, scan and series have no interval of their own.
            Kind::Run | Kind::Scan | Kind::Series => Duration::ZERO,
        }
    }
}

/// Runs one pipeline run (Go `Runner`).
pub trait Runner {
    fn run(&mut self, st: &mut Store, opts: &Options) -> RunResult;
}

impl Runner for Orchestrator<'_> {
    fn run(&mut self, st: &mut Store, opts: &Options) -> RunResult {
        Orchestrator::run(self, st, opts)
    }
}

/// What the owner asks the scheduler to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// End `run` (between runs).
    Stop,
    /// A full run now; it counts as the last sync, backfill and feeds.
    CheckNow,
    /// A run of `kind` for the series (the series page's buttons); it moves no job.
    Run { kind: Kind, series_ids: Vec<i64> },
}

/// Why a wait ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wake {
    Elapsed,
    Command(Command),
}

/// Waits for a timeout or a command.
pub trait Waiter {
    fn wait(&mut self, timeout: Duration) -> Wake;
}

/// The app's waiter: commands come over a channel; a closed channel is `Stop`.
pub struct ChannelWaiter(pub Receiver<Command>);

impl Waiter for ChannelWaiter {
    fn wait(&mut self, timeout: Duration) -> Wake {
        if timeout.is_zero() {
            return match self.0.try_recv() {
                Ok(c) => Wake::Command(c),
                Err(TryRecvError::Empty) => Wake::Elapsed,
                Err(TryRecvError::Disconnected) => Wake::Command(Command::Stop),
            };
        }
        match self.0.recv_timeout(timeout) {
            Ok(c) => Wake::Command(c),
            Err(RecvTimeoutError::Timeout) => Wake::Elapsed,
            Err(RecvTimeoutError::Disconnected) => Wake::Command(Command::Stop),
        }
    }
}

/// When each job is due next (absolute, since the epoch), shared with the UI thread. Empty
/// before `run` starts and while the scheduler is not ready.
#[derive(Clone, Debug, Default)]
pub struct NextRuns(Arc<Mutex<BTreeMap<Kind, Duration>>>);

impl NextRuns {
    /// A copy of the due times.
    #[must_use]
    pub fn get(&self) -> BTreeMap<Kind, Duration> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set(&self, m: BTreeMap<Kind, Duration>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = m;
    }
}

/// The intervals to use now (asked before every job and at least every `tune_every`).
pub type Tune<'r> = Box<dyn FnMut(&Connection) -> Schedule + 'r>;
/// Whether jobs may run (an app that is not set up runs nothing).
pub type Ready<'r> = Box<dyn FnMut(&Connection) -> bool + 'r>;
/// Called after every job and command.
pub type AfterRun<'r> = Box<dyn FnMut(Kind, &RunResult) + 'r>;

/// One scheduled kind of run (Go `job`).
struct Job {
    kind: Kind,
    every: Duration,
    /// Whether a full run (`Kind::Run`) does this job's work too.
    also_run: bool,
    due: Duration,
    /// The start of the last run of this job; `None` when unknown.
    last: Option<Duration>,
}

/// Whether `run` goes on.
enum Flow {
    Go,
    Stop,
}

/// Runs the jobs on their intervals, one at a time (Go `Scheduler`).
pub struct Scheduler<'r> {
    pub runner: &'r mut dyn Runner,
    pub schedule: Schedule,
    pub now: Now,
    pub tune: Option<Tune<'r>>,
    pub tune_every: Duration,
    pub ready: Option<Ready<'r>>,
    pub after_run: Option<AfterRun<'r>>,
    pub next: NextRuns,
}

impl<'r> Scheduler<'r> {
    #[must_use]
    pub fn new(runner: &'r mut dyn Runner, schedule: Schedule, now: Now) -> Self {
        Scheduler {
            runner,
            schedule,
            now,
            tune: None,
            tune_every: TUNE_EVERY,
            ready: None,
            after_run: None,
            next: NextRuns::default(),
        }
    }

    fn publish(&self, jobs: &[Job]) {
        self.next
            .set(jobs.iter().map(|j| (j.kind, j.due)).collect());
    }

    /// Applies the intervals of `tune`: a job is due its new interval after its last start.
    fn retune(&mut self, c: &Connection, jobs: &mut [Job]) {
        let Some(tune) = self.tune.as_mut() else {
            return;
        };
        let sc = tune(c);
        for j in jobs.iter_mut() {
            let every = sc.every(j.kind);
            if every.is_zero() || every == j.every {
                continue;
            }
            j.every = every;
            if let Some(last) = j.last {
                j.due = last + every;
            }
        }
        self.publish(jobs);
    }

    /// Runs the jobs until a `Stop` (or a closed channel), one at a time, in the order sync,
    /// backfill, feeds, track when several are due. A job is due its interval after its last
    /// start, also across restarts (from the runs history), except the feeds, which are due
    /// at start. Runs left unfinished by an earlier process are marked interrupted first.
    ///
    /// # Errors
    /// A store error while marking interrupted runs or reading the history.
    pub fn run(&mut self, st: &mut Store, waiter: &mut dyn Waiter) -> Result<(), store::Error> {
        let t = (self.now)();
        store::interrupt_runs(
            st.conn(),
            as_secs(t),
            "interrupted: the process ended during the run",
        )?;
        let mut jobs = Vec::with_capacity(4);
        for (kind, also_run) in [
            (Kind::Sync, true),
            (Kind::Backfill, true),
            (Kind::Feeds, true),
            (Kind::Track, false),
        ] {
            let mut j = Job {
                kind,
                every: self.schedule.every(kind),
                also_run,
                due: t,
                last: None,
            };
            if kind != Kind::Track {
                // Track runs are cheap, and quiet ones leave no history.
                let last = store::last_run_start(st.conn(), &[kind.as_str(), Kind::Run.as_str()])?;
                j.last = last.map(secs);
                if let Some(last) = j.last
                    && kind != Kind::Feeds
                    && last + j.every > t
                {
                    j.due = last + j.every;
                }
            }
            jobs.push(j);
        }
        self.publish(&jobs);

        let mut idle = false;
        loop {
            if let Some(ready) = self.ready.as_mut()
                && !ready(st.conn())
            {
                if !idle {
                    idle = true;
                    self.next.set(BTreeMap::new());
                }
                if let Flow::Stop = self.wait_for_setup(st, waiter, &mut jobs) {
                    return Ok(());
                }
                continue;
            }
            if idle {
                idle = false;
                self.publish(&jobs);
            }
            self.retune(st.conn(), &mut jobs);
            let mut i = 0;
            for (n, j) in jobs.iter().enumerate().skip(1) {
                if j.due < jobs[i].due {
                    i = n;
                }
            }
            if let Some(wait) = jobs[i].due.checked_sub((self.now)())
                && !wait.is_zero()
            {
                let capped = self.tune.is_some() && wait > self.tune_every;
                match waiter.wait(if capped { self.tune_every } else { wait }) {
                    Wake::Elapsed if capped => continue, // retune before running anything
                    Wake::Elapsed => {}
                    Wake::Command(Command::Stop) => return Ok(()),
                    Wake::Command(c) => {
                        if let Flow::Stop = self.command(st, waiter, &mut jobs, c) {
                            return Ok(());
                        }
                        continue;
                    }
                }
            }

            let kind = jobs[i].kind;
            let start = (self.now)();
            let res = self.runner.run(st, &options_for(kind));
            let end = (self.now)();
            jobs[i].last = Some(start);
            jobs[i].due = start + jobs[i].every;
            if matches!(kind, Kind::Feeds | Kind::Backfill) {
                push_track(&mut jobs, end);
            }
            self.publish(&jobs);
            if let Some(f) = self.after_run.as_mut() {
                f(kind, &res);
            }
            if let Flow::Stop = self.poll(st, waiter, &mut jobs) {
                return Ok(());
            }
            if kind == Kind::Sync {
                // Go logged these errors and went on.
                let _ = store::prune_runs(st.conn(), as_secs(end.saturating_sub(RUN_RETENTION)));
                let _ = store::prune_decisions(
                    st.conn(),
                    as_secs(end.saturating_sub(DECISION_RETENTION)),
                );
            }
        }
    }

    /// Runs the commands already waiting, until none is left or one is `Stop`.
    fn poll(&mut self, st: &mut Store, waiter: &mut dyn Waiter, jobs: &mut [Job]) -> Flow {
        loop {
            match waiter.wait(Duration::ZERO) {
                Wake::Elapsed => return Flow::Go,
                Wake::Command(Command::Stop) => return Flow::Stop,
                Wake::Command(c) => {
                    if let Flow::Stop = self.run_command(st, jobs, c) {
                        return Flow::Stop;
                    }
                }
            }
        }
    }

    /// Runs a command, then the commands waiting after it.
    fn command(
        &mut self,
        st: &mut Store,
        waiter: &mut dyn Waiter,
        jobs: &mut [Job],
        c: Command,
    ) -> Flow {
        if let Flow::Stop = self.run_command(st, jobs, c) {
            return Flow::Stop;
        }
        self.poll(st, waiter, jobs)
    }

    /// Waits while the app shows the setup: its library step may scan the folder it chose;
    /// every other command is dropped.
    fn wait_for_setup(
        &mut self,
        st: &mut Store,
        waiter: &mut dyn Waiter,
        jobs: &mut [Job],
    ) -> Flow {
        match waiter.wait(READY_EVERY) {
            Wake::Command(Command::Stop) => Flow::Stop,
            Wake::Command(
                c @ Command::Run {
                    kind: Kind::Scan, ..
                },
            ) => {
                let flow = self.run_command(st, jobs, c);
                // The run published the jobs; none is scheduled until setup is done.
                self.next.set(BTreeMap::new());
                flow
            }
            Wake::Command(_) | Wake::Elapsed => Flow::Go,
        }
    }

    /// Runs one command (not polling after it).
    fn run_command(&mut self, st: &mut Store, jobs: &mut [Job], c: Command) -> Flow {
        let (opts, check_now) = match c {
            Command::Stop => return Flow::Stop,
            Command::CheckNow => (options_for(Kind::Run), true),
            Command::Run { kind, series_ids } => (
                Options {
                    series_ids,
                    ..options_for(kind)
                },
                false,
            ),
        };
        let start = (self.now)();
        let res = self.runner.run(st, &opts);
        let end = (self.now)();
        if check_now {
            for j in jobs.iter_mut().filter(|j| j.also_run) {
                j.last = Some(start);
                j.due = start + j.every;
            }
            push_track(jobs, end);
        }
        self.publish(jobs);
        if let Some(f) = self.after_run.as_mut() {
            f(opts.kind, &res);
        }
        Flow::Go
    }
}

/// A run that tracked the downloads already moves the track job an interval after its end.
fn push_track(jobs: &mut [Job], end: Duration) {
    if let Some(t) = jobs.iter_mut().find(|j| j.kind == Kind::Track)
        && t.due < end + t.every
    {
        t.due = end + t.every;
        t.last = Some(end);
    }
}

/// Whole seconds since the epoch (floor).
fn as_secs(d: Duration) -> i64 {
    i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn read_gives_defaults_then_stored_settings() {
        let st = Store::open_in_memory().expect("store");
        assert_eq!(Schedule::read(st.conn()), Schedule::default());
        assert_eq!(Schedule::default().feeds, Duration::from_mins(15));
        store::set_setting(st.conn(), SETTING_SYNC, &json!(125), 0).expect("set");
        store::set_setting(st.conn(), SETTING_TRACK, &json!(0), 0).expect("set");
        store::set_setting(st.conn(), SETTING_FEEDS, &json!("x"), 0).expect("set");
        let s = Schedule::read(st.conn());
        assert_eq!(s.sync, Duration::from_secs(125));
        assert_eq!(s.track, Duration::from_mins(1), "not positive: default");
        assert_eq!(s.feeds, Duration::from_mins(15), "not an integer: default");
        assert_eq!(s.backfill, Duration::from_hours(6));
    }
}
