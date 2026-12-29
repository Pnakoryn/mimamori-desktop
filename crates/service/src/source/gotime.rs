//! Go's `time.Parse(layout, value)` for the layout elements the sources use (with Go's
//! local zone UTC): `Monday`, `Mon`, `Jan`, `02`, `2`, `_2`, `06`, `2006`, `15`, `04`,
//! `05`, `MST` and `-0700`; everything else in a layout is literal. A space in the layout
//! matches one or more spaces in the value; a fraction after the seconds is read even when
//! the layout has none.

#![allow(dead_code)] // RFC1123, RFC1123Z: the nyaa and SubsPlease packets read them.

pub(crate) const RFC1123: &str = "Mon, 02 Jan 2006 15:04:05 MST";
pub(crate) const RFC1123Z: &str = "Mon, 02 Jan 2006 15:04:05 -0700";
/// `http.TimeFormat`.
pub(crate) const HTTP: &str = "Mon, 02 Jan 2006 15:04:05 GMT";
pub(crate) const RFC850: &str = "Monday, 02-Jan-06 15:04:05 MST";
pub(crate) const ANSIC: &str = "Mon Jan _2 15:04:05 2006";

const LONG_DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const SHORT_DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Std {
    LongWeekDay,
    WeekDay,
    Month,
    ZeroDay,
    Day,
    UnderDay,
    Year,
    LongYear,
    Hour,
    ZeroMinute,
    ZeroSecond,
    Tz,
    NumTz,
}

/// The layout elements in Go's lookup order at each position (longest first).
const ELEMENTS: [(&str, Std); 13] = [
    ("Monday", Std::LongWeekDay),
    ("Mon", Std::WeekDay),
    ("MST", Std::Tz),
    ("Jan", Std::Month),
    ("2006", Std::LongYear),
    ("_2", Std::UnderDay),
    ("2", Std::Day),
    ("02", Std::ZeroDay),
    ("04", Std::ZeroMinute),
    ("05", Std::ZeroSecond),
    ("06", Std::Year),
    ("15", Std::Hour),
    ("-0700", Std::NumTz),
];

/// The literal text before the next element, the element and the layout after it.
fn next_chunk(layout: &str) -> (&str, Option<Std>, &str) {
    for i in 0..layout.len() {
        if !layout.is_char_boundary(i) {
            continue;
        }
        for (name, std) in ELEMENTS {
            if layout[i..].starts_with(name) {
                return (&layout[..i], Some(std), &layout[i + name.len()..]);
            }
        }
    }
    (layout, None, "")
}

/// Go's `skip`: matches literal `prefix`; a space matches one or more spaces.
fn skip<'a>(mut value: &'a str, mut prefix: &str) -> Option<&'a str> {
    while let Some(p) = prefix.as_bytes().first() {
        if *p == b' ' {
            if value.as_bytes().first().is_some_and(|c| *c != b' ') {
                return None;
            }
            prefix = prefix.trim_start_matches(' ');
            value = value.trim_start_matches(' ');
            continue;
        }
        if value.as_bytes().first() != Some(p) {
            return None;
        }
        prefix = &prefix[1..];
        value = &value[1..];
    }
    Some(value)
}

/// Go's `lookup`: the first name `val` starts with, ASCII case-insensitive.
fn lookup<'a>(tab: &[&str], val: &'a str) -> Option<(usize, &'a str)> {
    tab.iter().enumerate().find_map(|(i, name)| {
        let head = val.as_bytes().get(..name.len())?;
        head.eq_ignore_ascii_case(name.as_bytes())
            .then(|| (i, &val[name.len()..]))
    })
}

fn is_digit(s: &str, i: usize) -> bool {
    s.as_bytes().get(i).is_some_and(u8::is_ascii_digit)
}

/// Go's `getnum`: one or two digits; `fixed` needs two.
fn getnum(s: &str, fixed: bool) -> Option<(i64, &str)> {
    let b = s.as_bytes();
    if !is_digit(s, 0) {
        return None;
    }
    let d0 = i64::from(b[0] - b'0');
    if !is_digit(s, 1) {
        if fixed {
            return None;
        }
        return Some((d0, &s[1..]));
    }
    Some((d0 * 10 + i64::from(b[1] - b'0'), &s[2..]))
}

/// Go's `leadingInt`: the leading decimal digits; `None` on overflow.
fn leading_int(s: &str) -> Option<(i64, &str)> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    let mut x: i64 = 0;
    for c in s[..n].bytes() {
        x = x.checked_mul(10)?.checked_add(i64::from(c - b'0'))?;
    }
    Some((x, &s[n..]))
}

