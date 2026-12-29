//! The nyaa.si RSS release source (#95, step 8), ported from mimamori v0.1.0
//! `internal/source/nyaa` (`nyaa.go`, `feed.go`, `adapter.go`): a rate limiter, a real
//! `User-Agent`, a short-lived response cache in the store, backoff on 429 and 5xx, and
//! HTML answers (protection pages) reported as `Error::Blocked`
//! (`docs/decisions/2026-12-18-95-nyaa-source.md`).

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest as _, Sha256};
use tokio::runtime::{Builder, Runtime};

use super::fetch::Fetch;
use super::{
    Cancel, Capabilities, Error, Limiter, Now, Query, Release, Sleep, Source, Store, gotime, gourl,
    http_client, parse_size, xml,
};

/// The source's name and the `source` of its releases.
pub const NAME: &str = "nyaa";
/// The default base URL.
pub const DEFAULT_BASE: &str = "https://nyaa.si";
/// The namespace of nyaa's own RSS elements.
const NS: &str = "https://nyaa.si/xmlns/nyaa";

const DEFAULT_INTERVAL: Duration = Duration::from_secs(3);
const DEFAULT_TTL: Duration = Duration::from_secs(600);
const DEFAULT_RETRIES: u32 = 3;
const DEFAULT_BACKOFF: Duration = Duration::from_secs(5);

/// Go's `nyaa.Options`. Zero values pick the defaults.
pub struct Options {
    /// Empty: [`DEFAULT_BASE`].
    pub base_url: String,
    /// The minimum gap between requests; zero: 3 s.
    pub min_interval: Duration,
    /// `None`: no cache reads or writes (Go: negative); `Some(ZERO)`: 10 min.
    pub cache_ttl: Option<Duration>,
    /// Retries on 429 and 5xx. `None`: 3; `Some(0)`: none (Go: negative).
    pub max_retries: Option<u32>,
    /// The first backoff step, doubling per retry; zero: 5 s.
    pub backoff: Duration,
    /// Empty: [`super::USER_AGENT`].
    pub user_agent: String,
    /// `None`: `source::http_client().build()`.
    pub http: Option<reqwest::Client>,
    /// `None`: nothing is cached or persisted.
    pub store: Option<Arc<dyn Store>>,
    pub now: Now,
    pub sleep: Sleep,
    pub cancel: Cancel,
}

impl Options {
    /// The defaults with the system clock, `tokio::time::sleep`, a fresh `Cancel`, no store
    /// and the default HTTP client.
    #[must_use]
    pub fn production() -> Options {
        Options {
            base_url: String::new(),
            min_interval: Duration::ZERO,
            cache_ttl: Some(Duration::ZERO),
            max_retries: None,
            backoff: Duration::ZERO,
            user_agent: String::new(),
            http: None,
            store: None,
            now: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
            }),
            sleep: Arc::new(|d| Box::pin(tokio::time::sleep(d))),
            cancel: Cancel::new(),
        }
    }
}

/// The options after the defaults (Go's `c.opts`); `base_url` as Go's `base.String()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub base_url: String,
    pub min_interval: Duration,
    /// `None`: the cache is off.
    pub cache_ttl: Option<Duration>,
    pub max_retries: u32,
    pub backoff: Duration,
    pub user_agent: String,
}

/// The nyaa.si client. Clones share the limiter.
#[derive(Clone)]
pub struct Client {
    resolved: Resolved,
    base: gourl::Url,
    http: reqwest::Client,
    store: Option<Arc<dyn Store>>,
    now: Now,
    cancel: Cancel,
    limiter: Arc<Limiter>,
}

