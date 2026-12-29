//! Quality upgrades, ported from mimamori v0.1.0 (`internal/upgrade/upgrade.go`, with
//! `config.Upgrades` and its fixed values). Every row of the `constants`, `quality`,
//! `parse_resolution`, `cutoff_met`, `eligible` and `decide` sections of
//! `testdata/go-oracle/upgrade.json` must give what mimamori's Go code gives (its README says
//! how the file was made). `settings`, `engines` and `infos` are inputs; the rankers are
//! `rules::Engine`s.
//!
//! Intended differences from Go: none beyond the types (`u32` episodes, counts and
//! resolutions; `Option<u32>` for `parse_resolution`'s `(n, ok)`).

use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::PathBuf;

use mimamori_core::release::{Audio, Codec, Episodes, Info, Kind, Source, Subs};
use mimamori_core::rules::{
    self, Criterion, Engine, GroupPriority, MediaConfig, MediaPrefs, Policy, Ranking, Upgrades,
};
use mimamori_core::upgrade::{self, File};
use serde_json::Value;

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/upgrade.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("upgrade.json")
}

fn rows<'a>(o: &'a Value, section: &str) -> &'a Vec<Value> {
    let r = o[section]
        .as_array()
        .unwrap_or_else(|| panic!("no section {section}"));
    assert!(!r.is_empty(), "section {section} is empty");
    r
}

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

fn u(v: &Value) -> u32 {
    u32::try_from(v.as_u64().unwrap_or_else(|| panic!("not a count: {v}"))).expect("u32")
}

fn b(v: &Value) -> bool {
    v.as_bool().unwrap_or_else(|| panic!("not a bool: {v}"))
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().expect("string list").iter().map(s).collect()
}

/// The variant of `all` whose `Display` (Go's `String()`) is `name`.
fn pick<T: Copy + Display>(all: &[T], name: &str) -> T {
    *all.iter()
        .find(|x| x.to_string() == name)
        .unwrap_or_else(|| panic!("unknown name {name:?}"))
}

fn episodes(v: &Value) -> Option<Episodes> {
    v.as_array().map(|a| Episodes {
        first: a[0].as_f64().expect("first"),
        last: a[1].as_f64().expect("last"),
    })
}

/// A `release::Info` from the oracle's `info` object.
fn info(v: &Value) -> Info {
    Info {
        title: s(&v["title"]),
        alt_titles: strs(&v["alt_titles"]),
        group: s(&v["group"]),
        season: u(&v["season"]),
        s00: b(&v["s00"]),
        part: u(&v["part"]),
        episodes: episodes(&v["episodes"]),
        episode_title: s(&v["episode_title"]),
        episode_alt: v["episode_alt"].as_f64().expect("episode_alt"),
        version: u(&v["version"]),
        resolution: u(&v["resolution"]),
        video_terms: strs(&v["video_terms"]),
        audio: pick(
            &[Audio::Unknown, Audio::Dub, Audio::Dual, Audio::Multi],
            v["audio"].as_str().expect("audio"),
        ),
        dub_language: s(&v["dub_language"]),
        subs: pick(
            &[Subs::Unknown, Subs::Soft, Subs::Multi, Subs::Hard],
            v["subs"].as_str().expect("subs"),
        ),
        codec: pick(
            &[Codec::Unknown, Codec::Avc, Codec::Hevc, Codec::Av1],
            v["codec"].as_str().expect("codec"),
        ),
        bit_depth: u(&v["bit_depth"]),
        source: pick(
            &[
                Source::Unknown,
                Source::Bd,
                Source::Web,
                Source::Dvd,
                Source::Tv,
                Source::Ld,
                Source::Cinema,
            ],
            v["source"].as_str().expect("source"),
        ),
        recording: s(&v["recording"]),
        kind: pick(
            &[Kind::Tv, Kind::Movie, Kind::Ova, Kind::Ona, Kind::Special],
            v["type"].as_str().expect("type"),
        ),
        year: u(&v["year"]),
        checksum: s(&v["checksum"]),
        extension: s(&v["extension"]),
        is_batch: b(&v["is_batch"]),
    }
}

/// A policy name: `Ok(None)` for Go's empty policy, `Err(name)` for a name Rust cannot
/// hold.
fn policy(v: &Value) -> Result<Option<Policy>, String> {
    let name = v.as_str().expect("policy");
    if name.is_empty() {
        return Ok(None);
    }
    Policy::parse(name).map(Some).ok_or_else(|| name.to_owned())
}

/// `MediaPrefs` from the oracle's prefs object; `None` when it holds an unknown policy.
fn prefs(v: &Value) -> Option<MediaPrefs> {
    let list = |k: &str| v[k].as_array().map(|a| a.iter().map(s).collect::<Vec<_>>());
    Some(MediaPrefs {
        sub: policy(&v["sub"]).ok()?,
        dual: policy(&v["dual"]).ok()?,
        dub: policy(&v["dub"]).ok()?,
        hardsub: policy(&v["hardsub"]).ok()?,
        cinema: policy(&v["cinema"]).ok()?,
        codecs: list("codecs"),
        bit_depths: v["bit_depths"]
            .as_array()
            .map(|a| a.iter().map(u).collect()),
        sources: list("sources"),
    })
}

/// `MediaConfig` from the oracle's media object; `None` when it holds an unknown policy.
fn media(v: &Value) -> Option<MediaConfig> {
    let mut series = BTreeMap::new();
    for e in v["series"].as_array().into_iter().flatten() {
        let id = e["series_id"].as_i64().expect("series_id");
        series.insert(id, prefs(&e["prefs"])?);
    }
    Some(MediaConfig {
        global: prefs(&v["global"])?,
        series,
    })
}

