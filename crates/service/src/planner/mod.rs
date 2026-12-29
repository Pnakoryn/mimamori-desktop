//! One planning pass (#95, step 8), ported from mimamori v0.1.0 `internal/planner`
//! `planner.go` and the store-backed `searchTitles` of `titles.go`
//! (`docs/decisions/2026-12-18-95-planner-pass.md`).
//!
//! A pass loads the wanted reports, adds the recently seen releases of the series with
//! wanted episodes, polls the airing, uploader and category feeds when they are due, and picks
//! the releases that cover the wanted episodes. Backfill then searches the series still
//! uncovered by their titles, within the query budget and the backoff of `search_state`.
//!
//! Left out on purpose (#95): the fallback source, indexers, quality upgrades and
//! replacements. Without them every source ranks the same and the primary is the only one a
//! query goes to.

pub mod manual;
mod run;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use mimamori_core::gates::{self, RunCapsGate};
use mimamori_core::layout::display_title;
use mimamori_core::planner::info_json;
use mimamori_core::recognition::{self, Match};
use mimamori_core::release::Info;
use mimamori_core::rules::{self, Verdict};
use mimamori_core::wanted::Report;
use rusqlite::Connection;

use crate::anilist::Now;
use crate::source::{self, Source};
use crate::store::{self, ReleaseMatch, SearchState, SeriesRow};

pub use mimamori_core::planner::GaveUp;

/// The `kv_cache` key holding the Unix time of the last feed poll.
pub const FEED_STAMP_KEY: &str = "planner:feeds_polled_at";
/// Seconds between feed polls.
pub const DEFAULT_FEED_INTERVAL: i64 = 900;
/// The nyaa category of every query.
pub const DEFAULT_CATEGORY: &str = "1_2";
/// The source requests of one pass.
pub const DEFAULT_QUERY_BUDGET: usize = 20;
/// The backfill queries for one series in one pass.
pub const DEFAULT_QUERIES_PER_SERIES: usize = 4;
/// The share of the wanted episodes a preferred batch must cover.
pub const DEFAULT_BATCH_MIN_COVERAGE: f64 = 0.7;
/// Seconds of backoff after the first fruitless search.
pub const DEFAULT_BACKOFF_BASE: i64 = 6 * 3600;
/// The longest backoff, seconds.
pub const DEFAULT_BACKOFF_MAX: i64 = 72 * 3600;
/// How many items nyaa's RSS returns at most; an answer that long was probably cut off.
pub const DEFAULT_RESULT_CAP: usize = 75;
/// Seconds a release seen before stays a candidate without being seen again.
pub const DEFAULT_KNOWN_AGE: i64 = 72 * 3600;
/// The query texts a manual search sends to each source.
pub const DEFAULT_MANUAL_QUERIES: usize = 6;

/// The planner's options; times are seconds. `Planner::new` replaces zero or invalid values
/// with the defaults, as Go's `defaults()` does.
#[derive(Clone)]
pub struct Options {
    pub feed_interval: i64,
    /// The category of every query (nyaa `c=`).
    pub category: String,
    /// The filter of every query (nyaa `f=`).
    pub filter: i64,
    pub query_budget: usize,
    pub queries_per_series: usize,
    pub batch_min_coverage: f64,
    /// The worst group rank a preferred batch may come from; 0 for any listed group.
    pub batch_max_group_rank: u32,
    pub backoff_base: i64,
    pub backoff_max: i64,
    /// The longest answer a source gives; a full answer counts as cut off.
    pub result_cap: usize,
    pub known_age: i64,
    pub manual_queries: usize,
    pub run_caps: RunCapsGate,
    pub now: Now,
}

