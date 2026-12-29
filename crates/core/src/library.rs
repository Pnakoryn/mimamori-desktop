//! The library inventory and attention, ported from mimamori v0.1.0: `store.LocalFile`
//! (`WholeEpisodes`), `library.BuildInventory` (`inventory.go`) and `library.FindAttention`
//! (`attention.go`). Pure, no IO.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use crate::gates::quote;

pub mod names;
mod sha256;

/// Ports `library.FormatRanges`: sorted episodes as ranges, "1-12, 14".
#[must_use]
pub fn format_ranges(eps: &[u32]) -> String {
    let mut parts = Vec::new();
    let mut i = 0;
    while i < eps.len() {
        let mut k = i;
        while k + 1 < eps.len() && eps[k + 1] == eps[k] + 1 {
            k += 1;
        }
        if k == i {
            parts.push(eps[i].to_string());
        } else {
            parts.push(format!("{}-{}", eps[i], eps[k]));
        }
        i = k + 1;
    }
    parts.join(", ")
}

/// Ports `library.DisplayTitle`: romaji, else English, else native, plus the series ID.
#[must_use]
pub fn display_title(romaji: &str, english: &str, native: &str, id: i64) -> String {
    let t = [romaji, english, native]
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or("");
    format!("{t} [{id}]")
}

/// Ports `library.CatalogSignature`: a fingerprint of the catalog's series ids and titles
/// `(id, romaji, english, native)`, the first 16 hex digits of a SHA-256.
#[must_use]
pub fn catalog_signature(series: &[(i64, String, String, String)]) -> String {
    let mut ss: Vec<&(i64, String, String, String)> = series.iter().collect();
    ss.sort_by_key(|s| s.0);
    let mut text = String::new();
    for (id, r, e, n) in ss {
        let _ = writeln!(text, "{id}|{r}|{e}|{n}");
    }
    sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .fold(String::new(), |mut o, b| {
            let _ = write!(o, "{b:02x}");
            o
        })
}

/// A local file's identification status (`store.FileStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Present,
    Unknown,
    Ignored,
}

impl FileStatus {
    /// The stored text to a status.
    #[must_use]
    pub fn parse(s: &str) -> Option<FileStatus> {
        match s {
            "present" => Some(FileStatus::Present),
            "unknown" => Some(FileStatus::Unknown),
            "ignored" => Some(FileStatus::Ignored),
            _ => None,
        }
    }

    /// The stored text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            FileStatus::Present => "present",
            FileStatus::Unknown => "unknown",
            FileStatus::Ignored => "ignored",
        }
    }
}

/// Why an ignored file is ignored (`local_files.ignore_kind`, #51); Go read it from the start
/// of `reason`. `None` for files that are not ignored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IgnoreKind {
    #[default]
    None,
    /// Inside an extras folder.
    Extras,
    /// Named like an opening, ending, preview or menu.
    NotEpisode,
    /// A special kept as an extra.
    Special,
    /// A second name of another file.
    Hardlink,
    /// Kept as an extra by hand.
    OverrideExtra,
    /// Ignored by hand.
    OverrideIgnore,
}

impl IgnoreKind {
    /// The stored text to a kind.
    #[must_use]
    pub fn parse(s: &str) -> Option<IgnoreKind> {
        Some(match s {
            "" => IgnoreKind::None,
            "extras" => IgnoreKind::Extras,
            "not_episode" => IgnoreKind::NotEpisode,
            "special" => IgnoreKind::Special,
            "hardlink" => IgnoreKind::Hardlink,
            "override_extra" => IgnoreKind::OverrideExtra,
            "override_ignore" => IgnoreKind::OverrideIgnore,
            _ => return None,
        })
    }

    /// The stored text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            IgnoreKind::None => "",
            IgnoreKind::Extras => "extras",
            IgnoreKind::NotEpisode => "not_episode",
            IgnoreKind::Special => "special",
            IgnoreKind::Hardlink => "hardlink",
            IgnoreKind::OverrideExtra => "override_extra",
            IgnoreKind::OverrideIgnore => "override_ignore",
        }
    }
}

/// One `local_files` row (`store.LocalFile`). `path` is relative to the library root
/// `root_id` (#51).
#[derive(Clone, Debug, PartialEq)]
pub struct LocalFile {
    pub id: i64,
    pub root_id: i64,
    pub path: String,
    pub series_id: Option<i64>,
    pub size: i64,
    pub mtime: i64,
    pub ep_from: Option<f64>,
    pub ep_to: Option<f64>,
    pub group: String,
    pub resolution: String,
    pub version: i64,
    pub parsed_json: String,
    pub status: FileStatus,
    pub confidence: f64,
    pub method: String,
    pub reason: String,
    pub folder_series_id: Option<i64>,
    pub suggestion: Option<i64>,
    pub scanned_at: i64,
    pub context: String,
    pub ignore_kind: IgnoreKind,
}

