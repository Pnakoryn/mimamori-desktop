//! The keyword tables: technical words that describe the encode or the release rather than
//! naming the show.

use std::collections::HashMap;
use std::sync::LazyLock;

use super::numbers::{atoi, leading_digits};
use super::tokenize::core;
use super::{Kind, Source};

/// The class of a technical keyword: anything that describes the encode or the release
/// rather than naming the show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kw {
    None,
    /// Codecs and bit depth.
    Video,
    /// Audio codecs, channels, dual audio.
    Audio,
    /// BD, WEB-DL, DVD, ...
    Source,
    /// Streaming services, subtitle and dub tags, containers, release notes.
    Other,
    /// Batch, Complete.
    Batch,
    /// Language codes (`ENG`, `POR-BR`).
    Lang,
}

/// Case-sensitive keywords. Words that are also ordinary English or title words in some
/// case (`TV`, `END`, `CR`) live here instead of in [`KEYWORDS`].
static EXACT_KEYWORDS: LazyLock<HashMap<&'static str, Kw>> = LazyLock::new(|| {
    let mut m = HashMap::new();
    for (words, k) in [
        ("BD LD CAM TS TC", Kw::Source),
        // ADN is Animation Digital Network.
        ("CR NF IQ OV IVI ADN TV END SUB DUB OmU OmeU DF", Kw::Other),
        ("MA DD", Kw::Audio),
        (
            "ENG JPN JAP POR POR-BR SPA SPA-LA FRE GER ITA RUS ARA CHI KOR VIE THA IND POL DUT \
             NOB FIN TUR SWE GRE HEB RUM DAN UKR HUN CES HRV MAY FIL HIN CHS CHT",
            Kw::Lang,
        ),
    ] {
        for w in words.split_whitespace() {
            m.insert(w, k);
        }
    }
    m
});

/// Lower-case source keywords and the [`Source`] each names.
const SOURCES: &[(&str, Source)] = &[
    ("bd", Source::Bd),
    ("bdrip", Source::Bd),
    ("bd-rip", Source::Bd),
    ("bdremux", Source::Bd),
    ("bd-remux", Source::Bd),
    ("bdmv", Source::Bd),
    ("blu-ray", Source::Bd),
    ("bluray", Source::Bd),
    ("brrip", Source::Bd),
    ("web", Source::Web),
    ("web-dl", Source::Web),
    ("webdl", Source::Web),
    ("webrip", Source::Web),
    ("web-rip", Source::Web),
    ("dvd", Source::Dvd),
    ("dvdrip", Source::Dvd),
    ("dvd-rip", Source::Dvd),
    ("dvd-remux", Source::Dvd),
    ("dvdremux", Source::Dvd),
    ("hdtv", Source::Tv),
    ("hdtvrip", Source::Tv),
    ("tvrip", Source::Tv),
    ("ld", Source::Ld),
    ("laserdisc", Source::Ld),
    ("camrip", Source::Cinema),
    ("hdcam", Source::Cinema),
    ("hdts", Source::Cinema),
    ("telesync", Source::Cinema),
    ("telecine", Source::Cinema),
];

/// The source a lower-case keyword names, if it is one.
fn source_word(l: &str) -> Option<Source> {
    SOURCES.iter().find(|(w, _)| *w == l).map(|&(_, s)| s)
}

/// Lower-case technical keywords. Matched case-insensitively.
static KEYWORDS: LazyLock<HashMap<&'static str, Kw>> = LazyLock::new(|| {
    let mut m = HashMap::new();
    for (words, k) in [
        (
            "x264 x265 x.264 x.265 h264 h265 h.264 h.265 hevc avc av1 xvid divx vp9 mpeg2 \
             10bit 10-bit 10bits 8bit 8-bit 8bits hi10 hi10p hi444pp hdr hdr10 dovi",
            Kw::Video,
        ),
        (
            "aac aac2.0 aac5.1 ac3 ac-3 eac3 e-ac3 e-ac-3 eac-3 ddp ddp2.0 ddp5.1 dd2.0 dd5.1 \
             flac flac2.0 opus dts dts-hd truehd lpcm pcm mp3 atmos 2.0 5.1 dual dual-audio \
             multi-audio audio",
            Kw::Audio,
        ),
        (
            "amzn dsnp bili bilibili b-global iqiyi hidive funi funi-dl as-dl sentai bstation \
             ytb wetv cthp netflix crunchyroll abema \
             sub subs subbed softsub softsubs hardsub hardsubs enghardsub multisub multisubs \
             multi-sub multi-subs multiple subtitle subtitles dub dubs dubbed eng eng-sub \
             eng-subs english japanese vostfr m-sub d-sub multi soft weekly repack proper \
             uncensored remastered unofficial remux reseed modified mkv mp4 avi",
            Kw::Other,
        ),
        ("batch complete", Kw::Batch),
    ] {
        for w in words.split_whitespace() {
            m.insert(w, k);
        }
    }
    for (w, _) in SOURCES {
        m.insert(w, Kw::Source);
    }
    m
});

