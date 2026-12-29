//! The librqbit adapter (#109): `LibrqbitEngine`, the `TorrentEngine` on librqbit 9.1.0
//! (`docs/decisions/2026-12-13-7-torrent-librqbit.md`). It replaces mimamori's anacrolix-based
//! `internal/client/embedded`: `.torrent` adds (P2a), links resolved in the background and the
//! session restored after a restart (P2b); the queue, seeding limits and upload totals come
//! with the managed engine.
//!
//! librqbit is async (tokio) and the trait is sync: the engine owns a multi-thread runtime and
//! blocks on it for each call. Call it from plain threads only, never inside a runtime.
//!
//! A link is added in two phases so that `add` never waits on the network and nothing is
//! written before the file check: phase 1 (a task on the runtime) resolves the metadata with
//! librqbit's `list_only`; phase 2 checks the hash, the name and the files in the way and adds
//! the torrent. Until then the link is a pending entry, listed `Queued`/`"metadata"`; a refusal
//! or failure stays listed until the hash is added again or removed.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use librqbit::api::TorrentIdOrHash;
use librqbit::dht::DhtPersistenceConfig;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListOnlyResponse,
    ListenerMode, ListenerOptions, Magnet, ManagedTorrent, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStats, TorrentStatsState,
};
use tokio::runtime::{Handle, Runtime};

use super::{
    AddRequest, CLIENT_STATE_REFUSED, Error, Limits, Source, State, TorrentEngine, TorrentStatus,
};

/// How a `LibrqbitEngine` runs.
#[allow(clippy::struct_excessive_bools)] // librqbit's switches, one each
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibrqbitOptions {
    /// The engine's own files: `session/` (persistence, fastresume), `dht.json`.
    pub data_dir: PathBuf,
    /// `[::]:6881` in production; `127.0.0.1:0` in tests.
    pub listen: SocketAddr,
    pub upnp: bool,
    pub dht: bool,
    pub trackers: bool,
    pub local_discovery: bool,
    pub persistence: bool,
    pub limits: Limits,
    /// Offered to every torrent as initial peers; in tests the seeder.
    pub peers: Vec<SocketAddr>,
}

/// What librqbit does not keep about a torrent.
#[derive(Clone, Debug)]
struct Meta {
    series_id: Option<i64>,
    save_path: PathBuf,
    /// The link try that added it, until another add takes the torrent over.
    by: Option<u64>,
}

/// Where a link add stands before its torrent is in the session.
#[derive(Clone, Debug)]
enum Phase {
    /// Phase 1 (the metadata) or phase 2 (the checks and the add) is running.
    Resolving,
    /// A file is in the way; the refusal text.
    Refused(String),
    /// Any other failure; its text.
    Failed(String),
}

/// A link add whose torrent is not in the session.
#[derive(Clone, Debug)]
struct Pending {
    /// Which try this is: a task finding another try's entry leaves it alone.
    id: u64,
    series_id: Option<i64>,
    save_path: PathBuf,
    /// The magnet's `dn`, else the hash.
    name: String,
    paused: bool,
    phase: Phase,
}

/// Whether phase 2 added the torrent or found it in the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Added {
    New,
    Existing,
}

/// The engine's state, shared with the link tasks.
struct Shared {
    handle: Handle,
    session: Arc<Session>,
    peers: Vec<SocketAddr>,
    torrents: Mutex<BTreeMap<String, Meta>>,
    pending: Mutex<BTreeMap<String, Pending>>,
    /// Adds one at a time: the file check and the add must not interleave.
    adding: Mutex<()>,
    tries: AtomicU64,
}

