//! Media preferences, presets, languages, defaults and the ranking check, ported from
//! mimamori v0.1.0 (`internal/rules`: `media.go`, `preset.go`, `defaults.go`, `rank.go`'s
//! `Ranking`). Every row of the `defaults`, `ranking_validate`, `classify`, `media_merge`,
//! `media_prefs_validate`, `media_config_validate`, `media_for`, `presets`,
//! `preset_matches`, `detect_preset`, `apply_preset`, `languages`, `detect_language` and
//! `apply_language` sections of `testdata/go-oracle/rules.json` must give what mimamori's Go
//! code gives (its README says how the file was made). `probes` and `setups` are inputs.
//!
//! Intended differences from Go, and only these:
//! - Policies and ranking criteria are enums: a name Go stores but does not know (`"hate"`,
//!   `"Prefer"`, `" allow"`, criterion `"age"`, `"Group"`, `""`) cannot be held, so
//!   `Policy::parse` / `Criterion::parse` reject it. Where Go validates such an input
//!   (`ranking_validate`, `media_prefs_validate`, `media_config_validate`) the row only
//!   checks that Go reports an error; the `media_for` and `detect_language` rows of such an
//!   input are skipped. The counts are asserted. Go's empty policy is `None`.
//! - Presets and languages are enums too: Go's unknown names (`""`, `"bogus"`, `"Best"`,
//!   `"Dub"`) parse to `None`, and their rows must give what `Custom` gives.
//! - Go's nil `series` map is an empty `BTreeMap` (Go treats nil and empty alike); a nil
//!   list in `MediaPrefs` is `None` and stays distinct from an empty one.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::PathBuf;

use mimamori_core::release::{Audio, Codec, Episodes, Info, Kind, Source, Subs};
use mimamori_core::rules::{
    self, Criterion, Language, MediaConfig, MediaPrefs, Policy, Preferences, Preset, Ranking,
    RuleCondition, StoredRule,
};
use serde_json::{Value, json};

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/rules.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("rules.json")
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

fn condition(v: &Value) -> RuleCondition {
    RuleCondition {
        field: s(&v["field"]),
        op: s(&v["op"]),
        value: s(&v["value"]),
    }
}

/// A stored rule from the oracle's rule object.
fn stored_rule(v: &Value) -> StoredRule {
    StoredRule {
        id: v["id"].as_i64().expect("id"),
        name: s(&v["name"]),
        enabled: b(&v["enabled"]),
        priority: i32::try_from(v["priority"].as_i64().expect("priority")).expect("i32"),
        action: s(&v["action"]),
        match_mode: s(&v["match"]),
        scope: v["scope"]
            .as_array()
            .expect("scope")
            .iter()
            .map(|x| x.as_i64().expect("scope id"))
            .collect(),
        conditions: v["conditions"]
            .as_array()
            .expect("conditions")
            .iter()
            .map(condition)
            .collect(),
    }
}

