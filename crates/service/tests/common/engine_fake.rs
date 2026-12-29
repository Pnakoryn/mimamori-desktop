//! A `TorrentEngine` for tests (#109): it keeps a table of torrents, records every call (failed
//! ones too, in order) and fails a call on request. It downloads nothing; tests move torrents
//! along with `set`, `update` and `delete`. The library carries no test code: this lives here
//! like `list_fake.rs` and `source_fake.rs`.
//!
//! It keeps the engine contract (`engine_contract::run` passes on it): an add is listed when it
//! returns; the same hash again is `Ok` and adopts a missing series; a listed refusal is
//! replaced by a new try; a relative save path is `Invalid`; a `.torrent` add (`Source::File`)
//! of bytes `register`ed with another hash is `HashMismatch`; files in the way refuse a
//! registered `.torrent` at `add` and a link (`refuse`) as a listed refusal; `remove` of an
//! unknown hash is `Ok` and with `delete_files` deletes the registered files and the folders
//! it left empty; `pause`/`resume` of an unknown hash is `NotFound`; after `close` every call
//! is `Closed`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use mimamori_service::engine::{
    AddRequest, CLIENT_STATE_REFUSED, Error, Limits, Source, State, TorrentEngine, TorrentStatus,
};

use super::engine_contract::TestTorrent;

/// One recorded call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Add(AddRequest),
    List,
    Pause(String),
    Resume(String),
    Remove { hash: String, delete_files: bool },
    SetLimits(Limits),
}

/// The calls `fail` can make fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Op {
    Add,
    List,
    Remove,
    Pause,
    Resume,
}

#[derive(Default)]
struct Inner {
    torrents: BTreeMap<String, TorrentStatus>,
    calls: Vec<Call>,
    fails: BTreeMap<Op, String>,
    add_fails: BTreeMap<String, String>,
    refused: BTreeSet<String>,
    registered: Vec<TestTorrent>,
    limits: Limits,
    closed: bool,
}

/// The fake engine. Share it as `Arc<FakeEngine>` or borrow it as `&dyn TorrentEngine`.
#[derive(Default)]
pub struct FakeEngine {
    inner: Mutex<Inner>,
}

/// A torrent as the fake lists a new add: `Queued`/`"queued"`, nothing downloaded.
#[must_use]
pub fn status(hash: &str, name: &str, save_path: &str, series_id: Option<i64>) -> TorrentStatus {
    TorrentStatus {
        hash: hash.to_lowercase(),
        name: name.to_owned(),
        series_id,
        save_path: save_path.to_owned(),
        content_path: Path::new(save_path).join(name).display().to_string(),
        state: State::Queued,
        client_state: "queued".to_owned(),
        progress: 0.0,
        stopped: false,
        seeds: 0,
        peers: 0,
        have_bytes: 0,
        total_bytes: 0,
        uploaded: 0,
        down_bps: 0,
        up_bps: 0,
        error: String::new(),
    }
}

/// The refusal text of a file in the way (Go's `InTheWayError`).
#[must_use]
pub fn refusal_text(path: &str) -> String {
    format!("{path} already exists; the torrent would write over it")
}