/// The `TorrentEngine` on a librqbit session.
pub struct LibrqbitEngine {
    rt: Mutex<Option<Runtime>>,
    shared: Arc<Shared>,
    closed: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn failed(e: impl std::fmt::Display) -> Error {
    Error::Failed(format!("{e:#}"))
}

/// A speed limit for librqbit: 0 is unlimited, more than `u32::MAX` saturates.
fn bps(v: u64) -> Option<NonZeroU32> {
    NonZeroU32::new(u32::try_from(v).unwrap_or(u32::MAX))
}

impl LibrqbitEngine {
    /// Starts the runtime and the librqbit session; a persistent session restores its
    /// torrents.
    ///
    /// # Errors
    /// `Failed` when the runtime or the session (its listener, DHT or store) does not start.
    pub fn start(opts: LibrqbitOptions) -> Result<LibrqbitEngine, Error> {
        // librqbit's tracker HTTPS goes through rustls; install ring as the process default as
        // `source::http_client` does, whichever starts first.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| Error::Failed(format!("engine: runtime: {e}")))?;
        let data_dir = &opts.data_dir;
        let session_opts = SessionOptions {
            dht: opts.dht.then(|| DhtSessionConfig {
                bootstrap_addrs: None,
                port: None,
                persistence: Some(DhtPersistenceConfig {
                    dump_interval: None,
                    config_filename: Some(data_dir.join("dht.json")),
                }),
            }),
            persistence: opts.persistence.then(|| SessionPersistenceConfig::Json {
                folder: Some(data_dir.join("session")),
            }),
            fastresume: opts.persistence,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: opts.listen,
                enable_upnp_port_forwarding: opts.upnp,
                ..Default::default()
            }),
            disable_trackers: !opts.trackers,
            disable_local_service_discovery: !opts.local_discovery,
            ratelimits: LimitsConfig {
                upload_bps: bps(opts.limits.upload_bps),
                download_bps: bps(opts.limits.download_bps),
            },
            client_name_and_version: Some(format!(
                "mimamori-desktop/{}",
                env!("CARGO_PKG_VERSION")
            )),
            ..Default::default()
        };
        let session = rt
            .block_on(Session::new_with_opts(
                data_dir.join("downloads"),
                session_opts,
            ))
            .map_err(failed)?;
        Ok(LibrqbitEngine {
            shared: Arc::new(Shared {
                handle: rt.handle().clone(),
                session,
                peers: opts.peers,
                torrents: Mutex::new(BTreeMap::new()),
                pending: Mutex::new(BTreeMap::new()),
                adding: Mutex::new(()),
                tries: AtomicU64::new(0),
            }),
            rt: Mutex::new(Some(rt)),
            closed: AtomicBool::new(false),
        })
    }

    /// The address the session listens on (bound, so a port 0 is resolved).
    #[must_use]
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.shared.session.listen_addr()
    }

    fn open(&self) -> Result<(), Error> {
        if self.closed.load(Ordering::SeqCst) {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }

    fn add_file(&self, req: &AddRequest, bytes: &[u8]) -> Result<(), Error> {
        let s = &self.shared;
        let listed = s
            .handle
            .block_on(s.session.add_torrent(
                AddTorrent::from_bytes(bytes.to_vec()),
                Some(AddTorrentOptions {
                    list_only: true,
                    ..Default::default()
                }),
            ))
            .map_err(failed)
            .and_then(list_only)?;
        s.add_listed(req, listed, None)?;
        // A listed refusal or failure of the hash is replaced by this add.
        let want = req.info_hash.to_lowercase();
        let mut pending = lock(&s.pending);
        if pending
            .get(&want)
            .is_some_and(|p| !matches!(p.phase, Phase::Resolving))
        {
            pending.remove(&want);
        }
        Ok(())
    }

    fn add_link(&self, req: &AddRequest, link: &str) -> Result<(), Error> {
        if link.is_empty() {
            return Err(Error::Invalid(
                "engine: the add names no torrent".to_owned(),
            ));
        }
        let want = req.info_hash.to_lowercase();
        let mut name = None;
        if link
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("magnet:"))
        {
            let m = Magnet::parse(link).map_err(|e| Error::Invalid(format!("engine: {e:#}")))?;
            if let Some(id) = m.as_id20() {
                let got = id.as_string();
                if got != want {
                    return Err(Error::HashMismatch { got, want });
                }
            }
            name = m.name.filter(|n| plain_component(n));
        }
        let s = &self.shared;
        if s.find(&want).is_some() {
            // Not while an abandoned try takes its torrent back out.
            let _adding = lock(&s.adding);
            if s.find(&want).is_some() {
                s.adopt(&want, req.series_id);
                return Ok(());
            }
        }
        let id = {
            let mut pending = lock(&s.pending);
            if let Some(p) = pending.get_mut(&want)
                && matches!(p.phase, Phase::Resolving)
            {
                if p.series_id.is_none() {
                    p.series_id = req.series_id;
                }
                return Ok(());
            }
            let id = s.tries.fetch_add(1, Ordering::SeqCst);
            pending.insert(
                want.clone(),
                Pending {
                    id,
                    series_id: req.series_id,
                    save_path: req.save_path.clone(),
                    name: name.unwrap_or_else(|| want.clone()),
                    paused: req.paused,
                    phase: Phase::Resolving,
                },
            );
            id
        };
        let shared = Arc::clone(s);
        let req = req.clone();
        let link = link.to_owned();
        s.handle.spawn(async move {
            let listed = shared
                .session
                .add_torrent(
                    AddTorrent::from_url(link.as_str()),
                    Some(AddTorrentOptions {
                        list_only: true,
                        initial_peers: Some(shared.peers.clone()),
                        ..Default::default()
                    }),
                )
                .await
                .map_err(failed)
                .and_then(list_only);
            // Phase 2 blocks on the runtime for the add, which a worker thread must not.
            let _ = tokio::task::spawn_blocking(move || shared.finish(id, &req, listed)).await;
        });
        Ok(())
    }
}

