//! The scenario file schema (#109), ported from mimamori v0.1.0 `internal/e2e/scenario.go`
//! (`Scenario` and its parts) and the types `lists.go`, `kitsu.go` and `manual.go` add. The YAML
//! keys stay Go's, so the 59 files of `testdata/shared/scenarios/` parse unchanged; unknown keys
//! are errors (`deny_unknown_fields`, Go's `KnownFields(true)`).
//!
//! Go's nil-versus-empty distinctions are kept: an `Option` field is "not checked" when `None`
//! and "the complete set" when `Some` (`picks: []` expects no picks); a plain `Vec` or bool is
//! checked only when non-empty or true, as in Go. Times stay text (`2026-10-19T12:00:00Z`,
//! read with `common::rfc3339`), durations stay Go duration text (`168h`, read with
//! `mimamori_service::wanted::parse_go_duration`).
//!
//! The fields of features the desktop does not have (`MyAnimeList` and Kitsu lists, the
//! offline database, `AnimeTosho`, Torznab, dry run) are parsed so every file loads; the scenarios that
//! use them are skipped by the triage (`tests/e2e_schema.rs`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mimamori_core::rules::MediaConfig;
use serde::Deserialize;
use serde_json::Value;

/// `now` of a scenario that sets none (Go's `LoadScenario`).
pub const DEFAULT_NOW: &str = "2026-10-19T12:00:00Z";

/// One end-to-end case: the world the fakes present and the steps run against it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scenario {
    pub name: String,
    pub description: String,
    /// Marks a scenario that exposes a bug: skipped with this reason.
    pub skip: String,
    /// The clock of the first step (RFC 3339); `load` fills in `DEFAULT_NOW`.
    pub now: Option<String>,
    pub config: Config,
    pub anilist: Vec<ListEntry>,
    pub mal: Vec<MalEntry>,
    pub offline: Vec<OfflineEntry>,
    pub kitsu: Vec<KitsuEntry>,
    pub mal_api: bool,
    /// The (empty) files of the library tree, relative to its root.
    pub library: Vec<String>,
    /// A fixture tree to copy first, relative to the repository root.
    pub library_from: String,
    /// The releases nyaa knows.
    pub feeds: Vec<Feed>,
    pub tosho: Vec<Feed>,
    pub subsplease: Vec<Feed>,
    pub torznab: Vec<Feed>,
    /// The torrents the client (here: the fake engine) holds at the start.
    pub qbit: Vec<Torrent>,
    pub steps: Vec<Step>,
    /// The whole scenario runs once per variant, each setting the gates its own way.
    pub variants: Vec<Variant>,
}

/// One way of configuring the download gates before the first step.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Variant {
    pub name: String,
    /// Laid over the base gates (a merge patch).
    pub gates: Option<Value>,
    /// The stored global overrides (`wanted.gates`).
    pub stored_gates: Option<Value>,
    /// Per-series overrides by series ID.
    pub series_gates: Option<BTreeMap<i64, Value>>,
}

/// The part of the configuration a scenario may set.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub groups: Vec<String>,
    pub resolution: Vec<String>,
    /// A Go duration.
    pub stall_timeout: String,
    pub statuses: Vec<String>,
    /// `dry_run`, `approve` or `auto` (default).
    pub mode: String,
    /// A Go duration.
    pub approval_expire: String,
    pub animetosho: bool,
    pub subsplease: bool,
    pub torznab: bool,
    /// Laid over the default gates (a merge patch).
    pub gates: Option<Value>,
    /// The language and format preferences as the UI stores them.
    pub media: Option<MediaConfig>,
}

/// One entry of the `AniList` list; the media is the catalog entry with this ID.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ListEntry {
    pub id: i64,
    /// The list status; empty means CURRENT.
    pub status: String,
    pub progress: i64,
    /// Overrides the media's airing status.
    pub airing: String,
    pub episodes: Option<i64>,
    pub next_episode: Option<i64>,
    /// RFC 3339; Go's default is 2026-09-21.
    pub next_airing_at: Option<String>,
    pub synonyms: Vec<String>,
}

/// An entry of a `MyAnimeList` list (not ported).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MalEntry {
    pub id: i64,
    pub status: String,
    pub progress: i64,
    pub anilist: i64,
}

/// An entry of the offline database (not ported).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OfflineEntry {
    pub anilist: i64,
    pub mal: i64,
    pub title: String,
    pub synonyms: Vec<String>,
}