/// Classifies a word against the keyword tables. Compound words are tried part by part:
/// `WETV.WEB-DL` and `HEVC-x265` are keywords when every part is one.
pub(crate) fn keyword(w: &str) -> Kw {
    let c = core(w);
    if c.is_empty() {
        return Kw::None;
    }
    if let Some(&k) = EXACT_KEYWORDS.get(c) {
        return k;
    }
    let l = c.to_lowercase();
    if let Some(&k) = KEYWORDS.get(l.as_str()) {
        return k;
    }
    if resolution(&l) > 0 {
        return Kw::Video;
    }
    if hyphen_cinema_tag(&l).is_some() {
        return Kw::Source;
    }
    if l.contains(['.', '-', '_']) {
        return compound_keyword(&l);
    }
    Kw::None
}

/// The class of one part of a compound: a keyword or a resolution.
fn part_class(part: &str) -> Option<Kw> {
    KEYWORDS
        .get(part)
        .copied()
        .or_else(|| (resolution(part) > 0).then_some(Kw::Video))
}

/// Classifies `wetv.web-dl`, `hevc-x265`, `bd_1080p`: every part split at `.` or `_` must be
/// a keyword, either whole or as `-`-joined keywords.
fn compound_keyword(l: &str) -> Kw {
    let mut first = Kw::None;
    for part in l.split(['.', '_']).filter(|p| !p.is_empty()) {
        let mut k = part_class(part);
        if k.is_none() {
            for sub in part.split('-') {
                let Some(sk) = part_class(sub) else {
                    return Kw::None;
                };
                k = k.or(Some(sk));
            }
        }
        if first == Kw::None {
            first = k.unwrap_or(Kw::None);
        }
    }
    first
}

/// Short cinema-recording tags that are also ordinary words or file extensions (`Cam`,
/// `.ts`), so only the upper-case spelling counts.
const CINEMA_EXACT: [&str; 3] = ["CAM", "TS", "TC"];

/// The same tags in lower case, for the hyphenated spellings.
const CINEMA_SHORT: [&str; 3] = ["cam", "ts", "tc"];

/// The unambiguous cinema-recording tags, matched case-insensitively.
const CINEMA_LONG: [&str; 5] = ["camrip", "hdcam", "hdts", "telesync", "telecine"];

/// The upper-case cinema-recording tag a word is (`HDTS`). A compound (`HDTS.x264`) is tried
/// part by part.
pub(crate) fn cinema_tag(w: &str) -> Option<String> {
    let c = core(w);
    if CINEMA_EXACT.contains(&c) {
        return Some(c.to_owned());
    }
    let l = c.to_lowercase();
    for part in l.split(['.', '_', '-']).filter(|p| !p.is_empty()) {
        if CINEMA_LONG.contains(&part) {
            return Some(part.to_uppercase());
        }
    }
    hyphen_cinema_tag(&l)
}

/// Recognises the hyphenated spellings `cam-rip`, `hd-ts` and `hd-cam`, and a short tag
/// joined to a resolution (`ts-1080p`), in any case. `l` is lower-case.
fn hyphen_cinema_tag(l: &str) -> Option<String> {
    let (a, b) = l.split_once('-')?;
    if (a == "cam" && b == "rip") || (a == "hd" && (b == "ts" || b == "cam")) {
        return Some(format!("{a}{b}").to_uppercase());
    }
    if resolution(b) > 0 && CINEMA_SHORT.contains(&a) {
        return Some(a.to_uppercase());
    }
    None
}

/// The source a keyword names, looking inside compounds (`CR-1080p` has none, `WETV.WEB-DL`
/// is web, `DVD-480p` is dvd).
pub(crate) fn source_of(w: &str) -> Source {
    if cinema_tag(w).is_some() {
        return Source::Cinema;
    }
    let c = core(w);
    if c == "BD"
        || c.strip_prefix("BD")
            .is_some_and(|r| resolution(&r.to_lowercase()) > 0)
    {
        return Source::Bd;
    }
    if c == "LD" {
        return Source::Ld;
    }
    let l = c.to_lowercase();
    if l != "ld"
        && let Some(s) = source_word(&l)
    {
        return s;
    }
    for part in l.split(['.', '_', ' ']).filter(|p| !p.is_empty()) {
        if part != "ld"
            && let Some(s) = source_word(part)
        {
            return s;
        }
        if let Some(i) = part.find('-')
            && i > 0
            && !matches!(&part[..i], "ld" | "bd")
            && let Some(s) = source_word(&part[..i])
        {
            return s;
        }
    }
    Source::Unknown
}

/// The frame height a lower-case word names: `1080p`, `480i`, `1920x1080`, `4k`, or a
/// prefixed/suffixed form (`bd1080p`, `dvd-480p`, `1080p-flac`); 0 when it names none.
pub(crate) fn resolution(l: &str) -> u32 {
    if l == "4k" || l == "uhd" {
        return 2160;
    }
    if l.contains(['-', '_']) {
        return l
            .split(['-', '_'])
            .filter(|p| !p.is_empty())
            .map(resolution)
            .find(|&h| h > 0)
            .unwrap_or(0);
    }
    let l = l.strip_prefix("bd").unwrap_or(l);
    let n = leading_digits(l);
    if !(3..=4).contains(&n) {
        return 0;
    }
    let rest = &l[n..];
    if rest == "p" || rest == "i" {
        return atoi(&l[..n]);
    }
    if let Some(r) = rest.strip_prefix('x') {
        let m = leading_digits(r);
        if (3..=4).contains(&m) && m == r.len() {
            return atoi(r);
        }
    }
    0
}

