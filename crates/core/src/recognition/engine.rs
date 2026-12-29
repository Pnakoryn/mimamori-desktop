//! The in-memory title index of the catalog (mimamori `engine.go`).

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::Arc;

use super::catalog::{Series, Title, TitleKind};
use super::normalize::{Forms, forms};
use super::overrides::{Compiled, Overrides};
use super::trigrams;
use crate::relations::Table;

/// The confidence a match needs to count as identified. Below it a release is
/// "unidentified" and is never downloaded automatically.
pub const DEFAULT_THRESHOLD: f64 = 0.8;

/// Options configure an [`Engine`].
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The minimum confidence of an identified match; 0 (or less) means
    /// [`DEFAULT_THRESHOLD`].
    pub threshold: f64,
    /// Redirects continuous or absolute episode numbers (anime-relations). `None`
    /// disables it. It speaks `AniList` IDs; the engine translates them from and to series
    /// IDs (see [`Series::anilist_id`]).
    pub relations: Option<Arc<Table>>,
}

/// Identifies releases and folder names against an in-memory title index of the catalog.
///
/// Identification takes `&self` and is safe from many threads at once; [`Engine::upsert`],
/// [`Engine::remove`] and [`Engine::set_overrides`] take `&mut self`, so a caller that
/// changes the index while it identifies wraps the engine in a lock.
/// Clone gives an independent copy, e.g. to reuse a built index (building one is slow).
#[derive(Debug, Clone)]
pub struct Engine {
    pub(super) threshold: f64,
    pub(super) relations: Option<Arc<Table>>,
    /// Indexed series. Iteration order never decides a result: whatever walks it sorts or
    /// compares totally afterwards.
    pub(super) series: HashMap<i64, Entry>,
    /// `AniList` ID -> series.
    pub(super) ext: HashMap<u32, i64>,
    /// Lookup-level key -> titles.
    pub(super) lookup: HashMap<String, Vec<Posting>>,
    /// Full-level key -> titles.
    pub(super) full: HashMap<String, Vec<Posting>>,
    /// Trigram -> titles containing it.
    pub(super) grams: HashMap<String, Vec<Posting>>,
    /// User pins and ignore patterns, `None` when there are none.
    pub(super) ov: Option<Compiled>,
}

/// One indexed series.
#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub(super) series: Series,
    pub(super) titles: Vec<IndexedTitle>,
}

impl Deref for Entry {
    type Target = Series;
    fn deref(&self) -> &Series {
        &self.series
    }
}

/// One title of a series at every normalisation level.
#[derive(Debug, Clone)]
pub(super) struct IndexedTitle {
    pub(super) text: String,
    pub(super) kind: TitleKind,
    pub(super) f: Forms,
    pub(super) grams: Vec<String>,
    /// Marks the generated "Title (Year)" alternative.
    pub(super) year: bool,
    /// Marks a generated part of a "Franchise: Subtitle" title: the franchise prefix
    /// ("Mushoku Tensei" of "Mushoku Tensei: Isekai Ittara Honki Dasu") or the subtitle
    /// (`suffix` true), which is specific to the entry.
    pub(super) derived: bool,
    pub(super) suffix: bool,
}

/// Points from an index key to one title of one series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Posting {
    pub(super) series: i64,
    /// Index into `Entry::titles`.
    pub(super) title: usize,
}

/// Orders title kinds: user titles beat main titles, which beat synonyms and then folder
/// names.
pub(super) fn kind_rank(k: TitleKind) -> u8 {
    match k {
        TitleKind::User => 0,
        TitleKind::Main => 1,
        TitleKind::Synonym => 2,
        TitleKind::Folder => 3,
    }
}

/// The shortest lookup key a generated franchise prefix may have; shorter ones ("86",
/// "C3") match too much.
const MIN_DERIVED_LEN: usize = 4;

/// Cuts "Franchise: Subtitle" style titles.
const SUBTITLE_SEPARATORS: [&str; 6] = [": ", " -", " –", " —", " ~", "～"];

/// A title cut at a subtitle separator.
pub(super) struct Split {
    pub(super) prefix: String,
    pub(super) suffix: String,
}

/// Cuts a title at each subtitle separator: "Kaiju No. 8 - Kaijuu 8-gou" gives the prefix
/// "Kaiju No. 8" and the suffix "Kaijuu 8-gou".
pub(super) fn subtitle_splits(s: &str) -> Vec<Split> {
    const TRIM: [char; 6] = [' ', '-', '–', '—', '~', '～'];
    let mut out = Vec::new();
    for sep in SUBTITLE_SEPARATORS {
        let mut off = 0;
        while let Some(i) = s[off..].find(sep) {
            let i = i + off;
            let (p, x) = (s[..i].trim(), s[i + sep.len()..].trim_matches(&TRIM[..]));
            if !p.is_empty() && !x.is_empty() {
                out.push(Split {
                    prefix: p.to_owned(),
                    suffix: x.to_owned(),
                });
            }
            off = i + sep.len();
        }
    }
    out
}