fn err_text<E: Display>(r: Result<(), E>) -> String {
    r.err().map_or_else(String::new, |e| e.to_string())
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

fn preferences(v: &Value) -> Preferences {
    Preferences {
        groups: strs(&v["groups"]),
        resolution: strs(&v["resolution"]),
    }
}

fn prefs_json(p: &MediaPrefs) -> Value {
    let pol = |x: Option<Policy>| x.map_or("", Policy::as_str);
    json!({
        "sub": pol(p.sub), "dual": pol(p.dual), "dub": pol(p.dub),
        "hardsub": pol(p.hardsub), "cinema": pol(p.cinema),
        "codecs": p.codecs, "bit_depths": p.bit_depths, "sources": p.sources,
    })
}

fn media_json(m: &MediaConfig) -> Value {
    let series: Vec<Value> = m
        .series
        .iter()
        .map(|(id, p)| json!({"series_id": id, "prefs": prefs_json(p)}))
        .collect();
    json!({"global": prefs_json(&m.global), "series": series})
}

fn ranking_json(rk: &Ranking) -> Value {
    let criteria: Vec<&str> = rk.criteria.iter().map(|c| c.as_str()).collect();
    json!({
        "criteria": criteria,
        "resolutions": rk.resolutions,
        "media": rk.media.as_ref().map(media_json),
    })
}

fn rule_json(r: &StoredRule) -> Value {
    let conds: Vec<Value> = r
        .conditions
        .iter()
        .map(|c| json!({"field": c.field, "op": c.op, "value": c.value}))
        .collect();
    json!({
        "id": r.id, "name": r.name, "enabled": r.enabled, "priority": r.priority,
        "action": r.action, "match": r.match_mode, "scope": r.scope, "conditions": conds,
    })
}

fn rules_json(rs: &[StoredRule]) -> Value {
    Value::Array(rs.iter().map(rule_json).collect())
}

/// Go's JSON with a nil `series` map written as `[]` (see the module comment).
fn norm(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| {
                    let x = if k == "series" && x.is_null() && m.contains_key("global") {
                        json!([])
                    } else {
                        norm(x)
                    };
                    (k.clone(), x)
                })
                .collect(),
        ),
        _ => v.clone(),
    }
}

/// A preset name of a `preset_matches` / `detect_preset` row: Go's `""` acts as `Custom`.
fn preset_arg(name: &str) -> Preset {
    Preset::parse(name).unwrap_or_else(|| {
        assert_eq!(name, "", "unexpected preset {name:?}");
        Preset::Custom
    })
}

/// A language name: Go's unknown names act as `Custom`.
fn language_arg(name: &str) -> Language {
    Language::parse(name).unwrap_or(Language::Custom)
}

#[test]
fn defaults() {
    let o = oracle();
    let d = &o["defaults"];
    assert_eq!(rules_json(&rules::default_rules()), d["default_rules"]);
    let res = strs(&d["test_prefs"]["resolution"]);
    assert_eq!(
        ranking_json(&rules::default_ranking(&res)),
        norm(&d["default_ranking"])
    );
    assert_eq!(
        ranking_json(&rules::default_ranking(&[])),
        norm(&d["default_ranking_nil"])
    );
    assert_eq!(
        ranking_json(&Ranking::default().with_media()),
        norm(&d["with_media_empty"])
    );
    assert_eq!(
        prefs_json(&MediaPrefs::defaults()),
        d["default_media_prefs"]
    );
    let names = |v: Vec<&str>| Value::from(v);
    assert_eq!(
        names(Policy::ALL.iter().map(|p| p.as_str()).collect()),
        d["policies"]
    );
    assert_eq!(
        names(Preset::CHOICES.iter().map(|p| p.as_str()).collect()),
        d["presets"]
    );
    assert_eq!(
        names(Language::CHOICES.iter().map(|l| l.as_str()).collect()),
        d["languages"]
    );
    assert_eq!(names(rules::fields()), d["fields"]);
    assert_eq!(rules::SETTING_RANKING, d["setting_ranking"]);
    assert_eq!(rules::SETTING_PRESET, d["setting_preset"]);
    assert_eq!(
        u64::from(rules::MIN_SEEDERS),
        d["config_min_seeders"].as_u64().expect("min seeders")
    );
    assert_eq!(
        Preferences::default().resolution,
        strs(&d["config_default_resolution"])
    );
    for p in Policy::ALL {
        assert_eq!(Policy::parse(p.as_str()), Some(p));
    }
    for c in Criterion::ALL {
        assert_eq!(Criterion::parse(c.as_str()), Some(c));
    }
    let criteria: Vec<&str> = Criterion::ALL.iter().map(|c| c.as_str()).collect();
    assert_eq!(Value::from(criteria), d["default_ranking"]["criteria"]);
}

#[test]
fn ranking_validate() {
    let o = oracle();
    let mut unknown = 0;
    for r in rows(&o, "ranking_validate") {
        let go = r["error"].as_str().expect("error");
        let Some(rk) = ranking(&r["ranking"]) else {
            assert_ne!(go, "", "{r}: Go must reject an unknown name");
            unknown += 1;
            continue;
        };
        assert_eq!(err_text(rk.validate()), go, "{r}");
    }
    assert_eq!(unknown, 6, "ranking_validate rows with an unknown name");
}

