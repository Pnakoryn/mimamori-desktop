//! Settling a tie: two entries of a franchise can share a title once punctuation is gone
//! ("Kaguya-sama: Love is War" and "Kaguya-sama: Love is War?"), and a library folder
//! cannot carry the difference anyway ("?" and ":" are not allowed in Windows or SMB
//! names). The folder name then ties. What the folder holds usually tells them apart
//! (mimamori `settle.go`).

use super::engine::{Engine, subtitle_splits};
use super::hint::first_title;
use super::identify::{AMBIGUOUS_CAP, Match, Method};
use super::normalize::forms;
use crate::release::{Info, Kind, parse};

/// The confidence of a tie that the folder's contents settled.
const SCORE_SETTLED: f64 = 0.88;

/// What a library folder holds, for [`Engine::settle`].
#[derive(Debug, Clone, Default)]
pub struct FolderContents {
    /// The folder name; a year in it ("Show (2019)") counts.
    pub name: String,
    /// The parsed names of the episode files inside, subfolders that say nothing of their
    /// own ("1080p", "[Group] Show (01-12)") included.
    pub files: Vec<Info>,
    /// Set when the folder has season subfolders ("Season 2"): it is the franchise's first
    /// season.
    pub season_folders: bool,
}

/// Scores a candidate for one rule; the second argument is the candidates still left.
type Score<'a> = &'a dyn Fn(i64, &[i64]) -> usize;

impl Engine {
    /// Chooses one of the tied series of a folder name ([`Match::tied`]) from what the
    /// folder holds. Each rule keeps the candidates that do best on it, as long as one is
    /// left; the first rule that leaves exactly one decides:
    ///
    /// 1. year: the folder name's year is the entry's season year (or one off);
    /// 2. fit: the most files fit the entry as the folder's series
    ///    ([`Engine::identify_in`]): their stated season, counted along the SEQUEL
    ///    relations from the franchise's first entry, their type and their episode numbers
    ///    against its episode count;
    /// 3. names: most files (more than half) are identified as the entry by their own name;
    /// 4. relations: a folder with season subfolders is its franchise's first entry;
    /// 5. punctuation: most files' own names match the entry's title with its punctuation
    ///    ("Kokurasetai" for season 1, "Kokurasetai?" for season 2).
    ///
    /// The result is identified only when one candidate is left; otherwise it is
    /// unidentified with the remaining candidates in `tied`, and the folder must be mapped
    /// by hand.
    #[must_use]
    pub fn settle(&self, tied: &[i64], fc: &FolderContents) -> Match {
        let mut left: Vec<i64> = Vec::new();
        for &id in tied {
            if self.series.contains_key(&id) && !left.contains(&id) {
                left.push(id);
            }
        }
        if left.is_empty() {
            return Match::default();
        }
        let mut notes: Vec<String> = Vec::new();
        // keep applies one rule: the candidates with the best score (at least need) stay.
        let mut keep = |rule: &str, need: usize, score: Score| -> bool {
            if left.len() < 2 {
                return left.len() == 1;
            }
            let scores: Vec<usize> = left.iter().map(|&id| score(id, &left)).collect();
            let best = scores.iter().copied().max().unwrap_or(0);
            if best < need.max(1) {
                return false;
            }
            let out: Vec<i64> = left
                .iter()
                .zip(&scores)
                .filter(|&(_, &s)| s == best)
                .map(|(&id, _)| id)
                .collect();
            if out.len() < left.len() {
                notes.push(rule.to_owned());
            }
            left = out;
            left.len() == 1
        };

        let year = i64::from(parse(&fc.name).year);
        let own: Vec<Match> = fc.files.iter().map(|f| self.identify(f)).collect();
        // A vote by name needs most of the files: one odd name among many that tie says little.
        let majority = fc.files.len() / 2 + 1;
        let decided = keep("the folder's year is the season year", 1, &|id, _| {
            let y = i64::from(self.series.get(&id).map_or(0, |en| en.year));
            if year == 0 || y == 0 {
                0
            } else if y == year {
                2
            } else {
                usize::from(y == year - 1 || y == year + 1)
            }
        }) || keep(
            "more files fit it (season, type and episode numbers)",
            1,
            &|id, _| {
                fc.files
                    .iter()
                    .filter(|info| !(info.episodes.is_none() && info.kind == Kind::Tv))
                    .filter(|info| {
                        let m = self.identify_in(info, id, 1.0);
                        m.identified && m.series_id == id && m.episodes.is_some()
                    })
                    .count()
            },
        ) || keep("most files are named after it", majority, &|id, _| {
            own.iter()
                .filter(|m| m.identified && m.series_id == id)
                .count()
        }) || keep(
            "the folder has season folders, so it is the first season",
            1,
            &|id, _| usize::from(fc.season_folders && self.franchise_root(id) == id),
        ) || keep(
            "most files carry its title's punctuation",
            majority,
            &|id, rivals| {
                fc.files
                    .iter()
                    .filter(|f| self.punctuated(&f.title, id, rivals))
                    .count()
            },
        );

        let mut m = Match {
            series_id: left[0],
            method: Method::Contents,
            notes,
            ..Match::default()
        };
        if decided {
            m.confidence = SCORE_SETTLED;
            m.identified = m.confidence >= self.threshold;
            m.notes.insert(
                0,
                format!(
                    "the folder name fits {} series; its contents decided",
                    tied.len()
                ),
            );
            return m;
        }
        m.confidence = AMBIGUOUS_CAP;
        m.notes.push(format!(
            "the folder name fits {} series and its contents do not tell them apart: {}",
            left.len(),
            self.titles(&left)
        ));
        m.tied = left;
        m
    }

