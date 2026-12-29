//! Rule conditions, ported from mimamori v0.1.0 (`internal/rules`: `candidate.go`, `rule.go`).
//! Every row of the `fields`, `parse_resolution`, `format_resolution`, `parse_size`,
//! `format_size`, `conditions`, `rule_match` and `compile` sections of
//! `testdata/go-oracle/rules.json` must give what mimamori's Go code gives (its README says
//! how the file was made). `probes` are the candidates the conditions and rules run on.
//!
//! Intended differences from Go, and only these:
//! - A regex that does not compile is an error in both, but the text after the field
//!   (`field "release.title": `, Go's `error parsing regexp: ...`) is the regex crate's.
//!   Whether a regex compiles must agree with Go (`x{1001}` and `a++` are errors there).
//! - A number or size value Go's `strconv.ParseFloat` reads but Rust's `f64` parser does
//!   not (`1_0`, `1_000`, the hex float `0x1p4`) is an error in Rust: `field "<f>": bad number
//!   "<v>"` for a condition, `bad size "<v>"` for `parse_size`. See `go_only_number`.
//! - `format_resolution` takes a `u32`: Go's row for `-1` is skipped.
//! - Two probes carry Go's empty `match.method` (a hand-built zero `Match`; identification
//!   always sets one). Rust has no empty method: they get `Method::None`, which reads `none`,
//!   so the `match.method` condition results of those two probes are skipped.

use std::fmt::Display;
use std::path::PathBuf;

use mimamori_core::recognition::{Match, Method};
use mimamori_core::release::{Audio, Codec, Episodes, Info, Kind, Source, Subs};
use mimamori_core::rules::{
    self, Candidate, Condition, Local, Op, Release, Rule, RuleCondition, Series, StoredRule,
};
use serde_json::Value;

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

const METHODS: [Method; 11] = [
    Method::None,
    Method::Merged,
    Method::Exact,
    Method::Season,
    Method::Sequel,
    Method::Pin,
    Method::Ignored,
    Method::Fuzzy,
    Method::Folder,
    Method::Contents,
    Method::Relations,
];

/// Go's empty method (a hand-built zero `Match`) is `Method::None` (see the module comment).
fn method(name: &str) -> Method {
    if name.is_empty() {
        Method::None
    } else {
        pick(&METHODS, name)
    }
}

