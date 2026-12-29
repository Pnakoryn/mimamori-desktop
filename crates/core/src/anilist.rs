//! The pure parts of the `AniList` adapter, ported from mimamori v0.1.0 (`internal/anilist`:
//! `score.go`, `auth.go` `TokenExpiry`, `convert.go`, `write.go` `mediaID`). The desktop logs
//! in with the implicit grant only, so Go's code flow is not ported.

use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, Visitor};

use crate::metadata::{self, Airing, ExternalId, GO_ZERO_UNIX, Relation, Title, quote};

/// Go's `%v` of a float64: the shortest digits, in `e` form when the exponent is below -4 or
/// 6 and up (`strconv.FormatFloat(x, 'g', -1, 64)`).
fn go_float(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "+Inf" } else { "-Inf" }.into();
    }
    let e = format!("{x:e}");
    let (mant, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..6).contains(&exp) {
        return format!("{x}");
    }
    let sign = if exp < 0 { '-' } else { '+' };
    format!("{mant}e{sign}{:02}", exp.abs())
}

/// Whether `score` is allowed by the user's score format (tolerance 1e-9).
///
/// # Errors
/// Go's text.
pub fn check_score(format: &str, score: f64) -> Result<(), String> {
    const EPS: f64 = 1e-9;
    let (max, decimal) = match format {
        "POINT_100" => (100.0, false),
        "POINT_10_DECIMAL" => (10.0, true),
        "POINT_10" => (10.0, false),
        "POINT_5" => (5.0, false),
        "POINT_3" => (3.0, false),
        _ => return Err(format!("unknown score format {}", quote(format))),
    };
    let scaled = if decimal { score * 10.0 } else { score };
    let ok = score >= 0.0 && score <= max && (scaled - scaled.round()).abs() <= EPS;
    if ok {
        return Ok(());
    }
    let rule = if decimal {
        format!("0 to {max} in steps of 0.1")
    } else {
        format!("0 to {max}")
    };
    Err(format!(
        "score {} is not allowed: the {format} format takes {rule}",
        go_float(score)
    ))
}

/// Go's `base64.RawURLEncoding.DecodeString` after `=` was trimmed: `\r` and `\n` are skipped
/// and the trailing bits are not checked.
fn raw_url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut n) = (0u32, 0u32);
    for b in s.bytes() {
        let v = match b {
            b'\r' | b'\n' => continue,
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        n += 1;
        if n == 4 {
            out.extend_from_slice(&acc.to_be_bytes()[1..]);
            (acc, n) = (0, 0);
        }
    }
    if n == 1 {
        return None;
    }
    if n > 1 {
        out.extend_from_slice(&(acc << (6 * (4 - n))).to_be_bytes()[1..n as usize]);
    }
    Some(out)
}

/// The `exp` of a JWT's claims as Go's `encoding/json` reads them into a struct with a float
/// `exp` field: keys match case-insensitively, the last one wins, `null` leaves it alone.
struct Claims(f64);

impl<'de> Deserialize<'de> for Claims {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Claims;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Claims, E> {
                Ok(Claims(0.0))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Claims, A::Error> {
                let mut exp = 0.0;
                while let Some(k) = m.next_key::<String>()? {
                    let v = m.next_value::<serde_json::Value>()?;
                    if k.eq_ignore_ascii_case("exp") {
                        match v {
                            serde_json::Value::Null => {}
                            serde_json::Value::Number(n) => exp = n.as_f64().unwrap_or(0.0),
                            _ => return Err(de::Error::custom("exp is not a number")),
                        }
                    }
                }
                Ok(Claims(exp))
            }
        }
        d.deserialize_any(V)
    }
}

/// The expiry (Unix seconds) in a JWT access token's payload, `None` when it has none.
#[must_use]
pub fn token_expiry(token: &str) -> Option<i64> {
    let t = token.trim();
    let t = t.strip_prefix("Bearer ").unwrap_or(t);
    let parts: Vec<&str> = t.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let payload = raw_url_decode(parts[1].trim_end_matches('='))?;
    let Claims(exp) = serde_json::from_slice(&payload).ok()?;
    #[allow(clippy::cast_possible_truncation)]
    (exp > 0.0).then_some(exp as i64)
}

