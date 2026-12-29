//! The steps of `store_library.json` the scanner runs, and the loop over the cases, shared
//! by the `store_library_*.rs` tests (#51). Include it with
//! `#[path = "common/library_ops.rs"] mod library_ops;` next to `mod common;`.
#![allow(dead_code)]

use mimamori_core::ledger::EpisodeState;
use mimamori_core::library::format_ranges;
use mimamori_service::library::{self, Options, Report};
use serde_json::{Map, Value, json};

use crate::common::library::{
    Replay, StepResult, VIDEO_EXTENSIONS, case_options, oracle, replay, runs_here,
};

/// The clock of Go's generator before a step sets one.
pub const START: i64 = 1_700_000_000;

/// The scanner options of a case: the test extensions, its thresholds or Go's defaults.
pub fn options(case: &Value) -> Options {
    let o = case_options(case);
    let get = |k: &str, d: u32| o.get(k).map_or(d, |v| u32::try_from(*v).expect("option"));
    Options {
        video_extensions: VIDEO_EXTENSIONS.iter().map(|e| (*e).to_owned()).collect(),
        max_removed_percent: get("max_removed_percent", 50),
        min_mass_files: get("min_mass_files", 4),
        min_mass_library: get("min_mass_library", 10),
    }
}

/// A problem as Go's generator wrote it (without `root_id`, which Go did not have).
pub fn problem(p: &library::Problem) -> Value {
    json!({"kind": p.kind.as_str(), "series_id": p.series_id, "message": p.message,
           "files": p.files, "at": p.at})
}

/// A report as Go's generator wrote it.
pub fn report(rep: &Report) -> Value {
    let problems: Vec<Value> = rep.problems.iter().map(problem).collect();
    let ledger: Vec<Value> = rep
        .ledger
        .iter()
        .map(|t| {
            json!({"series_id": t.series_id, "episode": t.episode,
                   "from": t.from.map_or("", EpisodeState::as_str), "to": t.to.as_str(),
                   "actor": t.actor, "reason": t.reason, "download_id": t.download_id,
                   "local_file_id": t.local_file_id, "local_path": t.local_path, "at": t.at})
        })
        .collect();
    json!({"rescanned": rep.rescanned, "removed": rep.removed, "held": rep.held,
           "problems": problems, "ledger": ledger, "attention": by_id(&rep.attention, |m| json!(m))})
}

fn by_id<V>(m: &std::collections::BTreeMap<i64, V>, f: impl Fn(&V) -> Value) -> Value {
    let o: Map<String, Value> = m.iter().map(|(id, v)| (id.to_string(), f(v))).collect();
    Value::Object(o)
}

pub fn int(step: &Value, k: &str) -> i64 {
    step[k].as_i64().unwrap_or_else(|| panic!("{k} in {step}"))
}

fn text(e: &mimamori_service::store::Error) -> String {
    e.to_string()
}

/// Runs one scanner step; `None` for a step it does not cover.
pub fn run_scan(r: &mut Replay<'_>, step: &Value, opts: &Options, now: i64) -> Option<StepResult> {
    let out = match step["op"].as_str().expect("op") {
        "scan" => library::scan(&mut r.st, &mut r.eng, opts, step["full"] == true, now)
            .map(|rep| report(&rep))
            .map_err(|e| text(&e)),
        "scan_series" => library::scan_series(
            &mut r.st,
            &mut r.eng,
            opts,
            int(step, "series_id"),
            step["full"] == true,
            now,
        )
        .map(|rep| report(&rep))
        .map_err(|e| text(&e)),
        "scan_stale" => library::scan_stale(r.st.conn())
            .map(|(state, stale)| json!({"stale": stale, "at": state.at, "catalog": state.catalog}))
            .map_err(|e| text(&e)),
        "load_attention" => library::load_attention(r.st.conn())
            .map(|a| by_id(&a, |m| json!(m)))
            .map_err(|e| text(&e)),
        "load_inventory" => library::load_inventory(r.st.conn())
            .map(|inv| by_id(&inv, |eps| json!(format_ranges(eps))))
            .map_err(|e| text(&e)),
        _ => return None,
    };
    Some(out)
}

/// The step function another packet adds: `None` for a step it does not cover.
pub type Extra<'f> = &'f dyn Fn(&mut Replay<'_>, &Value, i64) -> Option<StepResult>;

/// Replays every case `select` picks (at least `min` of them) with the scanner steps plus
/// `extra`, and fails with the first three mismatches.
pub fn replay_cases(select: &dyn Fn(&Value) -> bool, min: usize, extra: Extra<'_>) {
    let file = oracle();
    let masked: Vec<String> = file["masked"]
        .as_array()
        .expect("masked")
        .iter()
        .map(|m| m.as_str().expect("column").to_owned())
        .collect();
    let mut ran = 0;
    let mut failures = Vec::new();
    for (idx, case) in file["cases"].as_array().expect("cases").iter().enumerate() {
        if !select(case) || !runs_here(case) {
            continue;
        }
        ran += 1;
        let opts = options(case);
        let mut now = START;
        let mut run = |r: &mut Replay<'_>, step: &Value| -> StepResult {
            if let Some(n) = step["now"].as_i64() {
                now = n;
            }
            run_scan(r, step, &opts, now)
                .or_else(|| extra(r, step, now))
                .unwrap_or_else(|| panic!("no test runs step {step}"))
        };
        if let Some(m) = replay(&file, case, idx, &masked, &mut run) {
            failures.push(m);
        }
    }
    // Windows cannot hold the files of about half the cases.
    let min = if cfg!(windows) { min / 4 } else { min };
    assert!(ran >= min, "only {ran} cases selected, want {min}");
    assert!(
        failures.is_empty(),
        "{} of {ran} cases differ from Go; the first:\n{}",
        failures.len(),
        failures
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n")
    );
}
