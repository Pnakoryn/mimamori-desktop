//! Which episodes of a series still have to be downloaded, ported from mimamori's
//! `internal/wanted` (`wanted.go`, and `SeriesGates` of `calculator.go`): expected − local −
//! in-flight − recently archived, then whatever the download gates keep out (the episode
//! ledger, list status, format, list progress, air date, look-ahead).
//!
//! [`compute`] is the pure core; gathering its inputs from the store is not part of this port.

use std::collections::{BTreeMap, BTreeSet};

use crate::gates::{self, Config, Facts, Name, Rejected};
use crate::ledger::{EpisodeRecord, EpisodeState};

/// A gate preset, a shortcut for the list-progress gate ([`gates::preset_patch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Wants every aired episode that is not on disk (the default): the list-progress gate
    /// is off.
    AllMissing,
    /// Only wants episodes after the user's `AniList` progress: the list-progress gate is on
    /// without an offset.
    AfterProgress,
    /// Any other list-progress setting; not [`Policy::valid`].
    Custom,
}

impl Policy {
    /// The policy named `s`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Policy> {
        [Policy::AllMissing, Policy::AfterProgress, Policy::Custom]
            .into_iter()
            .find(|p| p.as_str() == s)
    }

    /// The policy's name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Policy::AllMissing => gates::PRESET_ALL_MISSING,
            Policy::AfterProgress => gates::PRESET_AFTER_PROGRESS,
            Policy::Custom => gates::PRESET_CUSTOM,
        }
    }

    /// Whether this is a known policy (`custom` is not).
    #[must_use]
    pub fn valid(self) -> bool {
        self != Policy::Custom
    }

    /// `base` with the preset applied (`base` itself for an unknown policy, or when the
    /// preset does not apply).
    #[must_use]
    pub fn preset(self, base: &Config) -> Config {
        gates::preset_patch(self.as_str())
            .ok()
            .and_then(|patch| base.apply(Some(&patch)).ok())
            .unwrap_or_else(|| base.clone())
    }
}

/// Names the policy `c` corresponds to ([`gates::preset_of`]; `custom` is not valid).
///
/// # Panics
/// Never: [`gates::preset_of`] only returns the three policy names.
#[must_use]
pub fn preset_of(c: &Config) -> Policy {
    Policy::parse(&gates::preset_of(c)).expect("gates::preset_of returns a policy name")
}

/// How long a completed download counts as present while the library has not (yet) picked it
/// up, in seconds.
pub const DEFAULT_GRACE: i64 = 48 * 3600;

/// Why an expected episode is not wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Already in the library.
    Local,
    /// Queued or downloading.
    InFlight,
    /// Downloaded within the grace period.
    Archived,
    /// The series is not monitored.
    Unmonitored,
    /// The library may hold the episode in files the scan could not place (a folder whose
    /// name fits several series); nothing is wanted until it is mapped.
    Attention,
    /// Ledger gate: downloaded or on disk once, now gone.
    AcquiredRemoved,
    /// Ledger gate: watched.
    Watched,
    /// Ledger gate: skipped.
    Skipped,
    /// Ledger gate: blocked.
    Blocked,
    /// Ledger gate: unavailable.
    Unavailable,
    /// The list-status gate.
    ListStatus,
    /// The format gate.
    Format,
    /// The list-progress gate: at or before the list progress (`after_progress`).
    ListProgress,
    /// The air-date gate.
    AirDate,
    /// The look-ahead gate.
    LookAhead,
}

