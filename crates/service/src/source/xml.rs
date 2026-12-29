//! The part of Go's `encoding/xml` decoder the feeds use (#95): `Decoder.Decode` of the
//! first element in strict mode. It reads tokens up to the root element (character data,
//! comments, processing instructions and directives before it are skipped), reads the
//! root whole into an [`Element`] tree and stops at its end tag: anything after it is not
//! read. Errors carry Go's texts. Hand-written so that feeds fail and succeed exactly where
//! Go's do (`docs/decisions/2026-12-18-95-nyaa-source.md`).

use std::collections::HashMap;

/// One element: its namespace (the URL of its prefix or of the default namespace, the
/// prefix itself when undeclared, empty when none), local name, the character data
/// directly inside it (CDATA and entities decoded; text of child elements excluded), and
/// its child elements in order. Attributes are not kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Element {
    pub space: String,
    pub local: String,
    pub text: String,
    pub children: Vec<Element>,
}

impl Element {
    /// The children a Go struct field `xml:"[space ]local"` matches: the local name, and
    /// the namespace when the field names one (`None` matches any).
    pub(crate) fn children<'a>(
        &'a self,
        local: &'a str,
        space: Option<&'a str>,
    ) -> impl Iterator<Item = &'a Element> + 'a {
        self.children
            .iter()
            .filter(move |c| c.local == local && space.is_none_or(|s| s == c.space))
    }

    /// A Go string field: the text of the last matching child, empty when none.
    pub(crate) fn field(&self, local: &str, space: Option<&str>) -> &str {
        self.children
            .iter()
            .rfind(|c| c.local == local && space.is_none_or(|s| s == c.space))
            .map_or("", |c| c.text.as_str())
    }
}

/// Deeper nesting is an error, as in Go (`encoding/xml`, 10,000). Lower here: dropping the
/// tree recurses, and 10,000 levels overflowed a thread's stack on Windows.
const MAX_DEPTH: usize = 1_000;

/// Decodes the first element of `body` (Go's `xml.NewDecoder(r).Decode(&v)`).
///
/// # Errors
/// Go's error text: `EOF` when there is no element, `XML syntax error on line N: ...`, or
/// `xml: encoding "X" declared but Decoder.CharsetReader is nil`.
pub(crate) fn decode_root(body: &[u8]) -> Result<Element, String> {
    let mut d = Decoder {
        b: body,
        pos: 0,
        line: 1,
        ns: HashMap::new(),
        stack: Vec::new(),
        need_close: None,
    };
    let mut open: Vec<Element> = Vec::new();
    loop {
        let Some(tok) = d.token()? else {
            return Err("EOF".to_owned());
        };
        match tok {
            // Go's encoding/xml stops at maxUnmarshalDepth; without the limit a deeply
            // nested body would overflow the stack (building or dropping the tree).
            Token::Start(..) if open.len() >= MAX_DEPTH => {
                return Err("exceeded max depth".to_owned());
            }
            Token::Start(space, local) => open.push(Element {
                space,
                local,
                ..Element::default()
            }),
            Token::End => {
                let el = open.pop().expect("an end token closes an open element");
                match open.last_mut() {
                    Some(parent) => parent.children.push(el),
                    None => return Ok(el),
                }
            }
            Token::Text(t) => {
                if let Some(el) = open.last_mut() {
                    el.text.push_str(&t);
                }
            }
            Token::Other => {}
        }
    }
}

enum Token {
    /// Translated namespace and local name.
    Start(String, String),
    End,
    Text(String),
    Other,
}

enum Raw {
    Start(Name, Vec<(Name, String)>),
    End(Name),
    Text(String),
    Other,
}

/// A raw name: prefix (empty when none) and local part.
#[derive(Clone)]
struct Name {
    space: String,
    local: String,
}

struct Open {
    name: Name,
    /// The namespace bindings this element changed, with their earlier values.
    saved: Vec<(String, Option<String>)>,
}

struct Decoder<'a> {
    b: &'a [u8],
    pos: usize,
    line: usize,
    ns: HashMap<String, String>,
    stack: Vec<Open>,
    need_close: Option<Name>,
}

const XML_URL: &str = "http://www.w3.org/XML/1998/namespace";

fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b':' | b'.' | b'-')
}

