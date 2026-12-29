//! Validation and anime-relations redirection of a candidate's episodes, and the format,
//! type and year checks (mimamori `resolve.go`).
#![allow(clippy::float_cmp)] // episode numbers are compared exactly, as in mimamori

use std::collections::HashSet;

use super::engine::{Engine, Entry};
use super::identify::{
    BONUS_TYPE, BONUS_YEAR, Cand, Method, PENALTY_ABSOLUTE, PENALTY_BATCH_SINGLE,
    PENALTY_EPISODE_TITLE, PENALTY_OUT_OF_RANGE, PENALTY_REVERSE, PENALTY_SEASON_FORMAT,
    PENALTY_SPANS, PENALTY_SPECIAL_RANGE, PENALTY_TYPE, PENALTY_UNRELEASED, PENALTY_UNTRACKED,
    PENALTY_YEAR,
};
use super::ids::ep_u32;
use super::lookup::fractional;
use crate::release::{Episodes, Info, Kind};

/// The `AniList` formats a release type stated in a name can be.
pub(super) fn type_formats(k: Kind) -> &'static [&'static str] {
    match k {
        Kind::Movie => &["MOVIE"],
        Kind::Ova => &["OVA", "SPECIAL"],
        Kind::Special => &["SPECIAL", "OVA", "ONA", "TV_SHORT"],
        Kind::Ona => &["ONA"],
        Kind::Tv => &[],
    }
}

/// Formats an episode number without a needless fraction ("80", "12.5").
fn format_ep(f: f64) -> String {
    f.to_string()
}

impl Engine {
    /// Redirects and validates the episodes of `c` and applies the format, type and year
    /// checks.
    pub(super) fn resolve(&self, c: &mut Cand, info: &Info) {
        if !c.number_used
            && let Some(eps) = info.episodes
        {
            c.eps = Some(eps);
        }
        if c.eps.is_some() {
            self.resolve_episodes(c, info);
        }
        let Some(en) = self.series.get(&c.id) else {
            c.score -= PENALTY_UNTRACKED;
            c.disq = true;
            c.notes
                .push("the episodes belong to an entry that is not in the catalog".to_owned());
            return;
        };
        if c.eps.is_none() {
            let m = en.max_episode();
            if en.episodes == 1 && !info.is_batch {
                c.eps = Some(Episodes {
                    first: 1.0,
                    last: 1.0,
                });
            } else if info.is_batch && m > 0 {
                let last = if en.status == "RELEASING" { m - 1 } else { m }; // the next airing episode is not out yet
                if last >= 1 {
                    c.eps = Some(Episodes {
                        first: 1.0,
                        last: f64::from(last),
                    });
                }
            }
        }

        if en.status == "NOT_YET_RELEASED" {
            c.score -= PENALTY_UNRELEASED;
            c.disq = true;
            c.notes.push("the entry has not started airing".to_owned());
        }
        Engine::check_type(c, en, info);
        if info.episodes.is_none() && !info.episode_title.is_empty() && !c.specific {
            c.score -= PENALTY_EPISODE_TITLE;
            c.disq = true;
            c.notes
                .push("the name has an episode title but no episode number".to_owned());
        }
        if info.is_batch && en.episodes == 1 && !c.specific {
            c.score -= PENALTY_BATCH_SINGLE;
            c.notes
                .push("the name is a batch, the entry has one episode".to_owned());
        }
        if info.season >= 1 && !en.is_episodic() && !c.specific && c.method != Method::Season {
            c.score -= PENALTY_SEASON_FORMAT;
            c.disq = true;
            c.notes.push(format!(
                "the name gives a season, the entry is {}",
                en.format
            ));
        }
        if info.year > 0 && en.year > 0 {
            let d = i64::from(info.year) - i64::from(en.year);
            if (-1..=1).contains(&d) {
                c.score += BONUS_YEAR;
            } else if info.season > 1 {
                // "Title (2019) Season 3": the year names the franchise, not this season.
            } else {
                c.score -= PENALTY_YEAR;
                c.disq = true;
                c.notes.push(format!(
                    "the name's year {} does not match {}",
                    info.year, en.year
                ));
            }
        }
    }

