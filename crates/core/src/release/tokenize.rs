//! The tokenizer: splits a name into top-level brackets and free-text words.

use super::numbers::parse_se;

/// What a token is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TokKind {
    /// Free-text word, punctuation attached (`Re:Zero`, `Maou-sama!!`).
    Word,
    /// Stand-alone separator: `- – — ~ | / +`.
    Sep,
    /// A bracketed group; the text is the inner content.
    Bracket,
}

/// A token of a release name.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Token {
    pub(crate) kind: TokKind,
    pub(crate) text: String,
    /// Opening bracket char, for [`TokKind::Bracket`]; `'\0'` otherwise.
    pub(crate) open: char,
}

impl Token {
    fn new(kind: TokKind, text: &str) -> Self {
        Token {
            kind,
            text: text.to_owned(),
            open: '\0',
        }
    }

    /// Reports a stand-alone separator equal to `s`.
    pub(crate) fn is_sep(&self, s: &str) -> bool {
        self.kind == TokKind::Sep && self.text == s
    }

    /// Reports a stand-alone dash (`-`, `–`, `—`).
    pub(crate) fn is_dash(&self) -> bool {
        self.kind == TokKind::Sep && matches!(self.text.as_str(), "-" | "–" | "—")
    }

    /// Reports a stand-alone tilde (`~`, `～`).
    pub(crate) fn is_tilde(&self) -> bool {
        self.kind == TokKind::Sep && matches!(self.text.as_str(), "~" | "～")
    }
}

/// Maps opening brackets to their closing char.
pub(crate) fn closer(r: char) -> Option<char> {
    match r {
        '[' => Some(']'),
        '(' => Some(')'),
        '{' => Some('}'),
        '【' => Some('】'),
        '（' => Some('）'),
        _ => None,
    }
}

/// Reports a closing bracket char.
pub(crate) fn is_closer(r: char) -> bool {
    matches!(r, ']' | ')' | '}' | '】' | '）')
}

/// Splits `s` into top-level brackets and free-text words. Brackets nest; an unclosed
/// bracket runs to the end of the string. Inner text is kept verbatim and tokenized again
/// only where a rule needs it.
pub(crate) fn tokenize(s: &str) -> Vec<Token> {
    let mut toks = Vec::with_capacity(24);
    let mut start = 0; // start of the pending free-text run
    let mut i = 0;
    for (pos, r) in s.char_indices() {
        if pos < i {
            continue; // inside a bracket already consumed
        }
        let Some(c) = closer(r) else { continue };
        append_words(&mut toks, &s[start..pos]);
        let inner = pos + r.len_utf8();
        let (end, next) = match_bracket(s, inner, c);
        toks.push(Token {
            kind: TokKind::Bracket,
            text: s[inner..end].trim().to_owned(),
            open: r,
        });
        i = next;
        start = next;
    }
    append_words(&mut toks, &s[start..]);
    toks
}

/// Finds the closing char for a bracket whose content starts at `i`. Returns the end of the
/// content and the index after the closer.
fn match_bracket(s: &str, i: usize, want: char) -> (usize, usize) {
    let mut stack = vec![want];
    for (off, r) in s[i..].char_indices() {
        let j = i + off;
        if let Some(c) = closer(r) {
            stack.push(c);
        } else if is_closer(r) {
            if let Some(k) = stack.iter().rposition(|&c| c == r) {
                stack.truncate(k);
            }
            if stack.is_empty() {
                return (j, j + r.len_utf8());
            }
        }
    }
    (s.len(), s.len())
}

fn is_sep_word(w: &str) -> bool {
    matches!(w, "-" | "–" | "—" | "~" | "～" | "|" | "/" | "+")
}

