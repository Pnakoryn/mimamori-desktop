//! The fakes of a scenario (Go `fakes.go`): the clock, the feeds and the fake nyaa, the
//! `AniList` list, and the fake engine in qBittorrent's place.
//!
//! The mappings of the desktop's allowed differences from Go (and only these):
//! - Default hash: the first 40 hex digits of the SHA-256 of the title (Go: SHA-1, which the
//!   service crate does not have; scenarios address torrents by title, so any stable hash works).
//! - Tags to `series_id`: a `mimamori-<id>` tag is the engine torrent's `series_id`.
//! - Foreign torrents (no `mimamori` tag) stay out of the fake engine: every torrent of the
//!   built-in engine is the app's.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mimamori_core::metadata::ExternalId;
use mimamori_service::anilist::{Now, Sleep};
use mimamori_service::engine::{State, TorrentStatus};
use mimamori_service::listsync::{Account, Entry, EntryUpdate, ListService, ServiceError};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::http::Reply;
use super::scenario::{Feed, ListEntry, Torrent};
use crate::common::engine_fake::{self, FakeEngine};
use crate::common::list_fake::{FakeList, ext_id_json, media_json};

/// How many items nyaa's RSS returns at most (Go `resultCap`).
const RESULT_CAP: usize = 75;
/// Go's default upload time, 2026-10-12 17:00 UTC.
const DEFAULT_PUB: i64 = 1_791_824_400;
/// Go's default `airingAt` of a `next_episode` without `next_airing_at`.
const DEFAULT_AIRING_AT: i64 = 1_790_000_000;

/// The repository root.
pub fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The shared fake time (Unix seconds); sleeps return at once.
#[derive(Clone)]
pub struct Clock(Arc<Mutex<i64>>);

impl Clock {
    pub fn new(at: i64) -> Clock {
        Clock(Arc::new(Mutex::new(at)))
    }

    pub fn get(&self) -> i64 {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn advance(&self, secs: i64) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) += secs;
    }

    pub fn now_fn(&self) -> Now {
        let c = self.clone();
        Arc::new(move || Duration::from_secs(u64::try_from(c.get()).unwrap_or(0)))
    }

    pub fn sleep_fn() -> Sleep {
        Arc::new(|_| Box::pin(async {}))
    }
}

/// A feed with its derived fields (Go `feedItem`).
#[derive(Clone, Debug)]
pub struct Item {
    pub feed: Feed,
    pub hash: String,
    /// The uploader: the title's leading `[Group]`.
    pub user: String,
    /// Bytes.
    pub size: i64,
}

/// Go `newFeedItem`.
fn item(f: Feed) -> Item {
    let hash = if f.hash.is_empty() {
        let mut h = String::new();
        for b in Sha256::digest(f.title.as_bytes()) {
            let _ = write!(h, "{b:02x}");
        }
        h.truncate(40);
        h
    } else {
        f.hash.to_lowercase()
    };
    let user = f
        .title
        .strip_prefix('[')
        .and_then(|r| r.split_once(']'))
        .map(|(g, _)| g.to_owned())
        .filter(|g| !g.is_empty())
        .unwrap_or_default();
    let mb = if f.size_mb == 0 { 700 } else { f.size_mb };
    Item {
        feed: f,
        hash,
        user,
        size: mb << 20,
    }
}

/// Go `expandFeeds`: a feed with `to` is one item per number, the title's `%02d` filled in
/// and the hash the default one.
pub fn expand(fs: &[Feed]) -> Vec<Item> {
    let mut out = Vec::new();
    for f in fs {
        if f.to == 0 {
            out.push(item(f.clone()));
            continue;
        }
        for n in f.from..=f.to {
            let mut g = f.clone();
            g.title = f.title.replacen("%02d", &format!("{n:02}"), 1);
            g.hash = String::new();
            out.push(item(g));
        }
    }
    out
}

/// The first item whose title contains `sub` (Go `findFeedLocked`).
pub fn find<'a>(items: &'a [Item], sub: &str) -> Option<&'a Item> {
    items.iter().find(|it| it.feed.title.contains(sub))
}