    /// Compares the release type the name states with the entry's format. The parser cannot
    /// always tell (a film often has no "Movie" in its name), so an unstated type is only
    /// held against an entry when the name has episode numbers a film cannot have.
    fn check_type(c: &mut Cand, en: &Entry, info: &Info) {
        let mut t = info.kind;
        if t == Kind::Special && fractional(info) {
            t = Kind::Tv; // ".5" recaps and specials are numbered inside the TV entry
        }
        if t == Kind::Tv {
            if en.format == "MOVIE" && c.eps.is_some_and(|e| e.last > 1.0) {
                c.score -= PENALTY_TYPE;
                c.disq = true;
                c.notes
                    .push("the entry is a movie but the name has episode numbers".to_owned());
            }
        } else if en.format.is_empty() {
        } else if type_formats(t).contains(&en.format.as_str()) {
            c.score += BONUS_TYPE;
        } else if c.specific {
            // The entry's own title carries the type ("Title OVA"): trust it.
        } else {
            c.score -= PENALTY_TYPE;
            c.disq = true;
            c.notes
                .push(format!("the name says {t}, the entry is {}", en.format));
        }
    }

    /// Applies anime-relations redirection and checks the episode range. When the episodes
    /// are past the end of the entry, it tries the relations of the franchise's first entry,
    /// the relations that lead into the entry from an untracked one, and then renumbering
    /// along the sequel chain (absolute numbering). The first entry's relations may keep the
    /// episodes in the entry or move them to a later one; a destination before the entry
    /// disqualifies the candidate.
    fn resolve_episodes(&self, c: &mut Cand, info: &Info) {
        let special = info.kind == Kind::Special && !fractional(info);
        let (id, eps_in, notes, redirected) = (c.id, c.eps, c.notes.len(), c.redirected);
        let first = self.redirect(c, c.id);
        if first {
            c.redirected = true;
        }
        let Some(mut en) = self.series.get(&c.id) else {
            return;
        };
        if Engine::in_range(en, c.eps) {
            return;
        }
        if first {
            // The entry's own rule sent the episodes past the end of its destination
            // ("Shingeki no Kyojin: The Final Season - 60" by the rule for its absolute
            // numbering): the number was not that numbering. Start over from the entry and
            // the name's number; the translated number means nothing to the root's rules.
            c.id = id;
            c.eps = eps_in;
            c.notes.truncate(notes);
            c.redirected = redirected;
            let Some(e) = self.series.get(&id) else {
                return;
            };
            en = e;
        }
        let root = self.root(en);
        if root.id != en.id {
            let (eps, notes) = (c.eps.unwrap_or_default(), c.notes.len());
            if self.redirect(c, root.id) {
                let to = self.series.get(&c.id);
                if let Some(to) = to
                    && self.precedes(to, en)
                {
                    // The title names en, the root's rules place the number in an entry
                    // before it ("Shingeki no Kyojin: The Final Season - 33" would be Season
                    // 2 episode 8): the name contradicts itself, and renumbering from en
                    // would be a guess.
                    c.id = en.id;
                    c.eps = Some(eps);
                    c.notes.truncate(notes);
                    c.notes.push(format!(
                        "anime-relations places episode {} in an entry before this one",
                        format_ep(eps.last)
                    ));
                    c.score -= PENALTY_OUT_OF_RANGE;
                    c.disq = true;
                    return;
                }
                c.redirected = true;
                let Some(to) = to else {
                    return;
                };
                en = to;
                if Engine::in_range(en, c.eps) {
                    return;
                }
            }
        }
        if self.reverse(c, en) {
            return;
        }
        let eps = c.eps.unwrap_or_default();
        if let Some((to, eps)) = self.absolute(en, eps) {
            c.id = to.id;
            c.eps = Some(eps);
            c.redirected = true;
            c.score -= PENALTY_ABSOLUTE;
            c.notes
                .push("episodes renumbered along the sequel chain".to_owned());
            return;
        }
        if self.spans_sequels(en, eps) || self.ends_elsewhere(en, eps) {
            c.eps = Some(Episodes {
                first: eps.first,
                last: f64::from(en.episodes),
            });
            c.score -= PENALTY_SPANS;
            c.notes.push(
                "the batch continues past this entry; only this entry's episodes count".to_owned(),
            );
            return;
        }
        if special && c.real && !en.is_episodic() {
            // The name is the special's own title; the group numbers its specials its own
            // way ("Otona e no Kaidan S00E15").
            c.score -= PENALTY_SPECIAL_RANGE;
            c.eps = None; // which of the entry's episodes it is cannot be told
            c.notes
                .push("special numbered differently from the catalog".to_owned());
            return;
        }
        c.score -= PENALTY_OUT_OF_RANGE;
        c.disq = true;
        c.notes.push(format!(
            "episode {} is past the end of the entry",
            format_ep(eps.last)
        ));
    }

