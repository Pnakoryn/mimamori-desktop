//! The list sync with one `AniList` account, ported from mimamori v0.1.0 `internal/listsync`
//! (and `internal/animelist` as far as it uses it): `apply` writes the list's entries into
//! the catalog, the `Syncer` fetches the list (`sync`), follows and unfollows shows on it and
//! adds shows to the catalog without a list entry. Entries are put on series through the
//! cross-provider ID mapping (`crate::idmap::Mapper`).
//!
//! One account (`ACCOUNT`): Go's several lists, follow target and progress rule are left
//! out; with one state `merge_states` returns it as it is. Go reads the clock; these take
//! `now` (Unix seconds). The account and the metadata lookup are the sync `ListService` and
//! `MediaLookup` traits; the app adapts the async `AniList` client to them.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Mutex;

use mimamori_core::idmap::{self as core_idmap, Db};
use mimamori_core::metadata::{ExternalId, Media};
use rusqlite::Connection;

use crate::idmap::{Mapper, Outcome};
use crate::store::{self, Store};

mod db;
mod follow;
pub mod queue;

pub use follow::{AddResult, FollowRequest, FollowResult, UnfollowRequest, UnfollowResult};

/// The one list account: `series_list_entries.instance`, and `list:anilist` as a source.
pub const ACCOUNT: &str = "anilist";
/// The namespace of the account's IDs.
pub const NAMESPACE: &str = "anilist";
/// Every list status, in `animelist.Statuses` order.
pub const STATUSES: [&str; 6] = [
    "CURRENT",
    "PLANNING",
    "COMPLETED",
    "DROPPED",
    "PAUSED",
    "REPEATING",
];

/// How long `Syncer::score_format` keeps the account's score format, in seconds.
const SCORE_FORMAT_TTL: i64 = 3600;

/// A list service's or metadata provider's failure.
pub type ServiceError = Box<dyn std::error::Error + Send + Sync>;

/// A service's "not found" (Go's `provider.ErrNotFound`); its text is the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFound(pub String);

impl fmt::Display for NotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotFound {}

/// One entry of the account's list (`animelist.Entry`), with the desktop's extra fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entry {
    /// The entry's ID at the list.
    pub id: ExternalId,
    /// The cross references the list gives.
    pub ids: Vec<ExternalId>,
    pub status: String,
    pub progress: i64,
    /// In the account's score format; 0 is no score.
    pub score: f64,
    /// Rewatches.
    pub repeat_count: i64,
    /// `AniList` fuzzy dates: YYYY, YYYY-MM or YYYY-MM-DD; "" unknown.
    pub started_at: String,
    pub completed_at: String,
    pub notes: String,
    /// The list's last change, Unix seconds.
    pub updated_at: Option<i64>,
    /// The anime; `AniList` always sends it.
    pub media: Media,
}

/// A change to one list entry (`animelist.EntryUpdate`): the status, and the progress when
/// it is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntryUpdate {
    pub status: String,
    pub progress: Option<i64>,
}

/// A desktop edit of one list entry: only the `Some` fields are written. A score of 0 and
/// empty notes clear the field; dates are fuzzy strings as in [`Entry`] and cannot be
/// cleared yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Edit {
    pub status: Option<String>,
    pub progress: Option<i64>,
    pub score: Option<f64>,
    pub repeat_count: Option<i64>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub notes: Option<String>,
}

/// The account's user (`animelist.Account`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub score_format: String,
}

/// The list account (`animelist.Provider` and `ListWriter`).
pub trait ListService {
    /// Whether entries can be written (`Capabilities().WriteList`).
    fn can_write(&self) -> bool;

    /// The account's user.
    ///
    /// # Errors
    /// The service's failure.
    fn viewer(&self) -> Result<Account, ServiceError>;

    /// The entries in any of `statuses` (all when empty).
    ///
    /// # Errors
    /// The service's failure.
    fn list(&self, statuses: &[&str]) -> Result<Vec<Entry>, ServiceError>;

