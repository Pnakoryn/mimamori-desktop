//! The franchise walk, ported from mimamori v0.1.0 `internal/franchise/franchise.go`
//! `Resolve`: follows PREQUEL edges from the catalog and the cached `AniList` entries, fetching
//! the ids that are neither a catalog series nor cached, and stores the answers.

use std::collections::{BTreeMap, BTreeSet};

use mimamori_core::anilist::Media;
use rusqlite::Connection;

use crate::store::{
    AniListMedia, Error, list_all_relations, list_anilist_media, list_external_ids, list_series,
    upsert_anilist_media,
};

pub const MAX_ROUNDS: usize = 20;
pub const MAX_IDS: usize = 200;

/// Go's fetch: `Ok(media)`, or `Err((media that came back anyway, error text))`.
pub type Fetch<'a> = dyn FnMut(&[i64]) -> Result<Vec<Media>, (Vec<Media>, String)> + 'a;

fn prequels(m: &Media) -> Vec<i64> {
    m.relations
        .iter()
        .flat_map(|r| r.edges.iter().flatten())
        .filter(|e| e.relation_type.as_deref() == Some("PREQUEL") && e.node.id > 0)
        .map(|e| e.node.id)
        .collect()
}

fn row(id: i64, m: Option<&Media>) -> AniListMedia {
    let title = m.and_then(|m| m.title.as_ref());
    let text = |t: Option<&String>| t.cloned().unwrap_or_default();
    AniListMedia {
        anilist_id: id,
        format: m.and_then(|m| m.format.clone()).unwrap_or_default(),
        season_year: m.and_then(|m| m.season_year),
        title_romaji: text(title.and_then(|t| t.romaji.as_ref())),
        title_english: text(title.and_then(|t| t.english.as_ref())),
        title_native: text(title.and_then(|t| t.native.as_ref())),
        prequels: m.map_or_default(prequels),
        fetched_at: 0,
    }
}

/// Walks the PREQUEL edges and stores what it fetched; returns the rows stored, also with the
/// error that stopped the walk (`franchise: fetch: <text>`, or a store error).
pub fn resolve(c: &Connection, now: i64, fetch: &mut Fetch<'_>) -> (usize, Result<(), Error>) {
    let mut fetched = 0;
    let res = walk(c, now, fetch, &mut fetched);
    (fetched, res)
}

fn walk(c: &Connection, now: i64, fetch: &mut Fetch<'_>, fetched: &mut usize) -> Result<(), Error> {
    let mut known: BTreeSet<i64> = list_series(c)?.iter().map(|s| s.id).collect();
    for e in list_external_ids(c)? {
        if e.namespace == "anilist"
            && let Ok(id) = e.id.parse::<i64>()
        {
            known.insert(id);
        }
    }
    let mut edges: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for r in list_all_relations(c)? {
        if r.namespace == "anilist"
            && r.relation_type == "PREQUEL"
            && let Ok(id) = r.related_id.parse::<i64>()
            && id > 0
        {
            edges.entry(r.series_id).or_default().push(id);
        }
    }
    let mut cached: BTreeSet<i64> = BTreeSet::new();
    let mut frontier: Vec<i64> = edges.values().flatten().copied().collect();
    for m in list_anilist_media(c)? {
        cached.insert(m.anilist_id);
        frontier.extend(m.prequels.iter().filter(|p| **p > 0));
    }
    for _ in 0..MAX_ROUNDS {
        let want: BTreeSet<i64> = frontier
            .iter()
            .copied()
            .filter(|id| !known.contains(id) && !cached.contains(id))
            .collect();
        let room = MAX_IDS.saturating_sub(*fetched);
        let ids: Vec<i64> = want.into_iter().take(room).collect();
        if ids.is_empty() {
            return Ok(());
        }
        let (media, failure) = match fetch(&ids) {
            Ok(m) => (m, None),
            Err((m, e)) => (m, Some(e)),
        };
        let by_id: BTreeMap<i64, &Media> = media.iter().map(|m| (m.id, m)).collect();
        let rows: Vec<AniListMedia> = ids
            .iter()
            .filter_map(|id| match by_id.get(id) {
                Some(m) => Some(row(*id, Some(m))),
                None if failure.is_none() => Some(row(*id, None)),
                None => None,
            })
            .collect();
        upsert_anilist_media(c, &rows, now)?;
        *fetched += rows.len();
        if let Some(e) = failure {
            return Err(Error::Other(format!("franchise: fetch: {e}")));
        }
        frontier = rows.iter().flat_map(|r| r.prequels.clone()).collect();
        cached.extend(rows.iter().map(|r| r.anilist_id));
    }
    Ok(())
}
