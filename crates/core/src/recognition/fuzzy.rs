//! Fuzzy string similarity. Every measure works on chars (Go's runes) and returns a value in
//! `[0, 1]`, where 1 means equal.
#![allow(clippy::cast_precision_loss)] // string lengths are far below 2^52

use super::gomath::pow;
use super::normalize::trigram_similarity;

/// The Jaro similarity of `a` and `b` with the Winkler bonus for a common prefix of up to
/// four chars (scaling factor 0.1).
#[must_use]
pub fn jaro_winkler(a: &str, b: &str) -> f64 {
    let (ra, rb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let j = jaro(&ra, &rb);
    let p = common_prefix(&ra, &rb).min(4);
    j + p as f64 * 0.1 * (1.0 - j)
}

fn common_prefix(a: &[char], b: &[char]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn jaro(a: &[char], b: &[char]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let window = (a.len().max(b.len()) / 2).saturating_sub(1);
    let mut ma = vec![false; a.len()];
    let mut mb = vec![false; b.len()];
    let mut matches = 0usize;
    for (i, &r) in a.iter().enumerate() {
        let lo = i.saturating_sub(window);
        let hi = b.len().min(i + window + 1);
        for k in lo..hi {
            if !mb[k] && b[k] == r {
                ma[i] = true;
                mb[k] = true;
                matches += 1;
                break;
            }
        }
    }
    if matches == 0 {
        return 0.0;
    }
    let mut transpositions = 0usize;
    let mut k = 0;
    for i in 0..a.len() {
        if !ma[i] {
            continue;
        }
        while !mb[k] {
            k += 1;
        }
        if a[i] != b[k] {
            transpositions += 1;
        }
        k += 1;
    }
    let m = matches as f64;
    (m / a.len() as f64 + m / b.len() as f64 + (m - transpositions as f64 / 2.0) / m) / 3.0
}

/// `1 - edit distance / length of the longer string`.
#[must_use]
pub fn levenshtein_similarity(a: &str, b: &str) -> f64 {
    let (ra, rb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let n = ra.len().max(rb.len());
    if n == 0 {
        return 1.0;
    }
    1.0 - levenshtein(&ra, &rb) as f64 / n as f64
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let (a, b) = if a.len() < b.len() { (b, a) } else { (a, b) };
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut prev = row[0];
        row[0] = i;
        for k in 1..=b.len() {
            let cur = row[k];
            let cost = usize::from(a[i - 1] != b[k - 1]);
            row[k] = (row[k] + 1).min(row[k - 1] + 1).min(prev + cost);
            prev = cur;
        }
    }
    row[b.len()]
}

/// The prefix/substring/LCS measure. It averages three views of how much of the shorter
/// string the longer one contains: the common prefix and the longest common substring, both
/// relative to the shorter string, and the longest common subsequence relative to the longer
/// one (so that a short string inside a long one still loses something). It rewards "Title"
/// vs "Title: Subtitle" more than the edit distance does.
#[must_use]
pub fn overlap_score(a: &str, b: &str) -> f64 {
    let (ra, rb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if ra.is_empty() || rb.is_empty() {
        return if ra.len() == rb.len() { 1.0 } else { 0.0 };
    }
    let short = ra.len().min(rb.len()) as f64;
    let long = ra.len().max(rb.len()) as f64;
    let p = common_prefix(&ra, &rb) as f64;
    let (sub, seq) = common_runs(&ra, &rb);
    (p / short + sub as f64 / short + seq as f64 / long) / 3.0
}

/// The lengths of the longest common substring and the longest common subsequence of `a`
/// and `b` in one dynamic-programming pass.
fn common_runs(a: &[char], b: &[char]) -> (usize, usize) {
    let mut substring = 0;
    let mut sub_prev = vec![0usize; b.len() + 1];
    let mut sub_cur = vec![0usize; b.len() + 1];
    let mut seq_prev = vec![0usize; b.len() + 1];
    let mut seq_cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        for k in 1..=b.len() {
            if a[i - 1] == b[k - 1] {
                sub_cur[k] = sub_prev[k - 1] + 1;
                substring = substring.max(sub_cur[k]);
                seq_cur[k] = seq_prev[k - 1] + 1;
            } else {
                sub_cur[k] = 0;
                seq_cur[k] = seq_prev[k].max(seq_cur[k - 1]);
            }
        }
        std::mem::swap(&mut sub_prev, &mut sub_cur);
        std::mem::swap(&mut seq_prev, &mut seq_cur);
    }
    (substring, seq_prev[b.len()])
}

// Weights of the combined fuzzy score: each measure is raised to its exponent, then the
// weighted mean is taken.
const WEIGHT_JW: f64 = 1.0;
const WEIGHT_OVERLAP: f64 = 0.5;
const WEIGHT_LEV: f64 = 0.3;
const WEIGHT_TRIGRAM: f64 = 0.2;
const EXP_OVERLAP: f64 = 0.66;
const EXP_LEV: f64 = 0.8;
const EXP_TRIGRAM: f64 = 0.8;

/// Combines the fuzzy measures into one score in `[0, 1]`. `a` and `b` are lookup-level keys
/// (no whitespace); `at` and `bt` are the same titles at the trigram level.
#[must_use]
pub fn similarity(a: &str, b: &str, at: &str, bt: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    // Go's math.Pow, bit for bit: stored confidences must equal Go's.
    let s = WEIGHT_JW * jaro_winkler(a, b)
        + WEIGHT_OVERLAP * pow(overlap_score(a, b), EXP_OVERLAP)
        + WEIGHT_LEV * pow(levenshtein_similarity(a, b), EXP_LEV)
        + WEIGHT_TRIGRAM * pow(trigram_similarity(at, bt), EXP_TRIGRAM);
    s / (WEIGHT_JW + WEIGHT_OVERLAP + WEIGHT_LEV + WEIGHT_TRIGRAM)
}
