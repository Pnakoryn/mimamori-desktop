//! The `SubsPlease` release source (#95, step 8), ported from mimamori v0.1.0
//! `internal/source/subsplease` (`subsplease.go`, `feed.go`, `schedule.go`, `adapter.go`):
//! the group's own RSS feed of its newest releases at one resolution, and its weekly
//! schedule. There is no text search (`docs/decisions/2026-12-18-95-subsplease-source.md`).

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::runtime::{Builder, Runtime};

use super::fetch::Fetch;
use super::{
    Cancel, Capabilities, Error, Limiter, Now, Query, Release, Sleep, Source, Store, gotime, gourl,
    http_client, magnet_hash, normalize_hash, parse_size, xml,
};

/// The source's name and the `source` of its releases.
pub const NAME: &str = "subsplease";
/// The default base URL.
pub const DEFAULT_BASE: &str = "https://subsplease.org";
/// The feeds `SubsPlease` offers.
pub const RESOLUTIONS: [&str; 3] = ["480", "720", "1080"];
/// How long the schedule is cached, whatever the feed TTL.
pub const SCHEDULE_TTL: Duration = Duration::from_hours(6);
/// The namespace of `SubsPlease`'s own RSS elements.
const NS: &str = "https://subsplease.org/rss";
const SCHEDULE_KEY: &str = "subsplease:schedule:raw";
const DEFAULT_RESOLUTION: &str = "1080";
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_TTL: Duration = Duration::from_secs(300);
const DEFAULT_RETRIES: u32 = 3;
const DEFAULT_BACKOFF: Duration = Duration::from_secs(5);

/// Go's `subsplease.Options`. Zero values pick the defaults.
pub struct Options {
    /// Empty: [`DEFAULT_BASE`].
    pub base_url: String,
    /// One of [`RESOLUTIONS`]; empty: `1080`.
    pub resolution: String,
    /// The minimum gap between requests; zero: 5 s.
    pub min_interval: Duration,
    /// `None`: no cache reads or writes (Go: negative); `Some(ZERO)`: 5 min.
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
            resolution: String::new(),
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

/// The options after the defaults; `base_url` as Go's `base.String()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub base_url: String,
    pub resolution: String,
    pub min_interval: Duration,
    /// `None`: the cache is off.
    pub cache_ttl: Option<Duration>,
    pub max_retries: u32,
    pub backoff: Duration,
    pub user_agent: String,
}

/// One show of the weekly schedule; weekday 0 is Sunday; time "HH:MM" UTC as sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleEntry {
    pub title: String,
    pub page: String,
    pub weekday: u8,
    pub time: String,
}

