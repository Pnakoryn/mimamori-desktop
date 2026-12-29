//! The candidate a rule looks at and the fields a condition can test (mimamori's
//! `candidate.go`).
#![allow(clippy::cast_precision_loss)] // counts and sizes are compared as floats, as in Go

use crate::recognition::Match;
use crate::release::{Episodes, Info};

use super::text::{go_lower, parse_float, quote};
use super::{Error, Op};
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// A release as a source reports it (mimamori's `source.Release`; the publication date and
/// the links are left out, no rule reads them).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // the source's own flags
pub struct Release {
    /// The source's name.
    pub source: String,
    /// The torrent's info hash.
    pub info_hash: String,
    /// The release title as published.
    pub title: String,
    /// The source's category.
    pub category: String,
    /// The torrent size in bytes.
    pub size: u64,
    /// Seeders the source reports.
    pub seeders: u32,
    /// Leechers the source reports.
    pub leechers: u32,
    /// Completed downloads the source reports.
    pub downloads: u32,
    /// The source marks the uploader as trusted.
    pub trusted: bool,
    /// The source marks the release as a remake.
    pub remake: bool,
}

/// The catalog entry fields a rule reads (a subset of mimamori's `store.Series`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Series {
    /// The series ID.
    pub id: i64,
    /// The romaji title.
    pub title_romaji: String,
    /// The format (`TV`, `MOVIE`, ...).
    pub format: String,
    /// The airing status.
    pub airing_status: String,
    /// The user's list status.
    pub list_status: String,
    /// The episode count, `None` when unknown.
    pub episodes: Option<u32>,
    /// Episodes watched.
    pub progress: u32,
}

/// The episode file already in the library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Local {
    /// The release group of the file.
    pub group: String,
    /// The file's resolution.
    pub resolution: u32,
    /// The file's version.
    pub version: u32,
}

/// One release offered for one series, with everything the rules can look at.
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    /// The release as the source reports it.
    pub release: Release,
    /// The parsed release name.
    pub info: Info,
    /// The identification result.
    pub matched: Match,
    /// The catalog entry `matched.series_id` points at; `None` when unknown. Series fields
    /// read as zero values without it.
    pub series: Option<Series>,
    /// The copy of the episode already in the library, `None` when there is none.
    pub local: Option<Local>,
    /// Set when the release's source reports no seeder counts (an RSS feed of one group):
    /// `release.seeders` then matches no condition instead of reading as 0, so a "below min
    /// seeders" rule does not discard every release of that source.
    pub seeders_unknown: bool,
}

impl Candidate {
    /// The candidate's episode range in the series' own numbering, falling back to the
    /// parsed numbers when identification did not produce any.
    pub(crate) fn episodes(&self) -> Option<Episodes> {
        self.matched.episodes.or(self.info.episodes)
    }

    /// How many episodes the torrent holds, 0 when that is unknown (a season pack without
    /// numbers for a series whose length is unknown).
    #[allow(clippy::cast_possible_truncation)] // Go's `int(math.Floor(..))`
    pub(crate) fn episode_count(&self) -> i64 {
        if let Some(e) = self.episodes() {
            let n = (e.last.floor() as i64)
                .saturating_sub(e.first.floor() as i64)
                .saturating_add(1);
            return n.max(1);
        }
        if !self.info.is_batch {
            return 1;
        }
        match self.series.as_ref().and_then(|s| s.episodes) {
            Some(n) if n > 0 => i64::from(n),
            _ => 0,
        }
    }

    /// The torrent size divided by the episode count, 0 when either is unknown.
    pub(crate) fn size_per_episode(&self) -> f64 {
        let n = self.episode_count();
        if n == 0 || self.release.size == 0 {
            return 0.0;
        }
        self.release.size as f64 / n as f64
    }

    fn series_str(&self, f: fn(&Series) -> &String) -> String {
        self.series.as_ref().map_or_default(|s| f(s).clone())
    }

    fn series_num(&self, f: fn(&Series) -> f64) -> f64 {
        self.series.as_ref().map_or(0.0, f)
    }
}

/// The type of a field's value, which decides the operators a condition on it accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// Text.
    String,
    /// A number (sizes included).
    Number,
    /// A boolean.
    Bool,
}