    /// Adds or changes the entry of the anime `id`; returns it as the list now has it.
    ///
    /// # Errors
    /// The service's failure; `NotFound` for an unknown anime.
    fn save_entry(&self, id: &ExternalId, update: &EntryUpdate) -> Result<Entry, ServiceError>;

    /// Writes the desktop's edit of the entry of the anime `id`; returns it as the list now
    /// has it.
    ///
    /// # Errors
    /// The service's failure; `NotFound` for an unknown anime. By default every edit fails:
    /// "list service cannot save edits".
    fn save_edit(&self, id: &ExternalId, edit: &Edit) -> Result<Entry, ServiceError> {
        let _ = (id, edit);
        Err("list service cannot save edits".into())
    }

    /// Removes the entry of the anime `id`.
    ///
    /// # Errors
    /// The service's failure.
    fn delete_entry(&self, id: &ExternalId) -> Result<(), ServiceError>;
}

/// Looks media up by `AniList` and `MyAnimeList` IDs (`metadata.Provider.Lookup`), named
/// `ACCOUNT`.
pub trait MediaLookup {
    /// The media of `ids`; an unknown ID is left out.
    ///
    /// # Errors
    /// The provider's failure.
    fn lookup(&self, ids: &[ExternalId]) -> Result<Vec<Media>, ServiceError>;
}

/// The namespaces `MediaLookup` resolves, its own first.
const LOOKUP_NAMESPACES: [&str; 2] = ["anilist", "mal"];

/// The mapping databases that widen an entry's IDs; either may be missing.
#[derive(Clone, Copy, Default)]
pub struct Mapping<'a> {
    pub offline: Option<&'a Db>,
    pub relations: Option<&'a Db>,
}

impl<'a> Mapping<'a> {
    fn mapper<'c>(&self, c: &'c Connection, now: i64) -> Result<Mapper<'c>, store::Error>
    where
        'a: 'c,
    {
        Mapper::new(c, self.offline, self.relations, now)
    }
}

/// The entries of one list instance, and the statuses whose entries keep their series
/// monitored.
#[derive(Debug, Clone, Default)]
pub struct Batch {
    pub instance: String,
    pub entries: Vec<Entry>,
    pub monitored: Vec<String>,
}

/// What a list sync did (Go's `Result`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncResult {
    pub added: usize,
    pub updated: usize,
    pub unmonitored: usize,
    /// Entries of a later batch that are a series an earlier one has.
    pub merged: usize,
    /// Entries without metadata that map to no series (always 0: entries carry media).
    pub unresolved: usize,
    /// The ID conflicts the sync met.
    pub conflicts: usize,
    /// Why the offline mapping database could not be refreshed; empty when it was fine.
    pub mapping_warning: String,
}

impl fmt::Display for SyncResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "added {}, updated {}, unmonitored {}",
            self.added, self.updated, self.unmonitored
        )?;
        if self.merged > 0 {
            write!(f, ", {} on several lists", self.merged)?;
        }
        if self.unresolved > 0 {
            write!(f, ", {} without metadata", self.unresolved)?;
        }
        if self.conflicts > 0 {
            write!(f, ", {} ID conflicts", self.conflicts)?;
        }
        Ok(())
    }
}

/// A list sync failure.
#[derive(Debug)]
pub enum Error {
    /// The request was turned down before anything was written (Go's `ErrRefused`).
    Refused(String),
    /// The list site failed a write (Go's `ErrListSite`): "list anilist: <e>".
    ListSite(ServiceError),
    /// The list failed a read, as it is.
    List(ServiceError),
    /// The metadata lookup failed: "metadata anilist: <e>".
    Metadata(ServiceError),
    /// The list answered no entries while this many series are on it (Go's `ErrEmptyList`).
    EmptyList(usize),
    Store(store::Error),
    /// Any other message, Go's text.
    Other(String),
}

