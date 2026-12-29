//! Title normalisation and similarity, ported from mimamori v0.1.0
//! (`reference/mimamori/internal/recognition`: `normalize.go`, `fuzzy.go` and their tests).
//! The case table is `testdata/shared/recognition/normalize.yaml`; `GO_NORMALIZE` and
//! `GO_SIMILARITY` are the Go code's own outputs, so the port must match it exactly.
#![allow(clippy::float_cmp, clippy::unreadable_literal)] // Go's printed values, as printed

use std::collections::HashSet;
use std::path::PathBuf;

use mimamori_core::recognition::{
    Level, jaro_winkler, levenshtein_similarity, normalize, overlap_score, similarity,
    trigram_similarity, trigrams,
};
use serde::Deserialize;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

fn shared(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/shared")
        .join(rel)
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-3
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseFile {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    #[serde(rename = "in")]
    input: String,
    level: String,
    want: String,
}

/// The level names of `normalize.yaml`. "unknown" is mimamori's out-of-range level, which
/// behaves like lookup; Rust's `Level` has no such value, so those cases run at `Lookup`.
fn level(name: &str) -> Option<Level> {
    match name {
        "minimal" => Some(Level::Minimal),
        "trigrams" => Some(Level::Trigrams),
        "lookup" | "unknown" => Some(Level::Lookup),
        "full" => Some(Level::Full),
        _ => None,
    }
}

#[test]
fn recognition_cases() {
    let path = shared("recognition/normalize.yaml");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let file: CaseFile =
        serde_yaml_ng::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(!file.cases.is_empty(), "no cases");
    let mut seen = HashSet::new();
    let mut failures = Vec::new();
    for c in &file.cases {
        let lv = level(&c.level)
            .unwrap_or_else(|| panic!("case {:?}: unknown level {:?}", c.name, c.level));
        assert!(
            !c.name.is_empty() && seen.insert(c.name.clone()),
            "case name {:?} is empty or duplicated",
            c.name
        );
        let got = normalize(&c.input, lv);
        if got != c.want {
            failures.push(format!(
                "{}: normalize({:?}, {lv}) = {got:?}, want {:?}",
                c.name, c.input, c.want
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Inputs chosen to catch a port that differs from Go: Go's `\b` is an ASCII word boundary
/// (so "進撃ii" ends in a roman numeral), full case folding ("ß" -> "ss"), NFKC (ligatures,
/// fullwidth, roman numeral signs), mark stripping that keeps the kana voicing marks, and
/// the trailing-bracket strip. Rows: input, minimal, trigrams, lookup, full.
const GO_NORMALIZE: &[(&str, &str, &str, &str, &str)] = &[
    ("進撃ii", "進撃2", "進撃2", "進撃2", "進撃2"),
    ("進撃 II", "進撃 2", "進撃 2", "進撃2", "進撃2"),
    (
        "Shingeki no Kyojin: The Final Season Part 2",
        "shingeki no kyojin: final season part 2",
        "shingeki no kyojin final season part 2",
        "shingekinokyojinfinalseasonpart2",
        "shingekinokyojinfinalseasonpart2",
    ),
    ("Straße", "strasse", "strasse", "strasse", "strasse"),
    ("ǅemal", "dzemal", "dzemal", "dzemal", "dzemal"),
    (
        "ﬁnal ﬂight",
        "final flight",
        "final flight",
        "finalflight",
        "finalflight",
    ),
    (
        "Ⅻ Kingdom",
        "12 kingdom",
        "12 kingdom",
        "12kingdom",
        "12kingdom",
    ),
    (
        "Kingdom Ⅱ",
        "kingdom 2",
        "kingdom 2",
        "kingdom2",
        "kingdom2",
    ),
    ("Ｓｅａｓｏｎ ２", "2", "2", "2", "2"),
    ("ÆON FLUX", "æon flux", "æon flux", "æonflux", "æonflux"),
    (
        "Pokémon XY&Z",
        "pokemon xy and z",
        "pokemon xy and z",
        "pokemonxyandz",
        "pokemonxyandz",
    ),
    (
        "Ōoku: The Inner Chambers",
        "ouoku: inner chambers",
        "ouoku inner chambers",
        "ouokuinnerchambers",
        "ouokuinnerchambers",
    ),
    (
        "The Idolm@ster Shiny Colors 2nd Season",
        "idolmaster shiny colors 2",
        "idolmaster shiny colors 2",
        "idolmastershinycolors2",
        "idolmastershinycolors2",
    ),
    (
        "Love Live! Superstar!! 3rd Season",
        "love live! superstar!! 3",
        "love live superstar 3",
        "lovelivesuperstar3",
        "lovelivesuperstar3",
    ),
    (
        "Spy×Family Season 2",
        "spyxfamily 2",
        "spyxfamily 2",
        "spyxfamily2",
        "spyxfamily2",
    ),
    (
        "Mushoku Tensei II: Isekai Ittara Honki Dasu Part 2",
        "mushoku tensei 2: isekai ittara honki dasu part 2",
        "mushoku tensei 2 isekai ittara honki dasu part 2",
        "mushokutensei2isekaiittarahonkidasupart2",
        "mushokutensei2isekaiittarahonkidasupart2",
    ),
    (
        "Kaguya-sama wa Kokurasetai? Tensai-tachi no Renai Zunousen",
        "kaguya-sama wa kokurasetai? tensai-tachi no renai zunousen",
        "kaguya sama wa kokurasetai tensai tachi no renai zunousen",
        "kaguyasamawakokurasetaitensaitachinorenaizunousen",
        "kaguyasamawakokurasetaitensaitachinorenaizunousen",
    ),
    (
        "Bocchi the Rock! (TV)",
        "bocchi rock!",
        "bocchi rock",
        "bocchirock",
        "bocchirock",
    ),
    ("Gintama'", "gintama'", "gintama", "gintama", "gintama"),
    ("Gintama°", "gintama°", "gintama", "gintama", "gintama"),
    (
        "Steins;Gate 0",
        "steins;gate 0",
        "steins gate 0",
        "steinsgate0",
        "steinsgate0",
    ),
    (
        "86 -Eighty Six- Part 2",
        "86 -eighty six- part 2",
        "86 eighty six part 2",
        "86eightysixpart2",
        "86eightysixpart2",
    ),
    (
        "Dr. Stone: New World",
        "dr. stone: new world",
        "dr stone new world",
        "drstonenewworld",
        "drstonenewworld",
    ),
    (
        "Monogatari Series: Second Season",
        "monogatari series: 2",
        "monogatari series 2",
        "monogatariseries2",
        "monogatariseries2",
    ),
    (
        "Re:Zero kara Hajimeru Isekai Seikatsu 3rd Season",
        "re:zero kara hajimeru isekai seikatsu 3",
        "re zero kara hajimeru isekai seikatsu 3",
        "rezerokarahajimeruisekaiseikatsu3",
        "rezerokarahajimeruisekaiseikatsu3",
    ),
    (
        "çaşka İstanbul",
        "caska istanbul",
        "caska istanbul",
        "caskaistanbul",
        "caskaistanbul",
    ),
    ("Ἀθῆναι", "αθηναι", "αθηναι", "αθηναι", "αθηναι"),
    (
        "ПРИВЕТ мир II",
        "привет мир 2",
        "привет мир 2",
        "приветмир2",
        "приветмир2",
    ),
    (
        "ガールズ＆パンツァー 劇場版",
        "ガールズ and パンツァー 劇場版",
        "ガールズ and パンツァー 劇場版",
        "ガールズandパンツァー劇場版",
        "ガールズandパンツァー劇場版",
    ),
    ("ｶﾞｰﾙｽﾞ", "ガールズ", "ガールズ", "ガールズ", "ガールズ"),
    // U+309B, the spacing voiced mark: NFKC turns it into a space and the combining
    // U+3099, which lookup joins to the kana without composing them.
    (
        "は\u{309b}",
        "は \u{3099}",
        "は \u{3099}",
        "は\u{3099}",
        "は\u{3099}",
    ),
    ("The Animation", "", "", "", ""),
    (
        "Title (2019) [Uncensored]!",
        "title (2019) [uncensored]!",
        "title 2019 uncensored",
        "title2019uncensored",
        "title2019uncensored",
    ),
    (
        "Title 【完結編】",
        "title 【完結編】",
        "title 完結編",
        "title完結編",
        "title",
    ),
    ("Title (", "title (", "title", "title", "title"),
    ("!!!", "!!!", "", "", ""),
    ("(2019)", "(2019)", "2019", "2019", "2019"),
    ("Season", "season", "season", "season", "season"),
    ("S01E02", "s01e02", "s01e02", "s01e02", "s01e02"),
    ("xii-xiii", "12-13", "12 13", "1213", "1213"),
    ("Episode 0", "0", "0", "0", "0"),
    ("Special 2 Specials", "sp 2 sp", "sp 2 sp", "sp2sp", "sp2sp"),
    (
        "Ookami to Koushinryoku: Merchant Meets the Wise Wolf",
        "ookami to koushinryoku: merchant meets wise wolf",
        "ookami to koushinryoku merchant meets wise wolf",
        "ookamitokoushinryokumerchantmeetswisewolf",
        "ookamitokoushinryokumerchantmeetswisewolf",
    ),
    ("café olé", "cafe ole", "cafe ole", "cafeole", "cafeole"),
    ("Ïchigo", "ichigo", "ichigo", "ichigo", "ichigo"),
    ("ŭ ū Ū", "u uu uu", "u uu uu", "uuuuu", "uuuuu"),
];

#[test]
fn matches_go_normalize() {
    let mut failures = Vec::new();
    for &(input, minimal, tri, lookup, full) in GO_NORMALIZE {
        for (lv, want) in [
            (Level::Minimal, minimal),
            (Level::Trigrams, tri),
            (Level::Lookup, lookup),
            (Level::Full, full),
        ] {
            let got = normalize(input, lv);
            if got != want {
                failures.push(format!("normalize({input:?}, {lv}) = {got:?}, Go {want:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} differences:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Go's outputs for title pairs, each normalised first (lookup form for the first three and
/// `similarity`, trigram form for `trigram_similarity` and `similarity`). Values:
/// `jaro_winkler`, `levenshtein_similarity`, `overlap_score`, `trigram_similarity`, `similarity`.
const GO_SIMILARITY: &[(&str, &str, [f64; 5])] = &[
    (
        "Sousou no Frieren",
        "Sousou no Furiiren",
        [
            0.9473809523809523,
            0.875,
            0.6916666666666668,
            0.6206896551724138,
            0.872781014123408,
        ],
    ),
    (
        "Spy x Family",
        "Spy x Family Season 2",
        [
            0.9818181818181818,
            0.9090909090909091,
            0.9696969696969697,
            0.9090909090909091,
            0.9675295412260942,
        ],
    ),
    (
        "Kaguya-sama",
        "Kakushigoto",
        [
            0.6703030303030303,
            0.2727272727272727,
            0.2545454545454546,
            0.0,
            0.48953179339273406,
        ],
    ),
    (
        "Oshi no Ko",
        "Oshi no Ko 2nd Season",
        [
            0.9777777777777777,
            0.8888888888888888,
            0.9629629629629629,
            0.8888888888888888,
            0.9602578176277629,
        ],
    ),
    (
        "進撃の巨人",
        "進撃の巨人 Season 3",
        [
            0.9666666666666667,
            0.8333333333333334,
            0.9444444444444445,
            0.75,
            0.9331618209984782,
        ],
    ),
    (
        "One Piece",
        "One Punch Man",
        [
            0.8159090909090909,
            0.4545454545454546,
            0.48484848484848486,
            0.3333333333333333,
            0.6843451745234765,
        ],
    ),
    (
        "Dungeon Meshi",
        "Dungeon ni Deai wo Motomeru",
        [
            0.8336231884057972,
            0.34782608695652173,
            0.5193236714975845,
            0.3333333333333333,
            0.6850089874098483,
        ],
    ),
    ("a", "b", [0.0, 0.0, 0.0, 0.0, 0.0]),
];

#[test]
fn matches_go_similarity() {
    for &(a, b, want) in GO_SIMILARITY {
        let (la, lb) = (normalize(a, Level::Lookup), normalize(b, Level::Lookup));
        let (ta, tb) = (normalize(a, Level::Trigrams), normalize(b, Level::Trigrams));
        let got = [
            jaro_winkler(&la, &lb),
            levenshtein_similarity(&la, &lb),
            overlap_score(&la, &lb),
            trigram_similarity(&ta, &tb),
            similarity(&la, &lb, &ta, &tb),
        ];
        for (i, name) in [
            "jaro_winkler",
            "levenshtein_similarity",
            "overlap_score",
            "trigram_similarity",
            "similarity",
        ]
        .iter()
        .enumerate()
        {
            assert!(
                (got[i] - want[i]).abs() < 1e-9,
                "{name}({a:?}, {b:?}) = {}, Go {}",
                got[i],
                want[i]
            );
        }
    }
}

/// Variants of the same sequel title must collide at the lookup level.
#[test]
fn variants_collide() {
    let groups: &[&[&str]] = &[
        &[
            "Title 2nd Season",
            "Title Season 2",
            "Title S2",
            "Title II",
            "Title Second Season",
            "Title 2",
            "Title (TV) 2",
        ],
        &[
            "Hunter x Hunter",
            "Hunter×Hunter",
            "HUNTER x HUNTER",
            "Hunter × Hunter",
        ],
        &["Fate/Zero", "Fate Zero", "Fate꞉Zero", "FATE/ZERO"],
        &["Tom & Jerry", "Tom and Jerry", "The Tom and Jerry"],
        &["Ōoku", "Ouoku", "OUOKU"],
        &["Title OVA", "Title OAD", "Title OAV"],
    ];
    for g in groups {
        let want = normalize(g[0], Level::Lookup);
        for s in &g[1..] {
            assert_eq!(
                normalize(s, Level::Lookup),
                want,
                "{s:?} should collide with {:?}",
                g[0]
            );
        }
    }
}

#[test]
fn idempotent() {
    for input in [
        "iDOLM@STER",
        "Re:Zero 2nd Season",
        "Steins;Gate 0",
        "Mob Psycho 100 III",
        "Ōkami-san (TV)",
        "Title [BD] (2019)",
        "進撃の巨人 Season 3",
    ] {
        for lv in [Level::Minimal, Level::Trigrams, Level::Lookup, Level::Full] {
            let once = normalize(input, lv);
            assert_eq!(
                normalize(&once, lv),
                once,
                "not idempotent for {input:?} at {lv}"
            );
        }
    }
}

fn is_separator(c: char) -> bool {
    !matches!(
        c.general_category_group(),
        GeneralCategoryGroup::Letter | GeneralCategoryGroup::Number | GeneralCategoryGroup::Mark
    )
}

/// The release corpus is a ready supply of real titles: normalising them must not panic,
/// must be idempotent and must never leave a separator in a full key.
#[test]
fn corpus_titles() {
    let dir = shared("releases");
    let mut n = 0;
    for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.expect("dir entry").path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read corpus file");
        let cases: Vec<serde_json::Value> = serde_json::from_str(&text).expect("corpus json");
        for c in cases {
            let title = c["title"].as_str().expect("title");
            n += 1;
            let key = normalize(title, Level::Full);
            assert_eq!(
                normalize(&key, Level::Full),
                key,
                "{title:?}: not idempotent"
            );
            assert!(
                !key.chars().any(is_separator),
                "{title:?}: key {key:?} has a separator"
            );
        }
    }
    assert!(n > 0, "corpus held no titles");
}

#[test]
fn trigram_sets() {
    let cases: &[(&str, &[&str])] = &[
        ("", &[]),
        ("a", &["a"]),
        ("ab", &["ab"]),
        ("abc", &["abc"]),
        ("abcd", &["abc", "bcd"]),
        ("a b c", &["a b", " b ", "b c"]),
        ("aaaa", &["aaa"]),
        ("ababab", &["aba", "bab"]),
        ("進撃の巨人", &["進撃の", "撃の巨", "の巨人"]),
    ];
    for &(input, want) in cases {
        assert_eq!(trigrams(input), want, "trigrams({input:?})");
    }
}

#[test]
fn trigram_dice() {
    for (a, b, want) in [
        ("", "", 0.0),
        ("abc", "", 0.0),
        ("abcd", "abcd", 1.0),
        ("abcd", "wxyz", 0.0),
        ("abcd", "abce", 0.5),
    ] {
        assert_eq!(
            trigram_similarity(a, b),
            want,
            "trigram_similarity({a:?}, {b:?})"
        );
    }
    let s = trigram_similarity(
        &normalize("Steins;Gate", Level::Trigrams),
        &normalize("Steins Gate 0", Level::Trigrams),
    );
    assert!(s > 0.5, "close titles should be similar, got {s}");
}

#[test]
fn level_display() {
    assert_eq!(Level::Minimal.to_string(), "minimal");
    assert_eq!(Level::Trigrams.to_string(), "trigrams");
    assert_eq!(Level::Lookup.to_string(), "lookup");
    assert_eq!(Level::Full.to_string(), "full");
}

#[test]
fn jaro_winkler_values() {
    for (a, b, want) in [
        ("martha", "marhta", 0.961),
        ("dwayne", "duane", 0.84),
        ("dixon", "dicksonx", 0.813),
        ("abc", "abc", 1.0),
        ("", "", 1.0),
        ("abc", "", 0.0),
        ("abc", "xyz", 0.0),
    ] {
        let got = jaro_winkler(a, b);
        assert!(
            near(got, want),
            "jaro_winkler({a:?}, {b:?}) = {got:.4}, want {want:.3}"
        );
    }
    let long = "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz";
    assert!(
        jaro_winkler(long, &format!("{long}x")) >= 0.99,
        "long strings"
    );
}

#[test]
fn levenshtein_values() {
    for (a, b, want) in [
        ("kitten", "sitting", 1.0 - 3.0 / 7.0),
        ("", "", 1.0),
        ("abc", "", 0.0),
        ("フリーレン", "フリーレン", 1.0),
        ("フリーレン", "フリレン", 0.8),
    ] {
        let got = levenshtein_similarity(a, b);
        assert!(
            near(got, want),
            "levenshtein_similarity({a:?}, {b:?}) = {got:.4}, want {want:.4}"
        );
    }
}

#[test]
fn overlap_values() {
    assert!(near(overlap_score("frieren", "frieren"), 1.0));
    assert_eq!(overlap_score("", ""), 1.0);
    assert_eq!(overlap_score("a", ""), 0.0);
    // A title contained at the start of a longer one scores better than one that only
    // shares letters: prefix 10/10, substring 10/10, subsequence 10/23.
    let prefix = overlap_score("kaguyasama", "kaguyasamawakokurasetai");
    let other = overlap_score("kaguyasama", "kakushigoto");
    assert!(prefix > other, "prefix {prefix:.3} <= unrelated {other:.3}");
    assert!(
        near(prefix, (1.0 + 1.0 + 10.0 / 23.0) / 3.0),
        "prefix score {prefix:.4}"
    );
}

#[test]
fn similarity_range() {
    let sim = |a: &str, b: &str| {
        similarity(
            &normalize(a, Level::Lookup),
            &normalize(b, Level::Lookup),
            &normalize(a, Level::Trigrams),
            &normalize(b, Level::Trigrams),
        )
    };
    assert_eq!(sim("Sousou no Frieren", "Sousou no Frieren"), 1.0);
    let close = sim("Sousou no Frieren", "Sousou no Furiiren");
    let far = sim("Sousou no Frieren", "Spy x Family");
    assert!(
        close >= 0.85 && far <= 0.6 && close > far,
        "close {close:.3}, far {far:.3}"
    );
    for (a, b) in [
        ("a", "b"),
        ("x", "xxxxxxxxxxxxxxxx"),
        ("one piece", "onepiece film red"),
    ] {
        let s = sim(a, b);
        assert!(
            (0.0..=1.0).contains(&s),
            "sim({a:?}, {b:?}) = {s} out of range"
        );
    }
}
