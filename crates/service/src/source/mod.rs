//! Release sources (#95, step 8), ported from mimamori v0.1.0 `internal/source`
//! (`source.go`, `feed.go`, `limiter.go`): the `Source` and `Store` traits the adapters
//! implement and use, the feed helpers and the rate limiter
//! (`docs/decisions/2026-12-18-95-source-core.md`).

use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;

use crate::store;

pub mod feed;
pub(crate) mod fetch;
pub(crate) mod gotime;
pub(crate) mod gourl;
pub mod limiter;
pub mod nyaa;
pub mod subsplease;
pub(crate) mod xml;

pub use crate::anilist::{Now, Sleep};
pub use feed::{looks_like_html, magnet_hash, normalize_hash, parse_retry_after, parse_size};
pub use limiter::{Cancel, Limiter};

/// The sources' default `User-Agent` (Go's `"mimamori/" + version`).
pub const USER_AGENT: &str = concat!("mimamori-desktop/", env!("CARGO_PKG_VERSION"));

/// The sources' HTTP client: reqwest with a 30 s timeout, on rustls's ring provider. It
/// honours `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY` as Go's client does; tests that `resolve`
/// a host to a fake server add `.no_proxy()` (`docs/decisions/2026-12-18-95-nyaa-source.md`).
pub fn http_client() -> reqwest::ClientBuilder {
    // reqwest's rustls-no-provider needs a process-wide provider; another one may already be
    // installed, which is fine. ring is deprecated in rustls 0.23.48 but is the only provider
    // that builds without cmake (docs/decisions/2026-12-17-68-anilist-client.md).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder().timeout(std::time::Duration::from_secs(30))
}

/// Go's `isProtectionPage`: an HTML body whose first 16 KiB name an anti-bot challenge.
#[must_use]
pub fn is_protection_page(body: &[u8]) -> bool {
    if !looks_like_html(body) {
        return false;
    }
    let low = body[..body.len().min(16 << 10)].to_ascii_lowercase();
    [
        &b"ddos-guard"[..],
        b"ddos guard",
        b"just a moment",
        b"checking your browser",
        b"cf-browser-verification",
    ]
    .iter()
    .any(|m| low.windows(m.len()).any(|w| w == *m))
}

/// Go's `source.Query`: a search against a release source. Zero values mean "no
/// constraint".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// Free-text search terms.
    pub text: String,
    /// Source category id, e.g. "`1_2`".
    pub category: String,
    /// Source filter (nyaa `f=`: 0 none, 1 no remakes, 2 trusted only).
    pub filter: i64,
    /// Restrict to one uploader.
    pub user: String,
    pub season: i64,
    pub episode: i64,
}

/// Go's `source.Release`: one torrent offered by a source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Release {
    pub source: String,
    /// Lower-case hex.
    pub info_hash: String,
    pub title: String,
    /// The `.torrent` download URL.
    pub link: String,
    pub view_url: String,
    pub category: String,
    pub size: i64,
    pub seeders: i64,
    pub leechers: i64,
    pub downloads: i64,
    pub trusted: bool,
    pub remake: bool,
    /// Unix seconds; `None` when the source gave none.
    pub pub_date: Option<i64>,
}

impl Release {
    /// Go's `persist`: every field but category and downloads; `first_seen` and `last_seen`
    /// are 0 (the store sets them).
    #[must_use]
    pub fn to_stored(&self) -> store::Release {
        store::Release {
            info_hash: self.info_hash.clone(),
            source: self.source.clone(),
            title: self.title.clone(),
            link: self.link.clone(),
            view_url: self.view_url.clone(),
            size: self.size,
            seeders: self.seeders,
            leechers: self.leechers,
            trusted: self.trusted,
            remake: self.remake,
            pub_date: self.pub_date,
            first_seen: 0,
            last_seen: 0,
        }
    }

    /// Go's `subsplease.fromStore`: category is empty and downloads 0.
    #[must_use]
    pub fn from_stored(r: &store::Release) -> Release {
        Release {
            source: r.source.clone(),
            info_hash: r.info_hash.clone(),
            title: r.title.clone(),
            link: r.link.clone(),
            view_url: r.view_url.clone(),
            category: String::new(),
            size: r.size,
            seeders: r.seeders,
            leechers: r.leechers,
            downloads: 0,
            trusted: r.trusted,
            remake: r.remake,
            pub_date: r.pub_date,
        }
    }
}