/// `Ranking` from the oracle's ranking object; `None` when it holds an unknown name.
fn ranking(v: &Value) -> Option<Ranking> {
    let criteria = v["criteria"]
        .as_array()
        .expect("criteria")
        .iter()
        .map(|c| Criterion::parse(c.as_str().expect("criterion")))
        .collect::<Option<Vec<_>>>()?;
    let media = match &v["media"] {
        Value::Null => None,
        m => Some(media(m)?),
    };
    Some(Ranking {
        criteria,
        resolutions: strs(&v["resolutions"]),
        media,
    })
}

fn settings(v: &Value) -> Upgrades {
    Upgrades {
        enabled: b(&v["enabled"]),
        cutoff_resolution: s(&v["cutoff_resolution"]),
        cutoff_group_rank: i32::try_from(v["cutoff_group_rank"].as_i64().expect("rank"))
            .expect("i32"),
        skip_watched: b(&v["skip_watched"]),
    }
}

struct Fixture {
    settings: BTreeMap<String, Upgrades>,
    engines: BTreeMap<String, Engine>,
    infos: BTreeMap<String, Info>,
}

fn fixture(o: &Value) -> Fixture {
    let settings = rows(o, "settings")
        .iter()
        .map(|v| (s(&v["name"]), settings(v)))
        .collect();
    let engines = rows(o, "engines")
        .iter()
        .map(|v| {
            let name = s(&v["name"]);
            let groups: Vec<GroupPriority> = v["groups"]
                .as_array()
                .expect("groups")
                .iter()
                .map(|g| GroupPriority {
                    group: s(&g["group"]),
                    rank: i32::try_from(g["rank"].as_i64().expect("rank")).expect("i32"),
                    series_id: g["series_id"].as_i64().expect("series_id"),
                })
                .collect();
            let rk = ranking(&v["ranking"]).unwrap_or_else(|| panic!("{name}: ranking"));
            let e = Engine::new(&[], &groups, &rk).unwrap_or_else(|e| panic!("{name}: {e}"));
            (name, e)
        })
        .collect();
    let infos = rows(o, "infos")
        .iter()
        .map(|v| (s(&v["name"]), info(&v["info"])))
        .collect();
    Fixture {
        settings,
        engines,
        infos,
    }
}

impl Fixture {
    /// The file of a row: its `info` when set, else the `infos` row of its name.
    fn file(&self, v: &Value) -> File {
        let info = if v["info"].is_null() {
            self.infos[&s(&v["name"])].clone()
        } else {
            info(&v["info"])
        };
        File {
            series_id: v["series_id"].as_i64().expect("series_id"),
            episode: u(&v["episode"]),
            id: v["id"].as_i64().expect("id"),
            path: s(&v["path"]),
            info,
            episodes: u(&v["episodes"]),
            keep: b(&v["keep"]),
            from_batch: b(&v["from_batch"]),
            replaced: u(&v["replaced"]),
            watched: b(&v["watched"]),
        }
    }

    fn row(&self, r: &Value) -> (&Upgrades, &Engine, File) {
        (
            &self.settings[&s(&r["settings"])],
            &self.engines[&s(&r["engine"])],
            self.file(&r["file"]),
        )
    }
}

#[test]
fn constants() {
    let o = oracle();
    let c = &o["constants"];
    assert_eq!(
        u64::from(rules::UPGRADE_MAX_PER_EPISODE),
        c["upgrade_max_per_episode"].as_u64().expect("max")
    );
    assert_eq!(
        rules::UPGRADE_VERSIONS_AFTER_CUTOFF,
        b(&c["upgrade_versions_after_cutoff"])
    );
    assert_eq!(Upgrades::default(), settings(&c["config_default_upgrades"]));
}

#[test]
fn quality() {
    let o = oracle();
    for r in rows(&o, "quality").iter().chain(rows(&o, "infos")) {
        assert_eq!(upgrade::quality(&info(&r["info"])), r["quality"], "{r}");
    }
}

#[test]
fn parse_resolution() {
    let o = oracle();
    for r in rows(&o, "parse_resolution") {
        let want = b(&r["ok"]).then(|| u(&r["result"]));
        assert_eq!(upgrade::parse_resolution(&s(&r["input"])), want, "{r}");
    }
}

#[test]
fn cutoff_met() {
    let o = oracle();
    let fx = fixture(&o);
    for r in rows(&o, "cutoff_met") {
        let (st, e, f) = fx.row(r);
        let (met, what) = upgrade::cutoff_met(st, e, &f);
        assert_eq!((met, what), (b(&r["met"]), s(&r["what"])), "{r}");
    }
}

#[test]
fn eligible() {
    let o = oracle();
    let fx = fixture(&o);
    for r in rows(&o, "eligible") {
        let (st, e, f) = fx.row(r);
        let got = upgrade::eligible(st, e, &f);
        let want = (b(&r["ok"]), b(&r["cutoff"]), s(&r["why"]));
        assert_eq!((got.ok, got.cutoff, got.why), want, "{r}");
    }
}

#[test]
fn decide() {
    let o = oracle();
    let fx = fixture(&o);
    for r in rows(&o, "decide") {
        let (st, e, f) = fx.row(r);
        let cand = &fx.infos[&s(&r["cand"])];
        let got = upgrade::decide(st, e, &f, cand, &s(&r["title"]));
        let want = (b(&r["upgrade"]), s(&r["reason"]));
        assert_eq!((got.upgrade, got.reason), want, "{} {r}", r["case"]);
    }
}
