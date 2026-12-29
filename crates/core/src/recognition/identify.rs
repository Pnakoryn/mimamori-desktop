//! Identification: the pipeline, the confidence model and the choice of the winner
//! (mimamori `identify.go`).

use std::collections::{HashMap, HashSet};
use std::fmt;

use super::engine::{Engine, subtitle_splits};
use super::normalize::{Forms, forms};
use crate::release::{Episodes, Info};

/// How a match was found. Listed from most to least specific.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Method {
    /// Nothing matched.
    #[default]
    None,
    /// The title plus the episode number matched a title that ends in a number
    /// ("Steins;Gate 0", "Mob Psycho 100"); the number is not an episode.
    Merged,
    /// The title matched an indexed title exactly after normalisation.
    Exact,
    /// The title extended with the parsed season or part ("Title Season 2") matched the
    /// sequel's own title.
    Season,
    /// The base title matched and the season or part was reached by following SEQUEL
    /// relations, because the sequel's titles carry no season number.
    Sequel,
    /// The user pinned the release (by info hash or title prefix) to a series.
    Pin,
    /// An ignore pattern of the user matched; the release must not be used.
    Ignored,
    /// No exact match; the best fuzzy score won. Fuzzy matches stay below the default
    /// threshold: they are suggestions until the user confirms them with an alias.
    Fuzzy,
    /// The caller placed the name in a series (the library folder a file is in); only the
    /// season, part, type and episodes came from the name.
    Folder,
    /// A folder name tied between several series; what the folder holds decided.
    Contents,
    /// The title is the source title of an anime-relations rule whose source is not in the
    /// catalog, and the rule moves the episode into a tracked entry ("Re Zero kara Hajimeru
    /// Isekai Seikatsu - 80" is the 4th season's episode 14).
    Relations,
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Method::None => "none",
            Method::Merged => "merged",
            Method::Exact => "exact",
            Method::Season => "season",
            Method::Sequel => "sequel",
            Method::Pin => "pin",
            Method::Ignored => "ignored",
            Method::Fuzzy => "fuzzy",
            Method::Folder => "folder",
            Method::Contents => "contents",
            Method::Relations => "relations",
        })
    }
}

/// The result of identifying a release or folder name.
#[derive(Debug, Clone, Default)]
pub struct Match {
    /// The series ID of the best candidate, 0 when there is none (negative for an entry
    /// outside the catalog that anime-relations names, see [`untracked`](super::untracked)).
    /// Check `identified` before acting on it.
    pub series_id: i64,
    /// The episodes in `series_id`'s own numbering (after anime-relations redirection);
    /// `None` when the name has none and none could be inferred.
    pub episodes: Option<Episodes>,
    /// In `[0, 1]`.
    pub confidence: f64,
    /// How the match was found.
    pub method: Method,
    /// The indexed title that matched.
    pub title: String,
    /// True when the episode numbers were moved to another entry or renumbered.
    pub redirected: bool,
    /// True when a user ignore pattern matched. `series_id` is set only for a per-series
    /// pattern. Ignored matches are never identified.
    pub ignored: bool,
    /// `confidence >= ` the engine's threshold. Only identified matches may be downloaded
    /// automatically.
    pub identified: bool,
    /// Explain penalties and decisions, for the UI and dry runs.
    pub notes: Vec<String>,
    /// The other candidates, best first.
    pub alternatives: Vec<Candidate>,
    /// The series that tied for the match (`series_id` first) when nothing but the tie kept
    /// it below the threshold: several entries share the title ("Love is War" and "Love is
    /// War?" after normalisation). Empty otherwise.
    pub tied: Vec<i64>,
}

/// A series that was considered.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// The candidate series.
    pub series_id: i64,
    /// In `[0, 1]`.
    pub confidence: f64,
    /// How it was found.
    pub method: Method,
    /// The indexed title that matched.
    pub title: String,
}

// Confidence model. An exact match starts at its title kind's score; the checks in
// `resolve` and the tie rules in `decide` move it from there. The values are tuned on the
// golden corpus.
pub(super) const SCORE_USER: f64 = 1.0;
pub(super) const SCORE_MAIN: f64 = 0.97;
pub(super) const SCORE_SYNONYM: f64 = 0.95;
pub(super) const SCORE_FOLDER: f64 = 0.92;

