//! The cross-provider ID mapping over the store, ported from mimamori v0.1.0
//! `internal/idmap/mapper.go`: one series per show, whichever lists and metadata providers
//! name it. A list entry (its primary ID and the cross references it carries) is resolved to
//! a series, found through any ID already mapped or created; the claims it makes are written
//! by rank, and claims that do not fit are recorded as ID conflicts.

use std::collections::HashSet;
use std::fmt::Write as _;

use mimamori_core::idmap::{Db, RANK_PRIMARY, SOURCE_OFFLINE, SOURCE_RELATIONS, rank};
use mimamori_core::metadata::ExternalId;
use rusqlite::Connection;

pub use crate::store::IdConflict;
use crate::store::{self, Error};

/// What `Mapper::resolve` did: the series of the entry, whether it was created, and the
/// conflicts the claims raised (as stored).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outcome {
    pub series_id: i64,
    pub created: bool,
    pub conflicts: Vec<IdConflict>,
}

/// One ID a resolve says belongs to the entry.
struct Claim {
    id: ExternalId,
    source: String,
    rank: i64,
    /// The entry's own ID.
    primary: bool,
    /// Said by the caller about this entry (the primary, its own IDs, a looked-up media's
    /// ID), as opposed to a looked-up cross reference or a mapping database's.
    own: bool,
}

/// Maps external IDs onto series inside one transaction.
pub struct Mapper<'a> {
    c: &'a Connection,
    offline: Option<&'a Db>,
    relations: Option<&'a Db>,
    /// (namespace, id, series) the user detached.
    rejected: HashSet<(String, String, i64)>,
    now: i64,
}

/// The rank of a stored mapping: an entry ranks at least `RANK_PRIMARY` unless its source is
/// the user's.
fn stored_rank(e: &store::ExternalId) -> i64 {
    let r = rank(&e.source);
    if e.entry && e.source != mimamori_core::idmap::SOURCE_USER {
        r.max(RANK_PRIMARY)
    } else {
        r
    }
}

/// How a conflict's detail names a source.
fn who(source: &str) -> String {
    if let Some(i) = source.strip_prefix("list:") {
        format!("the list {i}")
    } else if let Some(i) = source.strip_prefix("metadata:") {
        format!("the metadata provider {i}")
    } else if source == SOURCE_OFFLINE {
        "the offline database".to_owned()
    } else {
        source.to_owned()
    }
}

