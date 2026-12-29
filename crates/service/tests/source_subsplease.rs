//! The `SubsPlease` source's pure parts (#95, step 8), ported from mimamori v0.1.0
//! `internal/source/subsplease` (`subsplease.go`, `feed.go`, `schedule.go`, `adapter.go`).
//! Every row of `testdata/go-oracle/source_subsplease.json` must give Go's output: `New`'s
//! defaults and errors (`Client::new`, `resolved`), `feedURL` and the schedule URL with the
//! cache key, `parseFeed`, `parseSchedule`, `fromStore` (`source::Release::from_stored`) and
//! `isProtectionPage`. `common/source_http.rs` says how texts, the User-Agent and `pub_date`
//! are compared. There are no intended differences from Go.
//!
//! Option mappings (not differences): Go's negative `CacheTTL` is `cache_ttl: None`, its
//! negative `MaxRetries` is `max_retries: Some(0)`, and zero or negative durations are
//! `Duration::ZERO` (both mean "the default").

#[path = "common/fake_http.rs"]
mod fake_http;
#[path = "common/source_http.rs"]
mod source_http;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use mimamori_service::source::subsplease::{self, Client, Options, Resolved, ScheduleEntry};
use mimamori_service::source::{Capabilities, Release, is_protection_page};
use serde_json::{Value, json};
use source_http::{
    assert_none, cache_ttl, dur, int, max_retries, oracle, release_json, releases_json,
    resolved_cache_ttl, resolved_retries, s, same_error, stored, strip, user_agent,
};

const SECTIONS: [(&str, usize); 6] = [
    ("new", 28),
    ("feed_url", 28),
    ("parse_feed", 104),
    ("parse_schedule", 21),
    ("from_store", 3),
    ("protection_page", 4),
];

fn rows<'a>(file: &'a Value, section: &str) -> &'a [Value] {
    file[section]
        .as_array()
        .unwrap_or_else(|| panic!("section {section}"))
}

/// A string option that Go leaves out when it is empty.
fn opt<'a>(o: &'a Value, k: &str) -> &'a str {
    o.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn options(o: &Value) -> Options {
    Options {
        base_url: s(o, "base_url").to_owned(),
        resolution: opt(o, "resolution").to_owned(),
        min_interval: dur(int(o, "min_interval_ns")),
        cache_ttl: cache_ttl(int(o, "cache_ttl_ns")),
        max_retries: max_retries(int(o, "max_retries")),
        backoff: dur(int(o, "backoff_ns")),
        user_agent: s(o, "user_agent").to_owned(),
        ..Options::production()
    }
}

fn body(r: &Value) -> Vec<u8> {
    match r.get("body_b64") {
        Some(b) => STANDARD
            .decode(b.as_str().expect("body_b64"))
            .expect("base64"),
        None => s(r, "body").as_bytes().to_vec(),
    }
}

fn schedule_json(es: &[ScheduleEntry]) -> Value {
    Value::Array(
        es.iter()
            .map(
                |e| json!({"title": e.title, "page": e.page, "weekday": e.weekday, "time": e.time}),
            )
            .collect(),
    )
}

#[test]
fn every_section_is_covered() {
    let file = oracle("source_subsplease.json");
    for (section, n) in SECTIONS {
        assert_eq!(rows(&file, section).len(), n, "rows of {section}");
    }
    assert_eq!(
        file.as_object().expect("object").len(),
        SECTIONS.len(),
        "sections"
    );
}

#[test]
fn new_matches_go() {
    let file = oracle("source_subsplease.json");
    let rows = rows(&file, "new");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let want_err = s(r, "error");
        match Client::new(options(&r["options"])) {
            Ok(_) if !want_err.is_empty() => {
                bad.push(format!("{c}: built a client, want error {want_err:?}"));
            }
            Ok(cl) => {
                let w = &r["resolved"];
                let want = Resolved {
                    base_url: s(w, "base_url").to_owned(),
                    resolution: s(w, "resolution").to_owned(),
                    min_interval: dur(int(w, "min_interval_ns")),
                    cache_ttl: resolved_cache_ttl(int(w, "cache_ttl_ns")),
                    max_retries: resolved_retries(int(w, "max_retries")),
                    backoff: dur(int(w, "backoff_ns")),
                    user_agent: user_agent(s(w, "user_agent")),
                };
                if *cl.resolved() != want {
                    bad.push(format!(
                        "{c}: resolved\n  got  {:?}\n  want {want:?}",
                        cl.resolved()
                    ));
                }
            }
            Err(e) => {
                if e.to_string() != want_err {
                    bad.push(format!("{c}: error {e:?} ({e}), want {want_err:?}"));
                }
            }
        }
    }
    assert_none("new", &bad, rows.len());
}

