//! The feed helpers, ported from mimamori v0.1.0 `internal/source` (`feed.go`:
//! `ParseSize`, `NormalizeHash`, `MagnetHash`; `limiter.go`: `ParseRetryAfter`,
//! `LooksLikeHTML`), quirk for quirk with Go's `strconv.ParseFloat`, `url.ParseQuery`,
//! `strconv.Atoi` and `http.ParseTime`.

use std::time::Duration;

use super::gotime;

/// Go's `ParseSize`: "1.4 GiB" (unit case-insensitive) to bytes; unparsable input gives 0.
/// Rust also gives 0 for an infinite, NaN or out-of-`i64` size, where Go gives `i64::MIN`.
#[must_use]
pub fn parse_size(s: &str) -> i64 {
    let mut fields = s.split_whitespace();
    let (Some(num), Some(unit), None) = (fields.next(), fields.next(), fields.next()) else {
        return 0;
    };
    let mult: f64 = match unit.to_lowercase().as_str() {
        "b" | "bytes" => 1.0,
        "kib" => 1024.0,
        "mib" => 1_048_576.0,
        "gib" => 1_073_741_824.0,
        "tib" => 1_099_511_627_776.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        _ => return 0,
    };
    let Some(v) = parse_float(num) else {
        return 0;
    };
    if v < 0.0 {
        return 0;
    }
    let r = (v * mult).round();
    // 2^63: the first value past i64::MAX.
    if !r.is_finite() || r >= 9_223_372_036_854_775_808.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation)]
    let n = r as i64;
    n
}

/// Go's `underscoreOK`: underscores only between digits (or after a base prefix).
fn underscore_ok(s: &str) -> bool {
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    let b = s.as_bytes();
    let mut saw = b'^';
    let mut i = 0;
    let mut hex = false;
    if b.len() >= 2 && b[0] == b'0' && matches!(b[1].to_ascii_lowercase(), b'b' | b'o' | b'x') {
        i = 2;
        saw = b'0';
        hex = b[1].eq_ignore_ascii_case(&b'x');
    }
    for &c in &b[i..] {
        if c.is_ascii_digit() || hex && c.is_ascii_hexdigit() {
            saw = b'0';
        } else if c == b'_' {
            if saw != b'0' {
                return false;
            }
            saw = b'_';
        } else if saw == b'_' {
            return false;
        } else {
            saw = b'!';
        }
    }
    saw != b'_'
}

/// Go's `strconv.ParseFloat(s, 64)` for finite results: an optional sign, a decimal with an
/// optional `.` and exponent, or a `0x` mantissa with a mandatory `p` exponent; `_` between
/// digits. `None` for a syntax or range error, and for inf and NaN (which Rust's
/// `parse_size` turns into 0 anyway).
fn parse_float(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0;
    let neg = match b.first()? {
        b'+' => {
            i += 1;
            false
        }
        b'-' => {
            i += 1;
            true
        }
        _ => false,
    };
    let hex = i + 2 < b.len() && b[i] == b'0' && b[i + 1].eq_ignore_ascii_case(&b'x');
    if hex {
        i += 2;
    }
    let mant_start = i;
    let (mut saw_dot, mut saw_digits) = (false, false);
    while i < b.len() {
        let c = b[i];
        if c == b'_' {
        } else if c == b'.' {
            if saw_dot {
                break;
            }
            saw_dot = true;
        } else if c.is_ascii_digit() || hex && c.is_ascii_hexdigit() {
            saw_digits = true;
        } else {
            break;
        }
        i += 1;
    }
    if !saw_digits {
        return None;
    }
    let mant_end = i;
    let exp_char = if hex { b'p' } else { b'e' };
    let mut exp: i64 = 0;
    if i < b.len() && b[i].to_ascii_lowercase() == exp_char {
        i += 1;
        let mut esign = 1;
        match b.get(i) {
            Some(b'+') => i += 1,
            Some(b'-') => {
                i += 1;
                esign = -1;
            }
            _ => {}
        }
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
            if b[i] != b'_' && exp < 10_000 {
                exp = exp * 10 + i64::from(b[i] - b'0');
            }
            i += 1;
        }
        exp *= esign;
    } else if hex {
        return None;
    }
    if i != b.len() || (s.contains('_') && !underscore_ok(s)) {
        return None;
    }
    let v = if hex {
        hex_value(&s[mant_start..mant_end], exp)
    } else {
        let clean: String = s.chars().filter(|c| *c != '_').collect();
        clean.parse::<f64>().ok()?
    };
    if !v.is_finite() {
        return None;
    }
    Some(if neg { -v.abs() } else { v.abs() })
}

/// A hex mantissa (digits and at most one `.`, `_` skipped) times `2^exp`.
fn hex_value(mant: &str, exp: i64) -> f64 {
    // Up to 15 significant hex digits (60 bits); later non-zero digits set a sticky bit so
    // that the conversion to f64 still rounds correctly.
    let mut m: u64 = 0;
    let mut e = exp;
    let (mut digits, mut sticky, mut after_dot) = (0, false, false);
    for c in mant.chars() {
        if c == '.' {
            after_dot = true;
            continue;
        }
        let Some(d) = c.to_digit(16) else {
            continue;
        };
        if m == 0 && d == 0 {
            if after_dot {
                e -= 4;
            }
            continue;
        }
        if digits < 15 {
            m = m << 4 | u64::from(d);
            digits += 1;
            if after_dot {
                e -= 4;
            }
        } else {
            sticky |= d != 0;
            if !after_dot {
                e += 4;
            }
        }
    }
    if sticky {
        m |= 1;
    }
    #[allow(clippy::cast_precision_loss)]
    let mut v = m as f64;
    // Scale in steps that cannot overflow the exponent of the factor.
    while e > 0 && v.is_finite() {
        let k = e.min(1000);
        v *= 2f64.powi(i32::try_from(k).unwrap_or(1000));
        e -= k;
    }
    while e < 0 && v != 0.0 {
        let k = (-e).min(1000);
        v /= 2f64.powi(i32::try_from(k).unwrap_or(1000));
        e += k;
    }
    v
}

