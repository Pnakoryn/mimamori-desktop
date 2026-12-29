//! Number scanners: episode numbers and ranges, season and version markers, ordinals, Roman
//! and CJK numerals, years.

use super::Episodes;

/// Number of leading ASCII digits in `s`.
pub(crate) fn leading_digits(s: &str) -> usize {
    s.bytes().take_while(u8::is_ascii_digit).count()
}

/// Converts a short run of ASCII digits (at most nine are read); callers guarantee the input.
pub(crate) fn atoi(s: &str) -> u32 {
    s.bytes()
        .take(9)
        .fold(0, |n, c| n * 10 + u32::from(c.wrapping_sub(b'0')))
}

/// Reads an episode-sized number (`7`, `012`, `1216`, `12.5`) from the start of `s`.
pub(crate) fn scan_num(s: &str) -> Option<(f64, &str)> {
    let mut n = leading_digits(s);
    if n == 0 || n > 4 {
        return None;
    }
    let b = s.as_bytes();
    let mut v = f64::from(atoi(&s[..n]));
    if n + 1 < b.len()
        && b[n] == b'.'
        && b[n + 1].is_ascii_digit()
        && (n + 2 == b.len() || !b[n + 2].is_ascii_digit())
    {
        v += f64::from(b[n + 1] - b'0') / 10.0;
        n += 2;
    }
    Some((v, &s[n..]))
}

/// Reads a `v2` suffix; returns the version (0 when absent) and the rest.
pub(crate) fn scan_version(s: &str) -> (u32, &str) {
    if let Some(r) = s.strip_prefix(['v', 'V']) {
        let n = leading_digits(r);
        if n > 0 && n <= 2 {
            return (atoi(&r[..n]), &r[n..]);
        }
    }
    (0, s)
}

/// Skips one range separator: `-`, `~`, `～`, `–` or `—`.
pub(crate) fn skip_range_sep(s: &str) -> Option<&str> {
    s.strip_prefix(['-', '~', '–', '—', '～'])
}

/// Parses an episode number or range: `12`, `12.5`, `12v2`, `01-12`, `01~13`, `01–03`,
/// `001-293`; returns the episodes and the version (0 when absent). `allow_tail` accepts
/// trailing text after a range (used for `[156-176TV]`).
pub(crate) fn parse_episodes(s: &str, allow_tail: bool) -> Option<(Episodes, u32)> {
    let (a, rest) = scan_num(s)?;
    let (ver, rest) = scan_version(rest);
    let e = Episodes { first: a, last: a };
    if rest.is_empty() {
        return Some((e, ver));
    }
    let r2 = skip_range_sep(rest)?;
    if ver != 0 {
        return None;
    }
    let (b, rest) = scan_num(r2)?;
    if b < a {
        return None;
    }
    let (ver, rest) = scan_version(rest);
    if !rest.is_empty() && !allow_tail {
        return None;
    }
    Some((Episodes { first: a, last: b }, ver))
}

/// Reports whether `n` is plausibly a release year.
pub(crate) fn is_year(n: u32) -> bool {
    (1950..=2035).contains(&n)
}

/// The year a word or bracket names (`2024`, `(2024)`), or 0.
pub(crate) fn year_of(s: &str) -> u32 {
    if s.len() == 4 && leading_digits(s) == 4 {
        let y = atoi(s);
        if is_year(y) {
            return y;
        }
    }
    0
}

/// Reports `2013-2018`, `2016+2017`.
pub(crate) fn is_year_range(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 9 || (b[4] != b'-' && b[4] != b'+') {
        return false;
    }
    // Index 4 is ASCII, so both cuts are character boundaries.
    year_of(&s[..4]) > 0 && year_of(&s[5..]) > 0
}

/// Parses `S2`, `S03`, `S03v2`, `S1-S5` and `S01-S02` (first season). Returns the season, the
/// version (0 when absent) and whether it is a season range.
pub(crate) fn parse_season_token(w: &str) -> Option<(u32, u32, bool)> {
    let w = w.strip_prefix(['S', 's'])?;
    let n = leading_digits(w);
    if n == 0 || n > 2 {
        return None;
    }
    let season = atoi(&w[..n]);
    let (ver, rest) = scan_version(&w[n..]);
    if rest.is_empty() {
        return Some((season, ver, false));
    }
    if ver == 0
        && let Some(r) = rest.strip_prefix('-')
    {
        let r = r.strip_prefix(['S', 's']).unwrap_or(r);
        let m = leading_digits(r);
        if m > 0 && m <= 2 && m == r.len() {
            return Some((season, 0, true));
        }
    }
    None
}

