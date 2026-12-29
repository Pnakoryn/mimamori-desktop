//! The ledger's `Reconcile`, ported from mimamori's `internal/ledger/reconcile.go`: brings
//! `episode_state` in line with the facts (library files, downloads, upgrades, list
//! progress) and returns the transitions it made.

use std::collections::{BTreeMap, BTreeSet};

use mimamori_core::ledger::{
    ACTOR_DISPATCH, ACTOR_LIBRARY, ACTOR_LIST, EpisodeRecord, EpisodeState, allowed,
};
use mimamori_core::library::{FileStatus, LocalFile};
use rusqlite::Connection;

use super::{Transition, apply_transitions_tx, load};
use crate::store::{Download, DownloadState, Error, Store, list_downloads, list_local_files};

/// The reason of `on_disk -> acquired_removed` when the file was deleted from the library.
const REASON_REMOVED_BY_USER: &str = "removed_by_user";
/// The reason of `-> acquired_removed` when the series' files were moved to the archive.
const REASON_ARCHIVED: &str = "archived";
/// The error of a download that is gone from the client (Go's `store.VanishedError`).
pub const VANISHED_ERROR: &str = "no longer in the client";

/// The columns of a `series` row reconcile uses.
struct Series {
    id: i64,
    progress: i64,
    archived: bool,
}

/// The columns of an `upgrades` row reconcile uses.
struct Upgrade {
    series_id: i64,
    episode: u32,
    title: String,
    download_id: Option<i64>,
    old_path: String,
    state: String,
    note: String,
}

/// Bring the ledger in line with the facts and return the transitions it made (relinks
/// that follow a renamed file or a new download are applied but not returned). Reading,
/// planning and applying share one transaction.
///
/// # Errors
/// `Error::Sqlite` on read or write failure; `Error::StaleTransition` if a planned
/// transition does not match the stored state.
pub fn reconcile(st: &mut Store, now: i64) -> Result<Vec<Transition>, Error> {
    st.transaction(|c| {
        let ts = plan(c, now)?;
        apply_transitions_tx(c, &ts)?;
        Ok(ts.into_iter().filter(|t| t.from != Some(t.to)).collect())
    })
}

