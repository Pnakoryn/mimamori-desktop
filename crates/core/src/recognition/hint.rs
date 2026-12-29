//! Folder hints: the library scanner knows which series a folder belongs to, so a file
//! inside it ("01.mkv", "Show - 05.mkv" in "Show/Season 2/") is identified against that
//! series instead of by its title (mimamori `hint.go`).

use std::collections::{HashMap, HashSet, VecDeque};

use super::catalog::TitleKind;
use super::engine::{Engine, Entry, kind_rank};
use super::identify::{
    Cand, Match, Method, PENALTY_LONG_RUNNING, PENALTY_SEASON_MISSING, SCORE_SEQUEL_UNSURE,
};
use super::lookup::fractional;
use super::resolve::type_formats;
use crate::release::{Episodes, Info, Kind};

/// The show mapping of the folder's series in its layout season folder: a name carrying
/// season `season` numbers the series' episodes from `offset + 1` (`layout.Plan` names a
/// file `S{season}E{episode + offset}`). The default `Layout` is no layout folder.
#[derive(Debug, Clone, Copy, Default)]
pub struct Layout {
    /// The season the layout folder carries.
    pub season: u32,
    /// The episodes before the folder's series in that season.
    pub offset: u32,
}

impl Engine {
    /// Identifies a release the caller already places in series `series_id`, such as a
    /// file inside a library folder mapped to that series. The titles in `info` are
    /// ignored; what the name says about season, part, type and episodes still counts:
    ///
    /// - a stated season or part is counted from the franchise's first entry (a file
    ///   "S02E03" in the folder of season 1 belongs to season 2);
    /// - a movie, OVA or special type moves to the one entry of that format in the
    ///   franchise, and stays a type mismatch when there is none or more than one;
    /// - the episodes are redirected and checked as in [`Engine::identify`]
    ///   (anime-relations, absolute numbering along the SEQUEL chain).
    ///
    /// `base` is the confidence of the placement itself (the folder mapping's). Failed
    /// checks lower it as usual, so a file whose numbers do not fit the series stays
    /// unidentified.
    #[must_use]
    pub fn identify_in(&self, info: &Info, series_id: i64, base: f64) -> Match {
        self.identify_in_layout(info, series_id, base, Layout::default())
    }

    /// [`Engine::identify_in`] for a folder with a layout. A name that carries the
    /// layout's season and an episode above its offset is in layout numbering: it stays in
    /// the folder's series, with the offset taken off ("S01E13" in the folder of a second
    /// cour laid out from episode 13 is its episode 1). Any other name is identified as by
    /// `identify_in`, so "S01E05" there, an episode of the first cour, still moves to the
    /// season's first entry.
    #[must_use]
    pub fn identify_in_layout(&self, info: &Info, series_id: i64, base: f64, l: Layout) -> Match {
        let Some(en) = self.series.get(&series_id) else {
            return Match::default();
        };
        let mut info = info.clone();
        let mut c = Cand::new(
            en.id,
            Method::Folder,
            first_title(en),
            kind_rank(TitleKind::Folder),
            base.min(1.0),
        );

        // A season-0 layout needs the name's own S00 marker: a bare "Show - 05" states no season.
        let in_layout = (l.season > 0 && info.season == l.season)
            || (l.season == 0 && l.offset != 0 && info.s00);
        let off = f64::from(l.offset);
        match info.episodes {
            Some(eps) if in_layout && eps.first > off => {
                info.episodes = Some(Episodes {
                    first: eps.first - off,
                    last: eps.last - off,
                });
                c.notes
                    .push(format!("season {} of the folder's show mapping", l.season));
            }
            _ if info.season > 1 || info.part > 1 || (info.season == 1 && en.is_episodic()) => {
                self.hint_season(&mut c, en, &info);
            }
            _ => {}
        }
        if info.kind != Kind::Tv
            && !fractional(&info)
            && let Some(cur) = self.series.get(&c.id)
            && !type_formats(info.kind).contains(&cur.format.as_str())
        {
            self.hint_type(&mut c, info.kind);
        }
        self.resolve(&mut c, &info);
        self.decide(vec![c])
    }

