//! Candidate generation: exact lookups and their variants, season and part extension,
//! whole-word title prefixes and fuzzy scoring (mimamori `lookup.go`).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::engine::{Engine, Entry, IndexedTitle, Posting, kind_rank, subtitle_splits};
use super::identify::{
    BONUS_YEAR, Cand, FUZZY_MIN_DICE, FUZZY_SCALE, FUZZY_SHORTLIST, LONG_RUNNING_EPISODES,
    LONG_RUNNING_MIN_EP, Method, PENALTY_FULL_LEVEL, PENALTY_LONG_RUNNING, PENALTY_MERGED,
    PENALTY_SEASON_MISSING, PENALTY_SEASON_OWN, QTitle, SCORE_DERIVED, SCORE_DERIVED_BOTH,
    SCORE_DERIVED_WEAK, SCORE_RELATIONS, SCORE_SEQUEL, SCORE_SEQUEL_UNSURE, add_cand, kind_score,
};
use super::normalize::{Forms, Level, forms, normalize};
use super::{similarity, trigrams};
use crate::release::{Episodes, Info, Kind};

/// The shortest lookup key a subtitle needs to count as specific.
const MIN_UNIQUE_SUFFIX: usize = 8;
/// The shortest lookup key a title prefix match needs.
const MIN_PREFIX_LEN: usize = 8;

/// Go's `\b` is ASCII-only, so it is here.
static RE_MOVIE_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?-u:\b)(?:the movie|movie|gekijouban|gekijou-ban)(?-u:\b)")
        .expect("movie word regex")
});

/// One exact index hit.
#[derive(Clone, Copy)]
pub(super) struct Hit<'a> {
    pub(super) id: i64,
    pub(super) title: &'a IndexedTitle,
    /// Only the full-level key matched.
    pub(super) full: bool,
    pub(super) minimal: bool,
}

impl Hit<'_> {
    fn score(&self) -> f64 {
        let mut s = kind_score(kind_rank(self.title.kind));
        if self.title.derived {
            s = SCORE_DERIVED_WEAK;
        }
        if self.full {
            s -= PENALTY_FULL_LEVEL;
        }
        s
    }
}

fn better(a: &Hit, b: &Hit) -> bool {
    let (sa, sb) = (a.score(), b.score());
    #[allow(clippy::float_cmp)] // Go compares the scores for exact equality too
    if sa != sb {
        return sa > sb;
    }
    a.minimal && !b.minimal
}

/// Reports an aired (or airing) TV series.
fn is_tv(en: &Entry) -> bool {
    (en.format == "TV" || en.format == "TV_SHORT") && en.status != "NOT_YET_RELEASED"
}

/// The integer episode number of a single-episode release with a whole number.
#[allow(clippy::cast_possible_truncation, clippy::float_cmp)]
fn single_episode(info: &Info) -> Option<i64> {
    let e = info.episodes?;
    (e.is_single() && e.first >= 0.0 && e.first == e.first.trunc()).then_some(e.first as i64)
}

/// Reports whether the release is a ".5" episode (a recap or special that belongs to the TV
/// entry).
#[allow(clippy::float_cmp)]
pub(super) fn fractional(info: &Info) -> bool {
    info.episodes
        .is_some_and(|e| e.first != e.first.trunc() || e.last != e.last.trunc())
}

struct Variant {
    text: String,
    with_part: bool,
    uses_episode: bool,
    /// The name gives a season the variant leaves out.
    seasonless: bool,
}

fn season_variants(title: &str, season: i64, part: i64) -> Vec<Variant> {
    let mut out = Vec::new();
    let v = |text: String, with_part: bool| Variant {
        text,
        with_part,
        uses_episode: false,
        seasonless: false,
    };
    if season > 1 {
        if part > 1 {
            out.push(v(format!("{title} season {season} part {part}"), true));
            out.push(v(format!("{title} season {season} cour {part}"), true));
        }
        out.push(v(format!("{title} season {season}"), false));
    } else if part > 1 {
        out.push(v(format!("{title} part {part}"), true));
        out.push(v(format!("{title} cour {part}"), true));
    }
    out
}

