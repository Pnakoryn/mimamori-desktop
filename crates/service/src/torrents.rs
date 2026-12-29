//! Torrents the user finds and adds by hand (#199): a free-text search of a release source, a
//! magnet link or a `.torrent` file, added to the engine without a series.
//!
//! A torrent without a series is the user's own: tracking skips it, so it is never adopted,
//! never removed as stalled and never marks an episode (`dispatch::track`).

use rusqlite::Connection;

use crate::diskguard::Guard;
use crate::engine::{AddRequest, Source, TorrentEngine};
use crate::source::{self, Query, Release, magnet_hash};
use crate::store;

/// What the search looks in: nyaa's anime categories.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Category {
    #[default]
    English,
    AllAnime,
    Raw,
}

impl Category {
    pub const ALL: [Category; 3] = [Category::English, Category::AllAnime, Category::Raw];

    /// The nyaa category id.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Category::English => "1_2",
            Category::AllAnime => "1_0",
            Category::Raw => "1_4",
        }
    }
}

/// What the user gives to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// A search result.
    Release { info_hash: String, link: String },
    /// A pasted magnet link.
    Magnet(String),
    /// The bytes of a `.torrent` file.
    File(Vec<u8>),
}

/// Searches `src` for `text`; the source's own order (newest first).
///
/// # Errors
/// The source's text.
pub fn search(
    src: &dyn source::Source,
    text: &str,
    category: Category,
) -> Result<Vec<Release>, String> {
    let mut out = src
        .search(&Query {
            text: text.trim().to_owned(),
            category: category.id().to_owned(),
            ..Query::default()
        })
        .map_err(|e| e.to_string())?;
    // Nothing can be added without a hash.
    out.retain(|r| !r.info_hash.is_empty());
    Ok(out)
}

/// The info hash of a `.torrent` file, lower-case hex.
///
/// # Errors
/// When the bytes are no version 1 torrent.
pub fn file_hash(bytes: &[u8]) -> Result<String, String> {
    librqbit::torrent_from_bytes(bytes)
        .map(|t| t.info_hash.as_string())
        .map_err(|_| "This is not a .torrent file the app can read.".to_owned())
}

/// The hash and the engine source of `pick`.
fn resolve(pick: Pick) -> Result<(String, Source), String> {
    match pick {
        Pick::Release { info_hash, link } => Ok((info_hash.to_lowercase(), Source::Link(link))),
        Pick::Magnet(link) => {
            let link = link.trim().to_owned();
            let hash = magnet_hash(&link);
            if hash.is_empty() {
                return Err("This is not a magnet link with a torrent hash.".to_owned());
            }
            Ok((hash, Source::Link(link)))
        }
        Pick::File(bytes) => Ok((file_hash(&bytes)?, Source::File(bytes))),
    }
}

/// Adds `pick` to the engine, into the library's download folder, and returns its hash. Files
/// of the torrent that are already there are checked and kept.
///
/// # Errors
/// A pick that names no torrent, a torrent already in Downloads, no library folder, low disk
/// space, or the engine's text.
pub fn add(
    c: &Connection,
    engine: &dyn TorrentEngine,
    guard: Option<&Guard>,
    pick: Pick,
) -> Result<String, String> {
    let (hash, source) = resolve(pick)?;
    let have = engine.list().map_err(|e| e.to_string())?;
    if have.iter().any(|t| t.hash == hash && !t.refused()) {
        return Err("This torrent is already in Downloads.".to_owned());
    }
    let root = store::download_root(c)
        .map_err(|e| e.to_string())?
        .ok_or("Choose a library folder in Settings first.")?;
    if let Some(g) = guard {
        let st = g.status(c);
        if st.low {
            return Err(format!("Not added: {}.", st.reason()));
        }
    }
    engine
        .add(&AddRequest {
            info_hash: hash.clone(),
            source,
            save_path: root.path.into(),
            series_id: None,
            paused: false,
            reuse_files: true,
        })
        .map_err(|e| e.to_string())?;
    Ok(hash)
}
