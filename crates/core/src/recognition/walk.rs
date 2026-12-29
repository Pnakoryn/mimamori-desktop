//! Relation walks over SEQUEL/PREQUEL links (mimamori `walk.go`). Only entries in the
//! catalog are visited, so a season the user does not track breaks the chain.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use super::engine::{Engine, Entry};
use super::normalize::lookup_form;

/// The highest season a SEQUEL walk can reach and still be sure.
const MAX_SURE_SEASON: i64 = 4;

/// Splits a title at a part or cour marker: group 1 is the title before it, group 2 or 3
/// the part number. Go's `\b`, `\s` and `\d` are ASCII-only, so they are here.
static RE_PART_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(.*?)[\t\n\x0c\r ]*(?:(?-u:\b)(?:part|cour)[\t\n\x0c\r ]*([0-9]+)|(?-u:\b)([0-9]+)(?:st|nd|rd|th)[\t\n\x0c\r ]+(?:part|cour))(?-u:\b)",
    )
    .expect("part marker regex")
});

/// The title before a part marker (lookup form) and the marker's number ("" when none).
fn part_marker(trigrams: &str) -> Option<(String, String)> {
    let c = RE_PART_MARKER.captures(trigrams)?;
    let n = format!(
        "{}{}",
        c.get(2).map_or("", |m| m.as_str()),
        c.get(3).map_or("", |m| m.as_str())
    );
    Some((lookup_form(c.get(1).map_or("", |m| m.as_str())), n))
}

impl Engine {
    /// The preceding entry: an episodic prequel if there is one, else any prequel.
    pub(super) fn prev(&self, en: &Entry) -> Option<&Entry> {
        self.pick(&en.prequels, true)
    }

    /// The following episodic entry. With `bridge` it looks through one non-episodic sequel
    /// (a film between two seasons). The flag is false when the choice was not obvious.
    pub(super) fn next_season(&self, en: &Entry, bridge: bool) -> Option<(&Entry, bool)> {
        if let Some(n) = self.pick(&en.sequels, false) {
            return Some((n, self.count_episodic(&en.sequels) == 1));
        }
        if !bridge {
            return None;
        }
        let mut found: Option<&Entry> = None;
        let mut ways = 0;
        for id in &en.sequels {
            if let Some(mid) = self.series.get(id)
                && !mid.is_episodic()
                && let Some(n) = self.pick(&mid.sequels, false)
            {
                if found.is_none() {
                    found = Some(n);
                }
                ways += 1;
            }
        }
        found.map(|n| (n, ways == 1))
    }

    /// The episodic entry among `ids` (earliest year, then lowest ID). With `fallback`, a
    /// non-episodic entry is returned when no episodic one exists.
    pub(super) fn pick(&self, ids: &[i64], fallback: bool) -> Option<&Entry> {
        let (mut best, mut other): (Option<&Entry>, Option<&Entry>) = (None, None);
        for id in ids {
            let Some(n) = self.series.get(id) else {
                continue;
            };
            if !n.is_episodic() {
                if other.is_none_or(|o| n.id < o.id) {
                    other = Some(n);
                }
                continue;
            }
            if best.is_none_or(|b| n.year < b.year || (n.year == b.year && n.id < b.id)) {
                best = Some(n);
            }
        }
        if best.is_none() && fallback {
            other
        } else {
            best
        }
    }

    fn count_episodic(&self, ids: &[i64]) -> usize {
        ids.iter()
            .filter(|id| self.series.get(id).is_some_and(|s| s.is_episodic()))
            .count()
    }

    /// The first episodic entry of `en`'s franchise, following prequels.
    pub(super) fn root<'a>(&'a self, en: &'a Entry) -> &'a Entry {
        self.root_depth(en).0
    }

