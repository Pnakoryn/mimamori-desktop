//! The screens' reads over the store.
//!
//! Each function is one read-only query behind a screen (Up next, the series page's episode
//! list and header, the List tabs, the sidebar counts) or the file to play. They run on the
//! store's worker; none writes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use mimamori_core::layout::display_title;
use mimamori_core::ledger::{EpisodeRecord, EpisodeState as Ledger};
use rusqlite::{Connection, OptionalExtension, params_from_iter};

use crate::browse;
use crate::store::{self, ApprovalStatus, Error};

/// The saved pick for a released episode: a pending, unexpired approval covering it.
#[derive(Clone, Debug, PartialEq)]
pub struct PickSummary {
    pub approval_id: i64,
    pub title: String,
    pub size: i64,
    pub seeders: i64,
    pub reasons: Vec<String>,
    pub infohash: String,
}

/// An episode's state on the series page.
#[derive(Clone, Debug, PartialEq)]
pub enum EpisodeState {
    Watched,
    OnDisk { path: PathBuf },
    Downloading { progress: f64 },
    Released { pick: Option<PickSummary> },
    Airs { at: i64 },
    NotWanted,
    Unknown,
}

/// One row of the episode list.
#[derive(Clone, Debug, PartialEq)]
pub struct EpisodeRow {
    pub ep: u32,
    pub state: EpisodeState,
}

/// One series on Up next: its next unwatched episode is on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpNextItem {
    pub series_id: i64,
    pub title: String,
    pub cover: Option<PathBuf>,
    pub next_ep: u32,
    pub on_disk: u32,
}

/// One pending ask (approval).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskItem {
    pub approval_id: i64,
    pub series_id: i64,
    pub series_title: String,
    pub ep_from: Option<u32>,
    pub ep_to: Option<u32>,
    pub release_title: String,
    pub why: Vec<String>,
    pub size: i64,
    pub cover: Option<PathBuf>,
}

/// A tab of the List screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ListTab {
    Watching,
    Planning,
    Completed,
    Paused,
    Dropped,
}

impl ListTab {
    /// Every tab, in display order.
    pub const ALL: [ListTab; 5] = [
        ListTab::Watching,
        ListTab::Planning,
        ListTab::Completed,
        ListTab::Paused,
        ListTab::Dropped,
    ];

    /// The `series.list_status` values the tab shows.
    #[must_use]
    pub fn statuses(self) -> &'static [&'static str] {
        match self {
            ListTab::Watching => &["CURRENT", "REPEATING"],
            ListTab::Planning => &["PLANNING"],
            ListTab::Completed => &["COMPLETED"],
            ListTab::Paused => &["PAUSED"],
            ListTab::Dropped => &["DROPPED"],
        }
    }
}

/// One row of a List tab.
#[derive(Clone, Debug, PartialEq)]
pub struct ListRow {
    pub series_id: i64,
    pub romaji: String,
    pub english: String,
    pub cover: Option<PathBuf>,
    pub progress: i64,
    pub episodes: Option<i64>,
    pub score: f64,
    pub format: String,
    pub season: Option<i64>,
    pub new_on_disk: u32,
}

/// The sidebar's badges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub up_next: usize,
    pub downloads: usize,
}

/// The user's list entry (`series_list_entries`, instance `anilist`).
#[derive(Clone, Debug, PartialEq)]
pub struct YourEntry {
    pub status: String,
    pub progress: i64,
    pub score: f64,
    pub repeat_count: i64,
    pub started_at: String,
    pub completed_at: String,
    pub notes: String,
}

/// The series page's header.
#[derive(Clone, Debug, PartialEq)]
pub struct SeriesPage {
    pub series_id: i64,
    pub title: String,
    pub romaji: String,
    pub english: String,
    pub native: String,
    pub format: String,
    pub episodes: Option<i64>,
    pub season_year: Option<i64>,
    pub airing_status: String,
    pub studio: Option<String>,
    pub cover: Option<PathBuf>,
    pub list_status: String,
    pub progress: i64,
    pub entry: Option<YourEntry>,
    pub folder: Option<PathBuf>,
}

/// The `series` columns the views read, with the `anilist` list entry's score.
struct SeriesRow {
    id: i64,
    romaji: String,
    english: String,
    native: String,
    format: String,
    airing_status: String,
    episodes: Option<i64>,
    next_airing_ep: Option<i64>,
    next_airing_at: Option<i64>,
    season_year: Option<i64>,
    list_status: String,
    progress: i64,
    last_aired_ep: Option<i64>,
    cover_file: Option<String>,
    score: f64,
}