/// Go's `source.Capabilities`: which `Query` and `Release` fields a source supports.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    pub text_search: bool,
    pub latest_feed: bool,
    pub uploader: bool,
    pub category: bool,
    pub filter: bool,
    pub info_hash: bool,
    pub seeders: bool,
    pub trusted: bool,
}

/// A source failure; `Display` is Go's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Go's `ErrBlocked`: a protection or other HTML page instead of the feed.
    Blocked,
    /// Go's `*StatusError`: an HTTP failure after the source's own retries.
    Status(u16),
    /// Go's `ctx.Err()` of a cancelled context.
    Cancelled,
    /// The carried text as it is.
    Parse(String),
    /// The carried text as it is.
    Store(String),
    /// The carried text as it is.
    Http(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Blocked => f.write_str("source: blocked by protection page"),
            Error::Status(c) => write!(f, "source: unexpected HTTP status {c}"),
            Error::Cancelled => f.write_str("context canceled"),
            Error::Parse(t) | Error::Store(t) | Error::Http(t) => f.write_str(t),
        }
    }
}

impl std::error::Error for Error {}

/// A release source (Go's `source.Source` with `Capable`).
///
/// `name` is the instance name and the `source` of its releases; `search` answers newest
/// first as the source orders them, no result is `Ok(vec![])`; query fields without a
/// capability are ignored.
pub trait Source: Send + Sync {
    fn name(&self) -> &str;
    /// # Errors
    /// `Error::Blocked`, `Error::Status`, `Error::Cancelled` or the adapter's own text.
    fn search(&self, q: &Query) -> Result<Vec<Release>, Error>;
    fn capabilities(&self) -> Capabilities;
}

/// The part of the store the adapters use (Go's `nyaa.Store` and `subsplease.Store`).
/// `now` is Unix seconds from the client's clock. A miss is `Ok(None)`, not an error.
pub trait Store: Send + Sync {
    /// # Errors
    /// `Error::Store` when the store fails.
    fn cache_get(&self, key: &str, now: i64) -> Result<Option<Vec<u8>>, Error>;
    /// `ttl > 0`: expires at `now + ttl` in whole seconds (Go: `time.Now().Add(ttl).Unix()`);
    /// zero: never expires.
    ///
    /// # Errors
    /// `Error::Store` when the store fails.
    fn cache_set(&self, key: &str, value: &[u8], ttl: Duration, now: i64) -> Result<(), Error>;
    /// # Errors
    /// `Error::Store` when the store fails.
    fn get_release(&self, info_hash: &str) -> Result<Option<store::Release>, Error>;
    /// # Errors
    /// `Error::Store` when the store fails.
    fn upsert_release(&self, r: &store::Release, now: i64) -> Result<(), Error>;
}

/// `source::Store` over the desktop's store. The app opens a second `store::Store` on the
/// same file for the sources (WAL, busy timeout 5 s), so the planner's connection stays its
/// own.
pub struct ConnStore {
    st: Mutex<store::Store>,
}

impl ConnStore {
    #[must_use]
    pub fn new(st: store::Store) -> ConnStore {
        ConnStore { st: Mutex::new(st) }
    }

    /// Runs `f` on the connection (tests and the planner's reads).
    pub fn with<T>(&self, f: impl FnOnce(&rusqlite::Connection) -> T) -> T {
        let st = self.st.lock().unwrap_or_else(PoisonError::into_inner);
        f(st.conn())
    }
}

impl Store for ConnStore {
    fn cache_get(&self, key: &str, now: i64) -> Result<Option<Vec<u8>>, Error> {
        self.with(|c| store::cache_get(c, key, now))
            .map_err(|e| Error::Store(format!("store: cache get {key:?}: {e}")))
    }

    fn cache_set(&self, key: &str, value: &[u8], ttl: Duration, now: i64) -> Result<(), Error> {
        let expires = (!ttl.is_zero())
            .then(|| now.saturating_add(i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX)));
        self.with(|c| store::cache_set(c, key, value, expires))
            .map_err(|e| Error::Store(format!("store: cache set {key:?}: {e}")))
    }

    fn get_release(&self, info_hash: &str) -> Result<Option<store::Release>, Error> {
        self.with(|c| store::get_release(c, info_hash))
            .map_err(|e| Error::Store(format!("store: get release {info_hash:?}: {e}")))
    }

    fn upsert_release(&self, r: &store::Release, now: i64) -> Result<(), Error> {
        self.with(|c| store::upsert_release(c, r, now))
            .map_err(|e| Error::Store(format!("store: upsert release {:?}: {e}", r.info_hash)))
    }
}
