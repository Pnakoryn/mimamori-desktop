//! Manual search (#95, step 8), ported from mimamori v0.1.0 `internal/planner` `manual.go`
//! (`docs/decisions/2026-12-18-95-manual-search.md`).
//!
//! The user searches the source for one series from its page, sees every result with the
//! rules' verdict, and may grab one by hand. The search is not part of a pass: it has its own
//! limit on queries (`Options::manual_queries`) and touches no budget or backoff state.
//! There is no fallback source and no indexer (#95): the planner's source is the only one
//! asked.

mod gosort;
mod json;

use std::collections::{BTreeMap, BTreeSet};

use mimamori_core::gates::quote;
use mimamori_core::ledger::EpisodeState;
use mimamori_core::planner::{
    ChooseOptions, DownloadState, Target, choose, episodes_of, name_episodes,
};
use mimamori_core::recognition::Match;
use mimamori_core::release::{self, Info};
use mimamori_core::rules::{self, Verdict};
use rusqlite::Connection;

use self::gosort::go_stable_sort;
use super::run::{rules_release, rules_series};
use super::{Error, Pick, Planner, Purpose, QueryLog, release_match, search_titles, series_title};
use crate::ledger;
use crate::source::{self, Query};
use crate::store::{self, SeriesRow};

/// How a search result relates to the series searched for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    /// Identified as the series.
    Series,
    /// Identified as another series.
    Other,
    /// Not identified (or an ignore pattern matched).
    Unidentified,
}

impl Relation {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Relation::Series => "series",
            Relation::Other => "other",
            Relation::Unidentified => "none",
        }
    }
}

/// An episode the user keeps out of the downloads (skipped or blocked).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldEpisode {
    pub episode: u32,
    pub state: EpisodeState,
    pub reason: String,
}

/// One release a manual search found, judged as the planner would judge it.
#[derive(Clone, Debug)]
pub struct Hit {
    pub release: source::Release,
    pub info: Info,
    pub matched: Match,
    /// The names of the sources that returned it.
    pub sources: Vec<String>,
    pub relation: Relation,
    /// The series of an `Other` hit.
    pub other_id: i64,
    pub other_title: String,
    /// The rules engine's verdict: accepted, the 1-based rank among the accepted releases of
    /// its bucket, and the bucket's size.
    pub accepted: bool,
    pub rank: u32,
    pub of: u32,
    pub verdict: Verdict,
    pub reasons: Vec<String>,
    /// The whole episodes the release holds in the series' numbering; `Series` hits only.
    pub episodes: Vec<u32>,
    /// The numbers its name states, for any hit.
    pub name_episodes: Vec<u32>,
    pub batch: bool,
    /// The covered episodes the library has or is downloading already.
    pub have: Vec<u32>,
    /// The covered episodes the user skipped or blocked; a grab needs a confirmation.
    pub held: Vec<HeldEpisode>,
    /// The state of the download row of the same release.
    pub tracked: Option<DownloadState>,
    /// The series is locked to another group than the release's.
    pub not_locked_group: bool,
}

impl Hit {
    /// Whether the release can be grabbed for the series: identified as the series, with
    /// known episodes. Anything else needs a pin first.
    #[must_use]
    pub fn grabbable(&self) -> bool {
        self.relation == Relation::Series && !self.episodes.is_empty()
    }
}

/// The outcome of a manual search.
#[derive(Clone, Debug)]
pub struct ManualResult {
    pub series_id: i64,
    pub series_title: String,
    /// Unix seconds; `None`: Go's zero time.
    pub at: Option<i64>,
    /// The extra query the user typed, if any.
    pub text: String,
    pub queries: Vec<QueryLog>,
    /// Source failures.
    pub errors: Vec<String>,
    /// This series' accepted hits, its rejected ones, the unidentified, then other series'.
    pub hits: Vec<Hit>,
}