impl FieldKind {
    /// The kind's name as mimamori prints it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            FieldKind::String => "string",
            FieldKind::Number => "number",
            FieldKind::Bool => "bool",
        }
    }

    /// The operators a condition on a field of this kind accepts, in display order.
    #[must_use]
    pub fn ops(self) -> &'static [Op] {
        match self {
            FieldKind::String => &[
                Op::Eq,
                Op::Ne,
                Op::Begins,
                Op::Ends,
                Op::Contains,
                Op::NotContains,
                Op::Regex,
            ],
            FieldKind::Number => &[Op::Eq, Op::Ne, Op::Gt, Op::Ge, Op::Lt, Op::Le],
            FieldKind::Bool => &[Op::Eq, Op::Ne],
        }
    }
}

/// What a condition needs to know about a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldSpec {
    /// The field's value type.
    pub kind: FieldKind,
    /// A byte count: values accept units and print as sizes.
    pub size: bool,
}

/// How a field reads its value from a candidate; the variant is the field's kind.
#[derive(Clone, Copy)]
pub(crate) enum Get {
    S(fn(&Candidate) -> String),
    N(fn(&Candidate) -> f64),
    B(fn(&Candidate) -> bool),
}

impl std::fmt::Debug for Get {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Get::S(_) => "Get::S",
            Get::N(_) => "Get::N",
            Get::B(_) => "Get::B",
        })
    }
}

impl Get {
    pub(crate) fn kind(self) -> FieldKind {
        match self {
            Get::S(_) => FieldKind::String,
            Get::N(_) => FieldKind::Number,
            Get::B(_) => FieldKind::Bool,
        }
    }
}

/// A field: its name, whether it is a byte count and how it reads a candidate.
pub(crate) struct Def {
    pub(crate) name: &'static str,
    pub(crate) size: bool,
    pub(crate) get: Get,
}

const fn def(name: &'static str, get: Get) -> Def {
    Def {
        name,
        size: false,
        get,
    }
}

const fn bytes(name: &'static str, f: fn(&Candidate) -> f64) -> Def {
    Def {
        name,
        size: true,
        get: Get::N(f),
    }
}

/// The names a condition can test. Release fields come from the source, episode fields
/// from the parsed name, match fields from identification, series fields from the catalog
/// and local fields from the library.
pub(crate) static FIELDS: &[Def] = &[
    def("release.title", Get::S(|c| c.release.title.clone())),
    def("release.source", Get::S(|c| c.release.source.clone())),
    def("release.category", Get::S(|c| c.release.category.clone())),
    bytes("release.size", |c| c.release.size as f64),
    bytes("release.size_per_episode", Candidate::size_per_episode),
    def(
        "release.seeders",
        Get::N(|c| {
            if c.seeders_unknown {
                f64::NAN
            } else {
                f64::from(c.release.seeders)
            }
        }),
    ),
    def(
        "release.leechers",
        Get::N(|c| f64::from(c.release.leechers)),
    ),
    def(
        "release.downloads",
        Get::N(|c| f64::from(c.release.downloads)),
    ),
    def("release.trusted", Get::B(|c| c.release.trusted)),
    def("release.remake", Get::B(|c| c.release.remake)),
    def("episode.title", Get::S(|c| c.info.title.clone())),
    def("episode.group", Get::S(|c| c.info.group.clone())),
    def(
        "episode.resolution",
        Get::N(|c| f64::from(c.info.resolution)),
    ),
    def("episode.version", Get::N(|c| f64::from(c.info.version))),
    def(
        "episode.number",
        Get::N(|c| c.episodes().map_or(0.0, |e| e.first)),
    ),
    def(
        "episode.last",
        Get::N(|c| c.episodes().map_or(0.0, |e| e.last)),
    ),
    def("episode.count", Get::N(|c| c.episode_count() as f64)),
    def("episode.batch", Get::B(|c| c.info.is_batch)),
    def("episode.video", Get::S(|c| c.info.video_terms.join(" "))),
    def("episode.audio", Get::S(|c| c.info.audio.to_string())),
    def("episode.subs", Get::S(|c| c.info.subs.to_string())),
    def("episode.codec", Get::S(|c| c.info.codec.to_string())),
    def("episode.bit_depth", Get::N(|c| f64::from(c.info.bit_depth))),
    def("episode.source", Get::S(|c| c.info.source.to_string())),
    def("episode.type", Get::S(|c| c.info.kind.to_string())),
    def("episode.extension", Get::S(|c| c.info.extension.clone())),
    def("match.identified", Get::B(|c| c.matched.identified)),
    def("match.confidence", Get::N(|c| c.matched.confidence)),
    def("match.method", Get::S(|c| c.matched.method.to_string())),
    def("series.id", Get::N(|c| c.matched.series_id as f64)),
    def(
        "series.title",
        Get::S(|c| c.series_str(|s| &s.title_romaji)),
    ),
    def("series.format", Get::S(|c| c.series_str(|s| &s.format))),
    def(
        "series.airing_status",
        Get::S(|c| c.series_str(|s| &s.airing_status)),
    ),
    def(
        "series.list_status",
        Get::S(|c| c.series_str(|s| &s.list_status)),
    ),
    def(
        "series.episodes",
        Get::N(|c| c.series_num(|s| f64::from(s.episodes.unwrap_or(0)))),
    ),
    def(
        "series.progress",
        Get::N(|c| c.series_num(|s| f64::from(s.progress))),
    ),
    def("local.available", Get::B(|c| c.local.is_some())),
    def(
        "local.group",
        Get::S(|c| c.local.as_ref().map_or_default(|l| l.group.clone())),
    ),
    def(
        "local.resolution",
        Get::N(|c| c.local.as_ref().map_or(0.0, |l| f64::from(l.resolution))),
    ),
    def(
        "local.version",
        Get::N(|c| c.local.as_ref().map_or(0.0, |l| f64::from(l.version))),
    ),
];

