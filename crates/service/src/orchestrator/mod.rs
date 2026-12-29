//! The orchestrator: one run's pipeline, its result, the scheduler and the notification events,
//! ported from mimamori v0.1.0 `internal/orchestrator`.
//!
//! A run (`Orchestrator::run`, Go's `Run` and `runner.run`) goes through the steps its
//! `Options` select, in Go's order: sync, catalog, scan, track, wanted, plan, dispatch. A
//! step either must succeed (its error ends the run, `failed`) or degrades (`degraded`, the
//! run goes on with the stored data). Every run but a quiet tracking pass is recorded in
//! `runs`. Everything is synchronous: the scheduler thread owns the orchestrator, so runs never
//! overlap (no `ErrBusy`); the engine is always there (no dry run, no client-less ask mode).

pub mod deliver;
pub mod followed;
pub mod inferlock;
pub mod notify;
pub mod result;
pub mod schedule;
pub mod scheduler;

use std::fmt::{Display, Write as _};
use std::sync::Arc;
use std::time::Instant;

use mimamori_core::gates;
use mimamori_core::library::FileStatus;
use mimamori_core::recognition;
use mimamori_core::relations;
use mimamori_core::rules::Preferences;

pub use result::{
    Kind, RunResult, STATUS_DEGRADED, STATUS_FAILED, STATUS_OK, STATUS_SKIPPED, Stats, Step,
};
pub use schedule::ScheduleSource;

use crate::anilist::Now;
use crate::diskguard;
use crate::dispatch::{self, Action, Dispatcher, LibraryRescan};
use crate::engine::{self, TorrentEngine};
use crate::follow;
use crate::layout;
use crate::ledger;
use crate::library;
use crate::listsync;
use crate::planner::{self, Planner, Request};
use crate::recognition::Editor;
use crate::source::Source;
use crate::store::{self, Store};
use crate::wanted;

/// The most entries one scan adds library-only (Go `maxLibraryAdds`).
pub const MAX_LIBRARY_ADDS: usize = 5;

/// The error of a series run without series (Go `ErrNoSeries`).
const ERR_NO_SERIES: &str = "orchestrator: a series run needs the series to search";

/// What a run does right after a successful list sync (the library-only adds and the
/// follow-ups of a sync); returns the warnings worth recording.
pub trait SyncHooks {
    fn after_sync(&self, st: &mut Store, now: i64) -> Vec<String>;
}

/// The steps of a run (Go `Options` without `DryRun` and `Progress`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Go's flag set
pub struct Options {
    pub kind: Kind,
    /// Sync the list first.
    pub sync: bool,
    /// Scan the library; `full_scan` identifies every file again.
    pub scan: bool,
    pub full_scan: bool,
    /// Poll the torrent engine.
    pub track: bool,
    /// Work out the wanted episodes, plan and dispatch.
    pub search: bool,
    pub mode: planner::Mode,
    pub force_feeds: bool,
    pub ignore_backoff: bool,
    /// Store the planner's backoff and feed poll time.
    pub save_state: bool,
    /// Plan without any engine call: no lister for the wanted step, track and dispatch
    /// skipped (the e2e scenarios' dry runs).
    pub plan_only: bool,
    /// The series a `Series` run searches (required there) and the series whose folders a
    /// `Scan` run scans instead of the whole library; other kinds ignore it.
    pub series_ids: Vec<i64>,
}

/// The steps of a run kind (Go `OptionsFor`).
#[must_use]
pub fn options_for(k: Kind) -> Options {
    let base = Options {
        kind: k,
        sync: false,
        scan: false,
        full_scan: false,
        track: false,
        search: false,
        mode: planner::Mode::All,
        force_feeds: false,
        ignore_backoff: false,
        save_state: false,
        plan_only: false,
        series_ids: Vec::new(),
    };
    match k {
        Kind::Run => Options {
            sync: true,
            scan: true,
            track: true,
            search: true,
            force_feeds: true,
            save_state: true,
            ..base
        },
        Kind::Sync => Options { sync: true, ..base },
        // The scheduler keeps the feed interval, so the planner's own stamp check is bypassed.
        Kind::Feeds => Options {
            scan: true,
            track: true,
            search: true,
            mode: planner::Mode::Feeds,
            force_feeds: true,
            save_state: true,
            ..base
        },
        Kind::Backfill => Options {
            scan: true,
            track: true,
            search: true,
            mode: planner::Mode::Backfill,
            save_state: true,
            ..base
        },
        Kind::Track => Options {
            track: true,
            ..base
        },
        Kind::Scan => Options { scan: true, ..base },
        // Asked for now: the series is searched even when it is backed off.
        Kind::Series => Options {
            scan: true,
            track: true,
            search: true,
            mode: planner::Mode::Backfill,
            ignore_backoff: true,
            save_state: true,
            ..base
        },
    }
}

