//! The managed engine (#109, step 9): one `TorrentEngine` over the inner (librqbit) engine that
//! keeps what librqbit does not: the series of a torrent, the owner's pause, the max-active
//! queue, the upload totals and the completion time. Ported from mimamori v0.1.0
//! `internal/client/embedded` (`adapter.go` settings, `engine.go` `restore`, `Add`,
//! `setStopped`, `removeLocked`) and `internal/store/embedded.go`.
//!
//! Lock order: `state`, then `store`; the store lock is never held across a call of `inner`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use mimamori_core::engine::{
    DEFAULT_MAX_ACTIVE, DEFAULT_SEED_RATIO, DEFAULT_SEED_TIME, FINISHED_EVERY, SAVE_EVERY,
    STALL_AFTER, SeedLimits, Slot, held, may_download, seeding_done, stall_due, uploaded_delta,
};
use mimamori_core::gates::quote;
use rusqlite::Connection;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::librqbit::LibrqbitOptions;
use super::{AddRequest, Error, Limits, Source, State, TorrentEngine, TorrentStatus};
use crate::anilist::Now;
use crate::store::{self, DownloadState, EngineTorrent, Store};

pub const SETTING_MAX_ACTIVE: &str = "engine.max_active";
pub const SETTING_SEED_RATIO: &str = "engine.seed_ratio";
pub const SETTING_SEED_TIME: &str = "engine.seed_time";
pub const SETTING_SEED_ACTION: &str = "engine.seed_action";
pub const SETTING_LISTEN_PORT: &str = "engine.listen_port";
pub const SETTING_UPNP: &str = "engine.upnp";
pub const SETTING_DHT: &str = "engine.dht";
pub const SETTING_DOWNLOAD_LIMIT: &str = "engine.download_limit";
pub const SETTING_UPLOAD_LIMIT: &str = "engine.upload_limit";

/// What a torrent does once it has seeded enough.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedAction {
    /// Remove it from the engine; the files stay.
    Remove,
    /// Stop it and keep it listed.
    Stop,
}

impl SeedAction {
    #[must_use]
    pub fn parse(s: &str) -> Option<SeedAction> {
        match s {
            "remove" => Some(SeedAction::Remove),
            "stop" => Some(SeedAction::Stop),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SeedAction::Remove => "remove",
            SeedAction::Stop => "stop",
        }
    }
}

/// The engine's settings (the `engine.*` keys of the settings table).
#[derive(Clone, Debug, PartialEq)]
pub struct EngineSettings {
    /// Torrents downloading at once; 0 is no limit.
    pub max_active: u32,
    /// 0 is no limit.
    pub seed_ratio: f64,
    /// Seconds after completion; 0 is no limit.
    pub seed_time: i64,
    pub seed_action: SeedAction,
    pub listen_port: u16,
    pub upnp: bool,
    pub dht: bool,
    /// Bytes per second; 0 is unlimited.
    pub download_limit: u64,
    pub upload_limit: u64,
}

impl Default for EngineSettings {
    fn default() -> Self {
        EngineSettings {
            max_active: DEFAULT_MAX_ACTIVE,
            seed_ratio: DEFAULT_SEED_RATIO,
            seed_time: DEFAULT_SEED_TIME,
            seed_action: SeedAction::Remove,
            listen_port: 6881,
            upnp: true,
            dht: true,
            download_limit: 0,
            upload_limit: 0,
        }
    }
}

/// The value of `key`, `None` when missing or `null`; a value of the wrong type is `Json`.
fn read_key<T: DeserializeOwned>(c: &Connection, key: &str) -> Result<Option<T>, store::Error> {
    match store::get_setting(c, key)? {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v)
            .map(Some)
            .map_err(store::Error::Json),
    }
}

/// A non-negative integer key (0 is no limit).
fn read_count<T: TryFrom<i64>>(c: &Connection, key: &str, default: T) -> Result<T, store::Error> {
    let Some(n) = read_key::<i64>(c, key)? else {
        return Ok(default);
    };
    T::try_from(n)
        .map_err(|_| store::Error::Invalid(format!("{key}: must be 0 (no limit) or more")))
}

