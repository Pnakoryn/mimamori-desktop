//! The manual search service (#95, step 8), ported from mimamori v0.1.0 `internal/manual`:
//! `Service.Search` and `Last` with the search kept in `kv_cache` (`manual.go`), and the hit
//! filter of the grab preview (`preview.go`: `selected`, `plannedOf`, `wantsAny`)
//! (`docs/decisions/2026-12-18-95-manual-search.md`). Grabbing and previews are later steps.

use std::fmt;
use std::sync::Arc;

use mimamori_core::recognition;
use mimamori_core::relations;
use mimamori_core::rules::Preferences;

use mimamori_core::rules::Verdict;

use crate::dispatch::{self, Action, Dispatcher};
use crate::ledger;
use crate::planner::manual::{Hit, ManualResult, StoredSearch};
use crate::planner::{self, Decision, Planner};
use crate::recognition::Editor;
use crate::source::Source;
use crate::store::{self, Store};

/// How long a search is kept, seconds.
pub const STORED_TTL: i64 = 3600;

/// The `kv_cache` key of a series' last search.
#[must_use]
pub fn cache_key(series_id: i64) -> String {
    format!("manual:search:{series_id}")
}

/// A manual search failure.
#[derive(Debug)]
pub enum Error {
    /// No release source is configured.
    NoSource,
    /// No search of the series is kept (none, older than an hour, or unreadable).
    NoSearch,
    Planner(planner::Error),
    /// The release is not identified as the series, or its episodes are unknown.
    NotGrabbable,
    /// The release covers held episodes and the grab was not confirmed.
    NeedsConfirm,
    /// Free space is low (the guard's reason).
    LowSpace(String),
    Grab(dispatch::Error),
    Ledger(store::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotGrabbable => f.write_str(
                "manual: the release is not identified as this series, or its episodes are \
                 unknown; pin it to the series first",
            ),
            Error::NeedsConfirm => f.write_str(
                "confirmation required: the release covers episodes you skipped or blocked",
            ),
            Error::LowSpace(r) => write!(
                f,
                "manual: free space is low; downloads are paused until it recovers ({r})"
            ),
            Error::Grab(e) => e.fmt(f),
            Error::Ledger(e) => write!(f, "episode ledger: {e}"),
            Error::NoSource => f.write_str("manual: no release source configured"),
            Error::NoSearch => {
                f.write_str("manual: no recent search holds this release; search again")
            }
            Error::Planner(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Planner(e) => Some(e),
            Error::Grab(e) => Some(e),
            Error::Ledger(e) => Some(e),
            Error::NoSource
            | Error::NoSearch
            | Error::NotGrabbable
            | Error::NeedsConfirm
            | Error::LowSpace(_) => None,
        }
    }
}

impl From<planner::Error> for Error {
    fn from(e: planner::Error) -> Self {
        Error::Planner(e)
    }
}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Planner(planner::Error::Store(e))
    }
}

/// Searches a series' releases on the user's request and judges them with the current
/// pins and rules. The engines are built per call from the store, so a change made a moment
/// ago applies.
pub struct ManualService<'a> {
    /// The source searched (nyaa.si in the desktop, #95); `None`: `Error::NoSource`.
    pub source: Option<&'a dyn Source>,
    /// Episode redirects for recognition; `None` disables them.
    pub relations: Option<Arc<relations::Table>>,
    pub preferences: Preferences,
    pub options: planner::Options,
}

/// The engines of one call.
struct Engines<'a> {
    source: &'a dyn Source,
    ident: recognition::Engine,
    rules: mimamori_core::rules::Engine,
}

impl<'a> ManualService<'a> {
    fn now(&self) -> i64 {
        i64::try_from((self.options.now)().as_secs()).unwrap_or(i64::MAX)
    }