/// An entry of a Kitsu list (not ported).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KitsuEntry {
    pub id: i64,
    pub status: String,
    pub progress: i64,
    pub anilist: i64,
    pub mal: i64,
    pub anidb: i64,
}

/// One release of a feed; the uploader is the title's leading `[Group]`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Feed {
    pub title: String,
    /// Default: the SHA-1 of the title, hex.
    pub hash: String,
    pub seeders: Option<i64>,
    pub size_mb: i64,
    pub trusted: Option<bool>,
    pub remake: bool,
    pub private: bool,
    /// The upload time, RFC 3339 (Go's default 2026-10-12 17:00 UTC).
    #[serde(rename = "pub")]
    pub published: Option<String>,
    /// With `to`: one item per number, the title's `%02d` filled in.
    pub from: i64,
    pub to: i64,
}

/// A torrent of the client.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Torrent {
    pub hash: String,
    /// A substring of a feed title naming the torrent instead of `hash` and `name`.
    pub release: String,
    pub name: String,
    /// A qBittorrent state (`downloading`, `stalledDL`, `uploading`, `error`, ...).
    pub state: String,
    pub progress: f64,
    pub seeds: i64,
    pub tags: Vec<String>,
    pub save_path: String,
}

/// One pipeline run with the changes to the world before it.
#[allow(clippy::struct_excessive_bools)] // Go's flags, one per key
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Step {
    pub name: String,
    /// run (default), plan, sync, feeds, backfill, track or manual (no pipeline run).
    pub kind: String,
    /// A Go duration the clock moves before the step.
    pub advance: String,
    pub dry_run: bool,
    pub no_sync: bool,
    pub no_scan: bool,
    pub ignore_backoff: bool,
    pub set_anilist: Option<Vec<ListEntry>>,
    pub set_mal: Option<Vec<MalEntry>>,
    pub mal_down: bool,
    pub set_kitsu: Option<Vec<KitsuEntry>>,
    pub kitsu_down: bool,
    pub resolve_conflicts: String,
    pub set_feeds: Option<Vec<Feed>>,
    pub add_feeds: Vec<Feed>,
    pub add_subsplease: Vec<Feed>,
    pub add_torznab: Vec<Feed>,
    /// Adds torrents or changes the ones with the same hash.
    pub set_qbit: Vec<Torrent>,
    /// Removes torrents (by feed title substring) as if by hand.
    pub del_qbit: Vec<String>,
    pub add_library: Vec<String>,
    pub del_library: Vec<String>,
    pub unmount_library: bool,
    pub remount_library: bool,
    pub confirm_removal: Vec<i64>,
    pub qbit_down: bool,
    pub nyaa_down: bool,
    pub nyaa_blocked: bool,
    pub tosho_down: bool,
    pub subsplease_down: bool,
    pub torznab_down: bool,
    pub anilist_down: bool,
    pub set_ledger: Vec<LedgerSet>,
    /// Replaces series' own gate overrides (an empty patch clears them).
    pub set_series_gates: Option<BTreeMap<i64, Value>>,
    /// Decide the pending ask-list entries whose release title contains the text.
    pub approve: Vec<String>,
    pub reject: Vec<String>,
    pub search: Option<ManualSearch>,
    pub pin: Vec<ManualRelease>,
    pub grab: Vec<ManualRelease>,
    pub expect: Expect,
}

/// A user action on the episode ledger.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LedgerSet {
    pub series: i64,
    /// "12", "1-3".
    pub episodes: String,
    pub state: String,
    pub reason: String,
}

/// An expected transition in the episode history.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryEvent {
    pub series: i64,
    pub episode: i64,
    /// "" = not checked; "none" = the episode had no row.
    pub from: String,
    pub to: String,
    pub actor: String,
    /// A substring.
    pub reason: String,
}