/// A franchise prefix or subtitle ("Mushoku Tensei" of "Mushoku Tensei: ...") ...
pub(super) const SCORE_DERIVED: f64 = 0.88;
/// ... on both sides, each corroborated (see `query_titles`).
pub(super) const SCORE_DERIVED_BOTH: f64 = 0.85;
/// ... uncorroborated: a suggestion, below the default threshold even with bonuses.
pub(super) const SCORE_DERIVED_WEAK: f64 = 0.75;
/// Season or part reached through a clean SEQUEL chain.
pub(super) const SCORE_SEQUEL: f64 = 0.9;
/// ... through a chain that branched.
pub(super) const SCORE_SEQUEL_UNSURE: f64 = 0.7;
/// The title is the source title of an anime-relations rule (see `relation_candidates`).
pub(super) const SCORE_RELATIONS: f64 = 0.97;

/// Matched only after stripping trailing brackets ("Title (2019)").
pub(super) const PENALTY_FULL_LEVEL: f64 = 0.05;
/// Matched an alternative title from the name, not the primary one.
pub(super) const PENALTY_ALT_TITLE: f64 = 0.03;
/// ... and the primary title matched nothing.
pub(super) const PENALTY_ALT_ONLY: f64 = 0.2;
pub(super) const PENALTY_MERGED: f64 = 0.02;

/// The name gives a season or part the catalog does not have.
pub(super) const PENALTY_SEASON_MISSING: f64 = 0.35;
/// ... but the episode fits a long-running single entry.
pub(super) const PENALTY_LONG_RUNNING: f64 = 0.05;
/// ... but the title names a later entry by its subtitle.
pub(super) const PENALTY_SEASON_OWN: f64 = 0.1;
/// The episode does not exist (yet) in the matched entry.
pub(super) const PENALTY_OUT_OF_RANGE: f64 = 0.35;
/// Episodes renumbered along the sequel chain (heuristic).
pub(super) const PENALTY_ABSOLUTE: f64 = 0.05;
/// Episodes in an earlier entry's numbering, moved by a rule into this entry.
pub(super) const PENALTY_REVERSE: f64 = 0.05;
/// A batch that runs on into the following seasons.
pub(super) const PENALTY_SPANS: f64 = 0.1;
/// A special numbered past the special entry's count.
pub(super) const PENALTY_SPECIAL_RANGE: f64 = 0.1;
/// Redirected to an entry that is not in the catalog.
pub(super) const PENALTY_UNTRACKED: f64 = 0.3;
/// The entry has not started airing.
pub(super) const PENALTY_UNRELEASED: f64 = 0.2;
/// The name says movie/OVA/special, the entry is something else.
pub(super) const PENALTY_TYPE: f64 = 0.25;
/// A batch, but the entry has a single episode.
pub(super) const PENALTY_BATCH_SINGLE: f64 = 0.1;
/// The name states a season, the entry is not a TV-like series.
pub(super) const PENALTY_SEASON_FORMAT: f64 = 0.2;
/// The name's year is more than one off.
pub(super) const PENALTY_YEAR: f64 = 0.2;
/// An episode title that matched nothing, and no episode number.
pub(super) const PENALTY_EPISODE_TITLE: f64 = 0.2;
/// Only punctuation told the winner from the runner-up.
pub(super) const PENALTY_MINIMAL_ONLY: f64 = 0.03;
pub(super) const BONUS_YEAR: f64 = 0.02;
pub(super) const BONUS_TYPE: f64 = 0.02;

/// The most a candidate that failed a check can reach.
const DISQUALIFIED_CAP: f64 = 0.75;
/// Candidates closer than this are a tie.
const AMBIGUITY_MARGIN: f64 = 0.03;
/// The confidence of an unresolved tie.
pub(super) const AMBIGUOUS_CAP: f64 = 0.7;

/// Fuzzy confidence = similarity × this.
pub(super) const FUZZY_SCALE: f64 = 0.8;
/// Titles scored in full per query title.
pub(super) const FUZZY_SHORTLIST: usize = 40;
/// Trigram prefilter.
pub(super) const FUZZY_MIN_DICE: f64 = 0.25;

/// An entry this long is "long-running" ...
pub(super) const LONG_RUNNING_EPISODES: u32 = 100;
/// ... and an episode from here on is absolute numbering.
pub(super) const LONG_RUNNING_MIN_EP: f64 = 50.0;

