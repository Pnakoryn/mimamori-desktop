//! The store-backed wanted calculation, ported from mimamori v0.1.0
//! `internal/wanted/calculator.go`: the stored grace period and global gates, and the
//! [`Calculator`] that gathers a series' inputs from the store and the download client and
//! runs [`mimamori_core::wanted::compute`].
//!
//! No series is held: mimamori's `HeldSeries` (ID conflicts) waits for step 7.

use std::collections::{BTreeMap, HashMap};

use mimamori_core::gates::{self, Config, Patch};
use mimamori_core::ledger::{EpisodeRecord, is_request};
use mimamori_core::library::{build_inventory, find_attention};
use mimamori_core::wanted::{self, Archived, Input, Report, Series};
use rusqlite::{Connection, OptionalExtension};

use crate::client::{TAG, TorrentLister, TorrentState};
use crate::ledger;
use crate::store::{self, Download, DownloadState, Error};

/// The settings key of the global gate overrides (`wanted.SettingGates`): a gate patch over
/// the config file's `[gates]`.
pub const SETTING_GATES: &str = "wanted.gates";
/// The settings key of the archive grace period (`wanted.SettingGrace`): a Go duration
/// string such as `"48h"`.
pub const SETTING_GRACE: &str = "wanted.grace";

const NANOS_PER_SECOND: i64 = 1_000_000_000;
const STATUS_FINISHED: &str = "FINISHED";
const STATUS_CANCELLED: &str = "CANCELLED";

/// Ports `wanted.Grace`: the archive grace period in whole seconds (Go's duration truncated).
/// A missing key, `null`, a string that is not a valid duration or a negative one give
/// [`wanted::DEFAULT_GRACE`].
///
/// # Errors
/// `Error::Json` when the stored value is not JSON or neither a string nor `null`;
/// `Error::Sqlite` on query failure.
pub fn grace(c: &Connection) -> Result<i64, Error> {
    let Some(v) = store::get_setting(c, SETTING_GRACE)? else {
        return Ok(wanted::DEFAULT_GRACE);
    };
    let s = serde_json::from_value::<Option<String>>(v)?.unwrap_or_default();
    Ok(match parse_go_duration(&s) {
        Some(d) if d >= 0 => d / NANOS_PER_SECOND,
        _ => wanted::DEFAULT_GRACE,
    })
}

/// Go's `time.ParseDuration`: the duration in nanoseconds, `None` when `s` is not one
/// (empty, a missing or unknown unit, a space, or beyond `i64` nanoseconds).
#[must_use]
pub fn parse_go_duration(text: &str) -> Option<i64> {
    const LIMIT: u64 = 1 << 63;
    let mut s = text.as_bytes();
    let mut neg = false;
    if let Some(&c @ (b'-' | b'+')) = s.first() {
        neg = c == b'-';
        s = &s[1..];
    }
    if s == b"0" {
        return Some(0);
    }
    if s.is_empty() {
        return None;
    }
    let mut total: u64 = 0;
    while !s.is_empty() {
        if !(s[0] == b'.' || s[0].is_ascii_digit()) {
            return None;
        }
        // The integer part.
        let digits = s.iter().take_while(|c| c.is_ascii_digit()).count();
        let mut whole: u64 = 0;
        for &c in &s[..digits] {
            if whole > LIMIT / 10 {
                return None;
            }
            whole = whole * 10 + u64::from(c - b'0');
            if whole > LIMIT {
                return None;
            }
        }
        let pre = digits > 0;
        s = &s[digits..];
        // The fraction: digits past what fits are dropped.
        let (mut frac, mut scale, mut post) = (0_u64, 1_f64, false);
        if s.first() == Some(&b'.') {
            s = &s[1..];
            let digits = s.iter().take_while(|c| c.is_ascii_digit()).count();
            post = digits > 0;
            let mut overflow = false;
            for &c in &s[..digits] {
                if overflow {
                    continue;
                }
                if frac > (LIMIT - 1) / 10 {
                    overflow = true;
                    continue;
                }
                let next = frac * 10 + u64::from(c - b'0');
                if next > LIMIT {
                    overflow = true;
                    continue;
                }
                frac = next;
                scale *= 10.0;
            }
            s = &s[digits..];
        }
        if !pre && !post {
            return None;
        }
        // The unit: everything up to the next number.
        let unit_len = s
            .iter()
            .take_while(|&&c| c != b'.' && !c.is_ascii_digit())
            .count();
        let unit: u64 = match &s[..unit_len] {
            b"ns" => 1,
            // "µs" (U+00B5) and "μs" (U+03BC) in UTF-8.
            b"us" | b"\xc2\xb5s" | b"\xce\xbcs" => 1_000,
            b"ms" => 1_000_000,
            b"s" => 1_000_000_000,
            b"m" => 60 * 1_000_000_000,
            b"h" => 3600 * 1_000_000_000,
            _ => return None,
        };
        s = &s[unit_len..];
        if whole > LIMIT / unit {
            return None;
        }
        whole *= unit;
        if frac > 0 {
            #[allow(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss
            )]
            let part = (frac as f64 * (unit as f64 / scale)) as u64;
            whole += part;
            if whole > LIMIT {
                return None;
            }
        }
        // Two segments of 2^63 would wrap to 0.
        total = total.checked_add(whole)?;
        if total > LIMIT {
            return None;
        }
    }
    if neg {
        // total <= 2^63: the negation fits.
        return Some(0_i64.wrapping_sub_unsigned(total));
    }
    i64::try_from(total).ok()
}