/// The collaborators of an orchestrator (Go `Deps`).
pub struct Deps<'a> {
    pub engine: &'a dyn TorrentEngine,
    /// Searched by the planner; `None` fails the plan step.
    pub source: Option<&'a dyn Source>,
    /// The sources whose latest feed the planner polls first.
    pub airing: Vec<&'a dyn Source>,
    pub schedule: Option<&'a dyn ScheduleSource>,
    /// `None`: the sync step degrades and the stored catalog is used.
    pub list: Option<&'a listsync::Syncer<'a>>,
    pub follow: Option<&'a follow::Service<'a>>,
    pub hooks: Option<&'a dyn SyncHooks>,
    /// Episode redirects for recognition; `None` disables them.
    pub relations: Option<Arc<relations::Table>>,
    pub preferences: Preferences,
    /// The base gates (the stored global overrides apply on top).
    pub gates: gates::Config,
    pub planner: planner::Options,
    pub free: diskguard::Free,
    pub now: Now,
}

/// Runs the pipeline. It keeps the recognition engine between runs; the catalog step reloads
/// it from the store, so edits made meanwhile are picked up.
pub struct Orchestrator<'a> {
    deps: Deps<'a>,
    eng: Option<recognition::Engine>,
}

impl<'a> Orchestrator<'a> {
    #[must_use]
    pub fn new(deps: Deps<'a>) -> Orchestrator<'a> {
        Orchestrator { deps, eng: None }
    }

    /// Runs the steps `opts` selects and records the run (Go `Run`). The result is always
    /// returned, with the error that ended the run early in `error`. A quiet track run (no
    /// error, nothing eventful) is not recorded: its `run_id` is 0.
    pub fn run(&mut self, st: &mut Store, opts: &Options) -> RunResult {
        let mut res = RunResult {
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
        };
        if opts.kind == Kind::Series && opts.series_ids.is_empty() {
            res.error = Some(ERR_NO_SERIES.to_owned());
            return res;
        }
        let now = secs(&self.deps.now);
        res.started = now;
        // Settings change while the app runs: every run reads them again.
        let dopts = match dispatch::Options::read(st.conn(), self.deps.now.clone()) {
            Ok(o) => o,
            Err(e) => {
                res.stats.errors.push(format!("settings: {e}"));
                dispatch::Options {
                    queue: true,
                    approval_expiry: dispatch::DEFAULT_APPROVAL_EXPIRY,
                    stall_timeout: dispatch::DEFAULT_STALL_TIMEOUT,
                    folder_template: dispatch::DEFAULT_FOLDER_TEMPLATE.to_owned(),
                    now: self.deps.now.clone(),
                }
            }
        };
        res.queue = dopts.queue;
        // Tracking runs every minute; it only leaves a row when something happened.
        let quiet = opts.kind == Kind::Track;
        if !quiet {
            match store::start_run(st.conn(), opts.kind.as_str(), now) {
                Ok(id) => res.run_id = id,
                Err(e) => {
                    res.error = Some(e.to_string());
                    return res;
                }
            }
        }
        let mut r = Runner {
            deps: &self.deps,
            eng: &mut self.eng,
            st,
            opts,
            dopts,
            now,
            res,
            rules: None,
            scanned: false,
            warnings: Vec::new(),
            problems: Vec::new(),
            unknown: Vec::new(),
            crossing: None,
        };
        let err = r.steps().err();
        let (evs, _warnings) = notify::events(
            r.st.conn(),
            &r.res,
            &r.problems,
            &r.unknown,
            r.crossing.as_ref(),
            &self.deps.gates,
            now,
        );
        let mut res = r.res;
        res.events = evs;
        res.finished = secs(&self.deps.now);
        res.error = err;
        if quiet && res.error.is_none() && !res.eventful() {
            return res;
        }
        if quiet {
            match store::start_run(st.conn(), opts.kind.as_str(), res.started) {
                Ok(id) => res.run_id = id,
                Err(e) => {
                    join_error(&mut res.error, &e);
                    return res;
                }
            }
        }
        let stats = match serde_json::to_string(&res.stats) {
            Ok(s) => s,
            Err(e) => {
                join_error(&mut res.error, &format!("stats: {e}"));
                "{}".to_owned()
            }
        };
        let msg = res.error.clone().unwrap_or_default();
        if let Err(e) = store::finish_run(st.conn(), res.run_id, res.finished, &stats, &msg) {
            join_error(&mut res.error, &e);
        }
        res
    }
}

/// Appends `e` to the run's error as Go's `errors.Join` does (one per line).
fn join_error(err: &mut Option<String>, e: &dyn Display) {
    *err = Some(match err.take() {
        Some(prev) => format!("{prev}\n{e}"),
        None => e.to_string(),
    });
}

/// The clock in whole Unix seconds.
fn secs(now: &Now) -> i64 {
    i64::try_from(now().as_secs()).unwrap_or(i64::MAX)
}

fn count(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A failed step: its error and the summary it still reports.
struct Fail {
    summary: String,
    error: String,
}

impl Fail {
    fn with(summary: &str, e: impl Display) -> Fail {
        Fail {
            summary: summary.to_owned(),
            error: e.to_string(),
        }
    }
}

impl<E: Display> From<E> for Fail {
    fn from(e: E) -> Fail {
        Fail::with("", e)
    }
}

type Outcome = Result<String, Fail>;

/// The state of one run (Go `runner`).
struct Runner<'r, 'a> {
    deps: &'r Deps<'a>,
    eng: &'r mut Option<recognition::Engine>,
    st: &'r mut Store,
    opts: &'r Options,
    dopts: dispatch::Options,
    now: i64,
    res: RunResult,
    /// The rules engine the catalog step loaded.
    rules: Option<mimamori_core::rules::Engine>,
    /// Set when the scan step completed.
    scanned: bool,
    /// What Go logs; dropped at the end of the run until step 10 adds a log sink.
    warnings: Vec<String>,
    /// The library problems the last scan left (P9d's notify events take them).
    problems: Vec<library::Problem>,
    /// The paths of the files the last full scan could not place (for a notification).
    unknown: Vec<String>,
    /// The disk-space crossing the dispatch step observed (for a notification).
    crossing: Option<diskguard::Crossing>,
}

impl Runner<'_, '_> {
    /// The pipeline (Go `steps`); the error ends the run.
    fn steps(&mut self) -> Result<(), String> {
        if self.opts.sync {
            self.degrade("sync", Self::sync);
        }
        let mut scan = self.opts.scan || self.res.sync.as_ref().is_some_and(|s| s.added > 0);
        if scan || self.opts.search {
            self.must("catalog", Self::catalog)?;
        }
        if !scan && self.opts.search {
            // Never work out what is wanted from an inventory that predates the catalog: every
            // episode of a series the last scan could not place would look missing.
            let (_, stale) = library::scan_stale(self.st.conn())
                .map_err(|e| format!("library scan state: {e}"))?;
            scan = stale;
        }
        if scan {
            self.degrade("scan", Self::scan);
            if !self.scanned
                && self.opts.search
                && matches!(library::scan_stale(self.st.conn()), Ok((_, true)))
            {
                return Err(
                    "scan: the library scan failed and the stored inventory predates \
                            the catalog; refusing to work out the wanted episodes from it"
                        .to_owned(),
                );
            }
        }
        if self.opts.track {
            if self.opts.plan_only {
                self.skip("track", "plan only: the torrent engine is not contacted");
            } else {
                if self.eng.is_none() {
                    // A tracking-only run rescans finished series.
                    self.must("catalog", Self::catalog)?;
                }
                self.degrade("track", Self::track);
            }
        }
        if !self.opts.search {
            return Ok(());
        }
        let mut want = Vec::new();
        self.must("wanted", |r| {
            want = r.wanted()?;
            Ok(r.wanted_summary())
        })?;
        if !self.opts.plan_only && self.deps.schedule.is_some() {
            self.degrade("schedule", |r| {
                let eng = r.eng.as_ref();
                schedule::bind_schedule(r.st, r.deps.schedule, eng, &r.deps.gates, r.now)
                    .map_err(Fail::from)
            });
        }
        self.must("plan", |r| r.plan(std::mem::take(&mut want)))?;
        if self.opts.plan_only {
            self.skip("dispatch", "plan only: the torrent engine is not contacted");
            return Ok(());
        }
        self.must("dispatch", Self::dispatch)
    }

    /// A step the rest of the run depends on; its error ends the run.
    fn must(&mut self, name: &str, f: impl FnOnce(&mut Self) -> Outcome) -> Result<(), String> {
        self.step(name, true, f)
    }

    /// A step whose failure leaves the stored data in place; the run goes on.
    fn degrade(&mut self, name: &str, f: impl FnOnce(&mut Self) -> Outcome) {
        let _ = self.step(name, false, f);
    }

    /// Runs `f` as the named step and records it (Go `step`).
    fn step(
        &mut self,
        name: &str,
        fatal: bool,
        f: impl FnOnce(&mut Self) -> Outcome,
    ) -> Result<(), String> {
        let start = Instant::now();
        let out = f(self);
        let millis = i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX);
        let mut s = Step {
            name: name.to_owned(),
            status: STATUS_OK.to_owned(),
            summary: String::new(),
            error: String::new(),
            millis,
        };
        let mut err = None;
        match out {
            Ok(summary) => s.summary = summary,
            Err(fail) => {
                s.summary = fail.summary;
                let status = if fatal {
                    STATUS_FAILED
                } else {
                    STATUS_DEGRADED
                };
                status.clone_into(&mut s.status);
                if fatal {
                    err = Some(format!("{name}: {}", fail.error));
                }
                s.error = fail.error;
            }
        }
        self.res.stats.steps.push(s);
        err.map_or(Ok(()), Err)
    }

    fn skip(&mut self, name: &str, why: &str) {
        self.res.stats.steps.push(Step {
            name: name.to_owned(),
            status: STATUS_SKIPPED.to_owned(),
            summary: why.to_owned(),
            error: String::new(),
            millis: 0,
        });
    }

    /// Syncs the list into the catalog (Go `sync`, without archive, covers and watch sync).
    fn sync(&mut self) -> Outcome {
        let Some(list) = self.deps.list else {
            return Err("no list configured; using the stored catalog".into());
        };
        let sr = list
            .sync(self.st, self.now)
            .map_err(|e| Fail::with("using the stored catalog", e))?;
        if let Some(h) = self.deps.hooks {
            let w = h.after_sync(self.st, self.now);
            self.warnings.extend(w);
        }
        let s = &mut self.res.stats;
        s.series_added = count(sr.added);
        s.series_updated = count(sr.updated);
        s.series_unmonitored = count(sr.unmonitored);
        if let Err(e) = layout::derive(self.st.conn()) {
            s.errors.push(format!("show mapping: {e}"));
        }
        let sum = sr.to_string();
        self.res.sync = Some(sr);
        Ok(sum)
    }

    /// (Re)loads the recognition engine and the rules (Go `catalog`).
    fn catalog(&mut self) -> Outcome {
        let relations = self.deps.relations.clone();
        let eng = self.eng.get_or_insert_with(|| {
            recognition::Engine::new(
                recognition::Options {
                    relations,
                    ..recognition::Options::default()
                },
                &[],
            )
        });
        Editor {
            store: self.st,
            engine: Some(eng),
        }
        .reload()?;
        // As Go's services seed, from the config's preferences (as the manual search does).
        crate::rules::seed_from_config(self.st, &self.deps.preferences, self.now)?;
        self.rules = Some(crate::rules::load(self.st.conn(), &self.deps.preferences)?);
        let (series, monitored): (i64, i64) = self
            .st
            .conn()
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(monitored), 0) FROM series",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(store::Error::from)?;
        Ok(format!("{series} series ({monitored} monitored)"))
    }

