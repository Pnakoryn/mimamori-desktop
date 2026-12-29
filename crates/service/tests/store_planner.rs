//! The whole planning pass (#95, step 8), ported from mimamori v0.1.0 `internal/planner`
//! `Planner.Plan` then `Save`, with the backfill stage: targeted searches by the series' search
//! titles, refinement of cut-off answers, the query budget and per-series cap, exponential
//! backoff in `search_state`, and the unresolved reasons. Every case of
//! `testdata/go-oracle/store_planner.json` whose request includes backfill (`request.mode` 0, 2
//! or 3) must give Go's plan, send each fake source Go's queries and leave every table as Go left
//! it. The feeds-only cases are `store_planner_feeds.rs`.
//!
//! The allowed differences from Go are `common::planner::GO_ONLY`; nothing else may differ.

mod common;

use common::planner;
use mimamori_service::planner::Mode;
use serde_json::Value;

fn with_backfill(case: &Value) -> bool {
    planner::mode(case) != Mode::Feeds
}

#[test]
fn plans_with_backfill_match_go() {
    planner::run("plans with backfill", with_backfill, 399);
}