/// What a manual search keeps for the page and for grabbing: the releases as the source
/// returned them. Verdicts are recomputed from the current rules and pins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredSearch {
    pub series_id: i64,
    /// Unix seconds; `None`: Go's zero time.
    pub at: Option<i64>,
    pub text: String,
    pub queries: Vec<QueryLog>,
    pub errors: Vec<String>,
    pub releases: Vec<source::Release>,
    /// The sources that returned each info hash; `None`: Go's nil map.
    pub sources: Option<BTreeMap<String, Vec<String>>>,
}

impl StoredSearch {
    /// Go's `json.Marshal` of the search, byte for byte.
    #[must_use]
    pub fn to_json(&self) -> String {
        json::to_json(self)
    }

    /// Reads what `to_json` (or Go) wrote; `None` when it is not a stored search.
    #[must_use]
    pub fn from_json(raw: &[u8]) -> Option<StoredSearch> {
        json::from_json(raw)
    }
}

/// Go's `strings.EqualFold`, rune by rune with simple case folding.
fn equal_fold(left: &str, right: &str) -> bool {
    left.chars().count() == right.chars().count()
        && left.chars().zip(right.chars()).all(|(p, q)| {
            p == q
                || simple(p.to_lowercase(), p) == simple(q.to_lowercase(), q)
                || simple(p.to_uppercase(), p) == simple(q.to_uppercase(), q)
        })
}

/// A rune's case mapping when it is one rune, else the rune itself.
fn simple(mut mapped: impl Iterator<Item = char>, ch: char) -> char {
    match (mapped.next(), mapped.next()) {
        (Some(m), None) => m,
        _ => ch,
    }
}

