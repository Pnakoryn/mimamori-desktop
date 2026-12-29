//! Bracket classification: what a bracketed group holds.

use super::keywords::{Kw, is_bracket_resolution, keyword, type_keyword};
use super::numbers::{is_year_range, leading_digits, parse_episodes, scan_version, year_of};
use super::tokenize::{TokKind, Token, tokenize};

/// What a bracketed group holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BClass {
    /// Free text: an alternative title or a note.
    Text,
    /// `[]`
    Empty,
    /// `[7D35515E]`
    Checksum,
    /// `(2024)`
    Year,
    /// `(2013-2018)`
    YearRange,
    /// `[v2]`
    Version,
    /// `[1080]`
    Resolution,
    /// `(OVA)`, `(Movie)`, `[Movie Pack]`, `(OVA 2)`
    Type,
    /// `(01-12)`, `[156-176TV]`
    Episodes,
    /// Season/part/episode markers: `(Season 2)`, `(S1 Complete)`, `(EP: 12-23)`
    Meta,
    /// Release tags: `(1080p)`, `[HEVC x265 10bit]`, `(Batch)`
    Tech,
    /// Language codes: `[ENG]`, `(JPN)`
    Lang,
}

/// Classifies the inner text of a bracket. `is_marker(tokens, i)` reports a season, episode,
/// part, volume or version marker at token `i`; it is the parser's, which owns the word
/// helpers it needs.
pub(crate) fn classify_bracket(s: &str, is_marker: impl Fn(&[Token], usize) -> bool) -> BClass {
    if s.is_empty() {
        return BClass::Empty;
    }
    if is_checksum(s) {
        return BClass::Checksum;
    }
    if year_of(s) > 0 {
        return BClass::Year;
    }
    if is_year_range(s) {
        return BClass::YearRange;
    }
    if is_bracket_resolution(s) > 0 {
        return BClass::Resolution;
    }
    let (v, rest) = scan_version(s);
    if v > 0 && rest.is_empty() {
        return BClass::Version;
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let Some(first) = words.first() else {
        return BClass::Text;
    };
    if type_keyword(first).is_some() && words.len() <= 2 && !s.contains([',', '+']) {
        return BClass::Type;
    }
    if let Some((e, _)) = parse_episodes(s, true)
        && episode_tail(s)
        && (e.last > e.first || leading_digits(s) == s.len())
    {
        return BClass::Episodes; // "(01-12)", "[156-176TV]", and a lone "[29]" in all-bracket names
    }
    let toks = tokenize(s);
    if toks.first().is_some_and(|t| t.kind == TokKind::Word) && is_marker(&toks, 0) {
        return BClass::Meta;
    }
    if is_tech_item(s.split(',').next().unwrap_or("")) {
        return BClass::Tech;
    }
    if words.iter().all(|w| keyword(w) == Kw::Lang) {
        return BClass::Lang;
    }
    BClass::Text
}

/// Accepts what may follow a bracketed range: nothing, or Chinese-style `TV` tags
/// (`156-176TV`, `01-12TV全集+SP`).
fn episode_tail(s: &str) -> bool {
    match s.find(|r: char| !r.is_ascii_digit() && !"-~–—～vV".contains(r)) {
        None => true,
        Some(i) => s[i..].starts_with("TV"),
    }
}

fn is_checksum(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Reports whether a phrase is release tags: at least half of its words are technical
/// keywords (`CR WEB-DL 1080p x264`, `Dual Audio`, `Fixed Audio`). Language codes count for
/// neither side (`R2JP DVD-Remux ENG`).
pub(crate) fn is_tech_item(s: &str) -> bool {
    let (mut n, mut total) = (0, 0);
    let mut any = false;
    for w in s.split([' ', '+', '/']).filter(|w| !w.is_empty()) {
        any = true;
        match keyword(w) {
            Kw::None => total += 1,
            Kw::Lang => {}
            _ => {
                n += 1;
                total += 1;
            }
        }
    }
    any && n > 0 && 2 * n >= total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify(s: &str) -> BClass {
        // Stub marker check: season/episode words only, enough for these inputs.
        classify_bracket(s, |toks, i| {
            matches!(
                toks[i].text.to_lowercase().as_str(),
                "season" | "s1" | "ep:" | "第2期"
            )
        })
    }

    #[test]
    fn classes() {
        for (s, want) in [
            ("", BClass::Empty),
            ("7D35515E", BClass::Checksum),
            ("2024", BClass::Year),
            ("2013-2018", BClass::YearRange),
            ("v2", BClass::Version),
            ("1080", BClass::Resolution),
            ("OVA", BClass::Type),
            ("Movie Pack", BClass::Type),
            ("01-12", BClass::Episodes),
            ("156-176TV", BClass::Episodes),
            ("29", BClass::Episodes),
            ("Season 2", BClass::Meta),
            ("1080p", BClass::Tech),
            ("HEVC x265 10bit", BClass::Tech),
            ("Batch", BClass::Tech),
            ("ENG", BClass::Lang),
            ("Kaiju No. 8", BClass::Text),
        ] {
            assert_eq!(classify(s), want, "{s:?}");
        }
    }

    #[test]
    fn non_ascii() {
        assert_eq!(classify("第2期"), BClass::Meta);
        assert_eq!(classify("ä"), BClass::Text);
        assert_eq!(classify("äääää"), BClass::Text);
        assert_eq!(classify("01-12ä"), BClass::Text);
        assert_eq!(classify("\u{3000}"), BClass::Text);
    }
}
