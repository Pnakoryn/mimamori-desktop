//! Giving up on episodes whose releases keep dying (`gaveup.go`).

use std::collections::BTreeMap;

use crate::ledger::{ACTOR_USER, EpisodeState};
use crate::library::format_ranges;

/// How many releases of an episode may die before the planner stops picking one for it.
pub const MAX_DEAD_RELEASES: usize = 3;

/// The why of a candidate for an episode the planner gave up on.
pub const DEAD_RELEASES_WHY: &str = "gave up after 3 releases that did not download";

/// A download's state (`store.DownloadState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadState {
    Queued,
    Downloading,
    Completed,
    Failed,
    Stalled,
    Removed,
}

impl DownloadState {
    /// The stored text to a state.
    #[must_use]
    pub fn parse(s: &str) -> Option<DownloadState> {
        Some(match s {
            "queued" => DownloadState::Queued,
            "downloading" => DownloadState::Downloading,
            "completed" => DownloadState::Completed,
            "failed" => DownloadState::Failed,
            "stalled" => DownloadState::Stalled,
            "removed" => DownloadState::Removed,
            _ => return None,
        })
    }

    /// The stored text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            DownloadState::Queued => "queued",
            DownloadState::Downloading => "downloading",
            DownloadState::Completed => "completed",
            DownloadState::Failed => "failed",
            DownloadState::Stalled => "stalled",
            DownloadState::Removed => "removed",
        }
    }
}

/// What the give-up rule reads of a download.
#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    /// The state.
    pub state: DownloadState,
    /// The progress, 0 to 1.
    pub progress: f64,
    /// The first episode of the range, when stored.
    pub ep_from: Option<u32>,
    /// The last episode of the range, when stored.
    pub ep_to: Option<u32>,
    /// The episodes it holds, when listed.
    pub episodes: Option<Vec<u32>>,
    /// When it was added (Unix seconds).
    pub added_at: i64,
}

/// One episode state change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpisodeEvent {
    /// The episode.
    pub episode: u32,
    /// The state it changed to.
    pub to: EpisodeState,
    /// Who changed it.
    pub actor: String,
    /// When (Unix seconds).
    pub at: i64,
}

/// A series with episodes the planner gave up on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GaveUp {
    /// The series.
    pub series_id: i64,
    /// Its title.
    pub series_title: String,
    /// The episodes.
    pub episodes: Vec<u32>,
}

impl GaveUp {
    /// The episodes as `1-3, 5`.
    #[must_use]
    pub fn ranges(&self) -> String {
        format_ranges(&self.episodes)
    }
}

/// Whether `d` ended without completing: failed, or removed before it was complete.
#[must_use]
pub fn dead(d: &Download) -> bool {
    matches!(d.state, DownloadState::Failed | DownloadState::Removed) && d.progress < 1.0
}

/// Whether `dls` (one series' downloads) hold enough dead ones for [`gave_up_episodes`] to find
/// any episode.
#[must_use]
pub fn may_give_up(dls: &[Download]) -> bool {
    dls.iter().filter(|d| dead(d)).count() >= MAX_DEAD_RELEASES
}

/// The episodes of `eps` the planner gives up on: [`MAX_DEAD_RELEASES`] dead downloads of `dls`
/// cover it, counting only those added at or after the episode's newest "Download again"
/// request in `history`. A download without an episode range covers every episode.
#[must_use]
pub fn gave_up_episodes(dls: &[Download], history: &[EpisodeEvent], eps: &[u32]) -> Vec<u32> {
    if !may_give_up(dls) {
        return Vec::new();
    }
    let mut asked: BTreeMap<u32, i64> = BTreeMap::new();
    for e in history {
        if e.to == EpisodeState::Wanted && e.actor == ACTOR_USER {
            let cur = asked.entry(e.episode).or_insert(i64::MIN);
            if e.at > *cur {
                *cur = e.at;
            }
        }
    }
    eps.iter()
        .copied()
        .filter(|ep| {
            let since = asked.get(ep).copied().unwrap_or(i64::MIN);
            let n = dls
                .iter()
                .filter(|d| dead(d) && covers(d, *ep) && d.added_at >= since)
                .count();
            n >= MAX_DEAD_RELEASES
        })
        .collect()
}

/// Whether download `d` was for episode `ep`.
fn covers(d: &Download, ep: u32) -> bool {
    if let Some(e) = &d.episodes {
        return e.contains(&ep);
    }
    if let (Some(from), Some(to)) = (d.ep_from, d.ep_to) {
        return ep >= from && ep <= to;
    }
    true
}
