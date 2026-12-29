//! The torrent engine (#109), ported in shape from mimamori v0.1.0 `internal/client`
//! (`DownloadClient`, `Torrent`, `AddRequest`, the refusal). Everything is synchronous; the trait
//! is `Send + Sync` and shared as `Arc<dyn TorrentEngine>`. `crate::client` stays the wanted
//! calculation's view of a client; `Lister` adapts an engine to it.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::client::{self, TorrentLister};

pub use crate::client::TorrentState as State;

pub mod librqbit;
pub mod managed;

/// `TorrentStatus::client_state` of a torrent refused because a file is in the way.
pub const CLIENT_STATE_REFUSED: &str = "refused";

/// What follows the path in a refusal text (Go's `inTheWay`).
const IN_THE_WAY: &str = " already exists; the torrent would write over it";

/// Where the torrent comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A `magnet:` link or an http(s) `.torrent` URL.
    Link(String),
    /// The bytes of a `.torrent` file.
    File(Vec<u8>),
}

/// One add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddRequest {
    /// The release's hash, lower-case hex; the torrent must have it.
    pub info_hash: String,
    pub source: Source,
    /// Absolute: the series folder.
    pub save_path: PathBuf,
    pub series_id: Option<i64>,
    pub paused: bool,
    /// Existing files of this torrent may be verified and kept.
    pub reuse_files: bool,
}

/// One torrent as the engine lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct TorrentStatus {
    pub hash: String,
    pub name: String,
    pub series_id: Option<i64>,
    /// As added.
    pub save_path: String,
    /// `save_path/name`: the file of a one-file torrent, the folder of a multi-file one.
    pub content_path: String,
    pub state: State,
    /// metadata|checking|queued|stopped|stalled|downloading|seeding|complete|refused|error
    pub client_state: String,
    /// 0..=1; 1 only when every piece is verified.
    pub progress: f64,
    pub stopped: bool,
    pub seeds: u32,
    pub peers: u32,
    pub have_bytes: u64,
    pub total_bytes: u64,
    /// Bytes uploaded since the torrent last started.
    pub uploaded: u64,
    pub down_bps: u64,
    pub up_bps: u64,
    pub error: String,
}

impl TorrentStatus {
    /// Whether the torrent was refused because a file is in the way (Go `Torrent.Refused`).
    #[must_use]
    pub fn refused(&self) -> bool {
        self.state == State::Failed && self.client_state == CLIENT_STATE_REFUSED
    }

    /// The path of the file in the way, when the torrent is refused for one.
    #[must_use]
    pub fn file_in_the_way(&self) -> Option<&str> {
        if self.refused() {
            file_in_the_way(&self.error)
        } else {
            None
        }
    }
}

/// The path of the file in the way named by a refusal text, if it is one (Go `FileInTheWay`):
/// the text before the suffix, when that is an absolute path.
#[must_use]
pub fn file_in_the_way(reason: &str) -> Option<&str> {
    reason
        .strip_suffix(IN_THE_WAY)
        .filter(|p| Path::new(p).is_absolute())
}

/// Speed limits in bytes per second; 0 is unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub download_bps: u64,
    pub upload_bps: u64,
}

/// An engine failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The engine was closed.
    Closed,
    /// A file of the torrent is in the way (Go `InTheWayError`).
    Refused { path: String },
    /// The torrent's hash is not the release's.
    HashMismatch { got: String, want: String },
    /// A bad request; the text is the message.
    Invalid(String),
    /// No torrent has this hash.
    NotFound(String),
    /// The engine's store failed.
    Store(String),
    /// Any other failure.
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Closed => f.write_str("engine: shut down"),
            Error::Refused { path } => write!(f, "{path}{IN_THE_WAY}"),
            Error::HashMismatch { got, want } => {
                write!(
                    f,
                    "engine: the torrent's info hash is {got}, not the release's {want}"
                )
            }
            Error::NotFound(hash) => write!(f, "engine: no torrent {hash}"),
            Error::Invalid(t) | Error::Store(t) | Error::Failed(t) => f.write_str(t),
        }
    }
}

impl std::error::Error for Error {}

/// A torrent client the app downloads with (Go's `DownloadClient`).
///
/// The contract (`tests/common/engine_contract.rs::run` checks it):
/// - `add`: the torrent is listed when it returns; `paused` lists it `stopped`. The same hash
///   again is `Ok`, the torrent stays, a missing `series_id` is adopted and a set one kept. A
///   listed refusal of the hash is replaced: adding again is a new try. A torrent whose hash
///   differs from `info_hash` is `HashMismatch`; a relative save path is `Invalid`.
/// - Files in the way: without `reuse_files` any file of the torrent that exists refuses it
///   (even one with the right bytes); with it, an existing file whose size equals the
///   torrent's file length is kept and its pieces verified, any other refuses. Nothing is
///   written over a file, and nothing at all before the check. The refusal is `add`'s error
///   (`Refused { path }`, the first file in the way) when the file list is known at `add` (a
///   `.torrent`), else a listed entry: state `Failed`, `client_state` `"refused"`, `error`
///   the refusal text.
/// - `uploaded` counts bytes uploaded since the torrent last started; it starts again at 0
///   after `resume` and after a restart.
/// - `remove` of an unknown hash is `Ok`. With `delete_files` the torrent's files and the
///   folders it left empty go, never other files. `pause`/`resume` twice is `Ok`; of an
///   unknown hash `NotFound(hash)`. After `close` every call is `Closed`; `close` twice is
///   `Ok`.
/// - `list` is sorted by hash, hashes are lower-case, `progress` is within 0..=1.
/// - Safe for concurrent use.
pub trait TorrentEngine: Send + Sync {
    /// Adds a torrent.
    ///
    /// # Errors
    /// See the contract above.
    fn add(&self, req: &AddRequest) -> Result<(), Error>;

    /// Every torrent, sorted by hash.
    ///
    /// # Errors
    /// `Closed`, or any failure of the engine.
    fn list(&self) -> Result<Vec<TorrentStatus>, Error>;

    /// Stops the torrent of `hash`.
    ///
    /// # Errors
    /// `NotFound` for an unknown hash, `Closed`.
    fn pause(&self, hash: &str) -> Result<(), Error>;

    /// Starts the torrent of `hash` again.
    ///
    /// # Errors
    /// `NotFound` for an unknown hash, `Closed`.
    fn resume(&self, hash: &str) -> Result<(), Error>;

    /// Removes the torrent of `hash`, and its files when `delete_files`.
    ///
    /// # Errors
    /// `Closed`, or any failure of the engine.
    fn remove(&self, hash: &str, delete_files: bool) -> Result<(), Error>;

    /// Sets the speed limits.
    ///
    /// # Errors
    /// `Closed`, or any failure of the engine.
    fn set_limits(&self, limits: Limits) -> Result<(), Error>;

    /// Shuts the engine down.
    ///
    /// # Errors
    /// Any failure while shutting down.
    fn close(&self) -> Result<(), Error>;
}

/// Reads an engine as the wanted calculation's `TorrentLister`; every engine torrent is ours,
/// so the tag is ignored.
pub struct Lister<'a>(pub &'a dyn TorrentEngine);

impl TorrentLister for Lister<'_> {
    fn list(
        &self,
        _tag: &str,
    ) -> Result<Vec<client::Torrent>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self
            .0
            .list()?
            .into_iter()
            .map(|t| client::Torrent {
                hash: t.hash,
                state: t.state,
            })
            .collect())
    }
}