    /// [`Engine::root`] plus the number of prequel steps from `en` to it.
    pub(super) fn root_depth<'a>(&'a self, en: &'a Entry) -> (&'a Entry, usize) {
        let (mut root, mut depth) = (en, 0);
        let mut seen = HashSet::from([en.id]);
        let mut steps = 0;
        let mut cur = self.prev(en);
        while let Some(c) = cur {
            if seen.contains(&c.id) {
                break;
            }
            seen.insert(c.id);
            steps += 1;
            if c.is_episodic() {
                (root, depth) = (c, steps);
            }
            cur = self.prev(c);
        }
        (root, depth)
    }

    /// Reports whether `en` is an earlier entry of `later`'s franchise: following prequels
    /// from `later` reaches `en`.
    pub(super) fn precedes(&self, en: &Entry, later: &Entry) -> bool {
        let mut seen = HashSet::from([later.id]);
        let mut cur = self.prev(later);
        while let Some(c) = cur {
            if seen.contains(&c.id) {
                break;
            }
            if c.id == en.id {
                return true;
            }
            seen.insert(c.id);
            cur = self.prev(c);
        }
        false
    }

    /// Finds the entry for season N, part P, counting from `en`, and whether the choice was
    /// sure. `None` when the chain does not reach that far.
    ///
    /// A sequel's own title with its season number ("Mob Psycho 100 II" S2, the name the
    /// default organise template gives) is that sequel: when the name states a season above
    /// 1 and counting N seasons from the franchise root lands on `en`, `en` is the season.
    /// Otherwise the matched title names the first season of its run ("Bleach: Sennen
    /// Kessen-hen" S4 is its fourth cour, not the fourth season of Bleach), so the count
    /// starts at `en`. Without a season above 1 (a part marker alone) the count starts at
    /// `en` and the root is the fallback: "Stardust Crusaders Part 2" is the cour after the
    /// matched entry, not the matched entry as the root's second part. Split-cour
    /// continuations ("Season 3 Part 2") do not start a new season. The flag is false when
    /// it had to guess at a branch.
    pub(super) fn season_entry<'a>(
        &'a self,
        en: &'a Entry,
        season: i64,
        part: i64,
    ) -> Option<(&'a Entry, bool)> {
        let season = season.max(1);
        if !en.is_episodic() {
            return (season == 1 && part <= 1).then_some((en, true));
        }
        let mut starts = [en, self.root(en)];
        if season > 1 {
            starts.reverse();
        }
        for start in starts {
            // A walk from the root counts only when it lands on en.
            if let Some((t, s)) = self.walk_seasons(start, season, part, false)
                && (start.id == en.id || t.id == en.id)
            {
                return Some((t, s));
            }
        }
        // Streaming services number cours that AniList calls parts as seasons ("Bleach:
        // Sennen Kessen-hen" S4 is its "Part 4"). Not when the season walk stopped at a
        // sequel the catalog does not have: that untracked entry may be the season the name
        // means ("SPY x FAMILY Season 2" with only season 1 and its second cour tracked).
        if part <= 1 && !self.stops_at_untracked(en, season) {
            return self.walk_seasons(en, season, 0, true);
        }
        None
    }

    /// Reports whether the SEQUEL walk from `en` towards `season` stops at an entry with a
    /// sequel that is not in the catalog.
    fn stops_at_untracked(&self, en: &Entry, season: i64) -> bool {
        let (cur, _, stopped) = self.walk_stop(en, season);
        stopped && self.untracked_sequel(cur)
    }

    /// Follows the SEQUEL walk from `en` towards `season`. When the chain ends short of it,
    /// it returns the last entry reached, the season that entry is and `stopped` = true.
    fn walk_stop<'a>(&'a self, en: &'a Entry, season: i64) -> (&'a Entry, i64, bool) {
        let mut cur = en;
        let mut seen = HashSet::from([cur.id]);
        let mut n = 1;
        while n < season {
            let Some((next, _)) = self.next_season(cur, true) else {
                return (cur, n, true);
            };
            if seen.contains(&next.id) {
                return (cur, n, true);
            }
            seen.insert(next.id);
            if !Engine::is_continuation(next, cur) {
                n += 1;
            }
            cur = next;
        }
        (cur, n, false)
    }

    /// The single sequel outside the catalog that the walk from `en` stops at exactly one
    /// season short of `season`: that sequel is the season. 0 when there is none, or
    /// several, or the gap is wider.
    pub(super) fn missing_season(&self, en: &Entry, season: i64) -> i64 {
        let (cur, reached, stopped) = self.walk_stop(en, season);
        if !stopped || reached != season - 1 {
            return 0;
        }
        let mut missing = 0;
        for &id in &cur.sequels {
            if self.series.contains_key(&id) {
                continue;
            }
            if missing != 0 {
                return 0;
            }
            missing = id;
        }
        missing
    }

    /// Reports whether `en` has a SEQUEL relation to an entry not in the catalog.
    fn untracked_sequel(&self, en: &Entry) -> bool {
        en.sequels.iter().any(|id| !self.series.contains_key(id))
    }

    fn walk_seasons<'a>(
        &'a self,
        start: &'a Entry,
        season: i64,
        part: i64,
        cours: bool,
    ) -> Option<(&'a Entry, bool)> {
        // Long walks pass many places where AniList and the groups split a show differently
        // ("Stardust Crusaders - Egypt-hen"), so they are never sure.
        let (mut cur, mut sure) = (start, season <= MAX_SURE_SEASON);
        let mut seen = HashSet::from([cur.id]);
        let mut n = 1;
        while n < season {
            let (next, s) = self.next_season(cur, true)?;
            if seen.contains(&next.id) {
                return None;
            }
            seen.insert(next.id);
            sure = sure && s;
            if cours || !Engine::is_continuation(next, cur) {
                n += 1;
            }
            cur = next;
        }
        if part > 1 {
            let (t, s) = self.part_entry(cur, part)?;
            return Some((t, sure && s));
        }
        Some((cur, sure))
    }

    /// Follows split-cour continuations from `en` to part P (`en` is part 1).
    pub(super) fn part_entry<'a>(&'a self, en: &'a Entry, part: i64) -> Option<(&'a Entry, bool)> {
        let (mut cur, mut sure) = (en, true);
        for _ in 1..part {
            let (next, s) = self.next_season(cur, false)?;
            if !Engine::is_continuation(next, cur) {
                return None;
            }
            sure = sure && s;
            cur = next;
        }
        Some((cur, sure))
    }

    /// Reports whether one of `en`'s titles is the title with lookup key `season` followed
    /// by a part or cour marker > 1 ("Shingeki no Kyojin Season 3 Part 2" for "Shingeki no
    /// Kyojin Season 3").
    pub(super) fn later_part_of(en: &Entry, season: &str) -> bool {
        en.titles.iter().any(|t| {
            part_marker(&t.f.trigrams).is_some_and(|(prefix, n)| n != "1" && prefix == season)
        })
    }

    /// Reports whether `en` is a later part of the season `prev` started: one of its titles
    /// is a title of `prev` followed by a part/cour marker > 1.
    pub(super) fn is_continuation(en: &Entry, prev: &Entry) -> bool {
        let prev_keys: HashSet<String> = prev
            .titles
            .iter()
            .map(|t| {
                part_marker(&t.f.trigrams).map_or_else(|| t.f.lookup.clone(), |(prefix, _)| prefix)
            })
            .collect();
        en.titles.iter().any(|t| {
            part_marker(&t.f.trigrams)
                .is_some_and(|(prefix, n)| n != "1" && prev_keys.contains(&prefix))
        })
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
    use crate::recognition::testutil::{corpus_engine, eps, fixture_catalog};
    use crate::release::Episodes;

    /// Pins the season walk and anime-relations redirection against the whole fixture
    /// catalog: a sequel's own title with its season number is that sequel, and a redirect
    /// that lands out of range is not redirected a second time.
    #[test]
    fn season_walk_and_redirects() {
        let (all, _) = fixture_catalog();
        let e = corpus_engine(&all);
        let tests: Vec<(&str, i64, Option<Episodes>)> = vec![
            // A sequel's own title plus its season number, as the default organise template
            // names it.
            (
                "Mob Psycho 100 II - S02E05 [SubsPlease][1080p].mkv",
                101_338,
                eps(5.0, 5.0),
            ),
            (
                "Overlord II - S02E05 [SubsPlease][1080p].mkv",
                98437,
                eps(5.0, 5.0),
            ),
            (
                "Boku no Hero Academia 2 - S02E05 [SubsPlease][1080p].mkv",
                21856,
                eps(5.0, 5.0),
            ),
            (
                "Sword Art Online II - S02E05 [SubsPlease][1080p].mkv",
                20594,
                eps(5.0, 5.0),
            ),
            (
                "Mushoku Tensei II - Isekai Ittara Honki Dasu - S02E05 [SubsPlease][1080p].mkv",
                146_065,
                eps(5.0, 5.0),
            ),
            (
                "Kekkon Yubiwa Monogatari II - S02E05 [SubsPlease][1080p].mkv",
                176_298,
                eps(5.0, 5.0),
            ),
            // The Final Season's own rule (17-75 -> its second part) lands out of range; the
            // root's rule places the absolute number.
            (
                "[SubsPlease] Shingeki no Kyojin (The Final Season) - 60 (1080p).mkv",
                110_277,
                eps(1.0, 1.0),
            ),
            (
                "[SubsPlease] Shingeki no Kyojin (The Final Season) - 68 (1080p).mkv",
                110_277,
                eps(9.0, 9.0),
            ),
            (
                "[SubsPlease] Shingeki no Kyojin (The Final Season) - 75 (1080p).mkv",
                110_277,
                eps(16.0, 16.0),
            ),
            (
                "[SubsPlease] Shingeki no Kyojin - 60 (1080p).mkv",
                110_277,
                eps(1.0, 1.0),
            ),
            (
                "[Group] Shingeki no Kyojin - 60-75 [1080p].mkv",
                110_277,
                eps(1.0, 16.0),
            ),
            // Identified without the relations walk too.
            (
                "[SubsPlease] Sousou no Frieren - 12v2 (1080p).mkv",
                154_587,
                eps(12.0, 12.0),
            ),
            (
                "[Group] Mob Psycho 100 2nd Season - 03 [1080p].mkv",
                101_338,
                eps(3.0, 3.0),
            ),
            (
                "Mob Psycho 100 - S02E05 [SubsPlease][1080p].mkv",
                101_338,
                eps(5.0, 5.0),
            ),
            ("Overlord - S02E05 [1080p].mkv", 98437, eps(5.0, 5.0)),
            (
                "[Group] Sousou no Frieren - 01-28 [BD][1080p].mkv",
                154_587,
                eps(1.0, 28.0),
            ),
            (
                "[SubsPlease] Sousou no Frieren (2023) - 10 (1080p).mkv",
                154_587,
                eps(10.0, 10.0),
            ),
            (
                "[SubsPlease] Mob Psycho 100 - 05 (1080p).mkv",
                21507,
                eps(5.0, 5.0),
            ),
            (
                "[Group] Steins;Gate 0 - 05 [1080p].mkv",
                21127,
                eps(5.0, 5.0),
            ),
            (
                "[Group] Jujutsu Kaisen 0 [1080p].mkv",
                131_573,
                eps(1.0, 1.0),
            ),
            (
                "[Group] 86 - Eighty Six - 12 [1080p].mkv",
                131_586,
                eps(1.0, 1.0),
            ),
            (
                "[Group] Shingeki no Kyojin - 24.5 [1080p].mkv",
                16498,
                eps(24.5, 24.5),
            ),
            (
                "[Group] Shingeki no Kyojin OVA - 02 [1080p].mkv",
                18397,
                eps(2.0, 2.0),
            ),
            (
                "[Group] Meitantei Conan - 1150 [1080p].mkv",
                235,
                eps(1150.0, 1150.0),
            ),
            // Not identified.
            ("[Group] 86 - 05 [1080p].mkv", 0, None),
            ("[Group] Mob Psycho 100 - 100 [1080p].mkv", 0, None),
            ("[SubsPlease] Chainsaw Man - 13 (1080p).mkv", 0, None),
            ("[Group] Overlord S4 - 14 [1080p].mkv", 0, None),
            (
                "[SubsPlease] Sousou no Frieren (2026) - 10 (1080p).mkv",
                0,
                None,
            ),
            // A part marker without a season above 1 counts from the matched entry: the root
            // walk is for a stated season.
            (
                "[Group] ジョジョの奇妙な冒険 スターダストクルセイダース Part 2 - 03 [1080p].mkv",
                20799,
                eps(3.0, 3.0),
            ),
            (
                "[Group] ジョジョの奇妙な冒険 スターダストクルセイダース S1 Part 2 - 03 [1080p].mkv",
                20799,
                eps(3.0, 3.0),
            ),
            (
                "[Group] Douluo Dalu: Nu Shi Mo Zhan Part 2 - 03 [1080p].mkv",
                155_092,
                eps(3.0, 3.0),
            ),
            // The root's rules must not place a number the named entry's own rule cannot
            // place in an earlier season.
            (
                "[Group] Shingeki no Kyojin: The Final Season - 33 [1080p].mkv",
                0,
                None,
            ),
            (
                "[Group] Shingeki no Kyojin: The Final Season - 34 [1080p].mkv",
                0,
                None,
            ),
            (
                "[Group] Shingeki no Kyojin: The Final Season - 35 [1080p].mkv",
                0,
                None,
            ),
            (
                "[Group] Shingeki no Kyojin: The Final Season - 36 [1080p].mkv",
                0,
                None,
            ),
            (
                "[Group] Shingeki no Kyojin: The Final Season - 37 [1080p].mkv",
                0,
                None,
            ),
            (
                "[Group] Shingeki no Kyojin: The Final Season - 38 [1080p].mkv",
                0,
                None,
            ),
            (
                "[Group] Shingeki no Kyojin: The Final Season - 39 [1080p].mkv",
                0,
                None,
            ),
            (
                "[Group] Shingeki no Kyojin: The Final Season - 40 [1080p].mkv",
                0,
                None,
            ),
            (
                "[Group] Shingeki no Kyojin: The Final Season - 41 [1080p].mkv",
                0,
                None,
            ),
        ];
        for (name, id, want) in tests {
            let m = e.identify_name(name);
            if id == 0 {
                assert!(
                    !m.identified,
                    "{name}: identified as {} {:?} ({:.2}), want unidentified",
                    m.series_id, m.episodes, m.confidence
                );
            } else {
                assert!(
                    m.identified && m.series_id == id && m.episodes == want,
                    "{name}: got {} {:?} ({:.2}, identified {}), want {id} {want:?}",
                    m.series_id,
                    m.episodes,
                    m.confidence,
                    m.identified
                );
            }
        }
    }
}
