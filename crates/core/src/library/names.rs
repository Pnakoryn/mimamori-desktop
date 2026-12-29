//! Names on disk, ported from mimamori v0.1.0 `internal/library/names.go` and the name rules
//! of `shows.go`: skip rules, folder classification, file name parsing and the show folder
//! layout ("Show (2019)/Season 01"). Pure, no IO.
//!
//! Go's `\d` and `\s` are ASCII; the patterns spell them as `[0-9]` and `[\t\n\f\r ]`.

use std::fmt::Write;
use std::sync::LazyLock;

use regex::Regex;

use crate::release::{Episodes, Info, Kind, parse};

fn re(p: &str) -> Regex {
    Regex::new(p).expect("valid pattern")
}

/// Reports directories the scanner never enters: hidden ones and NAS/OS housekeeping folders.
#[must_use]
pub fn skip_dir(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    matches!(
        name.to_lowercase().as_str(),
        "@eadir"
            | "#recycle"
            | "#snapshot"
            | "$recycle.bin"
            | "system volume information"
            | "lost+found"
    )
}

/// Reports files that are never episodes whatever their extension: hidden files and partial
/// downloads.
#[must_use]
pub fn skip_file(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_lowercase();
    [".!qb", ".part", ".partial", ".tmp", ".crdownload"]
        .iter()
        .any(|s| lower.ends_with(s))
}

/// Go's `filepath.Ext` of a file name: from the last dot on, `""` without one.
#[must_use]
pub fn extension(name: &str) -> &str {
    name.rfind('.').map_or("", |i| &name[i..])
}

/// What a subfolder name says (`folderKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderKind {
    /// Any other name.
    Other,
    /// "Season 2", "S02", "2nd Season".
    Season,
    /// "Specials", "OVA", "Movies": changes the type of the files inside.
    Special,
    /// "Extras", "NCOP": no episodes inside.
    Extras,
}

static RE_SEASON_FOLDER: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:season|series|s)[\t\n\f\r ._-]*0*([0-9]{1,3})$"));
static RE_SEASON_ORDINAL: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^0*([0-9]{1,3})(?:st|nd|rd|th)[\t\n\f\r ._-]+season$"));
static RE_EXTRAS_FOLDER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^(?:extras?|bonus(?:es)?|nc(?:op|ed)s?|nc|creditless|menus?|trailers?|pvs?|cms?|previews?|scans?|fonts?|subs|subtitles|attachments|featurettes?|interviews?|behind the scenes|deleted scenes|samples?|other)$",
    )
});

/// Reads a subfolder name (`classifyFolder`): its kind, the season of a season folder and
/// the release type of the files inside a special folder.
#[must_use]
pub fn classify_folder(name: &str) -> (FolderKind, u32, Kind) {
    let n = name.trim();
    let season = RE_SEASON_FOLDER
        .captures(n)
        .or_else(|| RE_SEASON_ORDINAL.captures(n))
        .map_or(0, |c| c[1].parse::<u32>().unwrap_or(0));
    if season > 0 {
        return (FolderKind::Season, season, Kind::Tv);
    }
    if RE_SEASON_FOLDER.is_match(n) {
        return (FolderKind::Special, 0, Kind::Special); // "Season 0", "S00"
    }
    match n.to_lowercase().as_str() {
        "specials" | "special" | "sp" | "sps" => return (FolderKind::Special, 0, Kind::Special),
        "ova" | "ovas" | "oad" | "oads" | "ova & oad" | "ovas & specials" => {
            return (FolderKind::Special, 0, Kind::Ova);
        }
        "movie" | "movies" | "film" | "films" => return (FolderKind::Special, 0, Kind::Movie),
        _ => {}
    }
    if RE_EXTRAS_FOLDER.is_match(n) {
        return (FolderKind::Extras, 0, Kind::Tv);
    }
    (FolderKind::Other, 0, Kind::Tv)
}

