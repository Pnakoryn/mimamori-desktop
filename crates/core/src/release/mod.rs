//! Parses torrent release names such as
//! `[SubsPlease] Sousou no Frieren S2 - 10 (1080p) [7D35515E].mkv` into a typed [`Info`].
//!
//! Ported from mimamori's `internal/release` (Go). The approach follows Anitomy's ideas
//! (split the name into bracketed groups and words, classify words against keyword tables,
//! find the numbers with ordered heuristics and take the title from what is left),
//! reimplemented from scratch. This module holds the public types and the building blocks
//! (tokenizer, bracket classes, keyword tables, number scanners, media tags); the parser
//! itself is built on them.

use std::fmt;

mod brackets;
mod keywords;
mod media;
mod numbers;
mod parse;
mod tokenize;

pub use media::{Audio, Codec, Subs, parse_codec};
pub use parse::parse;

/// The kind of release. The default is a regular TV episode or season.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    /// A regular TV episode or season.
    #[default]
    Tv,
    /// A movie.
    Movie,
    /// An original video animation.
    Ova,
    /// An original net animation.
    Ona,
    /// A special or recap.
    Special,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Tv => "tv",
            Kind::Movie => "movie",
            Kind::Ova => "ova",
            Kind::Ona => "ona",
            Kind::Special => "special",
        })
    }
}

/// The medium a release was made from. The default means the name does not say.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Source {
    /// The name does not say.
    #[default]
    Unknown,
    /// Blu-ray.
    Bd,
    /// Web release.
    Web,
    /// DVD.
    Dvd,
    /// TV capture.
    Tv,
    /// Laserdisc.
    Ld,
    /// A cinema recording (CAM, telesync, telecine).
    Cinema,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Source::Unknown => "",
            Source::Bd => "bd",
            Source::Web => "web",
            Source::Dvd => "dvd",
            Source::Tv => "tv",
            Source::Ld => "ld",
            Source::Cinema => "cinema",
        })
    }
}

/// An inclusive range of episode numbers. A single episode has `first == last`. Numbers can
/// be fractional (`12.5`).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Episodes {
    /// First episode of the range.
    pub first: f64,
    /// Last episode of the range.
    pub last: f64,
}

impl Episodes {
    /// Reports whether the range holds exactly one episode.
    #[must_use]
    #[allow(clippy::float_cmp)]
    pub fn is_single(&self) -> bool {
        self.first == self.last
    }
}

/// Everything the parser can read from a release name. Fields the name does not state keep
/// their zero value, except `version`, which the parser sets to 1.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Info {
    /// The primary series title with group, markers and tags removed and `.`/`_`
    /// separators turned into spaces. Punctuation inside the title is kept.
    pub title: String,
    /// Other names for the show found in the name (after `|` or `/`, in trailing
    /// parentheses). Best effort; identification may use them as extra candidates.
    pub alt_titles: Vec<String>,
    /// The release group: the leading `[...]`, or a scene-style `-GROUP` suffix.
    pub group: String,
    /// The stated season number (0 when none is stated; S00 is reported as
    /// `kind == Kind::Special` instead).
    pub season: u32,
    /// Marks a stated season 0 (`S00E05`, `Season 0`): `season` stays 0 either way.
    pub s00: bool,
    /// A split-cour marker (`Part 2`, `Cour 1`), 0 when absent.
    pub part: u32,
    /// `None` when the name has no episode number.
    pub episodes: Option<Episodes>,
    /// Free text after a ` - ` that follows the title and is not an episode number or a
    /// tag (`Kaiju No. 8 (Kaijuu 8-gou) - Hoshina's Day Off`). Best effort; identification
    /// tries "title + episode title" as a more specific name.
    pub episode_title: String,
    /// An alternative (usually absolute) episode number given next to the primary one, 0
    /// when absent.
    pub episode_alt: f64,
    /// The release revision (`v2` → 2); the parser sets 1 when not stated.
    pub version: u32,
    /// The frame height (`1080p` → 1080, `1920x1080` → 1080, `4K` → 2160).
    pub resolution: u32,
    /// Codec and bit-depth tags as written (`HEVC`, `x265`, `10bit`).
    pub video_terms: Vec<String>,
    /// Which audio tracks the release carries, as far as the name tells.
    pub audio: Audio,
    /// `"English"` for an English dub; empty when unnamed.
    pub dub_language: String,
    /// How the release carries subtitles.
    pub subs: Subs,
    /// The video codec.
    pub codec: Codec,
    /// 8 or 10, 0 when the name does not say.
    pub bit_depth: u32,
    /// The medium the release was made from.
    pub source: Source,
    /// The cinema-recording tag as written, upper-cased (`CAM`, `HDTS`); set only with
    /// `Source::Cinema`.
    pub recording: String,
    /// The kind of release.
    pub kind: Kind,
    /// The release year, 0 when absent.
    pub year: u32,
    /// The CRC32 in brackets, upper-case.
    pub checksum: String,
    /// The file extension without the dot, when the name ends in one.
    pub extension: String,
    /// True when the torrent holds more than one episode: a range, a Batch or Complete
    /// keyword, or a season pack without an episode number.
    pub is_batch: bool,
}