/// Splits a free-text run into words and stand-alone separators. A `+` glued between two
/// words (`S03+OVA`) is split off as a separator too.
fn append_words(toks: &mut Vec<Token>, s: &str) {
    for mut w in s.split_whitespace() {
        if is_sep_word(w) {
            toks.push(Token::new(TokKind::Sep, w));
            continue;
        }
        // "S02E01-Title", "S02E01-E02-Title": an SxxEyy marker (or range) with the episode
        // title glued on. Split at the last hyphen whose prefix parses.
        if parse_se(w).is_none() {
            let mut k = w.rfind('-');
            while let Some(kk) = k {
                if kk == 0 {
                    break;
                }
                if kk != w.len() - 1 && parse_se(&w[..kk]).is_some() {
                    toks.push(Token::new(TokKind::Word, &w[..kk]));
                    toks.push(Token::new(TokKind::Sep, "-"));
                    w = &w[kk + 1..];
                    break;
                }
                k = w[..kk].rfind('-');
            }
        }
        while !w.is_empty() {
            match w.find('+') {
                Some(k) if k > 0 && k != w.len() - 1 => {
                    toks.push(Token::new(TokKind::Word, &w[..k]));
                    toks.push(Token::new(TokKind::Sep, "+"));
                    w = &w[k + 1..];
                }
                _ => {
                    toks.push(Token::new(TokKind::Word, w));
                    break;
                }
            }
        }
    }
}

/// Turns `.` and `_` into spaces in words that use them as word separators
/// (`Bocchi.the.Rock.S01`, `[tribute]_mcdull_movie`), leaving single dots (`Aldnoah.Zero`,
/// `Dr.`), decimals (`2.0`, `12.5`) and codecs (`H.264`) alone.
pub(crate) fn normalize_separators(s: &str) -> String {
    let mut changed = false;
    let fields: Vec<String> = s
        .split_whitespace()
        .map(|f| {
            let mut f = f.to_owned();
            if f.matches('_').count() >= 2 {
                f = f.replace('_', " ");
                changed = true;
            }
            if separating_dots(&f) >= 2 {
                f = f
                    .char_indices()
                    .map(|(j, c)| {
                        if c == '.' && is_separating_dot(f.as_bytes(), j) {
                            ' '
                        } else {
                            c
                        }
                    })
                    .collect();
                changed = true;
            }
            f
        })
        .collect();
    if changed {
        fields.join(" ")
    } else {
        s.to_owned()
    }
}

fn separating_dots(f: &str) -> usize {
    f.bytes()
        .enumerate()
        .filter(|&(j, c)| c == b'.' && is_separating_dot(f.as_bytes(), j))
        .count()
}

/// Reports whether the dot at `f[j]` separates words rather than being part of a decimal
/// (`2.0`, `12.5`) or a codec name (`H.264`, `x.265`).
fn is_separating_dot(f: &[u8], j: usize) -> bool {
    if j == 0 || j == f.len() - 1 {
        return true;
    }
    if f[j - 1].is_ascii_digit()
        && f[j + 1].is_ascii_digit()
        && (j + 2 == f.len() || !f[j + 2].is_ascii_alphanumeric())
    {
        return false;
    }
    let codec = j + 3 < f.len()
        && f[j + 1] == b'2'
        && f[j + 2] == b'6'
        && (f[j + 3] == b'4' || f[j + 3] == b'5');
    let prev = f[j - 1] | 0x20;
    !(codec && (prev == b'h' || prev == b'x') && (j == 1 || !f[j - 2].is_ascii_alphanumeric()))
}

