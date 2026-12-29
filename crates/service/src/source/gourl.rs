//! Go's `net/url` as the sources use it (#95): `url.Parse` and `URL.String` for base URLs,
//! and `url.Values.Encode` for the search query. Hand-written so that base URLs print as
//! Go prints them (host case kept, a non-ASCII host percent-encoded, any port digits
//! accepted), which the `url` crate does not
//! (`docs/decisions/2026-12-18-95-nyaa-source.md`).

/// Go's `encoding` modes of `shouldEscape`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Path,
    Host,
    UserPassword,
    QueryComponent,
    Fragment,
}

/// Go's `shouldEscape`.
fn should_escape(c: u8, mode: Mode) -> bool {
    if c.is_ascii_alphanumeric() {
        return false;
    }
    if mode == Mode::Host
        && matches!(
            c,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'['
                | b']'
                | b'<'
                | b'>'
                | b'"'
        )
    {
        return false;
    }
    match c {
        b'-' | b'_' | b'.' | b'~' => return false,
        b'$' | b'&' | b'+' | b',' | b'/' | b':' | b';' | b'=' | b'?' | b'@' => {
            return match mode {
                Mode::Path => c == b'?',
                Mode::UserPassword => matches!(c, b'@' | b'/' | b'?' | b':'),
                // Host: Go's own switch has no host case.
                Mode::QueryComponent | Mode::Host => true,
                Mode::Fragment => false,
            };
        }
        _ => {}
    }
    !(mode == Mode::Fragment && matches!(c, b'!' | b'(' | b')' | b'*'))
}

/// Go's `escape`.
fn escape(s: &[u8], mode: Mode) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &c in s {
        if c == b' ' && mode == Mode::QueryComponent {
            out.push('+');
        } else if should_escape(c, mode) {
            out.push('%');
            out.push(char::from(HEX[usize::from(c >> 4)]));
            out.push(char::from(HEX[usize::from(c & 15)]));
        } else {
            out.push(char::from(c));
        }
    }
    out
}

fn unhex(c: u8) -> Option<u8> {
    char::from(c)
        .to_digit(16)
        .and_then(|d| u8::try_from(d).ok())
}

/// Go's `unescape`: `None` on an invalid escape (or a host byte that must be escaped).
fn unescape(s: &str, mode: Mode) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hi = unhex(*b.get(i + 1)?)?;
                let lo = unhex(*b.get(i + 2)?)?;
                if mode == Mode::Host && hi < 8 && &b[i..i + 3] != b"%25" {
                    return None;
                }
                out.push(hi << 4 | lo);
                i += 3;
            }
            c => {
                if mode == Mode::Host && c < 0x80 && should_escape(c, mode) {
                    return None;
                }
                out.push(if c == b'+' && mode == Mode::QueryComponent {
                    b' '
                } else {
                    c
                });
                i += 1;
            }
        }
    }
    Some(out)
}

/// Go's `validEncoded`.
fn valid_encoded(s: &str, mode: Mode) -> bool {
    s.bytes().all(|c| {
        matches!(
            c,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'@'
                | b'['
                | b']'
                | b'%'
        ) || !should_escape(c, mode)
    })
}

/// Go's `QueryEscape`.
pub(crate) fn query_escape(s: &str) -> String {
    escape(s.as_bytes(), Mode::QueryComponent)
}

