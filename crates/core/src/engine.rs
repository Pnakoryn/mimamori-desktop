//! The built-in engine's pure rules, ported from mimamori v0.1.0
//! `internal/client/embedded/rules.go` and `engine.go`: stall, queue, admit, seeding.
//! No IO, no clock, no torrent library; the managed engine supplies the inputs.

use std::collections::BTreeSet;
use std::time::Duration;

/// How much longer a torrent with connected peers may go without data than one without.
pub const CONNECTED_STALL_FACTOR: u32 = 5;
/// How long a torrent may stall without peers before it gets a fresh start.
pub const STALL_AFTER: Duration = Duration::from_secs(60);
/// Seconds between saves of the torrents' totals.
pub const SAVE_EVERY: i64 = 30;
/// Seconds between asks whether a finished torrent is done seeding.
pub const FINISHED_EVERY: i64 = 30;
/// Default number of torrents that download at once.
pub const DEFAULT_MAX_ACTIVE: u32 = 5;
/// Default seed ratio.
pub const DEFAULT_SEED_RATIO: f64 = 1.0;
/// Default seeding time in seconds (7 days).
pub const DEFAULT_SEED_TIME: i64 = 7 * 86_400;

/// Whether a stalled torrent gets a fresh start: `(act, close_conns)`.
///
/// `quiet` is the time without peers (none connected) or without data (peers connected);
/// `since_action` the time since the last fresh start, `None` if never.
#[must_use]
pub fn stall_due(
    peers: u32,
    quiet: Duration,
    since_action: Option<Duration>,
    stall_after: Duration,
) -> (bool, bool) {
    let limit = if peers > 0 {
        stall_after.saturating_mul(CONNECTED_STALL_FACTOR)
    } else {
        stall_after
    };
    let waited = since_action.map_or(quiet, |s| quiet.min(s));
    if waited < limit {
        (false, false)
    } else {
        (true, peers > 0)
    }
}

/// The hashes held back by `max_active`: of the torrents that wait for data, as
/// `(added_at, hash)`, all but the oldest `max_active`. `max_active == 0` holds none.
#[must_use]
pub fn held(waiting: &[(i64, &str)], max_active: u32) -> BTreeSet<String> {
    if max_active == 0 {
        return BTreeSet::new();
    }
    let mut sorted = waiting.to_vec();
    sorted.sort_unstable();
    sorted
        .into_iter()
        .skip(max_active as usize)
        .map(|(_, h)| h.to_owned())
        .collect()
}

/// One other torrent, as `may_download` sees it.
#[allow(clippy::struct_excessive_bools)] // mirrors Go's four flags
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Slot {
    /// The torrent is stopped.
    pub stopped: bool,
    /// The queue holds it back.
    pub held: bool,
    /// It finished downloading.
    pub completed: bool,
    /// The engine refused it.
    pub refused: bool,
}

impl Slot {
    fn takes_slot(self) -> bool {
        !self.stopped && !self.held && !self.completed && !self.refused
    }
}

/// Whether a new or restored torrent gets a download slot among `others`.
#[must_use]
pub fn may_download(others: &[Slot], max_active: u32) -> bool {
    max_active == 0 || others.iter().filter(|s| Slot::takes_slot(**s)).count() < max_active as usize
}

/// When a finished torrent is done seeding.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SeedLimits {
    /// Upload/size ratio to reach; 0 is off.
    pub ratio: f64,
    /// Seconds to seed; 0 is off.
    pub seed_time: i64,
}

/// Whether a finished torrent reached its ratio or seeding time. Both off: never done.
#[must_use]
#[allow(clippy::cast_precision_loss)] // float64 division, as Go
pub fn seeding_done(
    l: &SeedLimits,
    uploaded: u64,
    total: u64,
    completed_at: i64,
    now: i64,
) -> bool {
    if l.ratio > 0.0 && total > 0 && uploaded as f64 / total as f64 >= l.ratio {
        return true;
    }
    l.seed_time > 0 && now.saturating_sub(completed_at) >= l.seed_time
}

/// Bytes uploaded since the last look at the counter; a counter that went down means the
/// torrent started again, so the whole `seen` is new.
#[must_use]
pub fn uploaded_delta(last_seen: u64, seen: u64) -> u64 {
    if seen >= last_seen {
        seen - last_seen
    } else {
        seen
    }
}
