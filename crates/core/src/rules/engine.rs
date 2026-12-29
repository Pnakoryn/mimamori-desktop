//! The engine: filtering, buckets, ranking and the reasons for every verdict. Ported from
//! mimamori's `internal/rules` (`engine.go`, `rank.go`, `quality.go`).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::text::go_lower;
use super::{
    Action, Candidate, Criterion, Error, MediaClass, MediaConfig, Ranking, Rule, StoredRule,
    format_resolution, format_size, parse_resolution,
};
use crate::release::Info;

/// Reads one media score of a classified release.
type Score = fn(&MediaClass) -> u32;

/// The rank of a group on no list.
const UNLISTED: u32 = 1 << 30;

/// Where a series' group lock came from. An `Unlocked` lock is no lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockOrigin {
    /// Set by the airing schedule.
    Schedule,
    /// Set by a download.
    Download,
    /// Inferred from the files on disk.
    Inferred,
    /// Set by the owner.
    Manual,
    /// The owner removed the lock.
    Unlocked,
}

impl LockOrigin {
    /// The origin named `s` (exactly).
    #[must_use]
    pub fn parse(s: &str) -> Option<LockOrigin> {
        Some(match s {
            "schedule" => LockOrigin::Schedule,
            "download" => LockOrigin::Download,
            "inferred" => LockOrigin::Inferred,
            "manual" => LockOrigin::Manual,
            "unlocked" => LockOrigin::Unlocked,
            _ => return None,
        })
    }

    /// The origin's name as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LockOrigin::Schedule => "schedule",
            LockOrigin::Download => "download",
            LockOrigin::Inferred => "inferred",
            LockOrigin::Manual => "manual",
            LockOrigin::Unlocked => "unlocked",
        }
    }
}

/// A series locked to a release group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupLock {
    /// The release group.
    pub group: String,
    /// Where the lock came from.
    pub origin: LockOrigin,
}

/// A release the owner blocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedRelease {
    /// The release title.
    pub title: String,
    /// When it was blocked, Unix seconds.
    pub blocked_at: i64,
    /// What blocked it.
    pub blocked_by: String,
}

/// A place on a group priority list; series 0 is the global list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupPriority {
    /// The release group.
    pub group: String,
    /// Lower is better.
    pub rank: i32,
    /// The series the list belongs to, 0 for the global list.
    pub series_id: i64,
}

/// Groups the candidates that compete with each other.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bucket {
    /// The series.
    pub series_id: i64,
    /// False when the name has no episode numbers (movies, season packs); `first` and
    /// `last` are then 0.
    pub has_episodes: bool,
    /// The first episode.
    pub first: f64,
    /// The last episode.
    pub last: f64,
    /// Whether the release is a batch.
    pub batch: bool,
}

impl Bucket {
    /// The bucket a candidate ranks in.
    #[must_use]
    pub fn of(c: &Candidate) -> Bucket {
        let mut b = Bucket {
            series_id: c.matched.series_id,
            has_episodes: false,
            first: 0.0,
            last: 0.0,
            batch: c.info.is_batch,
        };
        if let Some(e) = c.episodes() {
            b.has_episodes = true;
            b.first = e.first;
            b.last = e.last;
        }
        b
    }
}

/// What became of a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The best of its bucket.
    Picked,
    /// Accepted, but not the best.
    Skipped,
    /// Filtered out.
    Rejected,
}

impl Verdict {
    /// The verdict as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Picked => "picked",
            Verdict::Skipped => "skipped",
            Verdict::Rejected => "rejected",
        }
    }
}

/// The engine's decision on one candidate (mimamori's `Result`).
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// The bucket the candidate ranks in.
    pub bucket: Bucket,
    /// Whether the candidate passed the filters.
    pub accepted: bool,
    /// The 1-based place among the accepted candidates of the bucket, 0 when rejected.
    pub rank: u32,
    /// The number of accepted candidates in the bucket, 0 when rejected.
    pub of: u32,
    /// Human-readable reasons.
    pub reasons: Vec<String>,
}

impl Decision {
    /// The best of a bucket is picked, the other accepted ones are skipped. A planner may
    /// overrule it (a batch covering the episodes).
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        if !self.accepted {
            Verdict::Rejected
        } else if self.rank == 1 {
            Verdict::Picked
        } else {
            Verdict::Skipped
        }
    }
}

