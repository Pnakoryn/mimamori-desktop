//! The library scan, ported from mimamori v0.1.0 `internal/library` (#51): walks the library
//! roots, maps folders to series, identifies the video files and writes `local_files` and
//! `library_folders`, then moves episodes in the ledger. The pure name rules are in
//! `mimamori_core::library`; this module holds the walk, the store and the transaction.
//!
//! Every top-level folder is mapped to a series: a locked manual mapping first, then a folder
//! created by the app, then the show mapping of a show folder, then an auto-match of the folder
//! name; a name several series share is settled by the folder's contents and the other
//! folders. Subfolders refine the mapping ("Season 2", "Specials", "Extras", a batch folder).
//! A file is only counted (present) when it is identified above the threshold with known
//! episodes; everything else is recorded as unknown or ignored with the reason.
//!
//! Each root is one Go-style scan (`docs/decisions/2026-12-17-51-library-roots.md`), with the
//! removal guard per root; a root that fails is a problem of that root and the others are
//! scanned. Hard links within a root count once.

use std::collections::{BTreeMap, BTreeSet};

use mimamori_core::library::{
    LibraryFolder, LocalFile, build_inventory, catalog_signature, find_attention,
};
use mimamori_core::recognition::Engine;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::ledger;
use crate::store::{
    Error, Store, cache_set, cache_value, list_library_folders, list_library_roots,
    list_library_series, list_local_files,
};

mod edits;
mod scan;

pub use edits::{ensure_folder, map_folder};

/// The default video extensions (Go's `config` default `video_extensions`).
const VIDEO_EXTENSIONS: [&str; 11] = [
    "mkv", "mp4", "avi", "m4v", "webm", "ts", "m2ts", "wmv", "mov", "ogm", "flv",
];

/// The scanner's settings (Go's `library.Options` without the root and the clock).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// The episode file extensions, without the dot, any case.
    pub video_extensions: Vec<String>,
    /// The share of a series' (or the library's) files that may vanish in one scan before the
    /// removal is held back as a probable unmount; 0 means 50.
    pub max_removed_percent: u32,
    /// The smallest series the rule applies to; 0 means 4.
    pub min_mass_files: u32,
    /// The smallest library the rule applies to; 0 means 10.
    pub min_mass_library: u32,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            video_extensions: VIDEO_EXTENSIONS.iter().map(|e| (*e).to_owned()).collect(),
            max_removed_percent: 50,
            min_mass_files: 4,
            min_mass_library: 10,
        }
    }
}

/// The result of a scan (Go's `library.Report`).
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// The folders the scan mapped (or failed to map), by root and path.
    pub folders: Vec<LibraryFolder>,
    /// Every video file in the scanned folders, by root and path.
    pub files: Vec<LocalFile>,
    /// The files that were parsed and identified; the rest were unchanged since the previous
    /// scan (same size and modification time) and kept their result.
    pub rescanned: usize,
    /// Rows of files that are gone.
    pub removed: usize,
    /// Rows of vanished files kept because the disappearance looks like a missing mount.
    pub held: usize,
    pub problems: Vec<Problem>,
    /// The episode transitions the scan caused (`ledger::reconcile`).
    pub ledger: Vec<ledger::Transition>,
    /// The series whose episodes may be among the scanned files without the scan being able
    /// to count them (`find_attention`). A `scan_series` report covers only its folders.
    pub attention: BTreeMap<i64, Vec<String>>,
}

/// What a [`Problem`] is about (Go's `library.ProblemKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProblemKind {
    /// The library root is empty or unreadable while files are on record. Nothing was scanned.
    Root,
    /// A folder disappeared while it was scanned; its files were kept.
    Folder,
    /// A large share of a series' files vanished at once; they were kept.
    MassRemoval,
    /// A folder or file exists but cannot be read; its rows were kept.
    Unreadable,
}

impl ProblemKind {
    /// The stored text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ProblemKind::Root => "root",
            ProblemKind::Folder => "folder",
            ProblemKind::MassRemoval => "mass_removal",
            ProblemKind::Unreadable => "unreadable",
        }
    }

    fn parse(s: &str) -> Option<ProblemKind> {
        Some(match s {
            "root" => ProblemKind::Root,
            "folder" => ProblemKind::Folder,
            "mass_removal" => ProblemKind::MassRemoval,
            "unreadable" => ProblemKind::Unreadable,
            _ => return None,
        })
    }
}

/// Something wrong with the library that stopped the scan from trusting it (Go's
/// `library.Problem`), stored in `kv_cache` under `library:problems`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub kind: ProblemKind,
    pub root_id: i64,
    /// The series whose files were held back; 0 for the whole library.
    pub series_id: i64,
    pub message: String,
    pub files: Vec<String>,
    /// Unix seconds.
    pub at: i64,
}