impl EngineSettings {
    /// Reads the settings; a missing or `null` key is its default.
    ///
    /// # Errors
    /// `store::Error::Json` for a value of the wrong type, `store::Error::Invalid` for one out
    /// of range, or a failed read.
    pub fn read(c: &Connection) -> Result<EngineSettings, store::Error> {
        let d = EngineSettings::default();
        let seed_ratio = read_key::<f64>(c, SETTING_SEED_RATIO)?.unwrap_or(d.seed_ratio);
        if seed_ratio < 0.0 {
            return Err(store::Error::Invalid(format!(
                "{SETTING_SEED_RATIO}: must be 0 (no limit) or more"
            )));
        }
        let listen_port = match read_key::<i64>(c, SETTING_LISTEN_PORT)? {
            None => d.listen_port,
            Some(n) => u16::try_from(n).map_err(|_| {
                store::Error::Invalid(format!("{SETTING_LISTEN_PORT}: {n} is not a port"))
            })?,
        };
        let seed_action = match read_key::<String>(c, SETTING_SEED_ACTION)? {
            None => d.seed_action,
            Some(s) => SeedAction::parse(&s).ok_or_else(|| {
                store::Error::Invalid(format!(
                    "{SETTING_SEED_ACTION}: {} is not stop or remove",
                    quote(&s)
                ))
            })?,
        };
        let seed_time = read_key::<i64>(c, SETTING_SEED_TIME)?.unwrap_or(d.seed_time);
        if seed_time < 0 {
            return Err(store::Error::Invalid(format!(
                "{SETTING_SEED_TIME}: must be 0 (no limit) or more"
            )));
        }
        Ok(EngineSettings {
            max_active: read_count(c, SETTING_MAX_ACTIVE, d.max_active)?,
            seed_ratio,
            seed_time,
            seed_action,
            listen_port,
            upnp: read_key(c, SETTING_UPNP)?.unwrap_or(d.upnp),
            dht: read_key(c, SETTING_DHT)?.unwrap_or(d.dht),
            download_limit: read_count(c, SETTING_DOWNLOAD_LIMIT, d.download_limit)?,
            upload_limit: read_count(c, SETTING_UPLOAD_LIMIT, d.upload_limit)?,
        })
    }

    /// The global speed limits.
    #[must_use]
    pub fn limits(&self) -> Limits {
        Limits {
            download_bps: self.download_limit,
            upload_bps: self.upload_limit,
        }
    }
}

impl LibrqbitOptions {
    /// The options the app runs with, from the settings: a changed port, `UPnP` or DHT applies at
    /// the next start.
    #[must_use]
    pub fn production(data_dir: PathBuf, s: &EngineSettings) -> LibrqbitOptions {
        LibrqbitOptions {
            data_dir,
            listen: SocketAddr::from((Ipv6Addr::UNSPECIFIED, s.listen_port)),
            upnp: s.upnp,
            dht: s.dht,
            trackers: true,
            local_discovery: true,
            persistence: true,
            limits: s.limits(),
            peers: Vec::new(),
        }
    }
}

/// How a `ManagedEngine` starts.
pub struct ManagedOptions {
    pub settings: EngineSettings,
    /// Read as Unix seconds.
    pub now: Now,
}

/// What the engine keeps in memory about one torrent.
#[derive(Clone, Copy, Debug, Default)]
struct Tracked {
    /// The queue holds it back (not stopped by the owner).
    held: bool,
    /// The upload total: the row's plus what the inner engine counted since; `None` before the
    /// first tick.
    total: Option<u64>,
    /// The inner engine's upload counter at the last tick (0 after an add or start).
    last_seen: u64,
    /// The last save of the totals by the tick, Unix seconds.
    saved_at: Option<i64>,
    /// Since when `have_bytes` stays at `idle_have`.
    idle_since: Option<Duration>,
    idle_have: u64,
    /// Since when no peer is connected.
    no_peers_since: Option<Duration>,
    /// The last stall nudge.
    announced_at: Option<Duration>,
    /// The last ask whether the dispatcher is done with it, Unix seconds.
    asked_at: Option<i64>,
}