/// The metadata of a `list_only` add.
fn list_only(r: AddTorrentResponse) -> Result<ListOnlyResponse, Error> {
    match r {
        AddTorrentResponse::ListOnly(l) => Ok(l),
        _ => Err(Error::Failed(
            "engine: librqbit added a torrent it was asked to list".to_owned(),
        )),
    }
}

impl Shared {
    /// The session's torrent of `hash` (lower-case hex).
    fn find(&self, hash: &str) -> Option<Arc<ManagedTorrent>> {
        self.session.with_torrents(|it| {
            for (_, t) in it {
                if t.info_hash().as_string() == hash {
                    return Some(t.clone());
                }
            }
            None
        })
    }

    /// Takes the torrent of `hash` over from the try that added it, and gives it a series when
    /// it has none.
    fn adopt(&self, hash: &str, series_id: Option<i64>) {
        if let Some(m) = lock(&self.torrents).get_mut(hash) {
            m.by = None;
            m.series_id = m.series_id.or(series_id);
        }
    }

    /// Phase 2: the hash, name and file checks of resolved metadata, then the add (by link try
    /// `by`, or by a file).
    fn add_listed(
        &self,
        req: &AddRequest,
        listed: ListOnlyResponse,
        by: Option<u64>,
    ) -> Result<Added, Error> {
        let ListOnlyResponse {
            info_hash,
            info,
            torrent_bytes,
            seen_peers,
            ..
        } = listed;
        let want = req.info_hash.to_lowercase();
        let _adding = lock(&self.adding);
        let got = info_hash.as_string();
        if got != want {
            return Err(Error::HashMismatch { got, want });
        }
        if self.find(&want).is_some() {
            self.adopt(&want, req.series_id);
            return Ok(Added::Existing);
        }

        let name = info
            .name()
            .map_or_else(String::new, std::borrow::Cow::into_owned);
        if !plain_component(&name) {
            return Err(Error::Invalid(format!(
                "engine: torrent name {name:?} is not a folder name"
            )));
        }
        let details = || info.iter_file_details().filter(|d| !d.attrs().padding);
        if cfg!(windows)
            && let Some(bad) = std::iter::once(name.clone())
                .chain(details().flat_map(|d| d.filename.to_vec()))
                .find(|n| !windows_name(n))
        {
            return Err(Error::Invalid(format!(
                "Windows cannot store the name {bad:?} from this torrent"
            )));
        }
        let single = info.info().files.is_none();
        let dir = if single {
            req.save_path.clone()
        } else {
            req.save_path.join(&name)
        };
        let targets = details().map(|d| (dir.join(d.filename.to_pathbuf()), d.len));
        for (path, len) in targets {
            in_the_way(&path, len, req.reuse_files)?;
        }

        let output_folder = dir
            .to_str()
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "engine: save path {:?} is not UTF-8",
                    req.save_path.display().to_string()
                ))
            })?
            .to_owned();
        let mut initial_peers = seen_peers;
        initial_peers.extend(self.peers.iter().copied());
        lock(&self.torrents).insert(
            want.clone(),
            Meta {
                series_id: req.series_id,
                save_path: req.save_path.clone(),
                by,
            },
        );
        let added = self.handle.block_on(self.session.add_torrent(
            AddTorrent::TorrentFileBytes(torrent_bytes),
            Some(AddTorrentOptions {
                paused: req.paused,
                overwrite: req.reuse_files,
                output_folder: Some(output_folder),
                initial_peers: Some(initial_peers),
                ..Default::default()
            }),
        ));
        match added {
            Ok(_) => Ok(Added::New),
            Err(e) => {
                lock(&self.torrents).remove(&want);
                Err(failed(e))
            }
        }
    }

    /// The end of a link add (try `id`): phase 2 on the resolved metadata, then the pending
    /// entry goes (the torrent is in the session) or lists the failure. A try whose entry was
    /// removed or replaced meanwhile removes the torrent it added.
    fn finish(&self, id: u64, req: &AddRequest, listed: Result<ListOnlyResponse, Error>) {
        let hash = req.info_hash.to_lowercase();
        let paused = match lock(&self.pending).get(&hash) {
            Some(p) if p.id == id => p.paused,
            _ => return,
        };
        let mut req = req.clone();
        req.paused = paused;
        let result = listed.and_then(|l| self.add_listed(&req, l, Some(id)));
        self.settle(id, &req, result);
    }

    /// What `finish` does with phase 2's result; `req.paused` is what the add used.
    fn settle(&self, id: u64, req: &AddRequest, result: Result<Added, Error>) {
        let hash = req.info_hash.to_lowercase();
        let paused = req.paused;
        let mut pending = lock(&self.pending);
        let ours = pending.get(&hash).is_some_and(|p| p.id == id);
        match result {
            Ok(_) if ours => {
                let Some(p) = pending.remove(&hash) else {
                    return;
                };
                drop(pending);
                // Paused, resumed or given a series while phase 2 ran.
                self.adopt(&hash, p.series_id);
                if p.paused != paused
                    && let Some(t) = self.find(&hash)
                {
                    let _ = if p.paused {
                        self.handle.block_on(self.session.pause(&t))
                    } else {
                        self.handle.block_on(self.session.unpause(&t))
                    };
                }
            }
            Ok(Added::New) => {
                drop(pending);
                // Removed while it was being added: what this try added goes again, unless a
                // later add has it now; files were checked absent unless they were to be reused.
                let _adding = lock(&self.adding);
                let still_ours = lock(&self.torrents)
                    .get(&hash)
                    .is_some_and(|m| m.by == Some(id));
                if still_ours {
                    let _ = self.delete(&hash, !req.reuse_files);
                }
            }
            Ok(Added::Existing) => {}
            Err(e) => {
                if let Some(p) = pending.get_mut(&hash).filter(|p| p.id == id) {
                    p.phase = match e {
                        Error::Refused { .. } => Phase::Refused(e.to_string()),
                        _ => Phase::Failed(e.to_string()),
                    };
                }
            }
        }
    }

    /// Removes the session's torrent of `hash`, and its files and the folders they leave empty
    /// when `delete_files`. An unknown hash is `Ok`.
    fn delete(&self, hash: &str, delete_files: bool) -> Result<(), Error> {
        let Some(t) = self.find(hash) else {
            lock(&self.torrents).remove(hash);
            return Ok(());
        };
        let save_path = lock(&self.torrents)
            .get(hash)
            .map_or_else(|| restored_save_path(&t), |m| m.save_path.clone());
        let folder = t.output_folder().to_path_buf();
        let files: Vec<PathBuf> = t
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .filter(|f| !f.attrs.padding)
                    .map(|f| folder.join(&f.relative_filename))
                    .collect()
            })
            .unwrap_or_default();
        self.handle
            .block_on(
                self.session
                    .delete(TorrentIdOrHash::Id(t.id()), delete_files),
            )
            .map_err(failed)?;
        lock(&self.torrents).remove(hash);
        if delete_files {
            for dir in folders_below(&save_path, &files) {
                // Fails on a folder that is not empty (or already gone): that one stays.
                let _ = std::fs::remove_dir(dir);
            }
        }
        Ok(())
    }

    fn status(t: &ManagedTorrent, metas: &BTreeMap<String, Meta>) -> TorrentStatus {
        let hash = t.info_hash().as_string();
        let name = t.name().unwrap_or_else(|| hash.clone());
        let (series_id, save_path) = match metas.get(&hash) {
            Some(m) => (m.series_id, m.save_path.clone()),
            None => (None, restored_save_path(t)),
        };
        let mut st = status_of(&t.stats());
        st.hash = hash;
        st.content_path = save_path.join(&name).display().to_string();
        st.name = name;
        st.series_id = series_id;
        st.save_path = save_path.display().to_string();
        st
    }
}