    /// Scans the library (Go `scan`). A root that fails is a problem of the run; the scan
    /// fails only when every root failed.
    fn scan(&mut self) -> Outcome {
        if self.opts.kind == Kind::Scan && !self.opts.series_ids.is_empty() {
            return self.scan_series();
        }
        let mut rep = self.scan_once(false)?;
        self.scanned = true;
        let mut extra = String::new();
        let ids = library_candidates(&rep.files);
        if let (false, Some(follow)) = (ids.is_empty(), self.deps.follow) {
            let titles = self.add_library(follow, &ids);
            if !titles.is_empty() {
                extra = format!(
                    ", added {} library-only series ({})",
                    titles.len(),
                    titles.join(", ")
                );
                self.catalog()
                    .map_err(|f| Fail::with("using the stored inventory", f.error))?;
                self.res.stats.ledger_changes += count(rep.ledger.len());
                // Once, never in a loop.
                rep = self.scan_once(true)?;
            }
        }
        if let Some(rules) = self.rules.as_mut() {
            let w = inferlock::infer_group_locks(self.st, rules, self.now);
            self.warnings.extend(w);
        }
        self.unknown = rep
            .files
            .iter()
            .filter(|f| f.status == FileStatus::Unknown)
            .map(|f| f.path.clone())
            .collect();
        let s = &mut self.res.stats;
        s.ledger_changes += count(rep.ledger.len());
        s.files_scanned = count(rep.files.len());
        s.files_present = count(files_with(&rep, FileStatus::Present));
        s.files_unknown = count(files_with(&rep, FileStatus::Unknown));
        let unmapped = rep.folders.iter().filter(|f| f.series_id.is_none()).count();
        let mut sum = format!(
            "{} files, {} present, {} unknown, {unmapped} unmapped folders",
            s.files_scanned, s.files_present, s.files_unknown
        );
        if !rep.attention.is_empty() {
            let _ = write!(sum, ", {} series need attention", rep.attention.len());
        }
        Ok(sum + &extra)
    }

