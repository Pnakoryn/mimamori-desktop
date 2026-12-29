//! Every Go state of the step-7 store oracles loads into the desktop schema: each case's seed
//! and its state after the call, translated by `to_desktop`. A missing column or a translator
//! gap fails here, before a packet's port is tested against the file (#68; the same guard as
//! `library_harness::every_go_state_translates`, #62).

mod common;

use serde_json::Value;

const FILES: [&str; 8] = [
    "store_idmap.json",
    "store_listsync.json",
    "store_follow.json",
    "store_season.json",
    "store_franchise.json",
    "store_covers.json",
    "store_planner.json",
    "store_manual.json",
];

#[test]
fn every_seed_and_result_state_loads() {
    for name in FILES {
        let file = common::oracle(name);
        let masked = common::masked(&file);
        let cases = common::cases(&file);
        assert!(!cases.is_empty(), "{name}: no cases");
        for (i, case) in cases.iter().enumerate() {
            let label = Value::from(format!("{name} #{i} {}", case["name"]));
            let seed = case["seed"].as_object().cloned().unwrap_or_default();
            let _ = common::seeded_state(seed.clone(), &label);
            let mut after = seed;
            if let Some(changed) = case["want"]["tables"].as_object() {
                for (t, rows) in changed {
                    after.insert(t.clone(), rows.clone());
                }
            }
            // Masked columns hold Go's wall clock, written as null: any time loads.
            for col in &masked {
                let (table, column) = col.split_once('.').expect("table.column");
                let rows = after.get_mut(table).and_then(Value::as_array_mut);
                for row in rows.into_iter().flatten() {
                    if row[column].is_null() {
                        row[column] = Value::from(0);
                    }
                }
            }
            let _ = common::seeded_state(after, &label);
        }
    }
}

/// The step-9 store oracles (#109) whose seeds carry Go's AUTOINCREMENT counters (#120).
const SEQ_FILES: [&str; 3] = [
    "store_dispatch.json",
    "store_approval.json",
    "store_orchestrator.json",
];

/// Every case of `v` (an object with a `seed`), in any section of the file.
fn seeded_cases<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(o) if o.contains_key("seed") => out.push(v),
        Value::Object(o) => o.values().for_each(|x| seeded_cases(x, out)),
        Value::Array(a) => a.iter().for_each(|x| seeded_cases(x, out)),
        _ => {}
    }
}

/// A seeded store that no call touched is the seed again: every table (`compare_tables`
/// against the case with no changed tables) and the AUTOINCREMENT counters, so a case that
/// inserts a row starts from Go's next id, not the largest seeded one (#120).
#[test]
fn every_step9_seed_round_trips_with_its_sequence() {
    for name in SEQ_FILES {
        let file = common::oracle(name);
        let masked = common::masked(&file);
        let mut cases = Vec::new();
        seeded_cases(&file, &mut cases);
        let mut bad = Vec::new();
        let mut with_seq = 0;
        for case in &cases {
            // A series folder outside the one root has no desktop row (`to_desktop` panics):
            // the approval port seeds that case its own way.
            if name == "store_approval.json" && case["name"] == "edge/series folder outside root" {
                continue;
            }
            let st = common::seeded(case);
            let mut unchanged = (*case).clone();
            unchanged["want"] = serde_json::json!({});
            bad.extend(common::compare_tables(st.conn(), &unchanged, &masked));
            let want: Vec<Value> = case["seed"][common::SEQ_KEY]
                .as_array()
                .map_or_else(Vec::new, |rows| {
                    rows.iter().map(common::normalize).collect()
                });
            with_seq += usize::from(!want.is_empty());
            let got = common::dump_seq(st.conn());
            if got != want {
                bad.push(format!(
                    "{}: sqlite_sequence:\n  got  {}\n  want {}",
                    case["name"],
                    Value::Array(got),
                    Value::Array(want)
                ));
            }
        }
        assert!(with_seq > 0, "{name}: no seed carries {}", common::SEQ_KEY);
        common::assert_none(name, &bad, cases.len());
    }
}
