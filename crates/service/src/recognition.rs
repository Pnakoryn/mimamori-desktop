//! Recognition's store glue: the catalog and the user's overrides loaded from the store, and
//! the [`Editor`] for aliases, pins, ignore patterns and extra queries (mimamori
//! `internal/recognition` `LoadCatalog`, `LoadOverrides` and `Editor`).

use std::collections::{HashMap, HashSet};

use mimamori_core::recognition::{
    Engine, Ignore, Level, Overrides, Pin, PinKind, Series, Title, TitleKind, normalize,
    normalize_info_hash, normalize_prefix, validate_pattern,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::store::{Error, Store};

/// Where the IDs of untracked related entries outside `AniList` start.
const UNTRACKED_BASE: i64 = -(1 << 50);

pub(crate) fn title_kind(s: &str) -> TitleKind {
    match s {
        "main" => TitleKind::Main,
        "synonym" => TitleKind::Synonym,
        "user" => TitleKind::User,
        _ => TitleKind::Folder,
    }
}

fn to_u32(v: Option<i64>) -> u32 {
    v.and_then(|n| u32::try_from(n).ok()).unwrap_or(0)
}

/// The series rows, ordered by ID.
fn load_series_rows(c: &Connection) -> Result<Vec<Series>, Error> {
    let mut st = c.prepare(
        "SELECT id, format, airing_status, episodes, next_airing_ep, season_year
         FROM series ORDER BY id",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Series {
            id: r.get(0)?,
            format: r.get(1)?,
            status: r.get(2)?,
            episodes: to_u32(r.get(3)?),
            next_airing_ep: to_u32(r.get(4)?),
            year: to_u32(r.get(5)?),
            ..Series::default()
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn load_titles(c: &Connection, cat: &mut [Series], at: &HashMap<i64, usize>) -> Result<(), Error> {
    let mut st =
        c.prepare("SELECT series_id, title, kind FROM series_titles ORDER BY series_id, title")?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, text, kind) = row?;
        if let Some(&i) = at.get(&id) {
            cat[i].titles.push(Title {
                text,
                kind: title_kind(&kind),
            });
        }
    }
    Ok(())
}

/// What `external_ids` says: the series each exact `(namespace, id)` pair belongs to and the
/// series that have any external ID. Sets the series' `anilist_id`.
struct ExternalIds {
    owner: HashMap<(String, String), i64>,
    has_any: HashSet<i64>,
}

fn load_external_ids(
    c: &Connection,
    cat: &mut [Series],
    at: &HashMap<i64, usize>,
) -> Result<ExternalIds, Error> {
    let mut st = c.prepare(
        "SELECT series_id, namespace, external_id FROM external_ids
         ORDER BY series_id, namespace, external_id",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut ext = ExternalIds {
        owner: HashMap::new(),
        has_any: HashSet::new(),
    };
    let mut seen_anilist = HashSet::new();
    for row in rows {
        let (id, ns, eid) = row?;
        ext.has_any.insert(id);
        if let Some(&i) = at.get(&id) {
            let first = ns == "anilist" && seen_anilist.insert(id);
            let s = &mut cat[i];
            if s.anilist_id.is_none() {
                s.anilist_id = Some(0);
            }
            if first {
                s.anilist_id = Some(eid.parse::<u32>().unwrap_or(0));
            }
        }
        ext.owner.insert((ns, eid), id);
    }
    Ok(ext)
}

/// Resolves relation targets to catalog IDs.
struct Targets<'a> {
    ext: &'a ExternalIds,
    exists: &'a HashSet<i64>,
    untracked: HashMap<(String, String), i64>,
}

