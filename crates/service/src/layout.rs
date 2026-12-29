//! The show mapping over the store: `derive` and `franchise`, ported from mimamori v0.1.0
//! `internal/layout/mapping.go`. The pure rules are in `mimamori_core::layout`.

use std::collections::{HashMap, HashSet};

use mimamori_core::layout::{
    SOURCE_AUTO, SOURCE_MANUAL, Series, ShowMapping, Signals, cmp_year, display_title, is_main,
    map_franchise, same_mapping, sanitize_name, strip_markers,
};
use rusqlite::Connection;

use crate::store::{self, AniListMedia, Error, Relation};

/// A catalog series or a cached `AniList` entry on a PREQUEL chain.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Node {
    Series(i64),
    Media(i64),
}

/// The best root candidate of a franchise so far.
struct Cand {
    node: Node,
    id: i64,
    year: Option<i64>,
    title: String,
}

struct Franchises {
    all: Vec<Series>,
    root: HashMap<i64, i64>,
    outside: HashSet<i64>,
    /// Per representative: the sanitized title of the root found outside the catalog.
    roots: HashMap<i64, String>,
}

fn find(parent: &mut HashMap<i64, i64>, mut x: i64) -> i64 {
    while parent[&x] != x {
        let gp = parent[&parent[&x]];
        parent.insert(x, gp);
        x = gp;
    }
    x
}

struct Graph<'a> {
    by_id: HashMap<i64, &'a Series>,
    media: HashMap<i64, &'a AniListMedia>,
    prequels_of: HashMap<i64, Vec<&'a Relation>>,
    ext: HashMap<(&'a str, &'a str), i64>,
    has_ids: HashSet<i64>,
    best: HashMap<i64, Cand>,
    visited: HashMap<i64, HashSet<Node>>,
}

impl Graph<'_> {
    /// The catalog series a relation names: through `external_ids`, else (`AniList` only) a
    /// series keyed by that id that has no external ids.
    fn target(&self, namespace: &str, related_id: &str) -> Option<i64> {
        if let Some(&sid) = self.ext.get(&(namespace, related_id)) {
            return Some(sid);
        }
        if namespace == "anilist"
            && let Ok(n) = related_id.parse::<i64>()
        {
            return (self.by_id.contains_key(&n) && !self.has_ids.contains(&n)).then_some(n);
        }
        None
    }

    fn next(&self, namespace: &str, related_id: &str) -> Option<Node> {
        if let Some(sid) = self.target(namespace, related_id) {
            return Some(Node::Series(sid));
        }
        if namespace == "anilist"
            && let Ok(n) = related_id.parse::<i64>()
            && self.media.contains_key(&n)
        {
            return Some(Node::Media(n));
        }
        None
    }

    fn walk(&mut self, rep: i64, n: Node) {
        if !self.visited.entry(rep).or_default().insert(n) {
            return;
        }
        let (cand, preds) = match n {
            Node::Series(id) => {
                let Some(&s) = self.by_id.get(&id) else {
                    return;
                };
                let preds: Vec<Node> = self
                    .prequels_of
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .filter_map(|r| self.next(&r.namespace, &r.related_id))
                    .collect();
                let cand = Cand {
                    node: n,
                    id: if is_main(&s.format) { s.id } else { 0 },
                    year: s.season_year,
                    title: display_title(s.id, &s.title_romaji, &s.title_english, &s.title_native),
                };
                (cand, preds)
            }
            Node::Media(id) => {
                let m = self.media[&id];
                let preds: Vec<Node> = m
                    .prequels
                    .iter()
                    .filter_map(|p| self.next("anilist", &p.to_string()))
                    .collect();
                let cand = Cand {
                    node: n,
                    id: if is_main(&m.format) { m.anilist_id } else { 0 },
                    year: m.season_year,
                    title: display_title(
                        m.anilist_id,
                        &m.title_romaji,
                        &m.title_english,
                        &m.title_native,
                    ),
                };
                (cand, preds)
            }
        };
        if cand.id != 0 {
            // a TV, TV_SHORT or ONA entry
            let better = self
                .best
                .get(&rep)
                .is_none_or(|b| cmp_year(cand.year, b.year).then(cand.id.cmp(&b.id)).is_lt());
            if better {
                self.best.insert(rep, cand);
            }
        }
        for p in preds {
            self.walk(rep, p);
        }
    }
}