pub(super) fn kind_score(rank: u8) -> f64 {
    match rank {
        0 => SCORE_USER,
        1 => SCORE_MAIN,
        2 => SCORE_SYNONYM,
        _ => SCORE_FOLDER,
    }
}

/// A candidate during identification.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // flags of the confidence model, as in mimamori
pub(super) struct Cand {
    pub(super) id: i64,
    pub(super) method: Method,
    pub(super) title: String,
    pub(super) rank: u8,
    pub(super) score: f64,
    /// Equal at the minimal level.
    pub(super) minimal: bool,
    /// Only the full-level key matched.
    pub(super) full: bool,
    /// Matched through a franchise prefix or subtitle.
    pub(super) derived: bool,
    /// Matched through an alternative title from the name.
    pub(super) alt: bool,
    /// The name's title equals a real title of the entry.
    pub(super) real: bool,
    /// A check failed: the candidate can at best be suggested (`DISQUALIFIED_CAP`).
    pub(super) disq: bool,
    pub(super) eps: Option<Episodes>,
    /// The parsed episode number is part of the matched title.
    pub(super) number_used: bool,
    /// The matched title carries the type or episode title ("Title OVA").
    pub(super) specific: bool,
    pub(super) redirected: bool,
    pub(super) notes: Vec<String>,
}

impl Cand {
    pub(super) fn new(id: i64, method: Method, title: String, rank: u8, score: f64) -> Cand {
        Cand {
            id,
            method,
            title,
            rank,
            score,
            minimal: false,
            full: false,
            derived: false,
            alt: false,
            real: false,
            disq: false,
            eps: None,
            number_used: false,
            specific: false,
            redirected: false,
            notes: Vec::new(),
        }
    }
}

/// One title from the name at every level.
#[derive(Debug)]
pub(super) struct QTitle {
    pub(super) text: String,
    pub(super) f: Forms,
    /// An alternative title from the name.
    pub(super) alt: bool,
    /// The penalty for where in the name the title came from.
    pub(super) pen: f64,
    /// A part of a "Franchise - Subtitle" title from the name.
    pub(super) derived: bool,
}

/// What `query_titles` collects while it walks the name's titles.
struct Query {
    qs: Vec<QTitle>,
    derived: Vec<QTitle>,
    corroborated: HashSet<i64>,
    /// Series -> (name, key) pairs: the parts of a name that match the series specifically.
    agree: HashMap<i64, HashSet<(usize, String)>>,
    name: usize,
}

impl Engine {
    /// Parses a release or file name and identifies it.
    #[must_use]
    pub fn identify_name(&self, name: &str) -> Match {
        self.identify_release(name, "")
    }

    /// Identifies a bare title such as a library folder name. Nothing is parsed out of it,
    /// so numbers at the end stay part of the title.
    #[must_use]
    pub fn identify_title(&self, title: &str) -> Match {
        self.identify(&Info {
            title: title.to_owned(),
            version: 1,
            ..Info::default()
        })
    }

    /// Finds the series and episodes a parsed release belongs to, honouring title prefix
    /// pins. Use [`Engine::identify_release`] for info hash pins and ignore patterns, which
    /// need the release name.
    #[must_use]
    pub fn identify(&self, info: &Info) -> Match {
        if let Some(m) = self.prefix_pinned(info) {
            return m;
        }
        self.identify_info(info)
    }

