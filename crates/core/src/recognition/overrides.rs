//! The user's manual corrections: pins and ignore patterns (mimamori `overrides.go`).

use std::collections::HashMap;

use regex::Regex;

use super::engine::Engine;
use super::identify::{Match, Method};
use super::normalize::forms;
use crate::release::{self, Episodes, Info};

/// What a [`Pin`]'s key is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinKind {
    /// The key is an info hash.
    InfoHash,
    /// The key is a title prefix.
    Prefix,
}

/// Forces releases to one series. For [`PinKind::InfoHash`] the key is the info hash; for
/// [`PinKind::Prefix`] it is a title prefix, compared after normalisation and on word
/// boundaries ("shingeki no kyojin" pins "Shingeki no Kyojin Season 2" too).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// What the key is.
    pub kind: PinKind,
    /// The info hash or title prefix.
    pub key: String,
    /// The series the release is pinned to.
    pub series_id: i64,
}

/// A case-insensitive regular expression for release names that must not be matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignore {
    /// 0 applies the pattern to every release, else to releases identified as that series.
    pub series_id: i64,
    /// The regular expression.
    pub pattern: String,
}

/// The user's manual corrections, applied on top of the fuzzy result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    /// Releases forced to a series.
    pub pins: Vec<Pin>,
    /// Release names that must not be matched.
    pub ignores: Vec<Ignore>,
}

/// Reports whether `p` is a usable ignore pattern.
///
/// # Errors
/// The reason the pattern does not compile.
pub fn validate_pattern(p: &str) -> Result<(), String> {
    compile_pattern(p).map(|_| ())
}

fn compile_pattern(pattern: &str) -> Result<Regex, String> {
    Regex::new(&format!("(?i){pattern}"))
        .map_err(|e| format!("invalid ignore pattern {pattern:?}: {e}"))
}

/// Lower-cases a hex info hash and rejects anything else.
///
/// # Errors
/// A message when `h` is not 40 or 64 hex digits.
pub fn normalize_info_hash(h: &str) -> Result<String, String> {
    let h = h.trim().to_lowercase();
    if (h.len() != 40 && h.len() != 64)
        || !h
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(format!("{h:?} is not a 40 or 64 character hex info hash"));
    }
    Ok(h)
}

/// Reduces a pin title prefix to its stored form.
///
/// # Errors
/// A message when `p` has no letters or digits to match on.
pub fn normalize_prefix(p: &str) -> Result<String, String> {
    let k = forms(p).trigrams;
    if k.is_empty() {
        return Err(format!("{p:?} has no letters or digits to match on"));
    }
    Ok(k)
}

/// The compiled, immutable form the engine reads.
#[derive(Debug, Clone)]
pub(super) struct Compiled {
    hashes: HashMap<String, i64>,
    /// Longest key first.
    prefixes: Vec<(String, i64)>,
    global: Vec<Regex>,
    per_series: HashMap<i64, Vec<Regex>>,
}

impl Compiled {
    pub(super) fn new(o: &Overrides) -> Compiled {
        let mut c = Compiled {
            hashes: HashMap::new(),
            prefixes: Vec::new(),
            global: Vec::new(),
            per_series: HashMap::new(),
        };
        for p in &o.pins {
            match p.kind {
                PinKind::InfoHash => {
                    c.hashes.insert(p.key.to_lowercase(), p.series_id);
                }
                PinKind::Prefix => {
                    let k = forms(&p.key).trigrams;
                    if !k.is_empty() {
                        c.prefixes.push((k, p.series_id));
                    }
                }
            }
        }
        c.prefixes.sort_by_key(|(k, _)| std::cmp::Reverse(k.len())); // stable
        for ig in &o.ignores {
            let Ok(re) = compile_pattern(&ig.pattern) else {
                continue; // validated on entry; a hand-edited row must not break identification
            };
            if ig.series_id == 0 {
                c.global.push(re);
            } else {
                c.per_series.entry(ig.series_id).or_default().push(re);
            }
        }
        c
    }
}

fn matches_any(res: &[Regex], name: &str) -> bool {
    res.iter().any(|re| re.is_match(name))
}

impl Engine {
    /// The match of a pin, `None` when the pinned series is not indexed.
    fn pinned(&self, id: i64, key: &str, eps: Option<Episodes>, how: &str) -> Option<Match> {
        if !self.series.contains_key(&id) {
            return None;
        }
        Some(Match {
            series_id: id,
            episodes: eps,
            confidence: 1.0,
            method: Method::Pin,
            title: key.to_owned(),
            identified: true,
            notes: vec![format!("pinned by {how}")],
            ..Match::default()
        })
    }

