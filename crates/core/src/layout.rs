//! The show mapping, ported from mimamori v0.1.0 `internal/layout/mapping.go`: which show,
//! season and episode offset each series takes. Pure logic over plain inputs; the franchise
//! graph and the store reads are in `mimamori_service::layout`. The rearranging of folders
//! (`plan.go`, `apply.go`) is not ported.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

/// Show mapping sources.
pub const SOURCE_AUTO: &str = "auto";
pub const SOURCE_MANUAL: &str = "manual";

/// Which show and season a series belongs to (`store.ShowMapping`). `season` `None` is a
/// movie (its own show); 0 is Specials. `ep_offset` is added to a file's episode number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShowMapping {
    pub title: String,
    pub season: Option<i64>,
    pub ep_offset: i64,
    pub source: String,
}

/// The columns of a series the mapping reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Series {
    pub id: i64,
    pub title_romaji: String,
    pub title_english: String,
    pub title_native: String,
    pub format: String,
    pub episodes: Option<i64>,
    pub season_year: Option<i64>,
    pub show: ShowMapping,
}

/// The per-series inputs of the season rules besides the title.
#[derive(Clone, Debug, Default)]
pub struct Signals {
    /// The series has a PREQUEL relation, in or out of the catalog.
    pub has_prequel: HashSet<i64>,
    /// The most common parsed season >= 2 of the present files.
    pub file_season: HashMap<i64, i64>,
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}

// Go's `\d` and `\s` are ASCII only; Rust's are Unicode, so the classes are spelled out.
static ORDINAL_SEASON: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)([0-9]+)(?:st|nd|rd|th) Season"));
static SEASON_N: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)Season ([0-9]+)"));
static ROMAN: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:^|[\t\n\x0C\r ])(II|III|IV|VI|VII|VIII|IX)(?:$|:|[\t\n\x0C\r ])"));
static TRAILING_NUM: LazyLock<Regex> = LazyLock::new(|| re(r"[\t\n\x0C\r ]([0-9]{1,2})$"));
static PART: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)Part ([0-9]+)"));
static COUR: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)([0-9]+)(?:st|nd|rd|th) Cour"));
static STRIP: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    [
        re(r"(?i)[\t\n\x0C\r ]+[0-9]+(?:st|nd|rd|th) Season"),
        re(r"(?i)[\t\n\x0C\r ]+Season [0-9]+"),
        re(r"(?i)[\t\n\x0C\r ]+Part [0-9]+(?:[\t\n\x0C\r ]*&[\t\n\x0C\r ]*[0-9]+)?"),
        re(r"(?i)[\t\n\x0C\r ]+[0-9]+(?:st|nd|rd|th) Cour"),
    ]
});
static STRIP_ROMAN: LazyLock<Regex> =
    LazyLock::new(|| re(r"[\t\n\x0C\r ](?:II|III|IV|VI|VII|VIII|IX)(:|[\t\n\x0C\r ]|$)"));

fn roman(s: &str) -> i64 {
    match s {
        "II" => 2,
        "III" => 3,
        "IV" => 4,
        "VI" => 6,
        "VII" => 7,
        "VIII" => 8,
        _ => 9,
    }
}

fn num(re: &Regex, title: &str) -> Option<i64> {
    re.captures(title)?.get(1)?.as_str().parse().ok()
}

/// The season marker of one title; `trailing` reports a bare trailing number.
/// Returns `(season, trailing)`; `None` when the title has no marker.
#[must_use]
pub fn title_marker(title: &str) -> Option<(i64, bool)> {
    if let Some(n) = num(&ORDINAL_SEASON, title) {
        return Some((n, false));
    }
    if let Some(n) = num(&SEASON_N, title) {
        return Some((n, false));
    }
    if let Some(m) = ROMAN.captures(title) {
        return Some((roman(&m[1]), false));
    }
    if let Some(m) = TRAILING_NUM.captures(title) {
        // "Part 2" and "Cour 2" continue the season before; they are not a season number.
        let head = title[..m.get(0)?.start()].to_lowercase();
        if let Ok(n) = m[1].parse::<i64>()
            && n >= 2
            && !head.ends_with("part")
            && !head.ends_with("cour")
        {
            return Some((n, true));
        }
    }
    None
}