impl Reason {
    /// Every reason.
    pub const ALL: &'static [Reason] = &[
        Reason::Local,
        Reason::InFlight,
        Reason::Archived,
        Reason::Unmonitored,
        Reason::Attention,
        Reason::AcquiredRemoved,
        Reason::Watched,
        Reason::Skipped,
        Reason::Blocked,
        Reason::Unavailable,
        Reason::ListStatus,
        Reason::Format,
        Reason::ListProgress,
        Reason::AirDate,
        Reason::LookAhead,
    ];

    /// The reason's name; for the gates other than the ledger it is the gate's name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Local => "local",
            Reason::InFlight => "in_flight",
            Reason::Archived => "archived",
            Reason::Unmonitored => "unmonitored",
            Reason::Attention => "attention",
            Reason::AcquiredRemoved => "acquired_removed",
            Reason::Watched => "watched",
            Reason::Skipped => "skipped",
            Reason::Blocked => "blocked",
            Reason::Unavailable => "unavailable",
            Reason::ListStatus => "list_status",
            Reason::Format => "format",
            Reason::ListProgress => "list_progress",
            Reason::AirDate => "air_date",
            Reason::LookAhead => "look_ahead",
        }
    }

    /// The reason named `s`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Reason> {
        Self::ALL.iter().copied().find(|r| r.as_str() == s)
    }
}

/// Why an upper bound is uncertain ([`Report::upper_bound`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpperBound {
    /// FINISHED without an episode count.
    CountUnknown,
    /// RELEASING or HIATUS without a next airing episode.
    AiringUnknown,
    /// CANCELLED; fewer episodes may have aired than planned.
    Cancelled,
}

impl UpperBound {
    /// The name the API uses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            UpperBound::CountUnknown => "count_unknown",
            UpperBound::AiringUnknown => "airing_unknown",
            UpperBound::Cancelled => "cancelled",
        }
    }
}

/// The airing and list data the calculation needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Series {
    pub id: i64,
    pub format: String,
    /// As `AniList` reports it: FINISHED, RELEASING, `NOT_YET_RELEASED`, CANCELLED, HIATUS.
    pub airing_status: String,
    /// `None` (or 0) = unknown.
    pub episodes: Option<u32>,
    /// The next episode to air (RELEASING).
    pub next_airing_ep: Option<u32>,
    /// When it airs, Unix seconds.
    pub next_airing_at: Option<i64>,
    pub list_status: String,
    pub progress: u32,
    pub monitored: bool,
}

/// A completed download covering one episode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Archived {
    pub episode: u32,
    /// When it finished, Unix seconds; `None` = Go's zero time.
    pub at: Option<i64>,
}

/// Everything [`compute`] needs for one series.
#[derive(Clone, Debug, Default)]
pub struct Input {
    pub series: Series,
    /// The series' effective gate configuration.
    pub gates: Config,
    /// The whole episodes on disk.
    pub local: Vec<u32>,
    /// Episodes of downloads that are queued, downloading or stalled (database state merged
    /// with the client's torrents).
    pub in_flight: Vec<u32>,
    /// Episodes of completed downloads with the time they finished.
    pub archived: Vec<Archived>,
    /// The highest episode any release of the series reports; 0 = none.
    pub max_seen: u32,
    /// Unix seconds.
    pub now: i64,
    /// Seconds.
    pub grace: i64,
    /// The reasons the series needs attention. With any, no episode that is not on disk is
    /// wanted.
    pub attention: Vec<String>,
    /// The episodes' ledger records, for the ledger gate.
    pub ledger: BTreeMap<u32, EpisodeRecord>,
    /// Episodes the user asked for again (ledger state wanted, set by a person). Neither a
    /// recent download nor any gate keeps them out.
    pub requested: Vec<u32>,
    /// Episodes on disk the user asked to replace with another release.
    pub replace: Vec<u32>,
    /// The earliest upload of a single-episode release per episode (Unix seconds): the
    /// air-date gate's fallback when `AniList`'s schedule cannot tell.
    pub first_seen: BTreeMap<u32, i64>,
}

/// An expected episode that is not wanted, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exclusion {
    pub episode: u32,
    pub reason: Reason,
    /// The gate that kept the episode out; `None` for the facts (local, in flight, archived,
    /// unmonitored, attention).
    pub gate: Option<Name>,
    /// Says why in words (gate vetoes only).
    pub detail: String,
    /// When the download finished ([`Reason::Archived`] only).
    pub at: Option<i64>,
}