/// The ticker thread: dropping it stops the thread and waits for it.
pub struct Ticker {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Ticker {
    /// Stops the ticker thread and waits for it to end.
    pub fn stop(mut self) {
        self.join();
    }

    fn join(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.join();
    }
}

/// The `TorrentEngine` the app uses: rows, queue and seeding over an inner engine.
pub struct ManagedEngine {
    inner: Arc<dyn TorrentEngine>,
    store: Mutex<Store>,
    state: Mutex<BTreeMap<String, Tracked>>,
    settings: Mutex<EngineSettings>,
    now: Now,
    closed: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn store_err(e: &store::Error) -> Error {
    Error::Store(e.to_string())
}

/// The `dn` parameter of a magnet link, decoded; `""` when there is none.
fn magnet_name(link: &str) -> String {
    let is_magnet = link
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("magnet:"));
    let Some((_, query)) = link.split_once('?').filter(|_| is_magnet) else {
        return String::new();
    };
    form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "dn")
        .map_or_default(|(_, v)| v.into_owned())
}

/// Puts the in-memory upload total of `row` in it, so a save keeps it.
fn with_total(row: &mut EngineTorrent, state: &BTreeMap<String, Tracked>) {
    if let Some(total) = state.get(&row.info_hash).and_then(|t| t.total) {
        row.uploaded = i64::try_from(total).unwrap_or(i64::MAX);
    }
}

fn slot(r: &EngineTorrent, held: bool, refused: bool) -> Slot {
    Slot {
        stopped: r.stopped || r.seeded,
        held,
        completed: r.completed_at.is_some(),
        refused,
    }
}

impl ManagedEngine {
    /// Starts the engine over `inner`: applies the limits, removes inner torrents without a row
    /// (files kept) and adds the rows without an inner torrent again. The second value lists the
    /// rows that could not be added, paused or removed (`"{hash}: {error}"`); one bad torrent
    /// never stops the others, and rows stay in the table.
    ///
    /// # Errors
    /// `inner.list()` or a store read failing.
    pub fn start(
        inner: Arc<dyn TorrentEngine>,
        store: Store,
        opts: ManagedOptions,
    ) -> Result<(ManagedEngine, Vec<String>), Error> {
        let ManagedOptions { settings, now } = opts;
        let mut errors = Vec::new();
        if let Err(e) = inner.set_limits(settings.limits()) {
            errors.push(format!("limits: {e}"));
        }
        let have = inner.list()?;
        let rows = store::list_engine_torrents(store.conn()).map_err(|e| store_err(&e))?;
        let known: BTreeSet<&str> = rows.iter().map(|r| r.info_hash.as_str()).collect();
        for t in &have {
            if !known.contains(t.hash.as_str())
                && let Err(e) = inner.remove(&t.hash, false)
            {
                errors.push(format!("{}: {e}", t.hash));
            }
        }
        let mut state = BTreeMap::new();
        let mut started: Vec<Slot> = Vec::new();
        for r in &rows {
            let idle = r.stopped || r.seeded;
            if let Some(t) = have.iter().find(|t| t.hash == r.info_hash) {
                if idle && let Err(e) = inner.pause(&r.info_hash) {
                    errors.push(format!("{}: {e}", r.info_hash));
                }
                started.push(slot(r, false, t.refused()));
                continue;
            }
            let held =
                !idle && r.completed_at.is_none() && !may_download(&started, settings.max_active);
            let source = match &r.torrent {
                Some(b) => Source::File(b.clone()),
                None => Source::Link(r.link.clone()),
            };
            let req = AddRequest {
                info_hash: r.info_hash.clone(),
                source,
                save_path: PathBuf::from(&r.save_path),
                series_id: r.series_id,
                paused: idle || held,
                reuse_files: true,
            };
            match inner.add(&req) {
                Ok(()) => {
                    if held {
                        state.insert(
                            r.info_hash.clone(),
                            Tracked {
                                held,
                                ..Tracked::default()
                            },
                        );
                    }
                    started.push(slot(r, held, false));
                }
                Err(e) => errors.push(format!("{}: {e}", r.info_hash)),
            }
        }
        let eng = ManagedEngine {
            inner,
            store: Mutex::new(store),
            state: Mutex::new(state),
            settings: Mutex::new(settings),
            now,
            closed: AtomicBool::new(false),
        };
        Ok((eng, errors))
    }

