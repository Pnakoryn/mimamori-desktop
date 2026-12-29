//! The pure parts of the `AniList` adapter, ported from mimamori v0.1.0 (`internal/anilist`:
//! `score.go`, `auth.go` `TokenExpiry`, `convert.go`, `write.go` `mediaID`). Every row of
//! `testdata/go-oracle/anilist_pure.json` must give what mimamori's Go code gives (its README
//! says how the file was made).
//!
//! Intended differences from Go, and only these:
//! - The `AniList` JSON is read with serde, which matches keys exactly; Go's `encoding/json`
//!   matches them case-insensitively. The one row that relies on that is skipped (`GO_ONLY`).
//! - Scores are compared through their IEEE 754 bits (`bits`), so NaN, infinities and -0
//!   reach the port exactly; Go's `%v` of the score is part of the error text.

use std::path::PathBuf;

use mimamori_core::anilist;
use mimamori_core::metadata::{ExternalId, Media};
use serde_json::Value;

/// Rows whose input only Go's case-insensitive JSON decoding reads.
const GO_ONLY: [&str; 1] = ["upper-case keys"];

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/go-oracle/anilist_pure.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("anilist_pure.json")
}

fn rows<'a>(o: &'a Value, section: &str, at_least: usize) -> &'a Vec<Value> {
    let r = o[section]
        .as_array()
        .unwrap_or_else(|| panic!("no section {section}"));
    assert!(
        r.len() >= at_least,
        "section {section}: {} rows, want at least {at_least}",
        r.len()
    );
    r
}

fn case(r: &Value) -> &str {
    r["case"].as_str().expect("case")
}

fn s<'a>(r: &'a Value, k: &str) -> &'a str {
    r[k].as_str()
        .unwrap_or_else(|| panic!("{k} is not a string in {r}"))
}

fn media(v: &Value, c: &str) -> Media {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{c}: media {v}: {e}"))
}

fn anilist_media(v: &Value, c: &str) -> anilist::Media {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{c}: input {v}: {e}"))
}

fn err_text<T>(r: Result<T, String>) -> String {
    r.err().unwrap_or_default()
}

#[test]
fn check_score() {
    let o = oracle();
    for r in rows(&o, "check_score", 634) {
        let score = f64::from_bits(r["bits"].as_u64().expect("bits"));
        let got = err_text(anilist::check_score(s(r, "format"), score));
        assert_eq!(got, s(r, "error"), "{}", case(r));
    }
}

#[test]
fn token_expiry() {
    let o = oracle();
    for r in rows(&o, "token_expiry", 96) {
        let c = case(r);
        let got = anilist::token_expiry(s(r, "token"));
        assert_eq!(got.is_some(), r["ok"].as_bool().expect("ok"), "{c}: ok");
        assert_eq!(got, r["expiry"]["unix"].as_i64(), "{c}: expiry");
    }
}

#[test]
fn media_id() {
    let o = oracle();
    for r in rows(&o, "media_id", 20) {
        let c = case(r);
        let id: ExternalId = serde_json::from_value(r["id"].clone()).expect("id");
        let got = match anilist::media_id(&id) {
            Ok(n) => (n, String::new()),
            Err(e) => (0, e),
        };
        let want = (
            r["media_id"].as_i64().expect("media_id"),
            s(r, "error").to_owned(),
        );
        assert_eq!(got, want, "{c}");
    }
}

#[test]
fn to_media() {
    let o = oracle();
    let mut catalog = 0;
    for r in rows(&o, "media", 1035) {
        let c = case(r);
        if GO_ONLY.contains(&c) {
            continue;
        }
        let m = anilist::to_media(&anilist_media(&r["input"], c));
        assert_eq!(m, media(&r["media"], c), "{c}");
        assert_eq!(err_text(m.check()), s(r, "check"), "{c}: check");
        if c.starts_with("catalog ") {
            catalog += 1;
        }
    }
    // Every media of testdata/shared/catalog/anilist.json.
    assert_eq!(catalog, 1000, "catalog rows");
}