    /// The match of the prefix pin that covers the title, if any.
    pub(super) fn prefix_pinned(&self, info: &Info) -> Option<Match> {
        let c = self.ov.as_ref()?;
        if c.prefixes.is_empty() {
            return None;
        }
        let title = forms(&info.title).trigrams;
        for (key, id) in &c.prefixes {
            let covers = title == *key
                || title
                    .strip_prefix(key.as_str())
                    .is_some_and(|r| r.starts_with(' '));
            if covers && let Some(m) = self.pinned(*id, key, info.episodes, "title prefix") {
                return Some(m);
            }
        }
        None
    }

    /// Identifies a release by name and, when known, info hash, with the user's overrides
    /// applied: an info hash pin, a title prefix pin, then ignore patterns; only then the
    /// fuzzy pipeline. [`Engine::identify_name`] is this without an info hash.
    #[must_use]
    pub fn identify_release(&self, name: &str, info_hash: &str) -> Match {
        let info = release::parse(name);
        if let Some(c) = &self.ov
            && !info_hash.is_empty()
        {
            let h = info_hash.to_lowercase();
            if let Some(&id) = c.hashes.get(&h)
                && let Some(m) = self.pinned(id, &h, info.episodes, "info hash")
            {
                return m;
            }
        }
        if let Some(m) = self.prefix_pinned(&info) {
            return m;
        }
        if let Some(c) = &self.ov
            && matches_any(&c.global, name)
        {
            return Match {
                method: Method::Ignored,
                ignored: true,
                notes: vec!["matches an ignore pattern".to_owned()],
                ..Match::default()
            };
        }
        let m = self.identify_info(&info);
        if let Some(c) = &self.ov
            && m.series_id != 0
            && c.per_series
                .get(&m.series_id)
                .is_some_and(|res| matches_any(res, name))
        {
            return Match {
                series_id: m.series_id,
                method: Method::Ignored,
                ignored: true,
                notes: vec!["matches an ignore pattern of the series".to_owned()],
                ..Match::default()
            };
        }
        m
    }
}