#[test]
fn classify() {
    let o = oracle();
    let infos: Vec<Info> = rows(&o, "probes")
        .iter()
        .map(|p| info(&p["info"]))
        .collect();
    for r in rows(&o, "classify") {
        let p = prefs(&r["prefs"]).expect("prefs");
        let i = usize::try_from(u(&r["probe"])).expect("probe");
        let mc = p.classify(&infos[i]);
        let w = &r["result"];
        let what = format!("{r}");
        let scores = [mc.audio, mc.subs, mc.codec, mc.depth, mc.source];
        let want: Vec<u32> = ["audio", "subs", "codec", "depth", "source"]
            .iter()
            .map(|k| u(&w[*k]))
            .collect();
        assert_eq!(scores.to_vec(), want, "scores: {what}");
        let whys = [
            &mc.audio_why,
            &mc.subs_why,
            &mc.codec_why,
            &mc.depth_why,
            &mc.source_why,
        ];
        let want: Vec<String> = [
            "audio_why",
            "subs_why",
            "codec_why",
            "depth_why",
            "source_why",
        ]
        .iter()
        .map(|k| s(&w[*k]))
        .collect();
        assert_eq!(whys.map(String::as_str).to_vec(), want, "whys: {what}");
        assert_eq!(mc.reject.unwrap_or_default(), w["reject"], "reject: {what}");
    }
}

#[test]
fn media_merge() {
    let o = oracle();
    for r in rows(&o, "media_merge") {
        let a = prefs(&r["a"]).expect("a");
        let b = prefs(&r["b"]).expect("b");
        assert_eq!(prefs_json(&a.merge(&b)), r["result"], "{r}");
        assert_eq!(b.is_zero(), r["b_is_zero"], "{r}");
    }
}

#[test]
fn media_validate() {
    let o = oracle();
    let mut unknown = 0;
    for r in rows(&o, "media_prefs_validate") {
        let go = r["error"].as_str().expect("error");
        let Some(p) = prefs(&r["prefs"]) else {
            assert_ne!(go, "", "{r}: Go must reject an unknown policy");
            unknown += 1;
            continue;
        };
        assert_eq!(err_text(p.validate()), go, "{r}");
    }
    assert_eq!(
        unknown, 5,
        "media_prefs_validate rows with an unknown policy"
    );
    unknown = 0;
    for r in rows(&o, "media_config_validate") {
        let go = r["error"].as_str().expect("error");
        let Some(m) = media(&r["media"]) else {
            assert_ne!(go, "", "{r}: Go must reject an unknown policy");
            unknown += 1;
            continue;
        };
        assert_eq!(err_text(m.validate()), go, "{r}");
    }
    assert_eq!(
        unknown, 1,
        "media_config_validate rows with an unknown policy"
    );
}

#[test]
fn media_for() {
    let o = oracle();
    let mut skipped = 0;
    for r in rows(&o, "media_for") {
        let Some(m) = media(&r["media"]) else {
            skipped += 1;
            continue;
        };
        let id = r["series_id"].as_i64().expect("series_id");
        assert_eq!(prefs_json(&m.for_series(id)), r["result"], "{r}");
    }
    assert_eq!(skipped, 6, "media_for rows with an unknown policy");
}

#[test]
fn presets() {
    let o = oracle();
    let mut unknown = 0;
    for r in rows(&o, "presets") {
        let name = s(&r["preset"]);
        let p = Preset::parse(&name).unwrap_or_else(|| {
            unknown += 1;
            Preset::Custom
        });
        if p != Preset::Custom {
            assert_eq!(p.as_str(), name);
        }
        let prefs = preferences(&r["prefs"]);
        let what = format!("{r}");
        let valid = Preset::parse(&name).is_some_and(Preset::valid);
        assert_eq!(valid, b(&r["valid"]), "{what}");
        assert_eq!(p.title(), r["title"], "{what}");
        assert_eq!(p.summary(), r["summary"], "{what}");
        assert_eq!(p.resolutions(&prefs), strs(&r["resolutions"]), "{what}");
        assert_eq!(p.max_episode_size(), r["max_episode_size"], "{what}");
    }
    assert_eq!(unknown, 9, "preset rows with a name Go does not know");
}

