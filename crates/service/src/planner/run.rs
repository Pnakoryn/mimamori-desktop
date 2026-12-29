//! The state of one `Planner::plan` call (Go's `run`): load, known, add, the feeds, finish
//! and the run caps.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

use mimamori_core::gates::{self, quote};
use mimamori_core::planner::{
    self as core, ChooseOptions, DownloadState, GaveUp, choose, episodes_of, gave_up_episodes,
    may_give_up, name_episodes, search_text, unmatched_numbers,
};
use mimamori_core::recognition::Match;
use mimamori_core::release::{self, Info};
use mimamori_core::rules::{self, Verdict};
use mimamori_core::wanted::format_ranges;
use mimamori_core::wanted::{Reason, Report};
use rusqlite::Connection;

use super::{
    Attention, Error, Held, Mode, Pick, Plan, Planner, Purpose, QueryLog, Request, Unresolved,
    describe_query, release_match, series_title,
};
use crate::source::{self, Query, Source};
use crate::store::{self, SearchState, SeriesRow};

/// A series with wanted episodes.
#[allow(clippy::struct_excessive_bools)] // the backfill outcome flags, as in Go
struct Target {
    series: SeriesRow,
    title: String,
    /// Sorted, gave-up episodes removed.
    wanted: Vec<u32>,
    /// Wanted episodes the user asked for again.
    requested: BTreeSet<u32>,
    gave_up: BTreeSet<u32>,
    /// Indices into `Run::cands`.
    cands: Vec<usize>,
    /// The stored backfill state, or the one this pass wrote.
    state: Option<SearchState>,
    // The backfill outcome.
    searched: bool,
    queries: usize,
    backed_off: bool,
    no_budget: bool,
    source_down: bool,
    next: Option<i64>,
}

/// A release kept for a target series.
struct Cand {
    release: source::Release,
    info: Info,
    matched: Match,
    seeders_unknown: bool,
}

fn lower(s: &str) -> String {
    s.trim().to_lowercase()
}

fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

fn count(n: i64) -> u32 {
    u32::try_from(n.max(0)).unwrap_or(u32::MAX)
}

pub(super) fn rules_series(s: &SeriesRow) -> rules::Series {
    rules::Series {
        id: s.id,
        title_romaji: s.title_romaji.clone(),
        format: s.format.clone(),
        airing_status: s.airing_status.clone(),
        list_status: s.list_status.clone(),
        episodes: s.episodes,
        progress: s.progress,
    }
}

/// A source's release as the rules engine reads it.
pub(super) fn rules_release(r: &source::Release) -> rules::Release {
    rules::Release {
        source: r.source.clone(),
        info_hash: r.info_hash.clone(),
        title: r.title.clone(),
        category: r.category.clone(),
        size: u64::try_from(r.size).unwrap_or(0),
        seeders: count(r.seeders),
        leechers: count(r.leechers),
        downloads: count(r.downloads),
        trusted: r.trusted,
        remake: r.remake,
    }
}

fn rules_candidate(c: &Cand, s: &SeriesRow) -> rules::Candidate {
    rules::Candidate {
        release: rules_release(&c.release),
        info: c.info.clone(),
        matched: c.matched.clone(),
        series: Some(rules_series(s)),
        local: None,
        seeders_unknown: c.seeders_unknown,
    }
}

/// What the give-up rule reads of a stored download.
fn gave_up_download(d: &store::Download) -> core::Download {
    core::Download {
        state: d.state,
        progress: d.progress,
        ep_from: d.ep_from,
        ep_to: d.ep_to,
        episodes: d.episodes.clone(),
        added_at: d.added_at,
    }
}

/// The gate vetoes of a wanted report, grouped by gate and reason in order of first
/// appearance.
fn held(s: &SeriesRow, w: &Report) -> Vec<Held> {
    let mut out: Vec<Held> = Vec::new();
    for e in w.gated() {
        let Some(gate) = e.gate else { continue };
        if let Some(h) = out
            .iter_mut()
            .find(|h| h.gate == gate && h.reason == e.detail)
        {
            h.episodes.push(e.episode);
            continue;
        }
        out.push(Held {
            series_id: s.id,
            series_title: series_title(s),
            episodes: vec![e.episode],
            gate,
            reason: e.detail.clone(),
            release: String::new(),
        });
    }
    out
}