/// Go `squash`: lower case, every run of non-alphanumerics one space, padded with spaces.
fn squash(s: &str) -> String {
    let mut out = String::from(" ");
    let mut gap = false;
    for c in s.to_lowercase().chars() {
        if c.is_alphanumeric() {
            if gap && out.len() > 1 {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out.push(' ');
    out
}

/// What the fake nyaa serves and counts.
#[derive(Default)]
pub struct Nyaa {
    pub feeds: Vec<Item>,
    pub down: bool,
    pub requests: i64,
    pub url: String,
}

/// Go `serveNyaa`: a word search (each word a prefix of a title word) and the uploader
/// filter over the feeds, newest first as listed, at most `RESULT_CAP` items.
pub fn serve_nyaa(n: &Mutex<Nyaa>, target: &str) -> Reply {
    let mut n = n.lock().unwrap_or_else(PoisonError::into_inner);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/" {
        return Reply {
            status: 404,
            content_type: "text/plain",
            body: "404 page not found".to_owned(),
        };
    }
    n.requests += 1;
    if n.down {
        return Reply {
            status: 503,
            content_type: "text/plain",
            body: "down".to_owned(),
        };
    }
    let (mut q, mut user) = (String::new(), String::new());
    for (k, v) in form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "q" if q.is_empty() => q = v.into_owned(),
            "u" if user.is_empty() => user = v.into_owned(),
            _ => {}
        }
    }
    let words: Vec<String> = squash(&q).split_whitespace().map(str::to_owned).collect();
    let mut b = String::from(
        r#"<rss xmlns:nyaa="https://nyaa.si/xmlns/nyaa" version="2.0"><channel><title>Nyaa</title>"#,
    );
    let mut count = 0;
    for (i, it) in n.feeds.iter().enumerate() {
        let hay = squash(&it.feed.title);
        let ok = (user.is_empty() || user.eq_ignore_ascii_case(&it.user))
            && words.iter().all(|w| hay.contains(&format!(" {w}")));
        if !ok {
            continue;
        }
        count += 1;
        if count > RESULT_CAP {
            break;
        }
        let f = &it.feed;
        let seeders = f.seeders.unwrap_or(50);
        let published = f
            .published
            .as_deref()
            .map_or(DEFAULT_PUB, crate::common::rfc3339);
        let trusted = if f.trusted == Some(false) {
            "No"
        } else {
            "Yes"
        };
        let remake = if f.remake { "Yes" } else { "No" };
        let _ = write!(
            b,
            "<item><title>{title}</title><link>{url}/download/{hash}.torrent</link>\n\
             <guid isPermaLink=\"true\">{url}/view/{view}</guid><pubDate>{date}</pubDate>\n\
             <nyaa:seeders>{seeders}</nyaa:seeders><nyaa:leechers>1</nyaa:leechers>\
             <nyaa:downloads>100</nyaa:downloads>\n<nyaa:infoHash>{hash}</nyaa:infoHash>\
             <nyaa:categoryId>1_2</nyaa:categoryId><nyaa:size>{mib} MiB</nyaa:size>\n\
             <nyaa:trusted>{trusted}</nyaa:trusted><nyaa:remake>{remake}</nyaa:remake></item>",
            title = escape(&f.title),
            url = n.url,
            hash = it.hash,
            view = 1000 + i,
            date = rfc1123z(published),
            mib = it.size >> 20,
        );
    }
    b.push_str("</channel></rss>");
    Reply {
        status: 200,
        content_type: "application/rss+xml",
        body: b,
    }
}

/// How many items `SubsPlease`'s RSS returns at most (Go `serveSubsplease`).
const SUBSPLEASE_CAP: usize = 50;

/// What the fake `SubsPlease` serves and counts.
#[derive(Default)]
pub struct Subsplease {
    pub feeds: Vec<Item>,
    pub down: bool,
    /// Requests to `/rss/` only (Go counts after its path check, so the schedule fetch of a
    /// run is not counted).
    pub requests: i64,
}

