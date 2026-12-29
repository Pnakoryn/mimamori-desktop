//! The nyaa.si source's pure parts (#95, step 8), ported from mimamori v0.1.0
//! `internal/source/nyaa` (`nyaa.go`, `feed.go`, `adapter.go`). Every row of
//! `testdata/go-oracle/source_nyaa.json` must give Go's output: `New`'s defaults and errors
//! (`Client::new`, `resolved`), `searchURL` with its cache key, `parseFeed`, `parseDate`,
//! `atoi` and `isProtectionPage`. `common/source_http.rs` says how texts, the User-Agent and
//! `pub_date` are compared.
//!
//! Intended differences from Go, and only these (`GO_ONLY`): a query text with bytes that
//! are not UTF-8 cannot be a Rust `String`, so that `search_url` row is skipped.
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
use mimamori_service::source::nyaa::{self, Client, Options, Resolved};
use mimamori_service::source::{Capabilities, is_protection_page};
use serde_json::Value;
use source_http::{
    assert_none, cache_ttl, dur, int, max_retries, oracle, query, releases_json,
    resolved_cache_ttl, resolved_retries, s, same_error, strip, user_agent,
};

const SECTIONS: [(&str, usize); 6] = [
    ("new", 27),
    ("search_url", 56),
    ("parse_feed", 115),
    ("parse_date", 38),
    ("atoi", 19),
    ("protection_page", 16),
];

/// `search_url` rows Rust cannot express.
const GO_ONLY: [&str; 1] = ["https://nyaa.si invalid utf-8"];

fn rows<'a>(file: &'a Value, section: &str) -> &'a [Value] {
    file[section]
        .as_array()
        .unwrap_or_else(|| panic!("section {section}"))
}

/// The options of a `new` row, everything else the production defaults.
fn options(o: &Value) -> Options {
    Options {
        base_url: s(o, "base_url").to_owned(),
        min_interval: dur(int(o, "min_interval_ns")),
        cache_ttl: cache_ttl(int(o, "cache_ttl_ns")),
        max_retries: max_retries(int(o, "max_retries")),
        backoff: dur(int(o, "backoff_ns")),
        user_agent: s(o, "user_agent").to_owned(),
        ..Options::production()
    }
}

fn client(base_url: &str) -> Client {
    Client::new(Options {
        base_url: base_url.to_owned(),
        ..Options::production()
    })
    .unwrap_or_else(|e| panic!("{base_url}: {e}"))
}

fn body(r: &Value) -> Vec<u8> {
    match r.get("body_b64") {
        Some(b) => STANDARD
            .decode(b.as_str().expect("body_b64"))
            .expect("base64"),
        None => s(r, "body").as_bytes().to_vec(),
    }
}

#[test]
fn every_section_is_covered() {
    let file = oracle("source_nyaa.json");
    for (section, n) in SECTIONS {
        assert_eq!(rows(&file, section).len(), n, "rows of {section}");
    }
    assert_eq!(
        file.as_object().expect("object").len(),
        SECTIONS.len(),
        "sections"
    );
    for name in GO_ONLY {
        assert!(
            rows(&file, "search_url")
                .iter()
                .any(|r| s(r, "case") == name),
            "GO_ONLY names a missing row: {name}"
        );
    }
}

#[test]
fn new_matches_go() {
    let file = oracle("source_nyaa.json");
    let rows = rows(&file, "new");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let want_err = s(r, "error");
        match Client::new(options(&r["options"])) {
            Ok(cl) => {
                let w = &r["resolved"];
                if !want_err.is_empty() {
                    bad.push(format!("{c}: built a client, want error {want_err:?}"));
                    continue;
                }
                let want = Resolved {
                    base_url: s(w, "base_url").to_owned(),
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
fn search_url_matches_go() {
    let file = oracle("source_nyaa.json");
    let rows = rows(&file, "search_url");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        if GO_ONLY.contains(&c) {
            continue;
        }
        let url = client(s(r, "base_url")).search_url(&query(&r["query"]));
        if url != s(r, "url") {
            bad.push(format!("{c}: url {url}, want {}", s(r, "url")));
        }
        let key = nyaa::cache_key(s(r, "url"));
        if key != s(r, "cache_key") {
            bad.push(format!("{c}: cache key {key}, want {}", s(r, "cache_key")));
        }
    }
    assert_none("search_url", &bad, rows.len());
}

#[test]
fn parse_feed_matches_go() {
    let file = oracle("source_nyaa.json");
    let rows = rows(&file, "parse_feed");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let want_err = s(r, "error");
        match nyaa::parse_feed(&body(r)) {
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
fn parse_date_and_atoi_match_go() {
    let file = oracle("source_nyaa.json");
    let mut bad = Vec::new();
    let dates = rows(&file, "parse_date");
    for r in dates {
        let (c, input) = (s(r, "case"), s(r, "in"));
        let want = r["pub_unix"].as_i64();
        let got = nyaa::parse_date(input);
        if got != want {
            bad.push(format!(
                "parse_date {c}: ({input:?}) = {got:?}, want {want:?}"
            ));
        }
    }
    let atois = rows(&file, "atoi");
    for r in atois {
        let (c, input) = (s(r, "case"), s(r, "in"));
        let got = nyaa::atoi(input);
        if got != int(r, "out") {
            bad.push(format!(
                "atoi {c}: ({input:?}) = {got}, want {}",
                int(r, "out")
            ));
        }
    }
    assert_none("parse_date, atoi", &bad, dates.len() + atois.len());
}

#[test]
fn protection_page_matches_go() {
    let file = oracle("source_nyaa.json");
    let rows = rows(&file, "protection_page");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let want = r["out"].as_bool().expect("out");
        if is_protection_page(s(r, "body").as_bytes()) != want {
            bad.push(format!("{c}: is_protection_page is {}, want {want}", !want));
        }
    }
    assert_none("protection_page", &bad, rows.len());
}

/// Go's `Capabilities`: nyaa's RSS has everything the planner uses.
#[test]
fn capabilities_match_go() {
    assert_eq!(
        client("").capabilities(),
        Capabilities {
            text_search: true,
            latest_feed: true,
            uploader: true,
            category: true,
            filter: true,
            info_hash: true,
            seeders: true,
            trusted: true,
        }
    );
    assert_eq!(nyaa::NAME, "nyaa");
    assert_eq!(nyaa::DEFAULT_BASE, "https://nyaa.si");
}