impl Planner<'_> {
    fn series(c: &Connection, id: i64) -> Result<SeriesRow, Error> {
        match store::get_series_row(c, id) {
            Err(store::Error::NotFound) => Err(Error::SeriesNotFound),
            r => Ok(r?),
        }
    }

    /// Asks the source for the series' titles and extra queries, `text` first when given. A
    /// source that fails is not asked again.
    ///
    /// # Errors
    /// `Error::SeriesNotFound` for a series not in the catalog; `Error::Store` when the store
    /// fails; `Error::Cancelled` when the source was cancelled.
    pub fn search(
        &self,
        c: &Connection,
        series_id: i64,
        text: &str,
    ) -> Result<StoredSearch, Error> {
        let s = Self::series(c, series_id)?;
        let mut texts = search_titles(c, &s)?;
        let text = text.trim();
        if !text.is_empty() {
            texts.retain(|t| !equal_fold(t, text));
            texts.insert(0, text.to_owned());
        }
        texts.truncate(self.opts.manual_queries);

        let mut out = StoredSearch {
            series_id,
            at: Some(self.now()),
            text: text.to_owned(),
            sources: Some(BTreeMap::new()),
            ..StoredSearch::default()
        };
        let sources = out.sources.get_or_insert_with(BTreeMap::new);
        let src = self.src;
        let mut down = false;
        let mut seen = BTreeSet::new();
        for q in texts {
            if down {
                continue;
            }
            let mut log = QueryLog {
                purpose: Purpose::Manual,
                series_id,
                query: Query {
                    text: q,
                    category: self.opts.category.clone(),
                    filter: self.opts.filter,
                    ..Query::default()
                },
                source: src.name().to_owned(),
                fallback: false,
                results: 0,
                truncated: false,
                err: String::new(),
            };
            let rels = match src.search(&log.query) {
                Err(source::Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => {
                    down = true;
                    log.err = e.to_string();
                    out.errors.push(format!(
                        "{} query {}: {e}",
                        src.name(),
                        quote(&log.query.text)
                    ));
                    out.queries.push(log);
                    continue;
                }
                Ok(rels) => rels,
            };
            log.results = rels.len();
            log.truncated = rels.len() >= self.opts.result_cap;
            out.queries.push(log);
            for mut rel in rels {
                let h = rel.info_hash.to_lowercase();
                if h.is_empty() {
                    continue;
                }
                rel.info_hash.clone_from(&h);
                let names = sources.entry(h.clone()).or_default();
                if !names.contains(&rel.source) {
                    names.push(rel.source.clone());
                }
                if seen.insert(h) {
                    out.releases.push(rel);
                }
            }
        }
        Ok(out)
    }

    /// Identifies and evaluates the releases of a stored search for its series with the
    /// current recognition and rules, and records each release's match as a pass does.
    ///
    /// # Errors
    /// `Error::SeriesNotFound` for a series not in the catalog; `Error::Store` when the store
    /// fails.
    pub fn judge(&self, c: &Connection, ss: &StoredSearch) -> Result<ManualResult, Error> {
        let s = Self::series(c, ss.series_id)?;
        let by_id: BTreeMap<i64, SeriesRow> = store::list_series_rows(c)?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        let mut tracked = BTreeMap::new();
        for d in store::list_downloads(c)? {
            tracked.insert(d.info_hash.to_lowercase(), d.state);
        }
        let (have, held) = episode_marks(c, s.id)?;
        let mut cands = Vec::with_capacity(ss.releases.len());
        let mut hits = Vec::with_capacity(ss.releases.len());
        for rel in &ss.releases {
            let info = release::parse(&rel.title);
            let m = self.ident.identify_release(&rel.title, &rel.info_hash);
            if let Err(e) = store::set_release_match(c, &rel.info_hash, &release_match(&info, &m))
                && !matches!(e, store::Error::NotFound)
            {
                return Err(e.into());
            }
            let cand = rules::Candidate {
                release: rules_release(rel),
                info: info.clone(),
                matched: m.clone(),
                series: by_id.get(&m.series_id).map(rules_series),
                local: None,
                seeders_unknown: false,
            };
            let mut h = Hit {
                release: rel.clone(),
                sources: ss
                    .sources
                    .as_ref()
                    .and_then(|m| m.get(&rel.info_hash))
                    .cloned()
                    .unwrap_or_default(),
                relation: Relation::Unidentified,
                other_id: 0,
                other_title: String::new(),
                accepted: false,
                rank: 0,
                of: 0,
                verdict: Verdict::Rejected,
                reasons: Vec::new(),
                episodes: Vec::new(),
                name_episodes: name_episodes(&cand),
                batch: info.is_batch,
                have: Vec::new(),
                held: Vec::new(),
                tracked: tracked.get(&rel.info_hash).copied(),
                not_locked_group: false,
                info,
                matched: m,
            };
            if h.matched.identified && h.matched.series_id == s.id {
                h.relation = Relation::Series;
                h.episodes = episodes_of(&cand, s.episodes).0;
                h.batch = h.batch || h.episodes.len() > 1;
                for e in &h.episodes {
                    if have.contains(e) {
                        h.have.push(*e);
                    }
                    if let Some(he) = held.get(e) {
                        h.held.push(he.clone());
                    }
                }
            } else if h.matched.identified {
                h.relation = Relation::Other;
                h.other_id = h.matched.series_id;
                if let Some(o) = by_id.get(&h.matched.series_id) {
                    h.other_title = series_title(o);
                }
            }
            cands.push(cand);
            hits.push(h);
        }
        let res = self.rules.evaluate(&cands);
        for (h, r) in hits.iter_mut().zip(&res) {
            h.accepted = r.accepted;
            h.rank = r.rank;
            h.of = r.of;
            h.verdict = r.verdict();
            h.reasons.clone_from(&r.reasons);
            if h.relation == Relation::Series {
                h.not_locked_group = self.rules.off_lock(s.id, &h.info.group).is_some();
            }
        }
        go_stable_sort(&mut hits, hit_less);
        Ok(ManualResult {
            series_id: s.id,
            series_title: series_title(&s),
            at: ss.at,
            text: ss.text.clone(),
            queries: ss.queries.clone(),
            errors: ss.errors.clone(),
            hits,
        })
    }

    /// Runs the series' hits through the selection a pass makes for the wanted episodes and
    /// returns the info hashes it picks. Only hits identified as the series take part.
    ///
    /// # Errors
    /// `Error::SeriesNotFound` for a series not in the catalog; `Error::Store` when the store
    /// fails.
    pub fn select_hits(
        &self,
        c: &Connection,
        series_id: i64,
        hits: &[&Hit],
        wanted: &[u32],
    ) -> Result<BTreeSet<String>, Error> {
        let s = Self::series(c, series_id)?;
        let mut wanted = wanted.to_vec();
        wanted.sort_unstable();
        let t = Target {
            series_id: s.id,
            airing_status: s.airing_status.clone(),
            episodes: s.episodes,
            wanted,
            requested: BTreeSet::new(),
            replace: BTreeSet::new(),
            gave_up: BTreeSet::new(),
        };
        let cands: Vec<rules::Candidate> = hits
            .iter()
            .filter(|h| h.relation == Relation::Series)
            .map(|h| rules::Candidate {
                release: rules_release(&h.release),
                info: h.info.clone(),
                matched: h.matched.clone(),
                series: Some(rules_series(&s)),
                local: None,
                seeders_unknown: false,
            })
            .collect();
        let opts = ChooseOptions {
            batch_min_coverage: self.opts.batch_min_coverage,
            batch_max_group_rank: self.opts.batch_max_group_rank,
        };
        let res = self.rules.evaluate(&cands);
        let sel = choose(self.rules, &opts, &t, &cands, &res, &BTreeMap::new());
        Ok(sel
            .picked
            .iter()
            .map(|&i| cands[i].release.info_hash.clone())
            .collect())
    }
}