impl Engine {
    /// Builds an engine over the given catalog.
    #[must_use]
    pub fn new(opts: Options, catalog: &[Series]) -> Engine {
        let mut e = Engine {
            threshold: if opts.threshold > 0.0 {
                opts.threshold
            } else {
                DEFAULT_THRESHOLD
            },
            relations: opts.relations,
            series: HashMap::with_capacity(catalog.len()),
            ext: HashMap::with_capacity(catalog.len()),
            lookup: HashMap::with_capacity(catalog.len() * 6),
            full: HashMap::with_capacity(catalog.len() * 6),
            grams: HashMap::with_capacity(catalog.len() * 20),
            ov: None,
        };
        e.upsert(catalog);
        e
    }

    /// The confidence an identified match needs.
    #[must_use]
    pub fn threshold(&self) -> f64 {
        self.threshold
    }

    /// The number of indexed series.
    #[must_use]
    pub fn len(&self) -> usize {
        self.series.len()
    }

    /// Reports whether no series is indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.series.is_empty()
    }

    /// Adds series to the index, replacing any existing entry with the same ID. Call it
    /// when a series or its titles change; the rest of the index is left alone.
    pub fn upsert(&mut self, catalog: &[Series]) {
        for s in catalog {
            let en = build_entry(s.clone());
            let id = en.series.id;
            self.remove_one(id);
            if let Some(a) = en.series.anilist_id {
                self.ext.insert(a, id);
            }
            for (ti, t) in en.titles.iter().enumerate() {
                let p = Posting {
                    series: id,
                    title: ti,
                };
                self.lookup.entry(t.f.lookup.clone()).or_default().push(p);
                if t.year || t.derived {
                    continue; // generated forms add nothing at the full level or for fuzzy matching
                }
                self.full.entry(t.f.full.clone()).or_default().push(p);
                for g in &t.grams {
                    self.grams.entry(g.clone()).or_default().push(p);
                }
            }
            self.series.insert(id, en);
        }
    }

    /// Drops series from the index.
    pub fn remove(&mut self, ids: &[i64]) {
        for &id in ids {
            self.remove_one(id);
        }
    }

    /// Drops every indexed series for which `keep` returns false. Call it when series left
    /// the catalog (merged into another or deleted).
    pub fn retain(&mut self, mut keep: impl FnMut(i64) -> bool) {
        let gone: Vec<i64> = self
            .series
            .keys()
            .copied()
            .filter(|&id| !keep(id))
            .collect();
        self.remove(&gone);
    }

    fn remove_one(&mut self, id: i64) {
        let Some(en) = self.series.remove(&id) else {
            return;
        };
        if let Some(a) = en.series.anilist_id
            && self.ext.get(&a) == Some(&id)
        {
            self.ext.remove(&a);
        }
        for t in &en.titles {
            drop_posting(&mut self.lookup, &t.f.lookup, id);
            drop_posting(&mut self.full, &t.f.full, id);
            for g in &t.grams {
                drop_posting(&mut self.grams, g, id);
            }
        }
    }

    /// Replaces the engine's pins and ignore patterns.
    #[allow(clippy::needless_pass_by_value)] // the caller hands the corrections over
    pub fn set_overrides(&mut self, o: Overrides) {
        self.ov = Some(Compiled::new(&o));
    }
}

fn drop_posting(m: &mut HashMap<String, Vec<Posting>>, key: &str, id: i64) {
    let Some(ps) = m.get_mut(key) else {
        return;
    };
    ps.retain(|p| p.series != id);
    if ps.is_empty() {
        m.remove(key);
    }
}