    /// Reports whether a range starts inside `en` and its end is redirected to another
    /// entry by anime-relations ("Steins;Gate 0 1-24": episode 24 is a special).
    fn ends_elsewhere(&self, en: &Entry, eps: Episodes) -> bool {
        if self.relations.is_none()
            || en.episodes == 0
            || eps.first < 1.0
            || eps.first > f64::from(en.episodes)
        {
            return false;
        }
        self.rel_redirect(en.id, ep_u32(eps.last))
            .is_some_and(|(d, _)| d != en.id)
    }

    /// Reports whether a range that starts inside a finished entry ends exactly at the end
    /// of a later season ("Fate/Zero 1-25" over two 13 + 12 episode entries).
    fn spans_sequels(&self, en: &Entry, eps: Episodes) -> bool {
        if eps.first < 1.0 || eps.first > f64::from(en.episodes) || eps.last != eps.last.trunc() {
            return false;
        }
        let mut end = f64::from(en.episodes);
        let mut seen = HashSet::from([en.id]);
        let mut cur = en;
        while cur.status == "FINISHED" && cur.episodes > 0 && cur.is_episodic() {
            let Some((next, _)) = self.next_season(cur, true) else {
                return false;
            };
            if seen.contains(&next.id) || next.episodes == 0 {
                return false;
            }
            seen.insert(next.id);
            end += f64::from(next.episodes);
            if end == eps.last {
                return true;
            }
            if end > eps.last {
                return false;
            }
            cur = next;
        }
        false
    }

    /// Applies the relation rules of entry `id` to `c`'s episodes. Both ends of the range
    /// must land in the same entry. A ".5" episode follows the whole episode before it.
    fn redirect(&self, c: &mut Cand, id: i64) -> bool {
        let Some(eps) = c.eps else {
            return false;
        };
        if self.relations.is_none() || eps.first < 1.0 {
            return false;
        }
        let (f, ff) = (eps.first.trunc(), eps.first.fract());
        let (l, lf) = (eps.last.trunc(), eps.last.fract());
        let (r1, r2) = (
            self.rel_redirect(id, ep_u32(f)),
            self.rel_redirect(id, ep_u32(l)),
        );
        let (d1, e1, e2) = match (r1, r2) {
            (None, None) => return false,
            (Some((d1, e1)), Some((d2, e2))) if d1 == d2 => (d1, e1, e2),
            _ => {
                c.notes
                    .push("episode range spans several entries".to_owned());
                return false;
            }
        };
        let (first, last) = (f64::from(e1) + ff, f64::from(e2) + lf);
        if d1 == c.id && first == eps.first && last == eps.last {
            return false; // self-redirect
        }
        c.id = d1;
        c.eps = Some(Episodes { first, last });
        c.notes.push("anime-relations redirect".to_owned());
        true
    }