    /// Moves `c` to the season or part the name states.
    fn hint_season(&self, c: &mut Cand, en: &Entry, info: &Info) {
        let (season, part) = (i64::from(info.season), i64::from(info.part));
        let found = if info.season >= 1 {
            let root = self.root(en);
            let mut f = self.season_entry(root, season, part);
            if f.is_none() && root.id != en.id {
                f = self.season_entry(en, season, part);
            }
            f
        } else {
            self.part_entry(en, part)
        };
        if let Some((target, sure)) = found {
            if target.id != en.id {
                c.id = target.id;
                c.title = first_title(target);
                c.notes.push(format!(
                    "season {} reached through SEQUEL relations from the folder's series",
                    season.max(1)
                ));
            }
            if !sure {
                c.score = c.score.min(SCORE_SEQUEL_UNSURE);
                c.notes.push("the SEQUEL chain branched".to_owned());
            }
        } else if Engine::long_running(en, info.episodes.as_ref()) {
            c.score -= PENALTY_LONG_RUNNING;
            c.notes
                .push("long-running entry: the season number is the group's own split".to_owned());
        } else {
            c.disq = true;
            // A part above 1 is a later cour of the season; the untracked sequel is its first.
            let id = self.missing_season(self.root(en), season);
            if season > 1 && part <= 1 && id != 0 {
                // negative: an entry outside the catalog
                let id = -id.abs();
                c.id = id;
                c.title = String::new();
                // resolve takes PENALTY_UNTRACKED off for the entry outside the catalog, in
                // place of PENALTY_SEASON_MISSING.
                c.notes.push(format!(
                    "season {season} is AniList {}, which is not in the catalog",
                    -id
                ));
                return;
            }
            c.score -= PENALTY_SEASON_MISSING;
            c.notes.push(format!(
                "the catalog has no season {season} for the folder's series"
            ));
        }
    }

    /// Moves `c` to the single entry of the franchise whose format fits `t`. When there is
    /// none, or several, `c` stays and the type check reports the mismatch.
    fn hint_type(&self, c: &mut Cand, t: Kind) {
        let fits: Vec<&Entry> = self
            .franchise(c.id)
            .into_iter()
            .filter_map(|id| self.series.get(&id))
            .filter(|en| type_formats(t).contains(&en.format.as_str()))
            .collect();
        match fits.as_slice() {
            [] => {}
            [only] => {
                c.id = only.id;
                c.title = first_title(only);
                c.notes
                    .push(format!("the only {t} entry of the folder's franchise"));
            }
            _ => c.notes.push(format!(
                "{} {t} entries in the folder's franchise",
                fits.len()
            )),
        }
    }

    /// Reports whether two catalog entries are connected through SEQUEL, PREQUEL or PARENT
    /// relations (in either direction) between tracked entries.
    #[must_use]
    pub fn same_franchise(&self, a: i64, b: i64) -> bool {
        a == b || self.franchise(a).contains(&b)
    }

    /// Every tracked entry connected to `id`, `id` included, sorted; empty when `id` is not
    /// tracked.
    fn franchise(&self, id: i64) -> Vec<i64> {
        if !self.series.contains_key(&id) {
            return Vec::new();
        }
        // Relations are stored on one side only for untracked or one-way links, so the graph
        // is made undirected first.
        let mut adj: HashMap<i64, Vec<i64>> = HashMap::new();
        for en in self.series.values() {
            for &o in en.sequels.iter().chain(&en.prequels).chain(&en.parents) {
                if self.series.contains_key(&o) {
                    adj.entry(en.id).or_default().push(o);
                    adj.entry(o).or_default().push(en.id);
                }
            }
        }
        let mut seen = HashSet::from([id]);
        let mut queue = VecDeque::from([id]);
        while let Some(cur) = queue.pop_front() {
            for &o in adj.get(&cur).into_iter().flatten() {
                if seen.insert(o) {
                    queue.push_back(o);
                }
            }
        }
        let mut out: Vec<i64> = seen.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// The first episodic entry of the series' franchise, following PREQUEL relations (the
    /// series itself when it has none); 0 when the series is not in the catalog. (mimamori's
    /// `Root`.)
    #[must_use]
    pub fn franchise_root(&self, id: i64) -> i64 {
        self.series.get(&id).map_or(0, |en| self.root(en).id)
    }
}

/// The entry's strongest title, for notes and `Match::title`.
pub(super) fn first_title(en: &Entry) -> String {
    en.titles
        .first()
        .map_or_else(String::new, |t| t.text.clone())
}

#[cfg(test)]
#[allow(
    clippy::float_cmp,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use crate::recognition::testutil::{corpus_engine, eps, fixture_catalog};
    use crate::recognition::{Series, Title, untracked};

