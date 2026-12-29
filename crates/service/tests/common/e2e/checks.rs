//! A step's expectations (Go `harness.go` `check` and the helpers after it): Go's
//! nil-versus-empty semantics, every count and list from the run's `RunResult`, the fake
//! engine's recorded calls and the store. An expectation the step cannot answer fails.

use std::collections::BTreeMap;

use mimamori_core::library::{FileStatus, format_ranges};
use mimamori_service::engine::AddRequest;
use mimamori_service::library;
use mimamori_service::orchestrator::RunResult;
use mimamori_service::store::{self, Store};

use super::scenario::{DecisionExpect, DownloadRow, HistoryEvent, Pick, Step, Unresolved};
use super::world::{self, Item};
use super::{World, queue};
use crate::common::engine_fake::Call;

/// `"6-12,14"` as episode numbers (Go `episodeSet`).
pub fn episodes(spec: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (lo, hi) = part.split_once('-').unwrap_or((part, part));
        let n = |s: &str| {
            s.trim()
                .parse::<u32>()
                .map_err(|e| format!("episodes {spec:?}: {e}"))
        };
        out.extend(n(lo)?..=n(hi)?);
    }
    out.sort_unstable();
    Ok(out)
}

pub fn ranges(spec: &str) -> Result<String, String> {
    Ok(format_ranges(&episodes(spec)?))
}

/// Go `compareCounts`.
pub(super) fn compare_counts(
    got: &BTreeMap<String, i64>,
    want: &BTreeMap<String, i64>,
    what: &str,
    fails: &mut Vec<String>,
) {
    for (k, n) in want {
        let g = got.get(k).copied().unwrap_or(0);
        if g != *n {
            fails.push(format!("{what} {k}: {g}, want {n} (all: {got:?})"));
        }
    }
    for (k, n) in got {
        if !want.contains_key(k) && *n != 0 {
            fails.push(format!(
                "{what} {k}: {n}, which the scenario does not list (listed: {want:?})"
            ));
        }
    }
}

