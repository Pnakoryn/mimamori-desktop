//! The pure part of the cross-provider ID mapping (#68, step 7), ported from mimamori v0.1.0
//! `internal/idmap` (`offline.go`, `mapper.go`): `parse_tsv`, `parse_manami`, `source_ids`,
//! `Db::lookup`, `Db::write_tsv`, `rank`, `list_source`, `metadata_source`, `relations_db`
//! and the embedded offline snapshot. Every row of `testdata/go-oracle/idmap.json` must give
//! what Go gave.
//!
//! Intended differences from Go, and only these:
//! - A `parse_manami` JSON decode error matches by `error_prefix` (the rest is
//!   `encoding/json`'s text); every other error matches exactly.
//! - `relations_db` takes a `Table` that parsed without errors (the desktop's parser rejects a
//!   file with a bad line; Go keeps the good lines). Every oracle input parses cleanly.

use std::path::PathBuf;

use mimamori_core::idmap::{
    self, Db, SOURCE_OFFLINE, SOURCE_RELATIONS, SOURCE_USER, embedded_offline, parse_manami,
    parse_tsv, rank, relations_db, source_ids,
};
use mimamori_core::metadata::ExternalId;
use mimamori_core::relations::Table;
use serde::Deserialize;
use serde_json::Value;

/// The sections of the oracle with their row counts.
const SECTIONS: [(&str, usize); 6] = [
    ("rank", 21),
    ("source_ids", 129),
    ("parse_manami", 87),
    ("parse_tsv", 130),
    ("relations_db", 4),
    ("embedded", 1),
];

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/idmap.json");
    let raw = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn rows<T: for<'de> Deserialize<'de>>(file: &Value, section: &str) -> Vec<T> {
    let want = SECTIONS
        .iter()
        .find(|(s, _)| *s == section)
        .map(|(_, n)| *n)
        .expect("known section");
    let list = file[section].as_array().expect("section rows");
    assert_eq!(list.len(), want, "rows of {section}");
    list.iter()
        .map(|r| {
            serde_json::from_value(r.clone())
                .unwrap_or_else(|e| panic!("{section} {}: {e}", r["case"]))
        })
        .collect()
}

/// "namespace:id", split at the first colon.
fn ext(s: &str) -> ExternalId {
    let (namespace, id) = s.split_once(':').expect("namespace:id");
    ExternalId {
        namespace: namespace.to_owned(),
        id: id.to_owned(),
    }
}

