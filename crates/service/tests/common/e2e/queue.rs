//! The ask list and the manual actions of a step (Go `harness.go` `decideApprovals` and
//! the queue checks of `check`; `manual.go` `runManual`, `checkManual`,
//! `checkSearch`).

use std::collections::BTreeMap;

use mimamori_core::library::format_ranges;
use mimamori_core::recognition::PinKind;
use mimamori_service::approval::{self, RejectMode};
use mimamori_service::dispatch::{self, Dispatcher};
use mimamori_service::manual::{GrabOptions, ManualService};
use mimamori_service::orchestrator::RunResult;
use mimamori_service::planner::manual::ManualResult;
use mimamori_service::recognition::Editor;
use mimamori_service::store::{self, ApprovalStatus, Store};

use super::World;
use super::checks::compare_counts;
use super::scenario::{ManualRelease, SearchExpect, Step};

/// The dispatch options the settings give now.
fn dispatch_options(w: &World<'_>, st: &Store) -> Result<dispatch::Options, String> {
    dispatch::Options::read(st.conn(), w.clock.now_fn())
        .map_err(|e| format!("dispatch options: {e}"))
}

/// Go `decideApprovals`: for each text, the first pending entry whose release title contains
/// it is approved, or rejected as "skip episode" (`harness.go:608`). No such entry is fatal.
pub fn decide(w: &World<'_>, st: &mut Store, subs: &[String], approve: bool) -> Result<(), String> {
    if subs.is_empty() {
        return Ok(());
    }
    let svc = approval::Service {
        engine: &w.qbit.engine,
        guard: None,
        opts: dispatch_options(w, st)?,
    };
    for sub in subs {
        let pending = store::list_approvals(st.conn(), 0, &[ApprovalStatus::Pending])
            .map_err(|e| format!("approvals: {e}"))?;
        let a = pending
            .iter()
            .find(|a| a.title.contains(sub.as_str()))
            .ok_or_else(|| format!("no pending approval for {sub:?}"))?;
        let res = if approve {
            svc.approve(st, a.id, approval::BY_USER)
        } else {
            svc.reject(st, a.id, approval::BY_USER, RejectMode::Skip)
        };
        res.map_err(|e| format!("deciding {sub:?}: {e}"))?;
    }
    Ok(())
}

/// What the manual actions of a step produced (Go `manualStep`).
#[derive(Default)]
pub struct Manual {
    pub search: Option<ManualResult>,
    /// The action of each grab, or `"error"`.
    pub grabs: Vec<String>,
    pub errs: Vec<String>,
}

/// The info hash of the release of the series' last search whose title contains the text.
fn find(m: &ManualService<'_>, st: &mut Store, r: &ManualRelease) -> Result<String, String> {
    let res = m
        .last(st, r.series)
        .map_err(|e| format!("last search of {}: {e}", r.series))?;
    res.hits
        .iter()
        .find(|h| h.release.title.contains(r.release.as_str()))
        .map(|h| h.release.info_hash.clone())
        .ok_or_else(|| {
            format!(
                "the last search of {} has no release containing {:?}",
                r.series, r.release
            )
        })
}

/// Go `runManual`: pin, search, grab, in this order; pin and grab address releases of the
/// search before the step. A failed grab is recorded, any other failure is fatal.
pub fn run(w: &World<'_>, st: &mut Store, step: &Step) -> Result<Manual, String> {
    let m = w.manual;
    let mut out = Manual::default();
    for p in &step.pin {
        let hash = find(m, st, p)?;
        Editor {
            store: st,
            engine: None,
        }
        .add_pin(PinKind::InfoHash, &hash, p.series, w.clock.get())
        .map_err(|e| format!("pin {:?}: {e}", p.release))?;
    }
    if let Some(s) = &step.search {
        let res = m
            .search(st, s.series, &s.query)
            .map_err(|e| format!("manual search of {}: {e}", s.series))?;
        out.search = Some(res);
    }
    for g in &step.grab {
        let hash = find(m, st, g)?;
        let disp = Dispatcher {
            engine: &w.qbit.engine,
            guard: None,
            opts: dispatch_options(w, st)?,
        };
        // Go passes `g.Confirm` (harness `manual.go:103`).
        let opts = GrabOptions {
            confirm: g.confirm,
            ..GrabOptions::default()
        };
        match m.grab(st, &disp, g.series, &hash, &opts) {
            Ok(got) => out.grabs.push(got.entry.action.as_str().to_owned()),
            Err(e) => {
                out.grabs.push("error".to_owned());
                out.errs.push(e.to_string());
            }
        }
    }
    Ok(out)
}

