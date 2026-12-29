//! Go's text behaviour the rules depend on: `unicode.ToLower`, `strconv.ParseFloat` and
//! `regexp` syntax on the `regex` crate.

pub(crate) use crate::gates::quote;

/// Go's `strings.ToLower`: per rune, `İ` becomes `i` and a final `Σ` is `σ`.
pub(crate) fn go_lower(s: &str) -> String {
    s.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

/// Go's `strconv.ParseFloat` on a trimmed string, minus the spellings Rust's parser does
/// not read (`1_0`, `0x1p4`): `inf`, `Infinity` and `NaN` are numbers, a value that
/// overflows is an error.
pub(crate) fn parse_float(s: &str) -> Option<f64> {
    let (neg, body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if body.eq_ignore_ascii_case("inf") || body.eq_ignore_ascii_case("infinity") {
        return Some(if neg {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if body.eq_ignore_ascii_case("nan") {
        // Go reads a bare `nan` only.
        return (body.len() == s.len()).then_some(f64::NAN);
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Go's `strconv.FormatFloat(x, 'f', -1, 64)`.
pub(crate) fn format_float(x: f64) -> String {
    if x.is_nan() {
        "NaN".into()
    } else if x.is_infinite() {
        if x > 0.0 { "+Inf" } else { "-Inf" }.into()
    } else {
        x.to_string()
    }
}

const MAX_REPEAT: u64 = 1000;

/// Where a Go counted repetition (`{n}`, `{n,}`, `{n,m}`) that starts at `chars[i]` ends,
/// with its bounds; `None` when the `{` is a literal (as Go reads it).
fn counted(chars: &[char], i: usize) -> Option<(usize, u64, Option<u64>)> {
    let num = |mut j: usize| {
        let start = j;
        let mut n: u64 = 0;
        while let Some(d) = chars
            .get(j)
            .and_then(|c| c.to_digit(10).filter(|_| c.is_ascii()))
        {
            n = n
                .saturating_mul(10)
                .saturating_add(u64::from(d))
                .min(MAX_REPEAT + 1);
            j += 1;
        }
        (j > start).then_some((j, n))
    };
    let (mut j, min) = num(i + 1)?;
    let mut max = Some(min);
    if chars.get(j) == Some(&',') {
        j += 1;
        match num(j) {
            Some((k, m)) => {
                j = k;
                max = Some(m);
            }
            None => max = None,
        }
    }
    (chars.get(j) == Some(&'}')).then_some((j, min, max))
}

/// Rewrites a Go regular expression into the `regex` crate's syntax with Go's meaning:
/// `\d \w \s \b` and their negations are ASCII-only, a `[` inside a class and `&&`, `~~`
/// are literals, `{` that starts no repetition is a literal. Rejects what Go rejects and
/// the crate accepts: a repetition of a repetition (`a++`, `a{2}{3}`) and a count over 1000.
#[allow(clippy::too_many_lines)] // one scanner over the pattern
pub(crate) fn translate(p: &str) -> Result<String, String> {
    let chars: Vec<char> = p.chars().collect();
    let mut out = String::with_capacity(p.len() + 8);
    let mut in_class = false;
    let mut last_repeat = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            let Some(&n) = chars.get(i + 1) else {
                return Err("trailing backslash at end of expression: ``".into());
            };
            i += 2;
            last_repeat = false;
            let class = |outside: &'static str, inside: &'static str| {
                if in_class { inside } else { outside }
            };
            out.push_str(match n {
                'd' => class("[0-9]", "0-9"),
                'D' => "[^0-9]",
                'w' => class("[0-9A-Za-z_]", "0-9A-Za-z_"),
                'W' => "[^0-9A-Za-z_]",
                's' => class("[\\t\\n\\f\\r ]", "\\t\\n\\f\\r "),
                'S' => "[^\\t\\n\\f\\r ]",
                'b' if !in_class => "(?-u:\\b)",
                'B' if !in_class => "(?-u:\\B)",
                _ => {
                    out.push('\\');
                    out.push(n);
                    if matches!(n, 'p' | 'P' | 'x') && chars.get(i) == Some(&'{') {
                        while let Some(&d) = chars.get(i) {
                            out.push(d);
                            i += 1;
                            if d == '}' {
                                break;
                            }
                        }
                    }
                    continue;
                }
            });
            continue;
        }
        if in_class {
            match c {
                ']' => {
                    in_class = false;
                    out.push(']');
                }
                '[' if chars.get(i + 1) == Some(&':') => {
                    // A POSIX class such as `[:alpha:]`: copy up to its `:]`.
                    let end = (i + 2..chars.len().saturating_sub(1))
                        .find(|&j| chars[j] == ':' && chars[j + 1] == ']');
                    if let Some(end) = end {
                        out.extend(&chars[i..end + 2]);
                        i = end + 2;
                        continue;
                    }
                    out.push_str("\\[");
                }
                '[' | '&' | '~' => {
                    out.push('\\');
                    out.push(c);
                }
                _ => out.push(c),
            }
            i += 1;
            continue;
        }
        i += 1;
        match c {
            '[' => {
                in_class = true;
                last_repeat = false;
                out.push('[');
                if chars.get(i) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                if chars.get(i) == Some(&']') {
                    out.push_str("\\]");
                    i += 1;
                }
            }
            '(' => {
                last_repeat = false;
                out.push('(');
                if chars.get(i) == Some(&'?') {
                    out.push('?');
                    i += 1;
                }
            }
            '*' | '+' | '?' | '{' => {
                let end = if c == '{' {
                    counted(&chars, i - 1)
                } else {
                    Some((i - 1, 0, None))
                };
                let Some((end, min, max)) = end else {
                    last_repeat = false;
                    out.push_str("\\{");
                    continue;
                };
                if min > MAX_REPEAT || max.is_some_and(|m| m > MAX_REPEAT) {
                    let s: String = chars[i - 1..=end].iter().collect();
                    return Err(format!("invalid repeat count: `{s}`"));
                }
                if last_repeat {
                    let s: String = chars[i - 1..=end].iter().collect();
                    return Err(format!("invalid nested repetition operator: `{s}`"));
                }
                out.extend(&chars[i - 1..=end]);
                i = end + 1;
                if chars.get(i) == Some(&'?') {
                    out.push('?');
                    i += 1;
                }
                last_repeat = true;
            }
            _ => {
                last_repeat = false;
                out.push(c);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_escapes_control_characters() {
        assert_eq!(quote("a\tb"), "\"a\\tb\"");
        assert_eq!(quote("\"x\"\u{1}é"), "\"\\\"x\\\"\\x01é\"");
        assert_eq!(quote("\u{85}"), "\"\\u0085\"");
    }

    #[test]
    fn lowering_is_per_rune() {
        assert_eq!(go_lower("İΣ"), "iσ");
        assert_eq!(go_lower("ΑΣ"), "ασ");
    }

    #[test]
    fn floats_follow_go() {
        assert_eq!(parse_float("+Inf"), Some(f64::INFINITY));
        assert_eq!(parse_float("-infinity"), Some(f64::NEG_INFINITY));
        assert!(parse_float("NaN").is_some_and(f64::is_nan));
        assert_eq!(parse_float("+nan"), None);
        assert_eq!(parse_float("1e400"), None);
        assert_eq!(parse_float("1e-400"), Some(0.0));
        assert_eq!(parse_float("1_0"), None);
        assert_eq!(parse_float("0x1p4"), None);
        assert_eq!(parse_float(""), None);
        assert_eq!(format_float(f64::NEG_INFINITY), "-Inf");
    }

    #[test]
    fn translation_keeps_go_meaning() {
        assert_eq!(translate(r"\d+").as_deref(), Ok("[0-9]+"));
        assert_eq!(translate(r"[\w-]").as_deref(), Ok("[0-9A-Za-z_-]"));
        assert_eq!(translate(r"\bx\b").as_deref(), Ok(r"(?-u:\b)x(?-u:\b)"));
        assert_eq!(translate("a{,2}").as_deref(), Ok("a\\{,2}"));
        assert_eq!(translate("(?i)a*?").as_deref(), Ok("(?i)a*?"));
        assert!(translate("a++").is_err());
        assert!(translate("a*?*").is_err());
        assert!(translate("a{2}{3}").is_err());
        assert!(translate("x{1001}").is_err());
        assert!(translate("x{1000}").is_ok());
        assert!(translate("(a+)+").is_ok());
    }
}