/// The outcome for one series.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub series_id: i64,
    /// The preset the list-progress gate corresponds to.
    pub policy: Policy,
    /// The configuration the series was evaluated with.
    pub gates: Config,
    /// The episodes that should exist by now.
    pub expected: Vec<u32>,
    /// The expected episodes still to be downloaded.
    pub wanted: Vec<u32>,
    /// Every expected episode that is not wanted, ascending.
    pub excluded: Vec<Exclusion>,
    /// Set when the episode count was not known and `expected` came from the highest episode
    /// seen in releases (more may exist).
    pub uncertain_upper_bound: bool,
    /// Why the upper bound is uncertain; `None` when it is not.
    pub upper_bound: Option<UpperBound>,
    /// Series-level remarks ("not yet released", "no episode count").
    pub notes: Vec<String>,
    /// The reasons the series needs the user before anything of it is planned: its episodes
    /// may be on disk in files the scan could not place. Its missing episodes are excluded
    /// with [`Reason::Attention`].
    pub attention: Vec<String>,
    /// The wanted episodes the user asked for again; a release downloaded before may be
    /// picked for them. It includes the replacements being looked for.
    pub requested: Vec<u32>,
    /// The episodes on disk with a pending replacement: wanted (and requested) while no
    /// replacement is open, excluded as local while one is (in flight, or ledger state
    /// upgrading).
    pub replace: Vec<u32>,
}

impl Report {
    /// `wanted` formatted as `1-3, 5`.
    #[must_use]
    pub fn wanted_ranges(&self) -> String {
        format_ranges(&self.wanted)
    }

    /// The excluded episodes with the given reason.
    #[must_use]
    pub fn excluded_by(&self, reason: Reason) -> Vec<u32> {
        self.excluded
            .iter()
            .filter(|e| e.reason == reason)
            .map(|e| e.episode)
            .collect()
    }

    /// The exclusions a gate made.
    #[must_use]
    pub fn gated(&self) -> Vec<&Exclusion> {
        self.excluded.iter().filter(|e| e.gate.is_some()).collect()
    }
}

/// Formats episodes as ranges: runs of consecutive numbers (each next = previous + 1) become
/// `a-b`, singles stay `a`, joined with `, `. The input is neither sorted nor deduplicated.
#[must_use]
pub fn format_ranges(eps: &[u32]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < eps.len() {
        let mut j = i;
        while j + 1 < eps.len() && eps[j].checked_add(1) == Some(eps[j + 1]) {
            j += 1;
        }
        parts.push(if j > i {
            format!("{}-{}", eps[i], eps[j])
        } else {
            eps[i].to_string()
        });
        i = j + 1;
    }
    parts.join(", ")
}

/// The gate configuration of one series: `global` with the series' own overrides (the raw
/// JSON as stored, `None` for none).
///
/// # Errors
/// [`Rejected`] with `global` when the stored patch does not parse, else as
/// [`Config::apply`].
pub fn series_gates(global: &Config, raw: Option<&str>) -> Result<Config, Rejected> {
    let patch = match raw.map(gates::parse_patch).transpose() {
        Ok(p) => p.flatten(),
        Err(error) => {
            return Err(Rejected {
                config: global.clone(),
                error,
            });
        }
    };
    global.apply(patch.as_ref())
}