/// Go `check`. `Err` is a fatal failure (a store read, an expectation naming no feed).
#[allow(clippy::too_many_lines)] // Go's check, one block per expectation
pub fn check(
    w: &World<'_>,
    st: &Store,
    res: &RunResult,
    calls: &[Call],
    step: &Step,
) -> Result<Vec<String>, String> {
    let ex = &step.expect;
    let mut fails = Vec::new();
    let c = st.conn();

    if ex.run_error.is_empty() {
        if let Some(e) = &res.error {
            fails.push(format!("run failed: {e}"));
            return Ok(fails);
        }
    } else if !res
        .error
        .as_deref()
        .is_some_and(|e| e.contains(&ex.run_error))
    {
        fails.push(format!(
            "run error {:?}, want it to contain {:?}",
            res.error, ex.run_error
        ));
    }
    for (name, want) in ex.steps.iter().flatten() {
        let got = res
            .stats
            .steps
            .iter()
            .rev()
            .find(|s| &s.name == name)
            .map_or("absent", |s| s.status.as_str());
        if got != want {
            fails.push(format!("step {name} is {got}, want {want}"));
        }
    }
    if !ex.errors.is_empty() {
        let mut all = res.stats.errors.clone();
        all.extend(res.stats.steps.iter().map(|s| s.error.clone()));
        for sub in &ex.errors {
            if !all.iter().any(|e| e.contains(sub.as_str())) {
                fails.push(format!("no problem contains {sub:?}: {all:?}"));
            }
        }
    }
    if let Some(n) = ex.episodes_wanted
        && res.stats.episodes_wanted != n
    {
        fails.push(format!(
            "{} episodes wanted, want {n}",
            res.stats.episodes_wanted
        ));
    }
    if let Some(n) = ex.queries
        && res.stats.queries != n
    {
        fails.push(format!("{} queries, want {n}", res.stats.queries));
    }
    if let Some(n) = ex.subsplease_queries {
        let got = w
            .subsplease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .requests;
        if got != n {
            fails.push(format!("{got} requests to SubsPlease, want {n}"));
        }
    }
    if let Some(want) = &ex.picks {
        check_picks(res, want, &mut fails)?;
    }
    if let Some(want) = &ex.unresolved {
        check_unresolved(res, want, &mut fails)?;
    }
    if let Some(want) = &ex.dispatch {
        let mut got = BTreeMap::new();
        for e in res.dispatch.iter().flat_map(|d| &d.entries) {
            *got.entry(e.action.as_str().to_owned()).or_insert(0) += 1;
        }
        compare_counts(&got, want, "dispatch", &mut fails);
    }
    if let Some(want) = &ex.track {
        let mut got = BTreeMap::new();
        if let Some(t) = &res.track {
            for (k, v) in [
                ("adopted", &t.adopted),
                ("completed", &t.completed),
                ("stalled", &t.stalled),
                ("failed", &t.failed),
                ("vanished", &t.vanished),
            ] {
                got.insert(k.to_owned(), i64::try_from(v.len()).unwrap_or(i64::MAX));
            }
        }
        compare_counts(&got, want, "track", &mut fails);
    }

    let feeds = w.feeds();
    check_engine(w, &feeds, calls, step, &mut fails)?;
    queue::check_queue(st, res, step, &mut fails)?;
    if !ex.decisions.is_empty() {
        check_decisions(res, &feeds, &ex.decisions, &mut fails);
    }

    if let Some(want) = &ex.inventory {
        let inv = library::load_inventory(c).map_err(|e| format!("inventory: {e}"))?;
        for (id, spec) in want {
            let got = format_ranges(inv.get(id).map_or(&[][..], Vec::as_slice));
            let exp = ranges(spec)?;
            if got != exp {
                fails.push(format!(
                    "library holds {got:?} of series {id}, want {exp:?}"
                ));
            }
        }
        for (id, eps) in &inv {
            if !want.contains_key(id) && !eps.is_empty() {
                fails.push(format!(
                    "library holds {} of series {id}, which the scenario does not list",
                    format_ranges(eps)
                ));
            }
        }
    }
    if let Some(want) = &ex.unknown {
        let files = store::list_local_files(c).map_err(|e| format!("local files: {e}"))?;
        let mut got: Vec<String> = files
            .into_iter()
            .filter(|f| f.status == FileStatus::Unknown)
            .map(|f| f.path)
            .collect();
        let mut want = want.clone();
        got.sort();
        want.sort();
        if got != want {
            fails.push(format!("unknown files {got:?}, want {want:?}"));
        }
    }
    if let Some(want) = &ex.held {
        super::ledger::check_held(res, want, &mut fails)?;
    }
    if let Some(n) = ex.episodes_held
        && res.stats.episodes_held != n
    {
        fails.push(format!(
            "{} episodes held back by gates, want {n}",
            res.stats.episodes_held
        ));
    }
    if let Some(want) = &ex.attention {
        check_attention(st, res, want, &mut fails)?;
    }
    if !ex.downloads.is_empty() {
        check_downloads(st, &feeds, &ex.downloads, &mut fails)?;
    }
    if let Some(want) = &ex.ledger {
        check_ledger(st, want, &mut fails)?;
    }
    if !ex.history.is_empty() {
        check_history(st, &ex.history, &mut fails)?;
    }
    Ok(fails)
}

