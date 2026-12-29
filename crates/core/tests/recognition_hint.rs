//! Folder hints and tie settling, ported from mimamori v0.1.0
//! (`reference/mimamori/internal/recognition`: `hint.go`, `settle.go`). Every `identify_in`,
//! `root` and `settle` result on the corpus must equal what mimamori's Go code gives
//! (`testdata/go-oracle/hint.json`, its README says how it was made).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use mimamori_core::recognition::{
    Engine, FolderContents, Match, Options, Series, Title, TitleKind,
};
use mimamori_core::relations::Table;
use mimamori_core::release::parse;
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

/// A result in `hint.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Want {
    identified: bool,
    series_id: i64,
    method: String,
    episodes: Option<[f64; 2]>,
    confidence: f64,
    redirected: bool,
    ignored: bool,
    tied: Vec<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InRow {
    name: String,
    placed: i64,
    base: f64,
    result: Want,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettleRow {
    name: String,
    tied: Vec<i64>,
    season_folders: bool,
    result: Want,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Oracle {
    identify_in: Vec<InRow>,
    root: HashMap<String, i64>,
    settle: Vec<SettleRow>,
}

fn oracle() -> Oracle {
    serde_json::from_str(&read("testdata/go-oracle/hint.json")).expect("hint oracle json")
}

/// Every difference between a match and Go's, as text.
fn diff(m: &Match, want: &Want) -> Vec<String> {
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

#[test]
fn identify_in_matches_go() {
    let (catalog, _) = load_catalog();
    let e = engine(&catalog);
    let o = oracle();
    assert_eq!(
        o.identify_in.len(),
        780,
        "the v0.1.0 oracle has 780 placements"
    );
    let mut failures = Vec::new();
    for r in &o.identify_in {
        let m = e.identify_in(&parse(&r.name), r.placed, r.base);
        let d = diff(&m, &r.result);
        if !d.is_empty() {
            failures.push(format!("{} in {}\n\t{}", r.name, r.placed, d.join(", ")));
        }
    }
    assert!(
        failures.is_empty(),
        "{} placements differ from Go:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn root_matches_go() {
    let (catalog, _) = load_catalog();
    let e = engine(&catalog);
    let o = oracle();
    assert_eq!(o.root.len(), catalog.len());
    let mut failures = Vec::new();
    for s in &catalog {
        let want = o.root[&s.id.to_string()];
        let got = e.franchise_root(s.id);
        if got != want {
            failures.push(format!("franchise_root({}) = {got} (Go {want})", s.id));
        }
    }
    assert_eq!(
        e.franchise_root(999_999_999),
        0,
        "a series outside the catalog has no root"
    );
    assert!(
        failures.is_empty(),
        "{} roots differ from Go:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn settle_matches_go() {
    let (catalog, _) = load_catalog();
    let e = engine(&catalog);
    let o = oracle();
    assert_eq!(
        o.settle.len(),
        842,
        "the v0.1.0 oracle has 842 settle cases"
    );
    let mut failures = Vec::new();
    let mut franchises = HashSet::new();
    for r in &o.settle {
        let info = parse(&r.name);
        let fc = FolderContents {
            name: info.title.clone(),
            files: vec![info],
            season_folders: r.season_folders,
        };
        let m = e.settle(&r.tied, &fc);
        let d = diff(&m, &r.result);
        if !d.is_empty() {
            failures.push(format!(
                "{} (season folders {}) tied {:?}\n\t{}",
                r.name,
                r.season_folders,
                r.tied,
                d.join(", ")
            ));
        }
        franchises.insert(r.tied.clone());
    }
    // The tied sets are whole franchises: every pair is in the same franchise.
    for f in &franchises {
        for &a in f {
            for &b in f {
                assert!(e.same_franchise(a, b), "same_franchise({a}, {b})");
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} settle cases differ from Go:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn outside_the_catalog() {
    let (catalog, _) = load_catalog();
    let e = engine(&catalog);
    let info = parse("[Group] Show - 05 [1080p].mkv");
    let m = e.identify_in(&info, 999_999_999, 0.9);
    assert!(
        !m.identified && m.series_id == 0,
        "placement in an unknown series"
    );
    let fc = FolderContents {
        name: "Show".into(),
        files: vec![info],
        season_folders: false,
    };
    let m = e.settle(&[999_999_998, 999_999_999], &fc);
    assert!(!m.identified && m.series_id == 0, "a tie of unknown series");
    assert!(!e.same_franchise(999_999_998, 999_999_999));
    assert!(
        e.same_franchise(999_999_999, 999_999_999),
        "a series is in its own franchise"
    );
}
