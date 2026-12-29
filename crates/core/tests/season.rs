//! Airing seasons, ported from mimamori v0.1.0 (`internal/season/season.go`: the pure part;
//! `Get` reads the store and is the service's). Every row of `testdata/go-oracle/season.json`
//! must give what mimamori's Go code gives (its README says how the file was made).
//!
//! A season's name is any string, as in Go: `Next` of a name that is not one of the four is
//! WINTER of the same year, `Prev` is FALL of the year before. `Parse` upper-cases with Go's
//! simple case mapping (`ſ` is `S`, `ı` is `I`, `ﬀ` stays) and reads the year like
//! `strconv.Atoi` (a `+` sign and leading zeros pass).

use std::path::PathBuf;

use mimamori_core::season::{self, Season};
use serde_json::Value;

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/season.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("season.json")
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

fn season(v: &Value) -> Season {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("season {v}: {e}"))
}

#[test]
fn of() {
    let o = oracle();
    for r in rows(&o, "of", 180) {
        let unix = r["unix"].as_i64().expect("unix");
        assert_eq!(season::of(unix), season(&r["season"]), "{}", case(r));
    }
}

#[test]
fn next_prev_string_slug() {
    let o = oracle();
    for r in rows(&o, "season", 75) {
        let c = case(r);
        let s = season(&r["season"]);
        assert_eq!(s.next(), season(&r["next"]), "{c}: next");
        assert_eq!(s.prev(), season(&r["prev"]), "{c}: prev");
        assert_eq!(
            s.to_string(),
            r["string"].as_str().expect("string"),
            "{c}: string"
        );
        assert_eq!(s.slug(), r["slug"].as_str().expect("slug"), "{c}: slug");
    }
}

#[test]
fn parse() {
    let o = oracle();
    for r in rows(&o, "parse", 105) {
        let c = case(r);
        let input = r["input"].as_str().expect("input");
        let want_err = r["error"].as_str().expect("error");
        match season::parse(input) {
            Ok(s) => {
                assert_eq!(want_err, "", "{c}: Rust parsed {s:?}");
                assert_eq!(s, season(&r["season"]), "{c}");
            }
            Err(e) => assert_eq!(e, want_err, "{c}"),
        }
    }
}

#[test]
fn watched() {
    let o = oracle();
    for r in rows(&o, "watched", 9) {
        let status = r["status"].as_str().expect("status");
        assert_eq!(
            season::watched(status),
            r["watched"].as_bool().expect("watched"),
            "{}",
            case(r)
        );
    }
}
