//! The `AniList` GraphQL client, ported from mimamori v0.1.0 (`internal/anilist`: `client.go`,
//! `limiter.go`, `viewer.go`, `list.go`, `listprovider.go`, `metadataprovider.go`,
//! `season.go`, `write.go`). One client serves both of Go's adapters: the list calls need the
//! token and fail without one before any request; the metadata calls (`lookup`, `search`,
//! `season`) never send it. Error texts are Go's (`tests/anilist_http.rs` pins them).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mimamori_core::anilist::{
    self as core, Collection, FuzzyDate, media_id, to_media, token_expiry,
};
use mimamori_core::metadata::{self, ExternalId, SeasonEntry};
use reqwest::header::{ACCEPT, HeaderMap};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

pub const ENDPOINT: &str = "https://graphql.anilist.co";

/// Time since the Unix epoch (Go's `Options.Now`); the limiter reads it.
pub type Now = Arc<dyn Fn() -> Duration + Send + Sync>;
/// Go's `Options.Sleep`: production is `tokio::time::sleep`.
pub type Sleep = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub struct Options {
    /// [`ENDPOINT`] in production.
    pub url: String,
    /// The implicit-grant token from the desktop's secrets file.
    pub token: Option<String>,
    pub now: Now,
    pub sleep: Sleep,
}

impl Options {
    /// The production options: [`ENDPOINT`], the system clock and `tokio::time::sleep`.
    #[must_use]
    pub fn production(token: Option<String>) -> Options {
        Options {
            url: ENDPOINT.to_owned(),
            token,
            now: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
            }),
            sleep: Arc::new(|d| Box::pin(tokio::time::sleep(d))),
        }
    }
}

/// A failed call; `Display` is Go's error text exactly.
#[derive(Debug)]
pub struct Error {
    text: String,
    /// Go's `ErrNotFound`: an HTTP 404 or a GraphQL error saying "not found".
    not_found: bool,
}

impl Error {
    fn new(text: impl Into<String>) -> Error {
        Error {
            text: text.into(),
            not_found: false,
        }
    }

    /// Go's `ErrNotFound`: the anime or entry is not on `AniList`.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        self.not_found
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Error {}

/// The logged-in user (`Viewer`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub score_format: String,
}

/// `animelist.Account`: `expires` is the token's JWT `exp` (Unix seconds).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
    #[serde(rename = "expires_unix")]
    pub expires: Option<i64>,
    pub score_format: String,
}

/// `animelist.Entry` as `list` and `save_entry` return it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListEntry {
    pub id: ExternalId,
    pub ids: Vec<ExternalId>,
    pub status: String,
    pub progress: i64,
    pub media: metadata::Media,
}

/// A `FuzzyDateInput`. The caller turns its local time into a date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: i64,
    pub month: i64,
    pub day: i64,
}

/// What `save_entry` writes; `None` fields (and a score of 0) are not sent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntryUpdate {
    pub status: String,
    pub progress: Option<i64>,
    pub score: Option<f64>,
    pub started_at: Option<Date>,
    pub completed_at: Option<Date>,
}

/// What `save_full` writes (desktop only): only the `Some` fields are sent. A score of 0 and
/// empty notes are sent, since they clear the field. Dates are fuzzy strings (`YYYY`,
/// `YYYY-MM` or `YYYY-MM-DD`) and cannot be cleared yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FullUpdate {
    pub status: Option<String>,
    pub progress: Option<i64>,
    /// In the user's score format.
    pub score: Option<f64>,
    /// Rewatches.
    pub repeat: Option<i64>,
    pub notes: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

/// The checks `save_full` makes of its input before any request: the status, progress,
/// repeat count and dates.
///
/// # Errors
/// The first invalid field, with `save_full`'s text.
pub fn check_update(u: &FullUpdate) -> Result<(), Error> {
    if let Some(s) = &u.status
        && !LIST_STATUSES.contains(&s.as_str())
    {
        return Err(Error::new(format!("anilist: unknown list status {s:?}")));
    }
    if let Some(p) = u.progress
        && p < 0
    {
        return Err(Error::new(format!("anilist: progress {p}")));
    }
    if let Some(r) = u.repeat
        && r < 0
    {
        return Err(Error::new(format!("anilist: repeat count {r}")));
    }
    for s in [&u.started_at, &u.completed_at].into_iter().flatten() {
        if date_input(s).is_none() {
            return Err(Error::new(format!("anilist: invalid date {s:?}")));
        }
    }
    Ok(())
}

/// A list entry with the desktop's extra fields, as `list_full` and `save_full` return it.
#[derive(Debug, Clone, PartialEq)]
pub struct FullEntry {
    pub entry: ListEntry,
    /// In the user's score format; 0 is no score.
    pub score: f64,
    /// Rewatches.
    pub repeat: i64,
    pub notes: String,
    /// Fuzzy dates: `YYYY`, `YYYY-MM` or `YYYY-MM-DD`; "" unknown.
    pub started_at: String,
    pub completed_at: String,
    /// The entry's last change, Unix seconds.
    pub updated_at: Option<i64>,
}

// The query texts are Go's constants byte for byte.
macro_rules! media_fields {
    () => {
        concat!(
            "id idMal\n",
            "          title { romaji english native }\n",
            "          synonyms format status episodes\n",
            "          nextAiringEpisode { episode airingAt }\n",
            "          seasonYear startDate { year }\n",
            "          coverImage { large }\n",
            "          relations { edges { relationType node { id } } }",
        )
    };
}

const VIEWER_QUERY: &str = "query { Viewer { id name mediaListOptions { scoreFormat } } }";