impl FakeEngine {
    #[must_use]
    pub fn new() -> FakeEngine {
        FakeEngine::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Puts `t` in the table (replacing a torrent of its hash; the hash is lower-cased).
    pub fn set(&self, mut t: TorrentStatus) {
        t.hash = t.hash.to_lowercase();
        self.lock().torrents.insert(t.hash.clone(), t);
    }

    /// Changes the torrent of `hash`; panics when there is none.
    pub fn update(&self, hash: &str, f: impl FnOnce(&mut TorrentStatus)) {
        let mut g = self.lock();
        let t = g
            .torrents
            .get_mut(&hash.to_lowercase())
            .unwrap_or_else(|| panic!("fake engine: no torrent {hash}"));
        f(t);
    }

    /// Drops the torrent of `hash` without a call: it vanished.
    pub fn delete(&self, hash: &str) {
        self.lock().torrents.remove(&hash.to_lowercase());
    }

    /// Makes every later `op` fail with `Error::Failed(text)`; `None` ends that.
    pub fn fail(&self, op: Op, text: Option<String>) {
        let mut g = self.lock();
        match text {
            Some(t) => g.fails.insert(op, t),
            None => g.fails.remove(&op),
        };
    }

    /// Makes adds of `hash` fail with `Error::Failed(text)` (Go's `add_errors`); `None` ends it.
    pub fn fail_add(&self, hash: &str, text: Option<String>) {
        let mut g = self.lock();
        match text {
            Some(t) => g.add_fails.insert(hash.to_lowercase(), t),
            None => g.add_fails.remove(&hash.to_lowercase()),
        };
    }

    /// Makes a link add of `hash` list as the refusal of a file in the way, as the engine lists
    /// one found after the metadata arrived: `Failed`, `"refused"`, error
    /// `"<save_path>/<hash> already exists; the torrent would write over it"`.
    pub fn refuse(&self, hash: &str, on: bool) {
        let mut g = self.lock();
        if on {
            g.refused.insert(hash.to_lowercase());
        } else {
            g.refused.remove(&hash.to_lowercase());
        }
    }

    /// Lets `.torrent` adds of `t.bytes` stand for `t` (hash, name, files): the fake reads no
    /// bencode.
    pub fn register(&self, t: &TestTorrent) {
        self.lock().registered.push(t.clone());
    }

    /// Every call so far, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    /// Every call so far, and forgets them.
    pub fn take_calls(&self) -> Vec<Call> {
        std::mem::take(&mut self.lock().calls)
    }

    /// The table, by hash.
    #[must_use]
    pub fn torrents(&self) -> Vec<TorrentStatus> {
        self.lock().torrents.values().cloned().collect()
    }

    /// The torrent of `hash`.
    #[must_use]
    pub fn get(&self, hash: &str) -> Option<TorrentStatus> {
        self.lock().torrents.get(&hash.to_lowercase()).cloned()
    }

    /// The last limits set.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.lock().limits
    }

    /// Whether `close` was called.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.lock().closed
    }
}

/// The paths a registered torrent writes under `save_path`.
fn targets(t: &TestTorrent, save_path: &Path) -> Vec<(PathBuf, u64)> {
    let base = if t.files.len() == 1 && t.files[0].0 == t.name {
        save_path.to_path_buf()
    } else {
        save_path.join(&t.name)
    };
    t.files
        .iter()
        .map(|(f, len)| (f.split('/').fold(base.clone(), |p, s| p.join(s)), *len))
        .collect()
}

/// The first file in the way of `t`, or `None`.
fn in_the_way(t: &TestTorrent, save_path: &Path, reuse: bool) -> Option<PathBuf> {
    targets(t, save_path).into_iter().find_map(|(p, len)| {
        let meta = std::fs::metadata(&p).ok()?;
        (!(reuse && meta.is_file() && meta.len() == len)).then_some(p)
    })
}