pub(super) struct Run<'p, 'a> {
    pl: &'p Planner<'a>,
    c: &'p Connection,
    now: i64,
    plan: Plan,
    series: Vec<SeriesRow>,
    /// By series id: the target order.
    targets: BTreeMap<i64, Target>,
    cands: Vec<Cand>,
    by_hash: HashMap<String, usize>,
    dl: BTreeMap<String, DownloadState>,
    budget: usize,
    /// No source can be asked any more this pass.
    down: bool,
    /// The release groups (lower case) the airing sources delivered this pass.
    airing_groups: BTreeSet<String>,
    /// The info hashes of airing releases another source delivered too, and that source.
    also_on: BTreeMap<String, String>,
    /// The info hashes whose match is recorded.
    matched: BTreeSet<String>,
    /// The downloads added in the 24 hours before now (run caps).
    added_last_day: i64,
}

impl<'p, 'a> Run<'p, 'a> {
    pub(super) fn new(pl: &'p Planner<'a>, c: &'p Connection) -> Run<'p, 'a> {
        let now = pl.now();
        Run {
            pl,
            c,
            now,
            plan: Plan {
                at: now,
                budget: pl.opts.query_budget,
                ..Plan::default()
            },
            series: Vec::new(),
            targets: BTreeMap::new(),
            cands: Vec::new(),
            by_hash: HashMap::new(),
            dl: BTreeMap::new(),
            budget: pl.opts.query_budget,
            down: false,
            airing_groups: BTreeSet::new(),
            also_on: BTreeMap::new(),
            matched: BTreeSet::new(),
            added_last_day: 0,
        }
    }

    pub(super) fn plan(mut self, req: &Request) -> Result<Plan, Error> {
        self.load(&req.wanted)?;
        if self.targets.is_empty() {
            // Nothing is wanted, but a release of an airing series seen now can make its next
            // episode wanted: poll the feeds when due; never search. An empty catalog has
            // nothing to wait for.
            if req.mode.feeds()
                && self.series.iter().any(|s| s.monitored)
                && (self.feeds_due()? || req.force_feeds)
            {
                self.feeds()?;
            }
            return Ok(self.plan);
        }
        self.known()?;
        if req.mode.feeds() && (self.feeds_due()? || req.force_feeds) {
            self.feeds()?;
        }
        if req.mode.backfill() {
            self.backfill(req.ignore_backoff)?;
        }
        self.finish(req.mode);
        Ok(self.plan)
    }

    fn load(&mut self, results: &[Report]) -> Result<(), Error> {
        self.series = store::list_series_rows(self.c)?;
        let by_id: HashMap<i64, &SeriesRow> = self.series.iter().map(|s| (s.id, s)).collect();
        let mut by_series: HashMap<i64, Vec<core::Download>> = HashMap::new();
        for d in store::list_downloads(self.c)? {
            self.dl.insert(d.info_hash.clone(), d.state);
            if let Some(id) = d.series_id {
                by_series.entry(id).or_default().push(gave_up_download(&d));
            }
        }
        let mut states = store::list_search_states(self.c)?;
        for w in results {
            let Some(s) = by_id.get(&w.series_id).copied() else {
                continue;
            };
            self.plan.held.extend(held(s, w));
            if !w.attention.is_empty() {
                self.plan.attention.push(Attention {
                    series_id: s.id,
                    series_title: series_title(s),
                    episodes: w.excluded_by(Reason::Attention),
                    reasons: w.attention.clone(),
                });
            }
            if w.wanted.is_empty() {
                continue;
            }
            let mut t = Target {
                series: s.clone(),
                title: series_title(s),
                wanted: w.wanted.clone(),
                requested: w.requested.iter().copied().collect(),
                gave_up: BTreeSet::new(),
                cands: Vec::new(),
                state: states.remove(&s.id),
                searched: false,
                queries: 0,
                backed_off: false,
                no_budget: false,
                source_down: false,
                next: None,
            };
            let dls = by_series.get(&s.id).map_or(&[][..], Vec::as_slice);
            if may_give_up(dls) {
                let hist = store::list_episode_history(self.c, s.id)?;
                let mut g = gave_up_episodes(dls, &hist, &t.wanted);
                if !g.is_empty() {
                    g.sort_unstable();
                    t.gave_up.extend(g.iter().copied());
                    t.wanted.retain(|e| !t.gave_up.contains(e));
                    self.plan.gave_up.push(GaveUp {
                        series_id: s.id,
                        series_title: t.title.clone(),
                        episodes: g,
                    });
                }
            }
            t.wanted.sort_unstable();
            self.targets.insert(s.id, t);
        }
        let caps = &self.pl.opts.run_caps;
        if caps.enabled && caps.per_day > 0 {
            self.added_last_day = store::count_downloads_since(self.c, self.now - 86_400)?;
        }
        Ok(())
    }

