//! Title normalisation: reduces a title to a canonical form so that spelling variants
//! ("Season 2", "2nd Season", "II", "S2") compare equal. The rules are derived from
//! mimamori's description, not from Taiga's source.

use std::collections::HashSet;
use std::fmt;
use std::sync::LazyLock;

use caseless::default_case_fold_str;
use regex::{Captures, Regex};
use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

/// How aggressively [`normalize`] reduces a title. Each level builds on the previous one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Applies Unicode, transliteration and word rules and collapses whitespace, but keeps
    /// punctuation. Meant for display-adjacent comparison.
    Minimal,
    /// Also turns punctuation into spaces (apostrophes are dropped), so that word boundaries
    /// survive. Meant as input to [`trigrams`].
    Trigrams,
    /// Removes all punctuation and whitespace. Used for exact index lookups.
    Lookup,
    /// [`Level::Lookup`] after also stripping trailing brackets and punctuation such as
    /// "(2019)", "[Uncensored]" or "!".
    Full,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Minimal => "minimal",
            Self::Trigrams => "trigrams",
            Self::Lookup => "lookup",
            Self::Full => "full",
        })
    }
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static pattern")
}

// Go's RE2 `\b`, `\d` and `\s` are ASCII-only, so they are spelled that way here.
static RE_THE_ANIMATION: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)the animation(?-u:\b)"));
static RE_THE: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)the(?-u:\b)"));
static RE_EPISODE: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)episode(?-u:\b)"));
static RE_TV: LazyLock<Regex> = LazyLock::new(|| re(r"\(tv\)"));
static RE_OAD_OAV: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)o(?:ad|av)(?-u:\b)"));
static RE_SPECIAL: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)specials?(?-u:\b)"));
static RE_ORDINAL_WORD: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?-u:\b)(?:first|second|third|fourth|fifth|sixth|seventh|eighth|ninth)(?-u:\b)")
});
static RE_ORD_SEASON: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?-u:\b)([0-9]+)(?:st|nd|rd|th)[ \t\n\f\r]+(?:season|series)(?-u:\b)"));
static RE_SEASON_N: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?-u:\b)(?:season|series)[ \t\n\f\r]*([0-9]+)(?-u:\b)"));
static RE_SN: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)s([0-9]+)(?-u:\b)"));
static RE_ROMAN: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?-u:\b)(?:ii|iii|iv|v|vi|vii|viii|ix|xi|xii|xiii)(?-u:\b)"));
static RE_TRAILING: LazyLock<Regex> = LazyLock::new(|| {
    re(r"[ \t\n\f\r]*(?:[(\[{【「『〈《][^)\]}】」』〉》]*[)\]}】」』〉》])[ \t\n\f\r]*$")
});
static RE_TRAILING_P: LazyLock<Regex> = LazyLock::new(|| re(r"[ \t\n\f\r\p{P}\p{S}]+$"));

const ORDINALS: &[(&str, &str)] = &[
    ("first", "1st"),
    ("second", "2nd"),
    ("third", "3rd"),
    ("fourth", "4th"),
    ("fifth", "5th"),
    ("sixth", "6th"),
    ("seventh", "7th"),
    ("eighth", "8th"),
    ("ninth", "9th"),
];
const ROMANS: &[(&str, &str)] = &[
    ("ii", "2"),
    ("iii", "3"),
    ("iv", "4"),
    ("v", "5"),
    ("vi", "6"),
    ("vii", "7"),
    ("viii", "8"),
    ("ix", "9"),
    ("xi", "11"),
    ("xii", "12"),
    ("xiii", "13"),
];
const TRANSLIT: &[(&str, &str)] = &[
    ("ō", "ou"),
    ("Ō", "ou"),
    ("ū", "uu"),
    ("Ū", "uu"),
    ("@", "a"),
    ("×", "x"),
    ("꞉", ":"),
];
const APOSTROPHES: &[(&str, &str)] = &[("'", ""), ("’", ""), ("‘", ""), ("ʼ", ""), ("`", "")];