/// Go's `time.atoi`: an optional sign, then digits only (none is 0).
fn atoi(s: &str) -> Option<i64> {
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (x, rem) = leading_int(s)?;
    if !rem.is_empty() {
        return None;
    }
    Some(if neg { -x } else { x })
}

/// Go's `parseSignedOffset`: the length of `+h`/`-h` (h at most 12), 0 when bad.
fn parse_signed_offset(value: &str) -> usize {
    if !value.starts_with(['+', '-']) {
        return 0;
    }
    match leading_int(&value[1..]) {
        Some((x, rem)) if rem.len() < value.len() - 1 && x <= 12 => value.len() - rem.len(),
        _ => 0,
    }
}

/// Go's `parseTimeZone`: the length of the zone abbreviation at the start of `value`.
fn parse_time_zone(value: &str) -> Option<usize> {
    let b = value.as_bytes();
    if b.len() < 3 {
        return None;
    }
    if b.len() >= 4 && (&b[..4] == b"ChST" || &b[..4] == b"MeST") {
        return Some(4);
    }
    if &b[..3] == b"GMT" {
        return Some(
            3 + if b.len() == 3 {
                0
            } else {
                parse_signed_offset(&value[3..])
            },
        );
    }
    if b[0] == b'+' || b[0] == b'-' {
        return Some(parse_signed_offset(value)).filter(|n| *n > 0);
    }
    let upper = b
        .iter()
        .take(6)
        .take_while(|c| c.is_ascii_uppercase())
        .count();
    match upper {
        5 if b[4] == b'T' => Some(5),
        4 if b[3] == b'T' || &b[..4] == b"WITA" => Some(4),
        3 => Some(3),
        _ => None,
    }
}

fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

fn days_in(month: i64, year: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The parse state (Go's locals in `parse`).
struct Fields {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    min: i64,
    sec: i64,
    nsec: i64,
    /// A numeric zone offset in seconds.
    offset: Option<i64>,
    /// A zone abbreviation other than `UTC`.
    zone: Option<String>,
}

/// One layout element against `value`; the rest of the value.
#[allow(clippy::many_single_char_names)] // Go's names: the element's y, m, d, h, s.
fn element<'a>(std: Std, value: &'a str, f: &mut Fields) -> Option<&'a str> {
    Some(match std {
        Std::LongWeekDay => lookup(&LONG_DAYS, value)?.1,
        Std::WeekDay => lookup(&SHORT_DAYS, value)?.1,
        Std::Month => {
            let (m, v) = lookup(&SHORT_MONTHS, value)?;
            f.month = i64::try_from(m).ok()? + 1;
            v
        }
        Std::Year => {
            let p = value.get(..2)?;
            let y = atoi(p)?;
            f.year = if y >= 69 { y + 1900 } else { y + 2000 };
            &value[2..]
        }
        Std::LongYear => {
            if value.len() < 4 || !is_digit(value, 0) {
                return None;
            }
            f.year = atoi(value.get(..4)?)?;
            &value[4..]
        }
        Std::ZeroDay | Std::Day | Std::UnderDay => {
            let v = if std == Std::UnderDay {
                value.strip_prefix(' ').unwrap_or(value)
            } else {
                value
            };
            let (d, v) = getnum(v, std == Std::ZeroDay)?;
            f.day = d;
            v
        }
        Std::Hour => {
            let (h, v) = getnum(value, false)?;
            if h >= 24 {
                return None;
            }
            f.hour = h;
            v
        }
        Std::ZeroMinute => {
            let (m, v) = getnum(value, true)?;
            if m >= 60 {
                return None;
            }
            f.min = m;
            v
        }
        Std::ZeroSecond => {
            let (s, mut v) = getnum(value, true)?;
            if s >= 60 {
                return None;
            }
            f.sec = s;
            // A fraction in the value that the layout does not have.
            let b = v.as_bytes();
            if b.len() >= 2 && matches!(b[0], b'.' | b',') && b[1].is_ascii_digit() {
                let n = 1 + b[1..].iter().take_while(|c| c.is_ascii_digit()).count();
                let digits = &v[1..n.min(10)];
                let mut ns = atoi(digits)?;
                for _ in digits.len()..9 {
                    ns *= 10;
                }
                f.nsec = ns;
                v = &v[n..];
            }
            v
        }
        Std::Tz => {
            if let Some(v) = value.strip_prefix("UTC") {
                f.zone = None;
                v
            } else {
                let n = parse_time_zone(value)?;
                f.zone = Some(value[..n].to_owned());
                &value[n..]
            }
        }
        Std::NumTz => {
            let b = value.as_bytes();
            if b.len() < 5 {
                return None;
            }
            let (hr, _) = getnum(value.get(1..3)?, true)?;
            let (mm, _) = getnum(value.get(3..5)?, true)?;
            if hr > 24 || mm > 60 {
                return None;
            }
            let off = (hr * 60 + mm) * 60;
            f.offset = Some(match b[0] {
                b'+' => off,
                b'-' => -off,
                _ => return None,
            });
            &value[5..]
        }
    })
}

