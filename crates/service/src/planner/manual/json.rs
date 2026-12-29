//! Go's `json.Marshal`/`json.Unmarshal` of `planner.StoredSearch` (no struct tags): Go's
//! field names and order, `null` for an empty list, RFC 3339 UTC times with Go's zero time
//! for none, and Go's HTML-safe escaping of `<`, `>`, `&`, U+2028 and U+2029.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::StoredSearch;
use crate::anilist::days_from_civil;
use crate::planner::{Purpose, QueryLog};
use crate::source;

/// Go's zero `time.Time` as Unix seconds (0001-01-01T00:00:00Z).
const GO_ZERO_TIME: i64 = -62_135_596_800;

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Search {
    #[serde(rename = "SeriesID", deserialize_with = "nullable")]
    series_id: i64,
    #[serde(rename = "At")]
    at: Time,
    #[serde(rename = "Text", deserialize_with = "nullable")]
    text: String,
    #[serde(
        rename = "Queries",
        serialize_with = "nil_if_empty",
        deserialize_with = "nullable"
    )]
    queries: Vec<Log>,
    #[serde(
        rename = "Errors",
        serialize_with = "nil_if_empty",
        deserialize_with = "nullable"
    )]
    errors: Vec<String>,
    #[serde(
        rename = "Releases",
        serialize_with = "nil_if_empty",
        deserialize_with = "nullable"
    )]
    releases: Vec<Rel>,
    #[serde(rename = "Sources", deserialize_with = "sources_in")]
    sources: Option<BTreeMap<String, Vec<String>>>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Log {
    #[serde(rename = "Purpose", deserialize_with = "nullable")]
    purpose: String,
    #[serde(rename = "SeriesID", deserialize_with = "nullable")]
    series_id: i64,
    #[serde(rename = "Query", deserialize_with = "nullable")]
    query: Q,
    #[serde(rename = "Source", deserialize_with = "nullable")]
    source: String,
    #[serde(rename = "Fallback", deserialize_with = "nullable")]
    fallback: bool,
    #[serde(rename = "Results", deserialize_with = "nullable")]
    results: usize,
    #[serde(rename = "Truncated", deserialize_with = "nullable")]
    truncated: bool,
    #[serde(rename = "Err", deserialize_with = "nullable")]
    err: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Q {
    #[serde(rename = "Text", deserialize_with = "nullable")]
    text: String,
    #[serde(rename = "Category", deserialize_with = "nullable")]
    category: String,
    #[serde(rename = "Filter", deserialize_with = "nullable")]
    filter: i64,
    #[serde(rename = "User", deserialize_with = "nullable")]
    user: String,
    #[serde(rename = "Season", deserialize_with = "nullable")]
    season: i64,
    #[serde(rename = "Episode", deserialize_with = "nullable")]
    episode: i64,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Rel {
    #[serde(rename = "Source", deserialize_with = "nullable")]
    source: String,
    #[serde(rename = "InfoHash", deserialize_with = "nullable")]
    info_hash: String,
    #[serde(rename = "Title", deserialize_with = "nullable")]
    title: String,
    #[serde(rename = "Link", deserialize_with = "nullable")]
    link: String,
    #[serde(rename = "ViewURL", deserialize_with = "nullable")]
    view_url: String,
    #[serde(rename = "Category", deserialize_with = "nullable")]
    category: String,
    #[serde(rename = "Size", deserialize_with = "nullable")]
    size: i64,
    #[serde(rename = "Seeders", deserialize_with = "nullable")]
    seeders: i64,
    #[serde(rename = "Leechers", deserialize_with = "nullable")]
    leechers: i64,
    #[serde(rename = "Downloads", deserialize_with = "nullable")]
    downloads: i64,
    #[serde(rename = "Trusted", deserialize_with = "nullable")]
    trusted: bool,
    #[serde(rename = "Remake", deserialize_with = "nullable")]
    remake: bool,
    #[serde(rename = "PubDate")]
    pub_date: Time,
}

/// A `time.Time`: `None` is Go's zero time.
#[derive(Default, Clone, Copy)]
struct Time(Option<i64>);

impl Serialize for Time {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format_rfc3339(self.0.unwrap_or(GO_ZERO_TIME)))
    }
}

impl<'de> Deserialize<'de> for Time {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Time, D::Error> {
        // Go: null leaves the zero time; a string must be RFC 3339.
        let Some(s) = Option::<String>::deserialize(d)? else {
            return Ok(Time(None));
        };
        let t =
            parse_rfc3339(&s).ok_or_else(|| serde::de::Error::custom(format!("bad time {s:?}")))?;
        Ok(Time((t != GO_ZERO_TIME).then_some(t)))
    }
}

/// Go reads `null` into a field as its zero value.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Go writes a nil slice as `null`; Go code appends to nil slices, so empty means nil.
#[allow(clippy::ptr_arg)] // serde's serialize_with passes the field
fn nil_if_empty<S: Serializer, T: Serialize>(v: &Vec<T>, s: S) -> Result<S::Ok, S::Error> {
    if v.is_empty() {
        s.serialize_none()
    } else {
        v.serialize(s)
    }
}

/// `null` is a nil map; a `null` list inside it is an empty one.
fn sources_in<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<BTreeMap<String, Vec<String>>>, D::Error> {
    Ok(
        Option::<BTreeMap<String, Option<Vec<String>>>>::deserialize(d)?.map(|m| {
            m.into_iter()
                .map(|(k, v)| (k, v.unwrap_or_default()))
                .collect()
        }),
    )
}