    /// Runs the identification pipeline.
    ///
    /// The pipeline: exact lookups of the title, its alternatives and their type, merged
    /// "title + episode" and season/part extensions, by title kind; then validation and
    /// anime-relations redirection of the episodes; and fuzzy scoring when no exact
    /// candidate exists. Ties and failed checks lower the confidence; a match below the
    /// threshold is not identified.
    pub(super) fn identify_info(&self, info: &Info) -> Match {
        let q = self.query_titles(info);
        let (qs, derived, corroborated) = (q.qs, q.derived, q.corroborated);
        let mut cs: Vec<Cand> = Vec::new();
        for t in &qs {
            self.exact_candidates(info, t, &corroborated, &mut cs);
        }
        if !from_primary(&cs) {
            // Only an alternative title matched: names carry wrong or loose alternatives
            // ("The Fire Hunter ... (Hunter x Hunter (2011))"), so this is a suggestion
            // unless another part of the name agrees.
            for c in &mut cs {
                if !corroborated.contains(&c.id) {
                    c.score -= PENALTY_ALT_ONLY;
                    c.disq = true;
                    c.notes
                        .push("only an alternative title in the name matched".to_owned());
                }
            }
        }
        if cs.is_empty() || !self.any_above(&cs, info) {
            for t in &derived {
                self.exact_candidates(info, t, &corroborated, &mut cs);
            }
        }
        if cs.is_empty() || !self.any_above(&cs, info) {
            for c in self.prefix_candidates(info, &qs) {
                add_cand(&mut cs, c);
            }
        }
        if cs.is_empty() || !self.any_above(&cs, info) {
            for c in self.relation_candidates(info, &qs) {
                add_cand(&mut cs, c);
            }
        }
        if cs.is_empty() {
            cs = self.fuzzy_candidates(info, &qs);
        }
        for c in &mut cs {
            self.resolve(c, info);
        }
        self.decide(cs)
    }

    /// Collects the titles to look up: the primary title, the alternatives, and the parts of
    /// "Franchise - Subtitle" names. `corroborated` holds the series that two parts of the
    /// name agree on: both halves of one name, or parts of two different names, with at
    /// least one of them matching a real (not generated) title.
    fn query_titles(&self, info: &Info) -> Query {
        let mut q = Query {
            qs: Vec::new(),
            derived: Vec::new(),
            corroborated: HashSet::new(),
            agree: HashMap::new(),
            name: 0,
        };
        if !info.title.is_empty() {
            self.add_query(&mut q, &info.title, false, 0.0);
            if let Some(t) = info.title.strip_suffix(" I")
                && !t.is_empty()
            {
                self.add_query(&mut q, t, false, 0.0); // "Infinity Castle I": a first part, which normalisation leaves alone
            }
        }
        for a in &info.alt_titles {
            self.add_query(&mut q, a, true, PENALTY_ALT_TITLE);
            let parts: Vec<&str> = a.split(", ").collect();
            if parts.len() > 1 {
                // "Kaijuu 8 Gou: Narumi no Heijitsu, 8-gou, Narumi's Week at Work": the
                // parser joins a bracket's "|"-separated names with commas. Only parts that
                // read as a title of their own (three words or more) are tried.
                for part in parts {
                    if part.split_whitespace().count() >= 3 {
                        self.add_query(&mut q, part, true, 2.0 * PENALTY_ALT_TITLE);
                    }
                }
            }
        }
        for (id, names) in &q.agree {
            if names_differ(names) {
                q.corroborated.insert(*id);
            }
        }
        q
    }

    /// Whether each series `f` matches was matched by a specific title: a real one, a
    /// subtitle, or a franchise prefix that names only this series.
    fn real_hits(&self, f: &Forms) -> Vec<(i64, bool)> {
        let hits = self.exact(f);
        hits.iter()
            .map(|h| (h.id, !h.title.derived || h.title.suffix || hits.len() == 1))
            .collect()
    }

    fn add_query(&self, q: &mut Query, text: &str, alt: bool, pen: f64) {
        q.name += 1;
        let name = q.name;
        let qf = forms(text);
        for (id, real) in self.real_hits(&qf) {
            if real {
                q.agree
                    .entry(id)
                    .or_default()
                    .insert((name, qf.lookup.clone()));
            }
        }
        let mut derived = Vec::new();
        for sp in subtitle_splits(text) {
            let (pf, xf) = (forms(&sp.prefix), forms(&sp.suffix));
            let (ph, xh) = (self.real_hits(&pf), self.real_hits(&xf));
            for &(id, real) in &ph {
                if let Some(&(_, xreal)) = xh.iter().find(|(x, _)| *x == id)
                    && (real || xreal)
                {
                    q.corroborated.insert(id);
                }
            }
            for &(id, real) in &ph {
                if real {
                    q.agree
                        .entry(id)
                        .or_default()
                        .insert((name, pf.lookup.clone()));
                }
            }
            for &(id, real) in &xh {
                if real {
                    q.agree
                        .entry(id)
                        .or_default()
                        .insert((name, xf.lookup.clone()));
                }
            }
            derived.push(QTitle {
                text: sp.prefix,
                f: pf,
                alt,
                pen,
                derived: true,
            });
            derived.push(QTitle {
                text: sp.suffix,
                f: xf,
                alt,
                pen,
                derived: true,
            });
        }
        q.derived.extend(derived);
        q.qs.push(QTitle {
            text: text.to_owned(),
            f: qf,
            alt,
            pen,
            derived: false,
        });
    }