/// The numeric `AniList` id of an external ID.
///
/// # Errors
/// Go's text.
pub fn media_id(id: &ExternalId) -> Result<i64, String> {
    if id.namespace != "anilist" {
        return Err(format!("anilist: {id} is not an AniList anime: not found"));
    }
    let bad = || format!("anilist: {}: not a valid AniList id", quote(&id.id));
    let n: i64 = id.id.parse().map_err(|_| bad())?;
    if n <= 0 {
        return Err(format!("anilist: {id} is not an AniList anime: not found"));
    }
    if n.to_string() != id.id {
        return Err(bad());
    }
    Ok(n)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Media {
    pub id: i64,
    pub id_mal: Option<i64>,
    pub title: Option<MediaTitle>,
    pub synonyms: Option<Vec<String>>,
    pub format: Option<String>,
    pub status: Option<String>,
    pub episodes: Option<i64>,
    pub season_year: Option<i64>,
    pub cover_image: Option<CoverImage>,
    pub start_date: Option<FuzzyDate>,
    pub next_airing_episode: Option<NextAiring>,
    pub relations: Option<Relations>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MediaTitle {
    pub romaji: Option<String>,
    pub english: Option<String>,
    pub native: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FuzzyDate {
    pub year: Option<i64>,
    pub month: Option<i64>,
    pub day: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct NextAiring {
    pub episode: i64,
    #[serde(rename = "airingAt")]
    pub airing_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CoverImage {
    pub large: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Relations {
    pub edges: Option<Vec<Edge>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Edge {
    #[serde(rename = "relationType")]
    pub relation_type: Option<String>,
    pub node: Node,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Node {
    pub id: i64,
}

/// The `MediaListCollection` of a list query: one chunk of the user's lists.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Collection {
    pub has_next_chunk: bool,
    pub lists: Option<Vec<List>>,
}

/// One list (a status group) of a [`Collection`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct List {
    pub entries: Option<Vec<Entry>>,
}

/// One list entry: the user's status and progress on a media.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub status: Option<String>,
    pub progress: i64,
    pub media: Media,
}

/// An `AniList` media as the provider-neutral one.
#[must_use]
pub fn to_media(m: &Media) -> metadata::Media {
    let anilist = ExternalId {
        namespace: "anilist".into(),
        id: m.id.to_string(),
    };
    let mut ids = vec![anilist.clone()];
    if let Some(mal) = m.id_mal.filter(|n| *n > 0) {
        ids.push(ExternalId {
            namespace: "mal".into(),
            id: mal.to_string(),
        });
    }

    let mut titles = Vec::new();
    let mut add = |text: Option<&str>, kind: &str| {
        let text = text.unwrap_or("").trim();
        if !text.is_empty() {
            titles.push(Title {
                text: text.to_owned(),
                kind: kind.to_owned(),
            });
        }
    };
    if let Some(t) = &m.title {
        add(t.romaji.as_deref(), "romaji");
        add(t.english.as_deref(), "english");
        add(t.native.as_deref(), "native");
    }
    for s in m.synonyms.iter().flatten() {
        add(Some(s), "synonym");
    }

    let year = match m.season_year {
        Some(y) if y != 0 => y,
        _ => m.start_date.as_ref().and_then(|d| d.year).unwrap_or(0),
    };

    let relations = m
        .relations
        .iter()
        .flat_map(|r| r.edges.iter().flatten())
        .filter(|e| e.node.id != 0)
        .map(|e| Relation {
            kind: e.relation_type.clone().unwrap_or_default(),
            target: ExternalId {
                namespace: "anilist".into(),
                id: e.node.id.to_string(),
            },
        })
        .collect();

    metadata::Media {
        id: anilist,
        ids,
        titles,
        format: m.format.clone().unwrap_or_default(),
        status: m.status.clone().unwrap_or_default(),
        episodes: m.episodes.unwrap_or(0),
        next_airing: m.next_airing_episode.as_ref().map(|a| Airing {
            episode: a.episode,
            at: (a.airing_at != GO_ZERO_UNIX).then_some(a.airing_at),
        }),
        year,
        relations,
        cover: m
            .cover_image
            .as_ref()
            .and_then(|c| c.large.clone())
            .unwrap_or_default(),
    }
}
