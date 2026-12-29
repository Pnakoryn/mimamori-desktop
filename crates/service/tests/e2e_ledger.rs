//! The e2e scenarios (#109) of the episode ledger, the download gates and deletion detection.
//!
//! Mimamori's scenarios from `testdata/shared/scenarios/` run through the desktop's pipeline
//! by the harness in `common/e2e/` (the fake engine for qBittorrent, `FakeList` for `AniList`,
//! the real nyaa and `SubsPlease` services against `common/fake_http.rs`, the library as a
//! `Tree`). One test runs them all and names every failing scenario with its failed checks; a
//! panic in one scenario counts as its failure. The triage (`tests/e2e_schema.rs`) lists which
//! file runs where.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};

use common::e2e::{self, Scenario};

const SCENARIOS: [&str; 13] = [
    "24-ledger-delete-after-watch",
    "25-ledger-re-request",
    "26-ledger-stall-then-fallback",
    "27-gates-after-progress-preset",
    "27-removal-single-file-deleted",
    "28-gates-all-missing-preset",
    "28-removal-unmounted-share",
    "29-gates-look-ahead-and-run-caps",
    "29-removal-mass-disappearance",
    "30-gates-air-date-window",
    "30-removal-renamed-or-moved",
    "31-gates-list-status-and-format",
    "33-ignore-skip-block-request",
];

/// These run as written.
fn edit(_: &str, _: &mut Scenario) {}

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