impl Default for Options {
    /// The desktop's defaults (#95): the `DEFAULT_*` values, filter 0, any group rank, run
    /// caps off and the system clock.
    fn default() -> Options {
        Options {
            feed_interval: DEFAULT_FEED_INTERVAL,
            category: DEFAULT_CATEGORY.to_owned(),
            filter: 0,
            query_budget: DEFAULT_QUERY_BUDGET,
            queries_per_series: DEFAULT_QUERIES_PER_SERIES,
            batch_min_coverage: DEFAULT_BATCH_MIN_COVERAGE,
            batch_max_group_rank: 0,
            backoff_base: DEFAULT_BACKOFF_BASE,
            backoff_max: DEFAULT_BACKOFF_MAX,
            result_cap: DEFAULT_RESULT_CAP,
            known_age: DEFAULT_KNOWN_AGE,
            manual_queries: DEFAULT_MANUAL_QUERIES,
            run_caps: RunCapsGate {
                enabled: false,
                per_run: 0,
                per_day: 0,
            },
            now: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
            }),
        }
    }
}

impl Options {
    /// Go's `Options.defaults`.
    fn defaults(&mut self) {
        if self.feed_interval <= 0 {
            self.feed_interval = DEFAULT_FEED_INTERVAL;
        }
        if self.category.is_empty() {
            DEFAULT_CATEGORY.clone_into(&mut self.category);
        }
        if self.query_budget == 0 {
            self.query_budget = DEFAULT_QUERY_BUDGET;
        }
        if self.queries_per_series == 0 {
            self.queries_per_series = DEFAULT_QUERIES_PER_SERIES;
        }
        if self.batch_min_coverage <= 0.0 || self.batch_min_coverage > 1.0 {
            self.batch_min_coverage = DEFAULT_BATCH_MIN_COVERAGE;
        }
        if self.backoff_base <= 0 {
            self.backoff_base = DEFAULT_BACKOFF_BASE;
        }
        if self.backoff_max < self.backoff_base {
            self.backoff_max = DEFAULT_BACKOFF_MAX.max(self.backoff_base);
        }
        if self.result_cap == 0 {
            self.result_cap = DEFAULT_RESULT_CAP;
        }
        if self.known_age <= 0 {
            self.known_age = DEFAULT_KNOWN_AGE;
        }
        if self.manual_queries == 0 {
            self.manual_queries = DEFAULT_MANUAL_QUERIES;
        }
    }
}

/// The stages of a pass (Go's `ModeAll` 0 or 3, `ModeFeeds` 1, `ModeBackfill` 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    All,
    Feeds,
    Backfill,
}

impl Mode {
    fn feeds(self) -> bool {
        matches!(self, Mode::All | Mode::Feeds)
    }

    fn backfill(self) -> bool {
        matches!(self, Mode::All | Mode::Backfill)
    }
}

/// One planning pass.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// The wanted reports; series without wanted episodes are ignored, and series that need
    /// attention are reported in `Plan::attention`.
    pub wanted: Vec<Report>,
    pub mode: Mode,
    /// Poll the feeds even when the feed interval has not passed since the last poll.
    pub force_feeds: bool,
    /// Search backed-off series too.
    pub ignore_backoff: bool,
}

/// Why a query was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// The latest feed of an airing source.
    Airing,
    /// An uploader feed.
    Feed,
    /// The category feed.
    Category,
    /// A targeted search for one series.
    Backfill,
    /// A search the user started.
    Manual,
}

impl Purpose {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Purpose::Airing => "airing",
            Purpose::Feed => "feed",
            Purpose::Category => "category",
            Purpose::Backfill => "backfill",
            Purpose::Manual => "manual",
        }
    }
}

impl fmt::Display for Purpose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One request sent to a source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryLog {
    pub purpose: Purpose,
    /// Backfill only.
    pub series_id: i64,
    pub query: source::Query,
    pub source: String,
    pub fallback: bool,
    pub results: usize,
    /// The answer was as long as the source returns at most.
    pub truncated: bool,
    pub err: String,
}

/// A release chosen for download.
#[derive(Clone, Debug)]
pub struct Pick {
    pub series_id: i64,
    pub series_title: String,
    /// The wanted episodes the release covers.
    pub episodes: Vec<u32>,
    pub batch: bool,
    pub release: source::Release,
    pub info: Info,
    pub matched: Match,
    pub reasons: Vec<String>,
}

