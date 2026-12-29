//! Inferred group locks (#109, step 9), ported from mimamori v0.1.0
//! `internal/orchestrator/inferlock.go` (`inferGroupLocks`). Every case of the
//! `infer_group_locks` section of `testdata/go-oracle/store_orchestrator.json` must leave every
//! table as Go left it, and the rules engine handed in must know the locks of the store
//! afterwards whenever the call locked a series (Go's `r.rules.WithGroupLocks`).
//!
//! Intended differences from Go, and only these:
//! - Go logs its warnings; Rust returns them. Go's file never fails (`want.error` is always
//!   empty), so no warning is expected.

mod common;

use mimamori_core::rules::{Engine, LockOrigin, default_ranking};
use mimamori_service::orchestrator::inferlock::infer_group_locks;
use mimamori_service::store;
use serde_json::Value;

/// The section's case count.
const CASES: usize = 196;

fn section(file: &Value) -> &[Value] {
    file["infer_group_locks"]
        .as_array()
        .expect("infer_group_locks")
}

fn now(case: &Value) -> i64 {
    case["call"]["now"].as_i64().expect("call.now")
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_orchestrator.json");
    let cases = section(&file);
    assert_eq!(cases.len(), CASES, "cases");
    for case in cases {
        let name = &case["name"];
        assert_eq!(case["call"]["fn"], "infer_group_locks", "{name}: fn");
        let _ = now(case);
        assert_eq!(case["want"]["error"], "", "{name}: Go never fails here");
        assert!(case["want"]["result"].is_null(), "{name}: no result");
        let st = common::seeded(case);
        for t in common::TABLES {
            let _ = common::dump(st.conn(), t, &[]);
            let _ = common::want_rows(case, t, &[]);
        }
        // Go's state after the call loads too.
        let mut after = case["seed"].as_object().cloned().unwrap_or_default();
        if let Some(changed) = case["want"]["tables"].as_object() {
            after.extend(changed.clone());
        }
        let _ = common::seeded_state(after, &case["name"]);
    }
}

#[test]
fn infer_group_locks_matches_go() {
    let file = common::oracle("store_orchestrator.json");
    let mut bad = Vec::new();
    for case in section(&file) {
        let name = &case["name"];
        let mut st = common::seeded(case);
        let mut rules = Engine::new(&[], &[], &default_ranking(&[])).expect("empty rules engine");
        let warnings = infer_group_locks(&mut st, &mut rules, now(case));
        if !warnings.is_empty() {
            bad.push(format!("{name}: warnings {warnings:?}"));
        }
        bad.extend(common::compare_tables(st.conn(), case, &[]));
        // The engine sees the store's locks once the call locked something.
        let locked = case["want"]["tables"]
            .as_object()
            .is_some_and(|t| t.contains_key("series_group_lock"));
        let locks = store::group_locks(st.conn()).expect("group locks");
        for (id, l) in &locks {
            let want = (locked && l.origin != LockOrigin::Unlocked).then_some(l.group.as_str());
            if rules.locked_group(*id) != want {
                bad.push(format!(
                    "{name}: engine lock of series {id}: got {:?}, want {want:?}",
                    rules.locked_group(*id)
                ));
            }
        }
    }
    common::assert_none("infer_group_locks", &bad, CASES);
}