impl Targets<'_> {
    fn resolve(&mut self, ns: &str, related: &str) -> i64 {
        if let Some(&id) = self.ext.owner.get(&(ns.to_owned(), related.to_owned())) {
            return id;
        }
        if ns == "anilist"
            && let Ok(n) = related.parse::<i64>()
            && n > 0
        {
            let tracked = self.exists.contains(&n) && !self.ext.has_any.contains(&n);
            return if tracked { n } else { -n };
        }
        let k = i64::try_from(self.untracked.len()).unwrap_or(i64::MAX);
        *self
            .untracked
            .entry((ns.to_owned(), related.to_owned()))
            .or_insert(UNTRACKED_BASE - k)
    }
}

fn load_relations(
    c: &Connection,
    cat: &mut [Series],
    at: &HashMap<i64, usize>,
    ext: &ExternalIds,
) -> Result<(), Error> {
    let exists: HashSet<i64> = at.keys().copied().collect();
    let mut targets = Targets {
        ext,
        exists: &exists,
        untracked: HashMap::new(),
    };
    let mut st = c.prepare(
        "SELECT series_id, namespace, related_id, relation_type FROM series_relations
         WHERE relation_type IN ('SEQUEL', 'PREQUEL', 'PARENT')
         ORDER BY series_id, namespace, related_id, relation_type",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (id, ns, related, kind) = row?;
        let target = targets.resolve(&ns, &related);
        if let Some(&i) = at.get(&id) {
            let s = &mut cat[i];
            match kind.as_str() {
                "SEQUEL" => s.sequels.push(target),
                "PREQUEL" => s.prequels.push(target),
                _ => s.parents.push(target),
            }
        }
    }
    Ok(())
}

/// Reads every series with its titles, external-ID mapping and relations.
///
/// # Errors
/// `Error::Sqlite` on a query failure.
pub fn load_catalog(c: &Connection) -> Result<Vec<Series>, Error> {
    let mut cat = load_series_rows(c)?;
    let at: HashMap<i64, usize> = cat.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    load_titles(c, &mut cat, &at)?;
    let ext = load_external_ids(c, &mut cat, &at)?;
    load_relations(c, &mut cat, &at, &ext)?;
    Ok(cat)
}

/// Reads the pins and ignore patterns.
///
/// # Errors
/// `Error::Sqlite` on a query failure.
pub fn load_overrides(c: &Connection) -> Result<Overrides, Error> {
    let mut o = Overrides::default();
    let mut st = c.prepare("SELECT kind, key, series_id FROM pins ORDER BY kind, key")?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (kind, key, series_id) = row?;
        let kind = if kind == "infohash" {
            PinKind::InfoHash
        } else {
            PinKind::Prefix
        };
        o.pins.push(Pin {
            kind,
            key,
            series_id,
        });
    }
    let mut st =
        c.prepare("SELECT series_id, pattern FROM ignore_patterns ORDER BY series_id, pattern")?;
    let rows = st.query_map([], |r| {
        Ok(Ignore {
            series_id: r.get(0)?,
            pattern: r.get(1)?,
        })
    })?;
    for row in rows {
        o.ignores.push(row?);
    }
    Ok(o)
}

/// The user titles of a series, ordered by title; empty for an unknown series.
///
/// # Errors
/// `Error::Sqlite` on a query failure.
pub fn list_aliases(c: &Connection, series_id: i64) -> Result<Vec<String>, Error> {
    let mut st = c.prepare(
        "SELECT title FROM series_titles WHERE series_id = ?1 AND kind = 'user' ORDER BY title",
    )?;
    let rows = st.query_map([series_id], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn require_series(c: &Connection, id: i64) -> Result<(), Error> {
    let found: Option<i64> = c
        .query_row("SELECT id FROM series WHERE id = ?1", [id], |r| r.get(0))
        .optional()?;
    if found.is_none() {
        return Err(Error::Invalid(format!(
            "series {id} is not in the catalog (run sync first)"
        )));
    }
    Ok(())
}

fn pin_kind_name(k: PinKind) -> &'static str {
    match k {
        PinKind::InfoHash => "infohash",
        PinKind::Prefix => "prefix",
    }
}

fn pin_key(kind: PinKind, key: &str) -> Result<String, Error> {
    match kind {
        PinKind::InfoHash => normalize_info_hash(key),
        PinKind::Prefix => normalize_prefix(key),
    }
    .map_err(Error::Invalid)
}

fn deleted(n: usize) -> Result<(), Error> {
    if n == 0 { Err(Error::NotFound) } else { Ok(()) }
}

/// Changes the user's aliases, pins, ignore patterns and extra queries in the store and
/// brings the engine's index up to date in the same call. `engine` may be `None` to only
/// write the store.
pub struct Editor<'a> {
    pub store: &'a mut Store,
    pub engine: Option<&'a mut Engine>,
}