/// Go's `strings.Replacer` semantics: at each position the first pair (in table order) that
/// matches wins, and a replacement is never rescanned.
fn replace(s: &str, table: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    'outer: while let Some(c) = rest.chars().next() {
        for (old, new) in table {
            if let Some(tail) = rest.strip_prefix(old) {
                out.push_str(new);
                rest = tail;
                continue 'outer;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

fn lookup_word(table: &[(&str, &str)], word: &str) -> String {
    table
        .iter()
        .find(|(k, _)| *k == word)
        .map_or_else(|| word.to_owned(), |(_, v)| (*v).to_owned())
}

/// Reduces `title` to its canonical form at the given level.
#[must_use]
pub fn normalize(title: &str, level: Level) -> String {
    let mut s = apply_rules(title);
    if level == Level::Full {
        s = strip_trailing(&s);
    }
    match level {
        Level::Minimal => minimal_form(&s),
        Level::Trigrams => trigram_form(&s),
        Level::Lookup | Level::Full => lookup_form(&s),
    }
}

/// A title at every level, computed sharing the costly rule pass, which matters when the
/// title index is built or a release is identified.
#[derive(Debug, Clone, Default)]
pub(crate) struct Forms {
    pub(crate) minimal: String,
    pub(crate) trigrams: String,
    pub(crate) lookup: String,
    pub(crate) full: String,
}

/// All four forms of `title` from one rule pass; each equals [`normalize`] at its level.
pub(crate) fn forms(title: &str) -> Forms {
    let s = apply_rules(title);
    let lookup = lookup_form(&s);
    let t = strip_trailing(&s);
    let full = if t == s {
        lookup.clone()
    } else {
        lookup_form(&t)
    };
    Forms {
        minimal: minimal_form(&s),
        trigrams: trigram_form(&s),
        lookup,
        full,
    }
}

fn minimal_form(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Runs the Unicode, transliteration and word rules shared by every level. Each rule is
/// guarded by a cheap check for a literal its pattern cannot match without; the result is
/// the same as running every rule unconditionally.
fn apply_rules(title: &str) -> String {
    let mut s = fold_unicode(title).replace('&', " and ");
    if s.contains("the") {
        s = RE_THE_ANIMATION.replace_all(&s, " ").into_owned();
        s = RE_THE.replace_all(&s, " ").into_owned();
    }
    if s.contains("episode") {
        s = RE_EPISODE.replace_all(&s, " ").into_owned();
    }
    if s.contains("(tv)") {
        s = RE_TV.replace_all(&s, " ").into_owned();
    }
    if s.contains("oad") || s.contains("oav") {
        s = RE_OAD_OAV.replace_all(&s, "ova").into_owned();
    }
    if s.contains("special") {
        s = RE_SPECIAL.replace_all(&s, "sp").into_owned();
    }
    if ORDINALS.iter().any(|(w, _)| s.contains(w)) {
        s = RE_ORDINAL_WORD
            .replace_all(&s, |c: &Captures| lookup_word(ORDINALS, &c[0]))
            .into_owned();
    }
    if s.contains("season") || s.contains("series") {
        s = RE_ORD_SEASON.replace_all(&s, "${1}").into_owned();
        s = RE_SEASON_N.replace_all(&s, "${1}").into_owned();
    }
    if has_s_digit(&s) {
        s = RE_SN.replace_all(&s, "${1}").into_owned();
    }
    if s.contains(['i', 'v', 'x']) {
        s = RE_ROMAN
            .replace_all(&s, |c: &Captures| lookup_word(ROMANS, &c[0]))
            .into_owned();
    }
    s
}

/// Whether `s` has an "s" directly followed by a digit, which `RE_SN` needs.
fn has_s_digit(s: &str) -> bool {
    s.as_bytes()
        .windows(2)
        .any(|w| w[0] == b's' && w[1].is_ascii_digit())
}

fn trigram_form(s: &str) -> String {
    replace(s, APOSTROPHES)
        .split(is_separator)
        .filter(|f| !f.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The lookup form of a string that already went through the rule pass.
pub(crate) fn lookup_form(s: &str) -> String {
    replace(s, APOSTROPHES)
        .chars()
        .filter(|&c| !is_separator(c))
        .collect()
}

/// Applies NFKC, case folding, transliteration and mark stripping.
fn fold_unicode(s: &str) -> String {
    if s.is_ascii() {
        // NFKC, NFD and NFC leave ASCII unchanged, it has no marks, and its case folding
        // is lowercasing.
        return replace(&s.to_ascii_lowercase(), TRANSLIT);
    }
    let s: String = s.nfkc().collect();
    let s = replace(&default_case_fold_str(&s), TRANSLIT);
    s.nfd()
        // U+3099/U+309A are kana (han)dakuten: dropping them would merge か and が.
        .filter(|&c| {
            c.general_category() != GeneralCategory::NonspacingMark
                || c == '\u{3099}'
                || c == '\u{309a}'
        })
        .nfc()
        .collect()
}

/// Whether `c` is neither a letter, number nor mark: punctuation, a symbol or whitespace.
fn is_separator(c: char) -> bool {
    !matches!(
        c.general_category_group(),
        GeneralCategoryGroup::Letter | GeneralCategoryGroup::Number | GeneralCategoryGroup::Mark
    )
}

fn ends_in_separator(s: &str) -> bool {
    s.chars().next_back().is_some_and(|c| {
        c.is_whitespace()
            || matches!(
                c.general_category_group(),
                GeneralCategoryGroup::Punctuation | GeneralCategoryGroup::Symbol
            )
    })
}

/// Removes trailing bracket groups and punctuation. If that would leave nothing, `s` is
/// returned unchanged.
fn strip_trailing(s: &str) -> String {
    // Go's TrimSpace: Unicode whitespace.
    let mut t = s.trim().to_owned();
    // Both patterns end in a space, punctuation or symbol (closing brackets are
    // punctuation), so a title ending in anything else is done.
    while ends_in_separator(&t) {
        let mut u = RE_TRAILING.replace(&t, "").into_owned();
        if u == t {
            u = RE_TRAILING_P.replace(&t, "").into_owned();
        }
        if u == t {
            break;
        }
        t = u;
    }
    if t.chars().all(is_separator) {
        return s.to_owned();
    }
    t
}

/// The distinct char trigrams of `s` in order of first appearance. A non-empty string
/// shorter than three chars yields itself as its only gram. Pass a string normalised with
/// [`Level::Trigrams`].
#[must_use]
pub fn trigrams(s: &str) -> Vec<String> {
    let r: Vec<char> = s.chars().collect();
    if r.is_empty() {
        return Vec::new();
    }
    if r.len() < 3 {
        return vec![s.to_owned()];
    }
    let mut seen = HashSet::with_capacity(r.len());
    r.windows(3)
        .map(|w| w.iter().collect::<String>())
        .filter(|g| seen.insert(g.clone()))
        .collect()
}

/// The Dice coefficient of the trigram sets of `a` and `b`, in `[0, 1]`. Two empty strings
/// are not similar (0).
#[must_use]
#[allow(clippy::cast_precision_loss)] // gram counts are far below 2^52
pub fn trigram_similarity(a: &str, b: &str) -> f64 {
    let (ta, tb) = (trigrams(a), trigrams(b));
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let set: HashSet<&String> = ta.iter().collect();
    let common = tb.iter().filter(|g| set.contains(g)).count();
    2.0 * common as f64 / (ta.len() + tb.len()) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_equal_normalize_at_each_level() {
        for title in [
            "Bocchi the Rock! (TV)",
            "Title [Uncensored]!",
            "Mushoku Tensei II: Part 2",
            "Ōoku",
            "!!!",
            "",
            "進撃の巨人 Season 3",
        ] {
            let f = forms(title);
            assert_eq!(f.minimal, normalize(title, Level::Minimal), "{title}");
            assert_eq!(f.trigrams, normalize(title, Level::Trigrams), "{title}");
            assert_eq!(f.lookup, normalize(title, Level::Lookup), "{title}");
            assert_eq!(f.full, normalize(title, Level::Full), "{title}");
        }
    }

    #[test]
    fn replacer_is_leftmost_first_without_rescan() {
        assert_eq!(replace("aab", &[("a", "b"), ("b", "c")]), "bbc");
        assert_eq!(replace("ab", &[("ab", "x"), ("a", "y")]), "x");
        assert_eq!(replace("ab", &[("a", "y"), ("ab", "x")]), "yb");
    }
}
