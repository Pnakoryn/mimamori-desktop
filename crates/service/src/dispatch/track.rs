//! Track (#109, step 9), ported from mimamori v0.1.0 `internal/dispatch/track.go` (`Track`,
//! `update`, `sameRow`) and `lockGroup` of `dispatch.go`: each pass brings `downloads` in line
//! with the engine. It adopts our torrents without a row, finishes completed ones (rescan of
//! the series, the group lock of its first completion), records failures, removes downloads
//! that made no progress for the stall timeout (with their partial files) and marks vanished
//! ones removed. Moving out of a download folder, organise, the layout and upgrades are not
//! ported (features dropped in #109).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::PoisonError;

use mimamori_core::recognition;
use mimamori_core::release;
use mimamori_core::rules::LockOrigin;

use super::{
    DEFAULT_STALL_TIMEOUT, Dispatcher, Error, LOCK, VANISH_GRACE, index_torrents, state_of, whole,
};
use crate::engine::{self, TorrentStatus};
use crate::ledger::{self, Transition};
use crate::library;
use crate::store::{self, Download, DownloadState, Store};

/// The outcome of a track pass (Go `TrackReport`). The lists hold lower-cased info hashes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackReport {
    /// Our torrents without a row, now recorded.
    pub adopted: Vec<String>,
    /// Finished; the series was rescanned.
    pub completed: Vec<String>,
    /// Removed after the stall timeout without progress.
    pub stalled: Vec<String>,
    /// The engine reports an error.
    pub failed: Vec<String>,
    /// No longer in the engine.
    pub vanished: Vec<String>,
    /// Problems that did not stop the pass (a rescan or removal retried next pass).
    pub errors: Vec<String>,
    /// The episode transitions the pass caused.
    pub ledger: Vec<Transition>,
}

impl TrackReport {
    /// Whether the pass changed any download (Go `changed`).
    #[must_use]
    pub fn changed(&self) -> bool {
        !(self.adopted.is_empty()
            && self.completed.is_empty()
            && self.stalled.is_empty()
            && self.failed.is_empty()
            && self.vanished.is_empty())
    }
}

/// Rescans one series after a download of it completed.
pub trait Rescanner {
    /// Rescans the series' folders.
    ///
    /// # Errors
    /// Whatever the scan fails with; Track records it and retries next pass.
    fn scan_series(&mut self, st: &mut Store, series_id: i64) -> Result<(), store::Error>;
}

/// The library scan as a rescanner (`library::scan_series`, not full).
pub struct LibraryRescan<'e> {
    pub engine: &'e mut recognition::Engine,
    pub options: library::Options,
    pub now: i64,
}

impl Rescanner for LibraryRescan<'_> {
    fn scan_series(&mut self, st: &mut Store, series_id: i64) -> Result<(), store::Error> {
        library::scan_series(st, self.engine, &self.options, series_id, false, self.now).map(|_| ())
    }
}

