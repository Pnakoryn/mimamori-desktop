//! The disk guard over the store (#109, step 9), ported from mimamori v0.1.0
//! `internal/diskguard`. Every case of `testdata/go-oracle/diskguard.json` runs its steps
//! through `Guard` with the free space injected per folder: `observe` (`Guard::observe`),
//! `status` (`Guard::status`) and `measure` (`Guard::measure`); after each step the status,
//! the crossing (Go's `disk_space` notification) and the stored `disk_space.low` value must be
//! Go's. `Guard::load` is checked by hand (Go's `New` read the config; the desktop reads the
//! setting and the library roots).
//!
//! Intended differences from Go, and only these (`GO_ONLY`):
//! - Observe's error text: a stored `disk_space.low` that is not a boolean (`"yes"`, `1`) fails
//!   with `store::Error::Json`, whose text is serde's, not Go's `encoding/json` text. The step
//!   must fail when Go's failed; the text is not compared, and a failed step returns no status.
//! - The watched folders are the library roots (Go: `library_root` and `download_dir`); the
//!   cases give the folders directly.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mimamori_service::diskguard::{
    self, Crossing, DEFAULT_MIN_FREE, Dir, Free, Guard, SETTING_LOW, SETTING_MIN_FREE, Status,
};
use mimamori_service::store::{self, Store};
use rusqlite::OptionalExtension;
use serde::Deserialize;

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 2] = [
    "observe: the text of a stored disk_space.low that is not a boolean is serde's",
    "watched folders: the library roots instead of library_root and download_dir",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    #[serde(rename = "case")]
    name: String,
    min: u64,
    dirs: Vec<String>,
    /// `value_json` before the first step, raw; `None`: no row.
    stored: Option<String>,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    op: String,
    /// A folder that is null or missing fails with "not mounted".
    free: BTreeMap<String, Option<u64>>,
    want: Want,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // the oracle's row shape
struct Want {
    low: bool,
    held: bool,
    measured: bool,
    unreadable: bool,
    reason: String,
    dirs: Vec<WantDir>,
    error: String,
    events: Vec<WantEvent>,
    stored: Option<String>,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WantDir {
    path: String,
    free: u64,
    error: String,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WantEvent {
    kind: String,
    title: String,
    message: String,
}

fn cases() -> Vec<Case> {
    let file = common::oracle("diskguard.json");
    let cases: Vec<Case> =
        serde_json::from_value(file["cases"].clone()).expect("diskguard.json cases");
    assert!(cases.len() >= 270, "{} cases", cases.len());
    cases
}

/// A `Free` that answers from `space`, the current step's measurements.
fn injected(space: &Arc<Mutex<BTreeMap<String, Option<u64>>>>) -> Free {
    let space = Arc::clone(space);
    Arc::new(move |p: &Path| {
        let key = p.display().to_string();
        let got = space.lock().expect("space").get(&key).copied().flatten();
        got.ok_or_else(|| std::io::Error::other("not mounted"))
    })
}

fn stored(st: &Store) -> Option<String> {
    st.conn()
        .query_row(
            "SELECT value_json FROM settings WHERE key = ?1",
            [SETTING_LOW],
            |r| r.get(0),
        )
        .optional()
        .expect("read disk_space.low")
}

fn dirs_of(st: &Status) -> Vec<WantDir> {
    st.dirs
        .iter()
        .map(|d: &Dir| WantDir {
            path: d.path.clone(),
            free: *d.free.as_ref().unwrap_or(&0),
            error: d.free.as_ref().err().cloned().unwrap_or_default(),
        })
        .collect()
}

fn events_of(c: Option<&Crossing>) -> Vec<WantEvent> {
    c.map(|c| WantEvent {
        kind: "disk_space".to_owned(),
        title: c.title.clone(),
        message: c.message.clone(),
    })
    .into_iter()
    .collect()
}

/// The status fields of `want` against `st`; mismatches pushed to `bad`.
fn compare_status(at: &str, st: &Status, w: &Want, bad: &mut Vec<String>) {
    let got = (st.low, st.held, st.measured(), st.unreadable(), st.reason());
    let want = (w.low, w.held, w.measured, w.unreadable, w.reason.clone());
    if got != want {
        bad.push(format!(
            "{at}: (low, held, measured, unreadable, reason) {got:?}, want {want:?}"
        ));
    }
    let dirs = dirs_of(st);
    if dirs != w.dirs {
        bad.push(format!("{at}: dirs {dirs:?}, want {:?}", w.dirs));
    }
}

#[test]
fn guard_matches_go() {
    let cases = cases();
    let mut bad = Vec::new();
    let mut steps = 0;
    for c in &cases {
        let st = Store::open_in_memory().expect("store");
        if let Some(raw) = &c.stored {
            store::set_setting_raw(st.conn(), SETTING_LOW, raw, 0).expect("seed disk_space.low");
        }
        let space = Arc::new(Mutex::new(BTreeMap::new()));
        let guard = Guard {
            min: c.min,
            dirs: c.dirs.iter().map(PathBuf::from).collect(),
            free: injected(&space),
        };
        for (i, s) in c.steps.iter().enumerate() {
            steps += 1;
            let at = format!("{} step {i} ({})", c.name, s.op);
            space.lock().expect("space").clone_from(&s.free);
            let w = &s.want;
            match s.op.as_str() {
                "measure" => compare_status(&at, &guard.measure(), w, &mut bad),
                "status" => compare_status(&at, &guard.status(st.conn()), w, &mut bad),
                "observe" => match guard.observe(st.conn(), 1_792_411_200) {
                    Ok((status, crossing)) => {
                        if !w.error.is_empty() {
                            bad.push(format!("{at}: no error, want {:?}", w.error));
                        }
                        compare_status(&at, &status, w, &mut bad);
                        let ev = events_of(crossing.as_ref());
                        if ev != w.events {
                            bad.push(format!("{at}: events {ev:?}, want {:?}", w.events));
                        }
                    }
                    Err(e) => {
                        // GO_ONLY[0]: only that it failed is compared.
                        if w.error.is_empty() {
                            bad.push(format!("{at}: error {e}, want none"));
                        } else if !matches!(e, store::Error::Json(_)) {
                            bad.push(format!("{at}: error {e:?}, want store::Error::Json"));
                        }
                    }
                },
                other => panic!("{at}: unknown op {other}"),
            }
            let after = stored(&st);
            if after != w.stored {
                bad.push(format!("{at}: stored {after:?}, want {:?}", w.stored));
            }
        }
    }
    assert_eq!(GO_ONLY.len(), 2);
    assert!(
        bad.is_empty(),
        "{} mismatches in {steps} steps of {} cases; first ones:\n{}",
        bad.len(),
        cases.len(),
        bad.iter().take(8).cloned().collect::<Vec<_>>().join("\n")
    );
}

fn never_called() -> Free {
    Arc::new(|p: &Path| panic!("free space of {} read by load", p.display()))
}

fn add_root(st: &Store, id: i64, path: &str) {
    st.conn()
        .execute(
            "INSERT INTO library_roots (id, path, added_at) VALUES (?1, ?2, 0)",
            rusqlite::params![id, path],
        )
        .expect("add root");
}

#[test]
fn load_reads_the_setting_and_the_roots() {
    let st = Store::open_in_memory().expect("store");
    let g = Guard::load(st.conn(), never_called()).expect("load");
    assert_eq!(g.min, DEFAULT_MIN_FREE);
    assert_eq!(DEFAULT_MIN_FREE, 5 * (1 << 30));
    assert!(g.dirs.is_empty());

    add_root(&st, 2, "/b");
    add_root(&st, 1, "/a");
    store::set_setting_raw(st.conn(), SETTING_MIN_FREE, "1024", 0).expect("set");
    let g = Guard::load(st.conn(), never_called()).expect("load");
    assert_eq!(g.min, 1024);
    assert_eq!(g.dirs, vec![PathBuf::from("/a"), PathBuf::from("/b")]);

    store::set_setting_raw(st.conn(), SETTING_MIN_FREE, "0", 0).expect("set");
    assert_eq!(Guard::load(st.conn(), never_called()).expect("load").min, 0);
    store::set_setting_raw(st.conn(), SETTING_MIN_FREE, "null", 0).expect("set");
    assert_eq!(
        Guard::load(st.conn(), never_called()).expect("load").min,
        DEFAULT_MIN_FREE
    );
}

#[test]
fn load_rejects_a_bad_threshold() {
    let st = Store::open_in_memory().expect("store");
    store::set_setting_raw(st.conn(), SETTING_MIN_FREE, "\"5 GiB\"", 0).expect("set");
    assert!(matches!(
        Guard::load(st.conn(), never_called()),
        Err(store::Error::Json(_))
    ));
    store::set_setting_raw(st.conn(), SETTING_MIN_FREE, "-1", 0).expect("set");
    match Guard::load(st.conn(), never_called()) {
        Err(store::Error::Invalid(m)) => assert_eq!(m, "disk.min_free: must be 0 (off) or more"),
        Err(e) => panic!("load: {e:?}"),
        Ok(_) => panic!("load accepted -1"),
    }
}

#[test]
fn free_space_reads_a_real_folder() {
    let free = diskguard::free_space(&std::env::temp_dir()).expect("free space of the temp dir");
    assert!(free > 0);
    // Windows answers for the drive of a folder that is not there.
    #[cfg(unix)]
    assert!(diskguard::free_space(Path::new("/no/such/folder/for/mimamori")).is_err());
}