/// `1st`, `2nd`, `11th`, `121st`.
#[must_use]
pub fn ordinal(n: u32) -> String {
    let suffix = if (11..=13).contains(&(n % 100)) {
        "th"
    } else {
        match n % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        }
    };
    format!("{n}{suffix}")
}

/// Go's `strings.EqualFold` on trimmed strings, per rune.
fn equal_fold(a: &str, b: &str) -> bool {
    let mut left = a.trim().chars();
    let mut right = b.trim().chars();
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(p), Some(q)) => {
                if p != q
                    && !(p.to_lowercase().eq(q.to_lowercase())
                        || p.to_uppercase().eq(q.to_uppercase()))
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// `YYYY-MM-DD` of Unix seconds, UTC.
#[must_use]
pub fn utc_date(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The effective rank of a group for a series: the series' own list first, then the global
/// list (ranks shifted behind it), then unlisted.
#[derive(Debug, Clone, Default)]
struct GroupIndex {
    global: BTreeMap<String, u32>,
    per_series: BTreeMap<i64, BTreeMap<String, u32>>,
    /// Each list's names as written, in rank order (0 = global).
    names: BTreeMap<i64, Vec<String>>,
}

impl GroupIndex {
    fn new(gs: &[GroupPriority]) -> GroupIndex {
        let mut gi = GroupIndex::default();
        let mut sorted: Vec<&GroupPriority> = gs.iter().collect();
        sorted.sort_by_key(|g| g.rank);
        for g in sorted {
            let name = go_lower(g.group.trim());
            if name.is_empty() {
                continue;
            }
            let m = if g.series_id == 0 {
                &mut gi.global
            } else {
                gi.per_series.entry(g.series_id).or_default()
            };
            if !m.contains_key(&name) {
                let n = u32::try_from(m.len() + 1).unwrap_or(UNLISTED - 1);
                m.insert(name, n);
                gi.names
                    .entry(g.series_id)
                    .or_default()
                    .push(g.group.trim().to_owned());
            }
        }
        gi
    }

    /// The effective rank and whether it came from the series override.
    fn rank(&self, series_id: i64, group: &str) -> (u32, bool) {
        let name = go_lower(group.trim());
        if name.is_empty() {
            return (UNLISTED, false);
        }
        let own = self.per_series.get(&series_id);
        if let Some(r) = own.and_then(|m| m.get(&name)) {
            return (*r, true);
        }
        if let Some(r) = self.global.get(&name) {
            let shift = own.map_or(0, |m| u32::try_from(m.len()).unwrap_or(0));
            return (shift + r, false);
        }
        (UNLISTED, false)
    }
}

/// A candidate's value for every criterion, computed once per bucket.
#[derive(Debug)]
struct RankKey {
    idx: usize,
    prefer: Vec<bool>,
    group: String,
    group_rk: u32,
    group_own: bool,
    media: MediaClass,
    res: u32,
    res_rk: u32,
    version: u32,
    trusted: bool,
    seeders: u32,
    /// Per episode, 0 unknown.
    size: f64,
    median: f64,
    size_dist: f64,
    hash: String,
    title: String,
}

impl RankKey {
    fn blank() -> RankKey {
        RankKey {
            idx: 0,
            prefer: Vec::new(),
            group: String::new(),
            group_rk: UNLISTED,
            group_own: false,
            media: MediaClass::default(),
            res: 0,
            res_rk: 0,
            version: 0,
            trusted: false,
            seeders: 0,
            size: 0.0,
            median: 0.0,
            size_dist: f64::INFINITY,
            hash: String::new(),
            title: String::new(),
        }
    }
}

fn cmp_bool(a: bool, b: bool) -> Ordering {
    b.cmp(&a) // true first
}

fn cmp_f(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

fn matched(b: bool) -> &'static str {
    if b { "matched" } else { "not matched" }
}

fn trusted(b: bool) -> &'static str {
    if b { "trusted" } else { "not trusted" }
}

fn group_rank_text(k: &RankKey) -> String {
    if k.group_rk == UNLISTED {
        "unlisted".to_owned()
    } else {
        k.group_rk.to_string()
    }
}

fn group_name(k: &RankKey) -> String {
    let mut name = if k.group.is_empty() {
        "no group".to_owned()
    } else {
        k.group.clone()
    };
    if k.group_own {
        name.push_str(", series list");
    }
    name
}

fn size_or_unknown(b: f64) -> String {
    if b <= 0.0 {
        "unknown".to_owned()
    } else {
        format_size(b)
    }
}

fn subs_why(k: &RankKey) -> &str {
    if k.media.subs_why.is_empty() {
        "not hardsubbed"
    } else {
        &k.media.subs_why
    }
}

/// Evaluates candidates against a fixed rule set, group priority and ranking.
///
/// Rules filters and ranks candidate releases. It generalises Taiga's feed filters,
/// re-derived from their description rather than Taiga's code, and adds a ranking Taiga does
/// not have. Evaluation has two phases.
///
/// Filtering looks at one candidate at a time. Enabled rules whose scope covers the
/// candidate's series run by priority (highest first):
/// - discard: a match rejects the candidate. Every matching discard rule is reported.
/// - select: the select rules in scope form an allow-list. When at least one applies to the
///   series, a candidate that matches none of them is rejected. With no select rule in scope
///   everything that is not discarded passes, because the wanted calculator already limits
///   the search to monitored series and missing episodes.
/// - prefer, scoped to series IDs ("strong", as in Taiga): a requirement for those series; a
///   candidate that does not match is rejected even when no candidate matches.
/// - prefer, global ("soft"): never rejects; it is the first ranking criterion.
///
/// Discard wins over select. Because filtering never looks at other candidates, adding a
/// discard rule can only add rejections. (Taiga's soft prefer discards the non-matching
/// items when some item matches; that makes one discard rule able to revive another item,
/// which is why soft prefer ranks here instead.)
///
/// Ranking orders the accepted candidates of each [`Bucket`] (same series, same episode
/// range, batch or not) by the configured criteria, compared lexicographically: soft prefer
/// rules, group priority (per-series list, then the global list, then unlisted groups),
/// resolution preference, version, trusted uploader, seeders, and closeness of the
/// per-episode size to the bucket's median at that resolution. Info hash, title and input
/// position break the remaining ties, so the order is total and deterministic.
///
/// A series locked to a release group (origin not `unlocked`) rejects every candidate of
/// another group with the reason `locked to <group>`; airing, backfill, batches and upgrades
/// all pass through this filter.
///
/// Every [`Decision`] carries human-readable reasons.
#[derive(Debug, Clone)]
pub struct Engine {
    /// Enabled, by priority (highest first), then ID.
    rules: Vec<Rule>,
    /// The soft prefer rules among them, same order.
    soft: Vec<Rule>,
    groups: GroupIndex,
    ranking: Vec<Criterion>,
    res_rank: BTreeMap<u32, u32>,
    media: MediaConfig,
    locks: BTreeMap<i64, GroupLock>,
    /// By series ID and lower-case info hash.
    blocked: BTreeMap<i64, BTreeMap<String, BlockedRelease>>,
}

impl Engine {
    /// Compiles the rules and builds an engine. Any invalid rule is an error: running
    /// without one of the user's discard rules could download what they excluded.
    ///
    /// # Errors
    /// An invalid ranking, else the first rule that does not compile (disabled ones too).
    pub fn new(rs: &[StoredRule], groups: &[GroupPriority], rk: &Ranking) -> Result<Engine, Error> {
        rk.validate()?;
        let rk = rk.clone().with_media();
        let mut rules = Vec::new();
        for sr in rs {
            let r = Rule::compile(sr)?;
            if r.enabled {
                rules.push(r);
            }
        }
        rules.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.id.cmp(&b.id)));
        let soft = rules
            .iter()
            .filter(|r| r.action == Action::Prefer && !r.strong())
            .cloned()
            .collect();
        let mut res_rank = BTreeMap::new();
        for s in &rk.resolutions {
            if let Ok(h) = parse_resolution(s) {
                let next = u32::try_from(res_rank.len() + 1).unwrap_or(u32::MAX);
                res_rank.entry(h).or_insert(next);
            }
        }
        Ok(Engine {
            rules,
            soft,
            groups: GroupIndex::new(groups),
            ranking: rk.criteria.clone(),
            res_rank,
            media: rk.media.unwrap_or_default(),
            locks: BTreeMap::new(),
            blocked: BTreeMap::new(),
        })
    }

    /// The engine with the releases the owner blocked rejected (by series, then lower-case
    /// info hash).
    #[must_use]
    pub fn with_blocked(
        mut self,
        blocked: BTreeMap<i64, BTreeMap<String, BlockedRelease>>,
    ) -> Engine {
        self.blocked = blocked;
        self
    }

    /// The engine with the given group locks enforced.
    #[must_use]
    pub fn with_group_locks(mut self, locks: BTreeMap<i64, GroupLock>) -> Engine {
        self.locks = locks;
        self
    }

    /// The release group a series is locked to; `None` without a lock or with an
    /// `unlocked` one.
    #[must_use]
    pub fn locked_group(&self, series_id: i64) -> Option<&str> {
        self.locks
            .get(&series_id)
            .filter(|l| l.origin != LockOrigin::Unlocked)
            .map(|l| l.group.as_str())
    }

    /// The series' locked group when `group` differs from it (trimmed, ignoring case).
    #[must_use]
    pub fn off_lock(&self, series_id: i64, group: &str) -> Option<&str> {
        self.locked_group(series_id)
            .filter(|locked| !equal_fold(group, locked))
    }

    /// Filters and ranks `cands`. The decisions are in the same order as `cands`.
    #[must_use]
    pub fn evaluate(&self, cands: &[Candidate]) -> Vec<Decision> {
        let mut res: Vec<Decision> = cands.iter().map(|c| self.filter(c)).collect();
        let mut buckets: Vec<(Bucket, Vec<usize>)> = Vec::new();
        for (i, r) in res.iter().enumerate() {
            if !r.accepted {
                continue;
            }
            match buckets.iter_mut().find(|(b, _)| *b == r.bucket) {
                Some((_, idx)) => idx.push(i),
                None => buckets.push((r.bucket, vec![i])),
            }
        }
        for (_, idx) in &buckets {
            self.rank(cands, idx, &mut res);
        }
        res
    }

    fn filter(&self, c: &Candidate) -> Decision {
        let mut rejects: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let (mut select_in_scope, mut selected) = (false, false);
        for rule in &self.rules {
            if !rule.in_scope(c) {
                continue;
            }
            let (ok, why) = rule.matches(c);
            let why = why.join(", ");
            match rule.action {
                Action::Discard if ok => {
                    rejects.push(format!("rejected: {} ({why})", rule.name));
                }
                Action::Select => {
                    select_in_scope = true;
                    if ok {
                        selected = true;
                        notes.push(format!("selected: {} ({why})", rule.name));
                    }
                }
                Action::Prefer if ok => {
                    notes.push(format!("preferred: {} ({why})", rule.name));
                }
                Action::Prefer if rule.strong() => {
                    rejects.push(format!("rejected: {} not met ({why})", rule.name));
                }
                Action::Discard | Action::Prefer => {}
            }
        }
        let sid = c.matched.series_id;
        if let Some(why) = self.media.for_series(sid).classify(&c.info).reject
            && !why.is_empty()
        {
            rejects.push(format!("rejected: {why} (media policy: reject)"));
        }
        if let Some(locked) = self.off_lock(sid, &c.info.group) {
            rejects.push(format!("locked to {locked}"));
        }
        if let Some(b) = self
            .blocked
            .get(&sid)
            .and_then(|m| m.get(&go_lower(&c.release.info_hash)))
        {
            rejects.push(format!("blocked by you on {}", utc_date(b.blocked_at)));
        }
        if select_in_scope && !selected {
            rejects.push("rejected: not selected by any select rule".to_owned());
        }
        let accepted = rejects.is_empty();
        Decision {
            bucket: Bucket::of(c),
            accepted,
            rank: 0,
            of: 0,
            reasons: if accepted { notes } else { rejects },
        }
    }

    /// The place of a frame height in the preferred resolutions (1 = best); unlisted
    /// heights share the place after the last.
    #[must_use]
    pub fn resolution_rank(&self, height: u32) -> u32 {
        self.res_rank
            .get(&height)
            .copied()
            .unwrap_or_else(|| u32::try_from(self.res_rank.len() + 1).unwrap_or(u32::MAX))
    }

    /// How many preferred resolutions the ranking lists.
    #[must_use]
    pub fn resolutions(&self) -> usize {
        self.res_rank.len()
    }

    /// The effective group priority list of a series, best first: its own list, then the
    /// global list without the groups already named. `groups(0)` is the global list.
    #[must_use]
    pub fn groups(&self, series_id: i64) -> Vec<String> {
        let mut out = Vec::new();
        if series_id != 0 {
            out.extend(
                self.groups
                    .names
                    .get(&series_id)
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        let own = self.groups.per_series.get(&series_id);
        for g in self.groups.names.get(&0).into_iter().flatten() {
            let dup = own.is_some_and(|m| m.contains_key(&go_lower(g)));
            if !dup || series_id == 0 {
                out.push(g.clone());
            }
        }
        out
    }

    /// A group's effective rank for a series (1 = most preferred); `None` when the group is
    /// on neither the series' nor the global list.
    #[must_use]
    pub fn group_rank(&self, series_id: i64, group: &str) -> Option<u32> {
        let (r, _) = self.groups.rank(series_id, group);
        (r != UNLISTED).then_some(r)
    }

    fn keys(&self, cands: &[Candidate], idx: &[usize]) -> Vec<RankKey> {
        let mut ks: Vec<RankKey> = idx
            .iter()
            .map(|&ci| {
                let c = &cands[ci];
                let sid = c.matched.series_id;
                let mut k = RankKey::blank();
                k.idx = ci;
                k.group.clone_from(&c.info.group);
                k.res = c.info.resolution;
                k.version = c.info.version;
                k.trusted = c.release.trusted;
                k.seeders = c.release.seeders;
                k.size = c.size_per_episode();
                k.hash.clone_from(&c.release.info_hash);
                k.title.clone_from(&c.release.title);
                k.media = self.media.for_series(sid).classify(&c.info);
                (k.group_rk, k.group_own) = self.groups.rank(sid, &c.info.group);
                k.res_rk = self.resolution_rank(k.res);
                k.prefer = self.soft.iter().map(|r| r.matches(c).0).collect();
                k
            })
            .collect();
        let mut by_res: BTreeMap<u32, Vec<f64>> = BTreeMap::new();
        for k in &ks {
            if k.size > 0.0 {
                by_res.entry(k.res).or_default().push(k.size);
            }
        }
        let medians: BTreeMap<u32, f64> = by_res
            .into_iter()
            .map(|(res, mut sizes)| {
                sizes.sort_by(f64::total_cmp);
                let n = sizes.len();
                let m = if n % 2 == 1 {
                    sizes[n / 2]
                } else {
                    f64::midpoint(sizes[n / 2 - 1], sizes[n / 2])
                };
                (res, m)
            })
            .collect();
        for k in &mut ks {
            if k.size > 0.0 {
                k.median = medians[&k.res];
                k.size_dist = (k.size / k.median).ln().abs();
            }
        }
        ks
    }

    /// Orders two keys (`Less` when `a` ranks before `b`) and names the criterion that
    /// decided (`None` for the tiebreak).
    fn compare(&self, a: &RankKey, b: &RankKey) -> (Ordering, Option<Criterion>) {
        for &c in &self.ranking {
            let d = match c {
                Criterion::Prefer => a
                    .prefer
                    .iter()
                    .zip(&b.prefer)
                    .map(|(&x, &y)| cmp_bool(x, y))
                    .find(|d| d.is_ne())
                    .unwrap_or(Ordering::Equal),
                Criterion::Audio => a.media.audio.cmp(&b.media.audio),
                Criterion::Subtitles => a.media.subs.cmp(&b.media.subs),
                Criterion::Codec => a.media.codec.cmp(&b.media.codec),
                Criterion::BitDepth => a.media.depth.cmp(&b.media.depth),
                Criterion::Source => a.media.source.cmp(&b.media.source),
                Criterion::Group => a.group_rk.cmp(&b.group_rk),
                Criterion::Resolution => a.res_rk.cmp(&b.res_rk),
                Criterion::Version => b.version.cmp(&a.version),
                Criterion::Trusted => cmp_bool(a.trusted, b.trusted),
                Criterion::Seeders => b.seeders.cmp(&a.seeders),
                Criterion::Size => cmp_f(a.size_dist, b.size_dist),
            };
            if d.is_ne() {
                return (d, Some(c));
            }
        }
        let d = a
            .hash
            .as_bytes()
            .cmp(b.hash.as_bytes())
            .then_with(|| a.title.as_bytes().cmp(b.title.as_bytes()))
            .then_with(|| a.idx.cmp(&b.idx));
        (d, None)
    }

    /// Sorts one bucket and writes rank and reasons into `res`.
    fn rank(&self, cands: &[Candidate], idx: &[usize], res: &mut [Decision]) {
        let mut ks = self.keys(cands, idx);
        ks.sort_by(|a, b| self.compare(a, b).0);
        let n = ks.len();
        let of = u32::try_from(n).unwrap_or(u32::MAX);
        for pos in 0..n {
            let r = &mut res[ks[pos].idx];
            r.rank = u32::try_from(pos + 1).unwrap_or(u32::MAX);
            r.of = of;
            let mut head = format!("ranked {} of {n}", ordinal(r.rank));
            let why = match (n, pos) {
                (1, _) => String::new(),
                (_, 0) => self.explain(&ks[0], &ks[1]),
                _ => self.explain(&ks[pos], &ks[pos - 1]),
            };
            if !why.is_empty() {
                let _ = write!(head, ": {why}");
            }
            let mut reasons = vec![head];
            reasons.extend(self.lower_reasons(&ks[pos], &ks[0], pos));
            reasons.append(&mut r.reasons);
            r.reasons = reasons;
        }
    }

    /// Says why `x` and `y` are ordered as they are, from `x`'s side.
    fn explain(&self, x: &RankKey, y: &RankKey) -> String {
        self.explain_by(self.compare(x, y).1, x, y)
    }

    /// Says how `x` and `y` differ on a criterion (`None` = tiebreak), from `x`'s side.
    fn explain_by(&self, c: Option<Criterion>, x: &RankKey, y: &RankKey) -> String {
        let (xm, ym) = (&x.media, &y.media);
        match c {
            Some(Criterion::Prefer) => {
                for (i, rule) in self.soft.iter().enumerate() {
                    if x.prefer[i] != y.prefer[i] {
                        return format!(
                            "prefer rule {} {} vs {}",
                            super::quote(&rule.name),
                            matched(x.prefer[i]),
                            matched(y.prefer[i])
                        );
                    }
                }
            }
            Some(Criterion::Audio) => {
                return format!("audio: {} vs {}", xm.audio_why, ym.audio_why);
            }
            Some(Criterion::Subtitles) => {
                return format!("subtitles: {} vs {}", subs_why(x), subs_why(y));
            }
            Some(Criterion::Codec) => {
                return format!("codec preference: {} vs {}", xm.codec_why, ym.codec_why);
            }
            Some(Criterion::BitDepth) => {
                return format!("bit depth preference: {} vs {}", xm.depth_why, ym.depth_why);
            }
            Some(Criterion::Source) => {
                return format!("source preference: {} vs {}", xm.source_why, ym.source_why);
            }
            Some(Criterion::Group) => {
                return format!(
                    "group rank {} vs {} ({} vs {})",
                    group_rank_text(x),
                    group_rank_text(y),
                    group_name(x),
                    group_name(y)
                );
            }
            Some(Criterion::Resolution) => {
                return format!(
                    "resolution {} vs {} (preference {} vs {})",
                    format_resolution(x.res),
                    format_resolution(y.res),
                    self.res_pref(x),
                    self.res_pref(y)
                );
            }
            Some(Criterion::Version) => {
                return format!("version v{} vs v{}", x.version, y.version);
            }
            Some(Criterion::Trusted) => {
                return format!("{} vs {}", trusted(x.trusted), trusted(y.trusted));
            }
            Some(Criterion::Seeders) => {
                return format!("seeders {} vs {}", x.seeders, y.seeders);
            }
            Some(Criterion::Size) => {
                return format!(
                    "size per episode {} vs {} (median {})",
                    size_or_unknown(x.size),
                    size_or_unknown(y.size),
                    format_size(x.median.max(y.median))
                );
            }
            None => {}
        }
        "tie on every criterion, ordered by info hash".to_owned()
    }

    fn res_pref(&self, k: &RankKey) -> String {
        if usize::try_from(k.res_rk).is_ok_and(|r| r > self.res_rank.len()) {
            "unlisted".to_owned()
        } else {
            k.res_rk.to_string()
        }
    }

    /// Names what puts `k` below the bucket's best on each media criterion in use:
    /// `ranked lower: English dub`. The winner has none.
    fn lower_reasons(&self, k: &RankKey, best: &RankKey, pos: usize) -> Vec<String> {
        if pos == 0 {
            return Vec::new();
        }
        let checks: [(Criterion, Score, &str); 5] = [
            (Criterion::Audio, |m| m.audio, &k.media.audio_why),
            (Criterion::Subtitles, |m| m.subs, &k.media.subs_why),
            (Criterion::Codec, |m| m.codec, &k.media.codec_why),
            (Criterion::BitDepth, |m| m.depth, &k.media.depth_why),
            (Criterion::Source, |m| m.source, &k.media.source_why),
        ];
        checks
            .into_iter()
            .filter(|(c, score, why)| {
                self.ranking.contains(c) && !why.is_empty() && score(&best.media) < score(&k.media)
            })
            .map(|(_, _, why)| format!("ranked lower: {why}"))
            .collect()
    }

    /// Orders two parsed releases of a series by the quality criteria of the configured
    /// ranking (audio, subtitles, group, resolution, codec, bit depth, source, version), in
    /// its order. `Less` when `a` is better than `b`, `Equal` when they rank the same on
    /// every one of them. The text says what decided, from `a`'s side
    /// (`resolution 1080p vs 720p (preference 1 vs 2)`); it is empty for `Equal`. A strict,
    /// fixed order: an upgrade chain along it cannot come back to where it started.
    #[must_use]
    pub fn compare_quality(&self, series_id: i64, a: &Info, b: &Info) -> (Ordering, String) {
        let (ka, kb) = (
            self.quality_key(series_id, a),
            self.quality_key(series_id, b),
        );
        for &c in &self.ranking {
            let d = match c {
                Criterion::Audio => ka.media.audio.cmp(&kb.media.audio),
                Criterion::Subtitles => ka.media.subs.cmp(&kb.media.subs),
                Criterion::Codec => ka.media.codec.cmp(&kb.media.codec),
                Criterion::BitDepth => ka.media.depth.cmp(&kb.media.depth),
                Criterion::Source => ka.media.source.cmp(&kb.media.source),
                Criterion::Group => ka.group_rk.cmp(&kb.group_rk),
                Criterion::Resolution => ka.res_rk.cmp(&kb.res_rk),
                Criterion::Version => kb.version.cmp(&ka.version),
                // The others do not describe the file.
                _ => Ordering::Equal,
            };
            if d.is_ne() {
                return (d, self.explain_by(Some(c), &ka, &kb));
            }
        }
        (Ordering::Equal, String::new())
    }

    fn quality_key(&self, series_id: i64, info: &Info) -> RankKey {
        let mut k = RankKey::blank();
        k.group.clone_from(&info.group);
        k.res = info.resolution;
        k.version = info.version.max(1);
        k.media = self.media.for_series(series_id).classify(info);
        (k.group_rk, k.group_own) = self.groups.rank(series_id, &info.group);
        k.res_rk = self.resolution_rank(info.resolution);
        k
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_send_sync<T: Send + Sync>() {}

    #[test]
    fn engine_is_send_and_sync() {
        is_send_sync::<Engine>();
    }

    #[test]
    fn a_rejected_candidate_has_no_rank() {
        let e = Engine::new(&[], &[], &Ranking::default()).expect("engine");
        let locks = BTreeMap::from([(
            0,
            GroupLock {
                group: "A".to_owned(),
                origin: LockOrigin::Manual,
            },
        )]);
        let e = e.with_group_locks(locks);
        let mut c = Candidate::default();
        c.info.group = "B".to_owned();
        let d = e.evaluate(&[c]);
        assert_eq!((d[0].accepted, d[0].rank, d[0].of), (false, 0, 0));
        assert_eq!(d[0].verdict(), Verdict::Rejected);
        assert_eq!(d[0].reasons, ["locked to A"]);
    }

    #[test]
    fn dates_are_utc() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_791_720_000), "2026-10-11");
        assert_eq!(utc_date(-1), "1969-12-31");
    }
}
