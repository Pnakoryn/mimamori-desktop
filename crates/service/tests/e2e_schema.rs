//! The e2e scenarios (#109): every file of `testdata/shared/scenarios/` parses with the schema
//! (`common/e2e/scenario.rs`, Go's `scenario.go` with unknown keys rejected), and the triage
//! (`testdata/go-oracle/README.md`, "E2E scenarios (step 9)") names every file exactly once:
//! the test target that runs it, or why the desktop skips it. Skipped scenarios are printed
//! with their reason.

mod common;

use std::collections::BTreeSet;

use common::e2e::scenario;

/// Where each scenario runs (`tests/<target>.rs`), or `skip: <reason>`.
const TRIAGE: [(&str, &str); 59] = [
    (
        "01-dry-run-singles",
        "skip: dry run; the point is that nothing reaches the client",
    ),
    ("02-finished-series-batch", "e2e"),
    ("03-gap-filling-batch", "e2e"),
    ("04-airing-weekly", "e2e"),
    ("05-same-title-seasons", "e2e_plan"),
    ("05b-same-title-episode-count", "e2e_plan"),
    ("05c-same-title-file-names", "e2e_plan"),
    ("05d-same-title-sibling-folder", "e2e_plan"),
    ("05e-unmapped-folder-needs-attention", "e2e_plan"),
    ("06-other-season-is-not-picked", "e2e_plan"),
    ("06b-unlisted-season-is-not-picked", "e2e_plan"),
    ("07-absolute-numbering", "e2e_plan"),
    ("08-backoff", "e2e_plan"),
    ("09-adopt-existing-torrent", "e2e"),
    ("10-stalled-download-fallback", "e2e"),
    ("11-completed-download-rescan", "e2e"),
    ("12-service-outages", "e2e_queue"),
    ("13-library-mount-missing", "e2e_plan"),
    ("14-library-season-subfolders", "e2e_plan"),
    ("15-library-absolute-numbering", "e2e_plan"),
    ("16-library-batch-folders", "e2e_plan"),
    ("17-library-specials-and-extras", "e2e_plan"),
    ("18-library-unplaceable-files", "e2e_plan"),
    ("19-release-preferences", "e2e_plan"),
    ("20-movie-and-tv-entries", "e2e_plan"),
    (
        "21-animetosho-fallback",
        "skip: AnimeTosho is not in the desktop",
    ),
    (
        "22-animetosho-duplicate-infohash",
        "skip: AnimeTosho is not in the desktop",
    ),
    (
        "23-animetosho-disabled-by-default",
        "skip: AnimeTosho is not in the desktop",
    ),
    ("24-ledger-delete-after-watch", "e2e_ledger"),
    ("25-ledger-re-request", "e2e_ledger"),
    ("26-ledger-stall-then-fallback", "e2e_ledger"),
    ("27-gates-after-progress-preset", "e2e_ledger"),
    ("27-removal-single-file-deleted", "e2e_ledger"),
    ("28-gates-all-missing-preset", "e2e_ledger"),
    ("28-removal-unmounted-share", "e2e_ledger"),
    ("29-gates-look-ahead-and-run-caps", "e2e_ledger"),
    ("29-removal-mass-disappearance", "e2e_ledger"),
    ("30-gates-air-date-window", "e2e_ledger"),
    ("30-removal-renamed-or-moved", "e2e_ledger"),
    ("31-gates-list-status-and-format", "e2e_ledger"),
    ("32-approve-mode-queue", "e2e_queue"),
    ("33-ignore-skip-block-request", "e2e_ledger"),
    ("35-ignore-with-approval-and-removed", "e2e_queue"),
    ("36-manual-search-and-grab", "e2e_queue"),
    ("37-continuous-numbering-later-season-only", "e2e_plan"),
    ("37-plan-scans-after-sync", "e2e_plan"),
    ("38-language-preferences", "e2e_plan"),
    ("38b-language-preferences-per-series", "e2e_plan"),
    ("38c-language-preferences-reject-dub", "e2e_plan"),
    ("39-subsplease-airing-feed", "e2e_queue"),
    (
        "39-two-lists-one-series",
        "skip: MyAnimeList lists come in a later release",
    ),
    (
        "40-mal-list-only",
        "skip: MyAnimeList lists come in a later release",
    ),
    (
        "41-duplicate-claim-holds-until-merged",
        "skip: MyAnimeList lists come in a later release",
    ),
    (
        "42-kitsu-list-merges-with-anilist",
        "skip: Kitsu lists come in a later release",
    ),
    (
        "42-offline-titles",
        "skip: the offline database as a metadata provider comes in a later release",
    ),
    ("42-torznab-indexer", "skip: Torznab is not in the desktop"),
    ("42b-without-offline-titles", "e2e_plan"),
    (
        "43-myanimelist-adapter-one-series",
        "skip: MyAnimeList lists come in a later release",
    ),
    (
        "44-three-lists-one-series",
        "skip: MyAnimeList and Kitsu lists come in a later release",
    ),
];

/// The test targets that run scenarios.
const TARGETS: [&str; 4] = ["e2e", "e2e_plan", "e2e_ledger", "e2e_queue"];

#[test]
fn every_scenario_parses() {
    let errors: Vec<String> = scenario::names()
        .iter()
        .filter_map(|n| scenario::load(n).err())
        .collect();
    assert!(
        errors.is_empty(),
        "{} scenarios do not parse:\n{}",
        errors.len(),
        errors.join("\n")
    );
}

#[test]
fn the_triage_names_every_scenario_once() {
    let files: BTreeSet<String> = scenario::names().into_iter().collect();
    let triaged: BTreeSet<String> = TRIAGE.iter().map(|(n, _)| (*n).to_owned()).collect();
    assert_eq!(triaged.len(), TRIAGE.len(), "a scenario is triaged twice");
    assert_eq!(files, triaged, "the triage and the scenario files differ");
    for (name, target) in TRIAGE {
        assert!(
            target.starts_with("skip: ") || TARGETS.contains(&target),
            "{name}: unknown target {target:?}"
        );
        if let Some(reason) = target.strip_prefix("skip: ") {
            eprintln!("skipped {name}: {reason}");
        }
    }
    let ported = TRIAGE
        .iter()
        .filter(|(_, t)| !t.starts_with("skip: "))
        .count();
    assert_eq!(ported, 47, "the README counts 47 ported scenarios");
}

#[test]
fn defaults_follow_go() {
    let s = scenario::load("02-finished-series-batch").expect("load");
    assert_eq!(s.now.as_deref(), Some(scenario::DEFAULT_NOW));
    assert!(!s.steps.is_empty());
    let dir = std::env::temp_dir().join(format!("mimamori-e2e-schema-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    for (file, body, want) in [
        (
            "unknown.yaml",
            "name: x\nsteps: [{}]\nqbit_tagz: []\n",
            "unknown field",
        ),
        ("noname.yaml", "steps: [{}]\n", "no name"),
        ("nosteps.yaml", "name: x\n", "no steps"),
        (
            "variant.yaml",
            "name: x\nsteps: [{}]\nvariants: [{gates: {}}]\n",
            "variant 1 has no name",
        ),
    ] {
        let p = dir.join(file);
        std::fs::write(&p, body).expect("write");
        let err = scenario::load_path(&p).expect_err(file);
        assert!(err.contains(want), "{file}: {err}");
    }
}