/// The `SubsPlease` client. Clones share the limiter.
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
    /// `Error::Parse` when the base URL is not an http(s) URL with a host, or the
    /// resolution is not one of [`RESOLUTIONS`].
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
            .filter(|u| (u.scheme == "http" || u.scheme == "https") && !u.host.is_empty())
            .ok_or_else(|| Error::Parse(format!("subsplease: invalid base URL {base_url:?}")))?;
        let resolution = if o.resolution.is_empty() {
            DEFAULT_RESOLUTION.to_owned()
        } else {
            o.resolution
        };
        if !RESOLUTIONS.contains(&resolution.as_str()) {
            return Err(Error::Parse(format!(
                "subsplease: resolution {resolution:?} is not one of {}",
                RESOLUTIONS.join(", ")
            )));
        }
        let min_interval = if o.min_interval.is_zero() {
            DEFAULT_INTERVAL
        } else {
            o.min_interval
        };
        let resolved = Resolved {
            base_url: base.string(),
            resolution,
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

    /// The base URL with `dir` under its path and `query` as the raw query.
    fn url(&self, dir: &str, query: String) -> String {
        let mut u = self.base.clone();
        let mut path = u.path.clone();
        while path.last() == Some(&b'/') {
            path.pop();
        }
        path.extend_from_slice(dir.as_bytes());
        u.set_path(path);
        u.raw_query = query;
        u.string()
    }

    /// Go's `feedURL`: the torrent variant of the feed (`t` has no value).
    #[must_use]
    pub fn feed_url(&self) -> String {
        self.url("/rss/", format!("t&r={}", self.resolved.resolution))
    }

    /// Go's `scheduleURL`.
    #[must_use]
    pub fn schedule_url(&self) -> String {
        self.url(
            "/api/",
            gourl::encode_values(&[("f", "schedule"), ("tz", "UTC")]),
        )
    }

    /// The client clock's Unix seconds.
    fn now_unix(&self) -> i64 {
        i64::try_from((self.now)().as_secs()).unwrap_or(i64::MAX)
    }

    async fn fetch(&self, url: &str) -> Result<Vec<u8>, Error> {
        Fetch {
            name: NAME,
            http: &self.http,
            user_agent: &self.resolved.user_agent,
            limiter: &self.limiter,
            cancel: &self.cancel,
            now: &self.now,
            max_retries: self.resolved.max_retries,
            backoff: self.resolved.backoff,
        }
        .get(url)
        .await
    }

    /// The cached body of `key`, when there is a store and the cache is on.
    fn cached(&self, key: &str) -> Option<Vec<u8>> {
        let st = self.store.as_ref()?;
        self.resolved.cache_ttl?;
        st.cache_get(key, self.now_unix()).ok().flatten()
    }

    /// Go's `Search`: only the latest feed exists, so text is refused; the cached feed when
    /// it parses, else the feed fetched (and cached); the releases are persisted either way.
    ///
    /// # Errors
    /// `Error::Http` for a text search, `Error::Cancelled`, `Error::Blocked`,
    /// `Error::Status`, a feed that does not parse, or the store's error from persisting.
    pub async fn search(&self, q: &Query) -> Result<Vec<Release>, Error> {
        if !q.text.trim().is_empty() {
            return Err(Error::Http(
                "subsplease: only the latest feed is available, not text searches".to_owned(),
            ));
        }
        let url = self.feed_url();
        let key = cache_key(&url);
        if let Some(body) = self.cached(&key)
            && let Ok(rels) = parse_feed(&body)
        {
            return self.persist(rels);
        }
        let body = self.fetch(&url).await?;
        let rels = parse_feed(&body)?;
        if let Some((st, ttl)) = self.store.as_ref().zip(self.resolved.cache_ttl) {
            // A failed cache write only costs a repeat request later.
            let _ = st.cache_set(&key, &body, ttl, self.now_unix());
        }
        self.persist(rels)
    }

    /// Go's `persist`: a release another source stored first is returned as that source
    /// stored it; the others are upserted. `now` is read once.
    fn persist(&self, rels: Vec<Release>) -> Result<Vec<Release>, Error> {
        let Some(st) = &self.store else {
            return Ok(rels);
        };
        let now = self.now_unix();
        let mut out = Vec::with_capacity(rels.len());
        for r in rels {
            if let Some(old) = st.get_release(&r.info_hash)?
                && old.source != NAME
            {
                out.push(Release::from_stored(&old));
                continue;
            }
            st.upsert_release(&r.to_stored(), now)?;
            out.push(r);
        }
        Ok(out)
    }

    /// Go's `Schedule`: the weekly schedule (UTC), cached for [`SCHEDULE_TTL`].
    ///
    /// # Errors
    /// `Error::Cancelled`, `Error::Blocked`, `Error::Status`, `Error::Http` or a body that
    /// does not parse (`Error::Parse`).
    pub async fn schedule(&self) -> Result<Vec<ScheduleEntry>, Error> {
        if let Some(body) = self.cached(SCHEDULE_KEY)
            && let Ok(es) = parse_schedule(&body)
        {
            return Ok(es);
        }
        let body = self.fetch(&self.schedule_url()).await?;
        let es = parse_schedule(&body)?;
        if let Some(st) = &self.store
            && self.resolved.cache_ttl.is_some()
        {
            let _ = st.cache_set(SCHEDULE_KEY, &body, SCHEDULE_TTL, self.now_unix());
        }
        Ok(es)
    }

    /// The feed with info hashes and nothing else.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        Capabilities {
            latest_feed: true,
            info_hash: true,
            ..Capabilities::default()
        }
    }
}

