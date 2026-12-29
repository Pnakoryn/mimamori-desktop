//! Follow, unfollow and add to the catalog, ported from mimamori v0.1.0
//! `internal/listsync/follow.go` with one account: following a show adds it to the account's
//! list and then straight into the catalog, so the series is wanted without waiting for a
//! sync.

use mimamori_core::gates::quote;
use mimamori_core::metadata::{ExternalId, Media};
use rusqlite::Connection;

use super::{
    ACCOUNT, Entry, EntryUpdate, Error, LOOKUP_NAMESPACES, List, NAMESPACE, State, Syncer, db,
    merge_states, place, upsert_entry,
};
use crate::store::{self, Store};

/// A show to follow: `id` (an `AniList` ID) or `series_id` (a catalog series), exactly one;
/// `status` is CURRENT or PLANNING, "" is CURRENT.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FollowRequest {
    pub id: ExternalId,
    pub series_id: i64,
    pub status: String,
}

/// What `Syncer::follow` did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FollowResult {
    /// The account written to.
    pub account: String,
    /// The entry as the list now has it.
    pub entry: Entry,
    pub series_id: i64,
    /// The series is new to the catalog.
    pub added: bool,
}

/// A series to unfollow: `how` is "pause", "drop" or "remove" ("" is pause); remove needs
/// `confirm`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnfollowRequest {
    pub series_id: i64,
    pub how: String,
    pub confirm: bool,
}

/// What `Syncer::unfollow` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnfollowResult {
    /// The account written to.
    pub account: String,
    /// The entry's status now; "" when it was removed.
    pub status: String,
    /// The other accounts that still want the series (none with one account).
    pub wanted_by: Vec<String>,
    /// The series is still monitored.
    pub monitored: bool,
}

/// What `Syncer::add_to_catalog` did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AddResult {
    pub series_id: i64,
    /// The series is new to the catalog (and stored unmonitored).
    pub added: bool,
}

fn refuse(msg: impl Into<String>) -> Error {
    Error::Refused(msg.into())
}

/// Whether `s` is the canonical decimal of a positive integer.
fn valid_anilist_id(s: &str) -> bool {
    s.parse::<i64>().is_ok_and(|n| n > 0 && n.to_string() == s)
}