/// Go `serveSubsplease`: the torrent feed (`/rss/`), newest first as listed, at most
/// `SUBSPLEASE_CAP` items, no seeders. The link is a magnet of the hash and the guid the hash
/// (the desktop's parser takes a hex or base32 guid alike); any other path is not found.
pub fn serve_subsplease(s: &Mutex<Subsplease>, target: &str) -> Reply {
    let mut s = s.lock().unwrap_or_else(PoisonError::into_inner);
    let path = target.split_once('?').map_or(target, |(p, _)| p);
    if path != "/rss/" {
        return Reply {
            status: 404,
            content_type: "text/plain",
            body: "404 page not found".to_owned(),
        };
    }
    s.requests += 1;
    if s.down {
        return Reply {
            status: 503,
            content_type: "text/plain",
            body: "down".to_owned(),
        };
    }
    let mut b = String::from(
        r#"<rss version="2.0" xmlns:subsplease="https://subsplease.org/rss"><channel><title>SubsPlease RSS</title>"#,
    );
    for it in s.feeds.iter().take(SUBSPLEASE_CAP) {
        let published = it
            .feed
            .published
            .as_deref()
            .map_or(DEFAULT_PUB, crate::common::rfc3339);
        #[allow(clippy::cast_precision_loss)] // a fake's size in MiB
        let mib = it.size as f64 / f64::from(1 << 20);
        let _ = write!(
            b,
            "<item><title>{title}</title><link>magnet:?xt=urn:btih:{hash}</link>\
             <guid isPermaLink=\"false\">{hash}</guid><pubDate>{date}</pubDate>\
             <subsplease:size>{mib:.2} MiB</subsplease:size></item>",
            title = escape(&it.feed.title),
            hash = it.hash,
            date = rfc1123z(published),
        );
    }
    b.push_str("</channel></rss>");
    Reply {
        status: 200,
        content_type: "application/xml",
        body: b,
    }
}

/// Go's `html.EscapeString`.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&#34;"),
            _ => out.push(c),
        }
    }
    out
}