/// Works out the wanted episodes of one series: the facts (monitored, on disk, in flight,
/// asked for again, recently downloaded) first, then the gate chain over the rest.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn compute(input: &Input) -> Report {
    let mut res = Report {
        series_id: input.series.id,
        policy: preset_of(&input.gates),
        gates: input.gates.clone(),
        expected: Vec::new(),
        wanted: Vec::new(),
        excluded: Vec::new(),
        uncertain_upper_bound: false,
        upper_bound: None,
        notes: Vec::new(),
        attention: input.attention.clone(),
        requested: Vec::new(),
        replace: Vec::new(),
    };
    let hi = expected_upper(input, &mut res);
    res.expected = (1..=hi).collect();

    let local: BTreeSet<u32> = input.local.iter().copied().collect();
    let in_flight: BTreeSet<u32> = input.in_flight.iter().copied().collect();
    let mut requested: BTreeSet<u32> = input.requested.iter().copied().collect();
    let mut replace: BTreeSet<u32> = input.replace.iter().copied().collect();
    let mut archived: BTreeMap<u32, i64> = BTreeMap::new();
    for a in &input.archived {
        if let Some(at) = a.at
            && input.grace > 0
            && input.now.saturating_sub(at) <= input.grace
        {
            let slot = archived.entry(a.episode).or_insert(at);
            *slot = (*slot).max(at);
        }
    }

    // A series set to "Nothing" downloads nothing: an explicit request or a replacement goes
    // to the gates like any missing episode, and the list-status gate keeps it out.
    if input.gates.downloads_nothing() {
        requested.clear();
        replace.clear();
    }
    let monitored = input.series.monitored;
    let fact = |episode, reason, at| Exclusion {
        episode,
        reason,
        gate: None,
        detail: String::new(),
        at,
    };
    let mut open: Vec<u32> = Vec::new(); // the missing episodes the facts leave to the gates
    for &ep in &res.expected.clone() {
        let state = input.ledger.get(&ep).and_then(|r| r.state);
        // A replacement of an episode the user skipped or blocked since is not looked for: the
        // user's later "never download it" wins.
        let replacing = replace.contains(&ep)
            && state != Some(EpisodeState::Skipped)
            && state != Some(EpisodeState::Blocked);
        let (is_local, flying, arch) = (
            local.contains(&ep),
            in_flight.contains(&ep),
            archived.get(&ep).copied(),
        );
        if is_local && replacing {
            res.replace.push(ep);
        }
        if is_local
            && replacing
            && monitored
            && input.attention.is_empty()
            && !flying
            && state != Some(EpisodeState::Upgrading)
        {
            // The user asked for another release of a file on disk: wanted like a request. Not
            // while a replacement is open (downloading, or downloaded with the old file not
            // moved away yet): a second one would leave several files for the episode.
            res.requested.push(ep);
        } else if is_local {
            res.excluded.push(fact(ep, Reason::Local, None));
        } else if !monitored && flying {
            res.excluded.push(fact(ep, Reason::InFlight, None));
        } else if !monitored && arch.is_some() {
            res.excluded.push(fact(ep, Reason::Archived, arch));
        } else if !monitored {
            res.excluded.push(fact(ep, Reason::Unmonitored, None));
        } else if !input.attention.is_empty() {
            res.excluded.push(fact(ep, Reason::Attention, None));
        } else if flying {
            res.excluded.push(fact(ep, Reason::InFlight, None));
        } else if requested.contains(&ep) {
            res.requested.push(ep);
        } else if arch.is_some() {
            res.excluded.push(fact(ep, Reason::Archived, arch));
        } else {
            open.push(ep);
        }
    }
    if !open.is_empty() {
        let s = &input.series;
        let out = input.gates.evaluate(
            &Facts {
                series: gates::Series {
                    id: s.id,
                    format: s.format.clone(),
                    airing_status: s.airing_status.clone(),
                    list_status: s.list_status.clone(),
                    progress: s.progress,
                    next_airing_ep: s.next_airing_ep,
                    next_airing_at: s.next_airing_at,
                },
                now: input.now,
                ledger: input.ledger.clone(),
                on_disk: input.local.clone(),
                in_flight: input.in_flight.clone(),
                requested: res.requested.clone(),
                first_seen: input.first_seen.clone(),
            },
            &open,
        );
        for v in out.vetoes {
            let reason = Reason::parse(&v.code).unwrap_or(match v.gate {
                Name::ListStatus => Reason::ListStatus,
                Name::Format => Reason::Format,
                Name::ListProgress => Reason::ListProgress,
                Name::AirDate => Reason::AirDate,
                _ => Reason::LookAhead,
            });
            res.excluded.push(Exclusion {
                episode: v.episode,
                reason,
                gate: Some(v.gate),
                detail: v.detail,
                at: None,
            });
        }
        res.wanted.extend(out.allowed);
    }
    res.wanted.extend(res.requested.iter().copied());
    res.wanted.sort_unstable();
    res.excluded.sort_by_key(|e| e.episode);
    res
}