/// Replaces every Unicode space with an ASCII space and trims the result.
pub(crate) fn clean_space(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Strips punctuation that hangs off a word (`S3,` `4:` `~Second` `Season~` `-EPISODE`) so it
/// can be compared against keyword tables.
pub(crate) fn core(w: &str) -> &str {
    w.trim_matches(|r| {
        matches!(
            r,
            ',' | ';'
                | ':'
                | '!'
                | '?'
                | '.'
                | '~'
                | '～'
                | '-'
                | '"'
                | '\''
                | '`'
                | '*'
                | '('
                | ')'
                | '['
                | ']'
        )
    })
}

/// Reports whether `s` contains Han, Hiragana, Katakana or Hangul characters.
pub(crate) fn has_cjk(s: &str) -> bool {
    s.chars().any(|r| {
        matches!(u32::from(r),
            // Han: CJK Unified Ideographs (and extension A), compatibility ideographs,
            // the ideographic iteration/zero marks and the supplementary planes' ideographs.
            0x3005..=0x3007 | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
            // Hiragana
            | 0x3040..=0x309F
            // Katakana, phonetic extensions, halfwidth
            | 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D
            // Hangul: Jamo, compatibility Jamo, extended Jamo, syllables, halfwidth
            | 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xFFA0..=0xFFDC)
    })
}

/// Reports whether `s` contains an ASCII letter.
pub(crate) fn has_latin(s: &str) -> bool {
    s.bytes().any(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(t: &str) -> Token {
        Token::new(TokKind::Word, t)
    }
    fn sep(t: &str) -> Token {
        Token::new(TokKind::Sep, t)
    }
    fn bracket(t: &str, open: char) -> Token {
        Token {
            kind: TokKind::Bracket,
            text: t.to_owned(),
            open,
        }
    }

    #[test]
    fn tokenize_subsplease() {
        assert_eq!(
            tokenize("[SubsPlease] Sousou no Frieren S2 - 10 (1080p) [7D35515E].mkv"),
            vec![
                bracket("SubsPlease", '['),
                word("Sousou"),
                word("no"),
                word("Frieren"),
                word("S2"),
                sep("-"),
                word("10"),
                bracket("1080p", '('),
                bracket("7D35515E", '['),
                word(".mkv"),
            ]
        );
    }

    #[test]
    fn tokenize_nested_and_unclosed() {
        assert_eq!(
            tokenize("a [b (c) d] e"),
            vec![word("a"), bracket("b (c) d", '['), word("e")]
        );
        assert_eq!(
            tokenize("x [abc def"),
            vec![word("x"), bracket("abc def", '[')]
        );
        assert_eq!(tokenize(""), vec![]);
    }

    #[test]
    fn tokenize_glued_episode_title_and_plus() {
        assert_eq!(
            tokenize("S02E01-Title S03+OVA"),
            vec![
                word("S02E01"),
                sep("-"),
                word("Title"),
                word("S03"),
                sep("+"),
                word("OVA")
            ]
        );
        assert_eq!(tokenize("S01E01- x"), vec![word("S01E01-"), word("x")]);
        assert_eq!(tokenize("- + a"), vec![sep("-"), sep("+"), word("a")]);
    }

    #[test]
    fn tokenize_non_ascii() {
        assert_eq!(
            tokenize("【某字幕组】我独自升级 第2期 - ä（ü）"),
            vec![
                bracket("某字幕组", '【'),
                word("我独自升级"),
                word("第2期"),
                sep("-"),
                word("ä"),
                bracket("ü", '（'),
            ]
        );
        assert_eq!(tokenize("äS02E01-Ü"), vec![word("äS02E01-Ü")]);
    }

    #[test]
    fn token_predicates() {
        assert!(sep("–").is_dash());
        assert!(!sep("~").is_dash());
        assert!(sep("～").is_tilde());
        assert!(sep("|").is_sep("|"));
        assert!(!word("-").is_dash());
    }

    #[test]
    fn normalize() {
        assert_eq!(
            normalize_separators("Bocchi.the.Rock.S01"),
            "Bocchi the Rock S01"
        );
        assert_eq!(
            normalize_separators("[tribute]_mcdull_movie"),
            "[tribute] mcdull movie"
        );
        assert_eq!(
            normalize_separators("Aldnoah.Zero H.264 2.0"),
            "Aldnoah.Zero H.264 2.0"
        );
        assert_eq!(normalize_separators("Ä.ö.Ü.x"), "Ä ö Ü x");
        assert_eq!(normalize_separators("a  b"), "a  b");
    }

    #[test]
    fn spaces_and_core() {
        assert_eq!(clean_space("\u{3000}a\u{a0}b "), "a b");
        assert_eq!(clean_space("ä"), "ä");
        assert_eq!(core("~Second"), "Second");
        assert_eq!(core("S3,"), "S3");
        assert_eq!(core("ä:"), "ä");
    }

    #[test]
    fn scripts() {
        assert!(has_cjk("第2期"));
        assert!(has_cjk("ひらがな"));
        assert!(has_cjk("カタカナ"));
        assert!(has_cjk("한글"));
        assert!(!has_cjk("ä Ⅱ abc"));
        assert!(has_latin("第a"));
        assert!(!has_latin("ä第"));
    }
}