#[cfg(test)]
#[allow(
    clippy::float_cmp, // episode numbers are compared exactly
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use crate::recognition::testutil::{corpus_engine, fixture_catalog};
    use crate::recognition::{Engine, Series, Title, TitleKind};

    fn fixture_engine() -> (Engine, Vec<Series>) {
        let (cat, _) = fixture_catalog();
        (corpus_engine(&cat), cat)
    }

    /// One of the declined misses of the golden corpus: `AniList` spells the title "Koi to Uso:
    /// Isshou no Koi/Koi no Kimochi", so the release only matches fuzzily.
    const ALIAS_MISS: &str = "[Techmod] Koi to Uso Isshou no Koi Ova (DVD 480p) [CC7DD6F5]";

    /// The engine side of `TestAliasMakesMissConfident`: an alias is a user title on the
    /// series, re-indexed with `upsert`. (Persisting it and the store checks of the
    /// `Editor` are service work.)
    #[test]
    fn alias_makes_miss_confident() {
        const WANT: i64 = 101_501;
        let (mut e, cat) = fixture_engine();
        let m = e.identify_name(ALIAS_MISS);
        assert!(
            !m.identified,
            "precondition: already identified as {} ({:.2})",
            m.series_id, m.confidence
        );
        let mut s = cat.iter().find(|s| s.id == WANT).expect("series").clone();
        s.titles.push(Title {
            text: "Koi to Uso Isshou no Koi".into(),
            kind: TitleKind::User,
        });
        e.upsert(&[s.clone()]);
        let m = e.identify_name(ALIAS_MISS);
        assert!(
            m.identified && m.series_id == WANT && m.confidence >= 0.95,
            "with alias: {m:?}"
        );
        s.titles.pop();
        e.upsert(&[s]);
        let m = e.identify_name(ALIAS_MISS);
        assert!(!m.identified, "alias removed but still identified: {m:?}");
    }

    #[test]
    fn pin_overrides_fuzzy_result() {
        let (mut e, _) = fixture_engine();
        // The engine reads this as 20920 (0.70, declined); the user knows it is 21660.
        let name = "[Kametsu] DanMachi - OVA 01 (BD 1080p) [ABCD1234]";
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let base = e.identify_release(name, hash);
        assert!(
            !(base.identified && base.series_id == 21660),
            "precondition: {base:?}"
        );

        let key = normalize_info_hash(&hash.to_uppercase()).expect("hash");
        assert_eq!(key, hash);
        let pin = Pin {
            kind: PinKind::InfoHash,
            key,
            series_id: 21660,
        };
        e.set_overrides(Overrides {
            pins: vec![pin],
            ignores: vec![],
        });
        let m = e.identify_release(name, hash);
        assert!(
            m.identified
                && m.series_id == 21660
                && (m.confidence - 1.0).abs() < f64::EPSILON
                && m.method == Method::Pin,
            "info hash pin: {m:?}"
        );
        assert!(
            m.episodes.is_some_and(|x| x.first == 1.0),
            "pin lost the parsed episode: {:?}",
            m.episodes
        );
        // A different torrent is not affected.
        let o = e.identify_release(name, "ffffffffffffffffffffffffffffffffffffffff");
        assert_ne!(
            o.method,
            Method::Pin,
            "pin leaked to another info hash: {o:?}"
        );
        e.set_overrides(Overrides::default());
        assert_ne!(
            e.identify_release(name, hash).method,
            Method::Pin,
            "pin removed but still applied"
        );

        // A title prefix pin overrides even a confident exact match, and only on word
        // boundaries.
        let key = normalize_prefix("DanMachi").expect("prefix");
        assert_eq!(key, "danmachi");
        e.set_overrides(Overrides {
            pins: vec![Pin {
                kind: PinKind::Prefix,
                key,
                series_id: 21660,
            }],
            ignores: vec![],
        });
        let m = e.identify_name(name);
        assert!(
            m.method == Method::Pin && m.series_id == 21660,
            "prefix pin: {m:?}"
        );
        let m = e.identify_name("[Group] DanMachiXYZ - 01");
        assert_ne!(
            m.method,
            Method::Pin,
            "prefix pin matched inside a word: {m:?}"
        );
        let m = e.identify_name("[Group] DanMachi: Sword Oratoria - 03");
        assert_eq!(
            m.method,
            Method::Pin,
            "prefix pin should cover longer titles: {m:?}"
        );
    }

    #[test]
    fn ignore_patterns() {
        let (mut e, _) = fixture_engine();
        let dub = "[Group] Steins;Gate (Dub) - 01 [1080p]";
        let sub = "[Group] Steins;Gate - 01 [1080p]";
        let sub0 = e.identify_name(sub);
        assert!(sub0.identified, "precondition: {sub0:?}");
        e.set_overrides(Overrides {
            pins: vec![],
            ignores: vec![Ignore {
                series_id: sub0.series_id,
                pattern: r"\bdub\b".into(),
            }],
        });
        let m = e.identify_name(dub);
        assert!(
            m.ignored && !m.identified && m.series_id == sub0.series_id,
            "per-series ignore: {m:?}"
        );
        let m = e.identify_name(sub);
        assert!(m.identified && !m.ignored, "sub release affected: {m:?}");
        e.set_overrides(Overrides {
            pins: vec![],
            ignores: vec![
                Ignore {
                    series_id: sub0.series_id,
                    pattern: r"\bdub\b".into(),
                },
                Ignore {
                    series_id: 0,
                    pattern: r"\[Group\]".into(),
                },
            ],
        });
        let m = e.identify_name(sub);
        assert!(m.ignored && m.series_id == 0, "global ignore: {m:?}");
        assert_eq!(m.method, Method::Ignored);
        e.set_overrides(Overrides::default());
        assert!(
            !e.identify_name(sub).ignored,
            "global ignore removed but applied"
        );
    }

    #[test]
    fn validation() {
        assert!(validate_pattern(r"\bdub\b").is_ok());
        assert!(validate_pattern("(").is_err(), "invalid pattern accepted");
        assert!(
            validate_pattern("(")
                .expect_err("err")
                .starts_with("invalid ignore pattern \"(\"")
        );
        assert!(
            normalize_prefix("!!!").is_err(),
            "prefix without letters accepted"
        );
        assert_eq!(
            normalize_prefix("Shingeki no Kyojin"),
            Ok("shingeki no kyojin".to_owned())
        );
        assert_eq!(
            normalize_info_hash(" 0123456789ABCDEF0123456789abcdef01234567 "),
            Ok("0123456789abcdef0123456789abcdef01234567".to_owned())
        );
        assert!(normalize_info_hash(&"a".repeat(64)).is_ok());
        let err = normalize_info_hash("xyz").expect_err("not hex");
        assert_eq!(err, "\"xyz\" is not a 40 or 64 character hex info hash");
        assert!(normalize_info_hash(&"g".repeat(40)).is_err());
    }

    #[test]
    fn pin_to_unindexed_series_is_ignored() {
        let (mut e, _) = fixture_engine();
        e.set_overrides(Overrides {
            pins: vec![Pin {
                kind: PinKind::Prefix,
                key: "Steins;Gate".into(),
                series_id: -5,
            }],
            ignores: vec![],
        });
        assert_ne!(
            e.identify_name("[Group] Steins;Gate - 01 [1080p]").method,
            Method::Pin
        );
    }
}