/// The highest episode that should exist by now; records notes and the uncertainty flag on
/// `res`.
fn expected_upper(input: &Input, res: &mut Report) -> u32 {
    let s = &input.series;
    let known = s.episodes.unwrap_or(0);
    // The fallback when `AniList` cannot tell: the highest episode seen, never above a known
    // total.
    let mut from_releases = |code: UpperBound, why: &str| {
        res.uncertain_upper_bound = true;
        res.upper_bound = Some(code);
        res.notes.push(why.to_owned());
        if known > 0 {
            input.max_seen.min(known)
        } else {
            input.max_seen
        }
    };
    match s.airing_status.as_str() {
        "FINISHED" if known > 0 => known,
        "FINISHED" => from_releases(
            UpperBound::CountUnknown,
            "episode count unknown; using the highest episode seen in releases",
        ),
        "RELEASING" | "HIATUS" => match s.next_airing_ep {
            Some(n) if n > 0 => {
                let hi = n - 1;
                if known > 0 { hi.min(known) } else { hi }
            }
            _ => from_releases(
                UpperBound::AiringUnknown,
                "next airing episode unknown; using the highest episode seen in releases",
            ),
        },
        "CANCELLED" => from_releases(
            UpperBound::Cancelled,
            "cancelled; using the highest episode seen in releases",
        ),
        "NOT_YET_RELEASED" => {
            res.notes.push("not yet released".to_owned());
            0
        }
        other => {
            res.notes
                .push(format!("unknown airing status {}", gates::quote(other)));
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(format_ranges(&[]), "");
        assert_eq!(format_ranges(&[1, 2, 3, 5]), "1-3, 5");
        assert_eq!(format_ranges(&[1, 1, 2]), "1, 1-2");
        assert_eq!(format_ranges(&[3, 2, 1]), "3, 2, 1");
        assert_eq!(format_ranges(&[u32::MAX]), u32::MAX.to_string());
    }

    fn series(status: &str) -> Series {
        Series {
            id: 1,
            airing_status: status.to_owned(),
            monitored: true,
            ..Series::default()
        }
    }

    #[test]
    fn unknown_status_is_quoted() {
        let r = compute(&Input {
            series: series("WEIRD\"x"),
            ..Input::default()
        });
        assert_eq!(r.notes, ["unknown airing status \"WEIRD\\\"x\""]);
        assert_eq!(r.expected, Vec::<u32>::new());
    }

    #[test]
    fn grace_and_future_archive() {
        let mut s = series("FINISHED");
        s.episodes = Some(3);
        let input = Input {
            series: s,
            now: 1000,
            grace: 100,
            archived: vec![
                Archived {
                    episode: 1,
                    at: Some(900),
                },
                Archived {
                    episode: 2,
                    at: Some(899),
                },
                Archived {
                    episode: 3,
                    at: Some(5000),
                },
            ],
            ..Input::default()
        };
        let r = compute(&input);
        assert_eq!(r.excluded_by(Reason::Archived), [1, 3]);
        assert_eq!(r.wanted, [2]);
    }

    #[test]
    fn series_gates_bad_patch_keeps_global() {
        let g = Config::default();
        let e = series_gates(&g, Some("[1]")).expect_err("array");
        assert_eq!(e.config, g);
        assert_eq!(series_gates(&g, None).expect("none"), g);
    }
}