/// Go's `NormalizeHash`: the lower-case 40-digit hex form of an info hash given as hex or
/// base32 (32 characters), or "".
#[must_use]
pub fn normalize_hash(s: &str) -> String {
    let s = s.trim();
    match s.len() {
        40 if s.bytes().all(|c| c.is_ascii_hexdigit()) => s.to_ascii_lowercase(),
        32 if s.is_ascii() => base32_hex(s).unwrap_or_default(),
        _ => String::new(),
    }
}

/// 32 base32 characters (RFC 4648 alphabet, any case) as the hex of their 20 bytes.
fn base32_hex(s: &str) -> Option<String> {
    let mut bits: u64 = 0;
    let mut n = 0;
    let mut out = String::with_capacity(40);
    for c in s.bytes() {
        let v = match c.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        bits = bits << 5 | u64::from(v);
        n += 5;
        if n >= 8 {
            n -= 8;
            let byte = (bits >> n) & 0xff;
            for nibble in [byte >> 4, byte & 0xf] {
                out.push(char::from_digit(u32::try_from(nibble).ok()?, 16)?);
            }
        }
    }
    Some(out)
}

/// Go's `unescape(s, encodeQueryComponent)`: `+` is a space, `%XX` must be valid.
fn query_unescape(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hi = char::from(*b.get(i + 1)?).to_digit(16)?;
                let lo = char::from(*b.get(i + 2)?).to_digit(16)?;
                out.push(u8::try_from(hi << 4 | lo).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(out)
}

/// Go's `strings.ToLower` (as `unicode.ToLower` per rune; invalid UTF-8 becomes U+FFFD).
fn go_lower(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .chars()
        .flat_map(|c| {
            // Go maps İ to i; Rust's full mapping adds a combining dot.
            let c = if c == '\u{130}' { 'I' } else { c };
            c.to_lowercase()
        })
        .collect()
}

/// Go's `MagnetHash`: the info hash of a magnet link (`xt=urn:btih:...`), or "". The query
/// is read like Go's `url.ParseQuery`: any bad pair makes the whole link "".
#[must_use]
pub fn magnet_hash(link: &str) -> String {
    const PREFIX: &str = "magnet:?";
    let Some(head) = link.as_bytes().get(..PREFIX.len()) else {
        return String::new();
    };
    if !head.eq_ignore_ascii_case(PREFIX.as_bytes()) {
        return String::new();
    }
    let mut xts = Vec::new();
    for pair in link[PREFIX.len()..].split('&') {
        if pair.contains(';') {
            return String::new();
        }
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (Some(k), Some(v)) = (query_unescape(k), query_unescape(v)) else {
            return String::new();
        };
        if k == b"xt" {
            xts.push(v);
        }
    }
    for xt in xts {
        if let Some(h) = go_lower(&xt).strip_prefix("urn:btih:") {
            let n = normalize_hash(h);
            if !n.is_empty() {
                return n;
            }
        }
    }
    String::new()
}

/// Go's `strconv.Atoi`: an optional sign and decimal digits in `i64` range.
fn atoi(v: &str) -> Option<i64> {
    let digits = v.strip_prefix(['+', '-']).unwrap_or(v);
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    v.parse().ok()
}

/// Go's `ParseRetryAfter`: a `Retry-After` header (delta-seconds or an HTTP date) relative
/// to `now` (since the epoch); zero when absent or invalid. A second count past Go's
/// `Duration` range is that many seconds (Go's multiplication wraps).
#[must_use]
pub fn parse_retry_after(v: &str, now: Duration) -> Duration {
    if v.is_empty() {
        return Duration::ZERO;
    }
    if let Some(n) = atoi(v) {
        return Duration::from_secs(u64::try_from(n).unwrap_or(0));
    }
    // Go's http.ParseTime.
    let Some((secs, nanos)) = [gotime::HTTP, gotime::RFC850, gotime::ANSIC]
        .iter()
        .find_map(|l| gotime::parse(l, v))
    else {
        return Duration::ZERO;
    };
    let t = i128::from(secs) * 1_000_000_000 + i128::from(nanos);
    let d = t - i128::try_from(now.as_nanos()).unwrap_or(i128::MAX);
    // Go's Time.Sub saturates at the largest Duration.
    let d = d.clamp(0, i128::from(i64::MAX));
    Duration::from_nanos(u64::try_from(d).unwrap_or(0))
}

/// Go's `LooksLikeHTML`: whether body is an HTML page (a protection page, a login form, a
/// proxy's error) rather than the XML or JSON a source serves.
#[must_use]
pub fn looks_like_html(body: &[u8]) -> bool {
    let head = &body[..body.len().min(512)];
    // Go's bytes.TrimSpace at the start: Unicode white space while the UTF-8 is valid (the
    // end does not matter for a prefix test).
    let mut start = 0;
    for chunk in head.utf8_chunks() {
        let valid = chunk.valid();
        let trimmed = valid.trim_start();
        start += valid.len() - trimmed.len();
        if !trimmed.is_empty() || !chunk.invalid().is_empty() {
            break;
        }
    }
    let head = &head[start..];
    [&b"<!doctype html"[..], b"<html"].iter().any(|p| {
        head.get(..p.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(p))
    })
}