    /// Reports whether `title`, or the franchise prefix or subtitle of it, equals a title
    /// of series `id` with its punctuation ("Hataraku Maou-sama!!" is season 2's,
    /// "Maou-sama!" season 1's).
    ///
    /// A missing character that file names cannot hold proves nothing: "?" and ":" are not
    /// allowed on Windows or SMB shares, so "Kaguya-sama wa Kokurasetai" may well be season
    /// 2 ("Kokurasetai?") renamed by the uploader's file system. Such a title does not count
    /// for `id` when another of the rivals has a title that differs from it only by those
    /// characters.
    fn punctuated(&self, title: &str, id: i64, rivals: &[i64]) -> bool {
        if title.is_empty() {
            return false;
        }
        let Some(en) = self.series.get(&id) else {
            return false;
        };
        let mut qs = vec![forms(title)];
        for sp in subtitle_splits(title) {
            qs.push(forms(&sp.prefix));
            qs.push(forms(&sp.suffix));
        }
        qs.iter().any(|q| {
            if !en
                .titles
                .iter()
                .any(|t| t.f.lookup == q.lookup && t.f.minimal == q.minimal)
            {
                return false;
            }
            // A rival's title differs only by characters a file name cannot hold.
            let lost = rivals.iter().filter(|&&o| o != id).any(|o| {
                self.series.get(o).is_some_and(|oe| {
                    oe.titles.iter().any(|t| {
                        t.f.lookup == q.lookup
                            && t.f.minimal != q.minimal
                            && unsafe_only(&t.f.minimal, &q.minimal)
                    })
                })
            });
            !lost
        })
    }