    /// One library scan; the stored problems are read also when it fails.
    fn scan_once(&mut self, full: bool) -> Result<library::Report, Fail> {
        let Some(eng) = self.eng.as_mut() else {
            return Err("no recognition engine".into());
        };
        let out = library::scan(
            self.st,
            eng,
            &library::Options::default(),
            full || self.opts.full_scan,
            self.now,
        );
        self.library_problems();
        out.map_err(|e| Fail::with("using the stored inventory", e))
    }

    /// Adds each entry library-only; the titles of the newly added. A failure is a warning.
    fn add_library(&mut self, follow: &follow::Service<'_>, ids: &[i64]) -> Vec<String> {
        let mut titles = Vec::new();
        for &id in ids {
            match follow.add_library(self.st, id, self.now) {
                Ok(a) if a.added => titles.push(if a.series_title.is_empty() {
                    format!("AniList {id}")
                } else {
                    a.series_title
                }),
                Ok(_) => {}
                Err(e) => self.warnings.push(format!(
                    "library scan: adding a library-only series failed: anilist_id {id}: {e}"
                )),
            }
        }
        titles
    }

    /// Scans only the folders of the run's series (Go `scanSeries`).
    fn scan_series(&mut self) -> Outcome {
        for &id in &self.opts.series_ids {
            let Some(eng) = self.eng.as_mut() else {
                return Err("no recognition engine".into());
            };
            let out = library::scan_series(
                self.st,
                eng,
                &library::Options::default(),
                id,
                self.opts.full_scan,
                self.now,
            );
            let rep = match out {
                Ok(rep) => rep,
                Err(e) => {
                    self.library_problems();
                    return Err(Fail::with("using the stored inventory", e));
                }
            };
            let s = &mut self.res.stats;
            s.ledger_changes += count(rep.ledger.len());
            s.files_scanned += count(rep.files.len());
            s.files_present += count(files_with(&rep, FileStatus::Present));
            s.files_unknown += count(files_with(&rep, FileStatus::Unknown));
        }
        self.library_problems();
        if let Some(rules) = self.rules.as_mut() {
            let w = inferlock::infer_group_locks(self.st, rules, self.now);
            self.warnings.extend(w);
        }
        let s = &self.res.stats;
        Ok(format!(
            "{} files, {} present, {} unknown",
            s.files_scanned, s.files_present, s.files_unknown
        ))
    }

