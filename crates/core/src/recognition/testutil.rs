//! Helpers of the unit tests: the hand-made catalog, the fixture catalog and the corpus
//! (mimamori `engine_test.go` and `corpus_test.go`).

#![allow(clippy::too_many_lines, clippy::unnecessary_wraps)]

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use super::{Engine, Options, Series, Title, TitleKind};
use crate::relations::Table;
use crate::release::Episodes;

fn repo(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn read(rel: &str) -> String {
    let p = repo(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

pub(super) fn eps(first: f64, last: f64) -> Option<Episodes> {
    Some(Episodes { first, last })
}

/// A rule set from anime-relations lines (`mal|kitsu|anilist:range -> ...`).
pub(super) fn table(rules: &str) -> Arc<Table> {
    Arc::new(Table::parse(&format!("::rules\n{rules}")).unwrap_or_else(|e| panic!("parse: {e}")))
}

/// `testdata/shared/catalog/anilist.json` as mimamori's `fixtureMedia.toSeries` reads it,
/// and the IDs the corpus needs.
pub(super) fn fixture_catalog() -> (Vec<Series>, HashSet<i64>) {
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
pub(super) struct IdCase {
    pub(super) name: String,
    pub(super) anilist_id: i64,
}

pub(super) fn id_corpus() -> Vec<IdCase> {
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
            cases.push(IdCase {
                name: c["name"].as_str().expect("name").to_owned(),
                anilist_id: c["anilist_id"].as_i64().expect("anilist_id"),
            });
        }
    }
    cases
}

/// An engine over `catalog` with the embedded anime-relations.
pub(super) fn corpus_engine(catalog: &[Series]) -> Engine {
    let rel = Table::embedded().expect("embedded relations");
    Engine::new(
        Options {
            relations: Some(Arc::new(rel)),
            ..Options::default()
        },
        catalog,
    )
}

/// An engine over the entries of the fixture catalog with these IDs only.
pub(super) fn fixture_engine(all: &[Series], ids: &[i64]) -> Engine {
    let cat: Vec<Series> = all
        .iter()
        .filter(|s| ids.contains(&s.id))
        .cloned()
        .collect();
    assert_eq!(
        cat.len(),
        ids.len(),
        "catalog fixture lacks some of the entries {ids:?}"
    );
    corpus_engine(&cat)
}

/// A small hand-made catalog with invented IDs; the real-data tests use the fixture catalog.
pub(super) fn test_catalog() -> Vec<Series> {
    let main = |ts: &[&str]| -> Vec<Title> {
        ts.iter()
            .map(|t| Title {
                text: (*t).to_owned(),
                kind: TitleKind::Main,
            })
            .collect()
    };
    let tv =
        |id: i64, eps: u32, year: u32, titles: Vec<Title>, prequels: &[i64], sequels: &[i64]| {
            Series {
                id,
                format: "TV".into(),
                status: "FINISHED".into(),
                episodes: eps,
                year,
                titles,
                prequels: prequels.to_vec(),
                sequels: sequels.to_vec(),
                ..Series::default()
            }
        };
    let mut frieren_s2 = tv(
        2,
        0,
        2026,
        main(&[
            "Sousou no Frieren 2nd Season",
            "Frieren: Beyond Journey's End Season 2",
        ]),
        &[1],
        &[],
    );
    frieren_s2.status = "RELEASING".into();
    frieren_s2.next_airing_ep = 11;
    let mut jjk3 = tv(
        72,
        12,
        2026,
        main(&["Jujutsu Kaisen: Shimetsu Kaiyuu - Zenpen"]),
        &[71],
        &[],
    );
    jjk3.status = "RELEASING".into();
    jjk3.next_airing_ep = 13;
    let mut dunmeshi = tv(
        40,
        24,
        2024,
        main(&["Dungeon Meshi", "Delicious in Dungeon"]),
        &[],
        &[],
    );
    dunmeshi.titles.push(Title {
        text: "DunMeshi".into(),
        kind: TitleKind::User,
    });
    vec![
        tv(
            1,
            28,
            2023,
            main(&["Sousou no Frieren", "Frieren: Beyond Journey's End"]),
            &[],
            &[2],
        ),
        frieren_s2,
        tv(10, 24, 2011, main(&["Steins;Gate"]), &[], &[11]),
        tv(11, 23, 2018, main(&["Steins;Gate 0"]), &[10], &[]),
        tv(
            20,
            13,
            2013,
            main(&["Hataraku Maou-sama!", "The Devil is a Part-Timer!"]),
            &[],
            &[21],
        ),
        tv(
            21,
            12,
            2022,
            main(&[
                "Hataraku Maou-sama!!",
                "The Devil is a Part-Timer! Season 2",
            ]),
            &[20],
            &[],
        ),
        tv(
            30,
            25,
            2013,
            main(&["Shingeki no Kyojin", "Attack on Titan"]),
            &[],
            &[31],
        ),
        tv(
            31,
            12,
            2017,
            main(&["Shingeki no Kyojin Season 2"]),
            &[30],
            &[32],
        ),
        tv(
            32,
            12,
            2018,
            main(&["Shingeki no Kyojin Season 3"]),
            &[31],
            &[33],
        ),
        tv(
            33,
            10,
            2019,
            main(&["Shingeki no Kyojin Season 3 Part 2"]),
            &[32],
            &[34],
        ),
        tv(
            34,
            16,
            2020,
            main(&["Shingeki no Kyojin: The Final Season"]),
            &[33],
            &[],
        ),
        dunmeshi,
        tv(
            50,
            12,
            2019,
            main(&[
                "Kaguya-sama wa Kokurasetai: Tensai-tachi no Renai Zunousen",
                "Kaguya-sama: Love is War",
            ]),
            &[],
            &[51],
        ),
        tv(
            51,
            12,
            2020,
            main(&[
                "Kaguya-sama wa Kokurasetai? Tensai-tachi no Renai Zunousen",
                "Kaguya-sama: Love is War Season 2",
            ]),
            &[50],
            &[],
        ),
        tv(60, 26, 2001, main(&["Fruits Basket"]), &[], &[]),
        tv(61, 25, 2019, main(&["Fruits Basket (2019)"]), &[], &[]),
        tv(62, 25, 2006, main(&["Ghost Hunt"]), &[], &[]),
        tv(63, 12, 2020, main(&["Ghost Hunt"]), &[], &[]),
        tv(70, 24, 2020, main(&["Jujutsu Kaisen"]), &[], &[71]),
        tv(
            71,
            23,
            2023,
            main(&["Jujutsu Kaisen 2nd Season"]),
            &[70],
            &[72],
        ),
        jjk3,
        Series {
            id: 80,
            format: "MOVIE".into(),
            status: "FINISHED".into(),
            episodes: 1,
            year: 2020,
            titles: main(&[
                "Kimetsu no Yaiba Movie: Mugen Ressha-hen",
                "Demon Slayer: Mugen Train",
            ]),
            ..Series::default()
        },
        tv(100, 12, 2016, main(&["Mob Psycho 100"]), &[], &[101]),
        tv(101, 13, 2019, main(&["Mob Psycho 100 II"]), &[100], &[102]),
        tv(102, 12, 2022, main(&["Mob Psycho 100 III"]), &[101], &[]),
    ]
}

/// JJK's absolute numbering 48-59 moves to season 3 (mimamori's `fakeRelations`).
pub(super) fn fake_relations() -> Arc<Table> {
    table("- 1|1|70:48-59 -> 1|1|72:1-12\n")
}