/// The save path of a torrent the engine did not add (restored by librqbit): its output
/// folder for a one-file torrent, the folder above it for a multi-file one (added at
/// `save_path/name`).
fn restored_save_path(t: &ManagedTorrent) -> PathBuf {
    let folder = t.output_folder();
    let multi = t
        .with_metadata(|m| m.info.info().files.is_some())
        .unwrap_or(false);
    match folder.parent() {
        Some(parent) if multi => parent.to_path_buf(),
        _ => folder.to_path_buf(),
    }
}

/// How a pending link add lists (design: the status table).
fn pending_status(hash: &str, p: &Pending) -> TorrentStatus {
    let (state, client_state, stopped, error) = match &p.phase {
        Phase::Resolving if p.paused => (State::Queued, "stopped", true, String::new()),
        Phase::Resolving => (State::Queued, "metadata", false, String::new()),
        Phase::Refused(text) => (State::Failed, CLIENT_STATE_REFUSED, false, text.clone()),
        Phase::Failed(text) => (State::Failed, "error", p.paused, text.clone()),
    };
    TorrentStatus {
        hash: hash.to_owned(),
        name: p.name.clone(),
        series_id: p.series_id,
        save_path: p.save_path.display().to_string(),
        content_path: p.save_path.join(&p.name).display().to_string(),
        state,
        client_state: client_state.to_owned(),
        progress: 0.0,
        stopped,
        seeds: 0,
        peers: 0,
        have_bytes: 0,
        total_bytes: 0,
        uploaded: 0,
        down_bps: 0,
        up_bps: 0,
        error,
    }
}

