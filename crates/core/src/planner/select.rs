//! The per-series pick (`select.go`).
#![allow(clippy::cast_precision_loss)] // counts are compared as floats, as in Go

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use super::gaveup::{DEAD_RELEASES_WHY, DownloadState};
use crate::gates::quote;
use crate::library::format_ranges;
use crate::rules::{Candidate, Decision, Engine};

/// The longest episode range read from one release; longer ranges are misparses.
pub const MAX_RANGE: u32 = 5000;

/// Go's rank of a group on no list.
pub const UNLISTED_GROUP: u32 = 1 << 30;

/// The whole episodes in `first..=last`, none when the range is inverted, too long or negative.
#[allow(clippy::cast_possible_truncation)]
fn whole_episodes(first: f64, last: f64) -> Vec<u32> {
    let (lo, hi) = (first.ceil() as i64, last.floor() as i64);
    if hi < lo || hi - lo > i64::from(MAX_RANGE) || lo < 0 {
        return Vec::new();
    }
    (lo..=hi).filter_map(|n| u32::try_from(n).ok()).collect()
}

/// The whole episodes a candidate holds in the series' numbering, and whether the name states
/// them (false when they were inferred from the series).
#[must_use]
pub fn episodes_of(c: &Candidate, series_episodes: Option<u32>) -> (Vec<u32>, bool) {
    let explicit = c.info.episodes.is_some();
    if let Some(e) = c.matched.episodes {
        return (whole_episodes(e.first, e.last), explicit);
    }
    let n = series_episodes.unwrap_or(0);
    if c.info.is_batch && n > 0 && n <= MAX_RANGE {
        return ((1..=n).collect(), false);
    }
    if !c.info.is_batch && n == 1 {
        return (vec![1], false);
    }
    (Vec::new(), false)
}

/// Whether a candidate's name has episode numbers that identification did not assign.
#[must_use]
pub fn unmatched_numbers(c: &Candidate) -> bool {
    c.info.episodes.is_some() && c.matched.episodes.is_none()
}

/// The whole episode numbers stated in the name, as parsed.
#[must_use]
pub fn name_episodes(c: &Candidate) -> Vec<u32> {
    c.info
        .episodes
        .map_or_else(Vec::new, |e| whole_episodes(e.first, e.last))
}

/// What `choose` reads of one series' plan.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Target {
    /// The series.
    pub series_id: i64,
    /// Its airing status.
    pub airing_status: String,
    /// Its episode count.
    pub episodes: Option<u32>,
    /// The wanted episodes, sorted, gave-up ones removed.
    pub wanted: Vec<u32>,
    /// Episodes the user asked for again.
    pub requested: BTreeSet<u32>,
    /// Episodes with a replacement.
    pub replace: BTreeSet<u32>,
    /// Episodes the planner gave up on.
    pub gave_up: BTreeSet<u32>,
}

/// The planner options `choose` reads (after Go's `defaults()`).
#[derive(Clone, Debug, PartialEq)]
pub struct ChooseOptions {
    /// The share of a batch's episodes that must be wanted.
    pub batch_min_coverage: f64,
    /// The worst group rank whose batch is preferred; 0 for any listed group.
    pub batch_max_group_rank: u32,
}

/// A candidate that may be picked (Go's `option`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Pickable {
    /// The candidate index.
    pub idx: usize,
    /// Every whole episode in the release, series numbering.
    pub eps: Vec<u32>,
    /// The wanted ones among `eps`.
    pub wanted: Vec<u32>,
    /// Whether it is a batch.
    pub batch: bool,
    /// Episodes stated in the name rather than inferred.
    pub explicit: bool,
    /// The rank in the rules bucket.
    pub rank: u32,
    /// The effective group rank.
    pub group: u32,
    /// Whether the group is on a list.
    pub listed: bool,
    /// Seeders.
    pub seeders: u32,
    /// The info hash.
    pub hash: String,
    /// Downloaded before; picked again for requested episodes.
    pub again: bool,
}

/// A pick with its reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The pick.
    pub opt: Pickable,
    /// Why.
    pub reason: String,
}

/// The outcome of `choose` for one series.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Selection {
    /// The picks, by first wanted episode then candidate index.
    pub picks: Vec<Choice>,
    /// The episodes the picks cover.
    pub covered: BTreeSet<u32>,
    /// The picked candidate indexes.
    pub picked: BTreeSet<usize>,
    /// A pick or skip reason by candidate index.
    pub why: BTreeMap<usize, String>,
}

fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

fn pct(f: f64) -> String {
    format!("{:.0}%", f * 100.0)
}

fn ranges(eps: &[u32]) -> String {
    format_ranges(eps)
}

type BucketKey = (i64, bool, u64, u64, bool);

/// The pickable candidates; notes in `why` why the other accepted ones are not.
fn options(
    rules: &Engine,
    t: &Target,
    cands: &[Candidate],
    res: &[Decision],
    dl: &BTreeMap<String, DownloadState>,
    why: &mut BTreeMap<usize, String>,
) -> Vec<Pickable> {
    let want: BTreeSet<u32> = t.wanted.iter().copied().collect();
    let mut best: BTreeMap<BucketKey, Pickable> = BTreeMap::new();
    for (i, c) in cands.iter().enumerate() {
        if !res[i].accepted {
            continue;
        }
        let before = dl.get(&c.release.info_hash).copied();
        let again = before.is_some();
        if let Some(st) = before
            && (st != DownloadState::Completed || t.requested.is_empty())
        {
            why.insert(i, format!("skipped: downloaded before ({})", st.as_str()));
            continue;
        }
        if !c.matched.identified {
            why.insert(
                i,
                format!(
                    "skipped: not identified with enough confidence ({:.2})",
                    c.matched.confidence
                ),
            );
            continue;
        }
        let (eps, explicit) = episodes_of(c, t.episodes);
        if eps.is_empty() {
            let mut w = "skipped: episodes unknown".to_owned();
            if unmatched_numbers(c) {
                w = format!(
                    "skipped: episodes unknown; the name's episode {} is not an episode of this series",
                    ranges(&name_episodes(c))
                );
            }
            why.insert(i, w);
            continue;
        }
        let batch = c.info.is_batch || eps.len() > 1;
        // A replacement swaps one file for one file: a batch does not cover it.
        let w: Vec<u32> = eps
            .iter()
            .copied()
            .filter(|e| want.contains(e) && (!batch || !t.replace.contains(e)))
            .collect();
        if w.is_empty() {
            let mut text = format!("skipped: episode {} not wanted", ranges(&eps));
            let gave: Vec<u32> = eps
                .iter()
                .copied()
                .filter(|e| t.gave_up.contains(e))
                .collect();
            if !gave.is_empty() {
                text = format!("skipped: episode {}: {DEAD_RELEASES_WHY}", ranges(&gave));
            }
            why.insert(i, text);
            continue;
        }
        // A completed release is fetched again only for episodes the user asked for again.
        if let Some(st) = before
            && !w.iter().any(|e| t.requested.contains(e))
        {
            why.insert(i, format!("skipped: downloaded before ({})", st.as_str()));
            continue;
        }
        let rank = rules.group_rank(t.series_id, &c.info.group);
        let o = Pickable {
            idx: i,
            eps,
            wanted: w,
            batch,
            explicit,
            rank: res[i].rank,
            group: rank.unwrap_or(UNLISTED_GROUP),
            listed: rank.is_some(),
            seeders: c.release.seeders,
            hash: c.release.info_hash.clone(),
            again,
        };
        let b = &res[i].bucket;
        let key = (
            b.series_id,
            b.has_episodes,
            b.first.to_bits(),
            b.last.to_bits(),
            b.batch,
        );
        if best.get(&key).is_some_and(|cur| cur.rank <= o.rank) {
            continue; // the rules already explain the lower rank
        }
        best.insert(key, o);
    }
    let mut out: Vec<Pickable> = best.into_values().collect();
    out.sort_by_key(|o| o.idx);
    out
}

/// Whether a batch's group is good enough for the batch to be preferred.
fn group_ok(rules: &Engine, opts: &ChooseOptions, series_id: i64, b: &Pickable) -> bool {
    if opts.batch_max_group_rank > 0 {
        return b.listed && b.group <= opts.batch_max_group_rank;
    }
    b.listed || rules.groups(series_id).is_empty()
}