fn texts(ids: &[ExternalId]) -> Vec<String> {
    ids.iter()
        .map(|e| format!("{}:{}", e.namespace, e.id))
        .collect()
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum RankRow {
    Rank {
        case: String,
        source: String,
        rank: i64,
    },
    Sources {
        case: String,
        instance: String,
        list_source: String,
        metadata_source: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceIdsRow {
    case: String,
    sources: Vec<String>,
    ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    id: String,
    ok: bool,
    ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gen {
    prefix: String,
    repeat: String,
    n: usize,
    suffix: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParseRow {
    case: String,
    input: String,
    input_gen: Option<Gen>,
    error: String,
    error_prefix: Option<String>,
    updated: String,
    len: usize,
    tsv: String,
    lookups: Vec<Lookup>,
}

impl ParseRow {
    fn text(&self) -> String {
        self.input_gen.as_ref().map_or_else(
            || self.input.clone(),
            |g| format!("{}{}{}", g.prefix, g.repeat.repeat(g.n), g.suffix),
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationsRow {
    case: String,
    input: Option<String>,
    parse_error: String,
    updated: String,
    len: usize,
    tsv: String,
    tsv_sha256: Option<String>,
    lookups: Vec<Lookup>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbeddedRow {
    case: String,
    snapshot_sha256: String,
    updated: String,
    len: usize,
    tsv_sha256: String,
    tsv_is_snapshot: bool,
    hits: usize,
    lookups: Vec<Lookup>,
}

/// The mismatches of `db`'s lookups against Go's, as `case: ...` lines.
fn check_lookups(case: &str, db: &Db, lookups: &[Lookup]) -> Vec<String> {
    let mut bad = Vec::new();
    for l in lookups {
        let got = db.lookup(&ext(&l.id)).map(|ids| texts(&ids));
        let want = if l.ok {
            Some(l.ids.clone().expect("ids of a hit"))
        } else {
            None
        };
        if got != want {
            bad.push(format!(
                "{case}: lookup {}: got {got:?}, want {want:?}",
                l.id
            ));
        }
    }
    bad
}

/// Compares a parse result with Go's row.
fn check_parse(row: &ParseRow, got: Result<Db, String>) -> Vec<String> {
    let case = &row.case;
    match (got, row.error.as_str()) {
        (Ok(db), "") => {
            let mut bad = check_lookups(case, &db, &row.lookups);
            if db.updated != row.updated || db.len() != row.len {
                bad.push(format!(
                    "{case}: updated {:?}, len {}; want {:?}, {}",
                    db.updated,
                    db.len(),
                    row.updated,
                    row.len
                ));
            }
            if db.write_tsv() != row.tsv {
                bad.push(format!(
                    "{case}: write_tsv\n  got  {:?}\n  want {:?}",
                    db.write_tsv(),
                    row.tsv
                ));
            }
            bad
        }
        (Ok(db), want) => vec![format!(
            "{case}: parsed ({} entries), want error {want:?}",
            db.len()
        )],
        (Err(e), "") => vec![format!("{case}: unexpected error {e:?}")],
        (Err(e), want) => {
            let ok = row
                .error_prefix
                .as_deref()
                .map_or(e == want, |p| e.starts_with(p));
            if ok {
                Vec::new()
            } else {
                vec![format!("{case}: error {e:?}, want {want:?}")]
            }
        }
    }
}

fn assert_none(what: &str, bad: &[String], checked: usize) {
    assert!(
        bad.is_empty(),
        "{what}: {} mismatches in {checked} cases; first ones:\n{}",
        bad.len(),
        bad.iter().take(8).cloned().collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn every_row_decodes() {
    let file = oracle();
    let sections: Vec<&String> = file.as_object().expect("sections").keys().collect();
    assert_eq!(sections.len(), SECTIONS.len(), "sections {sections:?}");
    let _: Vec<RankRow> = rows(&file, "rank");
    let _: Vec<SourceIdsRow> = rows(&file, "source_ids");
    let _: Vec<ParseRow> = rows(&file, "parse_manami");
    let _: Vec<ParseRow> = rows(&file, "parse_tsv");
    let _: Vec<RelationsRow> = rows(&file, "relations_db");
    let _: Vec<EmbeddedRow> = rows(&file, "embedded");
}

#[test]
fn rank_and_sources_match_go() {
    let file = oracle();
    let mut bad = Vec::new();
    for row in rows::<RankRow>(&file, "rank") {
        match row {
            RankRow::Rank {
                case,
                source,
                rank: want,
            } => {
                let got = rank(&source);
                if got != want {
                    bad.push(format!("{case}: rank {got}, want {want}"));
                }
            }
            RankRow::Sources {
                case,
                instance,
                list_source,
                metadata_source,
            } => {
                let got = (
                    idmap::list_source(&instance),
                    idmap::metadata_source(&instance),
                );
                if got != (list_source.clone(), metadata_source.clone()) {
                    bad.push(format!(
                        "{case}: {got:?}, want ({list_source:?}, {metadata_source:?})"
                    ));
                }
            }
        }
    }
    assert_none("rank", &bad, 21);
    assert_eq!(
        (SOURCE_USER, SOURCE_RELATIONS, SOURCE_OFFLINE),
        ("user", "anime-relations", "offline-db")
    );
}

#[test]
fn source_ids_match_go() {
    let file = oracle();
    let rs: Vec<SourceIdsRow> = rows(&file, "source_ids");
    let bad: Vec<String> = rs
        .iter()
        .filter_map(|r| {
            let got = texts(&source_ids(&r.sources));
            (got != r.ids).then(|| format!("{}: got {got:?}, want {:?}", r.case, r.ids))
        })
        .collect();
    assert_none("source_ids", &bad, rs.len());
}

#[test]
fn parse_manami_matches_go() {
    let file = oracle();
    let rs: Vec<ParseRow> = rows(&file, "parse_manami");
    let bad: Vec<String> = rs
        .iter()
        .flat_map(|r| check_parse(r, parse_manami(&r.text())))
        .collect();
    assert_none("parse_manami", &bad, rs.len());
}

#[test]
fn parse_tsv_matches_go() {
    let file = oracle();
    let rs: Vec<ParseRow> = rows(&file, "parse_tsv");
    let bad: Vec<String> = rs
        .iter()
        .flat_map(|r| check_parse(r, parse_tsv(&r.text())))
        .collect();
    assert_none("parse_tsv", &bad, rs.len());
}

#[test]
fn relations_db_matches_go() {
    let file = oracle();
    let rs: Vec<RelationsRow> = rows(&file, "relations_db");
    let mut bad = Vec::new();
    for r in &rs {
        assert_eq!(r.parse_error, "", "{}: Go's parse error", r.case);
        let text = r.input.clone().unwrap_or_else(|| {
            let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(&r.case);
            assert!(r.tsv_sha256.is_some(), "{}: a file case", r.case);
            std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        });
        let table = Table::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", r.case));
        let db = relations_db(&table);
        bad.extend(check_lookups(&r.case, &db, &r.lookups));
        if (db.updated.as_str(), db.len()) != (r.updated.as_str(), r.len) {
            bad.push(format!("{}: {} entries, want {}", r.case, db.len(), r.len));
        }
        if db.write_tsv() != r.tsv {
            bad.push(format!("{}: write_tsv differs", r.case));
        }
    }
    assert_none("relations_db", &bad, rs.len());
}

#[test]
fn embedded_snapshot_matches_go() {
    let file = oracle();
    let rs: Vec<EmbeddedRow> = rows(&file, "embedded");
    let r = &rs[0];
    assert_eq!(r.case, "EmbeddedOffline");
    assert_eq!(r.snapshot_sha256.len(), 64, "{}: digest", r.case);
    assert_eq!(r.tsv_sha256, r.snapshot_sha256, "{}: digests", r.case);
    assert_eq!(r.lookups.len(), 304, "{}: lookups", r.case);
    assert_eq!(r.lookups.iter().filter(|l| l.ok).count(), r.hits);
    let db = embedded_offline().expect("embedded snapshot");
    assert_eq!(db.updated, r.updated, "{}: updated", r.case);
    assert_eq!(db.len(), r.len, "{}: entries", r.case);
    if r.tsv_is_snapshot {
        assert!(
            db.write_tsv().as_bytes() == idmap::OFFLINE_SNAPSHOT,
            "{}: write_tsv is not the snapshot",
            r.case
        );
    }
    assert_none(
        "embedded lookups",
        &check_lookups(&r.case, &db, &r.lookups),
        r.lookups.len(),
    );
}