/// Go's `url.Values.Encode` for one value per key: sorted by key, `k=v` joined by `&`.
pub(crate) fn encode_values(pairs: &[(&str, &str)]) -> String {
    let mut sorted = pairs.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    sorted
        .iter()
        .map(|(k, v)| format!("{}={}", query_escape(k), query_escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Go's `url.URL`, the fields a base URL uses. Decoded parts are bytes (an escape may
/// decode to bytes that are not UTF-8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Url {
    pub scheme: String,
    pub opaque: String,
    /// Name and, when set, password (decoded).
    user: Option<(Vec<u8>, Option<Vec<u8>>)>,
    /// Decoded.
    pub host: Vec<u8>,
    /// Decoded.
    pub path: Vec<u8>,
    raw_path: String,
    pub raw_query: String,
    force_query: bool,
    fragment: Vec<u8>,
    raw_fragment: String,
}

/// Go's `getScheme`: `Err` for a leading `:`.
fn get_scheme(raw: &str) -> Result<(&str, &str), ()> {
    for (i, c) in raw.bytes().enumerate() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                if i == 0 {
                    return Ok(("", raw));
                }
            }
            b':' => {
                if i == 0 {
                    return Err(());
                }
                return Ok((&raw[..i], &raw[i + 1..]));
            }
            _ => return Ok(("", raw)),
        }
    }
    Ok(("", raw))
}

fn valid_optional_port(p: &str) -> bool {
    p.is_empty()
        || p.strip_prefix(':')
            .is_some_and(|d| d.bytes().all(|c| c.is_ascii_digit()))
}

/// Go's `parseHost` (without IPv6 zones).
fn parse_host(host: &str) -> Option<Vec<u8>> {
    if host.starts_with('[') {
        let i = host.rfind(']')?;
        if !valid_optional_port(&host[i + 1..]) {
            return None;
        }
    } else if let Some(i) = host.rfind(':')
        && !valid_optional_port(&host[i..])
    {
        return None;
    }
    unescape(host, Mode::Host)
}

/// Go's `validUserinfo`.
fn valid_userinfo(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '-' | '.'
                    | '_'
                    | ':'
                    | '~'
                    | '!'
                    | '$'
                    | '&'
                    | '\''
                    | '('
                    | ')'
                    | '*'
                    | '+'
                    | ','
                    | ';'
                    | '='
                    | '%'
                    | '@'
            )
    })
}

/// Go's `url.Parse`; `None` where Go returns an error.
pub(crate) fn parse(raw: &str) -> Option<Url> {
    let (rest, frag) = raw
        .split_once('#')
        .map_or((raw, None), |(u, f)| (u, Some(f)));
    let mut u = parse_main(rest)?;
    if let Some(f) = frag.filter(|f| !f.is_empty()) {
        u.fragment = unescape(f, Mode::Fragment)?;
        if escape(&u.fragment, Mode::Fragment) != f {
            f.clone_into(&mut u.raw_fragment);
        }
    }
    Some(u)
}

fn parse_main(raw: &str) -> Option<Url> {
    if raw.bytes().any(|b| b < b' ' || b == 0x7f) {
        return None;
    }
    let mut u = Url {
        scheme: String::new(),
        opaque: String::new(),
        user: None,
        host: Vec::new(),
        path: Vec::new(),
        raw_path: String::new(),
        raw_query: String::new(),
        force_query: false,
        fragment: Vec::new(),
        raw_fragment: String::new(),
    };
    if raw == "*" {
        u.path = b"*".to_vec();
        return Some(u);
    }
    let (scheme, mut rest) = get_scheme(raw).ok()?;
    u.scheme = scheme.to_ascii_lowercase();
    if rest.ends_with('?') && rest.matches('?').count() == 1 {
        u.force_query = true;
        rest = &rest[..rest.len() - 1];
    } else if let Some((r, q)) = rest.split_once('?') {
        rest = r;
        q.clone_into(&mut u.raw_query);
    }
    if !rest.starts_with('/') {
        if !u.scheme.is_empty() {
            rest.clone_into(&mut u.opaque);
            return Some(u);
        }
        let segment = rest.split('/').next().unwrap_or_default();
        if segment.contains(':') {
            return None;
        }
    }
    if (!u.scheme.is_empty() || !rest.starts_with("///")) && rest.starts_with("//") {
        let after = &rest[2..];
        let (authority, path) = after.find('/').map_or((after, ""), |i| after.split_at(i));
        rest = path;
        match authority.rfind('@') {
            None => u.host = parse_host(authority)?,
            Some(i) => {
                u.host = parse_host(&authority[i + 1..])?;
                let info = &authority[..i];
                if !valid_userinfo(info) {
                    return None;
                }
                u.user = Some(match info.split_once(':') {
                    None => (unescape(info, Mode::UserPassword)?, None),
                    Some((n, p)) => (
                        unescape(n, Mode::UserPassword)?,
                        Some(unescape(p, Mode::UserPassword)?),
                    ),
                });
            }
        }
    }
    u.path = unescape(rest, Mode::Path)?;
    if escape(&u.path, Mode::Path) != rest {
        rest.clone_into(&mut u.raw_path);
    }
    Some(u)
}