    /// Adds the recently seen releases of the target series; their match is stored already.
    fn known(&mut self) -> Result<(), Error> {
        let ids: Vec<i64> = self.targets.keys().copied().collect();
        let since = self.now - self.pl.opts.known_age;
        for sr in store::list_recent_releases(self.c, &ids, since)? {
            self.matched.insert(sr.info_hash.clone());
            self.add(source::Release::from_stored(&sr))?;
        }
        Ok(())
    }

    fn is_airing(&self, rel: &source::Release) -> bool {
        self.pl.airing.iter().any(|s| s.name() == rel.source)
    }

    /// Identifies a release, records its match once per pass and keeps it as a candidate
    /// when it belongs to a target series. The same torrent twice is one candidate: the
    /// airing copy wins with the other's counts and flags, else the later copy.
    fn add(&mut self, rel: source::Release) -> Result<(), Error> {
        if rel.info_hash.is_empty() {
            return Ok(());
        }
        let info = release::parse(&rel.title);
        let m = self.pl.ident.identify_release(&rel.title, &rel.info_hash);
        if self.matched.insert(rel.info_hash.clone())
            && let Err(e) =
                store::set_release_match(self.c, &rel.info_hash, &release_match(&info, &m))
            && !matches!(e, store::Error::NotFound)
        {
            return Err(e.into());
        }
        let series_id = m.series_id;
        if !self.targets.contains_key(&series_id) {
            return Ok(());
        }
        let no_seeders = self.pl.no_seeders.contains(&rel.source);
        let mut c = Cand {
            release: rel,
            info,
            matched: m,
            seeders_unknown: no_seeders,
        };
        let key = format!("{series_id}/{}", c.release.info_hash);
        if let Some(&i) = self.by_hash.get(&key) {
            let (old_airing, new_airing) = (
                self.is_airing(&self.cands[i].release),
                self.is_airing(&c.release),
            );
            let old = &mut self.cands[i];
            if old_airing && !new_airing {
                if !no_seeders {
                    old.release.seeders = c.release.seeders;
                    old.release.leechers = c.release.leechers;
                    old.release.downloads = c.release.downloads;
                    old.seeders_unknown = false;
                }
                old.release.trusted = c.release.trusted;
                old.release.remake = c.release.remake;
                self.also_on
                    .insert(c.release.info_hash.clone(), c.release.source.clone());
            } else if new_airing && !old_airing {
                c.release.seeders = old.release.seeders;
                c.release.leechers = old.release.leechers;
                c.release.downloads = old.release.downloads;
                c.release.trusted = old.release.trusted;
                c.release.remake = old.release.remake;
                c.seeders_unknown = old.seeders_unknown;
                self.also_on
                    .insert(c.release.info_hash.clone(), old.release.source.clone());
                *old = c;
            } else {
                // Every source ranks the same without fallback and indexers: the later copy.
                *old = c;
            }
            return Ok(());
        }
        self.by_hash.insert(key, self.cands.len());
        if let Some(t) = self.targets.get_mut(&series_id) {
            t.cands.push(self.cands.len());
        }
        self.cands.push(c);
        Ok(())
    }

