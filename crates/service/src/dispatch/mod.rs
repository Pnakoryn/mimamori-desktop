//! Dispatch (#109, step 9), ported from mimamori v0.1.0 `internal/dispatch` (`dispatch.go`,
//! the queue half of `queue.go`): the planner's picks go to the built-in engine (mode "auto")
//! or to the ask list (mode "ask"), each recorded in `downloads`, and the episode ledger is
//! reconciled after.
//!
//! Dispatch is idempotent: a hash with a download row (other than a completed one asked for
//! again) is never added twice; a torrent the engine holds without a row is adopted. A paused
//! (low space) or ask-mode dispatch makes no engine call at all.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use mimamori_core::rules::Verdict;
use rusqlite::Connection;
use serde_json::Value;

use crate::anilist::Now;
use crate::diskguard;
use crate::engine::{self, AddRequest, Source, TorrentEngine, TorrentStatus};
use crate::ledger::{self, Transition};
use crate::library;
use crate::planner::{Decision, Pick, Plan};
use crate::source::gourl::query_escape;
use crate::store::{self, Download, DownloadState, Store};

mod queue;
mod track;

pub use queue::overlaps;
pub use track::{LibraryRescan, Rescanner, TrackReport, go_minutes};

/// How long a download may stay without progress, in seconds (Go `DefaultStallTimeout`).
pub const DEFAULT_STALL_TIMEOUT: i64 = 6 * 3600;
/// How long a queued pick waits for a decision, in seconds (Go `DefaultApprovalExpiry`).
pub const DEFAULT_APPROVAL_EXPIRY: i64 = 7 * 86_400;
/// How long a freshly added torrent may be missing from the engine's list before it counts
/// as removed by hand, in seconds (Go `vanishGrace`).
pub const VANISH_GRACE: i64 = 120;
/// The series folder name (Go's `folder_template` default).
pub const DEFAULT_FOLDER_TEMPLATE: &str = "{title_romaji}";
/// `"ask"` (the default) or `"auto"`.
pub const SETTING_MODE: &str = "downloads.mode";
/// Integer seconds above 0.
pub const SETTING_STALL_TIMEOUT: &str = "downloads.stall_timeout";
/// Integer seconds above 0.
pub const SETTING_APPROVAL_EXPIRY: &str = "approval.expiry";

/// Serialises the state-changing passes (dispatch, track, approve, grab) process-wide (Go `mu`).
pub static LOCK: Mutex<()> = Mutex::new(());

/// What a dispatch works with.
#[derive(Clone)]
pub struct Options {
    /// Mode "ask": queue the picks for approval, never call the engine.
    pub queue: bool,
    /// Seconds a queued pick waits (not above 0: `DEFAULT_APPROVAL_EXPIRY`).
    pub approval_expiry: i64,
    /// Seconds a download may stay without progress.
    pub stall_timeout: i64,
    pub folder_template: String,
    pub now: Now,
}

impl Options {
    /// The options from the settings (Go `OptionsFrom`); a missing key or `null` is the
    /// default.
    ///
    /// # Errors
    /// `Error::Json` for a value of the wrong JSON type, `Error::Invalid` for one out of range,
    /// `Error::Sqlite` on query failure.
    pub fn read(c: &Connection, now: Now) -> Result<Options, store::Error> {
        let queue = match setting::<String>(c, SETTING_MODE)?.as_deref() {
            None | Some("ask") => true,
            Some("auto") => false,
            Some(_) => {
                return Err(store::Error::Invalid(
                    "downloads.mode: must be \"ask\" or \"auto\"".to_owned(),
                ));
            }
        };
        Ok(Options {
            queue,
            approval_expiry: seconds(c, SETTING_APPROVAL_EXPIRY, DEFAULT_APPROVAL_EXPIRY)?,
            stall_timeout: seconds(c, SETTING_STALL_TIMEOUT, DEFAULT_STALL_TIMEOUT)?,
            folder_template: DEFAULT_FOLDER_TEMPLATE.to_owned(),
            now,
        })
    }

    fn now_secs(&self) -> i64 {
        i64::try_from((self.now)().as_secs()).unwrap_or(i64::MAX)
    }
}

fn setting<T: serde::de::DeserializeOwned>(
    c: &Connection,
    key: &str,
) -> Result<Option<T>, store::Error> {
    match store::get_setting(c, key)? {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(serde_json::from_value::<Option<T>>(v)?),
    }
}

fn seconds(c: &Connection, key: &str, default: i64) -> Result<i64, store::Error> {
    match setting::<i64>(c, key)? {
        None => Ok(default),
        Some(n) if n > 0 => Ok(n),
        Some(_) => Err(store::Error::Invalid(format!(
            "{key}: must be more than 0 seconds"
        ))),
    }
}