/// The title extended with the release type, most specific first.
fn type_variants(title: &str, info: &Info, ep: i64, single: bool) -> Vec<Variant> {
    let words: &[&str] = match info.kind {
        Kind::Movie => &["movie", "the movie", "gekijouban", "chapter"],
        Kind::Ova => &["ova", "oad"],
        Kind::Special => {
            if fractional(info) {
                return Vec::new();
            }
            &["specials", "special", "recap"]
        }
        Kind::Ona => &["ona"],
        Kind::Tv => return Vec::new(),
    };
    let mut out = Vec::new();
    let season = i64::from(info.season);
    let stems = if season > 1 {
        vec![format!("{title} season {season}"), title.to_owned()]
    } else {
        vec![title.to_owned()]
    };
    for (i, stem) in stems.iter().enumerate() {
        let seasonless = season > 1 && i == 1;
        for w in words {
            if info.part > 0 {
                out.push(Variant {
                    text: format!("{stem} {w} part {}", info.part),
                    with_part: false,
                    uses_episode: false,
                    seasonless,
                });
            }
            if single {
                out.push(Variant {
                    text: format!("{stem} {w} {ep}"),
                    with_part: false,
                    uses_episode: true,
                    seasonless,
                });
            }
            out.push(Variant {
                text: format!("{stem} {w}"),
                with_part: false,
                uses_episode: false,
                seasonless,
            });
        }
    }
    out
}

/// Reports whether the rest of a title after a prefix reads as a subtitle (two words or
/// more, not starting with a number), not as a sequel marker ("0", "2nd", "Cour 2", "Season
/// 2").
fn subtitle_like(rest: &str) -> bool {
    let is_digit = |w: &str| {
        w.chars()
            .next()
            .is_some_and(|c| c.general_category() == GeneralCategory::DecimalNumber)
    };
    let w: Vec<&str> = rest.split_whitespace().collect();
    if w.len() < 2 || is_digit(w[0]) {
        return false;
    }
    match w[0] {
        "season" | "series" | "part" | "cour" => !is_digit(w[1]),
        _ => true,
    }
}

impl Engine {
    /// Reports whether every PARENT and PREQUEL of `en` is in the catalog. A franchise
    /// prefix that names such an entry cannot really mean a missing main series ("Comet
    /// Lucifer" naming the side story "Comet Lucifer: Garden Indigo" while the TV series is
    /// not tracked).
    fn complete(&self, en: &Entry) -> bool {
        en.parents
            .iter()
            .chain(&en.prequels)
            .all(|id| self.series.contains_key(id))
    }

    /// Reports whether a generated title is safe on its own:
    ///   - a subtitle ("Akaza Sairai" of "Kimetsu no Yaiba: Mugenjou-hen Movie 1 - Akaza
    ///     Sairai") that is long and names exactly one entry, or
    ///   - a franchise prefix ("Yuusha Kei ni Shosu" of "Yuusha Kei ni Shosu: Choubatsu
    ///     ...") that is no other entry's real title and names exactly one aired TV series,
    ///     whose prequels and parents are all in the catalog.
    fn unique_derived(&self, h: &Hit) -> bool {
        let t = h.title;
        if !t.derived {
            return false;
        }
        let ps: &[Posting] = self.lookup.get(&t.f.lookup).map_or(&[], Vec::as_slice);
        if t.suffix {
            return t.f.lookup.chars().count() >= MIN_UNIQUE_SUFFIX
                && ps.iter().all(|p| p.series == h.id);
        }
        let Some(en) = self.series.get(&h.id) else {
            return false;
        };
        if !is_tv(en) || !self.complete(en) {
            return false;
        }
        ps.iter().filter(|p| p.series != h.id).all(|p| {
            self.series
                .get(&p.series)
                .is_some_and(|other| other.titles[p.title].derived && !is_tv(other))
        })
    }