    /// Keeps the settings (the queue and seeding use them from the next tick) and applies the
    /// limits. A changed port, `UPnP` or DHT applies at the next start.
    ///
    /// # Errors
    /// `Closed`, or the inner engine's failure.
    pub fn set_settings(&self, s: EngineSettings) -> Result<(), Error> {
        self.check_open()?;
        let limits = s.limits();
        *lock(&self.settings) = s;
        self.inner.set_limits(limits)
    }

    /// One pass of the rules: folds the upload counters into the totals, notices completion,
    /// nudges stalled torrents, holds torrents past `max_active` and applies the seed action to
    /// a torrent done seeding once the dispatcher is done with it. After `close`: nothing.
    /// One torrent's failed save or inner call is skipped and retried on the next tick.
    ///
    /// # Errors
    /// `inner.list()` or the read of the rows failing.
    pub fn tick(&self) -> Result<(), Error> {
        let mut state = lock(&self.state);
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let now = (self.now)();
        let secs = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
        let settings = lock(&self.settings).clone();
        let limits = SeedLimits {
            ratio: settings.seed_ratio,
            seed_time: settings.seed_time,
        };
        let have = self.inner.list()?;
        let rows = self.rows()?;
        let mut live = Vec::new();
        let mut due = Vec::new();
        for row in rows {
            let Some(st) = have.iter().find(|t| t.hash == row.info_hash) else {
                continue;
            };
            let tr = state.entry(row.info_hash.clone()).or_default();
            let row = self.fold(row, st, tr, now, secs);
            if Self::seeding_due(&row, st, tr, &limits, secs) {
                due.push(row.clone());
            }
            live.push((row, st));
        }
        self.queue(&live, &mut state, settings.max_active);
        for row in &due {
            self.finish_seeding(row, settings.seed_action, &mut state);
        }
        Ok(())
    }

    /// Totals, completion and the stall nudge of one torrent; the row as it is now.
    fn fold(
        &self,
        mut row: EngineTorrent,
        st: &TorrentStatus,
        tr: &mut Tracked,
        now: Duration,
        secs: i64,
    ) -> EngineTorrent {
        let before = tr
            .total
            .unwrap_or_else(|| u64::try_from(row.uploaded).unwrap_or(0));
        let total = before.saturating_add(uploaded_delta(tr.last_seen, st.uploaded));
        (tr.total, tr.last_seen) = (Some(total), st.uploaded);
        row.uploaded = i64::try_from(total).unwrap_or(i64::MAX);
        if !st.name.is_empty() && st.name != row.name {
            row.name.clone_from(&st.name);
        }
        let mut changed = false;
        if st.state == State::Completed && row.completed_at.is_none() {
            row.completed_at = Some(secs);
            changed = true;
        }
        if !row.stopped
            && !tr.held
            && row.completed_at.is_none()
            && !st.refused()
            && st.client_state != "metadata"
        {
            self.stall(&row.info_hash, st, tr, now);
        }
        let save_due = tr
            .saved_at
            .is_none_or(|at| secs.saturating_sub(at) >= SAVE_EVERY);
        if (changed || (total != before && save_due)) && self.save(&row).is_ok() {
            tr.saved_at = Some(secs);
        }
        row
    }