/// What dispatch did with one pick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Handed to the engine.
    Added,
    /// The engine had it already; only recorded.
    Adopted,
    /// Already tracked or queued.
    Skipped,
    /// Ask mode: waits in the ask list.
    Queued,
    /// Free space is low: nothing added or queued.
    Paused,
    Failed,
}

impl Action {
    /// Go's text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Added => "added",
            Action::Adopted => "adopted",
            Action::Skipped => "skipped",
            Action::Queued => "queued",
            Action::Paused => "paused",
            Action::Failed => "failed",
        }
    }
}

/// The outcome for one pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub series_id: i64,
    pub series_title: String,
    /// The release's title.
    pub title: String,
    /// Lower-cased.
    pub info_hash: String,
    pub action: Action,
    /// The series folder, or the adopted torrent's path; empty otherwise.
    pub save_path: String,
    pub err: Option<String>,
    /// The ask-list entry of a queued pick (also one queued before).
    pub approval_id: Option<i64>,
}

/// The outcome of a dispatch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub entries: Vec<Entry>,
    /// Why nothing was added or queued (low space); empty otherwise.
    pub paused: String,
    /// The episode transitions the new downloads caused.
    pub ledger: Vec<Transition>,
}

impl Report {
    /// How many entries have the action.
    #[must_use]
    pub fn count(&self, a: Action) -> usize {
        self.entries.iter().filter(|e| e.action == a).count()
    }
}

/// A dispatch failure; a failed pick is in its entry instead.
#[derive(Debug)]
pub enum Error {
    Store(store::Error),
    List(engine::Error),
    Ledger(store::Error),
    /// A text as it is.
    Add(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Store(e) => e.fmt(f),
            Error::List(e) => write!(f, "dispatch: list client: {e}"),
            Error::Ledger(e) => write!(f, "dispatch: episode ledger: {e}"),
            Error::Add(t) => f.write_str(t),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(e) | Error::Ledger(e) => Some(e),
            Error::List(e) => Some(e),
            Error::Add(_) => None,
        }
    }
}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Store(e)
    }
}

/// Hands picks to the engine or the ask list.
pub struct Dispatcher<'a> {
    pub engine: &'a dyn TorrentEngine,
    /// The free-space guard (`None`: no guard).
    pub guard: Option<&'a diskguard::Guard>,
    pub opts: Options,
}

/// What `add` hands to the engine: a pick, or an approved ask-list entry (Go `addTarget`).
struct AddTarget {
    series_id: i64,
    title: String,
    link: String,
    /// The release's source (kept for parity with Go; the engine adds the link itself).
    #[allow(dead_code)]
    source: String,
    /// The episode range the download records.
    from: Option<u32>,
    to: Option<u32>,
    /// The episodes the download is for; the row keeps them when fewer than the range.
    episodes: Vec<u32>,
    /// The pick's reasons, for the decision of a failure.
    reasons: Vec<String>,
}

impl AddTarget {
    fn of(p: &Pick) -> AddTarget {
        let (from, to) = episode_range(p);
        AddTarget {
            series_id: p.series_id,
            title: p.release.title.clone(),
            link: p.release.link.clone(),
            source: p.release.source.clone(),
            from,
            to,
            episodes: p.episodes.clone(),
            reasons: p.reasons.clone(),
        }
    }
}

/// The new entry of a pick.
fn entry_of(p: &Pick) -> Entry {
    Entry {
        series_id: p.series_id,
        series_title: p.series_title.clone(),
        title: p.release.title.clone(),
        info_hash: p.release.info_hash.to_lowercase(),
        action: Action::Skipped,
        save_path: String::new(),
        err: None,
        approval_id: None,
    }
}