    /// Reads the problems the scan recorded into the run's stats (Go `libraryProblems`).
    fn library_problems(&mut self) {
        let s = &mut self.res.stats;
        match library::load_problems(self.st.conn()) {
            Ok(ps) => {
                // A rescan reads the problems again: replace what an earlier read added.
                let old: Vec<String> = self
                    .problems
                    .iter()
                    .map(|p| format!("library: {}", p.message))
                    .collect();
                s.errors.retain(|e| !old.contains(e));
                s.library_problems = count(ps.len());
                s.errors
                    .extend(ps.iter().map(|p| format!("library: {}", p.message)));
                self.problems = ps;
            }
            Err(e) => s.errors.push(format!("library problems: {e}")),
        }
    }

    /// Brings the downloads in line with the engine (Go `track`).
    fn track(&mut self) -> Outcome {
        let Some(eng) = self.eng.as_mut() else {
            return Err("no recognition engine".into());
        };
        let d = Dispatcher {
            engine: self.deps.engine,
            guard: None,
            opts: self.dopts.clone(),
        };
        let mut rescan = LibraryRescan {
            engine: eng,
            options: library::Options::default(),
            now: self.now,
        };
        // `track` holds `dispatch::LOCK` itself.
        let rep = d.track(self.st, Some(&mut rescan))?;
        let s = &mut self.res.stats;
        s.ledger_changes += count(rep.ledger.len());
        s.track_adopted = count(rep.adopted.len());
        s.completed = count(rep.completed.len());
        s.stalled = count(rep.stalled.len());
        s.failed = count(rep.failed.len());
        s.vanished = count(rep.vanished.len());
        s.errors
            .extend(rep.errors.iter().map(|e| format!("track: {e}")));
        let sum = format!(
            "{} completed, {} stalled and removed, {} failed, {} vanished, {} adopted",
            s.completed, s.stalled, s.failed, s.vanished, s.track_adopted
        );
        self.res.track = Some(rep);
        Ok(sum)
    }