    /// Gives a stalled torrent a fresh start: pause, then resume in the inner engine (a fresh
    /// peer stream, an immediate tracker announce and DHT lookup).
    fn stall(&self, hash: &str, st: &TorrentStatus, tr: &mut Tracked, now: Duration) {
        if tr.idle_since.is_none() || st.have_bytes != tr.idle_have {
            (tr.idle_since, tr.idle_have) = (Some(now), st.have_bytes);
        }
        if st.peers > 0 || tr.no_peers_since.is_none() {
            tr.no_peers_since = Some(now);
        }
        let since = if st.peers > 0 {
            tr.idle_since
        } else {
            tr.no_peers_since
        };
        let quiet = now.saturating_sub(since.unwrap_or(now));
        let since_action = tr.announced_at.map(|at| now.saturating_sub(at));
        if !stall_due(st.peers, quiet, since_action, STALL_AFTER).0 {
            return;
        }
        tr.announced_at = Some(now);
        if self.inner.pause(hash).is_ok() {
            let _ = self.inner.resume(hash);
        }
    }

    /// Whether to ask now if a finished torrent done seeding can go.
    fn seeding_due(
        row: &EngineTorrent,
        st: &TorrentStatus,
        tr: &mut Tracked,
        limits: &SeedLimits,
        secs: i64,
    ) -> bool {
        let Some(completed_at) = row.completed_at else {
            return false;
        };
        let due = st.state == State::Completed
            && !row.stopped
            && !row.seeded
            && seeding_done(
                limits,
                tr.total.unwrap_or(0),
                st.total_bytes,
                completed_at,
                secs,
            )
            && tr
                .asked_at
                .is_none_or(|at| secs.saturating_sub(at) >= FINISHED_EVERY);
        if due {
            tr.asked_at = Some(secs);
        }
        due
    }

    /// Holds the waiting torrents past `max_active` (paused in the inner engine) and resumes
    /// the ones released; a torrent not waiting is not held.
    fn queue(
        &self,
        live: &[(EngineTorrent, &TorrentStatus)],
        state: &mut BTreeMap<String, Tracked>,
        max_active: u32,
    ) {
        let waiting: Vec<(i64, &str)> = live
            .iter()
            .filter(|(r, st)| !r.stopped && r.completed_at.is_none() && !st.refused())
            .map(|(r, _)| (r.added_at, r.info_hash.as_str()))
            .collect();
        let hold = held(&waiting, max_active);
        let waiting: BTreeSet<&str> = waiting.into_iter().map(|(_, h)| h).collect();
        for (r, st) in live {
            let Some(tr) = state.get_mut(&r.info_hash) else {
                continue;
            };
            if !waiting.contains(r.info_hash.as_str()) {
                // Found complete while held (its files were there): it seeds from now on.
                let seeds = tr.held && !r.stopped && !r.seeded && !st.refused();
                tr.held = seeds && self.inner.resume(&r.info_hash).is_err();
                continue;
            }
            let h = hold.contains(&r.info_hash);
            if h == tr.held {
                continue;
            }
            let ok = if h {
                self.inner.pause(&r.info_hash).is_ok()
            } else {
                r.stopped || r.seeded || self.inner.resume(&r.info_hash).is_ok()
            };
            if ok {
                tr.held = h;
            }
        }
    }

    /// Applies the seed action to a torrent done seeding, once the dispatcher is done with it
    /// (no download, or one completed, failed or removed). `Remove` keeps the files.
    fn finish_seeding(
        &self,
        row: &EngineTorrent,
        action: SeedAction,
        state: &mut BTreeMap<String, Tracked>,
    ) {
        let hash = &row.info_hash;
        let asked = store::download_state_of(lock(&self.store).conn(), hash);
        let done = matches!(
            asked,
            Ok(None
                | Some((
                    DownloadState::Completed | DownloadState::Failed | DownloadState::Removed,
                    _
                )))
        );
        if !done {
            return;
        }
        match action {
            SeedAction::Remove => {
                // The row first: an inner torrent without a row is removed at the next start.
                if store::delete_engine_torrent(lock(&self.store).conn(), hash).is_err() {
                    return;
                }
                state.remove(hash);
                let _ = self.inner.remove(hash, false);
            }
            SeedAction::Stop => {
                let mut r = row.clone();
                r.seeded = true;
                if self.save(&r).is_err() {
                    return;
                }
                if let Some(tr) = state.get_mut(hash) {
                    tr.held = false;
                }
                let _ = self.inner.pause(hash);
            }
        }
    }

