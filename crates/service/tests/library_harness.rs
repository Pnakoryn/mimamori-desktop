//! The replay harness of `store_library.json` (#51), before the scanner exists: every case
//! seeds to exactly Go's initial state, and its file operations replay as Go ran them, up
//! to the first step that needs the scanner.

mod common;

use common::library::{apply_deltas, oracle, replay, runs_here};
use common::to_desktop;
use serde_json::Value;

const FS_OPS: [&str; 7] = [
    "remove",
    "rename",
    "write",
    "mkdir",
    "link",
    "chmod",
    "new_scanner",
];

#[test]
fn every_case_seeds_and_replays_its_file_operations() {
    let file = oracle();
    let masked: Vec<String> = file["masked"]
        .as_array()
        .expect("masked")
        .iter()
        .map(|m| m.as_str().expect("column").to_owned())
        .collect();
    let cases = file["cases"].as_array().expect("cases");
    assert!(cases.len() >= 270, "{} cases", cases.len());
    let mut run = |_: &mut common::library::Replay<'_>, _: &Value| Err("not ported".to_owned());
    for (idx, case) in cases.iter().enumerate().filter(|(_, c)| runs_here(c)) {
        // `replay` panics when the seed does not load as Go had it.
        let Some(mismatch) = replay(&file, case, idx, &masked, &mut run) else {
            continue;
        };
        // Only a step the scanner would run may differ.
        let step: usize = mismatch
            .split(": step ")
            .nth(1)
            .and_then(|s| s.split(' ').next())
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| panic!("no step in {mismatch}"));
        let op = case["steps"][step]["op"].as_str().expect("op");
        assert!(!FS_OPS.contains(&op), "{mismatch}");
    }
}

/// Every Go state a case passes through translates to the desktop schema, without the
/// scanner or the edits: a translator gap fails here, not as a packet's failing step (#62).
#[test]
fn every_go_state_translates() {
    let file = oracle();
    for case in file["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().unwrap_or("?");
        let mut state = file["base"].as_object().cloned().unwrap_or_default();
        apply_deltas(&mut state, &case["seed"]);
        let wants = case["want"].as_array().expect("want");
        for (i, want) in std::iter::once(&Value::Null).chain(wants).enumerate() {
            apply_deltas(&mut state, &want["tables"]);
            let mut s = state.clone();
            let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| to_desktop(&mut s)));
            assert!(
                ok.is_ok(),
                "{name}: the state after {i} steps does not translate"
            );
        }
    }
}