impl Dispatcher<'_> {
    /// Carries out the picks of `plan` (Go `Dispatch`). `run_id` is the run the decisions
    /// belong to; the plan's decisions are stored for it unless it is 0. A failed pick is in
    /// its entry and does not stop the others.
    ///
    /// # Errors
    /// `Error::Store` when the decisions or downloads cannot be read or written,
    /// `Error::List` when the engine cannot be listed, `Error::Ledger` when the reconcile
    /// fails.
    pub fn dispatch(&self, st: &mut Store, run_id: i64, plan: &Plan) -> Result<Report, Error> {
        let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        if run_id != 0 {
            let ds = plan.decisions(run_id);
            st.transaction(|c| store::save_decisions(c, &ds))?;
        }
        let mut known: BTreeMap<String, Download> = store::list_downloads(st.conn())?
            .into_iter()
            .map(|d| (d.info_hash.to_lowercase(), d))
            .collect();
        let mut rep = Report::default();
        if let Some(g) = self.guard {
            let status = g.status(st.conn());
            if status.low {
                rep.paused = status.reason();
            }
        }
        let mut live = if !self.opts.queue && rep.paused.is_empty() && !plan.picks.is_empty() {
            index_torrents(self.engine.list().map_err(Error::List)?)
        } else {
            BTreeMap::new()
        };
        let mut added = false;
        for p in &plan.picks {
            let e = self.dispatch_one(st, run_id, p, &rep.paused, &mut known, &mut live);
            added |= matches!(e.action, Action::Added | Action::Adopted);
            rep.entries.push(e);
        }
        if added {
            rep.ledger = ledger::reconcile(st, self.opts.now_secs()).map_err(Error::Ledger)?;
        }
        Ok(rep)
    }

    /// One pick of `dispatch`.
    fn dispatch_one(
        &self,
        st: &mut Store,
        run_id: i64,
        p: &Pick,
        paused: &str,
        known: &mut BTreeMap<String, Download>,
        live: &mut BTreeMap<String, TorrentStatus>,
    ) -> Entry {
        let mut e = entry_of(p);
        let hash = e.info_hash.clone();
        let prev = known.get(&hash).cloned();
        if hash.is_empty() {
            e.action = Action::Failed;
            e.err = Some("release has no info hash".to_owned());
        } else if prev
            .as_ref()
            .is_some_and(|d| d.state != DownloadState::Completed)
        {
            e.action = Action::Skipped;
        } else if !paused.is_empty() {
            pause(st, run_id, &mut e, &p.reasons, paused);
        } else if self.opts.queue {
            self.enqueue(st, run_id, p, &mut e);
        } else {
            let t = AddTarget::of(p);
            self.add(st, run_id, &t, &hash, live, prev.as_ref(), &mut e);
            if e.action != Action::Failed {
                known.insert(hash.clone(), queued_marker(&hash, self.opts.now_secs()));
            }
        }
        e
    }

    /// Adds one target, or adopts it when the engine holds it already (Go `add`). `again` is
    /// the download row of the same hash the add replaces (a completed download asked for
    /// again, or a failed one): its files are this download's own, so the engine may reuse
    /// them. A listed torrent of the hash is removed first (files kept) when it is a refusal
    /// or `again` is completed; any other listed one is adopted.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &self,
        st: &mut Store,
        run_id: i64,
        t: &AddTarget,
        hash: &str,
        live: &mut BTreeMap<String, TorrentStatus>,
        again: Option<&Download>,
        e: &mut Entry,
    ) {
        let now = self.opts.now_secs();
        let mut row = Download {
            id: 0,
            info_hash: hash.to_owned(),
            series_id: Some(t.series_id),
            ep_from: t.from,
            ep_to: t.to,
            episodes: None,
            client_id: String::new(),
            save_path: String::new(),
            state: DownloadState::Queued,
            added_at: now,
            finished_at: None,
            stalled_since: None,
            error: String::new(),
            progress: 0.0,
        };
        if let (Some(from), Some(to)) = (t.from, t.to)
            && !t.episodes.is_empty()
            && i64::try_from(t.episodes.len()).unwrap_or(i64::MAX)
                < i64::from(to) - i64::from(from) + 1
        {
            row.episodes = Some(t.episodes.clone());
        }

        let completed = again.is_some_and(|d| d.state == DownloadState::Completed);
        if let Some(tor) = live.get(hash)
            && (tor.refused() || completed)
        {
            if let Err(err) = self.engine.remove(&tor.hash, false) {
                let text = format!("remove the finished torrent before adding it again: {err}");
                fail(st, run_id, e, &t.reasons, text);
                return;
            }
            live.remove(hash);
        }
        if let Some(tor) = live.get(hash) {
            e.action = Action::Adopted;
            e.save_path.clone_from(&tor.save_path);
            row.client_id.clone_from(&tor.hash);
            row.save_path.clone_from(&tor.save_path);
            row.state = match state_of(tor.state) {
                // Track does the completion of a finished torrent.
                DownloadState::Completed => DownloadState::Queued,
                s => s,
            };
        } else {
            let dir = match library::ensure_folder(st, &self.opts.folder_template, t.series_id, now)
            {
                Ok(d) => d,
                Err(err) => {
                    let text = format!("series folder: {}", folder_error(&err));
                    fail(st, run_id, e, &t.reasons, text);
                    return;
                }
            };
            let link = if t.link.is_empty() {
                magnet(hash, &t.title)
            } else {
                t.link.clone()
            };
            let req = AddRequest {
                info_hash: hash.to_owned(),
                source: Source::Link(link),
                save_path: dir.clone(),
                series_id: Some(t.series_id),
                paused: false,
                reuse_files: again.is_some(),
            };
            if let Err(err) = self.engine.add(&req) {
                fail(st, run_id, e, &t.reasons, format!("add to client: {err}"));
                return;
            }
            let dir = dir.display().to_string();
            e.action = Action::Added;
            e.save_path.clone_from(&dir);
            hash.clone_into(&mut row.client_id);
            row.save_path = dir;
        }
        if again.is_some() {
            if let Err(err) = store::redownload_download(st.conn(), &row) {
                e.err = Some(format!("record download: {}", store_text(&err)));
            }
        } else if let Err(err) = store::upsert_download(st.conn(), &row) {
            e.err = Some(format!(
                "record download (recovered by tag on the next run): {}",
                store_text(&err)
            ));
        }
    }
}