/// The cache key of a feed URL: `subsplease:rss:` and the URL's SHA-256 in lower-case hex.
#[must_use]
pub fn cache_key(url: &str) -> String {
    Sha256::digest(url.as_bytes())
        .iter()
        .fold(String::from("subsplease:rss:"), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Go's zero time (0001-01-01 00:00:00 UTC) in Unix seconds.
const GO_ZERO_TIME: i64 = -62_135_596_800;

/// Go's `parseFeed`: items without a usable hash, title or link are skipped.
///
/// # Errors
/// `Error::Parse("subsplease: parse feed: ...")` when the XML decoder fails.
pub fn parse_feed(body: &[u8]) -> Result<Vec<Release>, Error> {
    let root =
        xml::decode_root(body).map_err(|e| Error::Parse(format!("subsplease: parse feed: {e}")))?;
    let items = root
        .children("channel", None)
        .flat_map(|ch| ch.children("item", None));
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for it in items {
        let link = it.field("link", None).trim();
        let mut hash = normalize_hash(it.field("guid", None));
        if hash.is_empty() {
            hash = magnet_hash(link);
        }
        let title = it.field("title", None).trim();
        if hash.is_empty() || title.is_empty() || seen.contains(&hash) {
            continue;
        }
        let view_url = if link.starts_with("http://") || link.starts_with("https://") {
            link.strip_suffix("/torrent").unwrap_or_default()
        } else if link.starts_with("magnet:") {
            ""
        } else {
            continue;
        };
        let pub_date = gotime::parse(gotime::RFC1123Z, it.field("pubDate", None).trim())
            .filter(|t| *t != (GO_ZERO_TIME, 0))
            .map(|(secs, _)| secs);
        out.push(Release {
            source: NAME.to_owned(),
            info_hash: hash.clone(),
            title: title.to_owned(),
            link: link.to_owned(),
            view_url: view_url.to_owned(),
            size: parse_size(it.field("size", Some(NS))),
            pub_date,
            ..Release::default()
        });
        seen.insert(hash);
    }
    Ok(out)
}

/// Go's `parseSchedule`: Go's `json.Unmarshal` rules for a `{schedule: {day: [...]}}`
/// body.
///
/// # Errors
/// `Error::Parse("subsplease: schedule: ...")`.
pub fn parse_schedule(body: &[u8]) -> Result<Vec<ScheduleEntry>, Error> {
    let fail = |t: &str| Error::Parse(format!("subsplease: schedule: {t}"));
    let v: Value = serde_json::from_str(&sanitize_json(body)).map_err(|e| {
        if e.is_eof() {
            fail("unexpected end of JSON input")
        } else {
            fail(&e.to_string())
        }
    })?;
    let sched = match &v {
        Value::Null => None,
        Value::Object(m) => match field(m, "schedule") {
            None | Some(Value::Null) => None,
            Some(Value::Object(d)) => Some(d),
            Some(other) => {
                return Err(fail(&format!(
                    "json: cannot unmarshal {} into Go struct field .schedule of type map",
                    kind(other)
                )));
            }
        },
        other => {
            return Err(fail(&format!(
                "json: cannot unmarshal {} into Go value of type struct",
                kind(other)
            )));
        }
    };
    let Some(sched) = sched else {
        return Err(Error::Parse(
            "subsplease: schedule: response has no schedule".to_owned(),
        ));
    };
    let mut out = Vec::new();
    for (weekday, name) in [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ]
    .iter()
    .enumerate()
    {
        let day = match sched.get(*name) {
            None | Some(Value::Null) => continue,
            Some(Value::Array(a)) => a,
            Some(other) => {
                return Err(fail(&format!(
                    "json: cannot unmarshal {} into Go struct field .schedule.{name} of type []entry",
                    kind(other)
                )));
            }
        };
        for (i, e) in day.iter().enumerate() {
            let at = format!(".schedule.{name}.{i}");
            let obj = match e {
                Value::Null => None,
                Value::Object(m) => Some(m),
                other => {
                    return Err(fail(&format!(
                        "json: cannot unmarshal {} into Go struct field {at} of type entry",
                        kind(other)
                    )));
                }
            };
            let text = |key: &str| -> Result<String, Error> {
                match obj.and_then(|m| field(m, key)) {
                    None | Some(Value::Null) => Ok(String::new()),
                    Some(Value::String(s)) => Ok(s.clone()),
                    Some(other) => Err(fail(&format!(
                        "json: cannot unmarshal {} into Go struct field {at}.{key} of type string",
                        kind(other)
                    ))),
                }
            };
            out.push(ScheduleEntry {
                title: text("title")?,
                page: text("page")?,
                // At most 6.
                weekday: u8::try_from(weekday).unwrap_or(0),
                time: text("time")?,
            });
        }
    }
    Ok(out)
}

/// A struct field of Go's decoder: the exact key, else a case-insensitive match.
fn field<'a>(m: &'a serde_json::Map<String, Value>, name: &str) -> Option<&'a Value> {
    m.get(name).or_else(|| {
        m.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    })
}

/// Go's name of a JSON value's kind in its errors.
fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// What `serde_json` rejects and Go accepts: invalid UTF-8 and a lone or invalid surrogate
/// escape are U+FFFD.
fn sanitize_json(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let chars: Vec<char> = text.chars().collect();
    let hex4 = |at: usize| -> Option<u32> {
        let s: String = chars.get(at..at + 4)?.iter().collect();
        if s.bytes().all(|b| b.is_ascii_hexdigit()) {
            u32::from_str_radix(&s, 16).ok()
        } else {
            None
        }
    };
    let mut out = String::with_capacity(text.len());
    let mut in_str = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if !in_str {
            in_str = c == '"';
            out.push(c);
            i += 1;
        } else if c == '"' {
            in_str = false;
            out.push(c);
            i += 1;
        } else if c != '\\' {
            out.push(c);
            i += 1;
        } else if chars.get(i + 1) == Some(&'u')
            && let Some(u) = hex4(i + 2)
        {
            let pair = (0xD800..0xDC00).contains(&u)
                && chars.get(i + 6) == Some(&'\\')
                && chars.get(i + 7) == Some(&'u')
                && hex4(i + 8).is_some_and(|lo| (0xDC00..0xE000).contains(&lo));
            if pair {
                out.extend(&chars[i..i + 12]);
                i += 12;
            } else {
                if (0xD800..0xE000).contains(&u) {
                    out.push_str("\\uFFFD");
                } else {
                    out.extend(&chars[i..i + 6]);
                }
                i += 6;
            }
        } else {
            out.push(c);
            if let Some(n) = chars.get(i + 1) {
                out.push(*n);
            }
            i += 2;
        }
    }
    out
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

    /// The weekly schedule.
    ///
    /// # Errors
    /// As [`Client::schedule`].
    pub fn schedule(&self) -> Result<Vec<ScheduleEntry>, Error> {
        self.rt.block_on(self.client.schedule())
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