/// A candidate from the oracle's candidate object (`probes`, `sets`).
fn candidate(v: &Value) -> Candidate {
    let r = &v["release"];
    let m = &v["match"];
    Candidate {
        release: Release {
            source: s(&r["source"]),
            info_hash: s(&r["info_hash"]),
            title: s(&r["title"]),
            category: s(&r["category"]),
            size: r["size"].as_u64().expect("size"),
            seeders: u(&r["seeders"]),
            leechers: u(&r["leechers"]),
            downloads: u(&r["downloads"]),
            trusted: b(&r["trusted"]),
            remake: b(&r["remake"]),
        },
        info: info(&v["info"]),
        matched: Match {
            series_id: m["series_id"].as_i64().expect("series_id"),
            episodes: episodes(&m["episodes"]),
            confidence: m["confidence"].as_f64().expect("confidence"),
            method: method(m["method"].as_str().expect("method")),
            identified: b(&m["identified"]),
            ..Match::default()
        },
        series: v["series"].as_object().map(|_| {
            let x = &v["series"];
            Series {
                id: x["id"].as_i64().expect("id"),
                title_romaji: s(&x["title_romaji"]),
                format: s(&x["format"]),
                airing_status: s(&x["airing_status"]),
                list_status: s(&x["list_status"]),
                episodes: x["episodes"]
                    .as_u64()
                    .map(|n| u32::try_from(n).expect("u32")),
                progress: u(&x["progress"]),
            }
        }),
        local: v["local"].as_object().map(|_| {
            let x = &v["local"];
            Local {
                group: s(&x["group"]),
                resolution: u(&x["resolution"]),
                version: u(&x["version"]),
            }
        }),
        seeders_unknown: b(&v["seeders_unknown"]),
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

fn probes(o: &Value) -> Vec<Candidate> {
    rows(o, "probes").iter().map(candidate).collect()
}

/// A value Go's `ParseFloat` reads and Rust's does not (see the module comment).
fn go_only_number(v: &str) -> bool {
    let t = v.trim().trim_start_matches(['+', '-']).to_ascii_lowercase();
    v.contains('_') || t.starts_with("0x")
}

/// Checks an error against Go's: a regex error by presence and the text before
/// `error parsing regexp`, anything else exactly.
fn assert_error(what: &str, go: &str, rust: &str) {
    if let Some(i) = go.find("error parsing regexp: ") {
        assert!(
            rust.starts_with(&go[..i]),
            "{what}: want prefix {:?}, got {rust:?}",
            &go[..i]
        );
        return;
    }
    assert_eq!(rust, go, "{what}");
}

#[test]
fn fields() {
    let o = oracle();
    let r = rows(&o, "fields");
    let names: Vec<String> = r.iter().map(|x| s(&x["field"])).collect();
    assert_eq!(rules::fields(), names, "fields(), sorted");
    for x in r {
        let name = s(&x["field"]);
        let f = rules::field(&name).unwrap_or_else(|| panic!("field {name}"));
        assert_eq!(f.kind.as_str(), x["kind"], "{name} kind");
        assert_eq!(f.size, b(&x["size"]), "{name} size");
        let ops: Vec<&str> = f.kind.ops().iter().map(|op| op.as_str()).collect();
        assert_eq!(ops, strs(&x["ops"]), "{name} ops");
        for op in f.kind.ops() {
            assert_eq!(Op::parse(op.as_str()), Some(*op));
        }
    }
    assert!(rules::field("Release.Title").is_none());
    assert!(Op::parse("EQ").is_none());
}

#[test]
fn resolutions() {
    let o = oracle();
    for r in rows(&o, "parse_resolution") {
        let input = s(&r["input"]);
        match rules::parse_resolution(&input) {
            Ok(n) => {
                assert_eq!(r["error"], "", "{input:?} must fail");
                assert_eq!(u64::from(n), r["result"].as_u64().expect("n"), "{input:?}");
            }
            Err(e) => assert_eq!(e.to_string(), r["error"], "{input:?}"),
        }
    }
    let mut checked = 0;
    for r in rows(&o, "format_resolution") {
        let Some(h) = r["input"].as_u64() else {
            continue; // Go's -1: a u32 has none.
        };
        let h = u32::try_from(h).expect("u32");
        assert_eq!(rules::format_resolution(h), r["result"], "{h}");
        checked += 1;
    }
    assert!(checked >= 6, "format_resolution rows checked: {checked}");
}

#[test]
fn sizes() {
    let o = oracle();
    let mut go_only = 0;
    for r in rows(&o, "parse_size") {
        let input = s(&r["input"]);
        let go_err = r["error"].as_str().expect("error");
        let got = rules::parse_size(&input);
        if go_err.is_empty() && go_only_number(&input) {
            let e = got.expect_err("Go-only number must be an error");
            assert_eq!(e.to_string(), format!("bad size {input:?}"), "{input:?}");
            go_only += 1;
            continue;
        }
        match got {
            Ok(n) => {
                assert_eq!(go_err, "", "{input:?} must fail");
                let want = r["result"].as_f64().expect("result");
                assert!(n.to_bits() == want.to_bits(), "{input:?}: {n} != {want}");
            }
            Err(e) => assert_eq!(e.to_string(), go_err, "{input:?}"),
        }
    }
    assert_eq!(go_only, 1, "parse_size rows Go reads and Rust rejects");
    for r in rows(&o, "format_size") {
        let n = r["input"].as_f64().expect("input");
        assert_eq!(rules::format_size(n), r["result"], "{n}");
    }
}

#[test]
fn conditions() {
    let o = oracle();
    let ps = probes(&o);
    let no_method: Vec<bool> = rows(&o, "probes")
        .iter()
        .map(|p| p["match"]["method"] == "")
        .collect();
    let (mut go_only, mut skipped) = (0, 0);
    for r in rows(&o, "conditions") {
        let c = condition(&r["condition"]);
        let what = format!("{c:?}");
        let go_err = r["error"].as_str().expect("error");
        let got = Condition::compile(&c);
        if go_err.is_empty()
            && rules::field(&c.field).is_some_and(|f| f.kind.as_str() == "number")
            && go_only_number(&c.value)
        {
            let e = got.expect_err("Go-only number must be an error");
            let want = format!("field {:?}: bad number {:?}", c.field, c.value);
            assert_eq!(e.to_string(), want, "{what}");
            go_only += 1;
            continue;
        }
        let cc = match got {
            Ok(cc) => cc,
            Err(e) => {
                assert_ne!(go_err, "", "{what}: Go compiles it, Rust says {e}");
                assert_error(&what, go_err, &e.to_string());
                continue;
            }
        };
        assert_eq!(go_err, "", "{what}: want an error");
        let results = r["results"].as_array().expect("results");
        assert_eq!(results.len(), ps.len(), "{what}");
        for (i, (want, p)) in results.iter().zip(&ps).enumerate() {
            if c.field == "match.method" && no_method[i] {
                skipped += 1;
                continue;
            }
            assert_eq!(cc.eval(p), b(&want["matches"]), "{what} probe {i}");
            assert_eq!(cc.describe(p), want["describe"], "{what} probe {i}");
        }
    }
    assert_eq!(go_only, 6, "condition rows Go reads and Rust rejects");
    assert_eq!(
        skipped, 32,
        "match.method results of the probes without a method"
    );
}

#[test]
fn rule_match() {
    let o = oracle();
    let ps = probes(&o);
    for r in rows(&o, "rule_match") {
        let sr = stored_rule(&r["rule"]);
        let rule = Rule::compile(&sr).unwrap_or_else(|e| panic!("{sr:?}: {e}"));
        let results = r["results"].as_array().expect("results");
        assert_eq!(results.len(), ps.len());
        for (i, (want, p)) in results.iter().zip(&ps).enumerate() {
            let what = format!("{} probe {i}", sr.name);
            assert_eq!(rule.in_scope(p), b(&want["in_scope"]), "{what} in_scope");
            let (ok, why) = rule.matches(p);
            assert_eq!(ok, b(&want["matches"]), "{what} matches");
            assert_eq!(why, strs(&want["why"]), "{what} why");
        }
    }
}

#[test]
fn compile() {
    let o = oracle();
    for r in rows(&o, "compile") {
        let sr = stored_rule(&r["rule"]);
        let what = format!("{sr:?}");
        let go_err = r["error"].as_str().expect("error");
        let validated = rules::validate(&sr).err().map(|e| e.to_string());
        match Rule::compile(&sr) {
            Ok(rule) => {
                assert_eq!(go_err, "", "{what}: want an error");
                assert_eq!(validated, None, "{what}: validate");
                let c = &r["compiled"];
                assert_eq!(rule.match_mode.as_str(), c["match"], "{what}");
                let scope: Vec<i64> = c["scope"]
                    .as_array()
                    .expect("scope")
                    .iter()
                    .map(|x| x.as_i64().expect("id"))
                    .collect();
                assert_eq!(rule.scope, scope, "{what}");
                assert_eq!(rule.action.as_str(), sr.action, "{what}");
                assert_eq!(
                    (rule.id, &rule.name, rule.enabled, rule.priority),
                    (sr.id, &sr.name, sr.enabled, sr.priority),
                    "{what}"
                );
            }
            Err(e) => {
                assert_ne!(go_err, "", "{what}: Go compiles it, Rust says {e}");
                assert_error(&what, go_err, &e.to_string());
                assert_eq!(validated, Some(e.to_string()), "{what}: validate");
            }
        }
    }
}
