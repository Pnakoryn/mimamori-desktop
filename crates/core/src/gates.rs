//! Decides, after the facts (on disk, in flight, recently downloaded), which of a series'
//! missing episodes may be downloaded. Ported from mimamori's `internal/gates` (`gates.go`,
//! `config.go`, `presets.go`). A gate looks at an episode and either lets it through or vetoes
//! it with a reason; the episode gates run as an ordered chain, each over what the gates
//! before it let through. Run caps limit the picks of a run and are applied by the planner.
//!
//! The configuration comes in layers: the defaults, the config file's `[gates]` section, the
//! global overrides stored through the API or the UI, and a series' own overrides. Overrides
//! are JSON merge patches (RFC 7386) over the layer below, so a series can change one field
//! of one gate and follow the global configuration in everything else.
//!
//! The former wanted policies are presets: `all_missing` is the default chain (list progress
//! off), `after_progress` turns the list-progress gate on.
//!
//! Times are Unix seconds; an episode list may hold duplicates (see [`Config::evaluate`]).

#![allow(clippy::doc_markdown)] // AniList

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::ledger::{EpisodeRecord, EpisodeState, excludes};

/// A gate configuration or patch problem: the message is mimamori's text (a decode error keeps
/// only its prefix, the rest is serde's).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn err(msg: impl Into<String>) -> Error {
    Error(msg.into())
}

/// What Go returns next to an error: the configuration to keep using. It is the base on a
/// decode error or an unknown name, and the patched configuration on a validation error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    pub config: Config,
    pub error: Error,
}

/// Names a gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Name {
    Ledger,
    ListStatus,
    Format,
    ListProgress,
    AirDate,
    LookAhead,
    /// The run caps, which the planner applies to picks.
    RunCaps,
}

impl Name {
    /// The chain order. The gates all have to agree, so the order only changes which reason is
    /// shown, except that the look-ahead limit must come last: it counts only episodes no
    /// other gate keeps out.
    pub const CHAIN: [Name; 6] = [
        Name::Ledger,
        Name::ListStatus,
        Name::Format,
        Name::ListProgress,
        Name::AirDate,
        Name::LookAhead,
    ];

    /// The gate with the code name `s`, if there is one.
    #[must_use]
    pub fn parse(s: &str) -> Option<Name> {
        [Name::RunCaps]
            .into_iter()
            .chain(Self::CHAIN)
            .find(|n| n.as_str() == s)
    }

    /// The code name, which the API and the logs use.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Name::Ledger => "ledger",
            Name::ListStatus => "list_status",
            Name::Format => "format",
            Name::ListProgress => "list_progress",
            Name::AirDate => "air_date",
            Name::LookAhead => "look_ahead",
            Name::RunCaps => "run_caps",
        }
    }

    /// Whether this is an episode gate (one that can be ordered).
    #[must_use]
    pub fn valid(self) -> bool {
        self != Name::RunCaps
    }

    /// The name of the gate for the UI.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Name::Ledger => "Already downloaded",
            Name::ListStatus => "List status",
            Name::Format => "Specials, OVAs and movies",
            Name::ListProgress => "List progress",
            Name::AirDate => "Air-date window",
            Name::LookAhead => "Look-ahead limit",
            Name::RunCaps => "Download limits",
        }
    }

    /// Says in a few words what the gate does, for the UI.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Name::Ledger => {
                "Never fetches an episode again that was downloaded and deleted, watched, skipped, blocked or unavailable."
            }
            Name::ListStatus => "Only series whose list status is one of these download.",
            Name::Format => "Download specials, OVAs and movies, or not.",
            Name::ListProgress => {
                "Skip episodes at or before your list progress, optionally keeping some watched ones."
            }
            Name::AirDate => "Only episodes that aired within the last N days: no backfill.",
            Name::LookAhead => "At most N unwatched episodes on disk or on the way per series.",
            Name::RunCaps => "At most N downloads per run and per 24 hours (0 = no limit).",
        }
    }
}

/// AniList list statuses.
const LIST_STATUSES: [&str; 6] = [
    "CURRENT",
    "PLANNING",
    "COMPLETED",
    "DROPPED",
    "PAUSED",
    "REPEATING",
];

/// The complete gate configuration. The JSON names are the TOML names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub list_status: ListStatusGate,
    pub format: FormatGate,
    pub list_progress: ListProgressGate,
    pub air_date: AirDateGate,
    pub look_ahead: LookAheadGate,
    pub run_caps: RunCapsGate,
}

/// Lets only series with certain list statuses download.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListStatusGate {
    pub enabled: bool,
    /// The AniList list statuses that download.
    pub statuses: Vec<String>,
    /// Lets a PLANNING series download only while it airs (RELEASING).
    pub planning_only_airing: bool,
}