    /// The series with wanted, held or attention episodes (Go `wanted`). The episode ledger
    /// is reconciled first and expired approvals are dropped.
    fn wanted(&mut self) -> Result<Vec<mimamori_core::wanted::Report>, Fail> {
        let n = store::expire_approvals(self.st.conn(), self.now)
            .map_err(|e| format!("approval queue: {e}"))?;
        self.res.stats.approvals_expired = count(n);
        let ts =
            ledger::reconcile(self.st, self.now).map_err(|e| format!("episode ledger: {e}"))?;
        self.res.stats.ledger_changes += count(ts.len());
        let lister = engine::Lister(self.deps.engine);
        let client: Option<&dyn crate::client::TorrentLister> = if self.opts.plan_only {
            None
        } else {
            Some(&lister)
        };
        let calc = wanted::Calculator::new(
            wanted::global_gates(self.st.conn(), &self.deps.gates)?,
            client,
        );
        let all = calc.all(self.st.conn(), self.now)?;
        let s = &mut self.res.stats;
        let mut out = Vec::new();
        for w in all {
            if self.opts.kind == Kind::Series && !self.opts.series_ids.contains(&w.series_id) {
                continue; // a search for chosen series plans and counts only those
            }
            if !w.attention.is_empty() {
                s.series_attention += 1;
            }
            let held = w.gated().len();
            s.episodes_held += count(held);
            if !w.wanted.is_empty() {
                s.series_wanted += 1;
                s.episodes_wanted += count(w.wanted.len());
            }
            if !w.wanted.is_empty() || !w.attention.is_empty() || held > 0 {
                out.push(w); // the planner reports the ones that need attention or are held
            }
        }
        Ok(out)
    }

    /// Go `wantedSummary`; the in-flight note only when the engine was not listed.
    fn wanted_summary(&self) -> String {
        let s = &self.res.stats;
        let mut sum = format!(
            "{} episodes of {} series",
            s.episodes_wanted, s.series_wanted
        );
        if s.episodes_held > 0 {
            let _ = write!(sum, ", {} held back by gates", s.episodes_held);
        }
        if s.series_attention > 0 {
            let _ = write!(
                sum,
                ", {} series need attention and are not planned",
                s.series_attention
            );
        }
        if self.opts.plan_only {
            sum += " (episodes already downloading not counted; plan only)";
        }
        sum
    }