impl SeriesRow {
    fn title(&self) -> String {
        display_title(self.id, &self.romaji, &self.english, &self.native)
    }
}

/// Series rows matching `filter` (constant SQL with `?` marks), by id.
fn series_rows(
    c: &Connection,
    filter: &str,
    args: &[rusqlite::types::Value],
) -> Result<Vec<SeriesRow>, Error> {
    let sql = format!(
        "SELECT s.id, s.title_romaji, s.title_english, s.title_native, s.format,
                s.airing_status, s.episodes, s.next_airing_ep, s.next_airing_at, s.season_year,
                s.list_status, s.progress, s.last_aired_ep, s.cover_file, COALESCE(e.score, 0.0)
         FROM series s
         LEFT JOIN series_list_entries e ON e.series_id = s.id AND e.instance = 'anilist'
         WHERE {filter} ORDER BY s.id"
    );
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map(params_from_iter(args), |r| {
        Ok(SeriesRow {
            id: r.get(0)?,
            romaji: r.get(1)?,
            english: r.get(2)?,
            native: r.get(3)?,
            format: r.get(4)?,
            airing_status: r.get(5)?,
            episodes: r.get(6)?,
            next_airing_ep: r.get(7)?,
            next_airing_at: r.get(8)?,
            season_year: r.get(9)?,
            list_status: r.get(10)?,
            progress: r.get(11)?,
            last_aired_ep: r.get(12)?,
            cover_file: r.get(13)?,
            score: r.get(14)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn series_by_statuses(c: &Connection, statuses: &[&str]) -> Result<Vec<SeriesRow>, Error> {
    let marks = vec!["?"; statuses.len()].join(", ");
    let args: Vec<rusqlite::types::Value> =
        statuses.iter().map(|s| (*s).to_owned().into()).collect();
    series_rows(c, &format!("s.list_status IN ({marks})"), &args)
}

fn series_one(c: &Connection, id: i64) -> Result<Option<SeriesRow>, Error> {
    Ok(series_rows(c, "s.id = ?", &[id.into()])?.pop())
}

fn cover(covers: &Path, file: Option<&str>) -> Option<PathBuf> {
    file.filter(|f| !f.is_empty()).map(|f| covers.join(f))
}

/// `root` joined with the `/`-separated relative `rel`, part by part.
fn join_rel(root: &str, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|p| !p.is_empty())
        .fold(PathBuf::from(root), |p, part| p.join(part))
}

/// One present file counting for an episode.
struct DiskFile {
    id: i64,
    version: i64,
    mtime: i64,
    path: PathBuf,
}

/// The present files by `(series_id, episode)`.
type Disk = HashMap<(i64, u32), Vec<DiskFile>>;

fn load_disk(c: &Connection) -> Result<Disk, Error> {
    let roots: HashMap<i64, String> = store::list_library_roots(c)?
        .into_iter()
        .map(|r| (r.id, r.path))
        .collect();
    let mut disk = Disk::new();
    for f in store::list_local_files(c)? {
        let (Some(series_id), Some(root)) = (f.series_id, roots.get(&f.root_id)) else {
            continue;
        };
        for ep in f.whole_episodes() {
            disk.entry((series_id, ep)).or_default().push(DiskFile {
                id: f.id,
                version: f.version,
                mtime: f.mtime,
                path: join_rel(root, &f.path),
            });
        }
    }
    Ok(disk)
}

/// The ledger rows by `(series_id, episode)`; `ids` must not be empty.
type LedgerMap = BTreeMap<(i64, u32), EpisodeRecord>;

fn load_ledger(c: &Connection, ids: &[i64]) -> Result<LedgerMap, Error> {
    if ids.is_empty() {
        return Ok(LedgerMap::new());
    }
    Ok(crate::ledger::list_episode_states(c, ids)?
        .into_iter()
        .map(|r| ((r.series_id, r.episode), r))
        .collect())
}

/// The file of an episode: the ledger's when it is among the present files, else the highest
/// version (ties: the lower id).
fn file_of<'a>(
    disk: &'a Disk,
    ledger: &LedgerMap,
    series_id: i64,
    ep: u32,
) -> Option<&'a DiskFile> {
    let files = disk.get(&(series_id, ep))?;
    let want = ledger.get(&(series_id, ep)).and_then(|r| r.local_file_id);
    want.and_then(|id| files.iter().find(|f| f.id == id))
        .or_else(|| {
            files
                .iter()
                .max_by(|a, b| a.version.cmp(&b.version).then(b.id.cmp(&a.id)))
        })
}

fn is_watched(ledger: &LedgerMap, series_id: i64, ep: u32) -> bool {
    ledger
        .get(&(series_id, ep))
        .is_some_and(|r| r.state == Some(Ledger::Watched))
}

/// The episodes with a file, above `progress`, the ledger does not mark watched.
fn unwatched_on_disk(disk: &Disk, ledger: &LedgerMap, s: &SeriesRow) -> u32 {
    let n = disk
        .keys()
        .filter(|&&(id, ep)| {
            id == s.id && i64::from(ep) > s.progress && !is_watched(ledger, id, ep)
        })
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn highest_on_disk(disk: &Disk, series_id: i64) -> u32 {
    disk.keys()
        .filter(|(id, _)| *id == series_id)
        .map(|(_, ep)| *ep)
        .max()
        .unwrap_or(0)
}

fn to_u32(v: i64) -> u32 {
    u32::try_from(v.max(0)).unwrap_or(u32::MAX)
}

/// Core's `expected_upper` from the series row; the releases fallback is the larger of
/// `last_aired_ep` and the highest episode on disk.
fn released_upper(s: &SeriesRow, max_on_disk: u32) -> u32 {
    let known = s.episodes.map_or(0, to_u32);
    let cap = |v: u32| if known > 0 { v.min(known) } else { v };
    let fallback = || cap(s.last_aired_ep.map_or(0, to_u32).max(max_on_disk));
    match s.airing_status.as_str() {
        "FINISHED" if known > 0 => known,
        "RELEASING" | "HIATUS" => match s.next_airing_ep {
            Some(n) if n > 0 => cap(to_u32(n - 1)),
            _ => fallback(),
        },
        "NOT_YET_RELEASED" => 0,
        _ => fallback(),
    }
}

fn pending_approvals(c: &Connection, now: i64) -> Result<Vec<store::Approval>, Error> {
    Ok(store::list_approvals(c, 0, &[ApprovalStatus::Pending])?
        .into_iter()
        .filter(|a| a.expires_at > now)
        .collect())
}

/// The first of `asks` covering `ep`: its `episodes` list, or its `ep_from..=ep_to` range.
fn pick_for(asks: &[store::Approval], ep: u32) -> Option<PickSummary> {
    asks.iter()
        .find(|a| {
            a.episodes.contains(&ep)
                || matches!((a.ep_from, a.ep_to), (Some(lo), Some(hi)) if (lo..=hi).contains(&ep))
        })
        .map(|a| PickSummary {
            approval_id: a.id,
            title: a.title.clone(),
            size: a.size,
            seeders: a.seeders,
            reasons: a.reasons.clone(),
            infohash: a.info_hash.clone(),
        })
}

/// Up next: each watching series whose next unwatched episode is on disk, newest file first.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn up_next(c: &Connection, covers: &Path, now: i64) -> Result<Vec<UpNextItem>, Error> {
    let _ = now;
    let rows = series_by_statuses(c, ListTab::Watching.statuses())?;
    let ids: Vec<i64> = rows.iter().map(|s| s.id).collect();
    let disk = load_disk(c)?;
    let ledger = load_ledger(c, &ids)?;
    let mut out: Vec<(i64, UpNextItem)> = Vec::new();
    for s in &rows {
        let mut ep = to_u32(s.progress).saturating_add(1);
        while is_watched(&ledger, s.id, ep) {
            ep = ep.saturating_add(1);
        }
        let Some(f) = file_of(&disk, &ledger, s.id, ep) else {
            continue;
        };
        out.push((
            f.mtime,
            UpNextItem {
                series_id: s.id,
                title: s.title(),
                cover: cover(covers, s.cover_file.as_deref()),
                next_ep: ep,
                on_disk: unwatched_on_disk(&disk, &ledger, s),
            },
        ));
    }
    out.sort_by(|(ma, a), (mb, b)| mb.cmp(ma).then_with(|| a.title.cmp(&b.title)));
    Ok(out.into_iter().map(|(_, i)| i).collect())
}

/// The series page's episode list, 1 to the highest known episode, each with its state.
///
/// # Errors
/// `Error::Sqlite` or `Error::Json` on a read failure.
pub fn episodes(c: &Connection, series_id: i64, now: i64) -> Result<Vec<EpisodeRow>, Error> {
    let Some(s) = series_one(c, series_id)? else {
        return Ok(Vec::new());
    };
    let disk = load_disk(c)?;
    let ledger = load_ledger(c, &[series_id])?;
    let max_disk = highest_on_disk(&disk, series_id);
    let released = released_upper(&s, max_disk);
    let next_airing = s.next_airing_ep.map_or(0, to_u32);
    let n = [
        s.episodes.map_or(0, to_u32),
        released,
        next_airing,
        max_disk,
        to_u32(s.progress),
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    let asks: Vec<store::Approval> = pending_approvals(c, now)?
        .into_iter()
        .filter(|a| a.series_id == series_id)
        .collect();
    let mut out = Vec::with_capacity(n as usize);
    for ep in 1..=n {
        let rec = ledger.get(&(series_id, ep));
        let state = rec.and_then(|r| r.state);
        let st = if i64::from(ep) <= s.progress || state == Some(Ledger::Watched) {
            EpisodeState::Watched
        } else if let Some(f) = file_of(&disk, &ledger, series_id, ep) {
            EpisodeState::OnDisk {
                path: f.path.clone(),
            }
        } else if matches!(
            state,
            Some(Ledger::Skipped | Ledger::Blocked | Ledger::Unavailable | Ledger::AcquiredRemoved)
        ) {
            EpisodeState::NotWanted
        } else if state == Some(Ledger::Downloading) {
            let progress = match rec.and_then(|r| r.download_id) {
                Some(id) => c
                    .query_row("SELECT progress FROM downloads WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })
                    .optional()?
                    .unwrap_or(0.0),
                None => 0.0,
            };
            EpisodeState::Downloading { progress }
        } else if ep <= released {
            EpisodeState::Released {
                pick: pick_for(&asks, ep),
            }
        } else if let (true, Some(at)) = (ep == next_airing, s.next_airing_at) {
            EpisodeState::Airs { at }
        } else {
            EpisodeState::Unknown
        };
        out.push(EpisodeRow { ep, state: st });
    }
    Ok(out)
}

/// The file to play for an episode: the ledger's file when present, else the highest version.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn episode_file(c: &Connection, series_id: i64, ep: u32) -> Result<Option<PathBuf>, Error> {
    let disk = load_disk(c)?;
    let ledger = load_ledger(c, &[series_id])?;
    Ok(file_of(&disk, &ledger, series_id, ep).map(|f| f.path.clone()))
}

/// The pending, unexpired asks, in `list_approvals` order.
///
/// # Errors
/// `Error::Sqlite` or `Error::Json` on a read failure.
pub fn pending_asks(c: &Connection, covers: &Path, now: i64) -> Result<Vec<AskItem>, Error> {
    let mut out = Vec::new();
    for a in pending_approvals(c, now)? {
        let s = series_one(c, a.series_id)?;
        out.push(AskItem {
            approval_id: a.id,
            series_id: a.series_id,
            series_title: s
                .as_ref()
                .map_or_else(|| format!("Series {}", a.series_id), SeriesRow::title),
            ep_from: a.ep_from,
            ep_to: a.ep_to,
            release_title: a.title,
            why: a.reasons,
            size: a.size,
            cover: s.and_then(|s| cover(covers, s.cover_file.as_deref())),
        });
    }
    Ok(out)
}

/// The sidebar's counts: Up next plus the pending asks, and the running downloads.
///
/// # Errors
/// `Error::Sqlite` or `Error::Json` on a read failure.
pub fn sidebar_counts(c: &Connection, now: i64) -> Result<Counts, Error> {
    let none = Path::new("");
    let up_next = up_next(c, none, now)?.len() + pending_asks(c, none, now)?.len();
    let downloads: i64 = c.query_row(
        "SELECT COUNT(*) FROM downloads WHERE state IN ('queued', 'downloading', 'stalled')",
        [],
        |r| r.get(0),
    )?;
    Ok(Counts {
        up_next,
        downloads: usize::try_from(downloads).unwrap_or(0),
    })
}

/// The rows of a List tab, by lowercase title, then id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_rows(c: &Connection, covers: &Path, tab: ListTab) -> Result<Vec<ListRow>, Error> {
    let rows = series_by_statuses(c, tab.statuses())?;
    let ids: Vec<i64> = rows.iter().map(|s| s.id).collect();
    let disk = load_disk(c)?;
    let ledger = load_ledger(c, &ids)?;
    let mut out: Vec<(String, ListRow)> = rows
        .iter()
        .map(|s| {
            (
                display_title(s.id, &s.romaji, &s.english, "").to_lowercase(),
                ListRow {
                    series_id: s.id,
                    romaji: s.romaji.clone(),
                    english: s.english.clone(),
                    cover: cover(covers, s.cover_file.as_deref()),
                    progress: s.progress,
                    episodes: s.episodes,
                    score: s.score,
                    format: s.format.clone(),
                    season: s.season_year,
                    new_on_disk: unwatched_on_disk(&disk, &ledger, s),
                },
            )
        })
        .collect();
    out.sort_by(|(ta, a), (tb, b)| ta.cmp(tb).then(a.series_id.cmp(&b.series_id)));
    Ok(out.into_iter().map(|(_, r)| r).collect())
}

/// A series as the finder knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesNames {
    pub series_id: i64,
    /// The title the screens show.
    pub title: String,
    /// Its other titles, synonyms and folder names, sorted.
    pub others: Vec<String>,
    /// The `AniList` status; empty when the series is not on the list.
    pub list_status: String,
}

/// Every stored series with all its titles, by id.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn series_names(c: &Connection) -> Result<Vec<SeriesNames>, Error> {
    let mut names: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
    let mut q = c.prepare("SELECT series_id, title FROM series_titles")?;
    for r in q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
        let (id, title) = r?;
        names.entry(id).or_default().insert(title);
    }
    let mut q = c.prepare(
        "SELECT id, title_romaji, title_english, title_native, list_status FROM series ORDER BY id",
    )?;
    let rows = q.query_map([], |r| {
        let id = r.get(0)?;
        let main: [String; 3] = [r.get(1)?, r.get(2)?, r.get(3)?];
        let title = display_title(id, &main[0], &main[1], &main[2]);
        let mut others = names.remove(&id).unwrap_or_default();
        others.extend(main);
        others.retain(|t| !t.is_empty() && *t != title);
        Ok(SeriesNames {
            series_id: id,
            title,
            others: others.into_iter().collect(),
            list_status: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The number of series per List tab, one entry per [`ListTab::ALL`], in order.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn list_counts(c: &Connection) -> Result<Vec<(ListTab, usize)>, Error> {
    ListTab::ALL
        .into_iter()
        .map(|tab| {
            let statuses = tab.statuses();
            let marks = vec!["?"; statuses.len()].join(", ");
            let n: i64 = c.query_row(
                &format!("SELECT COUNT(*) FROM series WHERE list_status IN ({marks})"),
                params_from_iter(statuses),
                |r| r.get(0),
            )?;
            Ok((tab, usize::try_from(n).unwrap_or(0)))
        })
        .collect()
}

/// The series page's header, list entry and folder; `None` when the series does not exist.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn series_page(
    c: &Connection,
    covers: &Path,
    series_id: i64,
    now: i64,
) -> Result<Option<SeriesPage>, Error> {
    let Some(s) = series_one(c, series_id)? else {
        return Ok(None);
    };
    let entry = c
        .query_row(
            "SELECT status, progress, score, repeat_count, started_at, completed_at, notes
             FROM series_list_entries WHERE series_id = ?1 AND instance = 'anilist'",
            [series_id],
            |r| {
                Ok(YourEntry {
                    status: r.get(0)?,
                    progress: r.get(1)?,
                    score: r.get(2)?,
                    repeat_count: r.get(3)?,
                    started_at: r.get(4)?,
                    completed_at: r.get(5)?,
                    notes: r.get(6)?,
                })
            },
        )
        .optional()?;
    let folder = c
        .query_row(
            "SELECT r.path, f.path FROM library_folders f
             JOIN library_roots r ON r.id = f.root_id
             WHERE f.series_id = ?1 AND f.own = 1
             ORDER BY f.root_id, f.path LIMIT 1",
            [series_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
        .map(|(root, rel)| join_rel(&root, &rel));
    Ok(Some(SeriesPage {
        series_id: s.id,
        title: s.title(),
        studio: browse::cached_studio(c, s.id, now)?,
        cover: cover(covers, s.cover_file.as_deref()),
        romaji: s.romaji,
        english: s.english,
        native: s.native,
        format: s.format,
        episodes: s.episodes,
        season_year: s.season_year,
        airing_status: s.airing_status,
        list_status: s.list_status,
        progress: s.progress,
        entry,
        folder,
    }))
}