impl Error {
    /// Whether a service said "not found" (`NotFound`).
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        match self {
            Error::ListSite(e) | Error::List(e) | Error::Metadata(e) => e.is::<NotFound>(),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Refused(m) | Error::Other(m) => f.write_str(m),
            Error::ListSite(e) => write!(f, "list {ACCOUNT}: {e}"),
            Error::List(e) => e.fmt(f),
            Error::Metadata(e) => write!(f, "metadata {ACCOUNT}: {e}"),
            Error::EmptyList(n) => write!(
                f,
                "empty list answer: the list answer has no entries while {n} series are on your list; nothing was changed"
            ),
            Error::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::ListSite(e) | Error::List(e) | Error::Metadata(e) => Some(e.as_ref()),
            Error::Store(e) => Some(e),
            Error::Refused(_) | Error::Other(_) | Error::EmptyList(_) => None,
        }
    }
}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Store(e)
    }
}

/// The account to sync, and the statuses whose entries keep their series monitored.
pub struct List<'a> {
    pub service: &'a dyn ListService,
    pub statuses: Vec<String>,
}

/// Syncs the account into the catalog and writes follows to it.
pub struct Syncer<'a> {
    pub list: Option<List<'a>>,
    pub metadata: Option<&'a dyn MediaLookup>,
    pub mapping: Mapping<'a>,
    /// The account's score format and when it expires.
    score_format: Mutex<Option<(String, i64)>>,
}

impl<'a> Syncer<'a> {
    #[must_use]
    pub fn new(
        list: Option<List<'a>>,
        metadata: Option<&'a dyn MediaLookup>,
        mapping: Mapping<'a>,
    ) -> Self {
        Syncer {
            list,
            metadata,
            mapping,
            score_format: Mutex::new(None),
        }
    }

    /// Fetches every entry of the list, whatever its status, and applies it (`apply`).
    ///
    /// # Errors
    /// "no list to sync", "no monitored list statuses", the list's failure as it is
    /// (`Error::List`), or `apply`'s.
    pub fn sync(&self, st: &mut Store, now: i64) -> Result<SyncResult, Error> {
        let Some(l) = &self.list else {
            return Err(Error::Other("no list to sync".into()));
        };
        if l.statuses.is_empty() {
            return Err(Error::Other("no monitored list statuses".into()));
        }
        let entries = l.service.list(&STATUSES).map_err(Error::List)?;
        let batch = Batch {
            instance: ACCOUNT.to_owned(),
            entries,
            monitored: l.statuses.clone(),
        };
        apply(st, &self.mapping, &[batch], now)
    }

    /// The account's score format (`viewer`), kept for an hour; an error is not kept.
    ///
    /// # Errors
    /// The viewer's failure, as it is (`Error::List`).
    pub fn score_format(&self, service: &dyn ListService, now: i64) -> Result<String, Error> {
        let mut cache = self
            .score_format
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((format, expires)) = cache.as_ref()
            && now < *expires
        {
            return Ok(format.clone());
        }
        let acc = service.viewer().map_err(Error::List)?;
        *cache = Some((acc.score_format.clone(), now + SCORE_FORMAT_TTL));
        Ok(acc.score_format)
    }

    /// The list a follow or unfollow writes to.
    ///
    /// # Errors
    /// `Error::Refused` when there is no list or it cannot be written.
    pub fn write_target(&self) -> Result<&List<'a>, Error> {
        match &self.list {
            Some(l) if l.service.can_write() => Ok(l),
            _ => Err(Error::Refused(
                "no list connection can add shows. Connect AniList, MyAnimeList or Kitsu under Settings, Lists"
                    .into(),
            )),
        }
    }
}

/// What one account says about a series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub instance: String,
    pub status: String,
    pub progress: i64,
}

/// The list statuses by how much they want episodes.
const STATUS_RANK: [&str; 6] = [
    "CURRENT",
    "REPEATING",
    "PLANNING",
    "PAUSED",
    "COMPLETED",
    "DROPPED",
];

fn rank_of(s: &str) -> usize {
    STATUS_RANK
        .iter()
        .position(|x| *x == s)
        .unwrap_or(STATUS_RANK.len())
}