/// Ports `wanted.GlobalPatch`: the stored global gate overrides; `None` when there are none.
///
/// # Errors
/// `Error::Json` when the stored value is not JSON or neither an object nor `null`;
/// `Error::Sqlite` on query failure.
pub fn global_patch(c: &Connection) -> Result<Option<Patch>, Error> {
    match store::get_setting(c, SETTING_GATES)? {
        None => Ok(None),
        Some(v) => Ok(serde_json::from_value::<Option<Patch>>(v)?),
    }
}

/// Ports `wanted.GlobalGates`: `base` with the stored global overrides. A stored override
/// that no longer fits is an error, never ignored: the gates decide what is downloaded.
///
/// # Errors
/// As [`global_patch`]; `Error::Other` when the stored patch is rejected.
pub fn global_gates(c: &Connection, base: &Config) -> Result<Config, Error> {
    let patch = global_patch(c)?;
    base.apply(patch.as_ref()).map_err(|rejected| {
        Error::Other(format!(
            "wanted: stored gate settings ({SETTING_GATES}): {}",
            rejected.error
        ))
    })
}

/// Ports `settings.Writer.SetSeriesChoice`: makes `choice` the series' own download choice,
/// keeping the other fields of its stored gates (`follow` clears the fields a choice sets).
/// The result must fit the global gates (`base` with the stored overrides); no gates left
/// means no row.
///
/// # Errors
/// `Error::Other` for an unknown choice, a stored gate patch that does not fit, or an
/// undecodable stored global setting; `Error::Json` for a stored setting of the wrong type;
/// `Error::Sqlite` on failure.
pub fn set_series_choice(
    c: &Connection,
    base: &Config,
    series_id: i64,
    choice: &str,
    now: i64,
) -> Result<(), Error> {
    let choice_patch =
        gates::series_choice_patch(choice).map_err(|e| Error::Other(e.to_string()))?;
    let global = global_gates(c, base)?;
    let own = match store::list_series_gates(c)?.get(&series_id) {
        Some(raw) => gates::parse_patch(raw).map_err(|e| Error::Other(e.to_string()))?,
        None => None,
    };
    let merged = gates::merge(own.as_ref(), Some(&choice_patch));
    global
        .apply(merged.as_ref())
        .map_err(|r| Error::Other(r.error.to_string()))?;
    match merged {
        Some(p) => store::set_series_gates(
            c,
            series_id,
            &serde_json::to_string(&p).map_err(Error::Json)?,
            now,
        ),
        None => match store::clear_series_gates(c, series_id) {
            Err(Error::NotFound) => Ok(()),
            other => other,
        },
    }
}

/// Computes wanted episodes from the store and the download client (`wanted.Calculator`).
pub struct Calculator<'a> {
    base: Config,
    client: Option<&'a dyn TorrentLister>,
}