    /// The best hit per series for `f`, lookup level first, then full level.
    pub(super) fn exact(&self, f: &Forms) -> Vec<Hit<'_>> {
        if f.lookup.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<Hit> = Vec::new();
        let mut seen: HashMap<i64, usize> = HashMap::new();
        let mut add_all = |ps: Option<&Vec<Posting>>, full: bool| {
            for p in ps.map_or(&[][..], Vec::as_slice) {
                let Some(en) = self.series.get(&p.series) else {
                    continue;
                };
                let t = &en.titles[p.title];
                let h = Hit {
                    id: p.series,
                    title: t,
                    full,
                    minimal: t.f.minimal == f.minimal,
                };
                if let Some(&i) = seen.get(&p.series) {
                    if better(&h, &out[i]) {
                        out[i] = h;
                    }
                    continue;
                }
                seen.insert(p.series, out.len());
                out.push(h);
            }
        };
        add_all(self.lookup.get(&f.lookup), false);
        add_all(self.full.get(&f.full), true);
        out
    }

    fn lookup_text(&self, text: &str) -> Vec<Hit<'_>> {
        self.exact(&forms(text))
    }

    fn new_cand(&self, h: &Hit, method: Method, q: &QTitle, corroborated: &HashSet<i64>) -> Cand {
        let mut s = h.score();
        let safe = corroborated.contains(&h.id) || self.unique_derived(h);
        if q.derived && !safe {
            s = s.min(SCORE_DERIVED_WEAK);
        } else if q.derived && h.title.derived {
            s = SCORE_DERIVED_BOTH;
        } else if q.derived {
            s = s.min(SCORE_DERIVED);
        } else if h.title.derived && safe {
            s = SCORE_DERIVED;
        }
        s -= q.pen;
        let mut c = Cand::new(
            h.id,
            method,
            h.title.text.clone(),
            kind_rank(h.title.kind),
            s,
        );
        c.minimal = h.minimal && !q.derived;
        c.full = h.full;
        c.derived = q.derived || h.title.derived;
        c.alt = q.alt;
        c.real = !q.derived && !h.title.derived && !h.title.year;
        c.disq = s <= SCORE_DERIVED_WEAK;
        c
    }

    /// Runs the exact lookups for one title from the name.
    pub(super) fn exact_candidates(
        &self,
        info: &Info,
        q: &QTitle,
        corroborated: &HashSet<i64>,
        cs: &mut Vec<Cand>,
    ) {
        let base = self.exact(&q.f);
        let mut year_hits = Vec::new();
        if info.year > 0 {
            year_hits = self
                .lookup_text(&format!("{} ({})", q.text, info.year))
                .into_iter()
                .filter(|h| !h.full)
                .collect();
        }
        let single_ep = single_episode(info);
        let (ep, single) = (single_ep.unwrap_or(0), single_ep.is_some());

        // 1. The title plus the episode title ("Kaiju No. 8" + "Hoshina's Day Off") names a
        // special or film directly.
        if !info.episode_title.is_empty() {
            let mut found = false;
            for h in self.lookup_text(&format!("{} {}", q.text, info.episode_title)) {
                let mut c = self.new_cand(&h, Method::Exact, q, corroborated);
                c.specific = true;
                c.real = false;
                add_cand(cs, c);
                found = true;
            }
            if found {
                return;
            }
        }

        // 2. The title plus the release type ("Title OVA", "Title Season 3 Specials",
        // "Title Movie 1") is the most specific name there is.
        let mut found = false;
        for v in type_variants(&q.text, info, ep, single) {
            for h in self.lookup_text(&v.text) {
                let mut c = self.new_cand(&h, Method::Exact, q, corroborated);
                c.number_used = v.uses_episode;
                c.specific = true;
                c.real = false;
                if v.uses_episode && c.derived {
                    c.score = c.score.max(SCORE_DERIVED - q.pen); // "Title Movie 1" names the entry
                    c.disq = false;
                }
                if v.seasonless {
                    c.score -= PENALTY_SEASON_MISSING;
                    c.disq = true;
                    c.notes
                        .push("matched without the season the name gives".to_owned());
                }
                add_cand(cs, c);
                found = true;
            }
            if found {
                return;
            }
        }

        // 3. Merged title + episode, for titles that end in a number. A name that states a
        // season or part keeps its number apart from the title ("SPY x FAMILY Season 3 - 02"
        // is not "SPY x FAMILY 2"): merging would read the episode as the sequel number.
        if single && !q.alt && !q.derived && info.season == 0 && info.part == 0 {
            for h in self.lookup_text(&format!("{} {ep}", q.text)) {
                let mut c = self.new_cand(&h, Method::Merged, q, corroborated);
                c.score -= PENALTY_MERGED;
                if self
                    .series
                    .get(&h.id)
                    .is_some_and(|e| !e.prequels.is_empty())
                {
                    // The title's number counts the seasons ("SPY x FAMILY - 02" against
                    // "SPY x FAMILY Season 2"): the number is more likely season 1's
                    // episode.
                    c.score -= PENALTY_SEASON_MISSING;
                    c.disq = true;
                    c.notes
                        .push("the number may be an episode of an earlier season".to_owned());
                }
                if !base.is_empty() {
                    // The plain title matched too: the number is more likely an episode.
                    // Keep the merged reading as a fallback for when validation rejects it.
                    c.score -= 0.1;
                }
                c.number_used = true;
                add_cand(cs, c);
            }
        }

        // 4. Season and part.
        if info.season > 1 || info.part > 1 {
            self.season_candidates(info, q, &base, &year_hits, corroborated, cs);
            return;
        }

        // 5. Plain title, plus the "Title (Year)" alternative. A film's name may carry the
        // word "Movie" that its catalog title does not ("Kimetsu no Yaiba Movie Infinity
        // Castle").
        for h in &base {
            add_cand(cs, self.new_cand(h, Method::Exact, q, corroborated));
        }
        if info.kind == Kind::Movie && base.is_empty() {
            let t = RE_MOVIE_WORD.replace_all(&q.text, " ");
            if t != q.text {
                for h in self.lookup_text(&t) {
                    add_cand(cs, self.new_cand(&h, Method::Exact, q, corroborated));
                }
            }
        }
        for h in &year_hits {
            let mut c = self.new_cand(h, Method::Exact, q, corroborated);
            c.score += BONUS_YEAR;
            add_cand(cs, c);
        }
    }

    /// Handles a name with a season > 1 or a part > 1: first the title extended with the
    /// season/part, then the base title's SEQUEL chain.
    #[allow(clippy::too_many_lines)]
    fn season_candidates(
        &self,
        info: &Info,
        q: &QTitle,
        base: &[Hit],
        year_hits: &[Hit],
        corroborated: &HashSet<i64>,
        cs: &mut Vec<Cand>,
    ) {
        let (season, part) = (i64::from(info.season), i64::from(info.part));
        for v in season_variants(&q.text, season, part) {
            let vf = forms(&v.text);
            let mut hits = self.exact(&vf);
            if part <= 1 {
                hits = self.drop_continuations(hits);
            }
            for h in &hits {
                let en = &self.series[&h.id];
                let mut c = self.new_cand(h, Method::Season, q, corroborated);
                if part <= 1 && Engine::later_part_of(en, &vf.lookup) {
                    // "Shingeki no Kyojin S3, Part 1" against "Shingeki no Kyojin Season 3
                    // Part 2", found through its synonym "... Season 3 (2019)": without a
                    // part, the name means the season's first part.
                    c.score -= PENALTY_SEASON_MISSING;
                    c.disq = true;
                    c.notes
                        .push(format!("{} is a later part of the season", h.title.text));
                }
                if c.derived && self.complete(en) {
                    // A franchise prefix that carries the season ("Mushoku Tensei III") is
                    // corroborated by it.
                    c.score = c.score.max(SCORE_DERIVED - q.pen);
                    c.disq = false;
                }
                if part > 1 && !v.with_part {
                    // "Title Season 2" matched; the part is a later cour of that entry.
                    match self.part_entry(en, part) {
                        None => {
                            c.score -= PENALTY_SEASON_MISSING;
                            c.disq = true;
                            c.notes.push(format!(
                                "the catalog has no part {part} of {}",
                                h.title.text
                            ));
                        }
                        Some((target, false)) => {
                            c.id = target.id;
                            c.score = c.score.min(SCORE_SEQUEL_UNSURE);
                        }
                        Some((target, true)) => c.id = target.id,
                    }
                }
                add_cand(cs, c);
            }
            if !hits.is_empty() {
                return; // the most specific variant that matches wins
            }
        }
        let mut bases: Vec<Hit> = base.iter().chain(year_hits).copied().collect();
        if season > 1 {
            bases = self.first_per_franchise(&bases);
        }
        for h in &bases {
            let en = &self.series[&h.id];
            match self.season_entry(en, season, part) {
                Some((target, _)) if target.id == h.id => {
                    add_cand(cs, self.new_cand(h, Method::Exact, q, corroborated));
                }
                Some((target, sure)) => {
                    let mut c = self.new_cand(h, Method::Sequel, q, corroborated);
                    if c.derived && en.is_episodic() && en.prequels.is_empty() && self.complete(en)
                    {
                        // The prefix names the first season of a SEQUEL chain that reaches
                        // the season: the structure corroborates it.
                        c.score = c.score.max(SCORE_DERIVED - q.pen);
                        c.disq = false;
                    }
                    c.id = target.id;
                    c.score = c.score.min(SCORE_SEQUEL);
                    if !sure {
                        c.score = c.score.min(SCORE_SEQUEL_UNSURE);
                    }
                    c.notes.push(format!(
                        "season reached through SEQUEL relations from {}",
                        h.title.text
                    ));
                    add_cand(cs, c);
                }
                None if Engine::long_running(en, info.episodes.as_ref()) => {
                    let mut c = self.new_cand(h, Method::Exact, q, corroborated);
                    c.score -= PENALTY_LONG_RUNNING;
                    c.notes.push(
                        "long-running entry: the season number is the group's own split".to_owned(),
                    );
                    add_cand(cs, c);
                }
                None if h.id != self.root(en).id
                    && !subtitle_splits(&h.title.text).is_empty()
                    && !h.title.derived =>
                {
                    // The title names a later entry by its subtitle ("Gintama.: Shirogane no
                    // Tamashii-hen" as "Gintama S10"): the season number is the group's own.
                    let mut c = self.new_cand(h, Method::Exact, q, corroborated);
                    c.score -= PENALTY_SEASON_OWN;
                    c.notes.push(
                        "the title names this entry; the season number is the group's own"
                            .to_owned(),
                    );
                    add_cand(cs, c);
                }
                None => {
                    let mut c = self.new_cand(h, Method::Exact, q, corroborated);
                    c.score -= PENALTY_SEASON_MISSING;
                    c.disq = true;
                    c.notes.push(
                        "the name gives a season or part the catalog does not have for this title"
                            .to_owned(),
                    );
                    add_cand(cs, c);
                }
            }
        }
    }

    /// Removes hits that are a later part of another hit ("Mushoku Tensei II Part 2" next to
    /// "Mushoku Tensei II" for "Mushoku Tensei S2"): without a part, the name means the
    /// season's first entry.
    fn drop_continuations<'a>(&self, hits: Vec<Hit<'a>>) -> Vec<Hit<'a>> {
        if hits.len() < 2 {
            return hits;
        }
        let ids: HashSet<i64> = hits.iter().map(|h| h.id).collect();
        hits.into_iter()
            .filter(|h| {
                let en = &self.series[&h.id];
                !en.prequels.iter().any(|p| {
                    self.series
                        .get(p)
                        .is_some_and(|pe| ids.contains(p) && Engine::is_continuation(en, pe))
                })
            })
            .collect()
    }

    /// Keeps, of several hits in one franchise (a franchise prefix such as "Kaguya-sama wa
    /// Kokurasetai" names every entry), the one closest to the franchise's first entry:
    /// season numbers in a name count from there.
    fn first_per_franchise<'a>(&self, hits: &[Hit<'a>]) -> Vec<Hit<'a>> {
        let mut best: HashMap<i64, (usize, usize)> = HashMap::new();
        let mut order: Vec<i64> = Vec::new();
        for (i, h) in hits.iter().enumerate() {
            let en = &self.series[&h.id];
            let (root, mut depth) = self.root_depth(en);
            if !en.is_episodic() {
                depth += 1000; // films and OVAs never start a season count
            }
            match best.get(&root.id) {
                None => {
                    order.push(root.id);
                    best.insert(root.id, (i, depth));
                }
                Some(&(bi, bd)) => {
                    if depth < bd || (depth == bd && better(h, &hits[bi])) {
                        best.insert(root.id, (i, depth));
                    }
                }
            }
        }
        order.iter().map(|r| hits[best[r].0]).collect()
    }

    /// Matches a title that is the start of a longer catalog title, word by word ("Lv2 Kara
    /// Cheat" of "Lv2 Kara Cheat datta Moto Yuusha Kouho no Mattari Isekai Life"). Only a
    /// single aired TV series whose prequels and parents are tracked qualifies; anything
    /// else is left to fuzzy matching. A season or part in the name is counted from that
    /// series, as for any other base title.
    pub(super) fn prefix_candidates(&self, info: &Info, qs: &[QTitle]) -> Vec<Cand> {
        let mut cs = Vec::new();
        for q in qs {
            if q.alt
                || q.f.trigrams.split_whitespace().count() < 2
                || q.f.lookup.chars().count() < MIN_PREFIX_LEN
            {
                continue;
            }
            let mut found: Option<&Entry> = None;
            let mut title = "";
            let mut unique = true;
            for en in self.series.values() {
                if !is_tv(en) {
                    continue;
                }
                for t in &en.titles {
                    let rest =
                        t.f.trigrams
                            .strip_prefix(q.f.trigrams.as_str())
                            .and_then(|r| r.strip_prefix(' '));
                    let Some(rest) = rest else {
                        continue;
                    };
                    if t.derived || t.year || !subtitle_like(rest) {
                        continue;
                    }
                    if found.is_some_and(|f| f.id != en.id) {
                        unique = false;
                    }
                    (found, title) = (Some(en), &t.text);
                }
            }
            let Some(found) = found else {
                continue;
            };
            if !unique || !self.complete(found) {
                continue;
            }
            let mut c = Cand::new(found.id, Method::Exact, title.to_owned(), 3, SCORE_DERIVED);
            c.derived = true;
            c.notes
                .push(format!("the name is the start of the title {title}"));
            if info.season > 1 || info.part > 1 {
                let Some((target, sure)) =
                    self.season_entry(found, i64::from(info.season), i64::from(info.part))
                else {
                    continue; // the season the name gives is not in the catalog
                };
                if target.id != found.id {
                    c.id = target.id;
                    c.method = Method::Sequel;
                    c.score = c.score.min(SCORE_SEQUEL);
                    if !sure {
                        c.score = c.score.min(SCORE_SEQUEL_UNSURE);
                    }
                    c.notes.push(format!(
                        "season reached through SEQUEL relations from {title}"
                    ));
                }
            }
            add_cand(&mut cs, c);
        }
        cs
    }

    /// Matches the name's title against the source titles of the anime-relations rules that
    /// lead into tracked entries, for names that number on from an entry the catalog does
    /// not have: only the 4th season of Re:Zero is listed, and "Re Zero kara Hajimeru Isekai
    /// Seikatsu - 80" is season 1's title with an episode the rule from season 1 moves to
    /// the 4th season. The source must be untracked (a tracked one matches by its own titles
    /// and is redirected forward). The candidate is the destination; `resolve` renumbers its
    /// episodes (see `reverse`), which also rejects it when several rules lead there.
    pub(super) fn relation_candidates(&self, info: &Info, qs: &[QTitle]) -> Vec<Cand> {
        let Some(eps) = info.episodes else {
            return Vec::new();
        };
        if self.relations.is_none() || eps.first < 1.0 || info.season > 1 || info.part > 1 {
            return Vec::new(); // a name that states a later season or part does not number on
        }
        let ep = super::ids::ep_u32(eps.first);
        let mut cs = Vec::new();
        // The order the series are visited in only decides which of two equal candidates
        // of one series comes first, and a series' hops come in the table's order.
        for en in self.series.values() {
            for h in self.rel_into(en.id, ep) {
                if h.src_title.is_empty() || self.series.contains_key(&h.src_id) {
                    continue;
                }
                let key = normalize(&h.src_title, Level::Lookup);
                for q in qs {
                    if q.derived || q.f.lookup != key {
                        continue;
                    }
                    let mut c = Cand::new(
                        en.id,
                        Method::Relations,
                        h.src_title.clone(),
                        3,
                        SCORE_RELATIONS - q.pen,
                    );
                    c.alt = q.alt;
                    c.notes.push(
                        "the name is the title of an earlier entry that anime-relations continues here".to_owned(),
                    );
                    add_cand(&mut cs, c);
                    break;
                }
            }
        }
        cs
    }

    /// Reports whether `eps` (absolute numbers) fit a long-running entry that `AniList` keeps
    /// as one, while groups split it into seasons ("Case Closed S25E1216").
    pub(super) fn long_running(en: &Entry, eps: Option<&Episodes>) -> bool {
        let Some(eps) = eps else {
            return false;
        };
        if eps.last < LONG_RUNNING_MIN_EP {
            return false;
        }
        let m = en.max_episode();
        m.max(en.episodes) >= LONG_RUNNING_EPISODES && (m == 0 || eps.last <= f64::from(m))
    }

    /// Scores the query titles against the trigram-prefiltered index.
    #[allow(clippy::cast_precision_loss)] // gram counts are far below 2^52
    pub(super) fn fuzzy_candidates(&self, info: &Info, qs: &[QTitle]) -> Vec<Cand> {
        let mut bests: HashMap<i64, (f64, &IndexedTitle)> = HashMap::new();
        for q in qs {
            let grams = trigrams(&q.f.trigrams);
            if grams.is_empty() {
                continue;
            }
            let mut counts: HashMap<Posting, u32> = HashMap::new();
            for g in &grams {
                for r in self.grams.get(g).map_or(&[][..], Vec::as_slice) {
                    *counts.entry(*r).or_insert(0) += 1;
                }
            }
            let mut short: Vec<(Posting, f64)> = counts
                .into_iter()
                .filter_map(|(r, n)| {
                    let t = &self.series[&r.series].titles[r.title];
                    let d = 2.0 * f64::from(n) / (grams.len() + t.grams.len()) as f64;
                    (d >= FUZZY_MIN_DICE).then_some((r, d))
                })
                .collect();
            // Total order (dice, then series, then title): the map's iteration order never
            // reaches the shortlist.
            short.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.0.series.cmp(&b.0.series))
                    .then(a.0.title.cmp(&b.0.title))
            });
            short.truncate(FUZZY_SHORTLIST);
            for (r, _) in short {
                let t = &self.series[&r.series].titles[r.title];
                let mut sim = similarity(&q.f.lookup, &t.f.lookup, &q.f.trigrams, &t.f.trigrams);
                if q.alt {
                    sim -= super::identify::PENALTY_ALT_TITLE;
                }
                if bests.get(&r.series).is_none_or(|b| sim > b.0) {
                    bests.insert(r.series, (sim, t));
                }
            }
        }
        // Visit the series in ID order: two of them can lead to the same season entry, and
        // the first of equal scores stays.
        let mut ids: Vec<i64> = bests.keys().copied().collect();
        ids.sort_unstable();
        let mut cs = Vec::new();
        for id in ids {
            let (sim, t) = bests[&id];
            let mut c = Cand::new(
                id,
                Method::Fuzzy,
                t.text.clone(),
                kind_rank(t.kind),
                FUZZY_SCALE * sim.max(0.0),
            );
            c.disq = true;
            if info.season > 1 || info.part > 1 {
                let en = &self.series[&id];
                if let Some((target, _)) =
                    self.season_entry(en, i64::from(info.season), i64::from(info.part))
                {
                    c.id = target.id;
                } else {
                    c.score -= PENALTY_SEASON_MISSING;
                    c.disq = true;
                }
            }
            add_cand(&mut cs, c);
        }
        cs.sort_by_key(|c| c.id);
        cs
    }
}