fn list_series(c: &Connection) -> Result<Vec<Series>, Error> {
    let mut stmt = c.prepare("SELECT id, progress, archived_at FROM series ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(Series {
            id: r.get(0)?,
            progress: r.get(1)?,
            archived: r.get::<_, Option<i64>>(2)?.is_some(),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn download_titles(c: &Connection) -> Result<BTreeMap<i64, String>, Error> {
    let mut stmt = c.prepare(
        "SELECT d.id, r.title FROM downloads d JOIN releases r ON r.infohash = d.infohash",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn list_upgrades(c: &Connection) -> Result<Vec<Upgrade>, Error> {
    let mut stmt = c.prepare(
        "SELECT series_id, episode, title, download_id, old_path, state, note
         FROM upgrades ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (series_id, episode, title, download_id, old_path, state, note) = row?;
        // Episodes are u32: a negative one (the dispatcher never writes one) is skipped.
        let Ok(episode) = u32::try_from(episode) else {
            continue;
        };
        out.push(Upgrade {
            series_id,
            episode,
            title,
            download_id,
            old_path,
            state,
            note,
        });
    }
    Ok(out)
}

/// The inputs of one reconciliation.
struct Facts {
    /// Every file by id.
    files: BTreeMap<i64, LocalFile>,
    /// series -> episode -> id of the present file holding it (lowest id).
    disk: BTreeMap<i64, BTreeMap<u32, i64>>,
    /// series -> episode -> id of the active download holding it (highest id).
    active: BTreeMap<i64, BTreeMap<u32, i64>>,
    /// series -> episode -> id of the completed download holding it (highest id).
    completed: BTreeMap<i64, BTreeMap<u32, i64>>,
    downloads: BTreeMap<i64, Download>,
    titles: BTreeMap<i64, String>,
    ledger: BTreeMap<i64, BTreeMap<u32, EpisodeRecord>>,
    /// series -> episode -> id of the download of an unfinished upgrade.
    upgrading: BTreeMap<i64, BTreeMap<u32, i64>>,
    /// series -> episode -> the latest upgrade.
    last_upgrade: BTreeMap<i64, BTreeMap<u32, Upgrade>>,
}

fn plan(c: &Connection, now: i64) -> Result<Vec<Transition>, Error> {
    let series = list_series(c)?;
    let mut f = Facts {
        files: BTreeMap::new(),
        disk: BTreeMap::new(),
        active: BTreeMap::new(),
        completed: BTreeMap::new(),
        downloads: BTreeMap::new(),
        titles: download_titles(c)?,
        ledger: load(c, &[])?,
        upgrading: BTreeMap::new(),
        last_upgrade: BTreeMap::new(),
    };
    for lf in list_local_files(c)? {
        if let Some(sid) = lf.series_id {
            for ep in lf.whole_episodes() {
                let cur = f.disk.entry(sid).or_default().entry(ep).or_insert(lf.id);
                if lf.id < *cur {
                    *cur = lf.id;
                }
            }
        }
        f.files.insert(lf.id, lf);
    }
    for d in list_downloads(c)? {
        let id = d.id;
        let into = match d.state {
            DownloadState::Queued | DownloadState::Downloading | DownloadState::Stalled => {
                Some(&mut f.active)
            }
            DownloadState::Completed => Some(&mut f.completed),
            DownloadState::Failed | DownloadState::Removed => None,
        };
        if let (Some(into), Some(sid), Some(from), Some(to)) =
            (into, d.series_id, d.ep_from, d.ep_to)
            && i64::from(to) - i64::from(from) <= 5000
        {
            let m = into.entry(sid).or_default();
            for ep in from..=to {
                let cur = m.entry(ep).or_insert(id);
                if id > *cur {
                    *cur = id;
                }
            }
        }
        f.downloads.insert(id, d);
    }
    for row in list_upgrades(c)? {
        let (sid, ep) = (row.series_id, row.episode);
        if row.state == "downloading"
            && let Some(did) = row.download_id
            && let Some(d) = f.downloads.get(&did)
            // A completed download whose old file was not replaced yet is still upgrading.
            && !matches!(d.state, DownloadState::Failed | DownloadState::Removed)
        {
            f.upgrading.entry(sid).or_default().insert(ep, did);
        }
        f.last_upgrade.entry(sid).or_default().insert(ep, row);
    }

    let mut out = Vec::new();
    for s in &series {
        let mut eps = BTreeSet::new();
        for m in [&f.disk, &f.active, &f.completed] {
            if let Some(m) = m.get(&s.id) {
                eps.extend(m.keys().copied());
            }
        }
        if let Some(m) = f.ledger.get(&s.id) {
            eps.extend(m.keys().copied());
        }
        for ep in eps {
            out.extend(f.episode(s, ep, now));
        }
    }
    Ok(out)
}

/// Collects the moves of one episode, chaining `from` through them.
struct Moves {
    series_id: i64,
    episode: u32,
    now: i64,
    cur: Option<EpisodeState>,
    out: Vec<Transition>,
}

impl Moves {
    fn mv(
        &mut self,
        to: EpisodeState,
        actor: &str,
        reason: String,
        dl: Option<i64>,
        file: Option<i64>,
        path: &str,
    ) {
        self.out.push(Transition {
            series_id: self.series_id,
            episode: self.episode,
            from: self.cur,
            to,
            actor: actor.to_owned(),
            reason,
            download_id: dl,
            local_file_id: file,
            local_path: path.to_owned(),
            at: self.now,
        });
        self.cur = Some(to);
    }
}

fn user_owned(s: Option<EpisodeState>) -> bool {
    matches!(
        s,
        Some(EpisodeState::Skipped | EpisodeState::Blocked | EpisodeState::Watched)
    )
}

impl Facts {
    /// The transitions of one episode.
    #[allow(clippy::too_many_lines)]
    fn episode(&self, s: &Series, ep: u32, now: i64) -> Vec<Transition> {
        use EpisodeState::{AcquiredRemoved, Downloading, OnDisk, Upgrading, Wanted, Watched};

        let rec = self.ledger.get(&s.id).and_then(|m| m.get(&ep));
        let cur = rec.and_then(|r| r.state);
        if user_owned(cur) {
            return Vec::new();
        }
        let mut m = Moves {
            series_id: s.id,
            episode: ep,
            now,
            cur,
            out: Vec::new(),
        };
        let rec_dl_id = rec.and_then(|r| r.download_id);
        let rec_file_id = rec.and_then(|r| r.local_file_id);
        let rec_path = rec.map_or("", |r| r.local_path.as_str());

        let mut lf = self
            .disk
            .get(&s.id)
            .and_then(|m| m.get(&ep))
            .and_then(|id| self.files.get(id));
        if let Some(file) = lf
            && rec.is_some_and(|r| uncounted(r, file))
        {
            lf = self.other_file(s.id, ep, file.id);
        }
        let rec_dl = rec_dl_id.and_then(|id| self.downloads.get(&id));
        let active = self.active.get(&s.id).and_then(|m| m.get(&ep)).copied();
        // A torrent client creates the files of a download before any data arrives, so a
        // file does not count while its download is active.
        if active.is_some()
            && m.cur == Some(Downloading)
            && rec_dl.is_none_or(|d| d.state != DownloadState::Completed)
        {
            lf = None;
        }

        if let Some(lf) = lf {
            let up = self.upgrading.get(&s.id).and_then(|m| m.get(&ep)).copied();
            let not_counted = rec_dl.filter(|d| {
                m.cur == Some(Downloading)
                    && (d.state == DownloadState::Failed
                        || d.state == DownloadState::Removed
                            && (d.error != VANISHED_ERROR || d.progress < 1.0))
            });
            if let Some(d) = not_counted {
                let what = if d.state == DownloadState::Failed {
                    "failed before it finished".to_owned()
                } else if d.error == VANISHED_ERROR {
                    format!("gone from the client at {}%", percent(d.progress))
                } else {
                    "removed before it finished".to_owned()
                };
                m.mv(
                    Wanted,
                    ACTOR_DISPATCH,
                    format!("{}: {what}; {} is not counted", self.title(d), lf.path),
                    Some(d.id),
                    Some(lf.id),
                    &lf.path,
                );
            } else if m.cur == Some(OnDisk)
                && let Some(up) = up
            {
                m.mv(
                    Upgrading,
                    ACTOR_DISPATCH,
                    format!("upgrading to {}", self.title_of(up)),
                    Some(up),
                    Some(lf.id),
                    &lf.path,
                );
            } else if m.cur == Some(Upgrading) && up.is_some() {
                if !self.holds(rec_file_id, s.id, ep) {
                    m.mv(
                        Upgrading,
                        "",
                        String::new(),
                        rec_dl_id,
                        Some(lf.id),
                        &lf.path,
                    );
                }
            } else if m.cur == Some(Upgrading) {
                let u = self.last_upgrade.get(&s.id).and_then(|m| m.get(&ep));
                if let Some(u) = u.filter(|u| u.state == "replaced") {
                    m.mv(
                        OnDisk,
                        ACTOR_LIBRARY,
                        format!("upgraded: {} replaced {}", lf.path, u.old_path),
                        u.download_id,
                        Some(lf.id),
                        &lf.path,
                    );
                } else {
                    let title = u.map_or("", |u| u.title.as_str());
                    let note = u.map_or("", |u| u.note.as_str());
                    m.mv(
                        OnDisk,
                        ACTOR_DISPATCH,
                        format!(
                            "upgrade {} not done ({}); kept {}",
                            or_unknown(title),
                            or_unknown(note),
                            lf.path
                        ),
                        rec_dl_id,
                        Some(lf.id),
                        &lf.path,
                    );
                }
            } else if m.cur == Some(OnDisk) {
                if !self.holds(rec_file_id, s.id, ep) {
                    // Renamed or replaced: follow the file.
                    m.mv(OnDisk, "", String::new(), rec_dl_id, Some(lf.id), &lf.path);
                }
            } else if allowed(m.cur, OnDisk, ACTOR_LIBRARY) {
                m.mv(
                    OnDisk,
                    ACTOR_LIBRARY,
                    format!("in the library: {}", lf.path),
                    rec_dl_id,
                    Some(lf.id),
                    &lf.path,
                );
            }
        } else if let Some(d) = active
            && m.cur != Some(Upgrading)
        {
            // An upgrading episode whose file is gone was deleted: handled below.
            if m.cur == Some(Downloading) {
                if rec_dl_id != Some(d) {
                    m.mv(Downloading, "", String::new(), Some(d), None, "");
                }
            } else if allowed(m.cur, Downloading, ACTOR_DISPATCH) {
                m.mv(
                    Downloading,
                    ACTOR_DISPATCH,
                    format!("downloading {}", self.title_of(d)),
                    Some(d),
                    None,
                    "",
                );
            }
        } else {
            match m.cur {
                Some(OnDisk | Upgrading) => {
                    if let Some(file) = rec_file_id.and_then(|id| self.files.get(&id)) {
                        m.mv(
                            Wanted,
                            ACTOR_LIBRARY,
                            format!(
                                "{} no longer counts as episode {ep} ({})",
                                file.path,
                                file_status(file)
                            ),
                            rec_dl_id,
                            rec_file_id,
                            rec_path,
                        );
                    } else {
                        // A row that is gone was deleted, unless the series was archived.
                        let reason = if s.archived {
                            REASON_ARCHIVED
                        } else {
                            REASON_REMOVED_BY_USER
                        };
                        m.mv(
                            AcquiredRemoved,
                            ACTOR_LIBRARY,
                            reason.to_owned(),
                            rec_dl_id,
                            None,
                            rec_path,
                        );
                    }
                }
                Some(Downloading) => match rec_dl {
                    None => m.mv(
                        Wanted,
                        ACTOR_DISPATCH,
                        "its download is gone".to_owned(),
                        None,
                        None,
                        "",
                    ),
                    Some(d) if d.state == DownloadState::Completed => m.mv(
                        AcquiredRemoved,
                        ACTOR_DISPATCH,
                        format!(
                            "downloaded {}, but the library has no file for it",
                            self.title(d)
                        ),
                        Some(d.id),
                        None,
                        "",
                    ),
                    Some(d)
                        if matches!(d.state, DownloadState::Failed | DownloadState::Removed) =>
                    {
                        m.mv(
                            Wanted,
                            ACTOR_DISPATCH,
                            format!("{}: {}", self.title(d), or_unknown(&d.error)),
                            Some(d.id),
                            None,
                            "",
                        );
                    }
                    Some(_) => {}
                },
                None => {
                    if let Some(&d) = self.completed.get(&s.id).and_then(|m| m.get(&ep)) {
                        m.mv(
                            AcquiredRemoved,
                            ACTOR_DISPATCH,
                            format!(
                                "downloaded {}, but the library has no file for it",
                                self.title_of(d)
                            ),
                            Some(d),
                            None,
                            "",
                        );
                    }
                }
                // Other states have no file or download to follow.
                _ => {}
            }
        }

        if m.cur == Some(AcquiredRemoved) && s.progress >= i64::from(ep) && ep > 0 {
            let (dl, file, path) = match m.out.last() {
                Some(t) => (t.download_id, t.local_file_id, t.local_path.clone()),
                None => (rec_dl_id, rec_file_id, rec_path.to_owned()),
            };
            m.mv(
                Watched,
                ACTOR_LIST,
                format!("watched (list progress {})", s.progress),
                dl,
                file,
                &path,
            );
        }
        m.out
    }

    /// The present file with the lowest id other than `skip` that holds the episode.
    fn other_file(&self, series_id: i64, ep: u32, skip: i64) -> Option<&LocalFile> {
        self.files
            .values()
            .find(|lf| lf.id != skip && self.holds(Some(lf.id), series_id, ep))
    }

    /// Whether the file with id `id` is present and holds the episode.
    fn holds(&self, id: Option<i64>, series_id: i64, ep: u32) -> bool {
        id.and_then(|id| self.files.get(&id))
            .is_some_and(|lf| lf.series_id == Some(series_id) && lf.whole_episodes().contains(&ep))
    }

    fn title(&self, d: &Download) -> String {
        match self.titles.get(&d.id) {
            Some(t) if !t.is_empty() => t.clone(),
            _ => format!("torrent {}", d.info_hash),
        }
    }

    fn title_of(&self, id: i64) -> String {
        match self.downloads.get(&id) {
            Some(d) => self.title(d),
            None => String::new(),
        }
    }
}

/// Whether `lf` is the file an unfinished download left behind when the episode went back to
/// wanted, unchanged since.
fn uncounted(rec: &EpisodeRecord, lf: &LocalFile) -> bool {
    rec.state == Some(EpisodeState::Wanted)
        && rec.actor == ACTOR_DISPATCH
        && rec.local_file_id == Some(lf.id)
        && lf.mtime <= rec.updated_at
}

/// `floor(progress * 100 + 1e-9)` as a whole percentage.
#[allow(clippy::cast_possible_truncation)]
fn percent(progress: f64) -> i64 {
    (progress * 100.0 + 1e-9).floor() as i64
}

fn file_status(lf: &LocalFile) -> String {
    if lf.status == FileStatus::Present {
        return "identified differently".to_owned();
    }
    let mut s = lf.status.as_str().to_owned();
    if !lf.reason.is_empty() {
        s.push_str(": ");
        s.push_str(&lf.reason);
    }
    s
}

fn or_unknown(s: &str) -> &str {
    if s.is_empty() { "unknown" } else { s }
}