pub(super) fn to_json(ss: &StoredSearch) -> String {
    let w = Search {
        series_id: ss.series_id,
        at: Time(ss.at),
        text: ss.text.clone(),
        queries: ss
            .queries
            .iter()
            .map(|l| Log {
                purpose: l.purpose.as_str().to_owned(),
                series_id: l.series_id,
                query: Q {
                    text: l.query.text.clone(),
                    category: l.query.category.clone(),
                    filter: l.query.filter,
                    user: l.query.user.clone(),
                    season: l.query.season,
                    episode: l.query.episode,
                },
                source: l.source.clone(),
                fallback: l.fallback,
                results: l.results,
                truncated: l.truncated,
                err: l.err.clone(),
            })
            .collect(),
        errors: ss.errors.clone(),
        releases: ss
            .releases
            .iter()
            .map(|r| Rel {
                source: r.source.clone(),
                info_hash: r.info_hash.clone(),
                title: r.title.clone(),
                link: r.link.clone(),
                view_url: r.view_url.clone(),
                category: r.category.clone(),
                size: r.size,
                seeders: r.seeders,
                leechers: r.leechers,
                downloads: r.downloads,
                trusted: r.trusted,
                remake: r.remake,
                pub_date: Time(r.pub_date),
            })
            .collect(),
        sources: ss.sources.clone(),
    };
    // Every field serialises (strings, numbers, maps with string keys): it cannot fail.
    let raw = serde_json::to_string(&w).unwrap_or_default();
    // Go's HTML-safe escaping; these characters occur only inside JSON strings.
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

fn purpose(s: &str) -> Option<Purpose> {
    [
        Purpose::Airing,
        Purpose::Feed,
        Purpose::Category,
        Purpose::Backfill,
        Purpose::Manual,
    ]
    .into_iter()
    .find(|p| p.as_str() == s)
}

pub(super) fn from_json(raw: &[u8]) -> Option<StoredSearch> {
    let w: Search = serde_json::from_slice(raw).ok()?;
    let queries = w
        .queries
        .into_iter()
        .map(|l| {
            Some(QueryLog {
                purpose: purpose(&l.purpose)?,
                series_id: l.series_id,
                query: source::Query {
                    text: l.query.text,
                    category: l.query.category,
                    filter: l.query.filter,
                    user: l.query.user,
                    season: l.query.season,
                    episode: l.query.episode,
                },
                source: l.source,
                fallback: l.fallback,
                results: l.results,
                truncated: l.truncated,
                err: l.err,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(StoredSearch {
        series_id: w.series_id,
        at: w.at.0,
        text: w.text,
        queries,
        errors: w.errors,
        releases: w
            .releases
            .into_iter()
            .map(|r| source::Release {
                source: r.source,
                info_hash: r.info_hash,
                title: r.title,
                link: r.link,
                view_url: r.view_url,
                category: r.category,
                size: r.size,
                seeders: r.seeders,
                leechers: r.leechers,
                downloads: r.downloads,
                trusted: r.trusted,
                remake: r.remake,
                pub_date: r.pub_date.0,
            })
            .collect(),
        sources: w.sources,
    })
}

/// Unix seconds as RFC 3339 in UTC, whole seconds (`2026-10-19T12:00:00Z`).
fn format_rfc3339(unix: i64) -> String {
    let (days, secs) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Go's RFC 3339 reading: `YYYY-MM-DDTHH:MM:SS`, an optional fraction, then `Z` or
/// `±HH:MM`; floored to whole seconds.
fn parse_rfc3339(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let part = b.get(from..from + len)?;
        part.iter().all(u8::is_ascii_digit).then(|| {
            part.iter()
                .fold(0, |acc, &c| acc * 10 + i64::from(c - b'0'))
        })
    };
    let sep = |at: usize, c: u8| b.get(at) == Some(&c);
    if !(sep(4, b'-') && sep(7, b'-') && sep(10, b'T') && sep(13, b':') && sep(16, b':')) {
        return None;
    }
    let (year, month, day) = (digits(0, 4)?, digits(5, 2)?, digits(8, 2)?);
    let (hour, min, sec) = (digits(11, 2)?, digits(14, 2)?, digits(17, 2)?);
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if day < 1 || day > max_day || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut pos = 19;
    if sep(pos, b'.') {
        pos += 1;
        let start = pos;
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == start {
            return None;
        }
    }
    let offset = match b.get(pos)? {
        b'Z' => {
            pos += 1;
            0
        }
        &sign @ (b'+' | b'-') => {
            let (oh, om) = (digits(pos + 1, 2)?, digits(pos + 4, 2)?);
            if !sep(pos + 3, b':') || oh > 23 || om > 59 {
                return None;
            }
            pos += 6;
            let off = oh * 3600 + om * 60;
            if sign == b'-' { -off } else { off }
        }
        _ => return None,
    };
    if pos != b.len() {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec - offset)
}

#[cfg(test)]
mod tests {
    use super::{GO_ZERO_TIME, format_rfc3339, parse_rfc3339};

    #[test]
    fn times_read_back() {
        for (t, s) in [
            (GO_ZERO_TIME, "0001-01-01T00:00:00Z"),
            (0, "1970-01-01T00:00:00Z"),
            (1_792_411_200, "2026-10-19T12:00:00Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
        ] {
            assert_eq!(format_rfc3339(t), s);
            assert_eq!(parse_rfc3339(s), Some(t));
        }
        assert_eq!(
            parse_rfc3339("2026-10-19T14:00:00.5+02:00"),
            Some(1_792_411_200)
        );
        for bad in [
            "",
            "garbage",
            "2026-02-30T00:00:00Z",
            "2026-10-19T12:00:00",
            "2026-10-19 12:00:00Z",
        ] {
            assert_eq!(parse_rfc3339(bad), None, "{bad}");
        }
    }
}