    /// Plans the searches and picks (Go `plan`).
    fn plan(&mut self, want: Vec<mimamori_core::wanted::Report>) -> Outcome {
        let Some(src) = self.deps.source else {
            return Err("no release source configured".into());
        };
        let (Some(eng), Some(rules)) = (self.eng.as_ref(), self.rules.as_ref()) else {
            return Err("the catalog is not loaded".into());
        };
        let c = self.st.conn();
        let mut popts = self.deps.planner.clone();
        popts.now = self.deps.now.clone();
        popts.run_caps = wanted::global_gates(c, &self.deps.gates)?.run_caps;
        let pl = Planner::new(src, self.deps.airing.clone(), eng, rules, popts);
        let plan = pl.plan(
            c,
            &Request {
                wanted: want,
                mode: self.opts.mode,
                force_feeds: self.opts.force_feeds,
                ignore_backoff: self.opts.ignore_backoff,
            },
        )?;
        let s = &mut self.res.stats;
        s.queries = count(plan.queries.len());
        s.releases_seen = count(plan.queries.iter().map(|q| q.results).sum());
        s.candidates = count(plan.decisions(0).len());
        s.picks = count(plan.picks.len());
        s.unresolved = count(plan.unresolved.len());
        s.picks_capped = count(
            plan.held
                .iter()
                .filter(|h| h.gate == gates::Name::RunCaps)
                .count(),
        );
        s.errors
            .extend(plan.errors.iter().map(|e| format!("plan: {e}")));
        let mut sum = format!(
            "{} picks, {} series unresolved, {} of {} queries, {} releases seen, {} candidates",
            s.picks, s.unresolved, s.queries, plan.budget, s.releases_seen, s.candidates
        );
        if s.picks_capped > 0 {
            let _ = write!(sum, ", {} picks held back by the run caps", s.picks_capped);
        }
        let saved = if self.opts.save_state {
            pl.save(c, &plan)
        } else {
            Ok(())
        };
        self.res.plan = Some(plan);
        saved?;
        Ok(sum)
    }

    /// Hands the picks to the engine or the ask list (Go `dispatch`).
    fn dispatch(&mut self) -> Outcome {
        let Some(plan) = self.res.plan.as_ref() else {
            return Err("no plan".into());
        };
        let guard = diskguard::Guard::load(self.st.conn(), self.deps.free.clone())
            .map_err(|e| format!("free space guard: {e}"))?;
        // The guard announces a crossing once; a failed measurement is only noted (dispatch
        // decides with the guard's status).
        match guard.observe(self.st.conn(), self.now) {
            Ok((_, crossing)) => self.crossing = crossing,
            Err(e) => self.res.stats.errors.push(format!("free space guard: {e}")),
        }
        let d = Dispatcher {
            engine: self.deps.engine,
            guard: Some(&guard),
            opts: self.dopts.clone(),
        };
        // `dispatch` holds `dispatch::LOCK` itself.
        let rep = d.dispatch(self.st, self.res.run_id, plan)?;
        let s = &mut self.res.stats;
        s.ledger_changes += count(rep.ledger.len());
        s.added = count(rep.count(Action::Added));
        s.adopted = count(rep.count(Action::Adopted));
        s.dispatch_failed = count(rep.count(Action::Failed));
        s.queued = count(rep.count(Action::Queued));
        s.errors.extend(rep.entries.iter().filter_map(|e| {
            e.err
                .as_ref()
                .map(|err| format!("dispatch {}: {err}", e.title))
        }));
        let skipped = rep.count(Action::Skipped);
        let paused = rep.paused.clone();
        self.res.dispatch = Some(rep);
        if !paused.is_empty() {
            return Ok(format!("paused, nothing added or queued: {paused}"));
        }
        if self.dopts.queue {
            let pending = store::count_pending_approvals(self.st.conn())?;
            let s = &mut self.res.stats;
            s.approvals_pending = count(pending);
            return Ok(format!(
                "approve mode: {} queued for approval, {pending} pending in all, {skipped} \
                 already tracked, {} failed",
                s.queued, s.dispatch_failed
            ));
        }
        let s = &self.res.stats;
        Ok(format!(
            "{} added, {} adopted, {skipped} already tracked, {} failed",
            s.added, s.adopted, s.dispatch_failed
        ))
    }
}

/// How many of the report's files have the status (Go `Report.Present`, `Unknown`).
fn files_with(rep: &library::Report, status: FileStatus) -> usize {
    rep.files.iter().filter(|f| f.status == status).count()
}

/// The `AniList` IDs of the entries outside the catalog (a negative suggestion) that unknown
/// files in a mapped folder point at: distinct, sorted, at most `MAX_LIBRARY_ADDS` (Go
/// `libraryCandidates`).
fn library_candidates(files: &[mimamori_core::library::LocalFile]) -> Vec<i64> {
    let mut ids: Vec<i64> = files
        .iter()
        .filter(|f| f.status == FileStatus::Unknown && f.folder_series_id.is_some())
        .filter_map(|f| f.suggestion.filter(|&s| s < 0).map(|s| -s))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids.truncate(MAX_LIBRARY_ADDS);
    ids
}