    /// Go's `Service.planner`: fresh engines, the rules seeded first.
    fn engines(&self, st: &mut Store) -> Result<Engines<'a>, Error> {
        let source = self.source.ok_or(Error::NoSource)?;
        let mut ident = recognition::Engine::new(
            recognition::Options {
                relations: self.relations.clone(),
                ..recognition::Options::default()
            },
            &[],
        );
        Editor {
            store: st,
            engine: Some(&mut ident),
        }
        .reload()?;
        crate::rules::seed_from_config(st, &self.preferences, self.now())?;
        let rules = crate::rules::load(st.conn(), &self.preferences)?;
        Ok(Engines {
            source,
            ident,
            rules,
        })
    }

    fn planner<'e>(&self, e: &'e Engines<'a>) -> Planner<'e> {
        Planner::new(
            e.source,
            Vec::new(),
            &e.ident,
            &e.rules,
            self.options.clone(),
        )
    }

    /// Searches the source for the series, keeps the answer for an hour and judges it.
    /// `text` is an extra query tried first; empty searches the series' titles, aliases and
    /// extra queries only.
    ///
    /// # Errors
    /// `Error::NoSource` without a source; `Error::Planner` for an unknown series, a store
    /// failure or a cancelled source.
    pub fn search(
        &self,
        st: &mut Store,
        series_id: i64,
        text: &str,
    ) -> Result<ManualResult, Error> {
        let e = self.engines(st)?;
        let pl = self.planner(&e);
        let ss = pl.search(st.conn(), series_id, text)?;
        store::cache_set(
            st.conn(),
            &cache_key(series_id),
            ss.to_json().as_bytes(),
            Some(self.now() + STORED_TTL),
        )?;
        Ok(pl.judge(st.conn(), &ss)?)
    }

    /// The series' last search, judged again with the current pins and rules.
    ///
    /// # Errors
    /// `Error::NoSearch` when none is kept; `Error::NoSource` without a source;
    /// `Error::Planner` for an unknown series or a store failure.
    pub fn last(&self, st: &mut Store, series_id: i64) -> Result<ManualResult, Error> {
        let e = self.engines(st)?;
        let pl = self.planner(&e);
        let ss = self.stored(st, series_id)?;
        Ok(pl.judge(st.conn(), &ss)?)
    }

    fn stored(&self, st: &Store, series_id: i64) -> Result<StoredSearch, Error> {
        let raw = store::cache_get(st.conn(), &cache_key(series_id), self.now())?
            .ok_or(Error::NoSearch)?;
        // A garbled entry is as good as none.
        StoredSearch::from_json(&raw).ok_or(Error::NoSearch)
    }

    /// Keeps the hits the planner's own selection picks, so no two picks cover the same
    /// episode. The wanted episodes are `asked`, or when none: those the hits bring that the
    /// library lacks.
    ///
    /// # Errors
    /// As `last`, without `NoSearch`.
    pub fn selected<'h>(
        &self,
        st: &mut Store,
        series_id: i64,
        mut hits: Vec<&'h Hit>,
        asked: &[u32],
    ) -> Result<Vec<&'h Hit>, Error> {
        let mut eps = asked.to_vec();
        if eps.is_empty() {
            for h in &hits {
                for e in &h.episodes {
                    if !h.have.contains(e) && !eps.contains(e) {
                        eps.push(*e);
                    }
                }
            }
        }
        let e = self.engines(st)?;
        let keep = self
            .planner(&e)
            .select_hits(st.conn(), series_id, &hits, &eps)?;
        hits.retain(|h| keep.contains(&h.release.info_hash));
        Ok(hits)
    }

    /// Grabs a release of the series' last search (Go `Grab`): the dispatcher adds it at once
    /// even in ask mode, in a run row of its own; held episodes it covers are requested again.
    ///
    /// # Errors
    /// `NoSearch`, `NotGrabbable`, `NeedsConfirm` and `LowSpace` before anything is recorded;
    /// `Grab` and `Ledger` after the run started (the row records the error).
    pub fn grab(
        &self,
        st: &mut Store,
        d: &Dispatcher<'_>,
        series_id: i64,
        info_hash: &str,
        o: &GrabOptions,
    ) -> Result<Grabbed, Error> {
        let e = self.engines(st)?;
        let pl = self.planner(&e);
        let ss = self.stored(st, series_id)?;
        let hash = info_hash.trim().to_lowercase();
        let res = pl.judge(st.conn(), &ss)?;
        let hit = res
            .hits
            .iter()
            .rev()
            .find(|h| h.release.info_hash.to_lowercase() == hash)
            .ok_or(Error::NoSearch)?;
        if !hit.grabbable() {
            return Err(Error::NotGrabbable);
        }
        if !hit.held.is_empty() && !o.confirm {
            return Err(Error::NeedsConfirm);
        }
        let mut pick = planner::manual::manual_pick(&res.series_title, series_id, hit);
        let planned = planned_of(&hit.episodes, &o.episodes);
        if !planned.is_empty() {
            pick.episodes = planned;
        }
        if let Some(g) = d.guard {
            let status = g.status(st.conn());
            if status.low {
                return Err(Error::LowSpace(status.reason()));
            }
        }
        let now = self.now();
        let run_id = store::start_run(st.conn(), "manual", now)?;
        let done = (|| {
            store::save_decisions(
                st.conn(),
                &[Decision {
                    run_id,
                    info_hash: hash.clone(),
                    series_id: Some(series_id),
                    verdict: Verdict::Picked,
                    reasons: pick.reasons.clone(),
                }],
            )?;
            let disp = Dispatcher {
                engine: d.engine,
                guard: d.guard,
                opts: dispatch::Options {
                    queue: false,
                    ..d.opts.clone()
                },
            };
            let entry = disp.grab(st, run_id, &pick).map_err(Error::Grab)?;
            let requested = if matches!(entry.action, Action::Skipped | Action::Queued) {
                Vec::new()
            } else {
                ask_again(st, series_id, &pick, now)?
            };
            Ok::<_, Error>((entry, requested))
        })();
        match done {
            Ok((entry, requested)) => {
                finish(st, run_id, now, &pick.release.title, Some(&entry), "")?;
                Ok(Grabbed {
                    entry,
                    hit: hit.clone(),
                    run_id,
                    requested,
                })
            }
            Err(err) => {
                let text = err.to_string();
                match finish(st, run_id, now, &pick.release.title, None, &text) {
                    Ok(()) => Err(err),
                    Err(fe) => Err(Error::Grab(dispatch::Error::Add(format!("{text}; {fe}")))),
                }
            }
        }
    }
}