impl Url {
    /// Go's `EscapedPath`.
    fn escaped_path(&self) -> String {
        if !self.raw_path.is_empty()
            && valid_encoded(&self.raw_path, Mode::Path)
            && unescape(&self.raw_path, Mode::Path).as_deref() == Some(&self.path[..])
        {
            return self.raw_path.clone();
        }
        if self.path == b"*" {
            return "*".to_owned();
        }
        escape(&self.path, Mode::Path)
    }

    /// Go's `EscapedFragment`.
    fn escaped_fragment(&self) -> String {
        if !self.raw_fragment.is_empty()
            && valid_encoded(&self.raw_fragment, Mode::Fragment)
            && unescape(&self.raw_fragment, Mode::Fragment).as_deref() == Some(&self.fragment[..])
        {
            return self.raw_fragment.clone();
        }
        escape(&self.fragment, Mode::Fragment)
    }

    /// Sets the decoded path (Go's `u.Path = ...`; the raw path is kept and used only while
    /// it still encodes the path).
    pub(crate) fn set_path(&mut self, path: Vec<u8>) {
        self.path = path;
    }

    /// Go's `URL.String`.
    pub(crate) fn string(&self) -> String {
        let mut out = String::new();
        if !self.scheme.is_empty() {
            out.push_str(&self.scheme);
            out.push(':');
        }
        if self.opaque.is_empty() {
            if !self.scheme.is_empty() || !self.host.is_empty() || self.user.is_some() {
                if !self.host.is_empty() || !self.path.is_empty() || self.user.is_some() {
                    out.push_str("//");
                }
                if let Some((name, pass)) = &self.user {
                    out.push_str(&escape(name, Mode::UserPassword));
                    if let Some(p) = pass {
                        out.push(':');
                        out.push_str(&escape(p, Mode::UserPassword));
                    }
                    out.push('@');
                }
                out.push_str(&escape(&self.host, Mode::Host));
            }
            let path = self.escaped_path();
            if !path.is_empty() && !path.starts_with('/') && !self.host.is_empty() {
                out.push('/');
            }
            out.push_str(&path);
        } else {
            out.push_str(&self.opaque);
        }
        if self.force_query || !self.raw_query.is_empty() {
            out.push('?');
            out.push_str(&self.raw_query);
        }
        if !self.fragment.is_empty() {
            out.push('#');
            out.push_str(&self.escaped_fragment());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_print() {
        for (raw, want) in [
            ("https://nyaa.si", Some("https://nyaa.si")),
            ("HTTPS://NYAA.SI", Some("https://NYAA.SI")),
            ("https://nyää.si", Some("https://ny%C3%A4%C3%A4.si")),
            (
                "https://u:p@x/a%20b?q=1#f",
                Some("https://u:p@x/a%20b?q=1#f"),
            ),
            ("https://x/ü", Some("https://x/%C3%BC")),
            ("http://host:99999", Some("http://host:99999")),
            ("http://[::1]:9", Some("http://[::1]:9")),
            ("http://[::1", None),
            ("%zz", None),
            (" https://x", None),
            ("http://a b", None),
        ] {
            assert_eq!(parse(raw).map(|u| u.string()).as_deref(), want, "{raw}");
        }
    }

    #[test]
    fn values() {
        assert_eq!(
            encode_values(&[("q", "a b+c"), ("c", "1_2"), ("page", "rss")]),
            "c=1_2&page=rss&q=a+b%2Bc"
        );
    }
}