/// Wanted episodes of one series that no pick covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unresolved {
    pub series_id: i64,
    pub series_title: String,
    pub episodes: Vec<u32>,
    pub reason: String,
}

/// Episodes a gate keeps back: the gate vetoes of the wanted reports (by gate and reason),
/// and picks over the run caps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub series_id: i64,
    pub series_title: String,
    pub episodes: Vec<u32>,
    pub gate: gates::Name,
    pub reason: String,
    /// The title of a pick the run caps held back; empty for the other gates.
    pub release: String,
}

/// A series left out until the user maps its folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attention {
    pub series_id: i64,
    pub series_title: String,
    /// The missing episodes that would be wanted otherwise.
    pub episodes: Vec<u32>,
    pub reasons: Vec<String>,
}

/// A decision row of one candidate (Go's `store.Decision`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub run_id: i64,
    pub info_hash: String,
    pub series_id: Option<i64>,
    pub verdict: Verdict,
    pub reasons: Vec<String>,
}

/// The outcome of a pass. Dispatch the picks, store the decisions, and call
/// `Planner::save` to keep the search state.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// Unix seconds.
    pub at: i64,
    pub picks: Vec<Pick>,
    pub unresolved: Vec<Unresolved>,
    pub attention: Vec<Attention>,
    pub held: Vec<Held>,
    pub gave_up: Vec<GaveUp>,
    pub queries: Vec<QueryLog>,
    /// The query budget the pass had.
    pub budget: usize,
    /// The feeds were polled (`save` stamps the time).
    pub feeds_polled: bool,
    /// The backfill states to store (`save` writes them).
    pub states: Vec<SearchState>,
    /// Source failures; the plan is built from what was found before them.
    pub errors: Vec<String>,

    cands: Vec<rules::Candidate>,
    verdicts: Vec<Verdict>,
    reasons: Vec<Vec<String>>,
}

impl Plan {
    /// The decision of every candidate of a series with wanted episodes, in series then
    /// candidate order.
    #[must_use]
    pub fn decisions(&self, run_id: i64) -> Vec<Decision> {
        self.cands
            .iter()
            .zip(&self.verdicts)
            .zip(&self.reasons)
            .map(|((c, v), r)| Decision {
                run_id,
                info_hash: c.release.info_hash.clone(),
                series_id: (c.matched.series_id != 0).then_some(c.matched.series_id),
                verdict: *v,
                reasons: r.clone(),
            })
            .collect()
    }
}

/// A planning failure: the store, a cancelled source, or an unknown series.
#[derive(Debug)]
pub enum Error {
    Store(store::Error),
    Cancelled,
    /// The series is not in the catalog (Go's `ErrSeriesNotFound`).
    SeriesNotFound,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Store(e) => e.fmt(f),
            Error::Cancelled => f.write_str("context canceled"),
            Error::SeriesNotFound => f.write_str("planner: no such series"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(e) => Some(e),
            Error::Cancelled | Error::SeriesNotFound => None,
        }
    }
}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Store(e)
    }
}

/// Plans searches and picks releases for one pass. Build the engines from the store before
/// each pass; the planner borrows them.
pub struct Planner<'a> {
    src: &'a dyn Source,
    /// The airing sources that can be polled.
    airing: Vec<&'a dyn Source>,
    ident: &'a recognition::Engine,
    rules: &'a rules::Engine,
    opts: Options,
    /// The sources whose releases carry no seeder counts.
    no_seeders: BTreeSet<String>,
}