/// Go's `time.Parse(layout, value)` for the elements above: the instant as Unix seconds
/// and nanoseconds (seconds may be negative), `None` when Go fails.
pub(crate) fn parse(layout: &str, value: &str) -> Option<(i64, u32)> {
    let mut f = Fields {
        year: 0,
        month: 1,
        day: 1,
        hour: 0,
        min: 0,
        sec: 0,
        nsec: 0,
        offset: None,
        zone: None,
    };
    let (mut layout, mut value) = (layout, value);
    loop {
        let (prefix, std, rest) = next_chunk(layout);
        value = skip(value, prefix)?;
        let Some(std) = std else {
            break;
        };
        value = element(std, value, &mut f)?;
        layout = rest;
    }
    if !value.is_empty() {
        return None;
    }
    if f.day < 1 || f.day > days_in(f.month, f.year) {
        return None;
    }
    let mut secs =
        days_from_civil(f.year, f.month, f.day) * 86_400 + f.hour * 3600 + f.min * 60 + f.sec;
    if let Some(off) = f.offset {
        secs -= off;
    } else if let Some(zone) = &f.zone {
        // Go's fake zone: offset 0, except GMT+h / GMT-h.
        if zone.len() > 3 && zone.starts_with("GMT") {
            secs -= atoi(&zone[3..])? * 3600;
        }
    }
    Some((secs, u32::try_from(f.nsec).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        let t = 1_767_225_600; // 2026-01-01 00:00:00 UTC
        assert_eq!(parse(HTTP, "Thu, 01 Jan 2026 00:00:00 GMT"), Some((t, 0)));
        assert_eq!(
            parse(RFC1123, "thu, 01 jan 2026 00:00:00 EST"),
            Some((t, 0))
        );
        assert_eq!(
            parse(RFC1123, "Thu, 01 Jan 2026 03:00:00 GMT+3"),
            Some((t, 0))
        );
        assert_eq!(
            parse(RFC1123Z, "Thu, 01 Jan 2026 01:00:00 +0100"),
            Some((t, 0))
        );
        assert_eq!(parse(RFC1123Z, "Thu, 01 Jan 2026 01:00:00 +2500"), None);
        assert_eq!(
            parse(RFC850, "Thursday, 01-Jan-26 00:00:00.25 UTC"),
            Some((t, 250_000_000))
        );
        assert_eq!(parse(ANSIC, "Thu Jan  1 00:00:00 2026"), Some((t, 0)));
        assert_eq!(parse(HTTP, "Thu, 30 Feb 2026 00:00:00 GMT"), None);
        assert_eq!(parse(HTTP, "Thu, 01 Jan 2026 24:00:00 GMT"), None);
        assert_eq!(
            parse(HTTP, "Mon, 01 Jan 0001 00:00:00 GMT"),
            Some((-62_135_596_800, 0))
        );
    }

    /// nyaa's `parseDate` rows of `source_nyaa.json` (the layouts of the nyaa packet): Go's
    /// zero time (0001-01-01 UTC) is `null` there.
    #[test]
    fn nyaa_parse_date_rows() {
        let p = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../testdata/go-oracle/source_nyaa.json"
        );
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(p).expect("read")).expect("json");
        let rows = file["parse_date"].as_array().expect("parse_date");
        assert_eq!(rows.len(), 38);
        for r in rows {
            let s = r["in"].as_str().expect("in").trim();
            let got = [RFC1123Z, RFC1123, "Mon, 2 Jan 2006 15:04:05 -0700"]
                .iter()
                .find_map(|l| parse(l, s))
                .map(|(secs, _)| secs)
                .filter(|secs| *secs != -62_135_596_800);
            assert_eq!(got, r["pub_unix"].as_i64(), "{}", r["case"]);
        }
    }
}