    #[test]
    fn identify_in() {
        let (all, _) = fixture_catalog();
        let e = corpus_engine(&all);
        const MOB1: i64 = 21507;
        const MOB2: i64 = 101_338;
        const MOB3: i64 = 140_439;
        const MOB_OVA: i64 = 109_819;
        const AOT1: i64 = 16498;
        const AOT2: i64 = 20958;
        const KAGUYA1: i64 = 101_921;
        let ep = |a, b| Some(Episodes { first: a, last: b });
        let cases: Vec<(&str, Info, i64, i64, Option<[f64; 2]>, bool)> = vec![
            (
                "bare episode",
                Info {
                    episodes: ep(5., 5.),
                    ..Info::default()
                },
                MOB1,
                MOB1,
                Some([5., 5.]),
                true,
            ),
            (
                "title is ignored",
                Info {
                    title: "Something Else".into(),
                    episodes: ep(5., 5.),
                    ..Info::default()
                },
                MOB1,
                MOB1,
                Some([5., 5.]),
                true,
            ),
            (
                "season from the root",
                Info {
                    season: 2,
                    episodes: ep(3., 3.),
                    ..Info::default()
                },
                MOB1,
                MOB2,
                Some([3., 3.]),
                true,
            ),
            (
                "season counted from the root, not the folder's entry",
                Info {
                    season: 3,
                    episodes: ep(1., 1.),
                    ..Info::default()
                },
                MOB2,
                MOB3,
                Some([1., 1.]),
                true,
            ),
            (
                "season 1 in a sequel's folder",
                Info {
                    season: 1,
                    episodes: ep(1., 1.),
                    ..Info::default()
                },
                MOB2,
                MOB1,
                Some([1., 1.]),
                true,
            ),
            (
                "season folder without episodes",
                Info {
                    season: 2,
                    ..Info::default()
                },
                MOB1,
                MOB2,
                None,
                true,
            ),
            (
                "missing season",
                Info {
                    season: 4,
                    episodes: ep(1., 1.),
                    ..Info::default()
                },
                MOB1,
                MOB1,
                Some([1., 1.]),
                false,
            ),
            (
                "absolute numbering via anime-relations",
                Info {
                    episodes: ep(26., 26.),
                    ..Info::default()
                },
                AOT1,
                AOT2,
                Some([1., 1.]),
                true,
            ),
            (
                "episode past the end",
                Info {
                    episodes: ep(30., 30.),
                    ..Info::default()
                },
                MOB3,
                MOB3,
                Some([30., 30.]),
                false,
            ),
            (
                "the franchise's only special",
                Info {
                    kind: Kind::Special,
                    episodes: ep(1., 1.),
                    ..Info::default()
                },
                MOB1,
                MOB_OVA,
                Some([1., 1.]),
                true,
            ),
            (
                "several specials stay a mismatch",
                Info {
                    kind: Kind::Special,
                    episodes: ep(1., 1.),
                    ..Info::default()
                },
                KAGUYA1,
                KAGUYA1,
                Some([1., 1.]),
                false,
            ),
            (
                "multi-episode file",
                Info {
                    episodes: ep(1., 2.),
                    is_batch: true,
                    ..Info::default()
                },
                MOB1,
                MOB1,
                Some([1., 2.]),
                true,
            ),
        ];
        for (name, mut info, id, want_id, want_eps, identified) in cases {
            info.version = 1;
            let m = e.identify_in(&info, id, 0.97);
            assert!(
                m.series_id == want_id && m.identified == identified,
                "{name}: got {} identified={} ({:.2}, {:?}), want {want_id} identified={identified}",
                m.series_id,
                m.identified,
                m.confidence,
                m.notes
            );
            assert_eq!(m.method, Method::Folder, "{name}: method");
            if let Some(w) = want_eps {
                let got = m.episodes.map(|x| [x.first, x.last]);
                assert_eq!(got, Some(w), "{name}: episodes");
            }
        }
        let m = e.identify_in(
            &Info {
                version: 1,
                ..Info::default()
            },
            999_999_999,
            1.0,
        );
        assert!(
            m.method == Method::None && !m.identified,
            "untracked series: {m:?}"
        );
        let info = Info {
            version: 1,
            episodes: eps(1., 1.),
            ..Info::default()
        };
        let m = e.identify_in(&info, MOB1, 0.5);
        assert!(!m.identified, "a weak placement must not identify: {m:?}");
    }