type Setup = (Vec<StoredRule>, Ranking, Preferences);

fn setups(o: &Value) -> BTreeMap<String, Setup> {
    rows(o, "setups")
        .iter()
        .map(|r| {
            let rs = r["rules"]
                .as_array()
                .expect("rules")
                .iter()
                .map(stored_rule)
                .collect();
            let rk = ranking(&r["ranking"]).expect("ranking");
            (s(&r["name"]), (rs, rk, preferences(&r["prefs"])))
        })
        .collect()
}

#[test]
fn preset_detection() {
    let o = oracle();
    let su = setups(&o);
    for r in rows(&o, "preset_matches") {
        let (rs, rk, prefs) = &su[r["setup"].as_str().expect("setup")];
        let p = preset_arg(r["preset"].as_str().expect("preset"));
        assert_eq!(p.matches(rs, rk, prefs), b(&r["result"]), "{r}");
    }
    for r in rows(&o, "detect_preset") {
        let (rs, rk, prefs) = &su[r["setup"].as_str().expect("setup")];
        let p = preset_arg(r["preset"].as_str().expect("preset"));
        assert_eq!(
            rules::detect_preset(p, rs, rk, prefs).as_str(),
            r["result"],
            "{r}"
        );
    }
}

#[test]
fn apply_preset() {
    let o = oracle();
    let su = setups(&o);
    for r in rows(&o, "apply_preset") {
        let (rs, rk, prefs) = &su[r["setup"].as_str().expect("setup")];
        let p = Preset::parse(r["preset"].as_str().expect("preset")).expect("preset");
        let cur = Preset::parse(r["current"].as_str().expect("current")).expect("current");
        let what = format!("{} {} {}", r["preset"], r["current"], r["setup"]);
        let (out, nrk, rebuilt) = rules::apply_preset(p, cur, rs, rk, prefs);
        assert_eq!(rules_json(&out), r["out_rules"], "rules: {what}");
        assert_eq!(
            ranking_json(&nrk),
            norm(&r["out_ranking"]),
            "ranking: {what}"
        );
        assert_eq!(rebuilt, b(&r["rebuilt"]), "rebuilt: {what}");
    }
}

#[test]
fn languages() {
    let o = oracle();
    for r in rows(&o, "languages") {
        let name = s(&r["language"]);
        let l = language_arg(&name);
        if let Some(p) = Language::parse(&name) {
            assert_eq!(p.as_str(), name);
        }
        assert_eq!(l.title(), r["title"], "{r}");
        assert_eq!(l.summary(), r["summary"], "{r}");
        let (sub, dual, dub) = l.prefs();
        assert_eq!(
            [sub.as_str(), dual.as_str(), dub.as_str()].to_vec(),
            strs(&r["prefs"]),
            "{r}"
        );
    }
    assert!(Language::parse("Dub").is_none());
    let mut skipped = 0;
    for r in rows(&o, "detect_language") {
        let got = if r["media"].is_null() {
            rules::detect_language(None)
        } else {
            let Some(m) = media(&r["media"]) else {
                skipped += 1;
                continue;
            };
            rules::detect_language(Some(&m))
        };
        assert_eq!(got.as_str(), r["result"], "{r}");
    }
    assert_eq!(skipped, 1, "detect_language rows with an unknown policy");
    for r in rows(&o, "apply_language") {
        let rk = ranking(&r["ranking"]).expect("ranking");
        let l = language_arg(r["language"].as_str().expect("language"));
        let got = rules::apply_language(&rk, l);
        assert_eq!(ranking_json(&got), norm(&r["result"]), "{r}");
    }
}