/// Unix seconds as Go's `time.RFC1123Z` in UTC (`Mon, 12 Oct 2026 17:00:00 +0000`).
fn rfc1123z(t: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let doe = shifted - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{}, {day:02} {} {year} {:02}:{:02}:{:02} +0000",
        DAYS[usize::try_from(days.rem_euclid(7)).unwrap_or(0)],
        MONTHS[usize::try_from(month - 1).unwrap_or(0)],
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// The `AniList` snapshot (`testdata/shared/catalog/anilist.json`) by ID, without `corpus`.
pub fn catalog() -> Result<BTreeMap<i64, Map<String, Value>>, String> {
    let path = repo().join("testdata/shared/catalog/anilist.json");
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let all: Vec<Map<String, Value>> =
        serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(all
        .into_iter()
        .filter_map(|mut m| {
            m.remove("corpus");
            Some((m.get("id")?.as_i64()?, m))
        })
        .collect())
}

/// The list as `FakeList` holds it: each entry's catalog media with the entry's fields laid
/// over (Go `serveAniList`); `down` makes the list fail.
pub fn fake_list(
    cat: &BTreeMap<i64, Map<String, Value>>,
    list: &[ListEntry],
    down: bool,
) -> Result<FakeList, String> {
    let mut entries = Vec::new();
    for e in list {
        let mut media = cat
            .get(&e.id)
            .cloned()
            .ok_or_else(|| format!("anilist id {} is not in the catalog", e.id))?;
        if !e.airing.is_empty() {
            media.insert("status".into(), json!(e.airing));
        }
        if let Some(n) = e.episodes {
            media.insert("episodes".into(), json!(n));
        }
        if let Some(n) = e.next_episode {
            let at = e
                .next_airing_at
                .as_deref()
                .map_or(DEFAULT_AIRING_AT, crate::common::rfc3339);
            media.insert(
                "nextAiringEpisode".into(),
                json!({"episode": n, "airingAt": at}),
            );
        }
        if !e.synonyms.is_empty() {
            media.insert("synonyms".into(), json!(e.synonyms));
        }
        let raw: mimamori_core::anilist::Media = serde_json::from_value(Value::Object(media))
            .map_err(|err| format!("anilist id {}: {err}", e.id))?;
        let m = mimamori_core::anilist::to_media(&raw);
        let status = if e.status.is_empty() {
            "CURRENT"
        } else {
            &e.status
        };
        entries.push(json!({
            "id": ext_id_json(&m.id),
            "ids": m.ids.iter().map(ext_id_json).collect::<Vec<_>>(),
            "status": status,
            "progress": e.progress,
            "media": media_json(&m),
        }));
    }
    let mut call = json!({"entries": entries});
    if down {
        for k in ["list_error", "save_error", "delete_error"] {
            call[k] = json!("anilist: HTTP 502: down");
        }
    }
    Ok(FakeList::from_call(&call))
}

/// The list service the syncer holds: a `FakeList` the steps replace (`set_anilist`,
/// `anilist_down`).
pub struct SwitchList(pub RefCell<FakeList>);

impl ListService for SwitchList {
    fn can_write(&self) -> bool {
        self.0.borrow().can_write()
    }

    fn viewer(&self) -> Result<Account, ServiceError> {
        self.0.borrow().viewer()
    }

    fn list(&self, statuses: &[&str]) -> Result<Vec<Entry>, ServiceError> {
        self.0.borrow().list(statuses)
    }

    fn save_entry(&self, id: &ExternalId, update: &EntryUpdate) -> Result<Entry, ServiceError> {
        self.0.borrow().save_entry(id, update)
    }

    fn delete_entry(&self, id: &ExternalId) -> Result<(), ServiceError> {
        self.0.borrow().delete_entry(id)
    }
}

/// qBittorrent's state as the engine's (Go's `mapState`, in the README's order): the state,
/// and whether the torrent is stopped.
pub fn fold(state: &str, progress: f64) -> (State, bool) {
    match state {
        "error" | "missingFiles" => return (State::Failed, false),
        "stalledDL" => return (State::Stalled, false),
        "moving" => return (State::Downloading, false),
        _ => {}
    }
    if progress >= 1.0 {
        return (State::Completed, false);
    }
    match state {
        "queuedDL" | "checkingDL" | "checkingResumeData" | "allocating" => (State::Queued, false),
        "pausedDL" | "stoppedDL" => (State::Queued, true),
        "uploading" | "stalledUP" | "forcedUP" | "queuedUP" | "checkingUP" | "pausedUP"
        | "stoppedUP" => (State::Completed, false),
        // downloading, forcedDL, metaDL, forcedMetaDL and any other
        _ => (State::Downloading, false),
    }
}

/// Whether a torrent with these tags is the app's: a foreign torrent has no `mimamori` tag.
fn ours(tags: &[String]) -> bool {
    tags.iter()
        .any(|t| t == "mimamori" || t.starts_with("mimamori-"))
}

/// The series of a torrent's `mimamori-<id>` tag.
pub fn series_of(tags: &[String]) -> Option<i64> {
    tags.iter()
        .find_map(|t| t.strip_prefix("mimamori-").and_then(|s| s.parse().ok()))
}

/// The fake engine as Go's fake qBittorrent: the qBittorrent state of each torrent is kept
/// here and folded into the engine's.
pub struct Qbit {
    pub engine: FakeEngine,
    /// qBittorrent's state text by hash.
    states: RefCell<BTreeMap<String, String>>,
}

impl Qbit {
    pub fn new() -> Qbit {
        Qbit {
            engine: FakeEngine::new(),
            states: RefCell::new(BTreeMap::new()),
        }
    }

    /// Go's fake qBittorrent names an added torrent by its feed title and lists it as
    /// `downloading` with 3 seeds; the fake engine names a link add by its hash and lists it
    /// queued. Applied to the adds since the last call, before a step changes the world.
    pub fn settle_adds(&self, feeds: &[Item]) {
        let present: Vec<String> = self.engine.torrents().into_iter().map(|t| t.hash).collect();
        self.states.borrow_mut().retain(|h, _| present.contains(h));
        for h in present {
            if self.states.borrow().contains_key(&h) {
                continue;
            }
            let it = feeds.iter().find(|it| it.hash == h);
            self.engine.update(&h, |t| {
                if let Some(it) = it {
                    t.name.clone_from(&it.feed.title);
                    t.total_bytes = u64::try_from(it.size).unwrap_or(0);
                }
                let (state, _) = fold("downloading", t.progress);
                t.state = state;
                "downloading".clone_into(&mut t.client_state);
                t.seeds = 3;
            });
            self.states.borrow_mut().insert(h, "downloading".to_owned());
        }
    }

    /// Go `upsertTorrent`: adds the torrent, or changes the one with its hash (a non-empty
    /// state, a non-zero progress, and the seeds).
    pub fn upsert(&self, tr: &Torrent, feeds: &[Item]) -> Result<(), String> {
        let mut tr = tr.clone();
        let mut size = 700 << 20;
        if !tr.release.is_empty() {
            let it = find(feeds, &tr.release)
                .ok_or_else(|| format!("torrent {:?} matches no feed", tr.release))?;
            if tr.hash.is_empty() {
                tr.hash.clone_from(&it.hash);
            }
            if tr.name.is_empty() {
                tr.name.clone_from(&it.feed.title);
            }
            size = it.size;
        }
        let hash = tr.hash.to_lowercase();
        if let Some(old) = self.engine.get(&hash) {
            let state = if tr.state.is_empty() {
                self.states
                    .borrow()
                    .get(&hash)
                    .cloned()
                    .unwrap_or_else(|| "downloading".to_owned())
            } else {
                tr.state.clone()
            };
            let progress = if tr.progress == 0.0 {
                old.progress
            } else {
                tr.progress
            };
            self.engine
                .update(&hash, |t| apply(t, &state, progress, tr.seeds));
            self.states.borrow_mut().insert(hash, state);
            return Ok(());
        }
        if !ours(&tr.tags) {
            return Ok(()); // a foreign torrent: not in the built-in engine
        }
        let series = series_of(&tr.tags);
        let state = if tr.state.is_empty() {
            "downloading".to_owned()
        } else {
            tr.state.clone()
        };
        let mut t = engine_fake::status(&hash, &tr.name, &tr.save_path, series);
        t.total_bytes = u64::try_from(size).unwrap_or(0);
        apply(&mut t, &state, tr.progress, tr.seeds);
        self.engine.set(t);
        self.states.borrow_mut().insert(hash, state);
        Ok(())
    }
}

/// Sets the folded state, the progress (and the bytes it stands for) and the seeds.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)] // a share of a size that fits
fn apply(t: &mut TorrentStatus, state: &str, progress: f64, seeds: i64) {
    let (s, stopped) = fold(state, progress);
    t.state = s;
    t.stopped = stopped;
    state.clone_into(&mut t.client_state);
    t.progress = progress;
    t.have_bytes = (progress * t.total_bytes as f64) as u64;
    t.seeds = u32::try_from(seeds).unwrap_or(0);
}

/// Creates empty files below `root` (Go `writeLibrary`).
pub fn write_library(root: &Path, files: &[String]) -> Result<(), String> {
    for f in files {
        let p = root.join(f);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        std::fs::write(&p, b"x").map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

/// Go `copyTree`: the files of the layout `from` (Go's `internal/library/testdata/layouts/<name>/
/// library`, kept under `testdata/shared/library/layouts`) as one-byte files under `root`.
pub fn copy_layout(root: &Path, from: &str) -> Result<(), String> {
    let name = from
        .strip_prefix("internal/library/testdata/layouts/")
        .ok_or_else(|| format!("library_from {from:?}: not a layouts path"))?;
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/shared/library/layouts")
        .join(name);
    copy_tree(&src, root)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for e in std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
        let e = e.map_err(|e| format!("{}: {e}", from.display()))?;
        let dst = to.join(e.file_name());
        if e.path().is_dir() {
            copy_tree(&e.path(), &dst)?;
        } else {
            std::fs::write(&dst, b"x").map_err(|e| format!("{}: {e}", dst.display()))?;
        }
    }
    Ok(())
}