/// Turns specials, OVAs and movies (AniList formats SPECIAL, OVA, MOVIE) on or off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // the JSON shape of mimamori's config
pub struct FormatGate {
    pub enabled: bool,
    pub specials: bool,
    pub ova: bool,
    pub movies: bool,
}

/// Keeps out the episodes at or before the list progress (the `after_progress` preset).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListProgressGate {
    pub enabled: bool,
    /// Keeps that many watched episodes wanted: with progress 5 and offset 1, episodes 1-4
    /// are kept out and 5 is not.
    pub offset: i32,
}

/// Only lets episodes through that aired within the last `days` days ("no backfill").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AirDateGate {
    pub enabled: bool,
    pub days: i32,
}

/// Keeps at most `max` unwatched episodes (after the list progress) on disk or on the way
/// per series: a rolling buffer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookAheadGate {
    pub enabled: bool,
    pub max: i32,
}

/// Limits the downloads one run adds, and the downloads added in any 24 hours. 0 means no
/// limit. Global only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCapsGate {
    pub enabled: bool,
    pub per_run: i32,
    pub per_day: i32,
}

/// The configuration of a fresh install: the ledger gate on, everything else off (the
/// `all_missing` preset). The values of the gates that are off are what they use once they
/// are turned on.
impl Default for Config {
    fn default() -> Self {
        Config {
            list_status: ListStatusGate {
                enabled: false,
                statuses: ["CURRENT", "REPEATING", "PLANNING"]
                    .map(str::to_owned)
                    .to_vec(),
                planning_only_airing: true,
            },
            format: FormatGate {
                enabled: false,
                specials: true,
                ova: true,
                movies: true,
            },
            list_progress: ListProgressGate {
                enabled: false,
                offset: 0,
            },
            air_date: AirDateGate {
                enabled: false,
                days: 14,
            },
            look_ahead: LookAheadGate {
                enabled: false,
                max: 3,
            },
            run_caps: RunCapsGate {
                enabled: false,
                per_run: 0,
                per_day: 0,
            },
        }
    }
}

/// What the gates know of a series.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Series {
    pub id: i64,
    /// AniList format: TV, TV_SHORT, MOVIE, SPECIAL, OVA, ONA, MUSIC.
    pub format: String,
    /// RELEASING, FINISHED, ...
    pub airing_status: String,
    /// CURRENT, PLANNING, ...; "" = not on the list.
    pub list_status: String,
    pub progress: u32,
    pub next_airing_ep: Option<u32>,
    /// Unix seconds.
    pub next_airing_at: Option<i64>,
}

/// The inputs of one series' evaluation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub series: Series,
    /// Unix seconds.
    pub now: i64,
    /// The episodes' ledger records.
    pub ledger: BTreeMap<u32, EpisodeRecord>,
    /// The episodes in the library, on the way, and asked for again; the look-ahead limit
    /// counts the ones after the list progress.
    pub on_disk: Vec<u32>,
    pub in_flight: Vec<u32>,
    pub requested: Vec<u32>,
    /// The earliest upload time (Unix seconds) of a single-episode release per episode: the
    /// air date when AniList's schedule cannot tell.
    pub first_seen: BTreeMap<u32, i64>,
}

/// An episode a gate keeps out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Veto {
    pub episode: u32,
    pub gate: Name,
    /// The short reason: the ledger state for the ledger gate, else the gate's name.
    pub code: String,
    /// Says why in words; the same for every episode the same rule keeps out, so that
    /// episodes can be grouped by it.
    pub detail: String,
}

/// The result of the chain for one series.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub allowed: Vec<u32>,
    pub vetoes: Vec<Veto>,
}

/// What an episode whose file was removed (`acquired_removed`) is, and how to bring it back.
pub const REMOVED_WORDS: &str = "removed from disk; use Download again to fetch it";

/// Seconds between two episodes of an airing show (assumed).
const WEEK: i64 = 7 * 24 * 3600;

fn every(eps: &[u32], gate: Name, detail: &str) -> Vec<Veto> {
    eps.iter().map(|&e| veto(e, gate, detail)).collect()
}

fn veto(episode: u32, gate: Name, detail: &str) -> Veto {
    Veto {
        episode,
        gate,
        code: gate.as_str().to_owned(),
        detail: detail.to_owned(),
    }
}