/// A bare height in its own bracket (`[1080]`); 0 when it is not one.
pub(crate) fn is_bracket_resolution(s: &str) -> u32 {
    match s {
        "360" | "480" | "540" | "576" | "720" | "1080" | "1440" | "2160" => atoi(s),
        _ => 0,
    }
}

/// Classifies the words that name a release type.
pub(crate) fn type_keyword(w: &str) -> Option<Kind> {
    let c = core(w);
    if matches!(c, "SP" | "SPs") {
        return Some(Kind::Special);
    }
    match c.to_lowercase().as_str() {
        "ova" | "oad" | "oav" | "ovas" | "oads" => Some(Kind::Ova),
        "ona" => Some(Kind::Ona),
        "movie" => Some(Kind::Movie),
        "special" | "specials" | "recap" => Some(Kind::Special),
        _ => None,
    }
}

/// Leading dub-language tags that come before the title (`台配 - 我独自升级`).
pub(crate) fn is_dub_prefix(w: &str) -> bool {
    matches!(w, "台配" | "国配" | "國配" | "粤配" | "日配")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_classes() {
        assert_eq!(keyword("x265"), Kw::Video);
        assert_eq!(keyword("(HEVC)"), Kw::Video);
        assert_eq!(keyword("1080p"), Kw::Video);
        assert_eq!(keyword("FLAC"), Kw::Audio);
        assert_eq!(keyword("BD"), Kw::Source);
        assert_eq!(keyword("Bd"), Kw::Source);
        assert_eq!(keyword("WEB-DL"), Kw::Source);
        assert_eq!(keyword("TV"), Kw::Other);
        assert_eq!(keyword("tv"), Kw::None);
        assert_eq!(keyword("Batch"), Kw::Batch);
        assert_eq!(keyword("ENG"), Kw::Lang);
        assert_eq!(keyword("eng"), Kw::Other);
        assert_eq!(keyword("WETV.WEB-DL"), Kw::Other);
        assert_eq!(keyword("HEVC-x265"), Kw::Video);
        assert_eq!(keyword("bd_1080p"), Kw::Video);
        assert_eq!(keyword("hd-ts"), Kw::Source);
        assert_eq!(keyword("Frieren"), Kw::None);
        assert_eq!(keyword("..."), Kw::None);
        assert_eq!(keyword("ä-x265"), Kw::None);
        assert_eq!(keyword("äß"), Kw::None);
    }

    #[test]
    fn cinema_and_source() {
        assert_eq!(cinema_tag("HDTS.x264").as_deref(), Some("HDTS"));
        assert_eq!(cinema_tag("CAM").as_deref(), Some("CAM"));
        assert_eq!(cinema_tag("Cam"), None);
        assert_eq!(cinema_tag("cam-rip").as_deref(), Some("CAMRIP"));
        assert_eq!(cinema_tag("ts-1080p").as_deref(), Some("TS"));
        assert_eq!(cinema_tag("ä"), None);
        assert_eq!(source_of("WETV.WEB-DL"), Source::Web);
        assert_eq!(source_of("DVD-480p"), Source::Dvd);
        assert_eq!(source_of("CR-1080p"), Source::Unknown);
        assert_eq!(source_of("BD1080p"), Source::Bd);
        assert_eq!(source_of("LD"), Source::Ld);
        assert_eq!(source_of("HDTS"), Source::Cinema);
        assert_eq!(source_of("ä-web"), Source::Unknown);
        assert_eq!(source_of("ä.web"), Source::Web);
    }

    #[test]
    fn resolutions() {
        assert_eq!(resolution("1080p"), 1080);
        assert_eq!(resolution("480i"), 480);
        assert_eq!(resolution("1920x1080"), 1080);
        assert_eq!(resolution("4k"), 2160);
        assert_eq!(resolution("bd1080p"), 1080);
        assert_eq!(resolution("dvd-480p"), 480);
        assert_eq!(resolution("1080p-flac"), 1080);
        assert_eq!(resolution("12p"), 0);
        assert_eq!(resolution("ä1080p"), 0);
        assert_eq!(resolution("1080ä"), 0);
        assert_eq!(is_bracket_resolution("1080"), 1080);
        assert_eq!(is_bracket_resolution("1081"), 0);
    }

    #[test]
    fn types() {
        assert_eq!(type_keyword("OVA"), Some(Kind::Ova));
        assert_eq!(type_keyword("(Movie)"), Some(Kind::Movie));
        assert_eq!(type_keyword("SP"), Some(Kind::Special));
        assert_eq!(type_keyword("sp"), None);
        assert_eq!(type_keyword("ä"), None);
        assert!(is_dub_prefix("台配"));
        assert!(!is_dub_prefix("ä"));
    }
}