/// When the library was last scanned in full and the catalog it was scanned against (Go's
/// `library.ScanState`), stored in `kv_cache` under `library:scan`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanState {
    /// Unix seconds; `None` when no scan was recorded.
    pub at: Option<i64>,
    pub catalog: String,
}

const SCAN_STATE_KEY: &str = "library:scan";
const PROBLEMS_KEY: &str = "library:problems";

/// Scans every library root (in id order). With `full`, every file is parsed and identified
/// again; otherwise files whose size and modification time are unchanged keep their
/// placement. Rows of files and folders that no longer exist are removed. The scan state is
/// recorded when the scan succeeds.
///
/// # Errors
/// `Error::Other` when a root cannot be read (Go's `library: read <root>: ...`);
/// `Error::Sqlite` on a store failure.
pub fn scan(
    st: &mut Store,
    eng: &mut Engine,
    opts: &Options,
    full: bool,
    now: i64,
) -> Result<Report, Error> {
    // The catalog the scan matches against, noted before the scan starts: a sync that lands
    // meanwhile leaves the inventory stale again.
    let catalog = signature(st.conn())?;
    let rep = scan_roots(st, eng, opts, scan::Scope::Whole, full, now)?;
    let state = json!({"at": now, "catalog": catalog}).to_string();
    cache_set(st.conn(), SCAN_STATE_KEY, state.as_bytes(), None)
        .map_err(|e| Error::Other(format!("library: record the scan: {e}")))?;
    Ok(rep)
}

/// Rescans the top-level folders that hold a series: its mapped folders, its own folder and
/// the folders its files were found in. Other folders and their rows are left alone. The scan
/// state is not recorded.
///
/// # Errors
/// As [`scan`].
pub fn scan_series(
    st: &mut Store,
    eng: &mut Engine,
    opts: &Options,
    series_id: i64,
    full: bool,
    now: i64,
) -> Result<Report, Error> {
    scan_roots(st, eng, opts, scan::Scope::Series(series_id), full, now)
}

/// Scans every root in id order. A root that cannot be scanned becomes a problem of that
/// root; the scan fails only when every root failed, with the lowest root's error.
fn scan_roots(
    st: &mut Store,
    eng: &mut Engine,
    opts: &Options,
    scope: scan::Scope,
    full: bool,
    now: i64,
) -> Result<Report, Error> {
    let roots = list_library_roots(st.conn())?;
    let mut rep = Report::default();
    let mut first_error: Option<String> = None;
    let mut failed = 0;
    for root in &roots {
        match scan::run(st, eng, opts, root, scope, full, now)? {
            Ok(r) => merge(&mut rep, r),
            Err(f) => {
                failed += 1;
                first_error.get_or_insert(f.error);
                let p = Problem {
                    kind: ProblemKind::Root,
                    root_id: root.id,
                    series_id: 0,
                    message: f.message.clone(),
                    files: Vec::new(),
                    at: now,
                };
                // With one root, a root that cannot be read is only an error, as in Go.
                if !f.unreadable || roots.len() > 1 {
                    merge_problems(
                        st.conn(),
                        root.id,
                        &BTreeSet::new(),
                        false,
                        std::slice::from_ref(&p),
                    )?;
                    rep.problems.push(p);
                }
            }
        }
    }
    if let Some(e) = first_error
        && failed == roots.len()
    {
        return Err(Error::Other(e));
    }
    rep.attention = find_attention(&rep.folders, &rep.files);
    Ok(rep)
}

fn merge(into: &mut Report, r: Report) {
    into.folders.extend(r.folders);
    into.files.extend(r.files);
    into.rescanned += r.rescanned;
    into.removed += r.removed;
    into.held += r.held;
    into.problems.extend(r.problems);
    into.ledger.extend(r.ledger);
}

/// Go's `CatalogSignature` of the store's series.
fn signature(c: &Connection) -> Result<String, Error> {
    let series: Vec<(i64, String, String, String)> = list_library_series(c)?
        .into_iter()
        .map(|s| (s.id, s.title_romaji, s.title_english, s.title_native))
        .collect();
    Ok(catalog_signature(&series))
}

