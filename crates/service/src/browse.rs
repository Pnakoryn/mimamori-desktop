//! Search and studios, cached.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mimamori_core::metadata::Media;
use rusqlite::{Connection, OptionalExtension};

use crate::covers;
use crate::store::{Error, cache_get, cache_set};

/// How long a search is kept: ten minutes.
pub const SEARCH_TTL: i64 = 600;
/// How long a studio name is kept: 30 days.
pub const STUDIO_TTL: i64 = 30 * 86_400;

pub type Searcher<'a> = dyn FnMut(&str) -> Result<Vec<Media>, String> + 'a;
pub type StudioLookup<'a> = dyn FnMut(&[i64]) -> Result<BTreeMap<i64, String>, String> + 'a;

/// One search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub anilist_id: i64,
    pub romaji: String,
    pub english: String,
    pub native: String,
    pub format: String,
    pub episodes: i64,
    pub year: i64,
    /// The main studio; empty when unknown.
    pub studio: String,
    pub cover_url: String,
    /// The downloaded cover, when there is one.
    pub cover: Option<PathBuf>,
    /// The list status of a series already in the list.
    pub list_status: Option<String>,
}

/// The `kv_cache` key of a search.
#[must_use]
pub fn search_key(query: &str) -> String {
    format!("search:{}", query.trim().to_lowercase())
}

/// The `kv_cache` key of a studio name.
#[must_use]
pub fn studio_key(id: i64) -> String {
    format!("studio:{id}")
}

fn title(m: &Media, kind: &str) -> String {
    m.titles
        .iter()
        .find(|t| t.kind == kind)
        .map_or_else(String::new, |t| t.text.clone())
}

/// The hits of `query` (`AniList`'s search, kept ten minutes) with studio, cover and list status.
///
/// # Errors
/// A failed search (nothing cached) or a store failure.
pub fn search(
    c: &Connection,
    covers: &Path,
    searcher: &mut Searcher<'_>,
    lookup: &mut StudioLookup<'_>,
    query: &str,
    now: i64,
) -> Result<Vec<SearchHit>, Error> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let key = search_key(q);
    let cached =
        cache_get(c, &key, now)?.and_then(|raw| serde_json::from_slice::<Vec<Media>>(&raw).ok());
    let found = if let Some(m) = cached {
        m
    } else {
        let m = searcher(q).map_err(|e| Error::Other(format!("AniList search: {e}")))?;
        cache_set(c, &key, &serde_json::to_vec(&m)?, Some(now + SEARCH_TTL))?;
        m
    };
    let items: Vec<(i64, &Media)> = found
        .iter()
        .filter_map(|m| m.id.id.parse::<i64>().ok().map(|id| (id, m)))
        .collect();
    let ids: Vec<i64> = items.iter().map(|(id, _)| *id).collect();
    let names = studios(c, lookup, &ids, now)?;
    let dir = covers::anilist_dir(covers);
    let mut hits = Vec::with_capacity(items.len());
    for (id, m) in items {
        let list_status = c
            .query_row("SELECT list_status FROM series WHERE id = ?1", [id], |r| {
                r.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten()
            .filter(|s| !s.is_empty());
        hits.push(SearchHit {
            anilist_id: id,
            romaji: title(m, "romaji"),
            english: title(m, "english"),
            native: title(m, "native"),
            format: m.format.clone(),
            episodes: m.episodes,
            year: m.year,
            studio: names.get(&id).cloned().unwrap_or_default(),
            cover_url: m.cover.clone(),
            cover: covers::file_of(&dir, id).map(|f| dir.join(f)),
            list_status,
        });
    }
    Ok(hits)
}

/// The main studio of each of `ids` that has one: from the cache, else one `lookup` call. A
/// failed lookup leaves those ids out and caches nothing.
///
/// # Errors
/// A store failure.
pub fn studios(
    c: &Connection,
    lookup: &mut StudioLookup<'_>,
    ids: &[i64],
    now: i64,
) -> Result<BTreeMap<i64, String>, Error> {
    let mut out = BTreeMap::new();
    let mut missing = Vec::new();
    for &id in ids {
        match cache_get(c, &studio_key(id), now)? {
            Some(v) => {
                out.insert(id, String::from_utf8_lossy(&v).into_owned());
            }
            None => {
                if !missing.contains(&id) {
                    missing.push(id);
                }
            }
        }
    }
    if !missing.is_empty()
        && let Ok(found) = lookup(&missing)
    {
        for id in missing {
            let name = found.get(&id).cloned().unwrap_or_default();
            cache_set(c, &studio_key(id), name.as_bytes(), Some(now + STUDIO_TTL))?;
            out.insert(id, name);
        }
    }
    out.retain(|_, v| !v.is_empty());
    Ok(out)
}

/// The cached main studio of `id`, when there is one (no network).
///
/// # Errors
/// A store failure.
pub fn cached_studio(c: &Connection, id: i64, now: i64) -> Result<Option<String>, Error> {
    Ok(cache_get(c, &studio_key(id), now)?
        .map(|v| String::from_utf8_lossy(&v).into_owned())
        .filter(|s| !s.is_empty()))
}