impl Client {
    /// Builds a client with the defaults applied.
    ///
    /// # Errors
    /// `Error::Parse("nyaa: invalid base URL ...")` when the base URL does not parse or has
    /// no scheme or host.
    ///
    /// # Panics
    /// When the default HTTP client cannot be built (no TLS backend).
    pub fn new(o: Options) -> Result<Client, Error> {
        let base_url = if o.base_url.is_empty() {
            DEFAULT_BASE.to_owned()
        } else {
            o.base_url
        };
        let base = gourl::parse(base_url.trim_end_matches('/'))
            .filter(|u| !u.scheme.is_empty() && !u.host.is_empty())
            .ok_or_else(|| Error::Parse(format!("nyaa: invalid base URL {base_url:?}")))?;
        let min_interval = if o.min_interval.is_zero() {
            DEFAULT_INTERVAL
        } else {
            o.min_interval
        };
        let resolved = Resolved {
            base_url: base.string(),
            min_interval,
            cache_ttl: o
                .cache_ttl
                .map(|t| if t.is_zero() { DEFAULT_TTL } else { t }),
            max_retries: o.max_retries.unwrap_or(DEFAULT_RETRIES),
            backoff: if o.backoff.is_zero() {
                DEFAULT_BACKOFF
            } else {
                o.backoff
            },
            user_agent: if o.user_agent.is_empty() {
                super::USER_AGENT.to_owned()
            } else {
                o.user_agent
            },
        };
        let http = o
            .http
            .unwrap_or_else(|| http_client().build().expect("build the HTTP client"));
        let limiter = Arc::new(Limiter::new(
            min_interval,
            Arc::clone(&o.now),
            Arc::clone(&o.sleep),
        ));
        Ok(Client {
            resolved,
            base,
            http,
            store: o.store,
            now: o.now,
            cancel: o.cancel,
            limiter,
        })
    }

    #[must_use]
    pub fn resolved(&self) -> &Resolved {
        &self.resolved
    }

    /// Go's `searchURL`: the RSS search of `q` under the base URL.
    #[must_use]
    pub fn search_url(&self, q: &Query) -> String {
        let category = if q.category.is_empty() {
            "0_0"
        } else {
            &q.category
        };
        let filter = q.filter.to_string();
        let mut values = vec![
            ("page", "rss"),
            ("q", q.text.as_str()),
            ("c", category),
            ("f", filter.as_str()),
        ];
        if !q.user.is_empty() {
            values.push(("u", q.user.as_str()));
        }
        let mut u = self.base.clone();
        let mut path = u.path.clone();
        while path.last() == Some(&b'/') {
            path.pop();
        }
        path.push(b'/');
        u.set_path(path);
        u.raw_query = gourl::encode_values(&values);
        u.string()
    }

    /// The client clock's Unix seconds.
    fn now_unix(&self) -> i64 {
        i64::try_from((self.now)().as_secs()).unwrap_or(i64::MAX)
    }

    /// Go's `Search`: the cached feed when it parses, else the feed fetched (and cached);
    /// the releases are persisted to the store either way.
    ///
    /// # Errors
    /// `Error::Cancelled`, `Error::Blocked`, `Error::Status`, `Error::Http`, a feed that
    /// does not parse (`Error::Parse`), or the store's error from persisting.
    pub async fn search(&self, q: &Query) -> Result<Vec<Release>, Error> {
        let url = self.search_url(q);
        let key = cache_key(&url);
        let cache = self.store.as_ref().zip(self.resolved.cache_ttl);
        if let Some((st, _)) = cache
            && let Ok(Some(body)) = st.cache_get(&key, self.now_unix())
            && let Ok(rels) = parse_feed(&body)
        {
            return self.persist(rels);
        }
        let body = Fetch {
            name: NAME,
            http: &self.http,
            user_agent: &self.resolved.user_agent,
            limiter: &self.limiter,
            cancel: &self.cancel,
            now: &self.now,
            max_retries: self.resolved.max_retries,
            backoff: self.resolved.backoff,
        }
        .get(&url)
        .await?;
        let rels = parse_feed(&body)?;
        if let Some((st, ttl)) = cache {
            // A failed cache write only costs a repeat request later.
            let _ = st.cache_set(&key, &body, ttl, self.now_unix());
        }
        self.persist(rels)
    }

    /// Go's `persist`: every release upserted in order, `now` read once.
    fn persist(&self, rels: Vec<Release>) -> Result<Vec<Release>, Error> {
        let Some(st) = &self.store else {
            return Ok(rels);
        };
        let now = self.now_unix();
        for r in &rels {
            st.upsert_release(&r.to_stored(), now)?;
        }
        Ok(rels)
    }