/// The engine's side: adds, removes, requests (Go's fake qBittorrent counters) and tags.
fn check_engine(
    w: &World<'_>,
    feeds: &[Item],
    calls: &[Call],
    step: &Step,
    fails: &mut Vec<String>,
) -> Result<(), String> {
    let ex = &step.expect;
    // A down engine fails every call: nothing was added or removed (Go counts only the
    // requests it served).
    let served = !step.qbit_down;
    let title = |r: &AddRequest| {
        let h = r.info_hash.to_lowercase();
        feeds
            .iter()
            .find(|it| it.hash == h)
            .map_or(h, |it| it.feed.title.clone())
    };
    let mut adds: Vec<String> = calls
        .iter()
        .filter_map(|c| match c {
            Call::Add(r) if served => Some(title(r)),
            _ => None,
        })
        .collect();
    let removes = calls
        .iter()
        .filter(|c| served && matches!(c, Call::Remove { .. }))
        .count();
    if let Some(want) = &ex.qbit_adds {
        if adds.len() == want.len() {
            for sub in want {
                if let Some(i) = adds.iter().position(|a| a.contains(sub.as_str())) {
                    adds.remove(i);
                } else {
                    fails.push(format!("the engine was not given {sub:?} (got {adds:?})"));
                }
            }
        } else {
            fails.push(format!(
                "the engine got {} adds {adds:?}, want {} {want:?}",
                adds.len(),
                want.len()
            ));
        }
    }
    if let Some(n) = ex.qbit_removes
        && i64::try_from(removes).unwrap_or(i64::MAX) != n
    {
        fails.push(format!("{removes} torrents removed, want {n}"));
    }
    if let Some(n) = ex.qbit_requests
        && i64::try_from(calls.len()).unwrap_or(i64::MAX) != n
    {
        fails.push(format!("{} engine calls {calls:?}, want {n}", calls.len()));
    }
    for want in &ex.qbit_tags {
        let it = world::find(feeds, &want.release)
            .ok_or_else(|| format!("qbit_tags: {:?} matches no feed", want.release))?;
        // Allowed difference: tags become the engine torrent's `series_id` (`world.rs`).
        let series = world::series_of(&want.tags);
        match w.qbit.engine.get(&it.hash) {
            None => fails.push(format!(
                "qbit_tags: the engine holds no torrent {:?}",
                want.release
            )),
            Some(t) if t.series_id != series => fails.push(format!(
                "torrent {:?} belongs to series {:?}, want {series:?} (tags {:?})",
                want.release, t.series_id, want.tags
            )),
            Some(_) => {}
        }
    }
    Ok(())
}

/// Go `checkDecisions`: each listed decision exists for a feed whose title contains the release.
fn check_decisions(
    res: &RunResult,
    feeds: &[Item],
    want: &[DecisionExpect],
    fails: &mut Vec<String>,
) {
    let Some(plan) = &res.plan else {
        fails.push("no plan, so no decisions".to_owned());
        return;
    };
    let ds = plan.decisions(0);
    for d in want {
        let hashes: Vec<&str> = feeds
            .iter()
            .filter(|it| it.feed.title.contains(d.release.as_str()))
            .map(|it| it.hash.as_str())
            .collect();
        let ok = ds.iter().any(|g| {
            hashes.contains(&g.info_hash.to_lowercase().as_str())
                && (d.verdict.is_empty() || g.verdict.as_str() == d.verdict)
                && g.reasons.join(" | ").contains(d.reason.as_str())
        });
        if !ok {
            fails.push(format!(
                "no decision {{release {:?}, verdict {:?}, reason {:?}}}",
                d.release, d.verdict, d.reason
            ));
        }
    }
}

