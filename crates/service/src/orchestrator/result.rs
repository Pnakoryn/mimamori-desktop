//! A run's result: steps, counters, kinds and the steps text, ported from mimamori v0.1.0
//! `internal/orchestrator/result.go`.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use super::notify;
use crate::{dispatch, listsync, planner};

pub const STATUS_OK: &str = "ok";
pub const STATUS_DEGRADED: &str = "degraded";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_SKIPPED: &str = "skipped";

/// One step of a run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(rename = "ms", default)]
    pub millis: i64,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde `skip_serializing_if` passes a reference
fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// The counters of a run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub steps: Vec<Step>,
    pub series_added: i64,
    pub series_updated: i64,
    pub series_unmonitored: i64,
    pub files_scanned: i64,
    pub files_present: i64,
    pub files_unknown: i64,
    pub series_wanted: i64,
    pub episodes_wanted: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub series_attention: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub library_problems: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub episodes_held: i64,
    pub queries: i64,
    pub releases_seen: i64,
    pub candidates: i64,
    pub picks: i64,
    pub unresolved: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub picks_capped: i64,
    pub added: i64,
    pub adopted: i64,
    pub dispatch_failed: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub queued: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub approvals_pending: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub approvals_expired: i64,
    pub completed: i64,
    pub stalled: i64,
    pub failed: i64,
    pub vanished: i64,
    pub track_adopted: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub ledger_changes: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// The kind of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Run,
    Sync,
    Feeds,
    Backfill,
    Track,
    Scan,
    Series,
}

impl Kind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Sync => "sync",
            Self::Feeds => "feeds",
            Self::Backfill => "backfill",
            Self::Track => "track",
            Self::Scan => "scan",
            Self::Series => "series",
        }
    }

    /// The kind of an exact name; anything else is `None`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Run,
            Self::Sync,
            Self::Feeds,
            Self::Backfill,
            Self::Track,
            Self::Scan,
            Self::Series,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }
}

/// What one run did.
#[derive(Clone, Debug)]
pub struct RunResult {
    /// 0: a quiet track run, not recorded.
    pub run_id: i64,
    pub kind: Kind,
    pub queue: bool,
    pub started: i64,
    pub finished: i64,
    pub stats: Stats,
    pub error: Option<String>,
    pub sync: Option<listsync::SyncResult>,
    pub plan: Option<planner::Plan>,
    pub dispatch: Option<dispatch::Report>,
    pub track: Option<dispatch::TrackReport>,
    pub events: Vec<notify::Event>,
}

impl RunResult {
    /// Whether the run did or hit something worth recording.
    #[must_use]
    pub fn eventful(&self) -> bool {
        let s = &self.stats;
        s.completed + s.stalled + s.failed + s.vanished + s.track_adopted > 0
            || !s.errors.is_empty()
            || s.steps
                .iter()
                .any(|st| st.status != STATUS_OK && st.status != STATUS_SKIPPED)
    }

    /// The steps as aligned text (Go's `WriteSteps`).
    #[must_use]
    pub fn write_steps(&self) -> String {
        let mode = if self.queue { ", approve mode" } else { "" };
        let mut out = format!("Run {} ({}{mode})\n", self.run_id, self.kind.as_str());
        let rows: Vec<[String; 4]> = self
            .stats
            .steps
            .iter()
            .map(|st| {
                let took = if st.status == STATUS_SKIPPED {
                    String::new()
                } else {
                    duration_text(st.millis)
                };
                [
                    format!("  {}", st.name),
                    st.status.clone(),
                    took,
                    step_text(st),
                ]
            })
            .collect();
        let mut widths = [0usize; 3];
        for row in &rows {
            for (w, cell) in widths.iter_mut().zip(row) {
                *w = (*w).max(cell.chars().count() + 2);
            }
        }
        for row in &rows {
            for (cell, w) in row.iter().zip(widths) {
                out.push_str(cell);
                out.extend(std::iter::repeat_n(' ', w - cell.chars().count()));
            }
            // The last cell is written as it is.
            out.push_str(&row[3]);
            out.push('\n');
        }
        for e in &self.stats.errors {
            let _ = writeln!(out, "  ! {e}");
        }
        out
    }
}

fn step_text(st: &Step) -> String {
    if st.error.is_empty() {
        return st.summary.clone();
    }
    let joined = format!("{}; {}", st.error, st.summary);
    let t = joined.trim();
    t.strip_suffix(';').unwrap_or(t).to_owned()
}

/// Go's `time.Duration.String()` of whole milliseconds.
fn duration_text(ms: i64) -> String {
    if ms <= 0 {
        return "0s".to_owned();
    }
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let rest = ms % 60_000;
    let (sec, frac) = (rest / 1000, rest % 1000);
    let mut secs = sec.to_string();
    if frac != 0 {
        let f = format!("{frac:03}");
        secs = format!("{secs}.{}", f.trim_end_matches('0'));
    }
    let (m, h) = ((ms / 60_000) % 60, ms / 3_600_000);
    if h > 0 {
        format!("{h}h{m}m{secs}s")
    } else if m > 0 {
        format!("{m}m{secs}s")
    } else {
        format!("{secs}s")
    }
}