/// Parses the `SxxEyy` family: `S01E05`, `S01E05v2`, `S01E01-E13`, `S01E03-04`,
/// `S00E01-S00E03` and anything after a trailing `/` (`S00E01-S00E03/13-15`). Returns the
/// season, the episodes and the version (0 when absent).
#[allow(clippy::many_single_char_names, reason = "mirrors the Go scanner")]
pub(crate) fn parse_se(w: &str) -> Option<(u32, Episodes, u32)> {
    let b = w.as_bytes();
    if b.len() < 4 || !matches!(b[0], b'S' | b's') {
        return None;
    }
    let n = leading_digits(&w[1..]);
    if n == 0 || n > 2 || 1 + n >= b.len() || !matches!(b[1 + n], b'E' | b'e') {
        return None;
    }
    let season = atoi(&w[1..=n]);
    let mut rest = &w[2 + n..];
    if let Some(i) = rest.find('/') {
        rest = &rest[..i];
    }
    let (a, rest) = scan_num(rest)?;
    let (mut ver, rest) = scan_version(rest);
    if rest.is_empty() {
        return Some((season, Episodes { first: a, last: a }, ver));
    }
    let mut rest = rest.strip_prefix('-')?;
    if rest.starts_with(['S', 's']) {
        let m = leading_digits(&rest[1..]);
        if m == 0 || 1 + m >= rest.len() {
            return None;
        }
        rest = &rest[1 + m..];
    }
    rest = rest.strip_prefix(['E', 'e']).unwrap_or(rest);
    let (last, rest) = scan_num(rest)?;
    if last < a {
        return None;
    }
    let (v, r) = scan_version(rest);
    if !r.is_empty() {
        return None;
    }
    if v > 0 {
        ver = v;
    }
    Some((season, Episodes { first: a, last }, ver))
}

/// Parses `E01`, `E01-E05`, `EP240`, `Ep1-26`.
pub(crate) fn parse_prefixed_episode(w: &str) -> Option<(Episodes, u32)> {
    let b = w.as_bytes();
    let is_e = |c: u8| matches!(c, b'E' | b'e');
    let rest = if b.len() > 2 && is_e(b[0]) && matches!(b[1], b'P' | b'p') && b[2].is_ascii_digit()
    {
        &w[2..]
    } else if b.len() > 1 && is_e(b[0]) && b[1].is_ascii_digit() {
        &w[1..]
    } else {
        return None;
    };
    // "E01-E05": drop the second prefix before parsing the range.
    if let Some(i) = rest.find('-')
        && i > 0
        && i + 1 < rest.len()
        && is_e(rest.as_bytes()[i + 1])
    {
        return parse_episodes(&format!("{}{}", &rest[..=i], &rest[i + 2..]), false);
    }
    parse_episodes(rest, false)
}

/// Parses `2nd`, `3rd`, `4th` and `Second`.
pub(crate) fn parse_ordinal(w: &str) -> Option<u32> {
    let l = w.to_lowercase();
    let n = leading_digits(&l);
    if n > 0 && n <= 2 {
        return match &l[n..] {
            "st" | "nd" | "rd" | "th" => Some(atoi(&l[..n])),
            _ => None,
        };
    }
    Some(match l.as_str() {
        "first" => 1,
        "second" => 2,
        "third" => 3,
        "fourth" => 4,
        "fifth" => 5,
        "sixth" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        _ => return None,
    })
}

/// Parses the small Roman numerals used for seasons and parts (`I` … `X`).
pub(crate) fn parse_roman(w: &str) -> Option<u32> {
    Some(match w.to_uppercase().as_str() {
        "I" => 1,
        "II" => 2,
        "III" => 3,
        "IV" => 4,
        "V" => 5,
        "VI" => 6,
        "VII" => 7,
        "VIII" => 8,
        "IX" => 9,
        "X" => 10,
        _ => return None,
    })
}

const CJK_DIGITS: [char; 10] = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