const LIST_QUERY: &str = concat!(
    "query ($userId: Int, $statuses: [MediaListStatus], $chunk: Int, $perChunk: Int) {\n",
    "  MediaListCollection(userId: $userId, type: ANIME, status_in: $statuses, chunk: $chunk, perChunk: $perChunk) {\n",
    "    hasNextChunk\n",
    "    lists {\n",
    "      entries {\n",
    "        status\n",
    "        progress\n",
    "        media {\n",
    "          ",
    media_fields!(),
    "\n",
    "        }\n",
    "      }\n",
    "    }\n",
    "  }\n",
    "}",
);

const MEDIA_BY_IDS_QUERY: &str = concat!(
    "query ($ids: [Int]) {\n",
    "  Page(page: 1, perPage: 50) {\n",
    "    media(id_in: $ids, type: ANIME) {\n",
    "      id format seasonYear\n",
    "      title { romaji english native }\n",
    "      relations { edges { relationType node { id } } }\n",
    "    }\n",
    "  }\n",
    "}",
);

const LOOKUP_QUERY: &str = concat!(
    "query ($ids: [Int], $malIds: [Int], $perPage: Int) {\n",
    "  Page(page: 1, perPage: $perPage) {\n",
    "    media(id_in: $ids, idMal_in: $malIds, type: ANIME) {\n",
    "      ",
    media_fields!(),
    "\n",
    "    }\n",
    "  }\n",
    "}",
);

const SEARCH_QUERY: &str = concat!(
    "query ($q: String, $perPage: Int) {\n",
    "  Page(page: 1, perPage: $perPage) {\n",
    "    media(search: $q, type: ANIME) {\n",
    "      ",
    media_fields!(),
    "\n",
    "    }\n",
    "  }\n",
    "}",
);

const SEASON_QUERY: &str = concat!(
    "query ($season: MediaSeason, $year: Int, $page: Int) {\n",
    "  Page(page: $page, perPage: 50) {\n",
    "    pageInfo { hasNextPage }\n",
    "    media(season: $season, seasonYear: $year, type: ANIME, isAdult: false, format_in: [TV, TV_SHORT, ONA, MOVIE], sort: POPULARITY_DESC) {\n",
    "      ",
    media_fields!(),
    "\n",
    "      startDate { year month day }\n",
    "    }\n",
    "  }\n",
    "}",
);

/// The desktop's own query (not Go's): the main studio of each media (step 10).
const STUDIOS_QUERY: &str = concat!(
    "query ($ids: [Int]) {\n",
    "  Page(page: 1, perPage: 50) {\n",
    "    media(id_in: $ids, type: ANIME) {\n",
    "      id\n",
    "      studios(isMain: true) { nodes { name } }\n",
    "    }\n",
    "  }\n",
    "}",
);