impl<'a> Planner<'a> {
    /// Go's `New`: the airing sources are those with a latest feed and info hashes that do
    /// not search.
    #[must_use]
    pub fn new(
        src: &'a dyn Source,
        airing: Vec<&'a dyn Source>,
        ident: &'a recognition::Engine,
        rules: &'a rules::Engine,
        mut opts: Options,
    ) -> Planner<'a> {
        opts.defaults();
        let no_seeders = std::iter::once(src)
            .chain(airing.iter().copied())
            .filter(|s| !s.capabilities().seeders)
            .map(|s| s.name().to_owned())
            .collect();
        let airing = airing
            .into_iter()
            .filter(|s| {
                let c = s.capabilities();
                c.latest_feed && c.info_hash && !c.text_search
            })
            .collect();
        Planner {
            src,
            airing,
            ident,
            rules,
            opts,
            no_seeders,
        }
    }

    /// Runs the stages `req` selects and returns the plan. Source failures end the searching
    /// but not the pass; the store's failures and cancellation are errors.
    ///
    /// # Errors
    /// `Error::Store` when the store fails; `Error::Cancelled` when a source was cancelled.
    pub fn plan(&self, c: &Connection, req: &Request) -> Result<Plan, Error> {
        run::Run::new(self, c).plan(req)
    }

    /// Stores the search state of the pass: the backfill states and the feed poll time.
    ///
    /// # Errors
    /// `Error::Store` when a write fails.
    pub fn save(&self, c: &Connection, p: &Plan) -> Result<(), Error> {
        for st in &p.states {
            store::save_search_state(c, st)?;
        }
        if p.feeds_polled {
            store::cache_set(c, FEED_STAMP_KEY, p.at.to_string().as_bytes(), None)?;
        }
        Ok(())
    }

    /// Go's `backoff`: the wait after the `n`-th fruitless search in a row.
    fn backoff(&self, n: u32) -> i64 {
        let mut d = self.opts.backoff_base;
        let mut i = 1;
        while i < n && d < self.opts.backoff_max {
            d *= 2;
            i += 1;
        }
        d.min(self.opts.backoff_max)
    }

    fn now(&self) -> i64 {
        i64::try_from((self.opts.now)().as_secs()).unwrap_or(i64::MAX)
    }
}

/// Go's `describeQuery`: `u=User Text`, `u=User`, `Text`, `latest feed` or `c=Category`.
#[must_use]
pub fn describe_query(q: &source::Query) -> String {
    if !q.user.is_empty() && !q.text.is_empty() {
        format!("u={} {}", q.user, q.text)
    } else if !q.user.is_empty() {
        format!("u={}", q.user)
    } else if !q.text.is_empty() {
        q.text.clone()
    } else if q.category.is_empty() {
        "latest feed".to_owned()
    } else {
        format!("c={}", q.category)
    }
}

/// Go's `seriesTitle`: the display title of a series.
#[must_use]
pub fn series_title(s: &SeriesRow) -> String {
    display_title(s.id, &s.title_romaji, &s.title_english, &s.title_native)
}

/// What recognition made of a release, as stored next to it: unidentified releases keep only
/// the batch flag, confidence and parse; identified ones also the series and the match's
/// episodes truncated to whole numbers (not the name's numbers: they may be another entry's).
#[must_use]
#[allow(clippy::cast_possible_truncation)] // Go's int(float64)
pub fn release_match(info: &Info, m: &Match) -> ReleaseMatch {
    let mut rm = ReleaseMatch {
        is_batch: info.is_batch,
        confidence: m.confidence,
        parsed_json: info_json(info),
        ..ReleaseMatch::default()
    };
    if !m.identified {
        return rm;
    }
    rm.series_id = Some(m.series_id);
    if let Some(e) = m.episodes {
        rm.ep_from = Some(e.first as i64);
        rm.ep_to = Some(e.last as i64);
    }
    rm
}

/// The texts to search a series by, best first, from its stored queries and titles.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn search_titles(c: &Connection, s: &SeriesRow) -> Result<Vec<String>, store::Error> {
    let queries = store::list_series_queries(c, s.id)?;
    let titles = store::list_titles(c, s.id)?;
    Ok(mimamori_core::planner::search_titles(
        &s.title_romaji,
        &s.title_english,
        &queries,
        &titles,
    ))
}