/// Normalises every title of `s` and adds the generated alternatives: "Title (Year)" and
/// the franchise prefix of "Franchise: Subtitle" titles.
fn build_entry(s: Series) -> Entry {
    let mut titles: Vec<IndexedTitle> = Vec::new();
    let mut seen: HashSet<String> = HashSet::with_capacity(s.titles.len() * 3);
    let mut add = |text: &str, kind: TitleKind, year: bool, derived: bool, suffix: bool| {
        let f = forms(text);
        let key = format!("{}\0{}", f.lookup, f.full);
        if f.lookup.is_empty() || seen.contains(&key) {
            return;
        }
        if derived && (seen.contains(&f.lookup) || f.lookup.chars().count() < MIN_DERIVED_LEN) {
            return; // already a real title, or too short to be safe
        }
        seen.insert(key);
        seen.insert(f.lookup.clone());
        let grams = if year || derived {
            Vec::new()
        } else {
            trigrams(&f.trigrams)
        };
        titles.push(IndexedTitle {
            text: text.to_owned(),
            kind,
            f,
            grams,
            year,
            derived,
            suffix,
        });
    };
    // Stronger kinds first, so a title listed twice keeps its best kind.
    let mut sorted: Vec<&Title> = s.titles.iter().collect();
    sorted.sort_by_key(|t| kind_rank(t.kind)); // stable
    for t in &sorted {
        add(&t.text, t.kind, false, false, false);
    }
    if s.year > 0 {
        let y = s.year;
        for t in &sorted {
            if matches!(t.kind, TitleKind::Main | TitleKind::Synonym) {
                add(&format!("{} ({y})", t.text), t.kind, true, false, false);
            }
        }
    }
    for t in &sorted {
        for sp in subtitle_splits(&t.text) {
            add(&sp.prefix, t.kind, false, true, false);
            add(&sp.suffix, t.kind, false, true, true);
        }
    }
    Entry { series: s, titles }
}

