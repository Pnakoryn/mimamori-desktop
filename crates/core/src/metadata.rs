//! Provider-neutral media metadata and its consistency check, ported from mimamori v0.1.0
//! (`internal/metadata/metadata.go`, with the ID set of `internal/provider/ids.go`).
//! Error texts are Go's, `errors.Join` included: one line per problem.

use std::fmt::{self, Display, Write as _};

use serde::{Deserialize, Serialize};
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

pub const API_VERSION: i64 = 1;
pub const FORMATS: [&str; 7] = ["TV", "TV_SHORT", "MOVIE", "SPECIAL", "OVA", "ONA", "MUSIC"];
pub const AIRING_STATUSES: [&str; 5] = [
    "FINISHED",
    "RELEASING",
    "NOT_YET_RELEASED",
    "CANCELLED",
    "HIATUS",
];
pub const TITLE_KINDS: [&str; 4] = ["romaji", "english", "native", "synonym"];
pub const RELATION_TYPES: [&str; 3] = ["SEQUEL", "PREQUEL", "PARENT"];

/// Unix seconds of Go's zero time (0001-01-01T00:00:00Z).
pub const GO_ZERO_UNIX: i64 = -62_135_596_800;

/// Go's `strconv.Quote`: printable runes stay, the rest is escaped.
pub(crate) fn quote(s: &str) -> String {
    let mut o = String::from('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\x07' => o.push_str("\\a"),
            '\x08' => o.push_str("\\b"),
            '\x0c' => o.push_str("\\f"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\x0b' => o.push_str("\\v"),
            c if c == ' ' || is_print(c) => o.push(c),
            c => {
                let n = u32::from(c);
                let _ = if n < 0x20 || n == 0x7f {
                    write!(o, "\\x{n:02x}")
                } else if n < 0x1_0000 {
                    write!(o, "\\u{n:04x}")
                } else {
                    write!(o, "\\U{n:08x}")
                };
            }
        }
    }
    o.push('"');
    o
}

/// Go's `unicode.IsPrint` apart from the space: letters, marks, numbers, punctuation, symbols.
fn is_print(c: char) -> bool {
    matches!(
        c.general_category_group(),
        GeneralCategoryGroup::Letter
            | GeneralCategoryGroup::Mark
            | GeneralCategoryGroup::Number
            | GeneralCategoryGroup::Punctuation
            | GeneralCategoryGroup::Symbol
    )
}

/// `provider.ExternalID`; may move to a `provider` module when the registry is ported.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct ExternalId {
    pub namespace: String,
    pub id: String,
}

impl Display for ExternalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.namespace, self.id)
    }
}

/// The id of the first entry of the namespace.
#[must_use]
pub fn ids_get<'a>(ids: &'a [ExternalId], ns: &str) -> Option<&'a str> {
    ids.iter()
        .find(|e| e.namespace == ns)
        .map(|e| e.id.as_str())
}

/// A copy of `ids` with the namespace's entry set to `id` (replaced, else appended).
#[must_use]
pub fn ids_with(ids: &[ExternalId], ns: &str, id: &str) -> Vec<ExternalId> {
    let mut out = ids.to_vec();
    let new = ExternalId {
        namespace: ns.to_owned(),
        id: id.to_owned(),
    };
    match out.iter_mut().find(|e| e.namespace == ns) {
        Some(e) => *e = new,
        None => out.push(new),
    }
    out
}

fn valid_namespace(ns: &str) -> bool {
    let b = ns.as_bytes();
    (1..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// The first problem of the set: an incomplete entry or a namespace twice.
///
/// # Errors
/// Go's text for the first problem.
pub fn ids_check(ids: &[ExternalId]) -> Result<(), String> {
    let mut seen: Vec<&str> = Vec::new();
    for e in ids {
        if !valid_namespace(&e.namespace) || e.id.is_empty() {
            return Err(format!(
                "external ID {} is incomplete",
                quote(&e.to_string())
            ));
        }
        if seen.contains(&e.namespace.as_str()) {
            return Err(format!("two {} IDs", e.namespace));
        }
        seen.push(&e.namespace);
    }
    Ok(())
}

fn ids_string(ids: &[ExternalId]) -> String {
    let v: Vec<String> = ids.iter().map(ToString::to_string).collect();
    format!("[{}]", v.join(" "))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Title {
    pub text: String,
    pub kind: String,
}

/// `at` is Unix seconds; `None` is Go's zero time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct Airing {
    pub episode: i64,
    #[serde(rename = "at_unix")]
    pub at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Relation {
    #[serde(rename = "type")]
    pub kind: String,
    pub target: ExternalId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Media {
    pub id: ExternalId,
    pub ids: Vec<ExternalId>,
    pub titles: Vec<Title>,
    pub format: String,
    pub status: String,
    pub episodes: i64,
    pub next_airing: Option<Airing>,
    pub year: i64,
    pub relations: Vec<Relation>,
    pub cover: String,
}

impl Media {
    /// # Errors
    /// One line per problem, Go's text, after `media <ns>:<id>: `.
    pub fn check(&self) -> Result<(), String> {
        let mut errs: Vec<String> = Vec::new();
        if self.id.namespace.is_empty() || self.id.id.is_empty() {
            errs.push("no ID".into());
        }
        if let Err(e) = ids_check(&self.ids) {
            errs.push(e);
        }
        if ids_get(&self.ids, &self.id.namespace) != Some(self.id.id.as_str()) {
            errs.push(format!(
                "IDs {} do not contain the ID {}",
                ids_string(&self.ids),
                self.id
            ));
        }
        if self.titles.is_empty() {
            errs.push("no title".into());
        }
        for t in &self.titles {
            if t.text.trim().is_empty() {
                errs.push(format!("an empty {} title", t.kind));
            }
            if !TITLE_KINDS.contains(&t.kind.as_str()) {
                errs.push(format!(
                    "title {} has kind {}",
                    quote(&t.text),
                    quote(&t.kind)
                ));
            }
        }
        if !self.format.is_empty() && !FORMATS.contains(&self.format.as_str()) {
            errs.push(format!("unknown format {}", quote(&self.format)));
        }
        if !self.status.is_empty() && !AIRING_STATUSES.contains(&self.status.as_str()) {
            errs.push(format!("unknown airing status {}", quote(&self.status)));
        }
        if self.episodes < 0 || self.year < 0 {
            errs.push("negative episode count or year".into());
        }
        if let Some(a) = &self.next_airing
            && (a.episode <= 0 || a.at.is_none_or(|t| t == GO_ZERO_UNIX))
        {
            errs.push("incomplete next airing episode".into());
        }
        for r in &self.relations {
            if r.kind.is_empty() || r.target.namespace.is_empty() || r.target.id.is_empty() {
                errs.push(format!(
                    "incomplete relation {{Type:{} Target:{}}}",
                    r.kind, r.target
                ));
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(format!("media {}: {}", self.id, errs.join("\n")))
        }
    }
}

/// A media with the time its season starts; `None` is Go's zero time.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SeasonEntry {
    pub media: Media,
    #[serde(rename = "start_unix")]
    pub start: Option<i64>,
}