/// Whether `name` is one plain path component.
fn plain_component(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}

/// Whether Windows can hold `name`. `C:x` is worse than an error there: joined to a folder it
/// names a file on drive C, outside the folder.
fn windows_name(name: &str) -> bool {
    !name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
        && !name.contains(|c: char| c.is_ascii_control())
}

/// P1's refusal rules for one target: without `reuse` any existing path refuses; with it only
/// a file of the torrent's length is kept.
fn in_the_way(path: &Path, len: u64, reuse: bool) -> Result<(), Error> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if reuse && meta.is_file() && meta.len() == len {
        return Ok(());
    }
    Err(Error::Refused {
        path: path.display().to_string(),
    })
}

/// The status fields librqbit's stats decide (design: the status table).
fn status_of(s: &TorrentStats) -> TorrentStatus {
    let peer_stats = s.live.as_ref().map(|l| &l.snapshot.peer_stats);
    let (state, client_state, stopped) = match s.state {
        TorrentStatsState::Initializing { paused } => (State::Queued, "checking", paused),
        TorrentStatsState::Paused if s.finished => (State::Completed, "complete", true),
        TorrentStatsState::Paused => (State::Queued, "stopped", true),
        TorrentStatsState::Live if s.finished => (State::Completed, "seeding", false),
        TorrentStatsState::Live if peer_stats.is_none_or(|p| p.live == 0) => {
            (State::Stalled, "stalled", false)
        }
        TorrentStatsState::Live => (State::Downloading, "downloading", false),
        TorrentStatsState::Error => (State::Failed, "error", false),
    };
    #[allow(clippy::cast_precision_loss)] // a fraction; exact to 2^53 bytes
    let progress = if s.total_bytes == 0 {
        0.0
    } else if s.finished {
        1.0
    } else {
        (s.progress_bytes as f64 / s.total_bytes as f64).min(f64::next_down(1.0))
    };
    TorrentStatus {
        hash: String::new(),
        name: String::new(),
        series_id: None,
        save_path: String::new(),
        content_path: String::new(),
        state,
        client_state: client_state.to_owned(),
        progress,
        stopped,
        seeds: peer_stats.map_or(0, |p| p.live_seeders),
        peers: peer_stats.map_or(0, |p| p.live),
        have_bytes: s.progress_bytes,
        total_bytes: s.total_bytes,
        uploaded: s.uploaded_bytes,
        down_bps: s.live.as_ref().map_or(0, |l| l.download_speed.as_bytes()),
        up_bps: s.live.as_ref().map_or(0, |l| l.upload_speed.as_bytes()),
        error: s.error.clone().unwrap_or_default(),
    }
}