/// Go's `isName` (approximated with Unicode letters and digits).
fn is_name(b: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(b) else {
        return false;
    };
    let mut cs = s.chars();
    let Some(first) = cs.next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_' || first == ':')
        && cs.all(|c| {
            c.is_alphanumeric()
                || matches!(c, '_' | ':' | '.' | '-' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
        })
}

/// Go's `isInCharacterRange`.
fn in_char_range(r: char) -> bool {
    matches!(r, '\u{9}' | '\u{a}' | '\u{d}' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

/// Go's `procInst`: the value of `param="..."` in a processing instruction.
fn proc_inst<'s>(param: &str, s: &'s str) -> &'s str {
    let param = format!("{param}=");
    let mut i = 0;
    let mut sep = None;
    while i < s.len() {
        let sub = &s[i..];
        let Some(k) = sub.find(&param) else {
            return "";
        };
        if param.len() + k >= sub.len() {
            return "";
        }
        i += param.len() + k + 1;
        let c = sub.as_bytes()[param.len() + k];
        if c == b'\'' || c == b'"' {
            sep = Some(c);
            break;
        }
    }
    let Some(sep) = sep else {
        return "";
    };
    let Some(rest) = s.get(i..) else {
        return "";
    };
    rest.bytes()
        .position(|c| c == sep)
        .map_or("", |j| &rest[..j])
}

impl Decoder<'_> {
    fn syntax(&self, msg: &str) -> String {
        format!("XML syntax error on line {}: {msg}", self.line)
    }

    fn getc(&mut self) -> Option<u8> {
        let c = *self.b.get(self.pos)?;
        self.pos += 1;
        if c == b'\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn ungetc(&mut self, c: u8) {
        self.pos -= 1;
        if c == b'\n' {
            self.line -= 1;
        }
    }

    fn mustgetc(&mut self) -> Result<u8, String> {
        self.getc().ok_or_else(|| self.syntax("unexpected EOF"))
    }

    fn space(&mut self) {
        while let Some(c) = self.getc() {
            if !matches!(c, b' ' | b'\r' | b'\n' | b'\t') {
                self.ungetc(c);
                return;
            }
        }
    }

    /// Go's `readName`: `Ok(None)` when no name starts here.
    fn read_name(&mut self) -> Result<Option<Vec<u8>>, String> {
        let c = self.mustgetc()?;
        if c < 0x80 && !is_name_byte(c) {
            self.ungetc(c);
            return Ok(None);
        }
        let mut out = vec![c];
        loop {
            let c = self.mustgetc()?;
            if c < 0x80 && !is_name_byte(c) {
                self.ungetc(c);
                return Ok(Some(out));
            }
            out.push(c);
        }
    }

    /// Go's `name`.
    fn name(&mut self) -> Result<Option<String>, String> {
        let Some(b) = self.read_name()? else {
            return Ok(None);
        };
        if !is_name(&b) {
            return Err(self.syntax(&format!(
                "invalid XML name: {}",
                String::from_utf8_lossy(&b)
            )));
        }
        Ok(Some(String::from_utf8(b).expect("is_name checked UTF-8")))
    }

    /// Go's `nsname`.
    fn nsname(&mut self) -> Result<Option<Name>, String> {
        let Some(s) = self.name()? else {
            return Ok(None);
        };
        if s.matches(':').count() > 1 {
            return Ok(Some(Name {
                space: String::new(),
                local: s,
            }));
        }
        Ok(Some(match s.split_once(':') {
            Some((sp, l)) if !sp.is_empty() && !l.is_empty() => Name {
                space: sp.to_owned(),
                local: l.to_owned(),
            },
            _ => Name {
                space: String::new(),
                local: s,
            },
        }))
    }

    /// Go's `text`: character data up to `<` (`quote` `None`), up to the quote (an
    /// attribute value), or up to `]]>` (`cdata`).
    fn text(&mut self, quote: Option<u8>, cdata: bool) -> Result<String, String> {
        let (mut b0, mut b1) = (0u8, 0u8);
        let mut buf: Vec<u8> = Vec::new();
        let mut trunc = 0;
        loop {
            let Some(b) = self.getc() else {
                if cdata {
                    return Err(self.syntax("unexpected EOF in CDATA section"));
                }
                break;
            };
            if b0 == b']' && b1 == b']' && b == b'>' {
                if cdata {
                    trunc = 2;
                    break;
                }
                return Err(self.syntax("unescaped ]]> not in CDATA section"));
            }
            if b == b'<' && !cdata {
                if quote.is_some() {
                    return Err(self.syntax("unescaped < inside quoted string"));
                }
                self.ungetc(b);
                break;
            }
            if quote == Some(b) {
                break;
            }
            if b == b'&' && !cdata {
                self.entity(&mut buf)?;
                (b0, b1) = (0, 0);
                continue;
            }
            if b == b'\r' {
                buf.push(b'\n');
            } else if b1 == b'\r' && b == b'\n' {
                // \r\n: the \n is already written.
            } else {
                buf.push(b);
            }
            (b0, b1) = (b1, b);
        }
        buf.truncate(buf.len() - trunc);
        let s = String::from_utf8(buf).map_err(|_| self.syntax("invalid UTF-8"))?;
        if let Some(r) = s.chars().find(|r| !in_char_range(*r)) {
            return Err(self.syntax(&format!("illegal character code U+{:04X}", u32::from(r))));
        }
        Ok(s)
    }

    /// An entity after `&`: its text appended to `buf`, or Go's error.
    fn entity(&mut self, buf: &mut Vec<u8>) -> Result<(), String> {
        let mut ent = vec![b'&'];
        let mut text: Option<String> = None;
        let mut b = self.mustgetc()?;
        if b == b'#' {
            ent.push(b);
            b = self.mustgetc()?;
            let mut base = 10;
            if b == b'x' {
                base = 16;
                ent.push(b);
                b = self.mustgetc()?;
            }
            let start = ent.len();
            while b.is_ascii_digit() || base == 16 && b.is_ascii_hexdigit() {
                ent.push(b);
                b = self.mustgetc()?;
            }
            if b == b';' {
                let digits = std::str::from_utf8(&ent[start..]).expect("ASCII digits");
                if let Ok(n) = u64::from_str_radix(digits, base)
                    && n <= 0x10_FFFF
                {
                    let r = u32::try_from(n)
                        .ok()
                        .and_then(char::from_u32)
                        .unwrap_or('\u{fffd}');
                    text = Some(r.to_string());
                }
                ent.push(b';');
            } else {
                self.ungetc(b);
            }
        } else {
            self.ungetc(b);
            let name = self.read_name()?;
            b = self.mustgetc()?;
            if b == b';' {
                if let Some(name) = name {
                    if is_name(&name) {
                        text = match &name[..] {
                            b"lt" => Some("<"),
                            b"gt" => Some(">"),
                            b"amp" => Some("&"),
                            b"apos" => Some("'"),
                            b"quot" => Some("\""),
                            _ => None,
                        }
                        .map(str::to_owned);
                    }
                    ent.extend_from_slice(&name);
                }
                ent.push(b';');
            } else {
                self.ungetc(b);
                if let Some(name) = name {
                    ent.extend_from_slice(&name);
                }
            }
        }
        if let Some(t) = text {
            buf.extend_from_slice(t.as_bytes());
            return Ok(());
        }
        let mut ent = String::from_utf8_lossy(&ent).into_owned();
        if !ent.ends_with(';') {
            ent.push_str(" (no semicolon)");
        }
        Err(self.syntax(&format!("invalid character entity {ent}")))
    }

    /// Go's `rawToken`; `Ok(None)` at the end of the input.
    fn raw_token(&mut self) -> Result<Option<Raw>, String> {
        if let Some(name) = self.need_close.take() {
            return Ok(Some(Raw::End(name)));
        }
        let Some(b) = self.getc() else {
            return Ok(None);
        };
        if b != b'<' {
            self.ungetc(b);
            return self.text(None, false).map(|t| Some(Raw::Text(t)));
        }
        let b = self.mustgetc()?;
        match b {
            b'/' => {
                let Some(name) = self.nsname()? else {
                    return Err(self.syntax("expected element name after </"));
                };
                self.space();
                if self.mustgetc()? != b'>' {
                    return Err(self.syntax(&format!(
                        "invalid characters between </{} and >",
                        name.local
                    )));
                }
                Ok(Some(Raw::End(name)))
            }
            b'?' => self.proc_inst().map(|()| Some(Raw::Other)),
            b'!' => self.bang(),
            _ => {
                self.ungetc(b);
                self.start_element().map(Some)
            }
        }
    }

    fn proc_inst(&mut self) -> Result<(), String> {
        let Some(target) = self.name()? else {
            return Err(self.syntax("expected target name after <?"));
        };
        self.space();
        let mut data = Vec::new();
        let mut b0 = 0u8;
        loop {
            let b = self.mustgetc()?;
            data.push(b);
            if b0 == b'?' && b == b'>' {
                break;
            }
            b0 = b;
        }
        data.truncate(data.len() - 2);
        if target == "xml" {
            let content = String::from_utf8_lossy(&data);
            let ver = proc_inst("version", &content);
            if !ver.is_empty() && ver != "1.0" {
                return Err(format!(
                    "xml: unsupported version {ver:?}; only version 1.0 is supported"
                ));
            }
            let enc = proc_inst("encoding", &content);
            if !enc.is_empty() && !enc.eq_ignore_ascii_case("utf-8") {
                return Err(format!(
                    "xml: encoding {enc:?} declared but Decoder.CharsetReader is nil"
                ));
            }
        }
        Ok(())
    }

    /// After `<!`: a comment, a CDATA section or a directive.
    fn bang(&mut self) -> Result<Option<Raw>, String> {
        let b = self.mustgetc()?;
        match b {
            b'-' => {
                if self.mustgetc()? != b'-' {
                    return Err(self.syntax("invalid sequence <!- not part of <!--"));
                }
                let (mut b0, mut b1) = (0u8, 0u8);
                loop {
                    let b = self.mustgetc()?;
                    if b0 == b'-' && b1 == b'-' {
                        if b != b'>' {
                            return Err(
                                self.syntax(r#"invalid sequence "--" not allowed in comments"#)
                            );
                        }
                        return Ok(Some(Raw::Other));
                    }
                    (b0, b1) = (b1, b);
                }
            }
            b'[' => {
                for want in b"CDATA[" {
                    if self.mustgetc()? != *want {
                        return Err(self.syntax("invalid <![ sequence"));
                    }
                }
                self.text(None, true).map(|t| Some(Raw::Text(t)))
            }
            _ => {
                self.directive()?;
                Ok(Some(Raw::Other))
            }
        }
    }

    /// A directive (`<!DOCTYPE ...>`): up to its `>`, quoted text and nested `<...>` and
    /// comments skipped.
    fn directive(&mut self) -> Result<(), String> {
        let mut quote = 0u8;
        let mut depth = 0usize;
        let mut b = self.mustgetc()?;
        loop {
            if quote == 0 && b == b'>' && depth == 0 {
                return Ok(());
            }
            let mut next = None;
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'\'' || b == b'"' {
                quote = b;
            } else if b == b'>' {
                depth -= 1;
            } else if b == b'<' {
                let mut matched = 0;
                for want in b"!--" {
                    let c = self.mustgetc()?;
                    if c != *want {
                        next = Some(c);
                        break;
                    }
                    matched += 1;
                }
                if matched < 3 {
                    depth += 1;
                } else {
                    let (mut b0, mut b1) = (0u8, 0u8);
                    loop {
                        let c = self.mustgetc()?;
                        if b0 == b'-' && b1 == b'-' && c == b'>' {
                            break;
                        }
                        (b0, b1) = (b1, c);
                    }
                }
            }
            b = match next {
                Some(c) => c,
                None => self.mustgetc()?,
            };
        }
    }

    fn start_element(&mut self) -> Result<Raw, String> {
        let Some(name) = self.nsname()? else {
            return Err(self.syntax("expected element name after <"));
        };
        let mut attrs = Vec::new();
        loop {
            self.space();
            let b = self.mustgetc()?;
            if b == b'/' {
                if self.mustgetc()? != b'>' {
                    return Err(self.syntax("expected /> in element"));
                }
                self.need_close = Some(name.clone());
                break;
            }
            if b == b'>' {
                break;
            }
            self.ungetc(b);
            let Some(a) = self.nsname()? else {
                return Err(self.syntax("expected attribute name in element"));
            };
            self.space();
            if self.mustgetc()? != b'=' {
                return Err(self.syntax("attribute name without = in element"));
            }
            self.space();
            let q = self.mustgetc()?;
            if q != b'"' && q != b'\'' {
                return Err(self.syntax("unquoted or missing attribute value in element"));
            }
            let v = self.text(Some(q), false)?;
            attrs.push((a, v));
        }
        Ok(Raw::Start(name, attrs))
    }

    /// Go's `translate` for an element name.
    fn translate(&self, n: &Name) -> String {
        if n.space == "xmlns" {
            return n.space.clone();
        }
        if n.space == "xml" {
            return XML_URL.to_owned();
        }
        if n.space.is_empty() && n.local == "xmlns" {
            return String::new();
        }
        self.ns
            .get(&n.space)
            .cloned()
            .unwrap_or_else(|| n.space.clone())
    }

    /// Go's `Token`: namespaces applied, end tags checked; `Ok(None)` at the end of the
    /// input outside any element.
    fn token(&mut self) -> Result<Option<Token>, String> {
        let Some(raw) = self.raw_token()? else {
            if self.stack.is_empty() {
                return Ok(None);
            }
            return Err(self.syntax("unexpected EOF"));
        };
        Ok(Some(match raw {
            Raw::Start(name, attrs) => {
                let mut saved = Vec::new();
                for (a, v) in attrs {
                    let prefix = if a.space == "xmlns" {
                        a.local
                    } else if a.space.is_empty() && a.local == "xmlns" {
                        String::new()
                    } else {
                        continue;
                    };
                    let old = self.ns.insert(prefix.clone(), v);
                    saved.push((prefix, old));
                }
                let space = self.translate(&name);
                let local = name.local.clone();
                self.stack.push(Open { name, saved });
                Token::Start(space, local)
            }
            Raw::End(name) => {
                let Some(open) = self.stack.pop() else {
                    return Err(self.syntax(&format!("unexpected end element </{}>", name.local)));
                };
                if open.name.local != name.local {
                    return Err(self.syntax(&format!(
                        "element <{}> closed by </{}>",
                        open.name.local, name.local
                    )));
                }
                if open.name.space != name.space {
                    let ns = if name.space.is_empty() {
                        r#""""#
                    } else {
                        &name.space
                    };
                    return Err(self.syntax(&format!(
                        "element <{}> in space {} closed by </{}> in space {ns}",
                        open.name.local, open.name.space, name.local
                    )));
                }
                for (prefix, old) in open.saved.into_iter().rev() {
                    match old {
                        Some(v) => self.ns.insert(prefix, v),
                        None => self.ns.remove(&prefix),
                    };
                }
                Token::End
            }
            Raw::Text(t) => Token::Text(t),
            Raw::Other => Token::Other,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_root_only() {
        let el = decode_root(b"<?xml version=\"1.0\"?><!DOCTYPE r [<!ENTITY x \"y\">]><r xmlns:p=\"u\"><p:a>1<b>x</b>2</p:a><a/></r>junk<<").expect("decode");
        assert_eq!(el.local, "r");
        assert_eq!(el.children[0].space, "u");
        assert_eq!(el.children[0].text, "12");
        assert_eq!(el.field("a", None), "");
        assert_eq!(el.field("a", Some("u")), "12");
    }

    #[test]
    fn go_errors() {
        for (body, want) in [
            (&b""[..], "EOF"),
            (b"{}", "EOF"),
            (b"x <", "XML syntax error on line 1: unexpected EOF"),
            (
                b"<a>\n<b></c>",
                "XML syntax error on line 2: element <b> closed by </c>",
            ),
            (
                b"<a>&nbsp;</a>",
                "XML syntax error on line 1: invalid character entity &nbsp;",
            ),
            (
                b"<a>& b</a>",
                "XML syntax error on line 1: invalid character entity & (no semicolon)",
            ),
            (b"<a>\xff</a>", "XML syntax error on line 1: invalid UTF-8"),
            (
                b"<?xml version=\"1.0\" encoding=\"latin1\"?><a/>",
                "xml: encoding \"latin1\" declared but Decoder.CharsetReader is nil",
            ),
        ] {
            assert_eq!(decode_root(body).err().as_deref(), Some(want), "{body:?}");
        }
    }

    fn nested(n: usize) -> Vec<u8> {
        format!("<rss>{}{}</rss>", "<a>".repeat(n), "</a>".repeat(n)).into_bytes()
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_crash() {
        // A spawned thread has the default 2 MiB stack, as a runtime worker would.
        std::thread::spawn(|| {
            assert_eq!(
                decode_root(&nested(200_000)).err().as_deref(),
                Some("exceeded max depth")
            );
            let el = decode_root(&nested(MAX_DEPTH - 1)).expect("just under the limit");
            assert_eq!(el.local, "rss");
            drop(el);
        })
        .join()
        .expect("no stack overflow");
    }
}
