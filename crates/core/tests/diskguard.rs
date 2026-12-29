//! The disk guard's pure part (#109, step 9), ported from mimamori v0.1.0
//! `internal/diskguard` (`Status`, `Measure`, `Measured`, `Unreadable`, `Reason`, Observe's
//! decision) and `internal/diskspace` (`Human`). Every `human` row of
//! `testdata/go-oracle/diskguard.json` must give Go's text; the store cases of the file run
//! through `mimamori_service::diskguard::Guard` (`crates/service/tests/diskguard.rs`).
//!
//! Intended differences from Go: none.

use std::path::PathBuf;

use mimamori_core::diskguard::{self, Dir, Status};
use serde::Deserialize;
use serde_json::Value;

fn oracle() -> Value {
    let p =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/diskguard.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("diskguard.json")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HumanRow {
    case: String,
    #[serde(rename = "in")]
    n: u64,
    out: String,
}

#[test]
fn human_matches_go() {
    let o = oracle();
    let rows: Vec<HumanRow> = serde_json::from_value(o["human"].clone()).expect("human rows");
    assert!(rows.len() >= 280, "{} human rows", rows.len());
    let bad: Vec<String> = rows
        .iter()
        .filter_map(|r| {
            let got = diskguard::human(r.n);
            (got != r.out).then(|| format!("{}: got {got:?}, want {:?}", r.case, r.out))
        })
        .collect();
    assert!(
        bad.is_empty(),
        "{} of {} differ:\n{}",
        bad.len(),
        rows.len(),
        bad.join("\n")
    );
}

const GIB: u64 = 1 << 30;

fn ok(path: &str, free: u64) -> Dir {
    Dir {
        path: path.to_owned(),
        free: Ok(free),
    }
}

fn unmounted(path: &str) -> Dir {
    Dir {
        path: path.to_owned(),
        free: Err("not mounted".to_owned()),
    }
}

#[test]
fn off_guard_reports_nothing() {
    // Go's Status with Min 0 is the zero Status: no folders, nothing low.
    let st = diskguard::status(0, vec![ok("/a", 1)], true);
    assert_eq!(st, Status::default());
    assert!(!st.measured());
    assert_eq!(diskguard::crossing(&st, true), None);
    // Measure measures even when the guard is off, and finds nothing low.
    let m = diskguard::measure(0, vec![ok("/a", 1)]);
    assert_eq!(m.dirs, vec![ok("/a", 1)]);
    assert!(!m.low && m.measured());
}

#[test]
fn low_folder_and_its_reason() {
    let st = diskguard::status(
        20 * GIB,
        vec![ok("/library", 100 * GIB), ok("/b", 5 * GIB)],
        false,
    );
    assert!(st.low && !st.held && st.measured() && !st.unreadable());
    assert_eq!(
        st.reason(),
        "/b has 5 GiB free, below min_free_space (20 GiB)"
    );
    assert_eq!(diskguard::crossing(&st, false), Some(true));
    assert_eq!(diskguard::crossing(&st, true), None);
    // Exactly at the threshold is not low.
    let at = diskguard::status(20 * GIB, vec![ok("/library", 20 * GIB)], false);
    assert!(!at.low);
    assert_eq!(at.reason(), "");
    assert_eq!(diskguard::crossing(&at, true), Some(false));
}

#[test]
fn unreadable_folder_holds_a_stored_low() {
    let st = diskguard::status(GIB, vec![ok("/library", 2 * GIB), unmounted("/b")], true);
    assert!(st.low && st.held && st.unreadable() && st.measured());
    assert_eq!(
        st.reason(),
        "/b cannot be measured; staying low until every watched folder is readable"
    );
    // Held low equals the stored state: no crossing.
    assert_eq!(diskguard::crossing(&st, true), None);
    // Without a stored low an unreadable folder is not low.
    let free = diskguard::status(GIB, vec![ok("/library", 2 * GIB), unmounted("/b")], false);
    assert!(!free.low && !free.held);
    // Nothing measured: no decision.
    let none = diskguard::status(GIB, vec![unmounted("/a")], false);
    assert!(!none.measured());
    assert_eq!(diskguard::crossing(&none, true), None);
}