/// Go `checkManual` (minus `qbit_tags`, which `checks.rs` answers from the engine).
pub fn check_manual(got: &Manual, step: &Step, fails: &mut Vec<String>) {
    let ex = &step.expect;
    if let Some(want) = &ex.search {
        match &got.search {
            None => fails.push("the step expects a search but did not search".to_owned()),
            Some(res) => check_search(res, want, fails),
        }
    }
    if let Some(want) = &ex.grabs {
        let mut counts = BTreeMap::new();
        for a in &got.grabs {
            *counts.entry(a.clone()).or_insert(0) += 1;
        }
        compare_counts(&counts, want, "grabs", fails);
    }
    for sub in &ex.grab_errors {
        if !got.errs.iter().any(|e| e.contains(sub.as_str())) {
            fails.push(format!("no grab error contains {sub:?}: {:?}", got.errs));
        }
    }
}

/// Go `checkSearch`: the request count, the source errors and the complete list of results
/// in the order shown.
fn check_search(res: &ManualResult, want: &SearchExpect, fails: &mut Vec<String>) {
    if let Some(n) = want.queries
        && i64::try_from(res.queries.len()).unwrap_or(i64::MAX) != n
    {
        fails.push(format!(
            "the search sent {} requests, want {n}: {:?}",
            res.queries.len(),
            res.queries
        ));
    }
    for sub in &want.errors {
        if !res.errors.iter().any(|e| e.contains(sub.as_str())) {
            fails.push(format!(
                "no search error contains {sub:?}: {:?}",
                res.errors
            ));
        }
    }
    let Some(results) = &want.results else {
        return;
    };
    let got: Vec<String> = res
        .hits
        .iter()
        .map(|h| {
            format!(
                "{} [{}/{} eps {} grab={}]",
                h.release.title,
                h.relation.as_str(),
                h.verdict.as_str(),
                format_ranges(&h.episodes),
                h.grabbable()
            )
        })
        .collect();
    if res.hits.len() != results.len() {
        fails.push(format!(
            "the search found {} results, want {}:\n  {}",
            res.hits.len(),
            results.len(),
            got.join("\n  ")
        ));
        return;
    }
    for (i, (h, wr)) in res.hits.iter().zip(results).enumerate() {
        // Go `heldText`.
        let held: Vec<u32> = h.held.iter().map(|e| e.episode).collect();
        let bad = !h.release.title.contains(wr.release.as_str())
            || h.relation.as_str() != wr.relation
            || h.verdict.as_str() != wr.verdict
            || format_ranges(&h.episodes) != wr.episodes
            || h.grabbable() != wr.grabbable
            || format_ranges(&held) != wr.held
            || (!wr.reason.is_empty() && !h.reasons.join("; ").contains(wr.reason.as_str()));
        if bad {
            fails.push(format!(
                "result {} is {}\n  reasons {:?}\nwant {wr:?}\nall results:\n  {}",
                i + 1,
                got[i],
                h.reasons,
                got.join("\n  ")
            ));
        }
    }
}

/// The queue's expectations of `check`: `queued` from the run, `approvals` by status from
/// the store (a status the map leaves out expects none).
pub fn check_queue(
    st: &Store,
    res: &RunResult,
    step: &Step,
    fails: &mut Vec<String>,
) -> Result<(), String> {
    let ex = &step.expect;
    if let Some(n) = ex.queued
        && res.stats.queued != n
    {
        fails.push(format!(
            "{} picks queued for approval, want {n}",
            res.stats.queued
        ));
    }
    if let Some(want) = &ex.approvals {
        let all =
            store::list_approvals(st.conn(), 0, &[]).map_err(|e| format!("approvals: {e}"))?;
        let mut got: BTreeMap<&str, i64> = BTreeMap::new();
        for a in &all {
            *got.entry(a.status.as_str()).or_insert(0) += 1;
        }
        for status in ["pending", "approved", "rejected", "expired"] {
            let g = got.get(status).copied().unwrap_or(0);
            let n = want.get(status).copied().unwrap_or(0);
            if g != n {
                fails.push(format!("{g} {status} approvals, want {n}"));
            }
        }
    }
    Ok(())
}