/// `get_external_id` with `None` for an unmapped ID.
fn mapped(c: &Connection, id: &ExternalId) -> Result<Option<store::ExternalId>, Error> {
    match store::get_external_id(c, &id.namespace, &id.id) {
        Ok(e) => Ok(Some(e)),
        Err(Error::NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

impl<'a> Mapper<'a> {
    /// Reads the rejections (Go's `NewMapper`). `c` is a transaction: the caller commits.
    /// `offline` and `relations` are the mapping databases, when there are any.
    ///
    /// # Errors
    /// `Error::Sqlite` on query failure.
    pub fn new(
        c: &'a Connection,
        offline: Option<&'a Db>,
        relations: Option<&'a Db>,
        now: i64,
    ) -> Result<Mapper<'a>, Error> {
        let rejected = store::list_rejections(c)?
            .into_iter()
            .map(|r| (r.namespace, r.id, r.series_id))
            .collect();
        Ok(Mapper {
            c,
            offline,
            relations,
            rejected,
            now,
        })
    }

    fn is_rejected(&self, id: &ExternalId, series_id: i64) -> bool {
        self.rejected
            .contains(&(id.namespace.clone(), id.id.clone(), series_id))
    }

    /// The claims of an entry: the primary, then the own IDs (`source`), then a looked-up
    /// media and its IDs (`looked`), then what anime-relations and the offline database add
    /// for the claims so far. One claim per namespace, the first; an ID without its ID part
    /// is skipped.
    fn claims(
        &self,
        primary: &ExternalId,
        own: &[ExternalId],
        source: &str,
        looked: Option<(&ExternalId, &[ExternalId], &str)>,
    ) -> Vec<Claim> {
        let mut out = vec![Claim {
            id: primary.clone(),
            source: source.to_owned(),
            rank: if source == mimamori_core::idmap::SOURCE_USER {
                rank(source)
            } else {
                rank(source).max(RANK_PRIMARY)
            },
            primary: true,
            own: true,
        }];
        let add = |out: &mut Vec<Claim>, id: &ExternalId, source: &str, own: bool| {
            if id.id.is_empty() || out.iter().any(|c| c.id.namespace == id.namespace) {
                return;
            }
            out.push(Claim {
                id: id.clone(),
                source: source.to_owned(),
                rank: rank(source),
                primary: false,
                own,
            });
        };
        for id in own {
            add(&mut out, id, source, true);
        }
        if let Some((media, ids, looked_source)) = looked {
            add(&mut out, media, looked_source, true);
            for id in ids {
                add(&mut out, id, looked_source, false);
            }
        }
        for (db, db_source) in [
            (self.relations, SOURCE_RELATIONS),
            (self.offline, SOURCE_OFFLINE),
        ] {
            let Some(db) = db else { continue };
            let found: Vec<ExternalId> = out
                .iter()
                .filter_map(|c| db.lookup(&c.id))
                .flatten()
                .collect();
            for id in &found {
                add(&mut out, id, db_source, false);
            }
        }
        out
    }

    /// A firm ID (ranking at least `RANK_PRIMARY`) of `series_id` in the primary's namespace
    /// other than the primary: the series is another entry of that site.
    fn firm_other(
        &self,
        series_id: i64,
        primary: &ExternalId,
    ) -> Result<Option<store::ExternalId>, Error> {
        Ok(store::external_ids_of(self.c, series_id)?
            .into_iter()
            .find(|e| {
                e.namespace == primary.namespace
                    && e.id != primary.id
                    && stored_rank(e) >= RANK_PRIMARY
            }))
    }

    /// The series of the claims: the primary's, else the first other claim's whose series
    /// the primary is not rejected for and that is not another entry of the primary's site;
    /// 0 for none.
    fn series_of(&self, claims: &[Claim]) -> Result<i64, Error> {
        let primary = &claims[0].id;
        if let Some(e) = mapped(self.c, primary)? {
            return Ok(e.series_id);
        }
        for cl in &claims[1..] {
            let Some(e) = mapped(self.c, &cl.id)? else {
                continue;
            };
            if self.is_rejected(primary, e.series_id)
                || self.firm_other(e.series_id, primary)?.is_some()
            {
                continue;
            }
            return Ok(e.series_id);
        }
        Ok(0)
    }

    /// Resolves a list entry: `primary` is its ID at the list, `own` the cross references it
    /// carries, `source` who says so (`list_source`, `metadata_source`, ...).
    ///
    /// # Errors
    /// `idmap: entry without an ID` for a primary without namespace or ID; a store error.
    pub fn resolve(
        &self,
        primary: &ExternalId,
        own: &[ExternalId],
        source: &str,
    ) -> Result<Outcome, Error> {
        self.resolve_claims(primary, own, source, None)
    }

    /// `resolve` with a media looked up for the entry at a metadata provider: `media` is its
    /// ID there and `ids` the IDs it names, both said by `looked_source`.
    ///
    /// # Errors
    /// As `resolve`.
    pub fn resolve_looked(
        &self,
        primary: &ExternalId,
        own: &[ExternalId],
        source: &str,
        media: &ExternalId,
        ids: &[ExternalId],
        looked_source: &str,
    ) -> Result<Outcome, Error> {
        self.resolve_claims(primary, own, source, Some((media, ids, looked_source)))
    }

    fn resolve_claims(
        &self,
        primary: &ExternalId,
        own: &[ExternalId],
        source: &str,
        looked: Option<(&ExternalId, &[ExternalId], &str)>,
    ) -> Result<Outcome, Error> {
        if primary.namespace.is_empty() || primary.id.is_empty() {
            return Err(Error::Other("idmap: entry without an ID".into()));
        }
        let claims = self.claims(primary, own, source, looked);
        let mut out = Outcome {
            series_id: self.series_of(&claims)?,
            ..Outcome::default()
        };
        if out.series_id == 0 {
            let anilist = claims
                .iter()
                .find(|c| c.id.namespace == "anilist")
                .and_then(|c| c.id.id.parse().ok())
                .unwrap_or(0);
            out.series_id = store::new_series_id(self.c, anilist)?;
            store::upsert_series(self.c, out.series_id, self.now)?;
            out.created = true;
        }
        for cl in &claims {
            if let Some(x) = self.apply(cl, primary, out.series_id)? {
                out.conflicts.push(x);
            }
        }
        Ok(out)
    }

    fn put(&self, cl: &Claim, series_id: i64, entry: bool) -> Result<(), Error> {
        store::put_external_id(
            self.c,
            &store::ExternalId {
                namespace: cl.id.namespace.clone(),
                id: cl.id.id.clone(),
                series_id,
                source: cl.source.clone(),
                entry,
                updated_at: self.now,
            },
            self.now,
        )
    }

    fn record(&self, x: &IdConflict) -> Result<IdConflict, Error> {
        store::record_id_conflict(self.c, x, self.now)
    }

    /// Writes one claim for `sid`, or returns the conflict it raised.
    fn apply(
        &self,
        cl: &Claim,
        primary: &ExternalId,
        sid: i64,
    ) -> Result<Option<IdConflict>, Error> {
        if self.is_rejected(&cl.id, sid) {
            return Ok(None);
        }
        if let Some(e) = mapped(self.c, &cl.id)? {
            if e.series_id == sid {
                // The entry's own ID stays as its list stored it.
                if cl.rank > stored_rank(&e) && !(cl.primary && e.entry) {
                    self.put(cl, sid, cl.primary || e.entry)?;
                }
                return Ok(None);
            }
            if !cl.own {
                return Ok(None);
            }
            let mut detail = format!(
                "{} says {primary} (series {sid}) is {}, which is series {}",
                who(&cl.source),
                cl.id,
                e.series_id
            );
            if let Some(f) = self.firm_other(e.series_id, primary)? {
                let _ = write!(detail, " ({}:{})", f.namespace, f.id);
            }
            return self
                .record(&IdConflict {
                    kind: "taken".into(),
                    namespace: cl.id.namespace.clone(),
                    external_id: cl.id.id.clone(),
                    series_id: sid,
                    other_series_id: e.series_id,
                    source: cl.source.clone(),
                    hold: e.entry,
                    detail,
                    ..IdConflict::default()
                })
                .map(Some);
        }
        for o in store::external_ids_of(self.c, sid)?
            .into_iter()
            .filter(|o| o.namespace == cl.id.namespace)
        {
            if cl.rank > stored_rank(&o) {
                store::delete_external_id(self.c, &o.namespace, &o.id)?;
                continue;
            }
            if !cl.own {
                return Ok(None);
            }
            let detail = format!(
                "{} says series {sid} is {}, but it is {}:{} ({})",
                who(&cl.source),
                cl.id,
                o.namespace,
                o.id,
                who(&o.source)
            );
            return self
                .record(&IdConflict {
                    kind: "differs".into(),
                    namespace: cl.id.namespace.clone(),
                    external_id: cl.id.id.clone(),
                    series_id: sid,
                    other_id: o.id,
                    source: cl.source.clone(),
                    detail,
                    ..IdConflict::default()
                })
                .map(Some);
        }
        self.put(cl, sid, cl.primary)?;
        Ok(None)
    }

    /// The series an entry belongs to, 0 for none; nothing is written.
    ///
    /// # Errors
    /// A store error.
    pub fn find(
        &self,
        primary: &ExternalId,
        own: &[ExternalId],
        source: &str,
    ) -> Result<i64, Error> {
        self.series_of(&self.claims(primary, own, source, None))
    }

    /// The IDs an entry claims: the primary, its own IDs and what the mapping databases add.
    #[must_use]
    pub fn expand(&self, primary: &ExternalId, own: &[ExternalId]) -> Vec<ExternalId> {
        self.claims(primary, own, "", None)
            .into_iter()
            .map(|c| c.id)
            .collect()
    }
}