    /// Applies the anime-relations rules whose destination is `en` to episodes past its end:
    /// "Re:Zero - 80" placed in the 4th season is episode 14 by the rule from season 1, also
    /// when season 1 is not in the catalog. Only one source entry may lead there; several
    /// make it ambiguous and the episodes stay as they are.
    ///
    /// The rule says where the episode goes, not that the name is that show: the placement
    /// keeps its own confidence (a folder, a title match, or the rule's source title, see
    /// `relation_candidates`), less `PENALTY_REVERSE`.
    pub(super) fn reverse(&self, c: &mut Cand, en: &Entry) -> bool {
        let Some(ceps) = c.eps else {
            return false;
        };
        if self.relations.is_none() || ceps.first < 1.0 {
            return false;
        }
        let (whole_first, frac_first) = (ceps.first.trunc(), ceps.first.fract());
        let (whole_last, frac_last) = (ceps.last.trunc(), ceps.last.fract());
        let (firsts, lasts) = (
            self.rel_into(en.id, ep_u32(whole_first)),
            self.rel_into(en.id, ep_u32(whole_last)),
        );
        if firsts.is_empty() && lasts.is_empty() {
            return false;
        }
        let mut hits = Vec::new();
        for from in &firsts {
            for to in &lasts {
                if from.src_id == to.src_id {
                    hits.push((from, to));
                }
            }
        }
        if hits.is_empty() {
            c.notes
                .push("episode range spans several anime-relations rules".to_owned());
            return false;
        }
        if hits.len() > 1 {
            c.notes.push(format!(
                "{} anime-relations rules lead into this entry from episode {}; which one applies cannot be told",
                hits.len(),
                format_ep(ceps.first)
            ));
            return false;
        }
        let (from_hop, to_hop) = hits[0];
        let eps = Episodes {
            first: f64::from(from_hop.episode) + frac_first,
            last: f64::from(to_hop.episode) + frac_last,
        };
        if !Engine::in_range(en, Some(eps)) {
            return false;
        }
        let from = if from_hop.src_title.is_empty() {
            "another entry"
        } else {
            &from_hop.src_title
        };
        c.notes.push(format!(
            "anime-relations: episode {} of {from} is episode {} of this entry",
            format_ep(ceps.first),
            format_ep(eps.first)
        ));
        c.eps = Some(eps);
        c.redirected = true;
        c.score -= PENALTY_REVERSE;
        true
    }

    /// Reports whether `eps` can exist in `en`. A ".5" episode counts as the whole episode
    /// before it.
    fn in_range(en: &Entry, eps: Option<Episodes>) -> bool {
        let m = en.max_episode();
        m == 0 || eps.unwrap_or_default().last.floor() <= f64::from(m)
    }