#[cfg(test)]
#[allow(
    clippy::float_cmp, // episode numbers are compared exactly
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use crate::recognition::testutil::{eps, fake_relations, test_catalog};
    use crate::recognition::{Match, Method};
    use crate::release::{Episodes, Info, Kind};

    struct Case {
        name: &'static str,
        info: Info,
        id: i64,
        eps: Option<Episodes>,
        method: Option<Method>,
        identified: bool,
    }

    fn case(
        name: &'static str,
        info: Info,
        id: i64,
        eps: Option<Episodes>,
        method: Option<Method>,
        identified: bool,
    ) -> Case {
        Case {
            name,
            info,
            id,
            eps,
            method,
            identified,
        }
    }

    fn info(title: &str, eps: Option<Episodes>) -> Info {
        Info {
            title: title.into(),
            episodes: eps,
            ..Info::default()
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn identify() {
        let e = Engine::new(
            Options {
                relations: Some(fake_relations()),
                ..Options::default()
            },
            &test_catalog(),
        );
        let x = Some(Method::Exact);
        let season = |title: &str, season, part, e| Info {
            season,
            part,
            ..info(title, e)
        };
        let kind = |title: &str, kind, year, e| Info {
            kind,
            year,
            ..info(title, e)
        };
        let tests = vec![
            case(
                "exact main",
                info("Sousou no Frieren", eps(5.0, 5.0)),
                1,
                eps(5.0, 5.0),
                x,
                true,
            ),
            case(
                "exact english",
                info("Frieren - Beyond Journey's End", eps(5.0, 5.0)),
                1,
                eps(5.0, 5.0),
                x,
                true,
            ),
            case(
                "user title",
                info("DunMeshi", eps(3.0, 3.0)),
                40,
                eps(3.0, 3.0),
                x,
                true,
            ),
            case(
                "season extension",
                season("Sousou no Frieren", 2, 0, eps(10.0, 10.0)),
                2,
                eps(10.0, 10.0),
                Some(Method::Season),
                true,
            ),
            case(
                "season not aired yet",
                season("Sousou no Frieren", 2, 0, eps(14.0, 14.0)),
                2,
                eps(14.0, 14.0),
                Some(Method::Season),
                false,
            ),
            case(
                "sequel chain",
                season("Jujutsu Kaisen", 3, 0, eps(2.0, 2.0)),
                72,
                eps(2.0, 2.0),
                Some(Method::Sequel),
                true,
            ),
            case(
                "season skips split cour",
                season("Shingeki no Kyojin", 4, 0, eps(1.0, 1.0)),
                34,
                eps(1.0, 1.0),
                Some(Method::Sequel),
                true,
            ),
            case(
                "season part",
                season("Shingeki no Kyojin", 3, 2, eps(1.0, 1.0)),
                33,
                eps(1.0, 1.0),
                Some(Method::Season),
                true,
            ),
            case(
                "relations redirect",
                info("Jujutsu Kaisen", eps(50.0, 50.0)),
                72,
                eps(3.0, 3.0),
                x,
                true,
            ),
            case(
                "absolute along chain",
                info("Jujutsu Kaisen", eps(30.0, 30.0)),
                71,
                eps(6.0, 6.0),
                x,
                true,
            ),
            case(
                "merged title number",
                info("Mob Psycho", eps(100.0, 100.0)),
                100,
                None,
                Some(Method::Merged),
                true,
            ),
            case(
                "title ends in number",
                info("Steins;Gate 0", eps(4.0, 4.0)),
                11,
                eps(4.0, 4.0),
                x,
                true,
            ),
            case(
                "roman numeral",
                info("Mob Psycho 100 III", eps(4.0, 4.0)),
                102,
                eps(4.0, 4.0),
                x,
                true,
            ),
            case(
                "punctuation decides",
                info("Hataraku Maou-sama!!", eps(4.0, 4.0)),
                21,
                eps(4.0, 4.0),
                x,
                true,
            ),
            case(
                "english season title",
                season("Kaguya-sama - Love is War", 2, 0, eps(4.0, 4.0)),
                51,
                eps(4.0, 4.0),
                Some(Method::Season),
                true,
            ),
            case(
                "plain title beats a bracketed one",
                info("Fruits Basket", eps(5.0, 5.0)),
                60,
                eps(5.0, 5.0),
                x,
                true,
            ),
            case(
                "year picks the remake",
                kind("Fruits Basket", Kind::Tv, 2019, eps(5.0, 5.0)),
                61,
                eps(5.0, 5.0),
                x,
                true,
            ),
            case(
                "tie is unidentified",
                info("Ghost Hunt", eps(5.0, 5.0)),
                0,
                eps(5.0, 5.0),
                x,
                false,
            ),
            case(
                "year breaks the tie",
                kind("Ghost Hunt", Kind::Tv, 2020, eps(5.0, 5.0)),
                63,
                eps(5.0, 5.0),
                x,
                true,
            ),
            case(
                "movie",
                kind("Demon Slayer - Mugen Train", Kind::Movie, 0, None),
                80,
                eps(1.0, 1.0),
                x,
                true,
            ),
            case(
                "batch covers the season",
                Info {
                    is_batch: true,
                    ..info("Dungeon Meshi", None)
                },
                40,
                eps(1.0, 24.0),
                x,
                true,
            ),
            case(
                "episode out of range",
                info("Dungeon Meshi", eps(30.0, 30.0)),
                40,
                eps(30.0, 30.0),
                x,
                false,
            ),
            case(
                "season missing",
                season("Dungeon Meshi", 2, 0, eps(1.0, 1.0)),
                40,
                eps(1.0, 1.0),
                x,
                false,
            ),
            case(
                "year mismatch",
                kind("Dungeon Meshi", Kind::Tv, 2010, eps(1.0, 1.0)),
                40,
                eps(1.0, 1.0),
                x,
                false,
            ),
            case(
                "movie name for a series",
                kind("Dungeon Meshi", Kind::Movie, 0, None),
                40,
                None,
                x,
                false,
            ),
            case(
                "alt title only",
                Info {
                    alt_titles: vec!["Delicious in Dungeon".into()],
                    ..info("Dungeon Gohan", eps(2.0, 2.0))
                },
                40,
                eps(2.0, 2.0),
                x,
                false,
            ),
            case(
                "alt title with the year",
                Info {
                    alt_titles: vec!["Fruits Basket (2019)".into()],
                    year: 2019,
                    ..info("Fruits Basket", eps(2.0, 2.0))
                },
                61,
                eps(2.0, 2.0),
                x,
                true,
            ),
            case(
                "franchise prefix and sequel chain",
                season("Kaguya-sama wa Kokurasetai", 2, 0, eps(3.0, 3.0)),
                51,
                eps(3.0, 3.0),
                Some(Method::Sequel),
                true,
            ),
            case(
                "unique franchise prefix",
                info("Kaguya-sama wa Kokurasetai", eps(3.0, 3.0)),
                50,
                eps(3.0, 3.0),
                x,
                true,
            ),
            case(
                "shared franchise prefix",
                info(
                    "Shingeki no Kyojin: The Final Season - Kanketsu-hen",
                    eps(1.0, 1.0),
                ),
                0,
                None,
                None,
                false,
            ),
            case(
                "special by fraction",
                kind("Dungeon Meshi", Kind::Special, 0, eps(12.5, 12.5)),
                40,
                eps(12.5, 12.5),
                x,
                true,
            ),
            case(
                "special on a TV entry",
                kind("Dungeon Meshi", Kind::Special, 0, eps(1.0, 1.0)),
                40,
                eps(1.0, 1.0),
                x,
                false,
            ),
            case(
                "episode title names a special",
                Info {
                    episode_title: "Mugen Ressha-hen".into(),
                    kind: Kind::Movie,
                    ..info("Kimetsu no Yaiba Movie", None)
                },
                80,
                eps(1.0, 1.0),
                x,
                true,
            ),
            case(
                "fuzzy",
                info("Sousou no Frieren Beyond", eps(2.0, 2.0)),
                1,
                eps(2.0, 2.0),
                Some(Method::Fuzzy),
                false,
            ),
            case(
                "unknown",
                info("Completely Different Show", eps(2.0, 2.0)),
                0,
                None,
                None,
                false,
            ),
        ];
        for tt in tests {
            let m: Match = e.identify(&tt.info);
            assert_eq!(
                m.identified, tt.identified,
                "{}: confidence {:.2}; {m:?}",
                tt.name, m.confidence
            );
            if tt.id == 0 {
                continue;
            }
            assert_eq!(m.series_id, tt.id, "{}: {m:?}", tt.name);
            assert_eq!(m.episodes, tt.eps, "{}: episodes", tt.name);
            if let Some(method) = tt.method {
                assert_eq!(m.method, method, "{}: method", tt.name);
            }
            assert_eq!(
                m.identified,
                m.confidence >= e.threshold(),
                "{}: identified disagrees with confidence",
                tt.name
            );
        }
    }

    #[test]
    fn identify_name_and_title() {
        let e = Engine::new(Options::default(), &test_catalog());
        let m = e.identify_name("[SubsPlease] Sousou no Frieren S2 - 10 (1080p) [7D35515E].mkv");
        assert!(
            m.series_id == 2 && m.identified && m.episodes.is_some_and(|x| x.first == 10.0),
            "{m:?}"
        );
        // A folder name keeps its trailing number.
        let m = e.identify_title("Mob Psycho 100");
        assert!(
            m.series_id == 100 && m.identified && m.episodes.is_none(),
            "{m:?}"
        );
        let m = e.identify_title("");
        assert!(
            m.method == Method::None && !m.identified,
            "empty title = {m:?}"
        );
    }

    #[test]
    fn alternatives_and_notes() {
        let e = Engine::new(Options::default(), &test_catalog());
        let m = e.identify(&info("Ghost Hunt", eps(5.0, 5.0)));
        assert!(
            m.alternatives.len() == 1 && m.confidence <= 0.7,
            "tie: {m:?}"
        );
        let ids = [m.series_id, m.alternatives[0].series_id];
        assert!(
            ids.contains(&62) && ids.contains(&63),
            "tie candidates = {m:?}"
        );
        assert!(m.notes.join("; ").contains("tied"), "notes = {:?}", m.notes);
    }

    #[test]
    fn incremental_index() {
        let cat = test_catalog();
        let mut e = Engine::new(
            Options {
                threshold: 0.9,
                ..Options::default()
            },
            &cat,
        );
        assert!((e.threshold() - 0.9).abs() < f64::EPSILON);
        assert_eq!(e.len(), cat.len());
        let frieren = Info {
            season: 2,
            ..info("Sousou no Frieren", eps(3.0, 3.0))
        };
        assert_eq!(e.identify(&frieren).series_id, 2, "before");
        e.remove(&[2]);
        let m = e.identify(&frieren);
        assert!(!m.identified && m.series_id != 2, "after remove: {m:?}");
        // Renaming a series replaces its old titles.
        let mut s = cat[2].clone(); // Steins;Gate
        s.titles = vec![Title {
            text: "Steins Gate Renamed".into(),
            kind: TitleKind::User,
        }];
        e.upsert(&[s]);
        let m = e.identify_title("Steins;Gate");
        assert!(!m.identified, "old title still indexed: {m:?}");
        let m = e.identify_title("Steins Gate Renamed");
        assert!(m.series_id == 10 && m.identified, "new title: {m:?}");
        e.remove(&[10, 999]);
        assert_eq!(e.len(), cat.len() - 2);
        for (k, ps) in &e.lookup {
            assert!(
                ps.iter().all(|p| p.series != 10 && p.series != 2),
                "stale posting {k:?}"
            );
        }
        for (g, rs) in &e.grams {
            assert!(
                rs.iter().all(|r| r.series != 10 && r.series != 2),
                "stale gram {g:?}"
            );
        }
    }

    #[test]
    fn engine_is_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<Engine>();
    }

    #[test]
    fn subtitle_splits_cut_at_each_separator() {
        let got: Vec<(String, String)> = subtitle_splits("Kaiju No. 8 - Kaijuu 8-gou")
            .into_iter()
            .map(|s| (s.prefix, s.suffix))
            .collect();
        assert_eq!(
            got,
            vec![("Kaiju No. 8".to_owned(), "Kaijuu 8-gou".to_owned())]
        );
        assert!(subtitle_splits("Plain Title").is_empty());
    }
}