/// Deletes `t`'s files under `save_path` and the folders below it that became empty.
fn delete_files(t: &TestTorrent, save_path: &Path) {
    for (p, _) in targets(t, save_path) {
        let _ = std::fs::remove_file(&p);
        let mut dir = p.parent();
        while let Some(d) = dir {
            if d == save_path || !d.starts_with(save_path) || std::fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
    }
}

impl TorrentEngine for FakeEngine {
    fn add(&self, req: &AddRequest) -> Result<(), Error> {
        let mut g = self.lock();
        g.calls.push(Call::Add(req.clone()));
        if g.closed {
            return Err(Error::Closed);
        }
        if let Some(t) = g.fails.get(&Op::Add) {
            return Err(Error::Failed(t.clone()));
        }
        let hash = req.info_hash.to_lowercase();
        if let Some(t) = g.add_fails.get(&hash) {
            return Err(Error::Failed(t.clone()));
        }
        if !req.save_path.is_absolute() {
            return Err(Error::Invalid(format!(
                "engine: save path {:?} must be an absolute path",
                req.save_path.display().to_string()
            )));
        }
        let save_path = req.save_path.display().to_string();
        let file = match &req.source {
            Source::File(bytes) => {
                let t = g.registered.iter().find(|t| &t.bytes == bytes).cloned();
                if let Some(t) = &t
                    && t.hash.to_lowercase() != hash
                {
                    return Err(Error::HashMismatch {
                        got: t.hash.to_lowercase(),
                        want: hash,
                    });
                }
                t
            }
            Source::Link(l) if l.is_empty() => {
                return Err(Error::Invalid(
                    "engine: the add names no torrent".to_owned(),
                ));
            }
            Source::Link(_) => None,
        };
        if let Some(t) = g.torrents.get_mut(&hash)
            && !(t.state == State::Failed && t.client_state == CLIENT_STATE_REFUSED)
        {
            if t.series_id.is_none() {
                t.series_id = req.series_id;
            }
            return Ok(());
        }
        if let Some(t) = &file
            && let Some(p) = in_the_way(t, &req.save_path, req.reuse_files)
        {
            return Err(Error::Refused {
                path: p.display().to_string(),
            });
        }
        let name = file
            .as_ref()
            .map_or_else(|| hash.clone(), |t| t.name.clone());
        let mut st = status(&hash, &name, &save_path, req.series_id);
        st.stopped = req.paused;
        if let Some(t) = &file {
            st.total_bytes = t.files.iter().map(|(_, n)| n).sum();
            if t.files.len() == 1 && t.files[0].0 == t.name {
                st.content_path = req.save_path.join(&t.name).display().to_string();
            }
        }
        if req.paused {
            "stopped".clone_into(&mut st.client_state);
        }
        if g.refused.contains(&hash) {
            st.state = State::Failed;
            CLIENT_STATE_REFUSED.clone_into(&mut st.client_state);
            st.error = refusal_text(&Path::new(&save_path).join(&hash).display().to_string());
            st.stopped = false;
        }
        g.torrents.insert(hash, st);
        Ok(())
    }

    fn list(&self) -> Result<Vec<TorrentStatus>, Error> {
        let mut g = self.lock();
        g.calls.push(Call::List);
        if g.closed {
            return Err(Error::Closed);
        }
        if let Some(t) = g.fails.get(&Op::List) {
            return Err(Error::Failed(t.clone()));
        }
        Ok(g.torrents.values().cloned().collect())
    }

    fn pause(&self, hash: &str) -> Result<(), Error> {
        self.set_stopped(hash, true, Op::Pause)
    }

    fn resume(&self, hash: &str) -> Result<(), Error> {
        self.set_stopped(hash, false, Op::Resume)
    }

    fn remove(&self, hash: &str, delete: bool) -> Result<(), Error> {
        let mut g = self.lock();
        g.calls.push(Call::Remove {
            hash: hash.to_owned(),
            delete_files: delete,
        });
        if g.closed {
            return Err(Error::Closed);
        }
        if let Some(t) = g.fails.get(&Op::Remove) {
            return Err(Error::Failed(t.clone()));
        }
        let key = hash.to_lowercase();
        if let Some(t) = g.torrents.remove(&key)
            && delete
            && let Some(reg) = g.registered.iter().find(|r| r.hash.to_lowercase() == key)
        {
            delete_files(reg, Path::new(&t.save_path));
        }
        Ok(())
    }

    fn set_limits(&self, limits: Limits) -> Result<(), Error> {
        let mut g = self.lock();
        g.calls.push(Call::SetLimits(limits));
        if g.closed {
            return Err(Error::Closed);
        }
        g.limits = limits;
        Ok(())
    }

    fn close(&self) -> Result<(), Error> {
        self.lock().closed = true;
        Ok(())
    }
}

impl FakeEngine {
    fn set_stopped(&self, hash: &str, stopped: bool, op: Op) -> Result<(), Error> {
        let mut g = self.lock();
        g.calls.push(if stopped {
            Call::Pause(hash.to_owned())
        } else {
            Call::Resume(hash.to_owned())
        });
        if g.closed {
            return Err(Error::Closed);
        }
        if let Some(t) = g.fails.get(&op) {
            return Err(Error::Failed(t.clone()));
        }
        let t = g
            .torrents
            .get_mut(&hash.to_lowercase())
            .ok_or_else(|| Error::NotFound(hash.to_owned()))?;
        t.stopped = stopped;
        if t.state != State::Failed {
            match (stopped, t.state) {
                (true, State::Completed) => "complete",
                (true, _) => "stopped",
                (false, State::Completed) => "seeding",
                (false, State::Downloading) => "downloading",
                (false, State::Stalled) => "stalled",
                (false, State::Queued | State::Failed) => "queued",
            }
            .clone_into(&mut t.client_state);
        }
        Ok(())
    }
}
