//! The e2e scenarios (#109) of recognition, library layouts and release preferences (mostly
//! plan-only steps).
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

const SCENARIOS: [&str; 23] = [
    "05-same-title-seasons",
    "05b-same-title-episode-count",
    "05c-same-title-file-names",
    "05d-same-title-sibling-folder",
    "05e-unmapped-folder-needs-attention",
    "06-other-season-is-not-picked",
    "06b-unlisted-season-is-not-picked",
    "07-absolute-numbering",
    "08-backoff",
    "13-library-mount-missing",
    "14-library-season-subfolders",
    "15-library-absolute-numbering",
    "16-library-batch-folders",
    "17-library-specials-and-extras",
    "18-library-unplaceable-files",
    "19-release-preferences",
    "20-movie-and-tv-entries",
    "37-continuous-numbering-later-season-only",
    "37-plan-scans-after-sync",
    "38-language-preferences",
    "38b-language-preferences-per-series",
    "38c-language-preferences-reject-dub",
    "42b-without-offline-titles",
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