/// Parses ASCII, full-width and Chinese numerals up to 99 (`05`, `５`, `三`, `十二`).
pub(crate) fn parse_cjk_number(s: &str) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    let n = leading_digits(s);
    if n == s.len() && n <= 4 {
        return Some(atoi(s));
    }
    let digit = |r: char| -> Option<u32> {
        if ('０'..='９').contains(&r) {
            return Some(u32::from(r) - u32::from('０'));
        }
        CJK_DIGITS
            .iter()
            .position(|&c| c == r)
            .and_then(|i| u32::try_from(i).ok())
    };
    let (mut total, mut cur, mut seen) = (0u32, 0u32, false);
    for r in s.chars() {
        if r == '十' {
            if !seen && cur == 0 {
                cur = 1;
            }
            total = total.saturating_add(cur.saturating_mul(10));
            cur = 0;
            seen = true;
        } else {
            cur = cur.saturating_mul(10).saturating_add(digit(r)?);
            seen = true;
        }
    }
    seen.then_some(total.saturating_add(cur))
}

/// Parses `第3话`, `第05話`, `第12集` (episode) and `第三季` (season). Returns the number and
/// whether it is a season.
pub(crate) fn parse_cjk_marker(w: &str) -> Option<(u32, bool)> {
    let rest = w.strip_prefix('第')?;
    let r = rest.chars().next_back()?;
    let season = match r {
        '话' | '話' | '集' => false,
        '季' | '期' => true,
        _ => return None,
    };
    let n = parse_cjk_number(rest[..rest.len() - r.len_utf8()].trim())?;
    Some((n, season))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(a: f64, b: f64) -> Episodes {
        Episodes { first: a, last: b }
    }

    #[test]
    fn scan_num_cases() {
        assert_eq!(scan_num("7"), Some((7.0, "")));
        assert_eq!(scan_num("012 x"), Some((12.0, " x")));
        assert_eq!(scan_num("1216"), Some((1216.0, "")));
        assert_eq!(scan_num("12.5"), Some((12.5, "")));
        assert_eq!(scan_num("12.55"), Some((12.0, ".55")));
        assert_eq!(scan_num("12345"), None);
        assert_eq!(scan_num("ä1"), None);
        assert_eq!(scan_num("5ä"), Some((5.0, "ä")));
    }

    #[test]
    fn version_and_year() {
        assert_eq!(scan_version("v2"), (2, ""));
        assert_eq!(scan_version("V12x"), (12, "x"));
        assert_eq!(scan_version("v123"), (0, "v123"));
        assert_eq!(scan_version("ä"), (0, "ä"));
        assert_eq!(year_of("2024"), 2024);
        assert_eq!(year_of("1080"), 0);
        assert_eq!(year_of("äää"), 0);
        assert!(is_year_range("2013-2018"));
        assert!(is_year_range("2016+2017"));
        assert!(!is_year_range("2016~2017"));
        assert!(!is_year_range("äääää2017"));
    }

    #[test]
    fn episodes() {
        assert_eq!(parse_episodes("12", false), Some((ep(12.0, 12.0), 0)));
        assert_eq!(parse_episodes("12v2", false), Some((ep(12.0, 12.0), 2)));
        assert_eq!(parse_episodes("12.5", false), Some((ep(12.5, 12.5), 0)));
        assert_eq!(parse_episodes("01-12", false), Some((ep(1.0, 12.0), 0)));
        assert_eq!(parse_episodes("01～13", false), Some((ep(1.0, 13.0), 0)));
        assert_eq!(parse_episodes("01–03", false), Some((ep(1.0, 3.0), 0)));
        assert_eq!(parse_episodes("001-293", false), Some((ep(1.0, 293.0), 0)));
        assert_eq!(parse_episodes("12-1", false), None);
        assert_eq!(parse_episodes("156-176TV", false), None);
        assert_eq!(
            parse_episodes("156-176TV", true),
            Some((ep(156.0, 176.0), 0))
        );
        assert_eq!(parse_episodes("1-3全集", true), Some((ep(1.0, 3.0), 0)));
        assert_eq!(parse_episodes("5ä", false), None);
    }

    #[test]
    fn season_token() {
        assert_eq!(parse_season_token("S2"), Some((2, 0, false)));
        assert_eq!(parse_season_token("s03v2"), Some((3, 2, false)));
        assert_eq!(parse_season_token("S1-S5"), Some((1, 0, true)));
        assert_eq!(parse_season_token("S01-02"), Some((1, 0, true)));
        assert_eq!(parse_season_token("S123"), None);
        assert_eq!(parse_season_token("Season"), None);
        assert_eq!(parse_season_token("Sä"), None);
        assert_eq!(parse_season_token("S2ä"), None);
        assert_eq!(parse_season_token("ä2"), None);
    }

    #[test]
    fn se() {
        assert_eq!(parse_se("S01E05"), Some((1, ep(5.0, 5.0), 0)));
        assert_eq!(parse_se("S01E05v2"), Some((1, ep(5.0, 5.0), 2)));
        assert_eq!(parse_se("S01E01-E13"), Some((1, ep(1.0, 13.0), 0)));
        assert_eq!(parse_se("S01E03-04"), Some((1, ep(3.0, 4.0), 0)));
        assert_eq!(parse_se("S00E01-S00E03"), Some((0, ep(1.0, 3.0), 0)));
        assert_eq!(parse_se("S00E01-S00E03/13-15"), Some((0, ep(1.0, 3.0), 0)));
        assert_eq!(parse_se("S02E01-Title"), None);
        assert_eq!(parse_se("S02"), None);
        assert_eq!(parse_se("Sä1E05"), None);
        assert_eq!(parse_se("S01E05ä"), None);
        assert_eq!(parse_se("S01Eä"), None);
        assert_eq!(parse_se("S01E01-ä"), None);
    }

    #[test]
    fn prefixed_episode() {
        assert_eq!(parse_prefixed_episode("E01"), Some((ep(1.0, 1.0), 0)));
        assert_eq!(parse_prefixed_episode("E01-E05"), Some((ep(1.0, 5.0), 0)));
        assert_eq!(parse_prefixed_episode("EP240"), Some((ep(240.0, 240.0), 0)));
        assert_eq!(parse_prefixed_episode("Ep1-26"), Some((ep(1.0, 26.0), 0)));
        assert_eq!(parse_prefixed_episode("Episode"), None);
        assert_eq!(parse_prefixed_episode("Eä"), None);
        assert_eq!(parse_prefixed_episode("E1-ä"), None);
    }

    #[test]
    fn ordinal_and_roman() {
        assert_eq!(parse_ordinal("2nd"), Some(2));
        assert_eq!(parse_ordinal("3RD"), Some(3));
        assert_eq!(parse_ordinal("Second"), Some(2));
        assert_eq!(parse_ordinal("2x"), None);
        assert_eq!(parse_ordinal("ä"), None);
        assert_eq!(parse_ordinal("2ä"), None);
        assert_eq!(parse_roman("iv"), Some(4));
        assert_eq!(parse_roman("X"), Some(10));
        assert_eq!(parse_roman("XI"), None);
        assert_eq!(parse_roman("Ⅱ"), None);
        assert_eq!(parse_roman("ä"), None);
    }

    #[test]
    fn cjk_number() {
        assert_eq!(parse_cjk_number("05"), Some(5));
        assert_eq!(parse_cjk_number("５"), Some(5));
        assert_eq!(parse_cjk_number("三"), Some(3));
        assert_eq!(parse_cjk_number("十"), Some(10));
        assert_eq!(parse_cjk_number("十二"), Some(12));
        assert_eq!(parse_cjk_number("二十"), Some(20));
        assert_eq!(parse_cjk_number("二十五"), Some(25));
        assert_eq!(parse_cjk_number("〇"), Some(0));
        assert_eq!(parse_cjk_number(""), None);
        assert_eq!(parse_cjk_number("ä"), None);
        assert_eq!(parse_cjk_number("12345"), None);
    }

    #[test]
    fn cjk_marker() {
        assert_eq!(parse_cjk_marker("第3话"), Some((3, false)));
        assert_eq!(parse_cjk_marker("第05話"), Some((5, false)));
        assert_eq!(parse_cjk_marker("第12集"), Some((12, false)));
        assert_eq!(parse_cjk_marker("第三季"), Some((3, true)));
        assert_eq!(parse_cjk_marker("第2期"), Some((2, true)));
        assert_eq!(parse_cjk_marker("第"), None);
        assert_eq!(parse_cjk_marker("第ä"), None);
        assert_eq!(parse_cjk_marker("第话"), None);
        assert_eq!(parse_cjk_marker("2期"), None);
    }
}