/// The series' episodes the library has or is downloading, and those the user skipped or
/// blocked, from its ledger.
fn episode_marks(
    c: &Connection,
    series_id: i64,
) -> Result<(BTreeSet<u32>, BTreeMap<u32, HeldEpisode>), Error> {
    let mut have = BTreeSet::new();
    let mut held = BTreeMap::new();
    for rec in ledger::list_episode_states(c, &[series_id])? {
        match rec.state {
            Some(state @ (EpisodeState::Skipped | EpisodeState::Blocked)) => {
                held.insert(
                    rec.episode,
                    HeldEpisode {
                        episode: rec.episode,
                        state,
                        reason: rec.reason,
                    },
                );
            }
            Some(EpisodeState::OnDisk | EpisodeState::Upgrading | EpisodeState::Downloading) => {
                have.insert(rec.episode);
            }
            _ => {}
        }
    }
    Ok((have, held))
}

/// The pick of a grabbed hit: every episode the release holds, with the rules' reasons and
/// the note that the user chose it.
#[must_use]
pub fn manual_pick(series_title: &str, series_id: i64, h: &Hit) -> Pick {
    let mut reasons = vec!["picked manually".to_owned()];
    if !h.accepted {
        reasons.push("the rules would have rejected it, grabbed anyway".to_owned());
    }
    reasons.extend(h.reasons.iter().cloned());
    reasons.push(format!("source: {}", h.release.source));
    Pick {
        series_id,
        series_title: series_title.to_owned(),
        episodes: h.episodes.clone(),
        batch: h.batch,
        release: h.release.clone(),
        info: h.info.clone(),
        matched: h.matched.clone(),
        reasons,
    }
}

/// Go's `hitLess`: this series' accepted hits, its rejected ones, the unidentified, then
/// other series'; inside a group the newest episode first, then the rank between accepted
/// hits, then the most seeders.
fn hit_less(a: &Hit, b: &Hit) -> bool {
    let (ga, gb) = (hit_group(a), hit_group(b));
    if ga != gb {
        return ga < gb;
    }
    let (ea, eb) = (last_episode(a), last_episode(b));
    if ea != eb {
        return ea > eb;
    }
    if a.accepted && b.accepted && a.rank != b.rank {
        return a.rank < b.rank;
    }
    a.release.seeders > b.release.seeders
}

fn hit_group(h: &Hit) -> u8 {
    match (h.relation, h.accepted) {
        (Relation::Series, true) => 0,
        (Relation::Series, false) => 1,
        (Relation::Unidentified, _) => 2,
        (Relation::Other, _) => 3,
    }
}

fn last_episode(h: &Hit) -> i64 {
    h.episodes
        .iter()
        .max()
        .or_else(|| h.name_episodes.iter().max())
        .map_or(-1, |&e| i64::from(e))
}