/// Removes the season markers from a title.
#[must_use]
pub fn strip_markers(title: &str) -> String {
    let trailing = title_marker(title).is_some_and(|(_, t)| t);
    let mut t = title.to_owned();
    for r in STRIP.iter() {
        t = r.replace_all(&t, "").into_owned();
    }
    t = STRIP_ROMAN.replace_all(&t, "${1}").into_owned();
    if trailing {
        t = TRAILING_NUM.replace_all(&t, "").into_owned();
    }
    t
}

/// The romaji then the English title, the empty ones left out.
fn titles(s: &Series) -> impl Iterator<Item = &str> {
    [s.title_romaji.as_str(), s.title_english.as_str()]
        .into_iter()
        .filter(|t| !t.is_empty())
}

/// A "Part N" (N >= 2) or "Nth Cour" (N >= 2) title: a cour of the season before it.
#[must_use]
pub fn continues_season(s: &Series) -> bool {
    titles(s).any(|t| {
        [&*PART, &*COUR]
            .into_iter()
            .any(|r| num(r, t).is_some_and(|n| n >= 2))
    })
}

/// The season rules for the main entry `s`; `prev` is the season of the main entry before it
/// in airing order (`None` when there is none or it has no season).
#[must_use]
pub fn season_of(s: &Series, sig: &Signals, prev: Option<i64>) -> Option<i64> {
    let has_prequel = sig.has_prequel.contains(&s.id);
    if has_prequel && let Some((n, _)) = titles(s).find_map(title_marker) {
        return Some(n);
    }
    if let Some(&n) = sig.file_season.get(&s.id)
        && n >= 2
    {
        return Some(n);
    }
    if let Some(p) = prev {
        return Some(if continues_season(s) { p } else { p + 1 });
    }
    if !has_prequel {
        return Some(1);
    }
    None
}

/// The episode offset of the main entry `s`: for a "Part N" or "Nth Cour" title the episodes
/// of the earlier entries of its season, else 0. `None` when an earlier cour's episode count
/// is unknown.
fn cour_offset(s: &Series, earlier: &[Series], seasons: &HashMap<i64, i64>) -> Option<i64> {
    if !continues_season(s) {
        return Some(0);
    }
    let n = seasons.get(&s.id).copied().unwrap_or(0);
    let mut off = 0;
    for p in earlier {
        if seasons.get(&p.id) != Some(&n) {
            continue;
        }
        match p.episodes {
            Some(e) if e > 0 => off += e,
            _ => return None,
        }
    }
    Some(off)
}

/// A `TV`, `TV_SHORT` or `ONA` entry.
#[must_use]
pub fn is_main(format: &str) -> bool {
    matches!(format, "TV" | "TV_SHORT" | "ONA")
}

/// Orders by season year, unknown last.
#[must_use]
pub fn cmp_year(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => a.cmp(&b),
    }
}

/// The display title: romaji, else English, else native, else "Series <id>".
#[must_use]
pub fn display_title(id: i64, romaji: &str, english: &str, native: &str) -> String {
    [romaji, english, native]
        .into_iter()
        .find(|t| !t.is_empty())
        .map_or_else(|| format!("Series {id}"), str::to_owned)
}

fn series_title(s: &Series) -> String {
    display_title(s.id, &s.title_romaji, &s.title_english, &s.title_native)
}

/// Whether two mappings are the same (`sameMapping`).
#[must_use]
pub fn same_mapping(a: &ShowMapping, b: &ShowMapping) -> bool {
    a == b
}

