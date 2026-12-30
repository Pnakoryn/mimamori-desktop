//! Fuzzy matching for the finder: every word of the query has to appear in the text with its
//! letters in order, and better placed letters score higher.

use crate::recognition::{Level, normalize};

/// A letter at the start of a word.
const WORD_START: i32 = 10;
/// A letter right after the one matched before it. High enough that a whole word beats the
/// first letters of several.
const NEXT: i32 = 8;
/// A whole word of the text: "play" is rather "Play episode 1" than "Player".
const WHOLE: i32 = 2;

/// A text to search, prepared once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// As written, without case and punctuation.
    plain: Vec<char>,
    /// As recognition compares titles, so that "2nd season", "S2" and "II" are the same.
    normal: Vec<char>,
}

impl Key {
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self {
            plain: plain(text),
            normal: normalize(text, Level::Trigrams).chars().collect(),
        }
    }

    /// How well `query` matches; higher is better, `None` is no match. An empty query matches
    /// nothing.
    #[must_use]
    pub fn score(&self, query: &Key) -> Option<i32> {
        // Both forms: while "season 2" is being typed only the plain one matches.
        words(&query.plain, &self.plain).max(words(&query.normal, &self.normal))
    }
}

fn plain(text: &str) -> Vec<char> {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect()
}

/// The sum over the words of `query`; `None` when one is missing.
fn words(query: &[char], text: &[char]) -> Option<i32> {
    let mut sum = None;
    for w in query.split(|c| *c == ' ').filter(|w| !w.is_empty()) {
        sum = Some(sum.unwrap_or(0) + word(w, text)?);
    }
    sum
}

/// The best way to find the letters of `word` in `text` in order. Every letter skipped between
/// two of them costs a point, and a match that is worth nothing is none: a few letters scattered
/// over a long title are chance.
fn word(word: &[char], text: &[char]) -> Option<i32> {
    // The best score of the letters so far, by the place of the last one.
    let mut last: Vec<Option<i32>> = Vec::new();
    for (i, letter) in word.iter().enumerate() {
        let mut now = vec![None; text.len()];
        // The best score that ends before the letter in front, less what was skipped since.
        let mut skipped: Option<i32> = None;
        for (j, c) in text.iter().enumerate() {
            let before = j
                .checked_sub(1)
                .and_then(|k| last.get(k).copied().flatten());
            if c == letter {
                let from = if i == 0 {
                    Some(0)
                } else {
                    before.map(|b| b + NEXT).max(skipped)
                };
                let start = j == 0 || text[j - 1] == ' ';
                now[j] = from.map(|f| f + 1 + if start { WORD_START } else { 0 });
            }
            skipped = skipped.max(before).map(|s| s - 1);
        }
        last = now;
    }
    let whole = text.split(|c| *c == ' ').any(|t| t == word);
    let best = last.into_iter().flatten().max().filter(|s| *s > 0)?;
    Some(best + if whole { WHOLE } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(query: &str, text: &str) -> Option<i32> {
        Key::new(text).score(&Key::new(query))
    }

    #[test]
    fn letters_match_in_order() {
        for (query, text) in [
            ("frie", "Sousou no Frieren"),
            ("FRIEREN", "Sousou no Frieren"),
            ("aot", "Attack on Titan"),
            ("snk", "Shingeki no Kyojin"),
            ("titan attack", "Attack on Titan"),
            ("kaguya", "Kaguya-sama wa Kokurasetai"),
            ("葬送", "葬送のフリーレン"),
        ] {
            assert!(score(query, text).is_some(), "{query} in {text}");
        }
        for (query, text) in [
            ("nerierf", "Sousou no Frieren"),
            ("frieren titan", "Sousou no Frieren"),
            ("", "Sousou no Frieren"),
            (" ", "Sousou no Frieren"),
            ("frieren", ""),
        ] {
            assert_eq!(score(query, text), None, "{query} in {text}");
        }
    }

    #[test]
    fn a_season_is_found_however_it_is_written() {
        for query in ["oshi s2", "oshi season 2", "oshi 2nd season", "oshi ii"] {
            assert!(score(query, "Oshi no Ko 2nd Season").is_some(), "{query}");
        }
        // And while it is being typed.
        assert!(score("oshi 2nd sea", "Oshi no Ko 2nd Season").is_some());
    }

    #[test]
    fn the_better_match_scores_higher() {
        for (query, better, worse) in [
            ("one", "One Piece", "Boku wa Tomodachi ga Sukunai Next"),
            ("search", "Search", "Seasons are changing"),
            ("ko", "Oshi no Ko", "Sakamoto Days"),
            ("down", "Downloads", "Dorohedoro own"),
            ("play", "Play episode 1", "Player"),
            ("play e", "Play episode 1", "Player Extra arguments"),
        ] {
            assert!(score(query, better) > score(query, worse), "{query}");
        }
    }

    #[test]
    fn letters_scattered_over_a_long_title_are_no_match() {
        let long = "Tensei Shitara Slime Datta Ken: Guren no Kizuna-hen, the Movie Special Edition";
        assert_eq!(score("rlkvc", long), None);
    }
}