impl Dispatcher<'_> {
    /// Brings `downloads` in line with the engine (Go `Track`). Fails only when the engine
    /// cannot be listed (nothing changes then), a row cannot be read or written, or the
    /// reconcile fails.
    ///
    /// # Errors
    /// `Error::List`, `Error::Store`, `Error::Ledger`.
    pub fn track(
        &self,
        st: &mut Store,
        mut rescan: Option<&mut dyn Rescanner>,
    ) -> Result<TrackReport, Error> {
        let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let ts = self.engine.list().map_err(Error::List)?;
        let mut rows = store::list_downloads(st.conn())?;
        let have: BTreeSet<String> = rows.iter().map(|r| r.info_hash.to_lowercase()).collect();
        let now = self.opts.now_secs();
        let mut rep = TrackReport::default();

        // Adopt torrents we added but never recorded (a crash between add and the write).
        for t in &ts {
            let h = t.hash.to_lowercase();
            let Some(sid) = t.series_id else { continue };
            if have.contains(&h) || store::get_series_row(st.conn(), sid).is_err() {
                continue;
            }
            let (ep_from, ep_to) = match release::parse(&t.name).episodes {
                Some(e) => (Some(whole(e.first)), Some(whole(e.last))),
                None => (None, None),
            };
            let row = Download {
                id: 0,
                info_hash: h.clone(),
                series_id: Some(sid),
                ep_from,
                ep_to,
                episodes: None,
                client_id: t.hash.clone(),
                save_path: t.save_path.clone(),
                state: DownloadState::Queued,
                added_at: now,
                finished_at: None,
                stalled_since: None,
                error: String::new(),
                progress: 0.0,
            };
            store::upsert_download(st.conn(), &row)?;
            rep.adopted.push(h);
            rows.push(row);
        }

        // The torrents of each series that did not fail: the first completion locks the group.
        let mut by_name: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        for t in &ts {
            if let Some(sid) = t.series_id
                && t.state != engine::State::Failed
            {
                by_name.entry(sid).or_default().push(t.name.clone());
            }
        }

        let live = index_torrents(ts);
        for row in rows {
            if !matches!(
                row.state,
                DownloadState::Queued | DownloadState::Downloading | DownloadState::Stalled
            ) {
                continue;
            }
            let h = row.info_hash.to_lowercase();
            let Some(t) = live.get(&h) else {
                if now - row.added_at < VANISH_GRACE {
                    continue;
                }
                let mut row = row;
                row.state = DownloadState::Removed;
                ledger::VANISHED_ERROR.clone_into(&mut row.error);
                row.stalled_since = None;
                store::upsert_download(st.conn(), &row)?;
                rep.vanished.push(h);
                continue;
            };
            let names = row
                .series_id
                .and_then(|sid| by_name.get(&sid))
                .map_or(&[][..], Vec::as_slice);
            self.update(st, row, t, names, now, rescan.as_deref_mut(), &mut rep)?;
        }
        if rep.changed() {
            rep.ledger = ledger::reconcile(st, now).map_err(Error::Ledger)?;
        }
        Ok(rep)
    }

    /// Applies the engine's view `t` to one active row (Go `update` without move, organise
    /// and layout). `names` are the names of the series' torrents (for the group lock).
    #[allow(clippy::too_many_arguments)]
    fn update<'r>(
        &self,
        st: &mut Store,
        mut row: Download,
        t: &TorrentStatus,
        names: &[String],
        now: i64,
        rescan: Option<&mut (dyn Rescanner + 'r)>,
        rep: &mut TrackReport,
    ) -> Result<(), Error> {
        let h = row.info_hash.to_lowercase();
        let before = row.clone();
        row.save_path.clone_from(&t.save_path);
        let prev = row.progress;
        row.progress = t.progress;
        match t.state {
            engine::State::Completed => {
                row.progress = 1.0;
                if let (Some(sid), Some(r)) = (row.series_id, rescan)
                    && let Err(e) = r.scan_series(st, sid)
                {
                    // The row stays active, so the rescan is retried on the next pass; it
                    // keeps progress 1 in case the torrent vanishes before then.
                    rep.errors.push(format!("rescan series {sid}: {e}"));
                    return save(st, &before, &row);
                }
                row.state = DownloadState::Completed;
                row.finished_at = Some(now);
                row.stalled_since = None;
                row.error.clear();
                rep.completed.push(h);
                if let Some(sid) = row.series_id {
                    lock_group(st, sid, t, names, now);
                }
            }
            engine::State::Failed => {
                row.state = DownloadState::Failed;
                row.finished_at = Some(now);
                row.stalled_since = None;
                row.error = if t.error.is_empty() {
                    "the client reports an error".to_owned()
                } else {
                    t.error.clone()
                };
                rep.failed.push(h);
            }
            s => {
                row.state = state_of(s);
                // The clock runs while the download makes no progress; seeds alone do not
                // reset it. A download the engine queues or the owner paused is waiting.
                let waiting = s == engine::State::Queued || t.stopped;
                let timeout = if self.opts.stall_timeout > 0 {
                    self.opts.stall_timeout
                } else {
                    DEFAULT_STALL_TIMEOUT
                };
                match row.stalled_since {
                    _ if waiting || t.progress > prev => row.stalled_since = None,
                    None => row.stalled_since = Some(now),
                    Some(since) if now - since >= timeout => {
                        // The partial files are of no use: nothing resumes them, so they go too.
                        if let Err(e) = self.engine.remove(&t.hash, true) {
                            rep.errors.push(format!("remove stalled {h}: {e}"));
                        } else {
                            row.state = DownloadState::Removed;
                            row.error =
                                format!("stalled: no progress for {}", go_minutes(now - since));
                            rep.stalled.push(h);
                        }
                    }
                    Some(_) => {}
                }
            }
        }
        save(st, &before, &row)
    }
}

/// Writes `row` unless it is the same as `before` (Go `sameRow`).
fn save(st: &Store, before: &Download, row: &Download) -> Result<(), Error> {
    if same_row(before, row) {
        return Ok(());
    }
    store::upsert_download(st.conn(), row)?;
    Ok(())
}

#[allow(clippy::float_cmp)] // Go compares the progress exactly
fn same_row(a: &Download, b: &Download) -> bool {
    a.state == b.state
        && a.save_path == b.save_path
        && a.error == b.error
        && a.progress == b.progress
        && a.stalled_since.is_none() == b.stalled_since.is_none()
        && a.finished_at.is_none() == b.finished_at.is_none()
}

/// Locks the series to a group when its first download completes (Go `lockGroup`): the group
/// most of `names` are from (counted case-insensitively), on a tie the group of the completed
/// torrent `t`. Nothing when the series has a lock row (an `unlocked` one counts) or it cannot
/// be read; no parsed group locks nothing; a write error is ignored (Go logs it).
fn lock_group(st: &Store, series_id: i64, t: &TorrentStatus, names: &[String], now: i64) {
    if !matches!(store::group_lock(st.conn(), series_id), Ok(None)) {
        return;
    }
    let group_of = |n: &str| release::parse(n).group.trim().to_owned();
    let mut group = group_of(&t.name);
    let groups: Vec<String> = names.iter().map(|n| group_of(n)).collect();
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for g in groups.iter().filter(|g| !g.is_empty()) {
        *count.entry(g.to_lowercase()).or_default() += 1;
    }
    let mut best = count.get(&group.to_lowercase()).copied().unwrap_or(0);
    for g in &groups {
        let c = count.get(&g.to_lowercase()).copied().unwrap_or(0);
        if !g.is_empty() && c > best {
            group.clone_from(g);
            best = c;
        }
    }
    if group.is_empty() {
        return;
    }
    let _ = store::lock_group_if_unset(st.conn(), series_id, &group, LockOrigin::Download, now);
}

/// Go's `time.Duration.Round(time.Minute).String()` for whole seconds: rounded to the
/// minute (halves away from zero), `0s` or `{h}h{m}m0s` with the hours only above 0.
#[must_use]
pub fn go_minutes(secs: i64) -> String {
    let neg = secs < 0;
    let a = secs.unsigned_abs();
    let mins = (a + 30) / 60;
    if mins == 0 {
        return "0s".to_owned();
    }
    let sign = if neg { "-" } else { "" };
    let (h, m) = (mins / 60, mins % 60);
    if h > 0 {
        format!("{sign}{h}h{m}m0s")
    } else {
        format!("{sign}{m}m0s")
    }
}