/// Go `checkPicks`: the complete set.
fn check_picks(res: &RunResult, want: &[Pick], fails: &mut Vec<String>) -> Result<(), String> {
    let mut got: Vec<(i64, String, bool, String, String, String)> = res
        .plan
        .iter()
        .flat_map(|p| &p.picks)
        .map(|p| {
            (
                p.series_id,
                format_ranges(&p.episodes),
                p.batch,
                p.release.title.clone(),
                p.release.source.clone(),
                p.reasons.join(" | "),
            )
        })
        .collect();
    let show = |g: &[(i64, String, bool, String, String, String)]| {
        g.iter()
            .map(|(s, e, b, t, _, _)| format!("series {s} episodes {e} batch={b} {t}"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    if got.len() != want.len() {
        fails.push(format!(
            "{} picks, want {}: [{}]",
            got.len(),
            want.len(),
            show(&got)
        ));
        return Ok(());
    }
    for p in want {
        let eps = ranges(&p.episodes)?;
        let i = got.iter().position(|g| {
            g.0 == p.series
                && g.1 == eps
                && g.2 == p.batch
                && g.3.contains(p.release.as_str())
                && (p.source.is_empty() || g.4 == p.source)
                && g.5.contains(p.reason.as_str())
        });
        match i {
            Some(i) => {
                got.remove(i);
            }
            None => fails.push(format!(
                "no pick {{series {}, episodes {}, batch {}, release {:?}}} among: [{}]",
                p.series,
                p.episodes,
                p.batch,
                p.release,
                show(&got)
            )),
        }
    }
    Ok(())
}

/// Go `checkUnresolved`: the complete set.
fn check_unresolved(
    res: &RunResult,
    want: &[Unresolved],
    fails: &mut Vec<String>,
) -> Result<(), String> {
    let got: Vec<_> = res.plan.iter().flat_map(|p| &p.unresolved).collect();
    let have: Vec<String> = got
        .iter()
        .map(|u| {
            format!(
                "series {} episodes {} ({})",
                u.series_id,
                format_ranges(&u.episodes),
                u.reason
            )
        })
        .collect();
    if got.len() != want.len() {
        fails.push(format!(
            "{} unresolved series {have:?}, want {}",
            got.len(),
            want.len()
        ));
        return Ok(());
    }
    let mut used = vec![false; got.len()];
    for u in want {
        let eps = ranges(&u.episodes)?;
        let i = got.iter().enumerate().position(|(i, g)| {
            !used[i]
                && g.series_id == u.series
                && format_ranges(&g.episodes) == eps
                && g.reason.contains(u.reason.as_str())
        });
        match i {
            Some(i) => used[i] = true,
            None => fails.push(format!(
                "no unresolved {{series {}, episodes {}, reason {:?}}} among {have:?}",
                u.series, u.episodes, u.reason
            )),
        }
    }
    Ok(())
}

/// Go `checkAttention`: the complete set of series needing attention, in the store and in the
/// plan, and no pick for any of them.
fn check_attention(
    st: &Store,
    res: &RunResult,
    want: &BTreeMap<i64, String>,
    fails: &mut Vec<String>,
) -> Result<(), String> {
    let mut att = library::load_attention(st.conn()).map_err(|e| format!("attention: {e}"))?;
    let held = store::held_series(st.conn()).map_err(|e| format!("held series: {e}"))?;
    for (id, reasons) in held {
        att.entry(id).or_default().extend(reasons);
    }
    for (id, sub) in want {
        match att.get(id) {
            None => fails.push(format!(
                "series {id} does not need attention, want it to ({sub:?})"
            )),
            Some(reasons) if !reasons.iter().any(|r| r.contains(sub.as_str())) => {
                fails.push(format!(
                    "series {id} needs attention for {reasons:?}, want a reason containing {sub:?}"
                ));
            }
            Some(_) => {}
        }
    }
    for (id, reasons) in &att {
        if !want.contains_key(id) {
            fails.push(format!(
                "series {id} needs attention ({reasons:?}), which the scenario does not list"
            ));
        }
    }
    let Some(plan) = &res.plan else {
        return Ok(());
    };
    for a in &plan.attention {
        if !want.contains_key(&a.series_id) {
            fails.push(format!(
                "the plan leaves out series {} for attention, which the scenario does not list",
                a.series_id
            ));
        }
    }
    for id in want.keys() {
        if !plan.attention.iter().any(|a| a.series_id == *id) {
            fails.push(format!(
                "the plan does not report series {id} as needing attention"
            ));
        }
    }
    for pk in &plan.picks {
        if want.contains_key(&pk.series_id) {
            fails.push(format!(
                "series {} needs attention but has a pick: {}",
                pk.series_id, pk.release.title
            ));
        }
    }
    Ok(())
}

/// Go `checkDownloads`: rows by the feed's hash; `state: none` expects no row.
fn check_downloads(
    st: &Store,
    feeds: &[Item],
    want: &[DownloadRow],
    fails: &mut Vec<String>,
) -> Result<(), String> {
    let rows = store::list_downloads(st.conn()).map_err(|e| format!("downloads: {e}"))?;
    for d in want {
        let it = world::find(feeds, &d.release)
            .ok_or_else(|| format!("download {:?} matches no feed", d.release))?;
        let row = rows
            .iter()
            .rev()
            .find(|r| r.info_hash.eq_ignore_ascii_case(&it.hash));
        match (d.state.as_str(), row) {
            ("none", None) => {}
            ("none", Some(r)) => fails.push(format!(
                "download {:?} has a row ({}), want none",
                d.release,
                r.state.as_str()
            )),
            (_, None) => fails.push(format!(
                "download {:?} has no row, want state {}",
                d.release, d.state
            )),
            (want_state, Some(r)) => {
                if r.state.as_str() != want_state {
                    fails.push(format!(
                        "download {:?} is {}, want {want_state}",
                        d.release,
                        r.state.as_str()
                    ));
                }
                if d.series != 0 && r.series_id != Some(d.series) {
                    fails.push(format!(
                        "download {:?} belongs to series {:?}, want {}",
                        d.release, r.series_id, d.series
                    ));
                }
                if !d.error.is_empty() && !r.error.contains(d.error.as_str()) {
                    fails.push(format!(
                        "download {:?} error {:?} lacks {:?}",
                        d.release, r.error, d.error
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Go `checkLedger`: the complete state-to-episodes map of each listed series.
fn check_ledger(
    st: &Store,
    want: &BTreeMap<i64, BTreeMap<String, String>>,
    fails: &mut Vec<String>,
) -> Result<(), String> {
    for (id, states) in want {
        let mut stmt = st
            .conn()
            .prepare(
                "SELECT state, episode FROM episode_state WHERE series_id = ?1 ORDER BY episode",
            )
            .map_err(|e| format!("ledger: {e}"))?;
        let rows: Vec<(String, u32)> = stmt
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .and_then(Iterator::collect)
            .map_err(|e| format!("ledger: {e}"))?;
        let mut by_state: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for (s, e) in rows {
            by_state.entry(s).or_default().push(e);
        }
        let got: BTreeMap<String, String> = by_state
            .into_iter()
            .map(|(s, eps)| (s, format_ranges(&eps)))
            .collect();
        let mut exp = BTreeMap::new();
        for (s, eps) in states {
            exp.insert(s.clone(), ranges(eps)?);
        }
        if got != exp {
            fails.push(format!("ledger of series {id} is {got:?}, want {exp:?}"));
        }
    }
    Ok(())
}

/// Go `checkHistory`: each listed transition is in the episode's history.
fn check_history(st: &Store, want: &[HistoryEvent], fails: &mut Vec<String>) -> Result<(), String> {
    for h in want {
        let mut stmt = st
            .conn()
            .prepare(
                "SELECT from_state, to_state, actor, reason FROM episode_history
                 WHERE series_id = ?1 AND episode = ?2 ORDER BY id",
            )
            .map_err(|e| format!("history: {e}"))?;
        let events: Vec<(String, String, String, String)> = stmt
            .query_map((h.series, h.episode), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .and_then(Iterator::collect)
            .map_err(|e| format!("history: {e}"))?;
        let from = if h.from == "none" {
            ""
        } else {
            h.from.as_str()
        };
        let ok = events.iter().any(|(f, t, a, r)| {
            (h.from.is_empty() || f == from)
                && t == &h.to
                && (h.actor.is_empty() || a == &h.actor)
                && r.contains(h.reason.as_str())
        });
        if !ok {
            let have: Vec<String> = events
                .iter()
                .map(|(f, t, a, r)| format!("{f}>{t} ({a}: {r})"))
                .collect();
            fails.push(format!(
                "series {} episode {} has no transition {h:?}; history: {have:?}",
                h.series, h.episode
            ));
        }
    }
    Ok(())
}