#[test]
fn feed_url_matches_go() {
    let file = oracle("source_subsplease.json");
    let rows = rows(&file, "feed_url");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let cl = Client::new(Options {
            base_url: s(r, "base_url").to_owned(),
            resolution: s(r, "resolution").to_owned(),
            ..Options::production()
        })
        .unwrap_or_else(|e| panic!("{c}: {e}"));
        for (what, got, want) in [
            ("feed url", cl.feed_url(), s(r, "url")),
            ("schedule url", cl.schedule_url(), s(r, "schedule_url")),
            (
                "cache key",
                subsplease::cache_key(s(r, "url")),
                s(r, "cache_key"),
            ),
        ] {
            if got != want {
                bad.push(format!("{c}: {what} {got}, want {want}"));
            }
        }
    }
    assert_none("feed_url", &bad, rows.len());
}

#[test]
fn parse_feed_matches_go() {
    let file = oracle("source_subsplease.json");
    let rows = rows(&file, "parse_feed");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let want_err = s(r, "error");
        match subsplease::parse_feed(&body(r)) {
            Ok(rels) if want_err.is_empty() => {
                let got = releases_json(&rels);
                if got != strip(&r["releases"]) {
                    bad.push(format!(
                        "{c}: releases\n  got  {got}\n  want {}",
                        strip(&r["releases"])
                    ));
                }
            }
            Ok(rels) => bad.push(format!(
                "{c}: {} releases, want error {want_err:?}",
                rels.len()
            )),
            Err(e) if want_err.is_empty() => bad.push(format!("{c}: unexpected error {e}")),
            Err(e) => {
                if !same_error(&e, want_err) {
                    bad.push(format!("{c}: error {e:?} ({e}), want {want_err:?}"));
                }
            }
        }
    }
    assert_none("parse_feed", &bad, rows.len());
}

#[test]
fn parse_schedule_matches_go() {
    let file = oracle("source_subsplease.json");
    let rows = rows(&file, "parse_schedule");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let want_err = s(r, "error");
        match subsplease::parse_schedule(s(r, "body").as_bytes()) {
            Ok(es) if want_err.is_empty() => {
                let got = schedule_json(&es);
                if got != r["entries"] {
                    bad.push(format!(
                        "{c}: entries\n  got  {got}\n  want {}",
                        r["entries"]
                    ));
                }
            }
            Ok(es) => bad.push(format!(
                "{c}: {} entries, want error {want_err:?}",
                es.len()
            )),
            Err(e) if want_err.is_empty() => bad.push(format!("{c}: unexpected error {e}")),
            Err(e) => {
                if !same_error(&e, want_err) {
                    bad.push(format!("{c}: error {e:?} ({e}), want {want_err:?}"));
                }
            }
        }
    }
    assert_none("parse_schedule", &bad, rows.len());
}

#[test]
fn from_store_and_protection_page_match_go() {
    let file = oracle("source_subsplease.json");
    let mut bad = Vec::new();
    let from = rows(&file, "from_store");
    for r in from {
        let got = release_json(&Release::from_stored(&stored(&r["stored"])));
        if got != strip(&r["release"]) {
            bad.push(format!(
                "from_store {}: {got}, want {}",
                s(r, "case"),
                strip(&r["release"])
            ));
        }
    }
    let pages = rows(&file, "protection_page");
    for r in pages {
        let want = r["out"].as_bool().expect("out");
        if is_protection_page(s(r, "body").as_bytes()) != want {
            bad.push(format!(
                "protection_page {}: is {}, want {want}",
                s(r, "case"),
                !want
            ));
        }
    }
    assert_none(
        "from_store, protection_page",
        &bad,
        from.len() + pages.len(),
    );
}

/// Go's `Capabilities`: the latest feed with info hashes, nothing else.
#[test]
fn capabilities_match_go() {
    let cl = Client::new(Options::production()).expect("client");
    assert_eq!(
        cl.capabilities(),
        Capabilities {
            latest_feed: true,
            info_hash: true,
            ..Capabilities::default()
        }
    );
    assert_eq!(subsplease::NAME, "subsplease");
    assert_eq!(subsplease::DEFAULT_BASE, "https://subsplease.org");
    assert_eq!(subsplease::RESOLUTIONS, ["480", "720", "1080"]);
    assert_eq!(subsplease::SCHEDULE_TTL.as_secs(), 6 * 3600);
}