/// The catalog and, per series id, its franchise: a representative series id of its
/// connected component over SEQUEL/PREQUEL relations.
fn franchises(c: &Connection) -> Result<Franchises, Error> {
    let all = store::list_series(c)?;
    let rels = store::list_all_relations(c)?;
    let ids = store::list_external_ids(c)?;
    let cache = store::list_anilist_media(c)?;

    let mut g = Graph {
        by_id: all.iter().map(|s| (s.id, s)).collect(),
        media: cache.iter().map(|m| (m.anilist_id, m)).collect(),
        prequels_of: HashMap::new(),
        ext: ids
            .iter()
            .map(|x| ((x.namespace.as_str(), x.id.as_str()), x.series_id))
            .collect(),
        has_ids: ids.iter().map(|x| x.series_id).collect(),
        best: HashMap::new(),
        visited: HashMap::new(),
    };
    for rel in &rels {
        if rel.relation_type == "PREQUEL" {
            g.prequels_of.entry(rel.series_id).or_default().push(rel);
        }
    }

    let mut outside = HashSet::new();
    let mut parent: HashMap<i64, i64> = all.iter().map(|s| (s.id, s.id)).collect();
    for rel in &rels {
        if rel.relation_type != "SEQUEL" && rel.relation_type != "PREQUEL" {
            continue;
        }
        if !g.by_id.contains_key(&rel.series_id) {
            continue;
        }
        if let Some(to) = g.target(&rel.namespace, &rel.related_id) {
            let (a, b) = (find(&mut parent, rel.series_id), find(&mut parent, to));
            parent.insert(a, b);
        } else {
            outside.insert(rel.series_id);
        }
    }
    let root: HashMap<i64, i64> = all
        .iter()
        .map(|s| (s.id, find(&mut parent, s.id)))
        .collect();

    for s in &all {
        g.walk(root[&s.id], Node::Series(s.id));
    }
    let mut roots = HashMap::new();
    for (&rep, b) in &g.best {
        if let Node::Series(sid) = b.node
            && root.get(&sid) == Some(&rep)
        {
            continue; // in this franchise's catalog part: the catalog rules apply
        }
        let mut title = b.title.clone();
        if let Node::Series(sid) = b.node
            && g.prequels_of.contains_key(&sid)
        {
            // another component's series: name it like the catalog rules would
            title = strip_markers(&title);
        }
        roots.insert(rep, sanitize_name(&title));
    }
    Ok(Franchises {
        all,
        root,
        outside,
        roots,
    })
}

/// The most common parsed season >= 2 of the present files of each series.
fn load_signals(c: &Connection) -> Result<Signals, Error> {
    let mut sig = Signals::default();
    for r in store::list_all_relations(c)? {
        if r.relation_type == "PREQUEL" {
            sig.has_prequel.insert(r.series_id);
        }
    }
    let mut counts: HashMap<i64, HashMap<i64, usize>> = HashMap::new();
    for (series_id, json) in store::list_present_file_parsed(c)? {
        let season = serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| match v.get("season") {
                None | Some(serde_json::Value::Null) => Some(0),
                Some(s) => s.as_i64(),
            });
        if let Some(season) = season.filter(|&s| s >= 2) {
            *counts
                .entry(series_id)
                .or_default()
                .entry(season)
                .or_default() += 1;
        }
    }
    for (id, c) in counts {
        let (mut best, mut best_n) = (0, 0);
        for (season, n) in c {
            if n > best_n || (n == best_n && season < best) {
                (best, best_n) = (season, n);
            }
        }
        sig.file_season.insert(id, best);
    }
    Ok(sig)
}

/// Fills the show mapping of every series that is not mapped by hand and returns the number
/// of series written. A franchise is a connected component of the catalog over
/// SEQUEL/PREQUEL relations; the rules are `mimamori_core::layout::map_franchise`'s. It runs
/// in one transaction.
///
/// # Errors
/// `Error::Sqlite` on a read or write failure; nothing is written then.
pub fn derive(c: &Connection) -> Result<usize, Error> {
    let tx = c.unchecked_transaction()?;
    let f = franchises(&tx)?;
    let mut groups: HashMap<i64, Vec<Series>> = HashMap::new();
    for s in &f.all {
        groups.entry(f.root[&s.id]).or_default().push(s.clone());
    }
    let sig = load_signals(&tx)?;
    let mut want: HashMap<i64, ShowMapping> = HashMap::new();
    for (rep, members) in &groups {
        let root_title = f.roots.get(rep).map_or("", String::as_str);
        want.extend(map_franchise(members, &f.outside, &sig, root_title));
    }
    let mut changed = 0;
    for s in &f.all {
        if s.show.source == SOURCE_MANUAL {
            continue;
        }
        let Some(mut m) = want.remove(&s.id).filter(|m| !m.title.is_empty()) else {
            // no mapping any more (MUSIC, unknown format, empty title): drop a stale derived one
            if s.show.source == SOURCE_AUTO && store::clear_show_mapping_auto(&tx, s.id)? {
                changed += 1;
            }
            continue;
        };
        SOURCE_AUTO.clone_into(&mut m.source);
        if same_mapping(&s.show, &m) {
            continue;
        }
        if store::set_show_mapping_auto(&tx, s.id, &m)? {
            changed += 1;
        }
    }
    tx.commit()?;
    Ok(changed)
}

/// The ids of the catalog series in the franchise of `series_id` (itself included), seasons
/// first: by season (specials first, series without a season last), then id.
///
/// # Errors
/// `Error::NotFound` for an unknown series; `Error::Sqlite` on a read failure.
pub fn franchise(c: &Connection, series_id: i64) -> Result<Vec<i64>, Error> {
    let f = franchises(c)?;
    let root_id = *f.root.get(&series_id).ok_or(Error::NotFound)?;
    let mut out: Vec<(i64, i64)> = f
        .all
        .iter()
        .filter(|s| f.root[&s.id] == root_id)
        .map(|s| (s.show.season.unwrap_or(1000), s.id))
        .collect();
    out.sort_unstable();
    Ok(out.into_iter().map(|(_, id)| id).collect())
}
