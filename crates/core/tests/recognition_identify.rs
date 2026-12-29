//! Identification against the catalog, ported from mimamori v0.1.0
//! (`reference/mimamori/internal/recognition`: `corpus_test.go` and the engine it gates).
//! Every corpus case must give exactly what mimamori's Go `IdentifyName` gives
//! (`testdata/go-oracle/identify.json`), on the full catalog and on the five holdout folds,
//! and the corpus gates hold: at least 97 % correct, no release identified as another
//! series, and 1,000 identifications against 1,000 series in under a second (release build).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mimamori_core::recognition::{
    DEFAULT_THRESHOLD, Engine, Match, Method, Options, Series, Title, TitleKind,
};
use mimamori_core::relations::Table;
use serde::Deserialize;
use serde_json::Value;

fn repo(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn read(rel: &str) -> String {
    let p = repo(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// `testdata/shared/catalog/anilist.json` as mimamori's `fixtureMedia.toSeries` reads it:
/// main titles (romaji, English, native), then synonyms, each once, trimmed; season year,
/// else start year; SEQUEL, PREQUEL and PARENT edges. Returns the catalog and the IDs the
/// corpus needs (`corpus: true`).
fn load_catalog() -> (Vec<Series>, HashSet<i64>) {
    let media: Vec<Value> =
        serde_json::from_str(&read("testdata/shared/catalog/anilist.json")).expect("catalog json");
    let mut corpus = HashSet::new();
    let mut all = Vec::with_capacity(media.len());
    for m in media {
        let id = m["id"].as_i64().expect("id");
        let num = |v: &Value| v.as_u64().map_or(0, |n| u32::try_from(n).expect("u32"));
        let mut s = Series {
            id,
            format: m["format"].as_str().unwrap_or_default().to_owned(),
            status: m["status"].as_str().unwrap_or_default().to_owned(),
            episodes: num(&m["episodes"]),
            year: if m["seasonYear"].is_u64() {
                num(&m["seasonYear"])
            } else {
                num(&m["startDate"]["year"])
            },
            next_airing_ep: num(&m["nextAiringEpisode"]["episode"]),
            ..Series::default()
        };
        let mut seen = HashSet::new();
        let mut add = |kind: TitleKind, t: &str| {
            let t = t.trim();
            if !t.is_empty() && seen.insert(t.to_owned()) {
                s.titles.push(Title {
                    text: t.to_owned(),
                    kind,
                });
            }
        };
        for k in ["romaji", "english", "native"] {
            add(TitleKind::Main, m["title"][k].as_str().unwrap_or_default());
        }
        for syn in m["synonyms"].as_array().into_iter().flatten() {
            add(TitleKind::Synonym, syn.as_str().unwrap_or_default());
        }
        for e in m["relations"]["edges"].as_array().into_iter().flatten() {
            let node = e["node"]["id"].as_i64().expect("node id");
            match e["relationType"].as_str() {
                Some("SEQUEL") => s.sequels.push(node),
                Some("PREQUEL") => s.prequels.push(node),
                Some("PARENT") => s.parents.push(node),
                _ => {}
            }
        }
        if m["corpus"].as_bool() == Some(true) {
            corpus.insert(id);
        }
        all.push(s);
    }
    (all, corpus)
}

/// The part of a corpus case identification needs.
struct Case {
    name: String,
    anilist_id: i64,
    ambiguous: bool,
}

fn load_cases() -> Vec<Case> {
    let dir = repo("testdata/shared/releases");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let mut cases = Vec::new();
    for f in files {
        let entries: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(&f).expect("read")).expect("json");
        for c in entries {
            cases.push(Case {
                name: c["name"].as_str().expect("name").to_owned(),
                anilist_id: c["anilist_id"].as_i64().expect("anilist_id"),
                ambiguous: c["anilist_ambiguous"].as_bool() == Some(true),
            });
        }
    }
    cases
}

fn engine(catalog: &[Series]) -> Engine {
    let rel = Table::embedded().expect("embedded relations");
    Engine::new(
        Options {
            relations: Some(Arc::new(rel)),
            ..Options::default()
        },
        catalog,
    )
}

/// One row of `testdata/go-oracle/identify.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    name: String,
    fold: i32,
    identified: bool,
    series_id: i64,
    method: String,
    episodes: Option<[f64; 2]>,
    confidence: f64,
    redirected: bool,
    ignored: bool,
    tied: Vec<i64>,
}

fn oracle() -> BTreeMap<(i32, String), Row> {
    let rows: Vec<Row> =
        serde_json::from_str(&read("testdata/go-oracle/identify.json")).expect("oracle json");
    rows.into_iter()
        .map(|r| ((r.fold, r.name.clone()), r))
        .collect()
}

/// Every difference between a match and Go's, as text.
fn diff(m: &Match, want: &Row) -> Vec<String> {
    let mut d = Vec::new();
    let eps = m.episodes.as_ref().map(|e| [e.first, e.last]);
    if m.identified != want.identified {
        d.push(format!(
            "identified {} (Go {})",
            m.identified, want.identified
        ));
    }
    if m.series_id != want.series_id {
        d.push(format!("series {} (Go {})", m.series_id, want.series_id));
    }
    if m.method.to_string() != want.method {
        d.push(format!("method {} (Go {})", m.method, want.method));
    }
    if eps != want.episodes {
        d.push(format!("episodes {eps:?} (Go {:?})", want.episodes));
    }
    // The oracle holds Go's confidence rounded to 9 decimals (`math.Round(c*1e9) / 1e9`);
    // f64::round rounds half away from zero, as math.Round does.
    let got = (m.confidence * 1e9).round() / 1e9;
    if got.to_bits() != want.confidence.to_bits() {
        d.push(format!(
            "confidence {got} (Go {}, unrounded {})",
            want.confidence, m.confidence
        ));
    }
    if m.redirected != want.redirected {
        d.push(format!(
            "redirected {} (Go {})",
            m.redirected, want.redirected
        ));
    }
    if m.ignored != want.ignored {
        d.push(format!("ignored {} (Go {})", m.ignored, want.ignored));
    }
    if m.tied != want.tied {
        d.push(format!("tied {:?} (Go {:?})", m.tied, want.tied));
    }
    d
}

/// Gate counts as in mimamori's `evaluate`: a case is correct when it is identified as its
/// labelled series (or, when that series is not in the catalog, left unidentified), or when
/// it is labelled ambiguous and left unidentified; wrong when identified as another series.
fn score(matches: &[(&Case, Match)], in_catalog: &dyn Fn(i64) -> bool) -> (usize, usize) {
    let (mut correct, mut wrong) = (0, 0);
    for (c, m) in matches {
        let strict = if c.anilist_id != 0 && in_catalog(c.anilist_id) {
            m.identified && m.series_id == c.anilist_id
        } else {
            !m.identified
        };
        if strict || (c.ambiguous && !m.identified) {
            correct += 1;
        }
        if m.identified && m.series_id != c.anilist_id {
            wrong += 1;
        }
    }
    (correct, wrong)
}

#[test]
fn full_catalog_matches_go() {
    let (catalog, _) = load_catalog();
    let cases = load_cases();
    assert_eq!(cases.len(), 502, "the v0.1.0 corpus has 502 cases");
    let oracle = oracle();
    let e = engine(&catalog);
    let ids: HashSet<i64> = catalog.iter().map(|s| s.id).collect();
    let mut failures = Vec::new();
    let mut matches = Vec::new();
    for c in &cases {
        let m = e.identify_name(&c.name);
        let want = oracle
            .get(&(-1, c.name.clone()))
            .expect("oracle row for every case");
        let d = diff(&m, want);
        if !d.is_empty() {
            failures.push(format!("{}\n\t{}", c.name, d.join(", ")));
        }
        matches.push((c, m));
    }
    let (correct, wrong) = score(&matches, &|id| ids.contains(&id));
    #[allow(clippy::cast_precision_loss)]
    let acc = correct as f64 / cases.len() as f64;
    eprintln!(
        "full catalog: {correct}/{} correct ({:.1} %), {wrong} wrong",
        cases.len(),
        100.0 * acc
    );
    assert!(
        failures.is_empty(),
        "{} cases differ from Go:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(acc >= 0.97, "accuracy {:.1} % < 97 %", 100.0 * acc);
    assert_eq!(wrong, 0, "releases identified as the wrong series");
}

/// The franchise root of `id` (union-find with path compression, as in mimamori's test).
fn find(parent: &mut HashMap<i64, i64>, id: i64) -> i64 {
    match parent.get(&id).copied() {
        Some(p) if p != id => {
            let r = find(parent, p);
            parent.insert(id, r);
            r
        }
        _ => {
            parent.insert(id, id);
            id
        }
    }
}

/// mimamori's `TestCorpusHoldout`: every corpus franchise (a connected component of SEQUEL
/// and PREQUEL relations) is removed in turn, in five folds; its releases must never be
/// identified as something else.
#[test]
fn holdout_matches_go() {
    let (catalog, corpus) = load_catalog();
    let cases = load_cases();
    let oracle = oracle();
    let ids: HashSet<i64> = catalog.iter().map(|s| s.id).collect();
    let mut parent: HashMap<i64, i64> = HashMap::new();
    for s in &catalog {
        for &r in s.sequels.iter().chain(&s.prequels) {
            if ids.contains(&r) {
                let (a, b) = (find(&mut parent, s.id), find(&mut parent, r));
                if a != b {
                    parent.insert(a.max(b), a.min(b));
                }
            }
        }
    }
    let mut failures = Vec::new();
    let mut matches = Vec::new();
    let mut rows = 0;
    let mut dropped_all = HashSet::new();
    for fold in 0..5 {
        let mut kept = Vec::new();
        let mut dropped = HashSet::new();
        for s in &catalog {
            if corpus.contains(&s.id) && find(&mut parent, s.id) % 5 == i64::from(fold) {
                dropped.insert(s.id);
            } else {
                kept.push(s.clone());
            }
        }
        let e = engine(&kept);
        for c in cases.iter().filter(|c| dropped.contains(&c.anilist_id)) {
            let m = e.identify_name(&c.name);
            let want = oracle
                .get(&(fold, c.name.clone()))
                .expect("oracle row for every held-out case");
            let d = diff(&m, want);
            if !d.is_empty() {
                failures.push(format!("fold {fold}: {}\n\t{}", c.name, d.join(", ")));
            }
            rows += 1;
            matches.push((c, m));
        }
        dropped_all.extend(dropped);
    }
    let (_, wrong) = score(&matches, &|id| {
        ids.contains(&id) && !dropped_all.contains(&id)
    });
    assert_eq!(
        rows,
        oracle.keys().filter(|(f, _)| *f >= 0).count(),
        "held-out case count"
    );
    assert!(
        failures.is_empty(),
        "{} held-out cases differ from Go:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert_eq!(
        wrong, 0,
        "releases of a missing series identified as another one"
    );
}

/// mimamori's `TestIdentifySpeed`: 1,000 names (the corpus, repeated) against the first
/// 1,000 catalog series. The target is one second in a release build; a debug build (`make
/// test`) gets ten.
#[test]
fn identify_speed() {
    let (catalog, _) = load_catalog();
    assert!(
        catalog.len() >= 1000,
        "catalog has {} series, the check needs 1,000",
        catalog.len()
    );
    let cases = load_cases();
    let names: Vec<&str> = cases
        .iter()
        .map(|c| c.name.as_str())
        .cycle()
        .take(1000)
        .collect();
    let e = engine(&catalog[..1000]);
    assert_eq!(e.len(), 1000);
    let start = Instant::now();
    for n in &names {
        let _ = e.identify_name(n);
    }
    let took = start.elapsed();
    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(1)
    };
    eprintln!("1000 identifications against 1000 series in {took:?}");
    assert!(
        took < budget,
        "1000 identifications took {took:?} (budget {budget:?})"
    );
}

#[test]
fn defaults_and_names() {
    assert!((DEFAULT_THRESHOLD - 0.8).abs() < f64::EPSILON);
    let e = Engine::new(Options::default(), &[]);
    assert!(
        (e.threshold() - DEFAULT_THRESHOLD).abs() < f64::EPSILON,
        "0 means the default"
    );
    assert_eq!(e.len(), 0);
    let none = e.identify_name("[Group] Nothing Here - 01 [1080p].mkv");
    assert!(!none.identified);
    assert_eq!(none.method, Method::None);
    for (m, s) in [
        (Method::None, "none"),
        (Method::Merged, "merged"),
        (Method::Exact, "exact"),
        (Method::Season, "season"),
        (Method::Sequel, "sequel"),
        (Method::Pin, "pin"),
        (Method::Ignored, "ignored"),
        (Method::Fuzzy, "fuzzy"),
        (Method::Folder, "folder"),
        (Method::Contents, "contents"),
        (Method::Relations, "relations"),
    ] {
        assert_eq!(m.to_string(), s);
    }
}