static RE_BARE_EPISODE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^0*([0-9]{1,4}(?:\.5)?)(?:v([0-9]))?$"));
static RE_SPECIAL_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(?:(.*?)[\t\n\f\r ._-]+)?(sp|ova|oad|special)[\t\n\f\r ._-]*0*([0-9]{1,3})$")
});
static RE_UNDERSCORE_HALF: LazyLock<Regex> = LazyLock::new(|| re(r"[\t\n\f\r ._-]0*[0-9]{1,3}_5$"));
static RE_LAYOUT_TAGS: LazyLock<Regex> =
    LazyLock::new(|| re(r" - S[0-9]+E[0-9]+(?:-E[0-9]+)? \[([^\[\]]+)\](\[[^\[\]]+\])?\.[^.]+$"));
static RE_RESOLUTION_TAG: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]+p$"));
static RE_EXTRA_FILE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[\t\n\f\r ._\-\[(])(?:nc[\t\n\f\r ._-]?(?:op|ed)|creditless|op|ed|opening|ending|pv|cm|preview|trailer|teaser|menu)[\t\n\f\r ._-]*[0-9]{0,2}(?:$|[\t\n\f\r ._\-\])])",
    )
});

/// Reports a title ending in `07_5`, a half episode written with an underscore.
#[must_use]
pub fn underscore_half(title: &str) -> bool {
    RE_UNDERSCORE_HALF.is_match(title)
}

/// Parses a file name with the release parser and fills in what renamed files look like
/// (`parseFile`). The flag is true for files that are not episodes (openings, endings,
/// previews, menus).
#[must_use]
pub fn parse_file(name: &str) -> (Info, bool) {
    let mut info = parse(name);
    if info.episodes.is_none() {
        let title = info.title.trim().to_owned();
        if let Some(m) = RE_BARE_EPISODE.captures(&title) {
            let ep: f64 = m[1].parse().unwrap_or(0.0);
            info.episodes = Some(Episodes {
                first: ep,
                last: ep,
            });
            info.title = String::new();
            if let Some(v) = m.get(2) {
                info.version = v.as_str().parse().unwrap_or(0);
            }
            if ep.fract() != 0.0 {
                info.kind = Kind::Special;
            }
        } else if let Some(m) = RE_SPECIAL_NUMBER.captures(&title) {
            let ep: u32 = m[3].parse().unwrap_or(0);
            info.episodes = Some(Episodes {
                first: f64::from(ep),
                last: f64::from(ep),
            });
            let before = m.get(1).map_or("", |g| g.as_str());
            before
                .trim_end_matches([' ', '-', '_', '.'])
                .trim()
                .clone_into(&mut info.title);
            let kind = m[2].to_lowercase();
            info.kind = if kind == "ova" || kind == "oad" {
                Kind::Ova
            } else {
                Kind::Special
            };
        } else if RE_EXTRA_FILE.is_match(&format!(" {title} ")) {
            return (info, true);
        }
    }
    // A layout name carries the group after the episode, where the release parser does
    // not look for it.
    if let Some(m) = RE_LAYOUT_TAGS.captures(name)
        && info.group.is_empty()
        && (m.get(2).is_some() || !RE_RESOLUTION_TAG.is_match(&m[1]))
    {
        m[1].clone_into(&mut info.group);
    }
    // A single file is never a batch unless it holds a range of episodes.
    info.is_batch = info.episodes.is_some_and(|e| !e.is_single());
    (info, false)
}

/// Go's integer value of a release type (`release.Type`), used in a file's context.
#[must_use]
pub fn kind_number(k: Kind) -> u32 {
    match k {
        Kind::Tv => 0,
        Kind::Movie => 1,
        Kind::Ova => 2,
        Kind::Ona => 3,
        Kind::Special => 4,
    }
}

/// Go's `strconv.FormatFloat(f, 'f', -1, 64)`.
#[must_use]
pub fn fmt_ep(f: f64) -> String {
    format!("{f}")
}