#[cfg(test)]
#[allow(
    clippy::float_cmp, // episode numbers are compared exactly
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::type_complexity
)]
mod tests {
    use std::collections::HashMap;

    use crate::recognition::Series;
    use crate::recognition::testutil::{
        corpus_engine, eps, fixture_catalog, fixture_engine, id_corpus,
    };
    use crate::release::{self, Episodes};

    /// Regression tests: a release that states a season must not be identified as a
    /// different season the user tracks, whatever subset of the franchise is in the
    /// catalog.
    #[test]
    fn stated_season_not_tracked() {
        let (all, _) = fixture_catalog();
        // SPY x FAMILY: 140960 season 1, 142838 its second cour ("Part 2" / "Cour 2"),
        // 158927 season 2, 177937 season 3. Attack on Titan: 99147 season 3, 104578 season 3
        // part 2.
        const S1: i64 = 140_960;
        const S1C2: i64 = 142_838;
        const S2: i64 = 158_927;
        const S3: i64 = 177_937;
        const AOT3: i64 = 99147;
        const AOT3P2: i64 = 104_578;
        let spy2 = "[SubsPlease] SPY x FAMILY Season 2 - 03 (1080p) [ABCD1234].mkv";
        let spy_s3 = "[Erai-raws] SPY x FAMILY S3 - 02 [1080p].mkv";
        let aot_p1 =
            "[Kawaiika-Raws] (2018) Shingeki no Kyojin S3, Part 1 [BDRip 1920x1080 HEVC FLAC]";
        let kaiju = "[Sokudo] Kaijuu 8-gou | Kaiju No. 8 - S02 + OVA [1080p AV1][Dual Audio]";
        let tests: Vec<(&str, Vec<i64>, &str, i64, Option<Episodes>)> = vec![
            (
                "Season N, only season 2",
                vec![S2],
                "[SubsPlease] SPY x FAMILY Season 3 - 02 (1080p) [ABCD1234].mkv",
                0,
                None,
            ),
            ("SN, only season 2", vec![S2], spy_s3, 0, None),
            (
                "SNEnn, only season 2",
                vec![S2],
                "SPY x FAMILY S03E02 1080p WEB-DL.mkv",
                0,
                None,
            ),
            (
                "Nth Season, only season 2",
                vec![S2],
                "[Group] SPY x FAMILY 3rd Season - 02 [1080p].mkv",
                0,
                None,
            ),
            (
                "no season, only season 2",
                vec![S2],
                "[SubsPlease] SPY x FAMILY - 02 (1080p) [ABCD1234].mkv",
                0,
                None,
            ),
            (
                "season 2 itself",
                vec![S2],
                "[SubsPlease] SPY x FAMILY Season 2 - 03 (1080p) [ABCD1234].mkv",
                S2,
                eps(3.0, 3.0),
            ),
            (
                "2nd Season itself",
                vec![S2],
                "[Group] SPY x FAMILY 2nd Season - 04 [1080p].mkv",
                S2,
                eps(4.0, 4.0),
            ),
            ("Season N, only season 3", vec![S3], spy2, 0, None),
            (
                "Season N, season 1 and its second cour",
                vec![S1, S1C2],
                spy2,
                0,
                None,
            ),
            (
                "SN, season 1 and its second cour",
                vec![S1, S1C2],
                spy_s3,
                0,
                None,
            ),
            (
                "Nth Season, season 1 and its second cour",
                vec![S1, S1C2],
                "[Group] SPY x FAMILY 2nd Season - 04 [1080p].mkv",
                0,
                None,
            ),
            (
                "season 1 with its second cour",
                vec![S1, S1C2],
                "[SubsPlease] SPY x FAMILY - 02 (1080p) [ABCD1234].mkv",
                S1,
                eps(2.0, 2.0),
            ),
            ("Season N, only season 1", vec![S1], spy2, 0, None),
            ("Season N, seasons 1 and 3", vec![S1, S3], spy2, 0, None),
            (
                "season 3 with season 1",
                vec![S1, S3],
                "[SubsPlease] SPY x FAMILY Season 3 - 02 (1080p) [ABCD1234].mkv",
                S3,
                eps(2.0, 2.0),
            ),
            ("Part 1, only part 2", vec![AOT3P2], aot_p1, 0, None),
            ("Part 1 with part 1", vec![AOT3, AOT3P2], aot_p1, AOT3, None),
            (
                "dash season in later section, only season 1",
                vec![153_288],
                kaiju,
                0,
                None,
            ),
            (
                "dash season in later section, seasons 1 and 2",
                vec![153_288, 178_754],
                kaiju,
                178_754,
                None,
            ),
        ];
        for (name, catalog, name_of_release, id, want) in tests {
            let m = fixture_engine(&all, &catalog).identify_name(name_of_release);
            if id == 0 {
                assert!(
                    !m.identified,
                    "{name}: identified as {} (confidence {:.2}, {}, episodes {:?}), want unidentified; notes {:?}",
                    m.series_id, m.confidence, m.method, m.episodes, m.notes
                );
                continue;
            }
            assert!(
                m.identified && m.series_id == id,
                "{name}: got {} (confidence {:.2}, identified {}), want {id}; notes {:?}",
                m.series_id,
                m.confidence,
                m.identified,
                m.notes
            );
            if want.is_some() {
                assert_eq!(m.episodes, want, "{name}: episodes");
            }
        }
    }