/// The veto for an episode the ledger rules out. The detail is in the product's words, the
/// state's code is in `code`. For skipped and blocked episodes it says who decided and why
/// ("blocked (user: not canon)"), so that the plan, the API and the UI show the reason;
/// episodes sharing it group together.
fn ledger_veto(ep: u32, rec: &EpisodeRecord, state: EpisodeState) -> Veto {
    let mut detail = state.as_str().replace('_', " ");
    if state == EpisodeState::AcquiredRemoved {
        REMOVED_WORDS.clone_into(&mut detail);
    }
    if matches!(state, EpisodeState::Skipped | EpisodeState::Blocked) && !rec.actor.is_empty() {
        detail.push_str(" (");
        detail.push_str(&rec.actor);
        if !rec.reason.is_empty() {
            detail.push_str(": ");
            detail.push_str(&rec.reason);
        }
        detail.push(')');
    }
    Veto {
        episode: ep,
        gate: Name::Ledger,
        code: state.as_str().to_owned(),
        detail,
    }
}

fn plural<'a>(n: i32, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

/// Estimates when an episode aired (Unix seconds): from AniList's next airing episode and
/// time, assuming one episode a week, for episodes before the next one; else the first upload
/// of a single-episode release of it. `None` when neither can tell.
#[must_use]
pub fn aired_at(s: &Series, ep: u32, first_seen: &BTreeMap<u32, i64>) -> Option<i64> {
    if let (Some(next), Some(at)) = (s.next_airing_ep, s.next_airing_at)
        && ep < next
    {
        return Some(at - i64::from(next - ep) * WEEK);
    }
    first_seen.get(&ep).copied()
}

impl RunCapsGate {
    /// How many picks a run may add under the run caps, given how many downloads were added
    /// in the last 24 hours, and the reason the limit is what it is. `None` means no limit.
    #[must_use]
    pub fn allowance(&self, added_last_day: i32) -> (Option<u32>, String) {
        if !self.enabled {
            return (None, String::new());
        }
        let mut n: Option<u32> = None;
        let mut reason = String::new();
        if let Ok(per_run) = u32::try_from(self.per_run)
            && per_run > 0
        {
            n = Some(per_run);
            reason = format!(
                "run cap: at most {per_run} {} per run",
                plural(self.per_run, "download", "downloads")
            );
        }
        if self.per_day > 0 {
            let left =
                u32::try_from(i64::from(self.per_day) - i64::from(added_last_day)).unwrap_or(0);
            if n.is_none_or(|n| left < n) {
                n = Some(left);
                reason = format!(
                    "run cap: at most {} {} per 24 hours ({added_last_day} added)",
                    self.per_day,
                    plural(self.per_day, "download", "downloads")
                );
            }
        }
        (n, reason)
    }
}