#[derive(Default, Deserialize)]
#[serde(default)]
struct StudioData {
    #[serde(rename = "Page")]
    page: Option<StudioPage>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StudioPage {
    media: Option<Vec<StudioMedia>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StudioMedia {
    id: i64,
    studios: Option<StudioConn>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StudioConn {
    nodes: Option<Vec<StudioNode>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StudioNode {
    name: Option<String>,
}

const SAVE_QUERY: &str = concat!(
    "mutation ($mediaId: Int, $status: MediaListStatus, $progress: Int, $score: Float, $startedAt: FuzzyDateInput, $completedAt: FuzzyDateInput) {\n",
    "  SaveMediaListEntry(mediaId: $mediaId, status: $status, progress: $progress, score: $score, startedAt: $startedAt, completedAt: $completedAt) {\n",
    "    id\n",
    "    status\n",
    "    progress\n",
    "    media {\n",
    "      ",
    media_fields!(),
    "\n",
    "    }\n",
    "  }\n",
    "}",
);

// The desktop's queries (not Go's): `anilist_http.json` pins Go's text, so these sit next to
// it (docs/decisions/2026-12-17-68-desktop-list-fields.md).
macro_rules! full_entry_fields {
    ($indent:literal) => {
        concat!(
            $indent,
            "status\n",
            $indent,
            "progress\n",
            $indent,
            "score\n",
            $indent,
            "repeat\n",
            $indent,
            "notes\n",
            $indent,
            "startedAt { year month day }\n",
            $indent,
            "completedAt { year month day }\n",
            $indent,
            "updatedAt\n",
        )
    };
}

const FULL_LIST_QUERY: &str = concat!(
    "query ($userId: Int, $statuses: [MediaListStatus], $chunk: Int, $perChunk: Int) {\n",
    "  MediaListCollection(userId: $userId, type: ANIME, status_in: $statuses, chunk: $chunk, perChunk: $perChunk) {\n",
    "    hasNextChunk\n",
    "    lists {\n",
    "      entries {\n",
    full_entry_fields!("        "),
    "        media {\n",
    "          ",
    media_fields!(),
    "\n",
    "        }\n",
    "      }\n",
    "    }\n",
    "  }\n",
    "}",
);

const FULL_SAVE_QUERY: &str = concat!(
    "mutation ($mediaId: Int, $status: MediaListStatus, $progress: Int, $score: Float, $repeat: Int, $notes: String, $startedAt: FuzzyDateInput, $completedAt: FuzzyDateInput) {\n",
    "  SaveMediaListEntry(mediaId: $mediaId, status: $status, progress: $progress, score: $score, repeat: $repeat, notes: $notes, startedAt: $startedAt, completedAt: $completedAt) {\n",
    "    id\n",
    full_entry_fields!("    "),
    "    media {\n",
    "      ",
    media_fields!(),
    "\n",
    "    }\n",
    "  }\n",
    "}",
);

const MEDIA_LIST_QUERY: &str = concat!(
    "query ($userId: Int, $mediaId: Int) {\n",
    "  MediaList(userId: $userId, mediaId: $mediaId, type: ANIME) { id }\n",
    "}",
);

const DELETE_QUERY: &str = concat!(
    "mutation ($id: Int) {\n",
    "  DeleteMediaListEntry(id: $id) { deleted }\n",
    "}",
);

/// Attempts per call: the first and three retries (429 and 5xx only).
const ATTEMPTS: u32 = 4;
/// The wait when `Retry-After` or `X-RateLimit-Reset` cannot be used.
const DEFAULT_WAIT: Duration = Duration::from_secs(60);
const BATCH: usize = 50;
const SEARCH_PER_PAGE: i64 = 10;
const LIST_PER_CHUNK: i64 = 500;
const LIST_MAX_CHUNKS: i64 = 20;
const SEASON_MAX_PAGES: i64 = 2;
const SEASONS: [&str; 4] = ["WINTER", "SPRING", "SUMMER", "FALL"];
const LIST_STATUSES: [&str; 6] = [
    "CURRENT",
    "PLANNING",
    "COMPLETED",
    "DROPPED",
    "PAUSED",
    "REPEATING",
];
/// Unix seconds of Go's zero time (0001-01-01T00:00:00Z), which the season start leaves out.
const GO_ZERO_UNIX: i64 = -62_135_596_800;

const ERR_NO_TOKEN: &str =
    "anilist: no account connected; connect one under Settings, Lists, AniList";
const ERR_UNAUTHORIZED: &str = "anilist: token rejected (invalid or expired); connect the account again under Settings, Lists, AniList";

/// The rate-limit state from the last response's headers.
#[derive(Default)]
struct Limiter {
    /// `X-RateLimit-Remaining`, once a response carried a readable one.
    remaining: Option<i64>,
    /// When the remaining count resets.
    reset: Duration,
    /// Until when a 429's `Retry-After` blocks requests.
    retry_until: Duration,
}

impl Limiter {
    fn update(&mut self, h: &HeaderMap, now: Duration) {
        let Some(n) = header(h, "X-RateLimit-Remaining").and_then(|v| v.parse::<i64>().ok()) else {
            return;
        };
        self.remaining = Some(n);
        self.reset = match header(h, "X-RateLimit-Reset").and_then(|v| v.parse::<i64>().ok()) {
            Some(t) => Duration::from_secs(u64::try_from(t).unwrap_or(0)),
            None => now + DEFAULT_WAIT,
        };
    }

    fn wait(&self, now: Duration) -> Duration {
        let mut until = self.retry_until;
        if self.remaining.is_some_and(|n| n <= 0) {
            until = until.max(self.reset);
        }
        until.saturating_sub(now)
    }
}

fn header<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name)?.to_str().ok().map(str::trim)
}

/// How long a 429 asks to wait: `Retry-After` in seconds or as a future HTTP date, else a
/// minute.
fn retry_after(h: &HeaderMap, now: Duration) -> Duration {
    let Some(v) = header(h, "Retry-After") else {
        return DEFAULT_WAIT;
    };
    if let Ok(n) = v.parse::<i64>() {
        return match u64::try_from(n) {
            Ok(n) if n > 0 => Duration::from_secs(n),
            _ => DEFAULT_WAIT,
        };
    }
    http_date(v)
        .and_then(|t| u64::try_from(t).ok())
        .and_then(|t| Duration::from_secs(t).checked_sub(now))
        .filter(|d| !d.is_zero())
        .unwrap_or(DEFAULT_WAIT)
}

/// An IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`) as Unix seconds.
fn http_date(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_, rest) = s.split_once(", ")?;
    let p: Vec<&str> = rest.split(' ').collect();
    let [day, month, year, time, "GMT"] = p.as_slice() else {
        return None;
    };
    let month = MONTHS.iter().position(|m| m == month)?;
    let t: Vec<i64> = time
        .split(':')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [h, mi, sec] = t.as_slice() else {
        return None;
    };
    let days = days_from_civil(year.parse().ok()?, i64::try_from(month).ok()? + 1, 1)?
        + day.parse::<i64>().ok()?
        - 1;
    Some(days * 86_400 + h * 3600 + mi * 60 + sec)
}

/// Days since 1970-01-01 of a proleptic Gregorian date; `month` is 1 to 12.
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    let (y, m, d) = (i128::from(year), i128::from(month), i128::from(day));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    i64::try_from(era * 146_097 + doe - 719_468).ok()
}

/// The start of a media's season as Go's `time.Date` reads the start date: an out-of-range
/// month or day rolls over (Feb 30 is Mar 2). `None` when a part is missing.
fn start_unix(d: Option<&FuzzyDate>) -> Option<i64> {
    let d = d?;
    let (year, month, day) = (d.year?, d.month?, d.day?);
    let m0 = month.checked_sub(1)?;
    let year = year.checked_add(m0.div_euclid(12))?;
    let first = days_from_civil(year, m0.rem_euclid(12) + 1, 1)?;
    let t = first
        .checked_add(day.checked_sub(1)?)?
        .checked_mul(86_400)?;
    (t != GO_ZERO_UNIX).then_some(t)
}

/// The trimmed body cut at 200 bytes plus `...`; each byte of a broken UTF-8 sequence becomes
/// U+FFFD (Go's JSON encoding of the string).
fn snippet(body: &[u8]) -> String {
    let t = match std::str::from_utf8(body) {
        Ok(s) => s.trim().as_bytes(),
        Err(_) => body.trim_ascii(),
    };
    let (cut, more) = if t.len() > 200 {
        (&t[..200], "...")
    } else {
        (t, "")
    };
    let mut out = String::new();
    for c in cut.utf8_chunks() {
        out.push_str(c.valid());
        out.extend(std::iter::repeat_n('\u{FFFD}', c.invalid().len()));
    }
    out.push_str(more);
    out
}