    /// Sends one request and logs it. `Ok(None)`: the source failed (logged in the plan).
    fn query(
        &mut self,
        src: &dyn Source,
        purpose: Purpose,
        series_id: i64,
        q: Query,
    ) -> Result<Option<Vec<source::Release>>, Error> {
        let mut log = QueryLog {
            purpose,
            series_id,
            query: q,
            source: src.name().to_owned(),
            fallback: false,
            results: 0,
            truncated: false,
            err: String::new(),
        };
        match src.search(&log.query) {
            Err(source::Error::Cancelled) => Err(Error::Cancelled),
            Err(e) => {
                log.err = e.to_string();
                self.plan.errors.push(format!(
                    "{purpose} query {} at {}: {e}",
                    quote(&describe_query(&log.query)),
                    src.name()
                ));
                self.plan.queries.push(log);
                Ok(None)
            }
            Ok(rels) => {
                log.results = rels.len();
                log.truncated = rels.len() >= self.pl.opts.result_cap;
                self.plan.queries.push(log);
                Ok(Some(rels))
            }
        }
    }

    /// Identifies the releases of an answer and keeps the ones of the target series.
    fn take(&mut self, rels: Vec<source::Release>) -> Result<(usize, bool), Error> {
        let n = rels.len();
        for rel in rels {
            self.add(rel)?;
        }
        Ok((n, n >= self.pl.opts.result_cap))
    }

    /// Sends one query to the primary source if the budget and the source allow it; the bool
    /// is false when it was not sent or the source failed. A failure ends all further
    /// queries of the pass.
    fn search(&mut self, purpose: Purpose, series_id: i64, q: Query) -> Result<bool, Error> {
        Ok(self.search_cut(purpose, series_id, q)?.is_some())
    }

    /// Like `search`; `Some(truncated)` when the query was sent and answered.
    fn search_cut(
        &mut self,
        purpose: Purpose,
        series_id: i64,
        mut q: Query,
    ) -> Result<Option<bool>, Error> {
        if self.down || self.budget == 0 {
            return Ok(None);
        }
        q.category.clone_from(&self.pl.opts.category);
        q.filter = self.pl.opts.filter;
        self.budget -= 1;
        let src = self.pl.src;
        let Some(rels) = self.query(src, purpose, series_id, q)? else {
            self.down = true;
            return Ok(None);
        };
        Ok(Some(self.take(rels)?.1))
    }

    fn feeds_due(&self) -> Result<bool, Error> {
        let Some(b) = store::cache_get(self.c, super::FEED_STAMP_KEY, self.now)? else {
            return Ok(true);
        };
        let Some(sec) = std::str::from_utf8(&b)
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
        else {
            return Ok(true); // a garbled stamp just means "poll now"
        };
        Ok(self.now - sec >= self.pl.opts.feed_interval)
    }

    /// Polls the latest feed of each airing source. A failing source ends nothing.
    fn airing(&mut self) -> Result<(), Error> {
        for &s in &self.pl.airing {
            if self.budget == 0 {
                return Ok(());
            }
            self.budget -= 1;
            let Some(rels) = self.query(s, Purpose::Airing, 0, Query::default())? else {
                continue;
            };
            self.plan.feeds_polled = true;
            for rel in &rels {
                let g = lower(&release::parse(&rel.title).group);
                if !g.is_empty() {
                    self.airing_groups.insert(g);
                }
            }
            self.take(rels)?;
        }
        Ok(())
    }

    /// Polls the airing feeds, the uploader feeds of the listed groups and the category feed.
    fn feeds(&mut self) -> Result<(), Error> {
        self.airing()?;
        let mut seen = BTreeSet::new();
        for u in self.pl.rules.groups(0) {
            if u.is_empty() || !seen.insert(lower(&u)) {
                continue;
            }
            if self.airing_groups.contains(&lower(&u)) {
                continue; // an airing source delivered this group's releases already
            }
            let q = Query {
                user: u,
                ..Query::default()
            };
            let ok = self.search(Purpose::Feed, 0, q)?;
            self.plan.feeds_polled |= ok;
        }
        let ok = self.search(Purpose::Category, 0, Query::default())?;
        self.plan.feeds_polled |= ok;
        Ok(())
    }