/// Picks batches from `cands`, never one sharing an episode with `held` or an earlier pick,
/// each time the one adding the most wanted episodes not in `covered` (ties: better batch).
fn greedy(cands: &[Pickable], held: &[Pickable], covered: &BTreeSet<u32>) -> Vec<Pickable> {
    let mut cov = covered.clone();
    let mut taken = held.to_vec();
    let mut out = Vec::new();
    let mut used = BTreeSet::new();
    loop {
        let mut best: Option<(usize, usize)> = None;
        for (i, b) in cands.iter().enumerate() {
            if used.contains(&i) || overlapping(b, &taken).is_some() {
                continue;
            }
            let n = b.wanted.iter().filter(|e| !cov.contains(e)).count();
            if n == 0 {
                continue;
            }
            let better = match best {
                None => true,
                Some((bi, bn)) => n > bn || (n == bn && better_batch(b, &cands[bi])),
            };
            if better {
                best = Some((i, n));
            }
        }
        let Some((bi, _)) = best else {
            return out;
        };
        let b = cands[bi].clone();
        used.insert(bi);
        cov.extend(b.wanted.iter().copied());
        taken.push(b.clone());
        out.push(b);
    }
}

/// The candidate index of the first batch in `held` sharing an episode with `b`.
fn overlapping(b: &Pickable, held: &[Pickable]) -> Option<usize> {
    held.iter()
        .find(|h| {
            h.idx != b.idx
                && b.eps[0] <= h.eps[h.eps.len() - 1]
                && h.eps[0] <= b.eps[b.eps.len() - 1]
        })
        .map(|h| h.idx)
}

/// Orders two releases of the same episode from different buckets: stated episode numbers,
/// then [`better_batch`].
fn better_single(a: &Pickable, b: &Pickable) -> bool {
    if a.explicit != b.explicit {
        return a.explicit;
    }
    better_batch(a, b)
}

/// Orders batches: group rank, fewer unwanted episodes, rules rank, seeders, info hash.
fn better_batch(a: &Pickable, b: &Pickable) -> bool {
    if a.group != b.group {
        return a.group < b.group;
    }
    let (wa, wb) = (a.eps.len() - a.wanted.len(), b.eps.len() - b.wanted.len());
    if wa != wb {
        return wa < wb;
    }
    if a.rank != b.rank {
        return a.rank < b.rank;
    }
    if a.seeders != b.seeders {
        return a.seeders > b.seeders;
    }
    a.hash < b.hash
}

/// Picks `o` and marks its wanted episodes covered.
fn take(
    picks: &mut BTreeMap<usize, Choice>,
    covered: &mut BTreeSet<u32>,
    o: Pickable,
    mut reason: String,
) {
    if o.again {
        reason.push_str(" (downloaded before; requested again)");
    }
    covered.extend(o.wanted.iter().copied());
    picks.insert(o.idx, Choice { opt: o, reason });
}