impl Editor<'_> {
    /// Rebuilds the whole index and the overrides from the store.
    ///
    /// # Errors
    /// `Error::Sqlite` on a query failure.
    pub fn reload(&mut self) -> Result<(), Error> {
        let Some(engine) = self.engine.as_deref_mut() else {
            return Ok(());
        };
        let (cat, ov) = self
            .store
            .transaction(|c| Ok((load_catalog(c)?, load_overrides(c)?)))?;
        let keep: HashSet<i64> = cat.iter().map(|s| s.id).collect();
        engine.retain(|id| keep.contains(&id));
        engine.upsert(&cat);
        engine.set_overrides(ov);
        Ok(())
    }

    fn reload_overrides(&mut self) -> Result<(), Error> {
        if let Some(engine) = self.engine.as_deref_mut() {
            engine.set_overrides(load_overrides(self.store.conn())?);
        }
        Ok(())
    }

    /// Re-reads one series (with its titles) into the index, leaving the rest alone.
    fn refresh_series(&mut self, id: i64) -> Result<(), Error> {
        let Some(engine) = self.engine.as_deref_mut() else {
            return Ok(());
        };
        let cat = load_catalog(self.store.conn())?;
        match cat.iter().find(|s| s.id == id) {
            Some(s) => engine.upsert(std::slice::from_ref(s)),
            None => engine.remove(&[id]),
        }
        Ok(())
    }

    /// Adds a user title to a series. User titles beat every other kind.
    ///
    /// # Errors
    /// `Error::Invalid` for text without letters or digits, an unknown series, or a text
    /// that is already another kind of title of the series; `Error::Sqlite` on failure.
    pub fn add_alias(&mut self, series_id: i64, text: &str) -> Result<(), Error> {
        let text = text.trim();
        if normalize(text, Level::Lookup).is_empty() {
            return Err(Error::Invalid(format!(
                "alias {text:?} has no letters or digits to match on"
            )));
        }
        self.store.transaction(|c| {
            require_series(c, series_id)?;
            let kind: Option<String> = c
                .query_row(
                    "SELECT kind FROM series_titles WHERE series_id = ?1 AND title = ?2",
                    params![series_id, text],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(kind) = kind.filter(|k| k != "user") {
                return Err(Error::Invalid(format!(
                    "{text:?} is already a {kind} title of series {series_id}"
                )));
            }
            c.execute(
                "INSERT INTO series_titles (series_id, title, kind, normalized, provider)
                 VALUES (?1, ?2, 'user', ?3, '')
                 ON CONFLICT(series_id, title) DO UPDATE SET kind = excluded.kind,
                     normalized = excluded.normalized, provider = excluded.provider",
                params![series_id, text, normalize(text, Level::Full)],
            )?;
            Ok(())
        })?;
        self.refresh_series(series_id)
    }

    /// Deletes a user title; other kinds of title are never touched.
    ///
    /// # Errors
    /// `Error::NotFound` when the series has no such user title; `Error::Sqlite` on failure.
    pub fn remove_alias(&mut self, series_id: i64, text: &str) -> Result<(), Error> {
        let text = text.trim();
        self.store.transaction(|c| {
            deleted(c.execute(
                "DELETE FROM series_titles WHERE series_id = ?1 AND title = ?2 AND kind = 'user'",
                params![series_id, text],
            )?)
        })?;
        self.refresh_series(series_id)
    }

    /// Pins releases to a series: `key` is a hex info hash or the start of a release title.
    ///
    /// # Errors
    /// `Error::Invalid` for a bad key or an unknown series; `Error::Sqlite` on failure.
    pub fn add_pin(
        &mut self,
        kind: PinKind,
        key: &str,
        series_id: i64,
        now: i64,
    ) -> Result<(), Error> {
        let key = pin_key(kind, key)?;
        self.store.transaction(|c| {
            require_series(c, series_id)?;
            c.execute(
                "INSERT INTO pins (kind, key, series_id, created_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(kind, key) DO UPDATE SET series_id = excluded.series_id",
                params![pin_kind_name(kind), key, series_id, now],
            )?;
            Ok(())
        })?;
        self.reload_overrides()
    }

    /// Deletes a pin.
    ///
    /// # Errors
    /// `Error::Invalid` for a bad key; `Error::NotFound` when there is no such pin;
    /// `Error::Sqlite` on failure.
    pub fn remove_pin(&mut self, kind: PinKind, key: &str) -> Result<(), Error> {
        let key = pin_key(kind, key)?;
        self.store.transaction(|c| {
            deleted(c.execute(
                "DELETE FROM pins WHERE kind = ?1 AND key = ?2",
                params![pin_kind_name(kind), key],
            )?)
        })?;
        self.reload_overrides()
    }

    /// Adds an ignore pattern; `series_id` 0 makes it global.
    ///
    /// # Errors
    /// `Error::Invalid` for a bad pattern or an unknown series; `Error::Sqlite` on failure.
    pub fn add_ignore(&mut self, series_id: i64, pattern: &str) -> Result<(), Error> {
        validate_pattern(pattern).map_err(Error::Invalid)?;
        self.store.transaction(|c| {
            if series_id != 0 {
                require_series(c, series_id)?;
            }
            c.execute(
                "INSERT OR IGNORE INTO ignore_patterns (series_id, pattern) VALUES (?1, ?2)",
                params![series_id, pattern],
            )?;
            Ok(())
        })?;
        self.reload_overrides()
    }

    /// Deletes an ignore pattern.
    ///
    /// # Errors
    /// `Error::NotFound` when there is no such pattern; `Error::Sqlite` on failure.
    pub fn remove_ignore(&mut self, series_id: i64, pattern: &str) -> Result<(), Error> {
        self.store.transaction(|c| {
            deleted(c.execute(
                "DELETE FROM ignore_patterns WHERE series_id = ?1 AND pattern = ?2",
                params![series_id, pattern],
            )?)
        })?;
        self.reload_overrides()
    }

    /// Adds an extra search query for a series. It does not affect identification.
    ///
    /// # Errors
    /// `Error::Invalid` for an empty query or an unknown series; `Error::Sqlite` on failure.
    pub fn add_query(&mut self, series_id: i64, query: &str) -> Result<(), Error> {
        let query = query.trim();
        if query.is_empty() {
            return Err(Error::Invalid("empty query".to_owned()));
        }
        self.store.transaction(|c| {
            require_series(c, series_id)?;
            c.execute(
                "INSERT OR IGNORE INTO series_queries (series_id, query) VALUES (?1, ?2)",
                params![series_id, query],
            )?;
            Ok(())
        })
    }

    /// Deletes an extra search query.
    ///
    /// # Errors
    /// `Error::NotFound` when there is no such query; `Error::Sqlite` on failure.
    pub fn remove_query(&mut self, series_id: i64, query: &str) -> Result<(), Error> {
        let query = query.trim();
        self.store.transaction(|c| {
            deleted(c.execute(
                "DELETE FROM series_queries WHERE series_id = ?1 AND query = ?2",
                params![series_id, query],
            )?)
        })
    }
}