    /// Says which source a picked release came from.
    fn source_reason(&self, rel: &source::Release) -> String {
        if rel.source.is_empty() {
            return "source unknown".to_owned();
        }
        if self.is_airing(rel) {
            let mut why = format!("source: {} (airing feed", rel.source);
            if let Some(other) = self.also_on.get(&rel.info_hash).filter(|o| !o.is_empty()) {
                why.push_str(", preferred over ");
                why.push_str(other);
            }
            why.push(')');
            return why;
        }
        format!("source: {}", rel.source)
    }

    /// Go's `selectFor`: evaluates the candidates of one series and chooses its picks.
    fn select_for(
        &self,
        t: &Target,
    ) -> (Vec<rules::Candidate>, Vec<rules::Decision>, core::Selection) {
        let opts = ChooseOptions {
            batch_min_coverage: self.pl.opts.batch_min_coverage,
            batch_max_group_rank: self.pl.opts.batch_max_group_rank,
        };
        let cands: Vec<rules::Candidate> = t
            .cands
            .iter()
            .map(|&i| rules_candidate(&self.cands[i], &t.series))
            .collect();
        let res = self.pl.rules.evaluate(&cands);
        let ct = core::Target {
            series_id: t.series.id,
            airing_status: t.series.airing_status.clone(),
            episodes: t.series.episodes,
            wanted: t.wanted.clone(),
            requested: t.requested.clone(),
            replace: BTreeSet::new(),
            gave_up: t.gave_up.clone(),
        };
        let sel = choose(self.pl.rules, &opts, &ct, &cands, &res, &self.dl);
        (cands, res, sel)
    }

    fn covered(&self, id: i64) -> BTreeSet<u32> {
        self.select_for(&self.targets[&id]).2.covered
    }