/// The folders below `save_path` holding `files`, deepest first.
fn folders_below(save_path: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = files
        .iter()
        .flat_map(|f| f.ancestors().skip(1))
        .filter(|d| d.starts_with(save_path) && *d != save_path)
        .map(Path::to_path_buf)
        .collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    dirs
}

impl TorrentEngine for LibrqbitEngine {
    fn add(&self, req: &AddRequest) -> Result<(), Error> {
        self.open()?;
        if !req.save_path.is_absolute() {
            return Err(Error::Invalid(format!(
                "engine: save path {:?} must be an absolute path",
                req.save_path.display().to_string()
            )));
        }
        match &req.source {
            Source::File(bytes) => self.add_file(req, bytes),
            Source::Link(link) => self.add_link(req, link),
        }
    }

    fn list(&self) -> Result<Vec<TorrentStatus>, Error> {
        self.open()?;
        let s = &self.shared;
        let handles: Vec<Arc<ManagedTorrent>> = s.session.with_torrents(|it| {
            let mut all = Vec::new();
            for (_, t) in it {
                all.push(t.clone());
            }
            all
        });
        let metas = lock(&s.torrents).clone();
        let pending = lock(&s.pending).clone();
        let mut out: Vec<TorrentStatus> =
            handles.iter().map(|t| Shared::status(t, &metas)).collect();
        // A pending entry whose torrent phase 2 just added lists as the torrent.
        let added: std::collections::BTreeSet<String> =
            out.iter().map(|t| t.hash.clone()).collect();
        out.extend(
            pending
                .iter()
                .filter(|(hash, _)| !added.contains(*hash))
                .map(|(hash, p)| pending_status(hash, p)),
        );
        out.sort_by(|a, b| a.hash.cmp(&b.hash));
        Ok(out)
    }

    fn pause(&self, hash: &str) -> Result<(), Error> {
        self.open()?;
        let s = &self.shared;
        let hash = hash.to_lowercase();
        let Some(t) = s.find_or_flag(&hash, true)? else {
            return Ok(());
        };
        if t.is_paused() {
            return Ok(());
        }
        s.handle.block_on(s.session.pause(&t)).map_err(failed)
    }

    fn resume(&self, hash: &str) -> Result<(), Error> {
        self.open()?;
        let s = &self.shared;
        let hash = hash.to_lowercase();
        let Some(t) = s.find_or_flag(&hash, false)? else {
            return Ok(());
        };
        if matches!(t.stats().state, TorrentStatsState::Live) {
            return Ok(());
        }
        match s.handle.block_on(s.session.unpause(&t)) {
            Ok(()) => Ok(()),
            // Went live in the meantime.
            Err(_) if matches!(t.stats().state, TorrentStatsState::Live) => Ok(()),
            Err(e) => Err(failed(e)),
        }
    }

