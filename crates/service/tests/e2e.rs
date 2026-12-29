//! The e2e scenarios (#109), the first six: a finished series' batch, a gap-filling batch, an
//! airing show over weeks, adopted torrents, a stalled download and a completed one.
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

const SCENARIOS: [&str; 6] = [
    "02-finished-series-batch",
    "03-gap-filling-batch",
    "04-airing-weekly",
    "09-adopt-existing-torrent",
    "10-stalled-download-fallback",
    "11-completed-download-rescan",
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