/// Picks the releases of one series. It never picks two releases that share an episode.
///
/// 1. Finished series: batches whose episodes are mostly wanted and whose group is acceptable
///    are taken greedily; together they must cover `batch_min_coverage` of the wanted
///    episodes, else none is taken.
/// 2. The best single release of every wanted episode still uncovered.
/// 3. Batches that cover wanted episodes no pick covers yet, greedily; singles inside a batch
///    taken here are dropped.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn choose(
    rules: &Engine,
    opts: &ChooseOptions,
    t: &Target,
    cands: &[Candidate],
    res: &[Decision],
    dl: &BTreeMap<String, DownloadState>,
) -> Selection {
    let mut sel = Selection::default();
    let all = options(rules, t, cands, res, dl, &mut sel.why);

    let mut singles: BTreeMap<u32, Pickable> = BTreeMap::new();
    let mut batches: Vec<Pickable> = Vec::new();
    for o in all {
        if o.batch {
            batches.push(o);
            continue;
        }
        let e = o.eps[0];
        if let Some(cur) = singles.get(&e) {
            let text = format!("skipped: another release of episode {e} ranks higher");
            if !better_single(&o, cur) {
                sel.why.insert(o.idx, text);
                continue;
            }
            sel.why.insert(cur.idx, text);
        }
        singles.insert(e, o);
    }

    let mut picks: BTreeMap<usize, Choice> = BTreeMap::new();
    let mut batch_why: BTreeMap<usize, String> = BTreeMap::new();
    let need = opts.batch_min_coverage;
    let n_wanted = t.wanted.len();

    // 1. Preferred batches.
    if t.airing_status == "FINISHED" {
        let mut good = Vec::new();
        for b in &batches {
            let eff = b.wanted.len() as f64 / b.eps.len() as f64;
            if eff < need {
                batch_why.insert(
                    b.idx,
                    format!(
                        "only {} of its {} episodes are wanted ({}, need {})",
                        b.wanted.len(),
                        b.eps.len(),
                        pct(eff),
                        pct(need)
                    ),
                );
            } else if !group_ok(rules, opts, t.series_id, b) {
                batch_why.insert(
                    b.idx,
                    format!(
                        "group {} is not ranked high enough to prefer its batch",
                        quote(&cands[b.idx].info.group)
                    ),
                );
            } else {
                good.push(b.clone());
            }
        }
        let chosen = greedy(&good, &[], &BTreeSet::new());
        let cov: usize = chosen.iter().map(|b| b.wanted.len()).sum();
        if n_wanted > 0 && cov as f64 / n_wanted as f64 >= need {
            for b in chosen {
                let text = format!(
                    "picked: batch covers {} of {} wanted episodes ({}); series finished",
                    b.wanted.len(),
                    n_wanted,
                    pct(b.wanted.len() as f64 / n_wanted as f64)
                );
                take(&mut picks, &mut sel.covered, b, text);
            }
        } else {
            for b in &good {
                batch_why.insert(
                    b.idx,
                    format!(
                        "batches cover only {cov} of {n_wanted} wanted episodes (need {})",
                        pct(need)
                    ),
                );
            }
        }
    } else {
        for b in &batches {
            batch_why.insert(
                b.idx,
                "series is not finished, singles are preferred".to_owned(),
            );
        }
    }

    // 2. Singles.
    for e in &t.wanted {
        let Some(s) = singles.get(e) else { continue };
        if sel.covered.contains(e) {
            sel.why.insert(
                s.idx,
                format!("skipped: episode {e} is covered by a picked batch"),
            );
            continue;
        }
        take(
            &mut picks,
            &mut sel.covered,
            s.clone(),
            format!("picked: best release of episode {e}"),
        );
    }

    // 3. Gap-filling batches.
    let mut held: Vec<Pickable> = picks
        .values()
        .filter(|c| c.opt.batch)
        .map(|c| c.opt.clone())
        .collect();
    loop {
        let rest: Vec<Pickable> = batches
            .iter()
            .filter(|b| !picks.contains_key(&b.idx))
            .cloned()
            .collect();
        let next = greedy(&rest, &held, &sel.covered);
        let Some(b) = next.into_iter().next() else {
            break;
        };
        let fills: Vec<u32> = b
            .wanted
            .iter()
            .copied()
            .filter(|e| !sel.covered.contains(e))
            .collect();
        let dropped: Vec<usize> = picks
            .iter()
            .filter(|(_, c)| !c.opt.batch && b.eps.contains(&c.opt.eps[0]))
            .map(|(idx, _)| *idx)
            .collect();
        for idx in &dropped {
            if let Some(c) = picks.remove(idx) {
                sel.why.insert(
                    *idx,
                    format!(
                        "skipped: episode {} comes with the batch {}",
                        c.opt.eps[0],
                        quote(&cands[b.idx].release.title)
                    ),
                );
            }
        }
        let replaced = dropped.len();
        let mut reason = format!(
            "picked: batch fills episodes {} that no other release covers",
            ranges(&fills)
        );
        if replaced > 0 {
            let _ = write!(
                reason,
                " (replaces {replaced} single {})",
                plural(replaced, "release", "releases")
            );
        }
        held.push(b.clone());
        take(&mut picks, &mut sel.covered, b, reason);
    }

    for b in &batches {
        if picks.contains_key(&b.idx) {
            continue;
        }
        let mut why: Vec<String> = Vec::new();
        if let Some(w) = batch_why.get(&b.idx).filter(|w| !w.is_empty()) {
            why.push(w.clone());
        }
        if let Some(over) = overlapping(b, &held) {
            why.push(format!(
                "overlaps the picked batch {}",
                quote(&cands[over].release.title)
            ));
        } else if b.wanted.iter().all(|e| sel.covered.contains(e)) {
            why.push("its wanted episodes are covered by other picks".to_owned());
        }
        sel.why
            .insert(b.idx, format!("skipped: {}", why.join("; ")));
    }

    for (idx, c) in picks {
        sel.picked.insert(idx);
        sel.why.insert(idx, c.reason.clone());
        sel.picks.push(c);
    }
    sel.picks.sort_by_key(|c| (c.opt.wanted[0], c.opt.idx));
    sel
}