    /// Reports whether a candidate reaches the threshold once resolved. It resolves copies,
    /// so the candidates stay untouched.
    fn any_above(&self, cs: &[Cand], info: &Info) -> bool {
        cs.iter().any(|c| {
            let mut cp = c.clone();
            cp.notes.clear();
            self.resolve(&mut cp, info);
            cp.score >= self.threshold
        })
    }

    /// Picks the winner, applies the tie rules and builds the [`Match`].
    pub(super) fn decide(&self, cs: Vec<Cand>) -> Match {
        // Candidates that ended up in the same entry merge.
        let mut merged: Vec<Cand> = Vec::with_capacity(cs.len());
        for c in cs {
            if let Some(o) = merged.iter_mut().find(|o| o.id == c.id) {
                if c.score > o.score {
                    *o = c;
                }
            } else {
                merged.push(c);
            }
        }
        let mut cs = merged;
        if cs.is_empty() {
            return Match::default();
        }
        for c in &mut cs {
            if c.disq {
                // However many bonuses it collected, a candidate that failed a check is
                // only a suggestion.
                c.score = c.score.min(DISQUALIFIED_CAP);
            }
        }
        // The id ends the comparison, so it is total: ties never fall back on input order.
        cs.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.minimal.cmp(&a.minimal))
                .then(a.rank.cmp(&b.rank))
                .then(a.id.cmp(&b.id))
        });
        let best = &cs[0];
        let mut conf = best.score;
        let mut notes = best.notes.clone();
        let mut tied = Vec::new();
        if cs.len() > 1 && cs[1].score > best.score - AMBIGUITY_MARGIN {
            if best.minimal && !cs[1].minimal && !best.full && !cs[1].full {
                // Only punctuation tells them apart ("Maou-sama!!" vs "Maou-sama!"), but
                // it does.
                conf -= PENALTY_MINIMAL_ONLY;
                notes.push("told apart from another series by punctuation only".to_owned());
            } else {
                conf = conf.min(AMBIGUOUS_CAP);
                notes.push("tied with another series".to_owned());
                if best.score >= self.threshold {
                    for c in &cs {
                        if c.score > best.score - AMBIGUITY_MARGIN
                            && self.series.contains_key(&c.id)
                        {
                            tied.push(c.id);
                        }
                    }
                }
            }
        }
        conf = conf.clamp(0.0, 1.0);
        let mut m = Match {
            series_id: best.id,
            episodes: best.eps,
            confidence: conf,
            method: best.method,
            title: best.title.clone(),
            redirected: best.redirected,
            notes,
            ..Match::default()
        };
        if tied.len() > 1 {
            m.tied = tied;
        }
        m.identified = conf >= self.threshold && self.series.contains_key(&best.id);
        m.alternatives = cs[1..]
            .iter()
            .map(|c| Candidate {
                series_id: c.id,
                confidence: c.score.clamp(0.0, 1.0),
                method: c.method,
                title: c.title.clone(),
            })
            .collect();
        m
    }
}

/// Reports whether two different names in the release matched with different texts ("The
/// Labyrinth of Grisaia" and "Grisaia no Meikyuu"), not the same text twice.
fn names_differ(names: &HashSet<(usize, String)>) -> bool {
    names
        .iter()
        .any(|(n, k)| names.iter().any(|(n2, k2)| n2 != n && k2 != k))
}

/// Reports whether a candidate came from the primary title (or nothing matched).
fn from_primary(cs: &[Cand]) -> bool {
    cs.is_empty() || cs.iter().any(|c| !c.alt)
}

/// Adds or improves the candidate for `c.id`.
pub(super) fn add_cand(cs: &mut Vec<Cand>, c: Cand) {
    if let Some(o) = cs.iter_mut().find(|o| o.id == c.id) {
        let alt = o.alt && c.alt; // the primary title matched this series too
        if c.score > o.score {
            *o = c;
        }
        o.alt = alt;
    } else {
        cs.push(c);
    }
}