pub(crate) fn lookup(name: &str) -> Option<&'static Def> {
    FIELDS.iter().find(|d| d.name == name)
}

/// The names conditions can test, sorted.
#[must_use]
pub fn fields() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = FIELDS.iter().map(|d| d.name).collect();
    v.sort_unstable();
    v
}

/// What a condition needs to know about the named field, `None` for an unknown name.
#[must_use]
pub fn field(name: &str) -> Option<FieldSpec> {
    lookup(name).map(|d| FieldSpec {
        kind: d.get.kind(),
        size: d.size,
    })
}

/// A size's unit as a multiplier, `None` for an unknown unit (given lower-cased).
fn unit(u: &str) -> Option<f64> {
    Some(match u {
        "" | "b" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        "kib" => 1024.0,
        "mib" => 1_048_576.0,
        "gib" => 1_073_741_824.0,
        "tib" => 1_099_511_627_776.0,
        _ => return None,
    })
}

/// Reads a size: `734003200`, `700MiB`, `1.5 GB`. The unit starts at the first letter.
///
/// # Errors
/// An unknown unit or a number Go's `ParseFloat` would not read as Rust does.
pub fn parse_size(s: &str) -> Result<f64, Error> {
    let s = s.trim();
    let i = s
        .char_indices()
        .find(|(_, c)| c.general_category_group() == GeneralCategoryGroup::Letter)
        .map(|(i, _)| i);
    let (num, u) = match i {
        Some(i) => (s[..i].trim(), go_lower(&s[i..])),
        None => (s, String::new()),
    };
    let Some(mult) = unit(&u) else {
        return Err(Error::new(format!("unknown size unit {}", quote(&u))));
    };
    match parse_float(num) {
        Some(n) => Ok(n * mult),
        None => Err(Error::new(format!("bad size {}", quote(s)))),
    }
}

/// Go's `%.<prec>f` of a float.
pub(crate) fn fixed(x: f64, prec: usize) -> String {
    if x.is_nan() {
        "NaN".into()
    } else if x.is_infinite() {
        if x > 0.0 { "+Inf" } else { "-Inf" }.into()
    } else {
        format!("{x:.prec$}")
    }
}

/// Prints a byte count: `734003200` as `700.0 MiB`, below 1 KiB as `512 B`.
#[must_use]
pub fn format_size(mut b: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut i = 0;
    while b >= 1024.0 && i < UNITS.len() - 1 {
        b /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} B", fixed(b, 0))
    } else {
        format!("{} {}", fixed(b, 1), UNITS[i])
    }
}

/// Reads a preferred resolution as written in the config: `1080p`, `720`, `4K`.
///
/// # Errors
/// Anything that is not a positive number with an optional `p` or `i`.
pub fn parse_resolution(s: &str) -> Result<u32, Error> {
    let l = go_lower(s.trim());
    if l == "4k" || l == "uhd" {
        return Ok(2160);
    }
    let l = l.strip_suffix('p').unwrap_or(&l);
    let l = l.strip_suffix('i').unwrap_or(l);
    let digits = l.strip_prefix(['+', '-']).unwrap_or(l);
    let n = if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        l.parse::<i64>().ok()
    } else {
        None
    };
    match n.and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0) {
        Some(n) => Ok(n),
        None => Err(Error::new(format!("bad resolution {}", quote(s)))),
    }
}

/// Prints a resolution: `1080p`, `unknown` for 0.
#[must_use]
pub fn format_resolution(h: u32) -> String {
    if h == 0 {
        "unknown".into()
    } else {
        format!("{h}p")
    }
}
