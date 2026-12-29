//! The rules engine, ported from mimamori v0.1.0 (`internal/rules`: `engine.go`, `rank.go`,
//! `quality.go`). Every row of the `new`, `evaluate`, `groups`, `group_rank`,
//! `resolution_rank`, `locks`, `compare_quality` and `ordinal` sections of
//! `testdata/go-oracle/rules.json` must give what mimamori's Go code gives (its README says
//! how the file was made). `engines`, `sets` and `infos` are inputs.
//!
//! Intended differences from Go, and only these:
//! - The ones `rules_conditions.rs` and `rules_presets.rs` list: a regex error matches Go's
//!   only up to `error parsing regexp`; a `new` row whose ranking holds a criterion or policy
//!   name Rust cannot hold (`"age"`, `"Group"`, `""`, `"hate"`) only checks that Go reports
//!   an error (the count is asserted); Go's nil `series` map is an empty map.
//! - `group_rank` returns `None` for a group on no list where Go returns `1 << 30` and
//!   false; `compare_quality` returns an `Ordering` where Go returns -1, 0 or 1; `off_lock`
//!   returns the locked group only when the group is off it.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::PathBuf;

use mimamori_core::recognition::{Match, Method};
use mimamori_core::release::{Audio, Codec, Episodes, Info, Kind, Source, Subs};
use mimamori_core::rules::{
    self, BlockedRelease, Candidate, Criterion, Engine, GroupLock, GroupPriority, Local,
    LockOrigin, MediaConfig, MediaPrefs, Policy, Ranking, Release, RuleCondition, Series,
    StoredRule,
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

/// Unix seconds of an RFC 3339 UTC time as the oracle writes it (`2026-10-11T12:00:00Z`).
fn unix(s: &str) -> i64 {
    let b = s.as_bytes();
    assert!(s.len() == 20 && b[19] == b'Z', "unexpected time {s}");
    let num = |r: std::ops::Range<usize>| s[r].parse::<i64>().expect("time digits");
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    // Days from civil (Howard Hinnant).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + num(11..13) * 3600 + num(14..16) * 60 + num(17..19)
}

fn groups(v: &Value) -> Vec<GroupPriority> {
    v.as_array()
        .expect("groups")
        .iter()
        .map(|g| GroupPriority {
            group: s(&g["group"]),
            rank: i32::try_from(g["rank"].as_i64().expect("rank")).expect("i32"),
            series_id: g["series_id"].as_i64().expect("series_id"),
        })
        .collect()
}

fn stored_rules(v: &Value) -> Vec<StoredRule> {
    v.as_array()
        .expect("rules")
        .iter()
        .map(stored_rule)
        .collect()
}

/// The engine of an `engines` row, built as the generator does.
fn engine(v: &Value) -> Engine {
    let name = s(&v["name"]);
    let rk = ranking(&v["ranking"]).unwrap_or_else(|| panic!("{name}: ranking"));
    let mut e = Engine::new(&stored_rules(&v["rules"]), &groups(&v["groups"]), &rk)
        .unwrap_or_else(|err| panic!("{name}: {err}"));
    let locks: BTreeMap<i64, GroupLock> = v["locks"]
        .as_array()
        .expect("locks")
        .iter()
        .map(|l| {
            let origin = l["origin"].as_str().expect("origin");
            let lock = GroupLock {
                group: s(&l["group"]),
                origin: LockOrigin::parse(origin).unwrap_or_else(|| panic!("origin {origin}")),
            };
            (l["series_id"].as_i64().expect("series_id"), lock)
        })
        .collect();
    if !locks.is_empty() {
        e = e.with_group_locks(locks);
    }
    let mut blocked: BTreeMap<i64, BTreeMap<String, BlockedRelease>> = BTreeMap::new();
    for x in v["blocked"].as_array().expect("blocked") {
        let b = BlockedRelease {
            title: s(&x["title"]),
            blocked_at: unix(x["blocked_at"].as_str().expect("blocked_at")),
            blocked_by: s(&x["blocked_by"]),
        };
        blocked
            .entry(x["series_id"].as_i64().expect("series_id"))
            .or_default()
            .insert(s(&x["info_hash"]), b);
    }
    if !blocked.is_empty() {
        e = e.with_blocked(blocked);
    }
    e
}

fn engines(o: &Value) -> BTreeMap<String, Engine> {
    rows(o, "engines")
        .iter()
        .map(|v| (s(&v["name"]), engine(v)))
        .collect()
}

fn sets(o: &Value) -> BTreeMap<String, Vec<Candidate>> {
    rows(o, "sets")
        .iter()
        .map(|v| {
            let cands = v["candidates"]
                .as_array()
                .expect("candidates")
                .iter()
                .map(candidate)
                .collect();
            (s(&v["name"]), cands)
        })
        .collect()
}

/// Checks an error against Go's: a regex error by the text before `error parsing regexp`,
/// anything else exactly.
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
fn new() {
    let o = oracle();
    let mut unknown = 0;
    for r in rows(&o, "new") {
        let go = r["error"].as_str().expect("error");
        let Some(rk) = ranking(&r["ranking"]) else {
            assert_ne!(go, "", "{r}: Go must reject an unknown name");
            unknown += 1;
            continue;
        };
        let what = format!("{r}");
        match Engine::new(&stored_rules(&r["rules"]), &groups(&r["groups"]), &rk) {
            Ok(_) => assert_eq!(go, "", "{what}: want an error"),
            Err(e) => assert_error(&what, go, &e.to_string()),
        }
    }
    assert_eq!(unknown, 6, "new rows with an unknown name");
}

#[test]
fn evaluate() {
    let o = oracle();
    let es = engines(&o);
    let ss = sets(&o);
    for r in rows(&o, "evaluate") {
        let (en, sn) = (s(&r["engine"]), s(&r["set"]));
        let got = es[&en].evaluate(&ss[&sn]);
        let want = r["results"].as_array().expect("results");
        assert_eq!(got.len(), want.len(), "{en} {sn}");
        for (i, (g, w)) in got.iter().zip(want).enumerate() {
            let what = format!("engine {en} set {sn} candidate {i}");
            let wb = &w["bucket"];
            assert_eq!(
                g.bucket.series_id,
                wb["series_id"].as_i64().expect("id"),
                "{what}"
            );
            assert_eq!(g.bucket.has_episodes, b(&wb["has_episodes"]), "{what}");
            assert!(
                g.bucket.first.to_bits() == wb["first"].as_f64().expect("first").to_bits()
                    && g.bucket.last.to_bits() == wb["last"].as_f64().expect("last").to_bits(),
                "{what}: bucket {:?}",
                g.bucket
            );
            assert_eq!(g.bucket.batch, b(&wb["batch"]), "{what}");
            assert_eq!(g.accepted, b(&w["accepted"]), "{what}");
            assert_eq!((g.rank, g.of), (u(&w["rank"]), u(&w["of"])), "{what}");
            assert_eq!(g.verdict().as_str(), w["verdict"], "{what}");
            assert_eq!(g.reasons, strs(&w["reasons"]), "{what}");
        }
    }
}

#[test]
fn queries() {
    let o = oracle();
    let es = engines(&o);
    for r in rows(&o, "groups") {
        let id = r["series_id"].as_i64().expect("series_id");
        assert_eq!(es[&s(&r["engine"])].groups(id), strs(&r["result"]), "{r}");
    }
    for r in rows(&o, "group_rank") {
        let id = r["series_id"].as_i64().expect("series_id");
        let got = es[&s(&r["engine"])].group_rank(id, &s(&r["group"]));
        let want = b(&r["listed"]).then(|| u(&r["rank"]));
        assert_eq!(got, want, "{r}");
    }
    for r in rows(&o, "resolution_rank") {
        let e = &es[&s(&r["engine"])];
        assert_eq!(e.resolution_rank(u(&r["height"])), u(&r["rank"]), "{r}");
        let n = r["resolutions"].as_u64().expect("resolutions");
        assert_eq!(u64::try_from(e.resolutions()).expect("u64"), n, "{r}");
    }
    for r in rows(&o, "locks") {
        let e = &es[&s(&r["engine"])];
        let id = r["series_id"].as_i64().expect("series_id");
        let locked = b(&r["locked_ok"]).then(|| s(&r["locked_group"]));
        assert_eq!(e.locked_group(id).map(str::to_owned), locked, "{r}");
        let off = b(&r["off"]).then(|| s(&r["off_locked"]));
        assert_eq!(
            e.off_lock(id, &s(&r["group"])).map(str::to_owned),
            off,
            "{r}"
        );
    }
}

#[test]
fn compare_quality() {
    let o = oracle();
    let es = engines(&o);
    let infos: BTreeMap<String, Info> = rows(&o, "infos")
        .iter()
        .map(|r| (s(&r["name"]), info(&r["info"])))
        .collect();
    for r in rows(&o, "compare_quality") {
        let e = &es[&s(&r["engine"])];
        let id = r["series_id"].as_i64().expect("series_id");
        let (d, why) = e.compare_quality(id, &infos[&s(&r["a"])], &infos[&s(&r["b"])]);
        let want = r["d"].as_i64().expect("d").cmp(&0);
        assert_eq!((d, why.as_str()), (want, s(&r["why"]).as_str()), "{r}");
        if d == Ordering::Equal {
            assert_eq!(why, "", "{r}");
        }
    }
}

#[test]
fn ordinal() {
    let o = oracle();
    for r in rows(&o, "ordinal") {
        assert_eq!(rules::ordinal(u(&r["input"])), r["result"], "{r}");
    }
}