/// The accounts' states of one series merged (Go's `MergeStates`): the status that wants
/// episodes most, and the progress of the accounts with that status combined by `rule`
/// ("max", else the least). One state is returned as it is.
#[must_use]
pub fn merge_states(states: &[State], rule: &str) -> (String, i64) {
    let Some(first) = states.first() else {
        return (String::new(), 0);
    };
    let mut best = first.status.as_str();
    for s in &states[1..] {
        if rank_of(&s.status) < rank_of(best) {
            best = &s.status;
        }
    }
    let mut progress: Option<i64> = None;
    for s in states.iter().filter(|s| s.status == best) {
        progress = Some(match progress {
            None => s.progress,
            Some(p) if rule == "max" => p.max(s.progress),
            Some(p) => p.min(s.progress),
        });
    }
    (best.to_owned(), progress.unwrap_or(0))
}

/// Puts an entry on its series by the mapping: with `looked` (a media looked up at the
/// metadata provider) its IDs are that provider's, else the media's IDs join the entry's.
/// `None` for an entry without media that maps to no series.
fn place(
    m: &Mapper<'_>,
    instance: &str,
    id: &ExternalId,
    ids: &[ExternalId],
    media: Option<&Media>,
    looked: Option<&str>,
) -> Result<Option<Outcome>, Error> {
    let source = core_idmap::list_source(instance);
    let mut own = ids.to_vec();
    match (media, looked) {
        (Some(md), None) => {
            for x in &md.ids {
                if !own.iter().any(|o| o.namespace == x.namespace) {
                    own.push(x.clone());
                }
            }
        }
        (None, _) => {
            if m.find(id, &own, &source)? == 0 {
                return Ok(None);
            }
        }
        (Some(_), Some(_)) => {}
    }
    let out = match (media, looked) {
        (Some(md), Some(l)) => m.resolve_looked(
            id,
            &own,
            &source,
            &md.id,
            &md.ids,
            &core_idmap::metadata_source(l),
        ),
        _ => m.resolve(id, &own, &source),
    };
    out.map(Some)
        .map_err(|e| Error::Other(format!("list entry {id}: {e}")))
}

/// Stores an entry's media on series `sid` (Go's `upsertEntry`); `provider` names where the
/// titles came from.
fn upsert_entry(
    c: &Connection,
    sid: i64,
    e: &Entry,
    provider: &str,
    now: i64,
) -> Result<(), store::Error> {
    let m = &e.media;
    let first = |kind: &str| {
        m.titles
            .iter()
            .find(|t| t.kind == kind)
            .map_or("", |t| t.text.as_str())
    };
    let main = [first("romaji"), first("english"), first("native")];
    db::upsert_series(c, sid, e, main, now)?;
    let main = db::clean_titles(main);
    db::replace_main_titles(c, sid, &main, provider)?;
    let taken: HashSet<&str> = main.iter().map(|(t, _)| t.as_str()).collect();
    let synonyms: Vec<(String, String)> = db::clean_titles(
        m.titles
            .iter()
            .filter(|t| t.kind == "synonym")
            .map(|t| t.text.as_str()),
    )
    .into_iter()
    .filter(|(t, _)| !taken.contains(t.as_str()))
    .collect();
    db::replace_synonyms_of(c, sid, provider, &synonyms)?;
    let rels: Vec<(&str, &str, &str)> = m
        .relations
        .iter()
        .filter(|r| !r.target.namespace.is_empty() && !r.target.id.is_empty())
        .map(|r| {
            (
                r.target.namespace.as_str(),
                r.target.id.as_str(),
                r.kind.as_str(),
            )
        })
        .collect();
    db::replace_relations(c, sid, &rels)
}