    /// Runs `tick` every `every` on its own thread until the `Ticker` is dropped; a failed
    /// tick is retried by the next one.
    #[must_use]
    pub fn spawn_ticker(self: &Arc<Self>, every: Duration) -> Ticker {
        let (stop, wait) = mpsc::channel::<()>();
        let eng = Arc::clone(self);
        let thread = std::thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(every) {
                let _ = eng.tick();
            }
        });
        Ticker {
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    fn check_open(&self) -> Result<(), Error> {
        if self.closed.load(Ordering::SeqCst) {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }

    fn now_secs(&self) -> i64 {
        i64::try_from((self.now)().as_secs()).unwrap_or(i64::MAX)
    }

    fn max_active(&self) -> u32 {
        lock(&self.settings).max_active
    }

    fn rows(&self) -> Result<Vec<EngineTorrent>, Error> {
        store::list_engine_torrents(lock(&self.store).conn()).map_err(|e| store_err(&e))
    }

    fn save(&self, r: &EngineTorrent) -> Result<(), Error> {
        store::upsert_engine_torrent(lock(&self.store).conn(), r).map_err(|e| store_err(&e))
    }

    /// The hashes the inner engine refused (they take no slot).
    fn refused(&self) -> BTreeSet<String> {
        self.inner
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(TorrentStatus::refused)
            .map(|t| t.hash)
            .collect()
    }

    /// Whether a torrent besides `hash` leaves room for it to download.
    fn may_download_besides(
        &self,
        rows: &[EngineTorrent],
        state: &BTreeMap<String, Tracked>,
        hash: &str,
    ) -> bool {
        let refused = self.refused();
        let others: Vec<Slot> = rows
            .iter()
            .filter(|r| r.info_hash != hash)
            .map(|r| {
                slot(
                    r,
                    state.get(&r.info_hash).is_some_and(|t| t.held),
                    refused.contains(&r.info_hash),
                )
            })
            .collect();
        may_download(&others, self.max_active())
    }

    fn set_stopped(&self, hash: &str, stopped: bool) -> Result<(), Error> {
        self.check_open()?;
        let hash = hash.to_lowercase();
        let mut state = lock(&self.state);
        let rows = self.rows()?;
        let Some(mut row) = rows.iter().find(|r| r.info_hash == hash).cloned() else {
            return Err(Error::NotFound(hash));
        };
        row.stopped = stopped;
        with_total(&mut row, &state);
        self.save(&row)?;
        if stopped {
            state.entry(hash.clone()).or_default().held = false;
            return self.inner.pause(&hash);
        }
        let held = row.completed_at.is_none() && !self.may_download_besides(&rows, &state, &hash);
        state.entry(hash.clone()).or_default().held = held;
        if held {
            return self.inner.pause(&hash);
        }
        if row.seeded {
            return Ok(());
        }
        self.inner.resume(&hash)
    }
}

/// What a Downloads row shows as a torrent's state.
#[derive(Clone, Debug, PartialEq)]
pub enum RowState {
    Downloading,
    Queued,
    Seeding,
    Paused,
    Error(String),
}

/// One Downloads row.
#[derive(Clone, Debug, PartialEq)]
pub struct TorrentRow {
    pub infohash: String,
    pub name: String,
    pub series_id: Option<i64>,
    pub state: RowState,
    /// The download is complete (Seeding section), paused or not.
    pub finished: bool,
    pub progress: f64,
    pub have_bytes: u64,
    pub total_bytes: u64,
    pub down_bps: u64,
    pub up_bps: u64,
    /// Uploaded / total bytes; 0 when the total is 0.
    pub ratio: f64,
    /// 0 is no limit.
    pub seed_ratio_limit: f64,
    /// Seconds since completion; 0 before it.
    pub seeded_secs: u64,
    /// Seconds; 0 is no limit.
    pub seed_time_limit_secs: u64,
}

/// The Downloads screen's view of the engine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub rows: Vec<TorrentRow>,
    pub down_bps: u64,
    pub up_bps: u64,
    /// `None` when the setting is 0.
    pub down_limit: Option<u64>,
    pub up_limit: Option<u64>,
    pub paused_all: bool,
    /// The list or the rows could not be read.
    pub error: Option<String>,
}