    /// Lists series for a note: "Title [id], Title [id]".
    fn titles(&self, ids: &[i64]) -> String {
        ids.iter()
            .map(|&id| {
                let t = self
                    .series
                    .get(&id)
                    .map_or_else(String::new, |en| first_title(en) + " ");
                format!("{t}[{id}]")
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Cannot appear in Windows (and SMB) file names.
const UNSAFE_CHARS: &str = "\\/:*?\"<>|";

/// Reports whether `a` becomes `b` by dropping characters a file name cannot hold (and the
/// spaces next to them).
fn unsafe_only(a: &str, b: &str) -> bool {
    let strip = |s: &str| -> String {
        let s: String = s
            .chars()
            .map(|r| if UNSAFE_CHARS.contains(r) { ' ' } else { r })
            .collect();
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    strip(a) == strip(b) && a.len() > b.len()
}

#[cfg(test)]
#[allow(clippy::too_many_lines, clippy::type_complexity)]
mod tests {
    use super::*;
    use crate::recognition::testutil::{corpus_engine, fixture_catalog};
    use crate::release::Episodes;

    // Title collisions of the fixture catalog that differ only in punctuation.
    const KAGUYA1: i64 = 101_921; // "Love is War", 12 episodes
    const KAGUYA2: i64 = 112_641; // "Love is War?", 12 episodes
    const DEVIL1: i64 = 15809; // "Part-Timer!" (13, 2013)
    const DEVIL2: i64 = 130_592; // "Part-Timer!!" (12, 2022)
    const DOG_DAYS1: i64 = 10155; // "Dog Days", 13 episodes
    const DOG_DAYS2: i64 = 11783; // "Dog Days'", 13 episodes

    #[test]
    fn match_tied() {
        let (all, _) = fixture_catalog();
        let e = corpus_engine(&all);
        let cases: [(&str, Vec<i64>); 4] = [
            ("Kaguya-sama Love is War", vec![KAGUYA1, KAGUYA2]),
            ("The Devil is a Part-Timer", vec![DEVIL1, DEVIL2]),
            ("Kaguya-sama Love is War Season 2", vec![]), // identified
            ("Hataraku Maou-sama!!", vec![]),             // told apart by punctuation
        ];
        for (title, want) in cases {
            let m = e.identify_title(title);
            let mut got = m.tied.clone();
            got.sort_unstable();
            assert_eq!(got, want, "identify_title({title:?}).tied ({m:?})");
            assert!(
                want.is_empty() || !m.identified,
                "identify_title({title:?}) is identified, want a tie"
            );
        }
    }

    /// Parsed file names from `name(i)`, for `from..=to`.
    fn episodes(from: u32, to: u32, name: impl Fn(u32) -> String) -> Vec<Info> {
        (from..=to).map(|i| parse(&name(i))).collect()
    }

    /// Bare numbers ("01.mkv"), the way the library scanner reads them.
    fn bare(from: u32, to: u32) -> Vec<Info> {
        (from..=to)
            .map(|i| Info {
                episodes: Some(Episodes {
                    first: f64::from(i),
                    last: f64::from(i),
                }),
                version: 1,
                ..Info::default()
            })
            .collect()
    }

    #[test]
    fn settle() {
        let (all, _) = fixture_catalog();
        let e = corpus_engine(&all);
        let fc = |name: &str, season_folders: bool, files: Vec<Info>| FolderContents {
            name: name.into(),
            files,
            season_folders,
        };
        let mut odd = bare(1, 11);
        odd.push(parse("[G] Hataraku Maou-sama!! - 12.mkv"));
        let cases: Vec<(&str, Vec<i64>, FolderContents, i64)> = vec![
            (
                "year",
                vec![DEVIL1, DEVIL2],
                fc("The Devil is a Part-Timer (2022)", false, bare(1, 12)),
                DEVIL2,
            ),
            (
                "episode count",
                vec![DEVIL1, DEVIL2],
                fc(
                    "x",
                    false,
                    episodes(1, 13, |i| format!("[G] Hataraku Maou-sama - {i:02}.mkv")),
                ),
                DEVIL1,
            ),
            (
                "stated season",
                vec![KAGUYA1, KAGUYA2],
                fc(
                    "x",
                    false,
                    episodes(1, 12, |i| {
                        format!("[G] Kaguya-sama Love is War S2 - {i:02}.mkv")
                    }),
                ),
                KAGUYA2,
            ),
            (
                "own names",
                vec![DEVIL1, DEVIL2],
                fc(
                    "x",
                    false,
                    episodes(1, 12, |i| format!("[G] Hataraku Maou-sama!! - {i:02}.mkv")),
                ),
                DEVIL2,
            ),
            (
                "season folders",
                vec![KAGUYA1, KAGUYA2],
                fc("x", true, bare(1, 12)),
                KAGUYA1,
            ),
            (
                "punctuation",
                vec![DOG_DAYS1, DOG_DAYS2],
                fc(
                    "x",
                    false,
                    episodes(1, 13, |i| format!("[G] Dog Days' - {i:02}.mkv")),
                ),
                DOG_DAYS2,
            ),
            (
                "a present question mark",
                vec![KAGUYA1, KAGUYA2],
                fc(
                    "x",
                    false,
                    episodes(1, 12, |i| {
                        format!("[G] Kaguya-sama wa Kokurasetai? - {i:02}.mkv")
                    }),
                ),
                KAGUYA2,
            ),
            // Windows file names cannot hold "?": its absence does not make the files season 1.
            (
                "a missing question mark",
                vec![KAGUYA1, KAGUYA2],
                fc(
                    "x",
                    false,
                    episodes(1, 12, |i| {
                        format!("[G] Kaguya-sama wa Kokurasetai - {i:02}.mkv")
                    }),
                ),
                0,
            ),
            (
                "bare numbers",
                vec![KAGUYA1, KAGUYA2],
                fc("x", false, bare(1, 12)),
                0,
            ),
            (
                "one odd name is no majority",
                vec![DEVIL1, DEVIL2],
                fc("x", false, odd),
                0,
            ),
            (
                "empty folder",
                vec![KAGUYA1, KAGUYA2],
                fc("x", false, Vec::new()),
                0,
            ),
        ];
        for (name, tied, fc, want) in cases {
            let m = e.settle(&tied, &fc);
            if want == 0 {
                assert!(
                    !m.identified && m.tied.len() >= 2,
                    "{name}: settle = {m:?}, want undecided"
                );
            } else {
                assert!(
                    m.identified
                        && m.series_id == want
                        && m.method == Method::Contents
                        && m.tied.is_empty(),
                    "{name}: settle = {m:?}, want {want}"
                );
            }
        }
    }

    #[test]
    fn unsafe_only_drops_file_name_characters() {
        let cases = [
            (
                "kaguya-sama wa kokurasetai?",
                "kaguya-sama wa kokurasetai",
                true,
            ),
            ("kaguya-sama: love is war", "kaguya-sama love is war", true),
            ("hataraku maou-sama!!", "hataraku maou-sama!", false), // "!" is a file name character
            (
                "kaguya-sama wa kokurasetai",
                "kaguya-sama wa kokurasetai?",
                false,
            ),
        ];
        for (a, b, want) in cases {
            assert_eq!(unsafe_only(a, b), want, "unsafe_only({a:?}, {b:?})");
        }
    }
}