/// What a manual grab does besides the release (Go `GrabOptions` minus `Queue` and `Mode`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrabOptions {
    /// The release covers episodes the user skipped or blocked: grab anyway.
    pub confirm: bool,
    /// Narrow the grab to these episodes of the release; empty: all of them.
    pub episodes: Vec<u32>,
}

/// The outcome of a manual grab.
#[derive(Clone, Debug)]
pub struct Grabbed {
    pub entry: dispatch::Entry,
    pub hit: Hit,
    pub run_id: i64,
    /// The held episodes requested again.
    pub requested: Vec<u32>,
}

/// Go `askAgain`: episodes the ledger holds back are requested again, then reconciled.
fn ask_again(
    st: &mut Store,
    series_id: i64,
    pick: &planner::Pick,
    now: i64,
) -> Result<Vec<u32>, Error> {
    let recs = ledger::load(st.conn(), &[series_id]).map_err(Error::Ledger)?;
    let held: Vec<u32> = pick
        .episodes
        .iter()
        .copied()
        .filter(|ep| {
            let state = recs
                .get(&series_id)
                .and_then(|m| m.get(ep))
                .and_then(|r| r.state);
            mimamori_core::ledger::excludes(state)
        })
        .collect();
    if !held.is_empty() {
        ledger::request(
            st,
            series_id,
            &held,
            &format!("grabbed manually: {}", pick.release.title),
            now,
        )
        .map_err(Error::Ledger)?;
        ledger::reconcile(st, now).map_err(Error::Ledger)?;
    }
    Ok(held)
}

/// Go `finish`: the run row's end with Go's `manualStats`.
fn finish(
    st: &Store,
    run_id: i64,
    now: i64,
    title: &str,
    entry: Option<&dispatch::Entry>,
    error: &str,
) -> Result<(), store::Error> {
    let mut step = serde_json::json!({"name": "grab", "status": "ok"});
    let mut stats = serde_json::json!({
        "added": 0, "adopted": 0, "dispatch_failed": 0, "releases_seen": 0,
    });
    if let Some(e) = entry {
        step["summary"] = format!("{}: {title}", e.action.as_str()).into();
        stats["added"] = i32::from(e.action == Action::Added).into();
        stats["adopted"] = i32::from(e.action == Action::Adopted).into();
    }
    if !error.is_empty() {
        step["status"] = "failed".into();
        step["error"] = error.into();
        stats["dispatch_failed"] = 1.into();
        stats["errors"] = serde_json::json!([error]);
    }
    stats["steps"] = serde_json::json!([step]);
    store::finish_run(st.conn(), run_id, now, &stats.to_string(), error)
}

/// Whether a hit is for the asked episodes, or (none asked) brings at least one episode the
/// library does not have yet.
#[must_use]
pub fn wants_any(h: &Hit, asked: &[u32]) -> bool {
    if asked.is_empty() {
        h.episodes.iter().any(|e| !h.have.contains(e))
    } else {
        h.episodes.iter().any(|e| asked.contains(e))
    }
}

/// The episodes of a release (`eps`) that a grab of the asked episodes is for, in `eps`
/// order; empty when none were asked or the release holds none of them.
#[must_use]
pub fn planned_of(eps: &[u32], asked: &[u32]) -> Vec<u32> {
    eps.iter().copied().filter(|e| asked.contains(e)).collect()
}