impl ManagedEngine {
    /// The rows, totals and limits the Downloads screen shows.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let settings = lock(&self.settings).clone();
        let limit = |v: u64| (v > 0).then_some(v);
        let mut snap = Snapshot {
            down_limit: limit(settings.download_limit),
            up_limit: limit(settings.upload_limit),
            ..Snapshot::default()
        };
        let (listed, rows) = match self.list().and_then(|l| Ok((l, self.rows()?))) {
            Ok(v) => v,
            Err(e) => {
                snap.error = Some(e.to_string());
                return snap;
            }
        };
        let now = self.now_secs();
        let mut ordered: Vec<(i64, TorrentRow)> = Vec::new();
        for t in listed {
            let Some(r) = rows.iter().find(|r| r.info_hash == t.hash) else {
                continue;
            };
            let finished = r.completed_at.is_some() || t.state == State::Completed;
            let state = if t.state == State::Failed {
                RowState::Error(t.error.clone())
            } else if t.stopped {
                RowState::Paused
            } else if t.state == State::Queued {
                RowState::Queued
            } else if finished {
                RowState::Seeding
            } else {
                RowState::Downloading
            };
            #[allow(clippy::cast_precision_loss)]
            let ratio = if t.total_bytes == 0 {
                0.0
            } else {
                t.uploaded as f64 / t.total_bytes as f64
            };
            let seeded_secs = r
                .completed_at
                .map_or(0, |c| u64::try_from(now - c).unwrap_or(0));
            snap.down_bps += t.down_bps;
            snap.up_bps += t.up_bps;
            ordered.push((
                r.added_at,
                TorrentRow {
                    infohash: t.hash,
                    name: if r.name.is_empty() {
                        t.name
                    } else {
                        r.name.clone()
                    },
                    series_id: t.series_id,
                    state,
                    finished,
                    progress: t.progress,
                    have_bytes: t.have_bytes,
                    total_bytes: t.total_bytes,
                    down_bps: t.down_bps,
                    up_bps: t.up_bps,
                    ratio,
                    seed_ratio_limit: settings.seed_ratio,
                    seeded_secs,
                    seed_time_limit_secs: u64::try_from(settings.seed_time).unwrap_or(0),
                },
            ));
        }
        ordered.sort_by(|a, b| (a.0, &a.1.infohash).cmp(&(b.0, &b.1.infohash)));
        snap.rows = ordered.into_iter().map(|(_, r)| r).collect();
        let mut active = rows.iter().filter(|r| !r.seeded).peekable();
        snap.paused_all = active.peek().is_some() && active.all(|r| r.stopped);
        snap
    }

    /// Pauses every torrent; tries all and returns the first error.
    ///
    /// # Errors
    /// The engine is closed, or the first torrent that failed to pause.
    pub fn pause_all(&self) -> Result<(), Error> {
        self.check_open()?;
        self.set_all(false, true)
    }

    /// Resumes every paused torrent (seeded ones stay done); tries all and returns the first error.
    ///
    /// # Errors
    /// The engine is closed, or the first torrent that failed to resume.
    pub fn resume_all(&self) -> Result<(), Error> {
        self.check_open()?;
        self.set_all(true, false)
    }

    /// Sets `stopped` on every row that is now `from`.
    fn set_all(&self, from: bool, to: bool) -> Result<(), Error> {
        let mut first = Ok(());
        for r in self.rows()?.into_iter().filter(|r| r.stopped == from) {
            if let Err(e) = self.set_stopped(&r.info_hash, to)
                && first.is_ok()
            {
                first = Err(e);
            }
        }
        first
    }
}