    fn find(parent: &mut HashMap<i64, i64>, id: i64) -> i64 {
        match parent.get(&id).copied() {
            Some(p) if p != id => {
                let r = find(parent, p);
                parent.insert(id, r);
                r
            }
            _ => {
                parent.insert(id, id);
                id
            }
        }
    }

    /// Tracks each corpus entry on its own and identifies the corpus releases of the rest
    /// of its franchise against it: the situation of a user who lists one season. A release
    /// that states a season or part above 1 must never be identified as the tracked entry.
    /// The other wrong IDs (names without a season that the franchise prefix pulls onto the
    /// tracked entry) are counted, as mimamori only logs them.
    #[test]
    fn corpus_single_entry() {
        let (catalog, corpus) = fixture_catalog();
        let cases = id_corpus();
        let by_id: HashMap<i64, &Series> = catalog.iter().map(|s| (s.id, s)).collect();
        let mut franchise: HashMap<i64, i64> = HashMap::new();
        for s in &catalog {
            for r in s.sequels.iter().chain(&s.prequels) {
                if by_id.contains_key(r) {
                    let (a, b) = (find(&mut franchise, s.id), find(&mut franchise, *r));
                    if a != b {
                        franchise.insert(a.max(b), a.min(b));
                    }
                }
            }
        }
        let mut by_franchise: HashMap<i64, Vec<&crate::recognition::testutil::IdCase>> =
            HashMap::new();
        for c in &cases {
            if c.anilist_id != 0 && by_id.contains_key(&c.anilist_id) {
                let root = find(&mut franchise, c.anilist_id);
                by_franchise.entry(root).or_default().push(c);
            }
        }
        let (mut checked, mut stated, mut other) = (0, 0, 0);
        for s in &catalog {
            let root = find(&mut franchise, s.id);
            let Some(cs) = by_franchise.get(&root) else {
                continue;
            };
            if !corpus.contains(&s.id) {
                continue;
            }
            let e = corpus_engine(std::slice::from_ref(s));
            for c in cs {
                if c.anilist_id == s.id {
                    continue;
                }
                checked += 1;
                let m = e.identify_name(&c.name);
                if !m.identified {
                    continue;
                }
                let info = release::parse(&c.name);
                if info.season > 1 || info.part > 1 {
                    stated += 1;
                    eprintln!(
                        "only {} tracked: {:?} (season {} part {}, is {}) identified at {:.2} ({}); notes {:?}",
                        s.id,
                        c.name,
                        info.season,
                        info.part,
                        c.anilist_id,
                        m.confidence,
                        m.method,
                        m.notes
                    );
                } else {
                    other += 1;
                }
            }
        }
        eprintln!(
            "{checked} releases checked against a single tracked entry: {stated} wrong IDs with a stated season, {other} without"
        );
        assert_eq!(
            stated, 0,
            "releases with a stated season identified as the only tracked entry"
        );
    }
}