    fn remove(&self, hash: &str, delete_files: bool) -> Result<(), Error> {
        self.open()?;
        let hash = hash.to_lowercase();
        // A running try finds its entry gone and removes what it adds.
        lock(&self.shared.pending).remove(&hash);
        self.shared.delete(&hash, delete_files)
    }

    fn set_limits(&self, limits: Limits) -> Result<(), Error> {
        self.open()?;
        let r = &self.shared.session.ratelimits;
        r.set_download_bps(bps(limits.download_bps));
        r.set_upload_bps(bps(limits.upload_bps));
        Ok(())
    }

    fn close(&self) -> Result<(), Error> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let Some(rt) = lock(&self.rt).take() else {
            return Ok(());
        };
        rt.block_on(self.shared.session.stop());
        // Ends the link tasks still resolving.
        rt.shutdown_timeout(Duration::from_secs(5));
        Ok(())
    }
}

impl Shared {
    /// The session's torrent of `hash` for `pause`/`resume`; else the pending entry's
    /// `paused` flag is set to `paused` and `None` returned; else `NotFound`.
    fn find_or_flag(&self, hash: &str, paused: bool) -> Result<Option<Arc<ManagedTorrent>>, Error> {
        if let Some(t) = self.find(hash) {
            return Ok(Some(t));
        }
        if let Some(p) = lock(&self.pending).get_mut(hash) {
            p.paused = paused;
            return Ok(None);
        }
        // Phase 2 may have added it between the two looks.
        self.find(hash)
            .map(Some)
            .ok_or_else(|| Error::NotFound(hash.to_owned()))
    }
}

impl Drop for LibrqbitEngine {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An engine that stays off the network.
    fn engine(dir: &Path) -> LibrqbitEngine {
        LibrqbitEngine::start(LibrqbitOptions {
            data_dir: dir.to_path_buf(),
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            limits: Limits::default(),
            dht: false,
            trackers: false,
            local_discovery: false,
            upnp: false,
            persistence: false,
            peers: Vec::new(),
        })
        .expect("engine")
    }