/// Maps the members of one franchise. Only a continuation cour gets an episode offset; it
/// stays unmapped when that offset is unknown. `outside` holds the series with a
/// SEQUEL/PREQUEL relation to a series outside the catalog. The mappings have no source.
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn map_franchise(
    members: &[Series],
    outside: &HashSet<i64>,
    sig: &Signals,
    root_title: &str,
) -> HashMap<i64, ShowMapping> {
    let mut out = HashMap::new();
    let (mut tv, mut ova, mut special) = (Vec::new(), Vec::new(), Vec::new());
    let mut any_outside = false;
    for s in members {
        any_outside = any_outside || outside.contains(&s.id);
        match s.format.as_str() {
            "MOVIE" => {
                out.insert(
                    s.id,
                    ShowMapping {
                        title: sanitize_name(&series_title(s)),
                        ..ShowMapping::default()
                    },
                );
            }
            "OVA" => ova.push(s.clone()),
            "SPECIAL" => special.push(s.clone()),
            "TV" | "TV_SHORT" | "ONA" => tv.push(s.clone()),
            _ => {} // MUSIC and unknown formats get no mapping and no season slot
        }
    }
    // A standalone OVA series (no main entry, nothing leaving the catalog) has OVAs as seasons.
    if tv.is_empty() && !any_outside {
        tv = std::mem::take(&mut ova);
    }
    special.append(&mut ova);
    let by_airing =
        |a: &Series, b: &Series| cmp_year(a.season_year, b.season_year).then(a.id.cmp(&b.id));
    tv.sort_by(by_airing);
    special.sort_by(by_airing);

    let mut seasons: HashMap<i64, i64> = HashMap::new();
    let mut prev = None;
    for s in &tv {
        let n = season_of(s, sig, prev);
        if let Some(n) = n {
            seasons.insert(s.id, n);
        }
        prev = n;
    }
    // The show title is the lowest season's, markers stripped; without a season, the first
    // main entry's, else the first special's.
    let show_title = |s: &Series| {
        if sig.has_prequel.contains(&s.id) {
            sanitize_name(&strip_markers(&series_title(s)))
        } else {
            sanitize_name(&series_title(s))
        }
    };
    let mut lowest: Option<&Series> = None;
    for s in &tv {
        if let Some(&n) = seasons.get(&s.id)
            && lowest.is_none_or(|l| n < seasons[&l.id])
        {
            lowest = Some(s);
        }
    }
    let mut title = if let Some(l) = lowest {
        show_title(l)
    } else if let Some(s) = tv.first() {
        show_title(s)
    } else if let Some(s) = special.first() {
        sanitize_name(&series_title(s))
    } else {
        String::new()
    };
    if !root_title.is_empty() {
        // the root outside the catalog names the show
        root_title.clone_into(&mut title);
    }
    for (i, s) in tv.iter().enumerate() {
        let Some(&n) = seasons.get(&s.id) else {
            continue;
        };
        let Some(off) = cour_offset(s, &tv[..i], &seasons) else {
            continue; // an earlier cour has no known length: no mapping rather than a wrong one
        };
        out.insert(
            s.id,
            ShowMapping {
                title: title.clone(),
                season: Some(n),
                ep_offset: off,
                source: String::new(),
            },
        );
    }
    for s in &special {
        out.insert(
            s.id,
            ShowMapping {
                title: title.clone(),
                season: Some(0),
                ..ShowMapping::default()
            },
        );
    }
    out
}

/// Makes a name safe as a path component on Windows/SMB: drops the characters that are not
/// allowed in file names (`< > : " / \ | ? *`) and control characters, collapses whitespace
/// runs to one space, and strips trailing dots and spaces. A leading dot stays. Returns ""
/// when nothing is left.
#[must_use]
pub fn sanitize_name(s: &str) -> String {
    let kept: String = s
        .chars()
        .filter(|&r| !("<>:\"/\\|?*".contains(r) || (r.is_control() && !r.is_whitespace())))
        .collect();
    let joined = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.trim_end_matches(['.', ' ']).to_owned()
}
