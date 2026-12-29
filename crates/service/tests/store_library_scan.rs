//! Port step 6 (#51), the scanner: `scan`, `scan_series`, `scan_stale`, `load_attention`
//! and `load_inventory` replay the cases of `testdata/go-oracle/store_library.json` that
//! need none of the folder and override edits, no removal guard and no hard links (those
//! are `store_library_edits.rs` and `store_library_guard.rs`). Each step's result, error
//! and every table must equal Go's; `common/library.rs` says how.

mod common;
#[path = "common/library_ops.rs"]
mod library_ops;

use common::library::tags;
use mimamori_core::library::format_ranges;
use serde_json::Value;

/// Steps the other `store_library_*` tests cover.
const EDITS: [&str; 8] = [
    "map_folder",
    "ensure_folder",
    "set_override",
    "delete_override",
    "set_show_mapping",
    "derive",
    "confirm_removal",
    "load_problems",
];

#[test]
fn format_ranges_matches_go() {
    assert_eq!(format_ranges(&[]), "");
    assert_eq!(format_ranges(&[1, 2, 3, 5, 7, 8]), "1-3, 5, 7-8");
    assert_eq!(format_ranges(&[4]), "4");
}

#[test]
fn scans_match_go() {
    let select = |case: &Value| {
        tags(case).is_empty()
            && case["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .all(|s| !EDITS.contains(&s["op"].as_str().unwrap_or("")))
    };
    library_ops::replay_cases(&select, 80, &|_, _, _| None);
}