    /// Phase 1 of a `.torrent` file.
    fn list(s: &Shared, bytes: &[u8]) -> ListOnlyResponse {
        let add = AddTorrent::from_bytes(bytes.to_vec());
        let opts = AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };
        s.handle
            .block_on(s.session.add_torrent(add, Some(opts)))
            .map_err(failed)
            .and_then(list_only)
            .expect("listed")
    }

    #[test]
    fn plain_components() {
        for ok in ["Show", "[Grp] Show - 01.mkv", "a.b"] {
            assert!(plain_component(ok), "{ok}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "/"] {
            assert!(!plain_component(bad), "{bad}");
        }
    }

    #[test]
    fn windows_names() {
        for ok in ["Show - 01.mkv", "進撃の巨人 - 01.mkv", "Wait..."] {
            assert!(windows_name(ok), "{ok}");
        }
        for bad in [
            "C:x.mkv",
            "Re: Zero.mkv",
            "a | b.mkv",
            "What?.mkv",
            "a\\b",
            "a\nb",
        ] {
            assert!(!windows_name(bad), "{bad}");
        }
    }

    /// On Windows a file `C:x` would land outside the save folder.
    #[cfg(windows)]
    #[test]
    fn a_torrent_naming_a_drive_is_refused() {
        let dir = std::env::temp_dir().join(format!("mimamori-drive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("folder");
        let eng = engine(&dir);
        let s = &eng.shared;
        for bytes in [
            &b"d4:infod6:lengthi3e4:name7:C:x.mkv12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee"[..],
            &b"d4:infod5:filesld6:lengthi3e4:pathl7:C:x.mkveee4:name4:Show12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee"[..],
        ] {
            let listed = list(s, bytes);
            let req = AddRequest {
                info_hash: listed.info_hash.as_string(),
                source: Source::Link(String::new()),
                save_path: dir.join("Show"),
                series_id: None,
                paused: true,
                reuse_files: false,
            };
            let err = s.add_listed(&req, listed, None).err().expect("refused");
            assert!(err.to_string().contains("C:x.mkv"), "{err}");
        }
        eng.close().expect("close");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn limits_saturate() {
        assert_eq!(bps(0), None);
        assert_eq!(bps(5).map(NonZeroU32::get), Some(5));
        assert_eq!(bps(u64::MAX).map(NonZeroU32::get), Some(u32::MAX));
    }

    #[test]
    fn folders_deepest_first_below_save_path() {
        let save = Path::new("/lib/Show");
        let files = [
            save.join("Batch/01.mkv"),
            save.join("Batch/extras/deep/02.mkv"),
        ];
        assert_eq!(
            folders_below(save, &files),
            vec![
                save.join("Batch/extras/deep"),
                save.join("Batch/extras"),
                save.join("Batch"),
            ]
        );
        assert!(folders_below(save, &[save.join("one.mkv")]).is_empty());
    }

    /// A link try whose entry was removed takes its torrent out again, but not one that an add
    /// after the removal has taken over.
    #[test]
    fn an_abandoned_try_leaves_a_torrent_added_again() {
        let dir = std::env::temp_dir().join(format!("mimamori-abandoned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("folder");
        let eng = engine(&dir);
        let s = &eng.shared;
        let bytes = b"d4:infod6:lengthi3e4:name5:a.mkv12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee";
        let req = AddRequest {
            info_hash: list(s, bytes).info_hash.as_string(),
            source: Source::Link(String::new()),
            save_path: dir.join("Show"),
            series_id: None,
            paused: true,
            reuse_files: false,
        };
        // Neither try has a pending entry: both were removed while they were adding.
        let added = s.add_listed(&req, list(s, bytes), Some(1));
        assert!(matches!(added, Ok(Added::New)));
        s.settle(1, &req, added);
        assert!(s.find(&req.info_hash).is_none(), "removed: goes again");

        let added = s.add_listed(&req, list(s, bytes), Some(2));
        eng.add_file(&req, bytes).expect("added again");
        s.settle(2, &req, added);
        assert!(s.find(&req.info_hash).is_some(), "added again: stays");
        eng.close().expect("close");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_entries_list_by_phase() {
        let mut p = Pending {
            id: 0,
            series_id: Some(3),
            save_path: PathBuf::from("/lib/Show"),
            name: "Show".to_owned(),
            paused: false,
            phase: Phase::Resolving,
        };
        let st = pending_status("ab", &p);
        assert_eq!(
            (st.state, st.client_state.as_str(), st.stopped),
            (State::Queued, "metadata", false)
        );
        assert_eq!(Path::new(&st.content_path), Path::new("/lib/Show/Show"));
        p.paused = true;
        let st = pending_status("ab", &p);
        assert_eq!(
            (st.state, st.client_state.as_str(), st.stopped),
            (State::Queued, "stopped", true)
        );
        p.phase = Phase::Failed("boom".to_owned());
        let st = pending_status("ab", &p);
        assert_eq!(
            (
                st.state,
                st.client_state.as_str(),
                st.stopped,
                st.error.as_str()
            ),
            (State::Failed, "error", true, "boom")
        );
        p.phase = Phase::Refused("/x already exists".to_owned());
        let st = pending_status("ab", &p);
        assert_eq!(
            (st.state, st.client_state.as_str(), st.stopped),
            (State::Failed, CLIENT_STATE_REFUSED, false)
        );
    }

    #[test]
    fn progress_below_one_until_finished() {
        let mut s = TorrentStats {
            state: TorrentStatsState::Paused,
            file_progress: Vec::new(),
            error: None,
            progress_bytes: 10,
            uploaded_bytes: 0,
            total_bytes: 10,
            finished: false,
            live: None,
        };
        let st = status_of(&s);
        assert!(st.progress < 1.0);
        assert_eq!(
            (st.state, st.client_state.as_str()),
            (State::Queued, "stopped")
        );
        s.finished = true;
        let st = status_of(&s);
        assert!((st.progress - 1.0).abs() < f64::EPSILON);
        assert_eq!(
            (st.state, st.client_state.as_str(), st.stopped),
            (State::Completed, "complete", true)
        );
        s.total_bytes = 0;
        assert!(status_of(&s).progress.abs() < f64::EPSILON);
    }
}
