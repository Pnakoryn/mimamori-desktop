//! Media check, ported from mimamori v0.1.0 (`internal/metadata/metadata.go`, with the ID set
//! of `internal/provider/ids.go`). Every row of `testdata/go-oracle/metadata.json` must give
//! what mimamori's Go code gives (its README says how the file was made).
//!
//! Error texts are Go's exactly, `errors.Join` included: one line per problem, joined by
//! `\n`, after `media <ns>:<id>: `. `%q` is Go's `strconv.Quote` (U+200B and U+00AD are not
//! printable there and come out as `\u200b`, `\u00ad`); `%+v` of a relation is
//! `{Type:<type> Target:<ns>:<id>}`.

use std::path::PathBuf;

use mimamori_core::metadata::{self, Media};
use serde_json::Value;

fn oracle() -> Value {
    let p =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/metadata.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("metadata.json")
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

fn strs(v: &Value) -> Vec<&str> {
    v.as_array()
        .expect("list")
        .iter()
        .map(|s| s.as_str().expect("string"))
        .collect()
}

#[test]
fn vocabulary() {
    let o = oracle();
    let r = &rows(&o, "vocabulary", 1)[0];
    assert_eq!(r["api_version"], metadata::API_VERSION);
    assert_eq!(strs(&r["formats"]), metadata::FORMATS);
    assert_eq!(strs(&r["airing_statuses"]), metadata::AIRING_STATUSES);
    assert_eq!(strs(&r["title_kinds"]), metadata::TITLE_KINDS);
    assert_eq!(strs(&r["relation_types"]), metadata::RELATION_TYPES);
}

#[test]
fn check() {
    let o = oracle();
    let mut catalog = 0;
    for r in rows(&o, "check", 1792) {
        let c = case(r);
        let m: Media = serde_json::from_value(r["media"].clone())
            .unwrap_or_else(|e| panic!("{c}: media: {e}"));
        let got = m.check().err().unwrap_or_default();
        assert_eq!(got, r["error"].as_str().expect("error"), "{c}");
        if c.starts_with("catalog ") && !c.contains(": ") {
            catalog += 1;
        }
    }
    // Every media of testdata/shared/catalog/anilist.json is in the file once, unmutated.
    assert_eq!(catalog, 1000, "catalog rows");
}