impl TorrentEngine for ManagedEngine {
    fn add(&self, req: &AddRequest) -> Result<(), Error> {
        self.check_open()?;
        let hash = req.info_hash.to_lowercase();
        let mut state = lock(&self.state);
        let rows = self.rows()?;
        let (link, torrent) = match &req.source {
            Source::Link(l) => (l.clone(), None),
            Source::File(b) => (String::new(), Some(b.clone())),
        };
        let save_path = req.save_path.display().to_string();
        if let Some(old) = rows.iter().find(|r| r.info_hash == hash) {
            let idle = req.paused || old.stopped || old.seeded;
            // A row the start could not restore takes its place in the queue like a new one.
            let restored = self.inner.list()?.iter().any(|t| t.hash == hash);
            let held = if restored {
                state.get(&hash).is_some_and(|t| t.held)
            } else {
                !idle
                    && old.completed_at.is_none()
                    && !self.may_download_besides(&rows, &state, &hash)
            };
            let mut inner_req = req.clone();
            inner_req.paused = idle || held;
            self.inner.add(&inner_req)?;
            state.entry(hash.clone()).or_default().held = held;
            let mut row = old.clone();
            row.series_id = old.series_id.or(req.series_id);
            if row.name.is_empty() {
                row.name = magnet_name(&link);
            }
            (row.link, row.torrent, row.save_path) = (link, torrent, save_path);
            with_total(&mut row, &state);
            return self.save(&row);
        }
        let row = EngineTorrent {
            info_hash: hash.clone(),
            series_id: req.series_id,
            name: magnet_name(&link),
            link,
            torrent,
            save_path,
            stopped: req.paused,
            seeded: false,
            uploaded: 0,
            added_at: self.now_secs(),
            completed_at: None,
        };
        self.save(&row)?;
        let held = !req.paused && !self.may_download_besides(&rows, &state, &hash);
        let mut inner_req = req.clone();
        inner_req.paused = req.paused || held;
        if let Err(e) = self.inner.add(&inner_req) {
            let _ = store::delete_engine_torrent(lock(&self.store).conn(), &hash);
            return Err(e);
        }
        if held {
            state.insert(
                hash,
                Tracked {
                    held,
                    ..Tracked::default()
                },
            );
        }
        Ok(())
    }

    fn list(&self) -> Result<Vec<TorrentStatus>, Error> {
        self.check_open()?;
        let state = lock(&self.state);
        let rows = self.rows()?;
        let mut out = Vec::new();
        for mut t in self.inner.list()? {
            let Some(r) = rows.iter().find(|r| r.info_hash == t.hash) else {
                continue;
            };
            t.series_id = r.series_id;
            t.stopped = r.stopped || r.seeded;
            let tracked = state.get(&t.hash);
            t.uploaded = tracked
                .and_then(|s| s.total)
                .unwrap_or_else(|| u64::try_from(r.uploaded).unwrap_or(0));
            if !t.stopped && tracked.is_some_and(|s| s.held) {
                t.state = State::Queued;
                "queued".clone_into(&mut t.client_state);
            }
            out.push(t);
        }
        out.sort_by(|a, b| a.hash.cmp(&b.hash));
        Ok(out)
    }

    fn pause(&self, hash: &str) -> Result<(), Error> {
        self.set_stopped(hash, true)
    }

    fn resume(&self, hash: &str) -> Result<(), Error> {
        self.set_stopped(hash, false)
    }

    fn remove(&self, hash: &str, delete_files: bool) -> Result<(), Error> {
        self.check_open()?;
        let hash = hash.to_lowercase();
        let mut state = lock(&self.state);
        self.inner.remove(&hash, delete_files)?;
        store::delete_engine_torrent(lock(&self.store).conn(), &hash).map_err(|e| store_err(&e))?;
        state.remove(&hash);
        Ok(())
    }

    fn set_limits(&self, limits: Limits) -> Result<(), Error> {
        self.check_open()?;
        self.inner.set_limits(limits)
    }

    fn close(&self) -> Result<(), Error> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.inner.close()
    }
}