/// The shared data of one calculation (Go's `snapshot`).
struct Snapshot {
    gates: BTreeMap<i64, Config>,
    grace: i64,
    inventory: BTreeMap<i64, Vec<u32>>,
    attention: BTreeMap<i64, Vec<String>>,
    downloads: BTreeMap<i64, Vec<Download>>,
    /// The client's torrents by lower-case hash.
    live: HashMap<String, TorrentState>,
    ledger: BTreeMap<i64, BTreeMap<u32, EpisodeRecord>>,
    /// The episodes with a replacement request whose file still holds them, by series.
    replace: BTreeMap<i64, Vec<u32>>,
}

const SERIES_COLUMNS: &str = "id, format, airing_status, episodes, next_airing_ep, \
                              next_airing_at, list_status, progress, monitored";

fn series_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Series> {
    Ok(Series {
        id: r.get(0)?,
        format: r.get(1)?,
        airing_status: r.get(2)?,
        episodes: r.get(3)?,
        next_airing_ep: r.get(4)?,
        next_airing_at: r.get(5)?,
        list_status: r.get(6)?,
        progress: r.get(7)?,
        monitored: r.get(8)?,
    })
}

impl<'a> Calculator<'a> {
    /// Ports `wanted.New` and `SetGates`: `base` is the config file's `[gates]`; without a
    /// client, in-flight comes from the downloads table alone.
    #[must_use]
    pub fn new(base: Config, client: Option<&'a dyn TorrentLister>) -> Calculator<'a> {
        Calculator { base, client }
    }

    /// Ports `Calculator.All`: the report of every series, by ascending id.
    ///
    /// # Errors
    /// As [`Calculator::of`].
    pub fn all(&self, c: &Connection, now: i64) -> Result<Vec<Report>, Error> {
        let mut st = c.prepare(&format!("SELECT {SERIES_COLUMNS} FROM series ORDER BY id"))?;
        let series = st
            .query_map([], series_row)?
            .collect::<Result<Vec<_>, _>>()?;
        self.of(c, &series, now)
    }

    /// Ports `Calculator.Of`: one report per given series, in their order.
    ///
    /// # Errors
    /// `Error::Other` for a rejected stored gate patch (global or of one of `series`) or a
    /// failed client listing; `Error::Json` for a stored setting of the wrong type;
    /// `Error::Sqlite` on query failure.
    pub fn of(&self, c: &Connection, series: &[Series], now: i64) -> Result<Vec<Report>, Error> {
        let g = self.load(c, series)?;
        series.iter().map(|s| one(c, &g, s, now)).collect()
    }

    /// Ports `Calculator.Series`: the report of one series.
    ///
    /// # Errors
    /// `Error::NotFound` for an unknown id; else as [`Calculator::of`].
    pub fn series(&self, c: &Connection, id: i64, now: i64) -> Result<Report, Error> {
        let s = c
            .query_row(
                &format!("SELECT {SERIES_COLUMNS} FROM series WHERE id = ?1"),
                [id],
                series_row,
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let g = self.load(c, std::slice::from_ref(&s))?;
        one(c, &g, &s, now)
    }

    /// Ports `Calculator.Wanted`: the reports of the series that have wanted episodes.
    ///
    /// # Errors
    /// As [`Calculator::all`].
    pub fn wanted(&self, c: &Connection, now: i64) -> Result<Vec<Report>, Error> {
        let mut all = self.all(c, now)?;
        all.retain(|r| !r.wanted.is_empty());
        Ok(all)
    }

    /// Ports `Calculator.load`: the shared data, in Go's order (the first failure wins).
    fn load(&self, c: &Connection, series: &[Series]) -> Result<Snapshot, Error> {
        let grace = grace(c)?;
        let global = global_gates(c, &self.base)?;
        let overrides = store::list_series_gates(c)?;
        let mut gates = BTreeMap::new();
        for s in series {
            let cfg = wanted::series_gates(&global, overrides.get(&s.id).map(String::as_str))
                .map_err(|rejected| {
                    Error::Other(format!(
                        "wanted: gate overrides of series {}: {}",
                        s.id, rejected.error
                    ))
                })?;
            gates.insert(s.id, cfg);
        }
        let files = store::list_local_files(c)?;
        let inventory = build_inventory(&files);
        // Ports `replacements`: a request whose file was renamed, deleted or re-identified
        // has nothing left to replace.
        let mut replace: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
        for x in store::list_replacements(c, &[])? {
            let holds = files
                .iter()
                .find(|f| f.id == x.old_file_id)
                .is_some_and(|f| {
                    f.series_id == Some(x.series_id) && f.whole_episodes().contains(&x.episode)
                });
            if holds {
                replace.entry(x.series_id).or_default().push(x.episode);
            }
        }
        let folders = store::list_library_folders(c)?;
        let attention = find_attention(&folders, &files);
        let mut downloads: BTreeMap<i64, Vec<Download>> = BTreeMap::new();
        for d in store::list_downloads(c)? {
            if let Some(id) = d.series_id {
                downloads.entry(id).or_default().push(d);
            }
        }
        let ledger = ledger::load(c, &[])?;
        let mut live = HashMap::new();
        if let Some(client) = self.client {
            // A failed listing aborts: guessing "nothing in flight" would queue duplicates.
            let torrents = client
                .list(TAG)
                .map_err(|e| Error::Other(format!("wanted: list client torrents: {e}")))?;
            for t in torrents {
                live.insert(t.hash.to_lowercase(), t.state);
            }
        }
        Ok(Snapshot {
            gates,
            grace,
            inventory,
            attention,
            downloads,
            live,
            ledger,
            replace,
        })
    }
}

/// Ports `Calculator.one`: the report of one series from the snapshot.
fn one(c: &Connection, g: &Snapshot, s: &Series, now: i64) -> Result<Report, Error> {
    let gates = g.gates.get(&s.id).cloned().unwrap_or_default();
    // Only needed when the airing data cannot say how many episodes exist.
    let max_seen = if s.episodes.is_none()
        || s.airing_status == STATUS_CANCELLED
        || (s.airing_status != STATUS_FINISHED && s.next_airing_ep.is_none())
    {
        store::max_release_episode(c, s.id)?
    } else {
        0
    };
    let first_seen = if gates.air_date.enabled && s.monitored {
        store::episode_first_seen(c, s.id)?
    } else {
        BTreeMap::new()
    };
    let ledger = g.ledger.get(&s.id).cloned().unwrap_or_default();
    let requested = ledger
        .iter()
        .filter(|(_, r)| is_request(r))
        .map(|(&ep, _)| ep)
        .collect();
    let mut in_flight = Vec::new();
    let mut archived = Vec::new();
    for d in g.downloads.get(&s.id).map_or(&[][..], Vec::as_slice) {
        let (Some(from), Some(to)) = (d.ep_from, d.ep_to) else {
            continue;
        };
        let state = download_state(d, &g.live);
        for ep in from..=to {
            match state {
                DownloadState::Queued | DownloadState::Downloading | DownloadState::Stalled => {
                    in_flight.push(ep);
                }
                DownloadState::Completed => {
                    let at = match d.finished_at {
                        Some(t) => t,
                        // The client says it just finished.
                        None if d.state != DownloadState::Completed => now,
                        None => d.added_at,
                    };
                    archived.push(Archived {
                        episode: ep,
                        at: Some(at),
                    });
                }
                // Failed and removed downloads hold no episode.
                DownloadState::Failed | DownloadState::Removed => {}
            }
        }
    }
    let input = Input {
        series: s.clone(),
        gates,
        local: g.inventory.get(&s.id).cloned().unwrap_or_default(),
        in_flight,
        archived,
        max_seen,
        now,
        grace: g.grace,
        attention: g.attention.get(&s.id).cloned().unwrap_or_default(),
        ledger,
        requested,
        replace: g.replace.get(&s.id).cloned().unwrap_or_default(),
        first_seen,
    };
    Ok(wanted::compute(&input))
}

/// Ports `downloadState`: the client's view of a torrent overrides the recorded state.
fn download_state(d: &Download, live: &HashMap<String, TorrentState>) -> DownloadState {
    match live.get(&d.info_hash.to_lowercase()) {
        Some(TorrentState::Queued) => DownloadState::Queued,
        Some(TorrentState::Downloading) => DownloadState::Downloading,
        Some(TorrentState::Stalled) => DownloadState::Stalled,
        Some(TorrentState::Completed) => DownloadState::Completed,
        Some(TorrentState::Failed) => DownloadState::Failed,
        None => d.state,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_go_duration;

    #[test]
    fn segments_that_add_up_past_the_limit_are_invalid() {
        let half = "9223372036854775808ns";
        assert_eq!(parse_go_duration(&format!("{half}{half}")), None);
        assert_eq!(parse_go_duration("1h30m"), Some(5_400_000_000_000));
    }
}