impl Syncer<'_> {
    /// The anime to write: `id`, which must be an `AniList` ID, or the `AniList` ID of the
    /// series `sid` (Go's `idIn`). Exactly one is given.
    fn id_in(c: &Connection, id: &ExternalId, sid: i64) -> Result<ExternalId, Error> {
        let none = id.namespace.is_empty() && id.id.is_empty();
        if none == (sid == 0) {
            return Err(refuse(format!(
                "give the anime's {NAMESPACE} ID or a series"
            )));
        }
        if sid == 0 {
            if id.namespace != NAMESPACE || id.id.is_empty() {
                return Err(refuse(format!("{ACCOUNT} takes {NAMESPACE} IDs, not {id}")));
            }
            if !valid_anilist_id(&id.id) {
                return Err(refuse(format!(
                    "{} is not a valid AniList id",
                    quote(&id.id)
                )));
            }
            return Ok(id.clone());
        }
        match db::series_monitored(c, sid) {
            Err(store::Error::NotFound) => return Err(refuse(format!("no series {sid}"))),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let ids = store::external_ids_of(c, sid)?;
        let mut pick: Option<&store::ExternalId> = None;
        for x in ids.iter().filter(|x| x.namespace == NAMESPACE) {
            if x.entry {
                pick = Some(x);
                break;
            }
            pick = pick.or(Some(x));
        }
        pick.map(|x| ExternalId {
            namespace: NAMESPACE.to_owned(),
            id: x.id.clone(),
        })
        .ok_or_else(|| {
            refuse(format!(
                "series {sid} has no {NAMESPACE} ID, so {ACCOUNT} cannot list it"
            ))
        })
    }

    /// Sets the series' list state to its list entry's (none: no list), as a sync would, and
    /// returns whether the account wants it (Go's `mergeEntries` with one account).
    fn merge_entries(
        l: &List<'_>,
        c: &Connection,
        sid: i64,
        now: i64,
    ) -> Result<bool, store::Error> {
        let entries = db::list_entries_of(c, sid)?;
        let Some((instance, status, progress)) = entries.into_iter().find(|e| e.0 == ACCOUNT)
        else {
            db::set_series_list_state(c, sid, "", 0, now)?;
            return Ok(false);
        };
        let wanted = l.statuses.contains(&status);
        let (status, progress) = merge_states(
            &[State {
                instance,
                status,
                progress,
            }],
            "",
        );
        db::set_series_list_state(c, sid, &status, progress, now)?;
        Ok(wanted)
    }

    /// Adds the show to the account's list (its progress stays as it was, 0 for a new entry)
    /// and then into the catalog, the way a sync stores one entry; the series is monitored,
    /// also one the user had unmonitored. A status the account does not monitor is refused.
    ///
    /// # Errors
    /// `Error::Refused` before anything is written; `Error::ListSite` when the list write
    /// fails; a catalog failure after it, wrapped as "<id> is on anilist's list; the catalog
    /// has it after the next sync: …".
    pub fn follow(
        &self,
        st: &mut Store,
        req: &FollowRequest,
        now: i64,
    ) -> Result<FollowResult, Error> {
        let status = if req.status.is_empty() {
            "CURRENT"
        } else {
            req.status.as_str()
        };
        if status != "CURRENT" && status != "PLANNING" {
            return Err(refuse(format!(
                "a show is followed as CURRENT or PLANNING, not {}",
                quote(status)
            )));
        }
        let l = self.write_target()?;
        if !l.statuses.iter().any(|s| s == status) {
            return Err(refuse(format!(
                "{ACCOUNT} monitors [{}] only: a {status} entry would be unmonitored with the next sync",
                l.statuses.join(" ")
            )));
        }
        let id = Self::id_in(st.conn(), &req.id, req.series_id)?;
        let e = l
            .service
            .save_entry(
                &id,
                &EntryUpdate {
                    status: status.to_owned(),
                    progress: None,
                },
            )
            .map_err(Error::ListSite)?;
        let mapping = self.mapping;
        let stored = st.transaction_with(|c| -> Result<(i64, bool), Error> {
            let m = mapping.mapper(c, now)?;
            let out = place(&m, ACCOUNT, &e.id, &e.ids, Some(&e.media), None)?
                .ok_or_else(|| Error::Other(format!("no metadata provider knows {id}")))?;
            upsert_entry(c, out.series_id, &e, ACCOUNT, now)?;
            db::set_list_entry(c, out.series_id, ACCOUNT, &e, now)?;
            Self::merge_entries(l, c, out.series_id, now)?;
            db::set_series_monitored(c, out.series_id, true)?;
            Ok((out.series_id, out.created))
        });
        let (series_id, added) = stored.map_err(|err| {
            Error::Other(format!(
                "{id} is on {ACCOUNT}'s list; the catalog has it after the next sync: {err}"
            ))
        })?;
        Ok(FollowResult {
            account: ACCOUNT.to_owned(),
            entry: e,
            series_id,
            added,
        })
    }

    /// Pauses, drops or removes the series' entry on the account's list, then applies that to
    /// the catalog as the next sync would; the series is unmonitored when the account no
    /// longer wants it. Pausing or dropping needs the series' list entry in the catalog.
    ///
    /// # Errors
    /// `Error::Refused` before anything is written; `Error::ListSite` when the list write
    /// fails; a catalog failure after it, wrapped as "anilist's list is changed; the catalog
    /// follows with the next sync: …".
    pub fn unfollow(
        &self,
        st: &mut Store,
        req: &UnfollowRequest,
        now: i64,
    ) -> Result<UnfollowResult, Error> {
        let how = if req.how.is_empty() {
            "pause"
        } else {
            req.how.as_str()
        };
        let status = match how {
            "pause" => "PAUSED",
            "drop" => "DROPPED",
            "remove" if !req.confirm => {
                return Err(refuse(
                    "removing a show deletes its entry and history on the list site; confirm it, or pause or drop it instead",
                ));
            }
            "remove" => "",
            _ => {
                return Err(refuse(format!(
                    "unknown way to unfollow {}: pause, drop or remove",
                    quote(how)
                )));
            }
        };
        let l = self.write_target()?;
        let id = Self::id_in(st.conn(), &ExternalId::default(), req.series_id)?;
        let entries = db::list_entries_of(st.conn(), req.series_id)?;
        if how != "remove" && !entries.iter().any(|e| e.0 == ACCOUNT) {
            return Err(refuse(format!(
                "series {} is not on {ACCOUNT}'s list",
                req.series_id
            )));
        }
        let saved = if how == "remove" {
            l.service.delete_entry(&id).map_err(Error::ListSite)?;
            None
        } else {
            let e = l
                .service
                .save_entry(
                    &id,
                    &EntryUpdate {
                        status: status.to_owned(),
                        progress: None,
                    },
                )
                .map_err(Error::ListSite)?;
            Some(e)
        };
        let sid = req.series_id;
        let mut res = UnfollowResult {
            account: ACCOUNT.to_owned(),
            status: saved
                .as_ref()
                .map_or_else(String::new, |e| e.status.clone()),
            ..UnfollowResult::default()
        };
        let monitored = st.transaction_with(|c| -> Result<bool, store::Error> {
            match saved.as_ref().filter(|e| !e.status.is_empty()) {
                Some(e) => db::set_list_entry(c, sid, ACCOUNT, e, now)?,
                None => db::delete_list_entry(c, sid, ACCOUNT)?,
            }
            if !Self::merge_entries(l, c, sid, now)? {
                db::set_series_monitored(c, sid, false)?;
                return Ok(false);
            }
            db::series_monitored(c, sid)
        });
        res.monitored = monitored.map_err(|err| {
            Error::Other(format!(
                "{ACCOUNT}'s list is changed; the catalog follows with the next sync: {err}"
            ))
        })?;
        Ok(res)
    }

    /// Stores a show in the catalog the way a follow does (metadata lookup, titles, IDs,
    /// relations) without touching the list. A new series is unmonitored; a stored one is
    /// left as it is.
    ///
    /// # Errors
    /// `Error::Metadata` when the lookup fails; "no metadata provider knows <id>"; a mapping
    /// or store failure.
    pub fn add_to_catalog(
        &self,
        st: &mut Store,
        id: &ExternalId,
        now: i64,
    ) -> Result<AddResult, Error> {
        let media = self.lookup_media(st.conn(), id, now)?;
        let mapping = self.mapping;
        st.transaction_with(|c| {
            let m = mapping.mapper(c, now)?;
            let looked = media.as_ref().map(|_| ACCOUNT);
            let out = place(&m, "", id, &[], media.as_ref(), looked)?
                .ok_or_else(|| Error::Other(format!("no metadata provider knows {id}")))?;
            let res = AddResult {
                series_id: out.series_id,
                added: out.created,
            };
            if !out.created {
                return Ok(res);
            }
            match &media {
                Some(md) => {
                    let e = Entry {
                        id: id.clone(),
                        media: md.clone(),
                        ..Entry::default()
                    };
                    upsert_entry(c, out.series_id, &e, ACCOUNT, now)?;
                }
                None => db::set_series_list_state(c, out.series_id, "", 0, now)?,
            }
            db::set_series_monitored(c, out.series_id, false)?;
            Ok(res)
        })
    }

    /// The media of an entry without it, looked up by every ID the mapping and the series it
    /// already maps to give, in the namespaces the lookup resolves (Go's `lookupMedia`).
    fn lookup_media(
        &self,
        c: &Connection,
        id: &ExternalId,
        now: i64,
    ) -> Result<Option<Media>, Error> {
        let Some(meta) = self.metadata else {
            return Ok(None);
        };
        let m = self.mapping.mapper(c, now)?;
        let mut ids = m.expand(id, &[]);
        let sid = m.find(id, &[], "")?;
        if sid != 0 {
            for k in store::external_ids_of(c, sid)? {
                if !ids.iter().any(|x| x.namespace == k.namespace) {
                    ids.push(ExternalId {
                        namespace: k.namespace,
                        id: k.id,
                    });
                }
            }
        }
        let mut ask: Vec<ExternalId> = Vec::new();
        for x in &ids {
            if LOOKUP_NAMESPACES.contains(&x.namespace.as_str()) && !ask.contains(x) {
                ask.push(x.clone());
            }
        }
        if ask.is_empty() {
            return Ok(None);
        }
        let found = meta.lookup(&ask).map_err(Error::Metadata)?;
        // Go's byID: a later media wins an ID two of them name.
        Ok(ids
            .iter()
            .find_map(|x| found.iter().rev().find(|md| md.ids.contains(x)).cloned()))
    }
}