/// The expectations of a step; `None`, empty and false are not checked.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Expect {
    pub picks: Option<Vec<Pick>>,
    pub unresolved: Option<Vec<Unresolved>>,
    /// Dispatch entries by action.
    pub dispatch: Option<BTreeMap<String, i64>>,
    /// The track report's lists by name.
    pub track: Option<BTreeMap<String, i64>>,
    /// Pipeline step name to status.
    pub steps: Option<BTreeMap<String, String>>,
    pub queries: Option<i64>,
    pub tosho_queries: Option<i64>,
    pub subsplease_queries: Option<i64>,
    pub torznab_queries: Option<i64>,
    pub torznab_key_not_stored: bool,
    /// Substrings of the titles added in this step, any order.
    pub qbit_adds: Option<Vec<String>>,
    pub qbit_removes: Option<i64>,
    /// 0: the client (engine) was not called at all.
    pub qbit_requests: Option<i64>,
    /// Series ID to the episodes present, as "1-5,7".
    pub inventory: Option<BTreeMap<i64, String>>,
    pub unknown: Option<Vec<String>>,
    /// Series ID to a substring of its attention reasons (complete set).
    pub attention: Option<BTreeMap<i64, String>>,
    pub episodes_wanted: Option<i64>,
    pub downloads: Vec<DownloadRow>,
    pub errors: Vec<String>,
    pub run_error: String,
    /// Series ID to state to episodes ("1-11"); complete for a listed series.
    pub ledger: Option<BTreeMap<i64, BTreeMap<String, String>>>,
    pub history: Vec<HistoryEvent>,
    pub decisions: Vec<DecisionExpect>,
    pub held: Option<Vec<Held>>,
    pub queued: Option<i64>,
    /// Ask-list entries by status; a missing status expects none.
    pub approvals: Option<BTreeMap<String, i64>>,
    pub episodes_held: Option<i64>,
    pub search: Option<SearchExpect>,
    pub grabs: Option<BTreeMap<String, i64>>,
    pub grab_errors: Vec<String>,
    pub qbit_tags: Vec<QbitTags>,
    pub series_count: Option<i64>,
    pub external_ids: Option<BTreeMap<i64, String>>,
    pub conflicts: Option<i64>,
    pub lookups: Option<i64>,
}

/// Episodes a gate kept back.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Held {
    pub series: i64,
    pub episodes: String,
    pub gate: String,
    pub reason: String,
}

/// An expected pick.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Pick {
    pub series: i64,
    /// "6-12", "1,3".
    pub episodes: String,
    pub batch: bool,
    /// A substring of the release title.
    pub release: String,
    pub source: String,
    pub reason: String,
}

/// An expected decision row.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DecisionExpect {
    pub release: String,
    pub verdict: String,
    pub reason: String,
}

/// An expected series with uncovered wanted episodes.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Unresolved {
    pub series: i64,
    pub episodes: String,
    pub reason: String,
}

/// An expected `downloads` row, by a feed title substring.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DownloadRow {
    pub release: String,
    pub state: String,
    pub series: i64,
    pub error: String,
}

/// A manual search on a series page.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ManualSearch {
    pub series: i64,
    pub query: String,
}

/// A release of the last manual search of a series, by title substring.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ManualRelease {
    pub series: i64,
    pub release: String,
    pub confirm: bool,
}

/// The expectations of a manual search.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchExpect {
    pub queries: Option<i64>,
    pub results: Option<Vec<SearchResult>>,
    pub errors: Vec<String>,
}

/// An expected manual search result.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchResult {
    pub release: String,
    pub relation: String,
    pub verdict: String,
    pub episodes: String,
    pub grabbable: bool,
    pub held: String,
    pub reason: String,
}

/// The tags (here: the series) a torrent must carry.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QbitTags {
    pub release: String,
    pub tags: Vec<String>,
}

/// `testdata/shared/scenarios/`.
#[must_use]
pub fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/shared/scenarios")
}

/// Every scenario file name without `.yaml`, sorted.
#[must_use]
pub fn names() -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir())
        .expect("scenarios dir")
        .filter_map(|e| {
            let p = e.expect("dir entry").path();
            (p.extension().is_some_and(|x| x == "yaml"))
                .then(|| p.file_stem().expect("stem").to_string_lossy().into_owned())
        })
        .collect();
    out.sort();
    out
}

/// Reads and checks `<name>.yaml` as Go's `LoadScenario` does: a name, at least one step,
/// every variant named; `now` defaults to `DEFAULT_NOW`.
///
/// # Errors
/// The file cannot be read or parsed, or a check fails; the text names the file.
pub fn load(name: &str) -> Result<Scenario, String> {
    load_path(&dir().join(format!("{name}.yaml")))
}

/// `load` of a path.
///
/// # Errors
/// As `load`.
pub fn load_path(path: &Path) -> Result<Scenario, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut s: Scenario =
        serde_yaml_ng::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    if s.name.is_empty() {
        return Err(format!("{}: no name", path.display()));
    }
    if s.steps.is_empty() {
        return Err(format!("{}: no steps", path.display()));
    }
    if let Some(i) = s.variants.iter().position(|v| v.name.is_empty()) {
        return Err(format!("{}: variant {} has no name", path.display(), i + 1));
    }
    if s.now.is_none() {
        s.now = Some(DEFAULT_NOW.to_owned());
    }
    Ok(s)
}