    /// Renumbers `eps` along the episodic sequel chain of `en`: an episode past the end of a
    /// finished entry with a known count continues in the next season.
    fn absolute<'a>(&'a self, en: &'a Entry, mut eps: Episodes) -> Option<(&'a Entry, Episodes)> {
        let mut cur = en;
        for _ in 0..30 {
            if cur.status != "FINISHED" || cur.episodes == 0 || !cur.is_episodic() {
                return None;
            }
            let n = f64::from(cur.episodes);
            if eps.first <= n {
                return None; // the range starts inside cur but does not fit
            }
            let (next, _) = self.next_season(cur, true)?;
            eps = Episodes {
                first: eps.first - n,
                last: eps.last - n,
            };
            cur = next;
            if Engine::in_range(cur, Some(eps)) {
                return Some((cur, eps));
            }
        }
        None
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
    use crate::recognition::testutil::{corpus_engine, fixture_catalog, table};
    use crate::recognition::{Engine, Method, Options, Series, Title, TitleKind};

    /// Re:Zero: the rule "21355:67-85 -> 189046:1-19!" makes `SubsPlease`'s "- 80" the 4th
    /// season's episode 14. Only the 4th season is in the catalog. (The "folder" subtest of
    /// mimamori's test needs `IdentifyIn`, which comes with the folder hints.)
    #[test]
    fn reverse_relations_untracked_source() {
        const REZERO4: i64 = 189_046;
        let (all, _) = fixture_catalog();
        let cat: Vec<Series> = all
            .iter()
            .filter(|s| ![21355, 108_632, 119_661, 163_134].contains(&s.id))
            .cloned()
            .collect();
        let e = corpus_engine(&cat);

        // (name, identified, the episode it becomes)
        let tests = [
            (
                "[SubsPlease] Re Zero kara Hajimeru Isekai Seikatsu - 80 (1080p) [ABCD1234].mkv",
                true,
                14.0,
            ),
            (
                "[SubsPlease] Re Zero kara Hajimeru Isekai Seikatsu - 82 (1080p) [ABCD1234].mkv",
                true,
                16.0,
            ),
            (
                "[Erai-raws] Re:Zero kara Hajimeru Isekai Seikatsu - 80 [1080p]",
                true,
                14.0,
            ),
            // Season 1's own numbers: season 1 is not in the catalog, so this is not the 4th
            // season.
            (
                "[SubsPlease] Re Zero kara Hajimeru Isekai Seikatsu - 14 (1080p) [ABCD1234].mkv",
                false,
                0.0,
            ),
            // Past every rule.
            (
                "[SubsPlease] Re Zero kara Hajimeru Isekai Seikatsu - 90 (1080p) [ABCD1234].mkv",
                false,
                0.0,
            ),
            // A stated later season does not number on.
            (
                "[Group] Re Zero kara Hajimeru Isekai Seikatsu S2 - 80 [1080p]",
                false,
                0.0,
            ),
        ];
        for (name, identified, want) in tests {
            let m = e.identify_name(name);
            assert_eq!(
                m.identified, identified,
                "{name}: identified={} ({} {:.2} {} {:?})",
                m.identified, m.series_id, m.confidence, m.method, m.notes
            );
            if identified {
                assert!(
                    m.series_id == REZERO4
                        && m.episodes.is_some_and(|x| x.first == want)
                        && m.method == Method::Relations,
                    "{name}: {} {:?} {}",
                    m.series_id,
                    m.episodes,
                    m.method
                );
            }
        }

        // The source is tracked: the forward redirect finds it by its own titles.
        let full = corpus_engine(&all);
        let m = full.identify_name(
            "[SubsPlease] Re Zero kara Hajimeru Isekai Seikatsu - 80 (1080p) [ABCD1234].mkv",
        );
        assert!(
            m.identified
                && m.series_id == REZERO4
                && m.episodes.is_some_and(|x| x.first == 14.0)
                && m.method != Method::Relations,
            "forward redirect: {m:?}"
        );
    }

    /// Two untracked sources lead into the same entry for the same episode: which one the
    /// name means cannot be told, so nothing is identified. (The `IdentifyIn` check of
    /// mimamori's test comes with the folder hints.)
    #[test]
    fn reverse_relations_ambiguous() {
        let tab = table(
            "# Alpha Show -> Gamma Show\n- 1|1|10:13-24 -> 3|3|30:1-12\n# Beta Show -> Gamma Show\n- 2|2|20:15-26 -> 3|3|30:1-12\n",
        );
        let e = Engine::new(
            Options {
                relations: Some(tab),
                ..Options::default()
            },
            &[Series {
                id: 30,
                format: "TV".into(),
                status: "FINISHED".into(),
                episodes: 12,
                titles: vec![Title {
                    text: "Gamma Show".into(),
                    kind: TitleKind::Main,
                }],
                ..Series::default()
            }],
        );
        let m = e.identify_name("[G] Alpha Show - 20 [1080p]");
        assert!(!m.identified, "name: {m:?}");
        // Only one source covers 14: Alpha's episode 14 is Gamma's 2.
        let m = e.identify_name("[G] Alpha Show - 14 [1080p]");
        assert!(
            m.identified && m.series_id == 30 && m.episodes.is_some_and(|x| x.first == 2.0),
            "single rule: {m:?}"
        );
        let m = e.identify_name("[G] Beta Show - 14 [1080p]");
        assert!(!m.identified, "another source's title: {m:?}");
    }
}