impl LocalFile {
    /// Ports `LocalFile.WholeEpisodes`: the whole episodes a present file counts for in the
    /// inventory; none unless it is present with a series and known episodes.
    #[must_use]
    pub fn whole_episodes(&self) -> Vec<u32> {
        let (FileStatus::Present, Some(_), Some(from), Some(to)) =
            (self.status, self.series_id, self.ep_from, self.ep_to)
        else {
            return Vec::new();
        };
        if to - from > 5000.0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut ep = from.ceil();
        while ep <= to {
            if ep >= 0.0 {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                out.push(ep as u32);
            }
            ep += 1.0;
        }
        out
    }
}

/// One `library_folders` row (`store.LibraryFolder`). `path` is relative to the library
/// root `root_id`; `own` marks the series' own folder, which replaces Go's
/// `series.folder_path` (#51).
#[derive(Clone, Debug, PartialEq)]
pub struct LibraryFolder {
    pub root_id: i64,
    pub path: String,
    pub series_id: Option<i64>,
    pub confidence: f64,
    pub method: String,
    pub suggestion: Option<i64>,
    pub candidates: Vec<i64>,
    pub notes: String,
    pub scanned_at: i64,
    pub own: bool,
}

/// One `file_overrides` row: the owner's by-hand choice for a file, keyed by `(root_id, path)`.
#[derive(Clone, Debug, PartialEq)]
pub struct FileOverride {
    pub root_id: i64,
    pub path: String,
    /// The stored text: `episode`, `extra` or `ignore`.
    pub kind: String,
    /// `series_id`, `ep_from` and `ep_to` count for `episode` only.
    pub series_id: i64,
    pub ep_from: f64,
    pub ep_to: f64,
    /// Unix seconds.
    pub created_at: i64,
}

/// The confidence a guess needs to count in [`find_attention`].
pub const ATTENTION_CONFIDENCE: f64 = 0.7;

/// Ports `library.BuildInventory`: per series, the whole episodes its files hold.
#[must_use]
pub fn build_inventory(files: &[LocalFile]) -> BTreeMap<i64, Vec<u32>> {
    let mut sets: BTreeMap<i64, BTreeSet<u32>> = BTreeMap::new();
    for f in files {
        let eps = f.whole_episodes();
        if let (Some(id), false) = (f.series_id, eps.is_empty()) {
            sets.entry(id).or_default().extend(eps);
        }
    }
    sets.into_iter()
        .map(|(id, s)| (id, s.into_iter().collect()))
        .collect()
}

/// Go's `path.Dir` on a clean slash path.
fn parent(p: &str) -> &str {
    match p.rfind('/') {
        None => ".",
        Some(0) => "/",
        Some(i) => &p[..i],
    }
}

/// Ports `library.FindAttention`: per series, the places holding unplaced files that may
/// be its episodes.
#[must_use]
pub fn find_attention(
    folders: &[LibraryFolder],
    files: &[LocalFile],
) -> BTreeMap<i64, Vec<String>> {
    let by_path: BTreeMap<(i64, &str), &LibraryFolder> = folders
        .iter()
        .map(|f| ((f.root_id, f.path.as_str()), f))
        .collect();
    // (id, root, place) -> (count, other candidates); places of different roots stay apart
    let mut found: BTreeMap<(i64, i64, &str), (usize, Vec<i64>)> = BTreeMap::new();
    for f in files {
        if f.status != FileStatus::Unknown || f.folder_series_id.is_some() {
            continue;
        }
        let mut dir = parent(&f.path);
        let mut folder = None;
        while dir != "." && dir != "/" {
            if let Some(&fo) = by_path.get(&(f.root_id, dir)) {
                folder = Some(fo);
                break;
            }
            dir = parent(dir);
        }
        if folder.is_some_and(|fo| fo.series_id.is_some()) {
            continue;
        }
        let place = folder.map_or(f.path.as_str(), |fo| fo.path.as_str());
        let mut guesses: Vec<i64> = Vec::new();
        if let Some(fo) = folder {
            guesses.extend(&fo.candidates);
            if let (Some(s), true) = (fo.suggestion, fo.confidence >= ATTENTION_CONFIDENCE) {
                guesses.push(s);
            }
        }
        if let (Some(s), true) = (f.suggestion, f.confidence >= ATTENTION_CONFIDENCE) {
            guesses.push(s);
        }
        let mut seen = BTreeSet::new();
        for id in guesses {
            if !seen.insert(id) {
                continue;
            }
            let e = found.entry((id, f.root_id, place)).or_default();
            e.0 += 1;
            if let Some(fo) = folder.filter(|fo| fo.candidates.len() > 1) {
                e.1 = fo.candidates.iter().copied().filter(|&c| c != id).collect();
            }
        }
    }
    let mut out: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for ((id, _, place), (n, others)) in found {
        let mut msg = format!(
            "{n} unplaced {} in {} may be episodes of this series",
            if n == 1 { "file" } else { "files" },
            quote(place)
        );
        if !others.is_empty() {
            let ids: Vec<String> = others.iter().map(ToString::to_string).collect();
            let _ = write!(
                msg,
                " (the folder name fits AniList {} as well)",
                ids.join(", ")
            );
        }
        msg.push_str("; map the folder to its series");
        out.entry(id).or_default().push(msg);
    }
    out
}
