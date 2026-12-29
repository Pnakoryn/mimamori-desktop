//! Following and unfollowing a show for the UI, ported from mimamori v0.1.0
//! `internal/follow`: the list `Syncer` writes the one entry to the list and straight into
//! the catalog, so the series is wanted without waiting for a sync. `CheckNow` and `Next`
//! need the orchestrator and are not ported.

use std::fmt;

use mimamori_core::gates::{self, Config};
use mimamori_core::metadata::ExternalId;
use rusqlite::{Connection, OptionalExtension};

use crate::listsync::{self, FollowRequest, NAMESPACE, Syncer};
use crate::store::{self, Store};
use crate::wanted::{self, Calculator};

/// A follow failure.
#[derive(Debug)]
pub enum Error {
    /// No list `Syncer` to write through (Go's `ErrNoLists`).
    NoLists,
    /// A request the caller can correct; nothing was written.
    Invalid(String),
    /// A refusal or failure of the list sync, as it is.
    List(listsync::Error),
    Store(store::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoLists => f.write_str("no list instances are configured in this process"),
            Error::Invalid(m) => f.write_str(m),
            Error::List(e) => e.fmt(f),
            Error::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<listsync::Error> for Error {
    fn from(e: listsync::Error) -> Self {
        Error::List(e)
    }
}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Store(e)
    }
}

/// Follows and unfollows.
pub struct Service<'a> {
    /// Writes the list entries; `None`: every call fails with `Error::NoLists`.
    pub lists: Option<&'a Syncer<'a>>,
    /// The config's gates (Go: `Settings.Effective(ctx).Gates`).
    pub base: Config,
}

/// A follow: the show by its `AniList` ID, by an ID in another namespace, or a series of the
/// catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub anilist_id: i64,
    pub external_id: ExternalId,
    pub series_id: i64,
    pub status: String,
    /// The series' own download choice (`gates::SERIES_*`); empty leaves it as it is.
    pub download: String,
}

/// What a follow did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Followed {
    pub series_id: i64,
    pub series_title: String,
    pub account: String,
    pub status: String,
    pub added: bool,
    pub monitored: bool,
    /// The episodes the next check would look for, after the gates.
    pub wanted_count: usize,
    pub wanted: String,
}

/// What `add_library` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddedLibrary {
    pub series_id: i64,
    pub series_title: String,
    /// The series is new to the catalog; false: it was stored already and is unchanged.
    pub added: bool,
}

/// An unfollow: `how` is pause, drop or remove (remove needs `confirm`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnfollowRequest {
    pub how: String,
    pub confirm: bool,
}

/// What an unfollow did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unfollowed {
    pub series_id: i64,
    pub series_title: String,
    pub account: String,
    pub status: String,
    pub wanted_by: Vec<String>,
    pub monitored: bool,
}

/// Go's `Series.Title()`: romaji, else English, else "" (also for a missing series).
fn title_of(c: &Connection, id: i64) -> String {
    c.query_row(
        "SELECT title_romaji, title_english FROM series WHERE id = ?1",
        [id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )
    .optional()
    .ok()
    .flatten()
    .map_or_default(|(romaji, english)| if romaji.is_empty() { english } else { romaji })
}

impl Service<'_> {
    fn lists(&self) -> Result<&Syncer<'_>, Error> {
        self.lists.ok_or(Error::NoLists)
    }

    /// Follows a show and sets the series' download choice.
    ///
    /// # Errors
    /// `Error::NoLists`; `Error::Invalid` for no ID or an unknown download choice (nothing
    /// written); the list sync's refusals and failures as they are; a store failure while
    /// saving the choice, after the list and the catalog were written.
    pub fn follow(&self, st: &mut Store, req: &Request, now: i64) -> Result<Followed, Error> {
        let lists = self.lists()?;
        let id = if req.anilist_id != 0 {
            ExternalId {
                namespace: NAMESPACE.to_owned(),
                id: req.anilist_id.to_string(),
            }
        } else if !req.external_id.id.is_empty() {
            req.external_id.clone()
        } else if req.series_id != 0 {
            ExternalId::default()
        } else {
            return Err(Error::Invalid("give anilist_id or series_id".to_owned()));
        };
        if !req.download.is_empty() {
            // checked before anything is written
            gates::series_choice_patch(&req.download)
                .map_err(|e| Error::Invalid(format!("download: {e}")))?;
        }
        let res = lists.follow(
            st,
            &FollowRequest {
                id,
                series_id: req.series_id,
                status: req.status.clone(),
            },
            now,
        )?;
        if !req.download.is_empty() {
            let base = &self.base;
            st.transaction_with(|c| {
                wanted::set_series_choice(c, base, res.series_id, &req.download, now)
            })?;
        }
        let mut out = Followed {
            series_id: res.series_id,
            series_title: title_of(st.conn(), res.series_id),
            account: res.account,
            status: res.entry.status,
            added: res.added,
            monitored: true,
            ..Followed::default()
        };
        if let Ok(r) =
            Calculator::new(self.base.clone(), None).series(st.conn(), res.series_id, now)
        {
            out.wanted_count = r.wanted.len();
            out.wanted = r.wanted_ranges();
        }
        Ok(out)
    }

    /// Stores an `AniList` show in the catalog as a library-only series (unmonitored, on no
    /// list); an existing series is left as it is.
    ///
    /// # Errors
    /// `Error::NoLists`; `Error::Invalid` for no ID; the list sync's failures.
    pub fn add_library(
        &self,
        st: &mut Store,
        anilist_id: i64,
        now: i64,
    ) -> Result<AddedLibrary, Error> {
        let lists = self.lists()?;
        if anilist_id <= 0 {
            return Err(Error::Invalid("give anilist_id".to_owned()));
        }
        let id = ExternalId {
            namespace: NAMESPACE.to_owned(),
            id: anilist_id.to_string(),
        };
        let res = lists.add_to_catalog(st, &id, now)?;
        Ok(AddedLibrary {
            series_id: res.series_id,
            series_title: title_of(st.conn(), res.series_id),
            added: res.added,
        })
    }

    /// Pauses, drops or removes a series' entry.
    ///
    /// # Errors
    /// `Error::NoLists`; the list sync's refusals and failures as they are.
    pub fn unfollow(
        &self,
        st: &mut Store,
        id: i64,
        req: &UnfollowRequest,
        now: i64,
    ) -> Result<Unfollowed, Error> {
        let lists = self.lists()?;
        let res = lists.unfollow(
            st,
            &listsync::UnfollowRequest {
                series_id: id,
                how: req.how.clone(),
                confirm: req.confirm,
            },
            now,
        )?;
        Ok(Unfollowed {
            series_id: id,
            series_title: title_of(st.conn(), id),
            account: res.account,
            status: res.status,
            wanted_by: res.wanted_by,
            monitored: res.monitored,
        })
    }
}