/// Go's `%q` of a string: double quotes, escapes, printable non-ASCII kept.
#[must_use]
pub fn quote(s: &str) -> String {
    let mut o = String::from('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\x07' => o.push_str("\\a"),
            '\x08' => o.push_str("\\b"),
            '\x0c' => o.push_str("\\f"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\x0b' => o.push_str("\\v"),
            c if c.is_control() || (!c.is_ascii() && c.is_whitespace()) => {
                let n = u32::from(c);
                if n < 0x20 || n == 0x7f {
                    let _ = write!(o, "\\x{n:02x}");
                } else if n < 0x1_0000 {
                    let _ = write!(o, "\\u{n:04x}");
                } else {
                    let _ = write!(o, "\\U{n:08x}");
                }
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

impl Config {
    /// The order the episode gates run in: always [`Name::CHAIN`].
    #[must_use]
    pub fn chain() -> [Name; 6] {
        Name::CHAIN
    }

    /// Whether the named gate is on.
    #[must_use]
    pub fn enabled(&self, n: Name) -> bool {
        match n {
            Name::Ledger => true,
            Name::ListStatus => self.list_status.enabled,
            Name::Format => self.format.enabled,
            Name::ListProgress => self.list_progress.enabled,
            Name::AirDate => self.air_date.enabled,
            Name::LookAhead => self.look_ahead.enabled,
            Name::RunCaps => self.run_caps.enabled,
        }
    }

    /// Whether the configuration lets no series download: the list-status gate is on and
    /// allows no status (the series choice "Nothing"). It wins over an explicit request.
    #[must_use]
    pub fn downloads_nothing(&self) -> bool {
        self.list_status.enabled && self.list_status.statuses.is_empty()
    }

    /// Reports every problem of the configuration.
    ///
    /// # Errors
    /// All problems, one per line, in field order.
    pub fn validate(&self) -> Result<(), Error> {
        let mut errs: Vec<String> = Vec::new();
        for s in &self.list_status.statuses {
            if !LIST_STATUSES.contains(&s.as_str()) {
                errs.push(format!(
                    "gates.list_status.statuses: {} is not one of {}",
                    quote(s),
                    LIST_STATUSES.join(", ")
                ));
            }
        }
        if self.list_progress.offset < 0 {
            errs.push("gates.list_progress.offset: must not be negative".to_owned());
        }
        if self.air_date.days < 0 || (self.air_date.enabled && self.air_date.days == 0) {
            errs.push("gates.air_date.days: must be at least 1".to_owned());
        }
        if self.look_ahead.max < 0 || (self.look_ahead.enabled && self.look_ahead.max == 0) {
            errs.push("gates.look_ahead.max: must be at least 1".to_owned());
        }
        if self.run_caps.per_run < 0 || self.run_caps.per_day < 0 {
            errs.push(
                "gates.run_caps: per_run and per_day must not be negative (0 = no limit)"
                    .to_owned(),
            );
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(err(errs.join("\n")))
        }
    }

    /// Describes the chain in one line, for notes and the UI: the gates that are on, in order.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut on: Vec<&str> = Self::chain()
            .into_iter()
            .chain([Name::RunCaps])
            .filter(|&n| self.enabled(n))
            .map(Name::as_str)
            .collect();
        if on.is_empty() {
            on.push("no gates");
        }
        on.join(" → ")
    }

    /// Runs the episode gates in chain order over `eps` (episodes that the facts did not rule
    /// out). Each gate sees only what the gates before it let through. The episodes are
    /// sorted, not deduplicated; a vetoed episode is removed with every copy. A disabled or
    /// invalid configuration still runs.
    #[must_use]
    pub fn evaluate(&self, f: &Facts, eps: &[u32]) -> Outcome {
        let mut remaining = eps.to_vec();
        remaining.sort_unstable();
        let mut out = Outcome::default();
        for n in Self::chain() {
            if !self.enabled(n) || remaining.is_empty() {
                continue;
            }
            let vetoes = match n {
                Name::Ledger => Self::ledger(f, &remaining),
                Name::ListStatus => self.list_status(f, &remaining),
                Name::Format => self.format_gate(f, &remaining),
                Name::ListProgress => self.list_progress(f, &remaining),
                Name::AirDate => self.air_date(f, &remaining),
                Name::LookAhead => self.look_ahead(f, &remaining),
                // Run caps apply to the whole run, not per series: no vetoes here.
                Name::RunCaps => Vec::new(),
            };
            if vetoes.is_empty() {
                continue;
            }
            let gone: BTreeSet<u32> = vetoes.iter().map(|v| v.episode).collect();
            remaining.retain(|e| !gone.contains(e));
            out.vetoes.extend(vetoes);
        }
        out.allowed = remaining;
        out.vetoes.sort_by_key(|v| v.episode); // stable
        out
    }

    fn ledger(f: &Facts, eps: &[u32]) -> Vec<Veto> {
        eps.iter()
            .filter_map(|&e| {
                let rec = f.ledger.get(&e)?;
                let state = rec.state.filter(|&s| excludes(Some(s)))?;
                Some(ledger_veto(e, rec, state))
            })
            .collect()
    }

    fn list_status(&self, f: &Facts, eps: &[u32]) -> Vec<Veto> {
        let (g, s) = (&self.list_status, &f.series);
        let gate = Name::ListStatus;
        if s.list_status.is_empty() {
            every(eps, gate, "not on the list")
        } else if self.downloads_nothing() {
            every(eps, gate, r#""Download for this series" is set to Nothing"#)
        } else if !g.statuses.contains(&s.list_status) {
            every(
                eps,
                gate,
                &format!("list status {} does not download", s.list_status),
            )
        } else if s.list_status == "PLANNING"
            && g.planning_only_airing
            && s.airing_status != "RELEASING"
        {
            every(
                eps,
                gate,
                "list status PLANNING downloads only while the show airs",
            )
        } else {
            Vec::new()
        }
    }

    fn format_gate(&self, f: &Facts, eps: &[u32]) -> Vec<Veto> {
        let g = &self.format;
        let off = match f.series.format.as_str() {
            "SPECIAL" if !g.specials => "specials are",
            "OVA" if !g.ova => "OVAs are",
            "MOVIE" if !g.movies => "movies are",
            _ => return Vec::new(),
        };
        every(eps, Name::Format, &format!("{off} turned off"))
    }

    fn list_progress(&self, f: &Facts, eps: &[u32]) -> Vec<Veto> {
        let (p, off) = (i64::from(f.series.progress), self.list_progress.offset);
        let limit = p - i64::from(off);
        if limit <= 0 {
            return Vec::new();
        }
        let detail = if off > 0 {
            format!("at or before episode {limit} (list progress {p}, keeping {off} watched)")
        } else {
            format!("at or before list progress {p}")
        };
        eps.iter()
            .filter(|&&e| i64::from(e) <= limit)
            .map(|&e| veto(e, Name::ListProgress, &detail))
            .collect()
    }

    fn air_date(&self, f: &Facts, eps: &[u32]) -> Vec<Veto> {
        let window = i64::from(self.air_date.days) * 86_400;
        let old = format!("aired more than {} days ago", self.air_date.days);
        eps.iter()
            .filter_map(|&e| match aired_at(&f.series, e, &f.first_seen) {
                None => Some(veto(
                    e,
                    Name::AirDate,
                    "air date unknown (no release seen yet)",
                )),
                Some(at) if f.now.saturating_sub(at) > window => Some(veto(e, Name::AirDate, &old)),
                Some(_) => None,
            })
            .collect()
    }

    fn look_ahead(&self, f: &Facts, eps: &[u32]) -> Vec<Veto> {
        let (p, limit) = (f.series.progress, self.look_ahead.max);
        let held: BTreeSet<u32> = [&f.on_disk, &f.in_flight, &f.requested]
            .into_iter()
            .flatten()
            .copied()
            .filter(|&e| e > p)
            .collect();
        let mut n = held.len();
        let room = usize::try_from(limit).unwrap_or(0);
        let detail = format!(
            "look-ahead: {limit} unwatched {} on disk or on the way already",
            plural(limit, "episode", "episodes")
        );
        let mut out = Vec::new();
        for &e in eps {
            // Ascending: the next episodes to watch fill the buffer first.
            if e <= p || held.contains(&e) {
                continue;
            }
            if n < room {
                n += 1;
                continue;
            }
            out.push(veto(e, Name::LookAhead, &detail));
        }
        out
    }

    /// Lays `p` over the configuration and validates the result. Unknown keys are an error;
    /// nulls in the patch mean "the layer below" and are dropped first. With no patch (or an
    /// empty one) it only validates.
    ///
    /// # Errors
    /// [`Rejected`] with the base on a decode error (not a JSON object of the right shape, an
    /// unknown key, a wrong type), or with the patched configuration on a validation error.
    pub fn apply(&self, p: Option<&Patch>) -> Result<Config, Rejected> {
        let validated = |out: Config| match out.validate() {
            Ok(()) => Ok(out),
            Err(error) => Err(Rejected { config: out, error }),
        };
        let Some(p) = p.filter(|p| !p.is_empty()) else {
            return validated(self.clone());
        };
        let reject = |e: &dyn fmt::Display| Rejected {
            config: self.clone(),
            error: err(format!("gates: {e}")),
        };
        let mut doc = serde_json::to_value(self).map_err(|e| reject(&e))?;
        overlay(&mut doc, &Value::Object(strip_nulls(p)));
        validated(serde_json::from_value(doc).map_err(|e| reject(&e))?)
    }
}

/// Lays `patch` over `base`: objects merge key by key, anything else replaces.
fn overlay(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(slot) => overlay(slot, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (base, patch) => *base = patch.clone(),
    }
}

/// A JSON merge patch (RFC 7386) over a [`Config`]: `{"list_progress": {"enabled": true}}`
/// changes one field and leaves the rest. A null removes the key from a stored patch
/// ([`merge`]), so the layer below shows through again.
pub type Patch = Map<String, Value>;

/// Reads a patch from JSON; empty input and `null` are no patch.
///
/// # Errors
/// `gates: not a JSON object: ...` when the input is not JSON or not an object.
pub fn parse_patch(s: &str) -> Result<Option<Patch>, Error> {
    let s = s.trim();
    if s.is_empty() || s == "null" {
        return Ok(None);
    }
    match serde_json::from_str::<Value>(s) {
        Ok(Value::Object(m)) => Ok(Some(m)),
        Ok(v) => Err(err(format!(
            "gates: not a JSON object: cannot unmarshal {} into a patch",
            match v {
                Value::Bool(_) => "bool",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                _ => "array",
            }
        ))),
        Err(e) => Err(err(format!("gates: not a JSON object: {e}"))),
    }
}

/// Rejects what a series' own patch may not change: the run caps are global.
///
/// # Errors
/// When the patch has a `run_caps` key.
pub fn check_series(p: Option<&Patch>) -> Result<(), Error> {
    if p.is_some_and(|p| p.contains_key(Name::RunCaps.as_str())) {
        return Err(err(
            "gates: run_caps are global and cannot be set per series",
        ));
    }
    Ok(())
}

/// Applies the merge patch `b` to the stored patch `a` (RFC 7386): objects merge, a null
/// removes the key, anything else replaces it. Emptied objects are dropped. The inputs are
/// not changed; `None` is an empty result.
#[must_use]
pub fn merge(a: Option<&Patch>, b: Option<&Patch>) -> Option<Patch> {
    let out = merge_maps(
        &a.cloned().unwrap_or_default(),
        &b.cloned().unwrap_or_default(),
    );
    (!out.is_empty()).then_some(out)
}

fn merge_maps(a: &Patch, b: &Patch) -> Patch {
    let mut out = a.clone();
    for (k, v) in b {
        match v {
            Value::Null => {
                out.remove(k);
            }
            Value::Object(bm) => {
                let m = match out.get(k) {
                    Some(Value::Object(am)) => merge_maps(am, bm),
                    _ => merge_maps(&Patch::new(), bm),
                };
                if m.is_empty() {
                    out.remove(k);
                } else {
                    out.insert(k.clone(), Value::Object(m));
                }
            }
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// Drops the nulls of `p` (a null means "the layer below" in a stored patch) and keeps
/// everything else, empty objects included, so that unknown keys are still reported.
fn strip_nulls(p: &Patch) -> Patch {
    p.iter()
        .filter_map(|(k, v)| match v {
            Value::Null => None,
            Value::Object(m) => Some((k.clone(), Value::Object(strip_nulls(m)))),
            _ => Some((k.clone(), v.clone())),
        })
        .collect()
}

/// Returns the patch that turns `base` into `c`: only the values that differ; `None` when
/// there are none.
#[must_use]
pub fn diff(base: &Config, c: &Config) -> Option<Patch> {
    let (Ok(Value::Object(a)), Ok(Value::Object(b))) =
        (serde_json::to_value(base), serde_json::to_value(c))
    else {
        return None;
    };
    let out = diff_maps(&a, &b);
    (!out.is_empty()).then_some(out)
}

fn diff_maps(a: &Patch, b: &Patch) -> Patch {
    let mut out = Patch::new();
    for (k, bv) in b {
        let av = a.get(k);
        if let (Some(Value::Object(am)), Value::Object(bm)) = (av, bv) {
            let d = diff_maps(am, bm);
            if !d.is_empty() {
                out.insert(k.clone(), Value::Object(d));
            }
        } else if av != Some(bv) {
            out.insert(k.clone(), bv.clone());
        }
    }
    out
}

/// A preset of the list-progress gate (the wanted policy of the API).
pub const PRESET_ALL_MISSING: &str = "all_missing";
/// A preset of the list-progress gate: turns it on.
pub const PRESET_AFTER_PROGRESS: &str = "after_progress";
/// Reported when the list-progress gate is on with an offset.
pub const PRESET_CUSTOM: &str = "custom";

fn object(v: Value) -> Patch {
    match v {
        Value::Object(m) => m,
        _ => Patch::new(),
    }
}

/// Returns the patch of a list-progress preset.
///
/// # Errors
/// For a name that is not `all_missing` or `after_progress`.
pub fn preset_patch(name: &str) -> Result<Patch, Error> {
    match name {
        PRESET_ALL_MISSING => Ok(object(
            json!({"list_progress": {"enabled": false, "offset": 0}}),
        )),
        PRESET_AFTER_PROGRESS => Ok(object(
            json!({"list_progress": {"enabled": true, "offset": 0}}),
        )),
        _ => Err(err(format!(
            "gates: unknown preset {} (want {} or {})",
            quote(name),
            quote(PRESET_ALL_MISSING),
            quote(PRESET_AFTER_PROGRESS)
        ))),
    }
}

/// Names the list-progress preset that the configuration's list-progress gate corresponds to.
#[must_use]
pub fn preset_of(c: &Config) -> String {
    if !c.list_progress.enabled {
        PRESET_ALL_MISSING
    } else if c.list_progress.offset == 0 {
        PRESET_AFTER_PROGRESS
    } else {
        PRESET_CUSTOM
    }
    .to_owned()
}

// The "what to download" presets of the default UI. Each one is a setting of three gates:
// list progress, air-date window and look-ahead limit. Every other gate belongs to the
// "Custom" chain editor, and the run caps are a setting of their own. A configuration that
// matches no preset is Custom and is kept as it is.

/// Downloads every missing episode (today's default chain).
pub const DOWNLOAD_ALL_MISSING: &str = PRESET_ALL_MISSING;
/// Downloads what aired within the air-date window and never backfills.
pub const DOWNLOAD_NEW_ONLY: &str = "new_only";
/// Downloads what comes after the list progress, at most a look-ahead of unwatched episodes
/// per series.
pub const DOWNLOAD_KEEP_PACE: &str = "keep_pace";
/// Any other configuration of these gates.
pub const DOWNLOAD_CUSTOM: &str = PRESET_CUSTOM;

/// Names the download preset the three gates of `c` correspond to. Which values a gate has
/// (the number of days, the look-ahead) does not matter, only which gates are on; a list
/// progress offset is a custom setting.
#[must_use]
pub fn download_preset_of(c: &Config) -> String {
    let (p, a, l) = (&c.list_progress, &c.air_date, &c.look_ahead);
    if !p.enabled && !a.enabled && !l.enabled {
        DOWNLOAD_ALL_MISSING
    } else if !p.enabled && a.enabled && !l.enabled {
        DOWNLOAD_NEW_ONLY
    } else if p.enabled && p.offset == 0 && !a.enabled && l.enabled {
        DOWNLOAD_KEEP_PACE
    } else {
        DOWNLOAD_CUSTOM
    }
    .to_owned()
}

/// Returns `c` with the three gates set as the preset says. Values the user already chose
/// (days, look-ahead) stay; a gate that is switched on without a usable value gets the
/// default one.
///
/// # Errors
/// [`Rejected`] with `c` for an unknown preset, or with the result when it does not validate.
pub fn apply_download_preset(c: &Config, name: &str) -> Result<Config, Rejected> {
    let def = Config::default();
    let mut out = c.clone();
    let (p, a, l) = match name {
        DOWNLOAD_ALL_MISSING => (false, false, false),
        DOWNLOAD_NEW_ONLY => (false, true, false),
        DOWNLOAD_KEEP_PACE => (true, false, true),
        _ => {
            return Err(Rejected {
                config: c.clone(),
                error: err(format!(
                    "gates: unknown download preset {} (want {}, {} or {})",
                    quote(name),
                    quote(DOWNLOAD_ALL_MISSING),
                    quote(DOWNLOAD_NEW_ONLY),
                    quote(DOWNLOAD_KEEP_PACE)
                )),
            });
        }
    };
    out.list_progress.enabled = p;
    out.air_date.enabled = a;
    out.look_ahead.enabled = l;
    out.list_progress.offset = 0;
    if a && out.air_date.days < 1 {
        out.air_date.days = def.air_date.days;
    }
    if l && out.look_ahead.max < 1 {
        out.look_ahead.max = def.look_ahead.max;
    }
    match out.validate() {
        Ok(()) => Ok(out),
        Err(error) => Err(Rejected { config: out, error }),
    }
}

/// Whether a gate the presets do not touch (list status, format) differs from a fresh
/// install. The UI then says so next to the preset.
#[must_use]
pub fn other_gates_customised(c: &Config) -> bool {
    let strip = |mut c: Config| {
        let d = Config::default();
        c.list_progress = d.list_progress;
        c.air_date = d.air_date;
        c.look_ahead = d.look_ahead;
        c.run_caps = d.run_caps;
        c
    };
    strip(c.clone()) != strip(Config::default())
}

// A series' own choice of what to download (the default tier of the series page). It is a
// setting of the same gates as the global presets, plus "nothing".

/// Follows the global setting: the series changes none of these gates.
pub const SERIES_FOLLOW: &str = "follow";
/// Downloads every missing episode, whatever the global setting says.
pub const SERIES_ALL_MISSING: &str = "all_missing";
/// Downloads only new episodes, whatever the global setting says.
pub const SERIES_NEW_ONLY: &str = "new_only";
/// Downloads nothing for the series.
pub const SERIES_NOTHING: &str = "nothing";
/// Any other override of these gates, made in the per-gate form of the series page.
pub const SERIES_CUSTOM: &str = "custom";

/// The fields of the gates a choice sets or clears; the rest of a series' patch stays.
const SERIES_CHOICE_FIELDS: [(Name, &[&str]); 4] = [
    (Name::ListProgress, &["enabled"]),
    (Name::AirDate, &["enabled"]),
    (Name::LookAhead, &["enabled"]),
    (Name::ListStatus, &["enabled", "statuses"]),
];

/// Returns the merge patch (apply it with [`merge`]) that makes the choice a series' own: the
/// fields the choice sets are set, the other fields of its gates are removed (null) so that
/// the series follows the global setting there.
///
/// # Errors
/// For a name that is not `follow`, `all_missing`, `nothing` or `new_only`.
pub fn series_choice_patch(choice: &str) -> Result<Patch, Error> {
    let toggles = |p: bool, a: bool, l: bool| {
        vec![
            (Name::ListProgress, "enabled", json!(p)),
            (Name::AirDate, "enabled", json!(a)),
            (Name::LookAhead, "enabled", json!(l)),
        ]
    };
    let set = match choice {
        SERIES_FOLLOW => Vec::new(),
        SERIES_ALL_MISSING => toggles(false, false, false),
        SERIES_NEW_ONLY => toggles(false, true, false),
        SERIES_NOTHING => vec![
            (Name::ListStatus, "enabled", json!(true)),
            (Name::ListStatus, "statuses", json!([])),
        ],
        _ => {
            return Err(err(format!(
                "gates: unknown series choice {}",
                quote(choice)
            )));
        }
    };
    let mut p = Patch::new();
    for (gate, fields) in SERIES_CHOICE_FIELDS {
        let mut m: Patch = fields
            .iter()
            .map(|f| ((*f).to_owned(), Value::Null))
            .collect();
        for (g, f, v) in &set {
            if *g == gate {
                m.insert((*f).to_owned(), v.clone());
            }
        }
        p.insert(gate.as_str().to_owned(), Value::Object(m));
    }
    Ok(p)
}

/// Flattens the fields of `p` that a choice sets ("air_date.enabled" to true), so that
/// patches compare equal however they were built.
fn choice_view(p: Option<&Patch>) -> BTreeMap<String, &Value> {
    let mut out = BTreeMap::new();
    for (gate, fields) in SERIES_CHOICE_FIELDS {
        let Some(Value::Object(m)) = p.and_then(|p| p.get(gate.as_str())) else {
            continue;
        };
        for f in fields {
            if let Some(v) = m.get(*f).filter(|v| !v.is_null()) {
                out.insert(format!("{}.{f}", gate.as_str()), v);
            }
        }
    }
    out
}

/// Names the choice a series' own patch corresponds to: `follow` when it changes none of the
/// choice's gates, `custom` when it changes them in another way.
#[must_use]
pub fn series_choice_of(own: Option<&Patch>) -> String {
    let have = choice_view(own);
    if have.is_empty() {
        return SERIES_FOLLOW.to_owned();
    }
    for c in [SERIES_ALL_MISSING, SERIES_NOTHING, SERIES_NEW_ONLY] {
        let want = series_choice_patch(c).ok();
        if have == choice_view(want.as_ref()) {
            return c.to_owned();
        }
    }
    SERIES_CUSTOM.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(s: &str) -> Option<Patch> {
        parse_patch(s).expect("patch")
    }

    #[test]
    fn merge_never_changes_its_inputs() {
        let a = patch(r#"{"air_date":{"days":7},"look_ahead":{"enabled":true}}"#);
        let b = patch(r#"{"air_date":null,"look_ahead":{"enabled":null,"max":4}}"#);
        let (a0, b0) = (a.clone(), b.clone());
        let got = merge(a.as_ref(), b.as_ref());
        assert_eq!(a, a0);
        assert_eq!(b, b0);
        assert_eq!(got, patch(r#"{"look_ahead":{"max":4}}"#));
    }

    #[test]
    fn apply_without_a_patch_only_validates() {
        let ok = Config::default();
        assert_eq!(ok.apply(None), Ok(ok.clone()));
        assert_eq!(ok.apply(Some(&Patch::new())), Ok(ok.clone()));
        let mut bad = Config::default();
        bad.list_progress.offset = -1;
        let e = bad.apply(None).expect_err("invalid");
        assert_eq!(e.config, bad);
        assert_eq!(
            e.error.to_string(),
            "gates.list_progress.offset: must not be negative"
        );
    }

    #[test]
    fn apply_drops_nulls_and_rejects_unknown_keys() {
        let base = Config::default();
        let p = patch(r#"{"look_ahead":{"max":null,"enabled":true}}"#);
        let got = base.apply(p.as_ref()).expect("valid");
        assert!(got.look_ahead.enabled);
        assert_eq!(got.look_ahead.max, 3);
        let p = patch(r#"{"bogus":null,"look_ahead":{"maximum":3}}"#);
        let e = base.apply(p.as_ref()).expect_err("unknown field");
        assert_eq!(e.config, base);
        assert!(e.error.to_string().starts_with("gates: "));
    }

    #[test]
    fn validation_errors_are_joined_in_field_order() {
        let mut c = Config::default();
        c.list_status.statuses = vec!["a\"b".into(), "日本".into(), "x\ny".into()];
        c.run_caps.per_day = -1;
        assert_eq!(
            c.validate().expect_err("invalid").to_string(),
            "gates.list_status.statuses: \"a\\\"b\" is not one of CURRENT, PLANNING, COMPLETED, DROPPED, PAUSED, REPEATING\n\
             gates.list_status.statuses: \"日本\" is not one of CURRENT, PLANNING, COMPLETED, DROPPED, PAUSED, REPEATING\n\
             gates.list_status.statuses: \"x\\ny\" is not one of CURRENT, PLANNING, COMPLETED, DROPPED, PAUSED, REPEATING\n\
             gates.run_caps: per_run and per_day must not be negative (0 = no limit)"
        );
    }

    #[test]
    fn evaluate_vetoes_every_copy_and_sorts() {
        let mut c = Config::default();
        c.list_progress.enabled = true;
        let mut f = Facts::default();
        f.series.progress = 2;
        let out = c.evaluate(&f, &[4, 2, 3, 2, 3]);
        assert_eq!(out.allowed, [3, 3, 4]);
        assert_eq!(
            out.vetoes.iter().map(|v| v.episode).collect::<Vec<_>>(),
            [2, 2]
        );
    }
}