/// Writes the batches' entries into the catalog in one transaction (Go's `Apply`): each entry
/// on its series by the mapping, with its media, titles, relations and list entry
/// (`series_list_entries` is replaced wholesale). A series no batch has in one of its
/// monitored statuses is unmonitored; one on no list also gets list status "" and progress 0.
/// A new series in a status that is not monitored is stored unmonitored. `monitored` is
/// otherwise the user's: it is never set again on a stored series.
///
/// # Errors
/// "list <instance>: an entry without an ID" before anything is written; `Error::EmptyList`
/// for no entries while series are on the list; a mapping or store failure.
pub fn apply(
    st: &mut Store,
    mapping: &Mapping<'_>,
    batches: &[Batch],
    now: i64,
) -> Result<SyncResult, Error> {
    for b in batches {
        if b.entries
            .iter()
            .any(|e| e.id.namespace.is_empty() || e.id.id.is_empty())
        {
            return Err(Error::Other(format!(
                "list {}: an entry without an ID",
                b.instance
            )));
        }
    }
    st.transaction_with(|c| apply_in(c, mapping, batches, now))
}

fn apply_in(
    c: &Connection,
    mapping: &Mapping<'_>,
    batches: &[Batch],
    now: i64,
) -> Result<SyncResult, Error> {
    let mut res = SyncResult::default();
    let existing = db::list_series(c)?;
    if batches.iter().all(|b| b.entries.is_empty()) {
        let n = existing
            .iter()
            .filter(|s| !s.list_status.is_empty())
            .count();
        if n > 0 {
            return Err(Error::EmptyList(n));
        }
    }
    let known: HashSet<i64> = existing.iter().map(|s| s.id).collect();
    let m = mapping.mapper(c, now)?;
    let mut on_list: HashSet<i64> = HashSet::new();
    let mut wanted: HashSet<i64> = HashSet::new();
    let mut order: Vec<i64> = Vec::new();
    let mut accounts: HashMap<i64, Vec<(&str, &Entry)>> = HashMap::new();
    let mut conflicts: HashSet<i64> = HashSet::new();
    for b in batches {
        for e in &b.entries {
            let Some(out) = place(&m, &b.instance, &e.id, &e.ids, Some(&e.media), None)? else {
                res.unresolved += 1;
                continue;
            };
            conflicts.extend(out.conflicts.iter().map(|x| x.id));
            let sid = out.series_id;
            if b.monitored.contains(&e.status) {
                wanted.insert(sid);
            }
            let st = accounts.entry(sid).or_default();
            if !st.iter().any(|(i, _)| *i == b.instance) {
                st.push((&b.instance, e));
            }
            if !on_list.insert(sid) {
                res.merged += 1;
                continue;
            }
            order.push(sid);
            upsert_entry(c, sid, e, &b.instance, now)?;
            if known.contains(&sid) {
                res.updated += 1;
            } else {
                res.added += 1;
            }
        }
    }
    res.conflicts = conflicts.len();
    let mut rows: Vec<(i64, &str, &Entry)> = Vec::new();
    for sid in &order {
        let st = &accounts[sid];
        rows.extend(st.iter().map(|(i, e)| (*sid, *i, *e)));
        if st.len() < 2 {
            continue; // one account: the series already has its state
        }
        let merged: Vec<State> = st
            .iter()
            .map(|(i, e)| State {
                instance: (*i).to_owned(),
                status: e.status.clone(),
                progress: e.progress,
            })
            .collect();
        let (status, progress) = merge_states(&merged, "");
        db::set_series_list_state(c, *sid, &status, progress, now)?;
    }
    db::replace_list_entries(c, &rows, now)?;
    for sid in &order {
        if !known.contains(sid) && !wanted.contains(sid) {
            db::set_series_monitored(c, *sid, false)?;
        }
    }
    for s in &existing {
        if !on_list.contains(&s.id) && (!s.list_status.is_empty() || s.progress != 0) {
            db::set_series_list_state(c, s.id, "", 0, now)?;
        }
        if wanted.contains(&s.id) || !s.monitored {
            continue;
        }
        db::set_series_monitored(c, s.id, false)?;
        res.unmonitored += 1;
    }
    Ok(res)
}
