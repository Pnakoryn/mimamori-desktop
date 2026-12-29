//! The texts to search a series by (`titles.go`).

use std::collections::BTreeSet;

use crate::recognition::{Level, Title, TitleKind, normalize};

/// Makes a title safe as nyaa search terms: quotes, brackets, `|` and `*` are operators there,
/// and so is a leading `-` (exclude) or `+`.
#[must_use]
pub fn search_text(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| {
            if matches!(c, '"' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '*') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let words: Vec<&str> = s
        .split_whitespace()
        .map(|w| w.trim_start_matches(['-', '+']))
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ")
}

/// Whether `s` has an ASCII letter or digit.
fn has_latin(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphanumeric())
}

/// The texts to search a series by, best first: the user's extra queries (as written), the
/// romaji and English titles, the user's aliases, then the shortest synonym. Titles without
/// Latin letters or digits are left out, and so are titles that normalise to one already listed.
#[must_use]
pub fn search_titles(
    title_romaji: &str,
    title_english: &str,
    queries: &[String],
    titles: &[Title],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |text: &str, clean: bool| {
        let mut text = text.trim().to_owned();
        if clean {
            text = search_text(&text);
        }
        let key = normalize(&text, Level::Lookup);
        if text.is_empty() || key.is_empty() || seen.contains(&key) || (clean && !has_latin(&text))
        {
            return;
        }
        seen.insert(key);
        out.push(text);
    };
    for q in queries {
        add(q, false);
    }
    add(title_romaji, true);
    add(title_english, true);
    let mut synonym = String::new();
    for t in titles {
        match t.kind {
            TitleKind::User => add(&t.text, true),
            TitleKind::Synonym => {
                let c = search_text(&t.text);
                if !has_latin(&c) || c.chars().count() < 3 {
                    continue;
                }
                let (cn, sn) = (c.chars().count(), synonym.chars().count());
                if synonym.is_empty() || cn < sn || (cn == sn && c < synonym) {
                    synonym = c;
                }
            }
            TitleKind::Main | TitleKind::Folder => {}
        }
    }
    add(&synonym, true);
    out
}