    #[test]
    fn identify_in_layout() {
        let (all, _) = fixture_catalog();
        let e = corpus_engine(&all);
        const MOB1: i64 = 21507;
        const MOB2: i64 = 101_338;
        let s1 = |n| Info {
            season: 1,
            episodes: eps(n, n),
            version: 1,
            ..Info::default()
        };
        let l = Layout {
            season: 1,
            offset: 12,
        };
        // "S01E13" in layout numbering: episode 1 of the folder's series.
        let m = e.identify_in_layout(&s1(13.), MOB2, 0.97, l);
        assert!(m.identified && m.series_id == MOB2, "{m:?}");
        assert_eq!(m.episodes.map(|x| [x.first, x.last]), Some([1., 1.]));
        // "S01E05" is an episode of the first cour: season 1's entry.
        let m = e.identify_in_layout(&s1(5.), MOB2, 0.97, l);
        assert!(m.identified && m.series_id == MOB1, "{m:?}");
        assert_eq!(m.episodes.map(|x| [x.first, x.last]), Some([5., 5.]));
        // No layout: the same as identify_in.
        let m = e.identify_in_layout(&s1(13.), MOB2, 0.97, Layout::default());
        assert_eq!(m.series_id, e.identify_in(&s1(13.), MOB2, 0.97).series_id);
        // A season-0 layout needs the name's own S00 marker.
        let l0 = Layout {
            season: 0,
            offset: 2,
        };
        let sp = |s00| Info {
            s00,
            episodes: eps(3., 3.),
            version: 1,
            ..Info::default()
        };
        let m = e.identify_in_layout(&sp(true), MOB1, 0.97, l0);
        assert_eq!(m.episodes.map(|x| [x.first, x.last]), Some([1., 1.]));
        let m = e.identify_in_layout(&sp(false), MOB1, 0.97, l0);
        assert_eq!(m.episodes.map(|x| [x.first, x.last]), Some([3., 3.]));
    }

    #[test]
    fn franchise() {
        let (all, _) = fixture_catalog();
        let e = corpus_engine(&all);
        assert!(e.same_franchise(21507, 109_819) && e.same_franchise(140_439, 21507));
        assert!(!e.same_franchise(21507, 16498));
        assert_eq!(e.franchise_root(140_439), 21507);
        assert_eq!(e.franchise_root(999_999_999), 0);
    }

    /// A season the catalog lacks, one step past the folder's series with a single untracked
    /// SEQUEL, is that sequel: the suggestion names it.
    #[test]
    fn identify_in_untracked_next_season() {
        let show = |sequels: &[i64]| Series {
            id: 500,
            format: "TV".into(),
            status: "FINISHED".into(),
            episodes: 12,
            year: 2024,
            titles: vec![Title {
                text: "Kaiju Show".into(),
                kind: TitleKind::Main,
            }],
            sequels: sequels.to_vec(),
            ..Series::default()
        };
        let cases: [(&str, Vec<i64>, u32, u32, i64, &str); 4] = [
            (
                "one untracked sequel",
                vec![untracked(178_754)],
                2,
                0,
                untracked(178_754),
                "season 2 is AniList 178754, which is not in the catalog",
            ),
            (
                "two untracked sequels",
                vec![untracked(1), untracked(2)],
                2,
                0,
                500,
                "the catalog has no season 2",
            ),
            (
                "two seasons ahead",
                vec![untracked(178_754)],
                3,
                0,
                500,
                "the catalog has no season 3",
            ),
            (
                "later cour of the season",
                vec![untracked(178_754)],
                2,
                2,
                500,
                "the catalog has no season 2",
            ),
        ];
        for (name, sequels, season, part, want_id, note) in cases {
            let e = corpus_engine(&[show(&sequels)]);
            let info = Info {
                season,
                part,
                version: 1,
                episodes: eps(1., 1.),
                ..Info::default()
            };
            let m = e.identify_in(&info, 500, 0.97);
            assert!(
                m.series_id == want_id && !m.identified,
                "{name}: got {} identified={} {:?}, want {want_id} unidentified",
                m.series_id,
                m.identified,
                m.notes
            );
            assert!(
                m.notes.join("; ").contains(note),
                "{name}: notes {:?} lack {note:?}",
                m.notes
            );
        }
    }
}
