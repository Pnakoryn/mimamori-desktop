//! The e2e scenarios (#109) of the ask list, manual search and grab, `SubsPlease`
//! and outages.
//!
//! Mimamori's scenarios from `testdata/shared/scenarios/` run through the desktop's pipeline
//! by the harness in `common/e2e/` (the fake engine for qBittorrent, `FakeList` for `AniList`,
//! the real nyaa and `SubsPlease` services against `common/fake_http.rs`, the library as a
//! `Tree`). One test runs them all and names every failing scenario with its failed checks; a
//! panic in one scenario counts as its failure. The triage (`tests/e2e_schema.rs`) lists which
//! file runs where.
//!
//! Four run with the triage's edits (`edit`): 12 without its dry-run-only step and without
//! a dry-run dispatch status, 32 and 35 without `qbit_requests: 0` (the engine is always
//! there), 36 without `AnimeTosho` and without its dry-run grab.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};

use common::e2e::{self, Scenario};

const SCENARIOS: [&str; 5] = [
    "12-service-outages",
    "32-approve-mode-queue",
    "35-ignore-with-approval-and-removed",
    "36-manual-search-and-grab",
    "39-subsplease-airing-feed",
];

/// The triage's edits (`testdata/go-oracle/README.md`, "E2E scenarios (step 9)"):
/// - 12: step "qBittorrent down does not matter in a dry run" is about dry run only: dropped.
///   Step `"AniList down"` is a dry run, so a plan-only pass here: dispatch is `skipped`, not
///   Go's `ok` (a Go dry run still dispatched as would-add); its `dispatch` status is dropped.
/// - 32, 35: `GO_ONLY` "the engine is always there" (api.md): Go's ask mode attached no client
///   while nothing approved was in flight and skipped track (orchestrator.go:254, 377-386), so
///   it made no client request; the desktop's track and add path list the engine in every
///   mode. `qbit_requests: 0` is dropped from 32's steps "queued", "proposed again" and "a
///   track run does not contact qBittorrent either", and from 35's step "queued".
/// - 36: `AnimeTosho` is not in the desktop: no `tosho` releases, no `[Erai-raws]` (`AnimeTosho`)
///   result in any expected search, and its requests leave the expected query count (one per
///   source and text, so 6 becomes 3); the step "a dry run grab only says what would happen"
///   is dropped (no dry run).
fn edit(name: &str, s: &mut Scenario) {
    match name {
        "12-service-outages" => {
            let before = s.steps.len();
            s.steps
                .retain(|st| st.name != "qBittorrent down does not matter in a dry run");
            assert_eq!(s.steps.len(), before - 1, "12: the dry-run step");
            let st = s
                .steps
                .iter_mut()
                .find(|st| st.name == "AniList down")
                .expect("12: step AniList down");
            let steps = st.expect.steps.as_mut().expect("12: AniList down's steps");
            assert_eq!(
                steps.remove("dispatch").as_deref(),
                Some("ok"),
                "12: AniList down's dispatch"
            );
        }
        "32-approve-mode-queue" => drop_no_requests(
            s,
            &[
                "queued",
                "proposed again",
                "a track run does not contact qBittorrent either",
            ],
        ),
        "35-ignore-with-approval-and-removed" => drop_no_requests(s, &["queued"]),
        "36-manual-search-and-grab" => {
            s.config.animetosho = false;
            s.tosho.clear();
            let before = s.steps.len();
            s.steps
                .retain(|st| st.name != "a dry run grab only says what would happen");
            assert_eq!(s.steps.len(), before - 1, "36: the dry-run grab step");
            for st in &mut s.steps {
                if let Some(search) = &mut st.expect.search {
                    if let Some(results) = &mut search.results {
                        results.retain(|r| !r.release.contains("[Erai-raws]"));
                    }
                    if search.queries == Some(6) {
                        search.queries = Some(3);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Drops `qbit_requests: 0` from the named steps (each must exist and expect 0), and from
/// no other step.
fn drop_no_requests(s: &mut Scenario, names: &[&str]) {
    for name in names {
        let st = s
            .steps
            .iter_mut()
            .find(|st| st.name == *name)
            .unwrap_or_else(|| panic!("{}: no step {name}", s.name));
        assert_eq!(
            st.expect.qbit_requests.take(),
            Some(0),
            "{name}: qbit_requests"
        );
    }
}

/// Runs each scenario (after `edit`), collecting the failures by name.
fn run_all(names: &[&str], edit: fn(&str, &mut Scenario)) -> Vec<String> {
    names
        .iter()
        .filter_map(|name| {
            let out = catch_unwind(AssertUnwindSafe(|| {
                let mut s = e2e::load(name)?;
                edit(name, &mut s);
                e2e::run_scenario(&s)
            }));
            match out {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("{name}:\n{e}")),
                Err(p) => Some(format!(
                    "{name}: panicked: {}",
                    p.downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| p.downcast_ref::<&str>().copied())
                        .unwrap_or("?")
                )),
            }
        })
        .collect()
}

#[test]
fn scenarios_pass() {
    let failures = run_all(&SCENARIOS, edit);
    assert!(
        failures.is_empty(),
        "{} of {} scenarios fail:\n{}",
        failures.len(),
        SCENARIOS.len(),
        failures.join("\n")
    );
}