/// The GraphQL response envelope; an unreadable body is an empty one.
#[derive(Default)]
struct Envelope {
    /// `Some` when the key is there, `null` included.
    data: Option<Value>,
    errors: Vec<GqlError>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct GqlError {
    message: String,
    status: i64,
}

fn parse_envelope(body: &[u8]) -> Envelope {
    let Ok(Value::Object(mut m)) = serde_json::from_slice::<Value>(body) else {
        return Envelope::default();
    };
    Envelope {
        data: m.remove("data"),
        errors: m
            .remove("errors")
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
    }
}

fn status_line(status: reqwest::StatusCode) -> String {
    format!(
        "{} {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or_default()
    )
    .trim_end()
    .to_owned()
}

/// Go's `APIError`: the GraphQL messages, else the body snippet.
fn api_error(status: reqwest::StatusCode, env: &Envelope, body: &[u8]) -> Error {
    let messages: Vec<&str> = env.errors.iter().map(|e| e.message.as_str()).collect();
    let msg = if messages.is_empty() {
        snippet(body)
    } else {
        messages.join("; ")
    };
    let msg = if msg.is_empty() {
        status.canonical_reason().unwrap_or_default().to_owned()
    } else {
        msg
    };
    Error {
        text: format!("anilist: HTTP {}: {msg}", status.as_u16()),
        not_found: status == reqwest::StatusCode::NOT_FOUND
            || messages
                .iter()
                .any(|m| m.to_lowercase().contains("not found")),
    }
}

/// Reads `data` into `T`.
fn decode<T: DeserializeOwned>(data: Value) -> Result<T, Error> {
    serde_json::from_value(data).map_err(|e| Error::new(format!("anilist: decode data: {e}")))
}

#[derive(Deserialize)]
struct ViewerData {
    #[serde(rename = "Viewer")]
    viewer: Option<ViewerRaw>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ViewerRaw {
    id: i64,
    name: Option<String>,
    #[serde(rename = "mediaListOptions")]
    options: Option<ListOptions>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ListOptions {
    #[serde(rename = "scoreFormat")]
    score_format: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PageData {
    #[serde(rename = "Page")]
    page: Option<Page>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Page {
    #[serde(rename = "pageInfo")]
    page_info: Option<PageInfo>,
    media: Option<Vec<core::Media>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PageInfo {
    #[serde(rename = "hasNextPage")]
    has_next_page: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ListData {
    #[serde(rename = "MediaListCollection")]
    collection: Option<Collection>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SaveData {
    #[serde(rename = "SaveMediaListEntry")]
    entry: Option<core::Entry>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FullListData {
    #[serde(rename = "MediaListCollection")]
    collection: Option<FullCollection>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FullCollection {
    has_next_chunk: bool,
    lists: Option<Vec<FullList>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FullList {
    entries: Option<Vec<FullRaw>>,
}

/// A list entry with the desktop's fields, as `FULL_LIST_QUERY` and `FULL_SAVE_QUERY` read it.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FullRaw {
    status: Option<String>,
    progress: i64,
    score: Option<f64>,
    repeat: Option<i64>,
    notes: Option<String>,
    started_at: Option<FuzzyDate>,
    completed_at: Option<FuzzyDate>,
    updated_at: Option<i64>,
    media: core::Media,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FullSaveData {
    #[serde(rename = "SaveMediaListEntry")]
    entry: Option<FullRaw>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct MediaListData {
    #[serde(rename = "MediaList")]
    list: Option<IdOnly>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct IdOnly {
    id: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DeleteData {
    #[serde(rename = "DeleteMediaListEntry")]
    result: Option<Deleted>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Deleted {
    deleted: bool,
}

/// Collects converted media: id 0, a repeated id and a media failing its check are left out.
#[derive(Default)]
struct Collector {
    seen: HashSet<i64>,
    out: Vec<(metadata::Media, Option<i64>)>,
}

impl Collector {
    fn add(&mut self, m: &core::Media) {
        if m.id == 0 || self.seen.contains(&m.id) {
            return;
        }
        let media = to_media(m);
        if media.check().is_err() {
            return;
        }
        self.seen.insert(m.id);
        self.out.push((media, start_unix(m.start_date.as_ref())));
    }

    fn media(self) -> Vec<metadata::Media> {
        self.out.into_iter().map(|(m, _)| m).collect()
    }
}

fn date_json(d: &Date) -> Value {
    json!({"year": d.year, "month": d.month, "day": d.day})
}

/// The `AniList` client.
pub struct Client {
    http: reqwest::Client,
    url: String,
    token: Option<String>,
    now: Now,
    sleep: Sleep,
    limiter: Mutex<Limiter>,
}

impl Client {
    /// # Panics
    /// When the HTTP client cannot be built (no TLS backend), as `reqwest::Client::new` does.
    #[must_use]
    pub fn new(o: Options) -> Client {
        // reqwest's rustls-no-provider needs a process-wide provider; another one may already
        // be installed, which is fine.
        // ring is deprecated in rustls 0.23.48 (no post-quantum key exchange) but is the only
        // provider that builds without cmake (docs/decisions/2026-12-17-68-anilist-client.md).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build the HTTP client");
        Client {
            http,
            url: o.url,
            token: o.token.filter(|t| !t.is_empty()),
            now: o.now,
            sleep: o.sleep,
            limiter: Mutex::new(Limiter::default()),
        }
    }

    fn limiter(&self) -> std::sync::MutexGuard<'_, Limiter> {
        self.limiter.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The remaining requests of the current rate-limit window, while it is known and its
    /// reset has not passed.
    #[must_use]
    pub fn rate_limit(&self) -> Option<i64> {
        let now = (self.now)();
        let l = self.limiter();
        l.remaining.filter(|_| now <= l.reset)
    }

    /// Runs a GraphQL query with the token (when there is one) and returns its `data`.
    ///
    /// # Errors
    /// Go's texts: HTTP and GraphQL errors, a rejected token, a missing `data`.
    pub async fn query(&self, query: &str, variables: Option<&Value>) -> Result<Value, Error> {
        self.post(query, variables, true).await
    }

    async fn post(
        &self,
        query: &str,
        variables: Option<&Value>,
        auth: bool,
    ) -> Result<Value, Error> {
        let mut body = Map::new();
        body.insert("query".into(), Value::String(query.to_owned()));
        if let Some(v) = variables {
            body.insert("variables".into(), v.clone());
        }
        let mut backoff = Duration::from_secs(1);
        let mut attempt = 0;
        loop {
            attempt += 1;
            let wait = self.limiter().wait((self.now)());
            if !wait.is_zero() {
                (self.sleep)(wait).await;
            }
            let mut req = self
                .http
                .post(&self.url)
                .header(ACCEPT, "application/json")
                .json(&body);
            if auth && let Some(t) = &self.token {
                req = req.bearer_auth(t);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| Error::new(format!("anilist: {e}")))?;
            let status = resp.status();
            let headers = resp.headers().clone();
            let now = (self.now)();
            self.limiter().update(&headers, now);
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| Error::new(format!("anilist: read body: {e}")))?;
            let env = parse_envelope(&bytes);
            // A 429 is handled before the token check: it is retried whatever its errors say.
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                let until = now + retry_after(&headers, now);
                let mut l = self.limiter();
                l.retry_until = l.retry_until.max(until);
                drop(l);
                if attempt < ATTEMPTS {
                    continue;
                }
                return Err(api_error(status, &env, &bytes));
            }
            if status.is_server_error() {
                if attempt < ATTEMPTS {
                    (self.sleep)(backoff).await;
                    backoff *= 2;
                    continue;
                }
                return Err(api_error(status, &env, &bytes));
            }
            let unauthorized = status == reqwest::StatusCode::UNAUTHORIZED
                || env
                    .errors
                    .iter()
                    .any(|e| e.status == 401 || e.message.to_lowercase().contains("invalid token"));
            if unauthorized {
                let detail = if env.errors.is_empty() {
                    status_line(status)
                } else {
                    let m: Vec<&str> = env.errors.iter().map(|e| e.message.as_str()).collect();
                    m.join("; ")
                };
                return Err(Error::new(format!("{ERR_UNAUTHORIZED} ({detail})")));
            }
            if status != reqwest::StatusCode::OK || !env.errors.is_empty() {
                return Err(api_error(status, &env, &bytes));
            }
            return env
                .data
                .ok_or_else(|| Error::new("anilist: decode data: unexpected end of JSON input"));
        }
    }

    /// The token's owner.
    ///
    /// # Errors
    /// A failed request, or no user (Go's text).
    pub async fn viewer(&self) -> Result<User, Error> {
        let data: ViewerData = decode(self.post(VIEWER_QUERY, None, true).await?)?;
        let v = data
            .viewer
            .ok_or_else(|| Error::new("anilist: Viewer returned no user (is the token valid?)"))?;
        Ok(User {
            id: v.id,
            name: v.name.unwrap_or_default(),
            score_format: v.options.and_then(|o| o.score_format).unwrap_or_default(),
        })
    }

    /// The media of `ids` (id, format, season year, titles and relations), 50 per request.
    ///
    /// # Errors
    /// The first failed request.
    pub async fn media_by_ids(&self, ids: &[i64]) -> Result<Vec<core::Media>, Error> {
        let mut out = Vec::new();
        for batch in ids.chunks(BATCH) {
            let vars = json!({ "ids": batch });
            let data: PageData = decode(self.post(MEDIA_BY_IDS_QUERY, Some(&vars), true).await?)?;
            out.extend(data.page.and_then(|p| p.media).unwrap_or_default());
        }
        Ok(out)
    }

    fn token(&self) -> Result<&str, Error> {
        self.token
            .as_deref()
            .ok_or_else(|| Error::new(ERR_NO_TOKEN))
    }

    /// The connected account (Go's list provider `Viewer`).
    ///
    /// # Errors
    /// No token, or the viewer call fails.
    pub async fn account(&self) -> Result<Account, Error> {
        let token = self.token()?;
        let u = self.viewer().await?;
        Ok(Account {
            id: u.id.to_string(),
            name: u.name,
            expires: token_expiry(token),
            score_format: u.score_format,
        })
    }

    /// The user's anime list, all statuses when `statuses` is empty: one entry per media,
    /// the first seen wins.
    ///
    /// # Errors
    /// No token, a failed request, more than 20 chunks, or a media failing its check.
    pub async fn list(&self, statuses: &[String]) -> Result<Vec<ListEntry>, Error> {
        self.token()?;
        let user = self.viewer().await?;
        let statuses = if statuses.is_empty() {
            Value::Null
        } else {
            json!(statuses)
        };
        let mut seen = HashSet::new();
        let mut raw = Vec::new();
        for chunk in 1..=LIST_MAX_CHUNKS {
            let vars = json!({
                "userId": user.id,
                "statuses": statuses,
                "chunk": chunk,
                "perChunk": LIST_PER_CHUNK,
            });
            let data: ListData = decode(self.post(LIST_QUERY, Some(&vars), true).await?)?;
            let c = data.collection.unwrap_or_default();
            for e in c
                .lists
                .into_iter()
                .flatten()
                .flat_map(|l| l.entries.into_iter().flatten())
            {
                if e.media.id != 0 && seen.insert(e.media.id) {
                    raw.push(e);
                }
            }
            if !c.has_next_chunk {
                return raw
                    .iter()
                    .map(|e| list_entry(e).map_err(|err| Error::new(format!("anilist: {err}"))))
                    .collect();
            }
        }
        Err(Error::new(format!(
            "anilist: list has more than {LIST_MAX_CHUNKS} chunks"
        )))
    }

    /// Adds or changes the list entry of `id`.
    ///
    /// # Errors
    /// No token, an invalid status, progress or ID (before any request), a failed request,
    /// or an unexpected entry in the reply.
    pub async fn save_entry(&self, id: &ExternalId, u: &EntryUpdate) -> Result<ListEntry, Error> {
        self.token()?;
        if !LIST_STATUSES.contains(&u.status.as_str()) {
            return Err(Error::new(format!(
                "anilist: unknown list status {:?}",
                u.status
            )));
        }
        if let Some(p) = u.progress
            && p < 0
        {
            return Err(Error::new(format!("anilist: progress {p}")));
        }
        let mid = media_id(id).map_err(Error::new)?;
        let mut vars = Map::new();
        vars.insert("mediaId".into(), json!(mid));
        vars.insert("status".into(), json!(u.status));
        if let Some(p) = u.progress {
            vars.insert("progress".into(), json!(p));
        }
        if let Some(s) = u.score.filter(|s| *s != 0.0) {
            vars.insert("score".into(), json!(s));
        }
        if let Some(d) = &u.started_at {
            vars.insert("startedAt".into(), date_json(d));
        }
        if let Some(d) = &u.completed_at {
            vars.insert("completedAt".into(), date_json(d));
        }
        let data = match self
            .post(SAVE_QUERY, Some(&Value::Object(vars)), true)
            .await
        {
            Ok(d) => d,
            Err(e) if e.not_found => {
                return Err(Error::new(format!("anilist: anime {mid}: not found")));
            }
            Err(e) => return Err(e),
        };
        let data: SaveData = decode(data)?;
        let e = data
            .entry
            .ok_or_else(|| Error::new(format!("anilist: saving anime {mid} returned no entry")))?;
        if e.media.id != mid {
            return Err(Error::new(format!(
                "anilist: saving {id} returned the entry of anilist:{}",
                e.media.id
            )));
        }
        list_entry(&e).map_err(|err| Error::new(format!("anilist: saved entry: {err}")))
    }

    /// The user's anime list with the desktop's fields (score, rewatches, notes, dates and
    /// `updatedAt`): the flow of [`Client::list`] with the desktop's query.
    ///
    /// # Errors
    /// As [`Client::list`], and a date from the list with a day but no month, or a month
    /// but no year.
    pub async fn list_full(&self, statuses: &[String]) -> Result<Vec<FullEntry>, Error> {
        self.token()?;
        let user = self.viewer().await?;
        let statuses = if statuses.is_empty() {
            Value::Null
        } else {
            json!(statuses)
        };
        let mut seen = HashSet::new();
        let mut raw = Vec::new();
        for chunk in 1..=LIST_MAX_CHUNKS {
            let vars = json!({
                "userId": user.id,
                "statuses": statuses,
                "chunk": chunk,
                "perChunk": LIST_PER_CHUNK,
            });
            let data: FullListData = decode(self.post(FULL_LIST_QUERY, Some(&vars), true).await?)?;
            let c = data.collection.unwrap_or_default();
            for e in c
                .lists
                .into_iter()
                .flatten()
                .flat_map(|l| l.entries.into_iter().flatten())
            {
                if e.media.id != 0 && seen.insert(e.media.id) {
                    raw.push(e);
                }
            }
            if !c.has_next_chunk {
                return raw
                    .into_iter()
                    .map(|e| full_entry(e).map_err(|err| Error::new(format!("anilist: {err}"))))
                    .collect();
            }
        }
        Err(Error::new(format!(
            "anilist: list has more than {LIST_MAX_CHUNKS} chunks"
        )))
    }

    /// Adds or changes the list entry of `id` with the desktop's fields; only the `Some`
    /// fields of `u` are sent.
    ///
    /// # Errors
    /// No token, an invalid status, progress, repeat count, date or ID (before any request),
    /// a failed request (`is_not_found` for an unknown anime), or an unexpected entry in the
    /// reply.
    pub async fn save_full(&self, id: &ExternalId, u: &FullUpdate) -> Result<FullEntry, Error> {
        self.token()?;
        check_update(u)?;
        let dates = [
            ("startedAt", &u.started_at),
            ("completedAt", &u.completed_at),
        ]
        .into_iter()
        .filter_map(|(key, d)| Some((key, date_input(d.as_deref()?)?)));
        let mid = media_id(id).map_err(Error::new)?;
        let mut vars = Map::new();
        vars.insert("mediaId".into(), json!(mid));
        if let Some(s) = &u.status {
            vars.insert("status".into(), json!(s));
        }
        if let Some(p) = u.progress {
            vars.insert("progress".into(), json!(p));
        }
        if let Some(s) = u.score {
            vars.insert("score".into(), json!(s));
        }
        if let Some(r) = u.repeat {
            vars.insert("repeat".into(), json!(r));
        }
        if let Some(n) = &u.notes {
            vars.insert("notes".into(), json!(n));
        }
        for (key, v) in dates {
            vars.insert(key.into(), v);
        }
        let data = match self
            .post(FULL_SAVE_QUERY, Some(&Value::Object(vars)), true)
            .await
        {
            Ok(d) => d,
            Err(e) if e.not_found => {
                return Err(Error {
                    text: format!("anilist: anime {mid}: not found"),
                    not_found: true,
                });
            }
            Err(e) => return Err(e),
        };
        let data: FullSaveData = decode(data)?;
        let e = data
            .entry
            .ok_or_else(|| Error::new(format!("anilist: saving anime {mid} returned no entry")))?;
        if e.media.id != mid {
            return Err(Error::new(format!(
                "anilist: saving {id} returned the entry of anilist:{}",
                e.media.id
            )));
        }
        full_entry(e).map_err(|err| Error::new(format!("anilist: saved entry: {err}")))
    }

    /// Removes `id` from the list; one that is not on it is no error.
    ///
    /// # Errors
    /// No token, an invalid ID (before any request), a failed request, or an entry that was
    /// not removed.
    pub async fn delete_entry(&self, id: &ExternalId) -> Result<(), Error> {
        self.token()?;
        let mid = media_id(id).map_err(Error::new)?;
        let user = self.viewer().await?;
        let vars = json!({ "userId": user.id, "mediaId": mid });
        let data: MediaListData = match self.post(MEDIA_LIST_QUERY, Some(&vars), true).await {
            Ok(d) => decode(d)?,
            Err(e) if e.not_found => return Ok(()),
            Err(e) => return Err(e),
        };
        let entry = data.list.map_or(0, |l| l.id);
        if entry == 0 {
            return Ok(());
        }
        let data: DeleteData = match self
            .post(DELETE_QUERY, Some(&json!({ "id": entry })), true)
            .await
        {
            Ok(d) => decode(d)?,
            Err(e) if e.not_found => return Ok(()),
            Err(e) => return Err(e),
        };
        if data.result.is_some_and(|r| r.deleted) {
            Ok(())
        } else {
            Err(Error::new(format!(
                "anilist: anime {mid} was not removed from the list"
            )))
        }
    }

    /// Sets the progress (and status) of `id`.
    ///
    /// # Errors
    /// As [`Client::save_entry`].
    pub async fn set_progress(
        &self,
        id: &ExternalId,
        progress: i64,
        status: &str,
    ) -> Result<(), Error> {
        let u = EntryUpdate {
            status: status.to_owned(),
            progress: Some(progress),
            ..EntryUpdate::default()
        };
        self.save_entry(id, &u).await.map(|_| ())
    }

    /// The media of the `anilist` and `mal` IDs among `ids` (others are left out), 50 per
    /// request; media failing their check are left out.
    ///
    /// # Errors
    /// The first failed request.
    pub async fn lookup(&self, ids: &[ExternalId]) -> Result<Vec<metadata::Media>, Error> {
        let (mut anilist, mut mal) = (Vec::new(), Vec::new());
        for id in ids {
            let Some(n) = id.id.parse::<i64>().ok().filter(|n| *n > 0) else {
                continue;
            };
            match id.namespace.as_str() {
                "anilist" => anilist.push(n),
                "mal" => mal.push(n),
                _ => {}
            }
        }
        let mut c = Collector::default();
        for (key, list) in [("ids", &anilist), ("malIds", &mal)] {
            for batch in list.chunks(BATCH) {
                let vars = json!({ key: batch, "perPage": BATCH });
                let data: PageData = decode(self.post(LOOKUP_QUERY, Some(&vars), false).await?)?;
                for m in data.page.and_then(|p| p.media).iter().flatten() {
                    c.add(m);
                }
            }
        }
        Ok(c.media())
    }

    /// Up to 10 hits for `query`; media failing their check are left out.
    ///
    /// # Errors
    /// A failed request.
    pub async fn search(&self, query: &str) -> Result<Vec<metadata::Media>, Error> {
        let vars = json!({ "q": query, "perPage": SEARCH_PER_PAGE });
        let data: PageData = decode(self.post(SEARCH_QUERY, Some(&vars), false).await?)?;
        let mut c = Collector::default();
        for m in data.page.and_then(|p| p.media).iter().flatten() {
            c.add(m);
        }
        Ok(c.media())
    }

    /// The main studio name of each of the `ids` that has one (unauthenticated, 50 per request).
    ///
    /// # Errors
    /// The first failed request.
    pub async fn studios(&self, ids: &[i64]) -> Result<BTreeMap<i64, String>, Error> {
        let mut out = BTreeMap::new();
        for batch in ids.chunks(BATCH) {
            let data: StudioData = decode(
                self.post(STUDIOS_QUERY, Some(&json!({ "ids": batch })), false)
                    .await?,
            )?;
            for m in data.page.and_then(|p| p.media).into_iter().flatten() {
                let name = m
                    .studios
                    .and_then(|s| s.nodes)
                    .into_iter()
                    .flatten()
                    .filter_map(|n| n.name)
                    .find(|n| !n.is_empty());
                if let (true, Some(name)) = (m.id != 0, name) {
                    out.entry(m.id).or_insert(name);
                }
            }
        }
        Ok(out)
    }

    /// The TV, short, ONA and movie anime of a season (`WINTER`, `SPRING`, `SUMMER`, `FALL`),
    /// most popular first, up to two pages of 50.
    ///
    /// # Errors
    /// An unknown season name (before any request), or a failed request.
    pub async fn season(&self, season: &str, year: i64) -> Result<Vec<SeasonEntry>, Error> {
        if !SEASONS.contains(&season) {
            return Err(Error::new(format!("anilist: unknown season {season:?}")));
        }
        let mut c = Collector::default();
        for page in 1..=SEASON_MAX_PAGES {
            let vars = json!({ "season": season, "year": year, "page": page });
            let data: PageData = decode(self.post(SEASON_QUERY, Some(&vars), false).await?)?;
            let p = data.page.unwrap_or_default();
            for m in p.media.iter().flatten() {
                c.add(m);
            }
            if !p.page_info.is_some_and(|i| i.has_next_page) {
                break;
            }
        }
        Ok(c.out
            .into_iter()
            .map(|(media, start)| SeasonEntry { media, start })
            .collect())
    }
}

/// A list entry as the provider-neutral one, after the media's check.
fn list_entry(e: &core::Entry) -> Result<ListEntry, String> {
    let media = to_media(&e.media);
    media.check()?;
    Ok(ListEntry {
        id: media.id.clone(),
        ids: media.ids.clone(),
        status: e.status.clone().unwrap_or_default(),
        progress: e.progress,
        media,
    })
}

/// A desktop list entry: the entry as [`list_entry`] reads it plus the extra fields.
fn full_entry(e: FullRaw) -> Result<FullEntry, String> {
    let started_at = fuzzy_string("startedAt", e.started_at.as_ref())?;
    let completed_at = fuzzy_string("completedAt", e.completed_at.as_ref())?;
    let entry = list_entry(&core::Entry {
        status: e.status,
        progress: e.progress,
        media: e.media,
    })?;
    Ok(FullEntry {
        entry,
        score: e.score.unwrap_or_default(),
        repeat: e.repeat.unwrap_or_default(),
        notes: e.notes.unwrap_or_default(),
        started_at,
        completed_at,
        updated_at: e.updated_at.filter(|t| *t != 0),
    })
}

/// A fuzzy date as `YYYY`, `YYYY-MM` or `YYYY-MM-DD`; "" when it or all its parts are null.
fn fuzzy_string(field: &str, d: Option<&FuzzyDate>) -> Result<String, String> {
    let Some(d) = d else {
        return Ok(String::new());
    };
    match (d.year, d.month, d.day) {
        (None, None, None) => Ok(String::new()),
        (Some(y), None, None) => Ok(format!("{y:04}")),
        (Some(y), Some(m), None) => Ok(format!("{y:04}-{m:02}")),
        (Some(y), Some(m), Some(day)) => Ok(format!("{y:04}-{m:02}-{day:02}")),
        (y, m, day) => Err(format!(
            "{field} is not a fuzzy date (year {y:?}, month {m:?}, day {day:?})"
        )),
    }
}

/// A fuzzy date string (`YYYY`, `YYYY-MM` or `YYYY-MM-DD`: a 4-digit year, month 1 to 12,
/// a real calendar day) as a `FuzzyDateInput` with the missing parts null.
fn date_input(s: &str) -> Option<Value> {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() > 3 {
        return None;
    }
    let num = |p: &str, len: usize| {
        (p.len() == len && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse::<i64>().ok())
            .flatten()
    };
    let year = num(parts[0], 4)?;
    let month = match parts.get(1) {
        Some(p) => Some(num(p, 2).filter(|m| (1..=12).contains(m))?),
        None => None,
    };
    let day = match (parts.get(2), month) {
        (Some(p), Some(m)) => Some(num(p, 2).filter(|d| *d >= 1 && *d <= days_in_month(year, m))?),
        _ => None,
    };
    Some(json!({"year": year, "month": month, "day": day}))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_dates_roll_over() {
        let d = |y, m, d| FuzzyDate {
            year: Some(y),
            month: Some(m),
            day: Some(d),
        };
        assert_eq!(start_unix(Some(&d(2027, 2, 30))), Some(1_803_945_600));
        assert_eq!(start_unix(Some(&d(2027, 0, 0))), Some(1_795_996_800));
        assert_eq!(start_unix(Some(&d(1, 1, 1))), None);
        assert_eq!(start_unix(Some(&d(i64::MAX, i64::MAX, 1))), None);
    }

    #[test]
    fn date_inputs() {
        let d = |y: i64, m: Option<i64>, day: Option<i64>| {
            Some(json!({"year": y, "month": m, "day": day}))
        };
        assert_eq!(date_input("2026"), d(2026, None, None));
        assert_eq!(date_input("2026-03"), d(2026, Some(3), None));
        assert_eq!(date_input("2024-02-29"), d(2024, Some(2), Some(29)));
        assert_eq!(date_input("2000-02-29"), d(2000, Some(2), Some(29)));
        for bad in [
            "",
            "26",
            "2026-",
            "2026-3",
            "2026-00",
            "2026-13",
            "2026-04-31",
            "2026-02-29",
            "1900-02-29",
            "2026-01-00",
            "2026-01-1",
            "2026-01-01-01",
            "+026",
            "2026-+1",
        ] {
            assert_eq!(date_input(bad), None, "{bad}");
        }
    }

    #[test]
    fn fuzzy_strings() {
        let d = |year, month, day| FuzzyDate { year, month, day };
        assert_eq!(fuzzy_string("f", None), Ok(String::new()));
        assert_eq!(
            fuzzy_string("f", Some(&d(Some(2026), Some(3), Some(9)))),
            Ok("2026-03-09".to_owned())
        );
        assert!(fuzzy_string("f", Some(&d(None, Some(3), None))).is_err());
        assert!(fuzzy_string("f", Some(&d(Some(2026), None, Some(9)))).is_err());
    }

    #[test]
    fn http_dates() {
        assert_eq!(
            http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(http_date("soon"), None);
    }
}