    /// nyaa's RSS has everything the planner uses.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        Capabilities {
            text_search: true,
            latest_feed: true,
            uploader: true,
            category: true,
            filter: true,
            info_hash: true,
            seeders: true,
            trusted: true,
        }
    }
}

/// The cache key of a search URL: `nyaa:rss:` and the URL's SHA-256 in lower-case hex.
#[must_use]
pub fn cache_key(url: &str) -> String {
    Sha256::digest(url.as_bytes())
        .iter()
        .fold(String::from("nyaa:rss:"), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Go's `parseFeed`: the items of the root's `channel` elements; an item without an info
/// hash is skipped.
///
/// # Errors
/// `Error::Parse("nyaa: parse feed: ...")` when the XML decoder fails.
pub fn parse_feed(body: &[u8]) -> Result<Vec<Release>, Error> {
    let root =
        xml::decode_root(body).map_err(|e| Error::Parse(format!("nyaa: parse feed: {e}")))?;
    let items = root
        .children("channel", None)
        .flat_map(|ch| ch.children("item", None));
    let mut out = Vec::new();
    for it in items {
        let nyaa = |local| it.field(local, Some(NS));
        let hash = nyaa("infoHash").trim().to_lowercase();
        if hash.is_empty() {
            continue;
        }
        let flag = |local| nyaa(local).trim().eq_ignore_ascii_case("yes");
        out.push(Release {
            source: NAME.to_owned(),
            info_hash: hash,
            title: it.field("title", None).trim().to_owned(),
            link: it.field("link", None).trim().to_owned(),
            view_url: it.field("guid", None).trim().to_owned(),
            category: nyaa("categoryId").trim().to_owned(),
            size: parse_size(nyaa("size")),
            seeders: atoi(nyaa("seeders")),
            leechers: atoi(nyaa("leechers")),
            downloads: atoi(nyaa("downloads")),
            trusted: flag("trusted"),
            remake: flag("remake"),
            pub_date: parse_date(it.field("pubDate", None)),
        });
    }
    Ok(out)
}

/// Go's zero time (0001-01-01 00:00:00 UTC) in Unix seconds.
const GO_ZERO_TIME: i64 = -62_135_596_800;

/// Go's `parseDate`: Unix seconds, `None` when no layout parses or the time is Go's zero
/// time.
#[must_use]
pub fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    [
        gotime::RFC1123Z,
        gotime::RFC1123,
        "Mon, 2 Jan 2006 15:04:05 -0700",
    ]
    .iter()
    .find_map(|l| gotime::parse(l, s))
    .filter(|t| *t != (GO_ZERO_TIME, 0))
    .map(|(secs, _)| secs)
}

/// Go's `strconv.Atoi` of the trimmed text with its error ignored: out of range saturates,
/// anything that is not an optionally signed run of ASCII digits is 0.
#[must_use]
pub fn atoi(s: &str) -> i64 {
    let s = s.trim();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return 0;
    }
    let mut n: i64 = 0;
    for c in digits.bytes() {
        let d = i64::from(c - b'0');
        n = match n.checked_mul(10).and_then(|n| {
            if neg {
                n.checked_sub(d)
            } else {
                n.checked_add(d)
            }
        }) {
            Some(n) => n,
            None => return if neg { i64::MIN } else { i64::MAX },
        };
    }
    n
}

/// The blocking `Source` the planner calls: a current-thread runtime that runs the client.
/// Call it from a plain thread, never inside an async runtime (`block_on` panics there).
pub struct Service {
    client: Client,
    rt: Runtime,
}

impl Service {
    /// Wraps `client` with a current-thread runtime.
    ///
    /// # Errors
    /// The runtime cannot be built.
    pub fn new(client: Client) -> std::io::Result<Service> {
        let rt = Builder::new_current_thread().enable_all().build()?;
        Ok(Service { client, rt })
    }
}

impl Source for Service {
    fn name(&self) -> &str {
        NAME
    }

    fn search(&self, q: &Query) -> Result<Vec<Release>, Error> {
        self.rt.block_on(self.client.search(q))
    }

    fn capabilities(&self) -> Capabilities {
        self.client.capabilities()
    }
}