/// A string as Go's `encoding/json` writes it (HTML characters and U+2028/U+2029 escaped).
pub(crate) fn go_json_string(s: &str) -> String {
    let mut o = String::from('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\x08' => o.push_str("\\b"),
            '\x0c' => o.push_str("\\f"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                let _ = write!(o, "\\u{:04x}", u32::from(c));
            }
            c if u32::from(c) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", u32::from(c));
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// What `local_files.parsed_json` stores about a parsed file name (`parsedJSON`), as Go
/// wrote it: `title`, `group`, `season`, `episodes`, `type`, `version`, empty ones left out.
#[must_use]
pub fn parsed_json(info: &Info) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !info.title.is_empty() {
        parts.push(format!("\"title\":{}", go_json_string(&info.title)));
    }
    if !info.group.is_empty() {
        parts.push(format!("\"group\":{}", go_json_string(&info.group)));
    }
    if info.season != 0 {
        parts.push(format!("\"season\":{}", info.season));
    }
    if let Some(e) = info.episodes {
        parts.push(format!(
            "\"episodes\":[{},{}]",
            go_json_string(&fmt_ep(e.first)),
            go_json_string(&fmt_ep(e.last))
        ));
    }
    if info.kind != Kind::Tv {
        parts.push(format!(
            "\"type\":{}",
            go_json_string(&info.kind.to_string())
        ));
    }
    if info.version != 0 {
        parts.push(format!("\"version\":{}", info.version));
    }
    format!("{{{}}}", parts.join(","))
}

static RE_SHOW_SEASON: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^season[\t\n\f\r ]*([0-9]{1,2})$"));
static RE_SHOW_YEAR: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(.*[^\t\n\f\r ])[\t\n\f\r ]*\(([0-9]{4})\)$"));

/// Reports a "Season NN" folder name of the show folder layout.
#[must_use]
pub fn is_show_season_folder(name: &str) -> bool {
    RE_SHOW_SEASON.is_match(name.trim())
}

/// The season a Season folder of a show folder stands for (`showSeason`): "Season NN", or
/// 0 for "Specials".
#[must_use]
pub fn show_season(name: &str) -> Option<u32> {
    let n = name.trim();
    if let Some(m) = RE_SHOW_SEASON.captures(n) {
        return Some(m[1].parse().unwrap_or(0));
    }
    n.eq_ignore_ascii_case("specials").then_some(0)
}

/// Go's `layout.SanitizeName`: characters not allowed in file names removed, white space
/// collapsed, trailing dots and spaces cut.
#[must_use]
pub fn sanitize_name(s: &str) -> String {
    let kept: String = s
        .chars()
        .filter(|&c| !("<>:\"/\\|?*".contains(c) || (c.is_control() && !c.is_whitespace())))
        .collect();
    let joined = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.trim_end_matches(['.', ' ']).to_owned()
}

/// Go's `library.sanitize`: a safe single path element on Linux, Windows and SMB shares.
/// Characters not allowed in file names become spaces, empty brackets are dropped, trailing
/// dots and spaces are cut; "." and ".." leave nothing.
#[must_use]
pub fn sanitize_folder(name: &str) -> String {
    let spaced: String = name
        .chars()
        .map(|c| {
            if "/\\:*?\"<>|".contains(c) || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let fields = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = fields(&spaced);
    for empty in ["()", "[]", "{}"] {
        out = fields(&out.replace(empty, ""));
    }
    let out = out.trim_end_matches(['.', ' ']);
    if out == "." || out == ".." {
        return String::new();
    }
    out.to_owned()
}

/// Go's `library.FolderName`: renders a folder template for a series. Placeholders:
/// `{title_romaji}`, `{title_english}`, `{title_native}`, `{title}` (romaji, else English,
/// else native), `{id}` and `{year}`. The result is a single path element; it falls back to
/// the series id when nothing is left.
#[must_use]
pub fn folder_name(template: &str, titles: [&str; 3], season_year: Option<i64>, id: i64) -> String {
    let [romaji, english, native] = titles;
    let title = [romaji, english, native]
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or("");
    let year = season_year.map_or_else(String::new, |y| y.to_string());
    let id_text = id.to_string();
    // One pass, as Go's `strings.NewReplacer`: a replaced text is not scanned again.
    let mut out = String::new();
    let mut rest = template;
    'scan: while !rest.is_empty() {
        for (key, val) in [
            ("{title_romaji}", romaji),
            ("{title_english}", english),
            ("{title_native}", native),
            ("{title}", title),
            ("{id}", id_text.as_str()),
            ("{year}", year.as_str()),
        ] {
            if let Some(tail) = rest.strip_prefix(key) {
                out.push_str(val);
                rest = tail;
                continue 'scan;
            }
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    let name = sanitize_folder(&out);
    if name.is_empty() { id_text } else { name }
}

/// A show folder name split into its title and year ("Show (2019)"); the year is 0 when the
/// name carries none, and the title is then the whole name.
#[must_use]
pub fn split_show_year(name: &str) -> (String, u32) {
    match RE_SHOW_YEAR.captures(name) {
        Some(m) => (m[1].to_owned(), m[2].parse().unwrap_or(0)),
        None => (name.to_owned(), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_folder_like_go() {
        let t = ["Re:Zero", "", "リゼロ"];
        assert_eq!(folder_name("{title} ({year})", t, None, 5), "Re Zero");
        assert_eq!(
            folder_name("{title} ({year})", t, Some(2016), 5),
            "Re Zero (2016)"
        );
        assert_eq!(folder_name("{title_english}", t, None, 5), "5");
        assert_eq!(folder_name("anime {id}", t, None, 5), "anime 5");
        assert_eq!(sanitize_folder("a/b.. "), "a b");
        assert_eq!(sanitize_folder(".."), "");
    }

    #[test]
    fn classifies_folders() {
        assert_eq!(
            classify_folder("Season 2"),
            (FolderKind::Season, 2, Kind::Tv)
        );
        assert_eq!(
            classify_folder("2nd Season"),
            (FolderKind::Season, 2, Kind::Tv)
        );
        assert_eq!(
            classify_folder("S00"),
            (FolderKind::Special, 0, Kind::Special)
        );
        assert_eq!(classify_folder("OVA"), (FolderKind::Special, 0, Kind::Ova));
        assert_eq!(classify_folder("NCOP"), (FolderKind::Extras, 0, Kind::Tv));
        assert_eq!(classify_folder("1080p"), (FolderKind::Other, 0, Kind::Tv));
    }

    #[test]
    fn parses_renamed_files() {
        let (info, extra) = parse_file("07v2.mkv");
        assert!(!extra);
        assert_eq!(info.episodes.map(|e| e.first), Some(7.0));
        assert_eq!(info.version, 2);
        let (info, _) = parse_file("Show - SP1.mkv");
        assert_eq!(info.kind, Kind::Special);
        assert_eq!(info.title, "Show");
        assert!(parse_file("NCOP1.mkv").1);
    }

    #[test]
    fn writes_parsed_json_like_go() {
        let (info, _) = parse_file("[Grp] A&B - 03 [1080p].mkv");
        assert_eq!(
            parsed_json(&info),
            r#"{"title":"A\u0026B","group":"Grp","episodes":["3","3"],"version":1}"#
        );
    }

    #[test]
    fn show_names() {
        assert_eq!(show_season(" Season 01 "), Some(1));
        assert_eq!(show_season("Specials"), Some(0));
        assert_eq!(show_season("S01"), None);
        assert_eq!(sanitize_name("Re:Zero  ?. "), "ReZero");
        assert_eq!(split_show_year("Show (2019)"), ("Show".to_owned(), 2019));
    }
}
