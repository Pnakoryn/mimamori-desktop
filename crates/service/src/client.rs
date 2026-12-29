//! The download client as far as the wanted calculation uses it, ported from mimamori
//! v0.1.0 `internal/client` (`DownloadClient.List`, `Torrent.Hash`, `Torrent.State`). The
//! torrent engine step adds the rest.

/// The tag mimamori puts on its torrents (`client.Tag`).
pub const TAG: &str = "mimamori";

/// A torrent's state as the client reports it (`client.State`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TorrentState {
    Queued,
    Downloading,
    Completed,
    Stalled,
    Failed,
}

/// One torrent of the client (`client.Torrent`, the fields the calculator reads).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Torrent {
    /// The info hash, in whatever case the client reports it.
    pub hash: String,
    pub state: TorrentState,
}

/// Lists the client's torrents (`client.DownloadClient.List`).
pub trait TorrentLister {
    /// The torrents carrying `tag` (all when empty).
    ///
    /// # Errors
    /// Any failure of the client; the caller must not take it as "no torrents".
    fn list(&self, tag: &str) -> Result<Vec<Torrent>, Box<dyn std::error::Error + Send + Sync>>;
}