/// The state of the last full scan, and whether the stored inventory predates the current
/// catalog: the library was never scanned, or was scanned against a different set of series
/// or titles. With no state recorded it returns `at: None`, `catalog: ""` and stale.
///
/// # Errors
/// `Error::Other` for a state that is not valid JSON; `Error::Sqlite` on query failure.
pub fn scan_stale(c: &Connection) -> Result<(ScanState, bool), Error> {
    let raw = cache_value(c, SCAN_STATE_KEY)?.unwrap_or_default();
    let recorded = !raw.is_empty();
    let mut out = ScanState::default();
    if recorded {
        let v: Value = serde_json::from_slice(&raw)
            .map_err(|e| Error::Other(format!("library scan state: {e}")))?;
        out.at = v["at"].as_i64();
        out.catalog = v["catalog"].as_str().unwrap_or("").into();
    }
    let outdated = !recorded || out.catalog != signature(c)?;
    Ok((out, outdated))
}

/// The series that need attention across the whole library (Go's `LoadAttention`).
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn load_attention(c: &Connection) -> Result<BTreeMap<i64, Vec<String>>, Error> {
    Ok(find_attention(
        &list_library_folders(c)?,
        &list_local_files(c)?,
    ))
}

/// The whole episodes on disk per series (Go's `LoadInventory`).
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn load_inventory(c: &Connection) -> Result<BTreeMap<i64, Vec<u32>>, Error> {
    Ok(build_inventory(&list_local_files(c)?))
}

const CONFIRM_PREFIX: &str = "library:confirm:";
/// How long a confirmation of a removal stands, in seconds (7 days).
const CONFIRM_TTL: i64 = 7 * 24 * 3600;

fn confirm_key(series_id: i64) -> String {
    format!("{CONFIRM_PREFIX}{series_id}")
}

/// Tells the scanner that the vanished files of the series were removed on purpose: the next
/// scan of the series drops them even when they are a large share (Go's `ConfirmRemoval`).
/// The confirmation lasts 7 days.
///
/// # Errors
/// `Error::Sqlite` on a store failure.
pub fn confirm_removal(c: &Connection, series_id: i64) -> Result<(), Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    cache_set(
        c,
        &confirm_key(series_id),
        b"1",
        Some(now.saturating_add(CONFIRM_TTL)),
    )
}

/// The library problems of the last scans (Go's `LoadProblems`).
///
/// # Errors
/// `Error::Other` for a stored value that is not a problem list; `Error::Sqlite` on query
/// failure.
pub fn load_problems(c: &Connection) -> Result<Vec<Problem>, Error> {
    let raw = cache_value(c, PROBLEMS_KEY)?.unwrap_or_default();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let bad = |e: String| Error::Other(format!("library problems: {e}"));
    let v: Value = serde_json::from_slice(&raw).map_err(|e| bad(e.to_string()))?;
    let Some(items) = v.as_array() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for p in items {
        let kind = p["kind"].as_str().unwrap_or("");
        out.push(Problem {
            kind: ProblemKind::parse(kind).ok_or_else(|| bad(format!("kind {kind:?}")))?,
            root_id: p["root_id"].as_i64().unwrap_or(0),
            series_id: p["series_id"].as_i64().unwrap_or(0),
            message: p["message"].as_str().unwrap_or("").to_owned(),
            files: p["files"].as_array().map_or_else(Vec::new, |a| {
                a.iter()
                    .filter_map(|f| f.as_str().map(str::to_owned))
                    .collect()
            }),
            at: p["at"].as_i64().unwrap_or(0),
        });
    }
    Ok(out)
}

fn save_problems(c: &Connection, ps: &[Problem]) -> Result<(), Error> {
    let items: Vec<Value> = ps
        .iter()
        .map(|p| {
            let mut o = json!({"kind": p.kind.as_str(), "root_id": p.root_id,
                               "series_id": p.series_id, "message": p.message, "at": p.at});
            if !p.files.is_empty() {
                o["files"] = json!(p.files);
            }
            o
        })
        .collect();
    cache_set(
        c,
        PROBLEMS_KEY,
        Value::Array(items).to_string().as_bytes(),
        None,
    )
}

/// Ports `mergeProblems` for root `root_id`: its problems of the examined series (all of
/// them when `whole`) are replaced by `ps`; a root problem is always replaced; other roots'
/// problems are kept.
fn merge_problems(
    c: &Connection,
    root_id: i64,
    examined: &BTreeSet<i64>,
    whole: bool,
    ps: &[Problem],
) -> Result<(), Error> {
    let mut out: Vec<Problem> = load_problems(c)?
        .into_iter()
        .filter(|p| {
            p.root_id != root_id
                || !(p.kind == ProblemKind::Root || whole || examined.contains(&p.series_id))
        })
        .collect();
    out.extend_from_slice(ps);
    out.sort_by_key(|p| (p.series_id, p.root_id));
    save_problems(c, &out)
}