    /// Searches the series whose wanted episodes are not covered yet, most overdue first.
    fn backfill(&mut self, ignore_backoff: bool) -> Result<(), Error> {
        let mut order: Vec<i64> = self.targets.keys().copied().collect();
        order.sort_by(|a, b| {
            let (a, b) = (&self.targets[a].state, &self.targets[b].state);
            match (a, b) {
                (Some(a), Some(b)) => a.next_search_at.cmp(&b.next_search_at),
                (None, Some(_)) => Ordering::Less,
                (Some(_), None) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        });
        for id in order {
            let before = self.covered(id).len();
            let t = &self.targets[&id];
            if before == t.wanted.len() {
                continue;
            }
            let (down, no_budget) = (self.down, self.budget == 0);
            let t = self.targets.get_mut(&id).expect("target");
            if let Some(st) = &t.state
                && !ignore_backoff
                && st.backs_off(&t.wanted, self.now)
            {
                t.backed_off = true;
                t.next = Some(st.next_search_at);
                continue;
            }
            if down {
                t.source_down = true;
                continue;
            }
            if no_budget {
                t.no_budget = true;
                continue;
            }
            self.search_series(id)?;
            if !self.targets[&id].searched {
                continue; // nothing was sent: budget or source gone before the first query
            }
            let after = self.covered(id).len();
            self.record_state(id, before, after);
        }
        Ok(())
    }

    /// Updates the backoff of a series after its search.
    fn record_state(&mut self, id: i64, before: usize, after: usize) {
        let now = self.now;
        let t = self.targets.get_mut(&id).expect("target");
        let mut st = SearchState {
            series_id: id,
            last_search_at: now,
            wanted: t.wanted.clone(),
            ..SearchState::default()
        };
        let prev = t
            .state
            .as_ref()
            .filter(|s| !s.new_wanted(&t.wanted))
            .map_or(0, |s| s.attempts);
        if after > before {
            st.next_search_at = now;
            st.note = format!("found releases for {} more wanted episodes", after - before);
        } else if t.source_down || t.no_budget {
            return; // an interrupted search proves nothing
        } else {
            st.attempts = prev + 1;
            st.next_search_at = now + self.pl.backoff(st.attempts);
            st.note = format!(
                "nothing usable found for episodes {}",
                format_ranges(&t.wanted)
            );
        }
        t.next = Some(st.next_search_at);
        t.state = Some(st.clone());
        self.plan.states.push(st);
    }

    /// Sends one backfill query of a series: `(truncated, done)`.
    fn send(&mut self, id: i64, text: &str) -> Result<(bool, bool), Error> {
        if self.targets[&id].queries >= self.pl.opts.queries_per_series {
            return Ok((false, true));
        }
        let q = Query {
            text: text.to_owned(),
            ..Query::default()
        };
        let Some(truncated) = self.search_cut(Purpose::Backfill, id, q)? else {
            let (down, no_budget) = (self.down, self.budget == 0);
            let t = self.targets.get_mut(&id).expect("target");
            if down {
                t.source_down = true;
            } else if no_budget {
                t.no_budget = true; // cut short: the other titles were never tried
            }
            return Ok((false, true));
        };
        let t = self.targets.get_mut(&id).expect("target");
        t.searched = true;
        t.queries += 1;
        let n = t.wanted.len();
        Ok((truncated, self.covered(id).len() == n))
    }

    /// Sends the targeted queries of one series until its wanted episodes are covered or its
    /// share of the budget is spent.
    fn search_series(&mut self, id: i64) -> Result<(), Error> {
        let series = self.targets[&id].series.clone();
        let titles = super::search_titles(self.c, &series)?;
        let finished = series.airing_status == "FINISHED";
        let groups = self.pl.rules.groups(id);
        for title in titles {
            let (truncated, done) = self.send(id, &title)?;
            if done {
                return Ok(());
            }
            if !truncated {
                continue; // the answer held every match for this title
            }
            let mut refine = Vec::new();
            if finished && self.uncovered(id) > 1 {
                refine.push(format!("{title} batch"));
            }
            for g in groups.iter().take(2) {
                refine.push(format!("{title} {}", search_text(g)));
            }
            for q in refine {
                if self.send(id, &q)?.1 {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// How many wanted episodes no pick covers yet.
    fn uncovered(&self, id: i64) -> usize {
        let cov = self.covered(id);
        self.targets[&id]
            .wanted
            .iter()
            .filter(|e| !cov.contains(e))
            .count()
    }

    /// Runs the final selection of every series and fills the plan.
    fn finish(&mut self, mode: Mode) {
        let mut picks = Vec::new();
        for (&id, t) in &self.targets {
            let (cands, res, sel) = self.select_for(t);
            for pk in &sel.picks {
                let i = pk.opt.idx;
                let full = &self.cands[t.cands[i]];
                let mut reasons = res[i].reasons.clone();
                reasons.push(self.source_reason(&full.release));
                reasons.push(pk.reason.clone());
                picks.push(Pick {
                    series_id: id,
                    series_title: t.title.clone(),
                    episodes: pk.opt.wanted.clone(),
                    batch: pk.opt.batch,
                    release: full.release.clone(),
                    info: full.info.clone(),
                    matched: full.matched.clone(),
                    reasons,
                });
            }
            for (i, c) in cands.iter().enumerate() {
                let mut verdict = res[i].verdict();
                let mut reasons = res[i].reasons.clone();
                let why = sel.why.get(&i).cloned().unwrap_or_default();
                if sel.picked.contains(&i) {
                    verdict = Verdict::Picked;
                    reasons.push(self.source_reason(&self.cands[t.cands[i]].release));
                    reasons.push(why);
                } else if res[i].accepted {
                    verdict = Verdict::Skipped;
                    if !why.is_empty() {
                        reasons.push(why);
                    }
                }
                self.plan.cands.push(c.clone());
                self.plan.verdicts.push(verdict);
                self.plan.reasons.push(reasons);
            }
            let missing: Vec<u32> = t
                .wanted
                .iter()
                .copied()
                .filter(|e| !sel.covered.contains(e))
                .collect();
            if !missing.is_empty() {
                let reason = unresolved_reason(t, mode, self.now, &cands, &res, &missing);
                self.plan.unresolved.push(Unresolved {
                    series_id: id,
                    series_title: t.title.clone(),
                    episodes: missing,
                    reason,
                });
            }
        }
        picks.sort_by_key(|p: &Pick| (p.series_id, p.episodes.first().copied()));
        self.plan.picks = picks;
        self.cap_picks();
    }

    /// Holds back the picks over the run caps: picks for episodes the user asked for again
    /// first, then in plan order. A held pick is a skipped decision with the cap as its
    /// reason.
    fn cap_picks(&mut self) {
        let added = i32::try_from(self.added_last_day).unwrap_or(i32::MAX);
        let (n, why) = self.pl.opts.run_caps.allowance(added);
        let Some(n) = n.and_then(|n| usize::try_from(n).ok()) else {
            return;
        };
        let p = &mut self.plan;
        if p.picks.len() <= n {
            return;
        }
        let requested = |pk: &Pick| {
            self.targets
                .get(&pk.series_id)
                .is_some_and(|t| pk.episodes.iter().any(|e| t.requested.contains(e)))
        };
        let mut order: Vec<usize> = (0..p.picks.len()).collect();
        order.sort_by_key(|&i| !requested(&p.picks[i]));
        let keep: BTreeSet<usize> = order[..n].iter().copied().collect();
        let mut by_hash: HashMap<&str, usize> = HashMap::new();
        for (i, c) in p.cands.iter().enumerate() {
            by_hash.insert(&c.release.info_hash, i);
        }
        let mut kept = Vec::new();
        let mut skip = Vec::new();
        for (i, pk) in std::mem::take(&mut p.picks).into_iter().enumerate() {
            if keep.contains(&i) {
                kept.push(pk);
                continue;
            }
            if let Some(&ci) = by_hash.get(pk.release.info_hash.as_str()) {
                skip.push(ci);
            }
            p.held.push(Held {
                series_id: pk.series_id,
                series_title: pk.series_title,
                episodes: pk.episodes,
                gate: gates::Name::RunCaps,
                reason: why.clone(),
                release: pk.release.title,
            });
        }
        for ci in skip {
            p.verdicts[ci] = Verdict::Skipped;
            p.reasons[ci].push(why.clone());
        }
        p.picks = kept;
    }
}

/// `2026-10-19T18:00:00Z`.
fn rfc3339(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let s = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

fn unresolved_reason(
    t: &Target,
    mode: Mode,
    now: i64,
    cands: &[rules::Candidate],
    res: &[rules::Decision],
    missing: &[u32],
) -> String {
    let mut why = if t.searched {
        let mut w = format!(
            "no usable release found ({} targeted {})",
            t.queries,
            plural(t.queries, "query", "queries")
        );
        if let Some(n) = t.next.filter(|&n| n > now) {
            let _ = write!(w, "; next search after {}", rfc3339(n));
        }
        if t.source_down {
            w.push_str("; source failed");
        }
        if t.no_budget {
            w.push_str("; query budget ran out");
        }
        w
    } else if t.backed_off {
        let n = t.state.as_ref().map_or(0, |s| s.attempts);
        format!(
            "searches backed off until {} after {n} fruitless {}",
            rfc3339(t.next.unwrap_or(0)),
            plural(n as usize, "search", "searches")
        )
    } else if t.source_down {
        "not searched: source failed earlier in the run".to_owned()
    } else if t.no_budget {
        "not searched: query budget exhausted".to_owned()
    } else if mode.backfill() {
        "no usable release found".to_owned()
    } else {
        "not covered by known releases or feeds; waiting for a backfill run".to_owned()
    };
    let miss: BTreeSet<u32> = missing.iter().copied().collect();
    let (mut rejected, mut unmatched) = (0, 0);
    for (c, r) in cands.iter().zip(res) {
        if r.accepted {
            if c.matched.identified
                && unmatched_numbers(c)
                && name_episodes(c).iter().any(|e| miss.contains(e))
            {
                unmatched += 1; // "Season 3 - 02" for a missing episode 2 of season 2
            }
            continue;
        }
        if episodes_of(c, t.series.episodes)
            .0
            .iter()
            .any(|e| miss.contains(e))
        {
            rejected += 1;
        }
    }
    if rejected > 0 {
        let _ = write!(
            why,
            " ({rejected} {} rejected by the rules)",
            plural(rejected, "release", "releases")
        );
    }
    if unmatched > 0 {
        let _ = write!(
            why,
            " ({unmatched} {} identified without usable episode numbers)",
            plural(unmatched, "release", "releases")
        );
    }
    why
}