/// Records a pick not added or queued because free space is low (Go `pause`).
fn pause(st: &Store, run_id: i64, e: &mut Entry, reasons: &[String], why: &str) {
    e.action = Action::Paused;
    skip_decision(st, run_id, e, reasons, &format!("not dispatched: {why}"));
}

/// Fails a pick with `text` (Go `fail`); with a run its decision becomes skipped with the
/// text as the last reason. A failure to store it is ignored.
fn fail(st: &Store, run_id: i64, e: &mut Entry, reasons: &[String], text: String) {
    e.action = Action::Failed;
    skip_decision(st, run_id, e, reasons, &format!("not dispatched: {text}"));
    e.err = Some(text);
}

/// The skipped decision of a pick not dispatched; nothing without a run.
fn skip_decision(st: &Store, run_id: i64, e: &Entry, reasons: &[String], last: &str) {
    if run_id == 0 {
        return;
    }
    let mut reasons = reasons.to_vec();
    reasons.push(last.to_owned());
    let d = Decision {
        run_id,
        info_hash: e.info_hash.to_lowercase(),
        series_id: Some(e.series_id),
        verdict: Verdict::Skipped,
        reasons,
    };
    // Go logs the failure and goes on.
    let _ = store::save_decisions(st.conn(), &[d]);
}

/// The row a hash is known by once added in this pass: queued, so a later pick of it skips.
fn queued_marker(hash: &str, now: i64) -> Download {
    Download {
        id: 0,
        info_hash: hash.to_owned(),
        series_id: None,
        ep_from: None,
        ep_to: None,
        episodes: None,
        client_id: String::new(),
        save_path: String::new(),
        state: DownloadState::Queued,
        added_at: now,
        finished_at: None,
        stalled_since: None,
        error: String::new(),
        progress: 0.0,
    }
}

/// A store error in Go's words (`store.ErrNotFound` is `store: not found`).
fn store_text(e: &store::Error) -> String {
    match e {
        store::Error::NotFound => "store: not found".to_owned(),
        e => e.to_string(),
    }
}

/// An `ensure_folder` error with Go's `library: ensure folder: ` wrap.
fn folder_error(e: &store::Error) -> String {
    match e {
        store::Error::Other(m) => m.clone(),
        e => format!("library: ensure folder: {}", store_text(e)),
    }
}

/// The magnet link of a release without a link (Go `addRequest`); the hash as given.
#[must_use]
pub fn magnet(info_hash: &str, title: &str) -> String {
    format!("magnet:?xt=urn:btih:{info_hash}&dn={}", query_escape(title))
}

/// The whole-episode range a download holds (Go `episodeRange`): the full range of a batch,
/// the wanted episodes of a single, else the matched range; `(None, None)` without any.
#[must_use]
pub fn episode_range(p: &Pick) -> (Option<u32>, Option<u32>) {
    if p.batch
        && let Some(r) = &p.matched.episodes
    {
        return (Some(whole(r.first)), Some(whole(r.last)));
    }
    if let (Some(lo), Some(hi)) = (p.episodes.iter().min(), p.episodes.iter().max()) {
        return (Some(*lo), Some(*hi));
    }
    if let Some(r) = &p.matched.episodes {
        return (Some(whole(r.first)), Some(whole(r.last)));
    }
    (None, None)
}

/// Go's `int(f)`: toward zero.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Go's int(float64)
fn whole(f: f64) -> u32 {
    f as u32
}

/// The listed torrents by lower-cased hash (Go `indexTorrents`).
fn index_torrents(ts: Vec<TorrentStatus>) -> BTreeMap<String, TorrentStatus> {
    ts.into_iter().map(|t| (t.hash.to_lowercase(), t)).collect()
}

/// The download state of an engine state (Go `stateOf`).
fn state_of(s: engine::State) -> DownloadState {
    match s {
        engine::State::Downloading => DownloadState::Downloading,
        engine::State::Completed => DownloadState::Completed,
        engine::State::Stalled => DownloadState::Stalled,
        engine::State::Failed => DownloadState::Failed,
        engine::State::Queued => DownloadState::Queued,
    }
}
