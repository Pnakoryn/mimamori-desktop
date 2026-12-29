//! Translation between `AniList` IDs and series IDs (mimamori `ids.go`).
//!
//! anime-relations names entries by `AniList` ID; the catalog by internal series ID. The
//! engine translates between them with the series' `AniList` IDs ([`Series::anilist_id`]).
//! A series without one is taken to be keyed by its `AniList` ID (hand-built catalogs in
//! tests are).

use super::engine::Engine;
use crate::relations::Hop;

/// Where the IDs of untracked related entries outside `AniList` start: below every
/// negative `AniList` ID.
pub(super) const UNTRACKED_BASE: i64 = -(1 << 50);

/// The catalog ID that stands for an `AniList` entry the catalog does not have, for relations
/// ([`Series::sequels`](super::Series::sequels), ...) and anime-relations redirects that
/// point outside it: `-id`, never a series ID (those are positive).
#[must_use]
pub fn untracked(anilist_id: u32) -> i64 {
    -i64::from(anilist_id)
}

/// A redirection into an entry in catalog IDs ([`Hop`] with the source as a series ID).
pub(super) struct SeriesHop {
    pub(super) src_id: i64,
    pub(super) src_title: String,
    pub(super) episode: u32,
}

/// A float episode number as the integer anime-relations takes; saturates.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn ep_u32(f: f64) -> u32 {
    f as u32
}

impl Engine {
    /// The `AniList` ID anime-relations knows series `id` by, 0 when it has none.
    pub(super) fn rel_id(&self, id: i64) -> u32 {
        match self.series.get(&id) {
            None if id < 0 && id > UNTRACKED_BASE => u32::try_from(-id).unwrap_or(0), // an untracked AniList entry
            None => 0,
            Some(en) => en
                .anilist_id
                .unwrap_or_else(|| u32::try_from(id).unwrap_or(0)),
        }
    }

    /// The catalog ID of an `AniList` entry: the series mapped to it, else (for catalogs keyed
    /// by `AniList` ID) the series with that ID, else [`untracked`].
    pub(super) fn series_of(&self, anilist_id: u32) -> i64 {
        if let Some(&sid) = self.ext.get(&anilist_id) {
            return sid;
        }
        if let Some(en) = self.series.get(&i64::from(anilist_id))
            && en.anilist_id.is_none()
        {
            return i64::from(anilist_id);
        }
        untracked(anilist_id)
    }

    /// `Table::redirect` in catalog IDs.
    pub(super) fn rel_redirect(&self, id: i64, episode: u32) -> Option<(i64, u32)> {
        let rel = self.relations.as_ref()?;
        let al = self.rel_id(id);
        if al == 0 {
            return None;
        }
        let (d, ep) = rel.redirect(al, episode)?;
        Some((self.series_of(d), ep))
    }

    /// `Table::sources_into` in catalog IDs.
    pub(super) fn rel_into(&self, id: i64, episode: u32) -> Vec<SeriesHop> {
        let Some(rel) = self.relations.as_ref() else {
            return Vec::new();
        };
        let al = self.rel_id(id);
        if al == 0 {
            return Vec::new();
        }
        rel.sources_into(al, episode)
            .into_iter()
            .map(
                |Hop {
                     src_id,
                     src_title,
                     episode,
                 }| SeriesHop {
                    src_id: self.series_of(src_id),
                    src_title,
                    episode,
                },
            )
            .collect()
    }
}

#[cfg(test)]
#[allow(
    clippy::float_cmp, // episode numbers are compared exactly
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use crate::recognition::testutil::{corpus_engine, fixture_catalog, id_corpus, table};
    use crate::recognition::{Engine, Match, Options, Series, Title, TitleKind};
    use std::collections::HashSet;

    /// Moves every series of the fixture catalog away from its `AniList` ID, as series that
    /// came from another list first have internal IDs of their own.
    const RENUMBER_OFFSET: i64 = 5_000_000_000;

    /// The catalog with internal series IDs (`AniList` ID + offset), the `AniList` IDs kept
    /// apart, and relations by series ID ([`untracked`] outside it), the way the service
    /// builds it from the store.
    fn renumbered(catalog: &[Series]) -> Vec<Series> {
        let tracked: HashSet<i64> = catalog.iter().map(|s| s.id).collect();
        let map_ids = |ids: &[i64]| -> Vec<i64> {
            ids.iter()
                .map(|&id| {
                    if tracked.contains(&id) {
                        id + RENUMBER_OFFSET
                    } else {
                        untracked(u32::try_from(id).expect("AniList ID"))
                    }
                })
                .collect()
        };
        catalog
            .iter()
            .map(|s| {
                let mut s = s.clone();
                s.anilist_id = Some(u32::try_from(s.id).expect("AniList ID"));
                s.id += RENUMBER_OFFSET;
                s.sequels = map_ids(&s.sequels);
                s.prequels = map_ids(&s.prequels);
                s.parents = map_ids(&s.parents);
                s
            })
            .collect()
    }

    /// What must not change when only the series IDs do.
    fn summary(m: &Match, back: &dyn Fn(i64) -> i64) -> String {
        let eps = m
            .episodes
            .map_or_else(|| "-".to_owned(), |e| format!("{}-{}", e.first, e.last));
        let tied: Vec<i64> = m.tied.iter().map(|&id| back(id)).collect();
        format!(
            "series {} identified {} conf {:.4} method {} eps {eps} redirected {} ignored {} tied {tied:?}",
            back(m.series_id),
            m.identified,
            m.confidence,
            m.method,
            m.redirected,
            m.ignored
        )
    }

    /// Runs the golden corpus against the same catalog with internal series IDs that differ
    /// from the `AniList` IDs: every identification, episode number and anime-relations
    /// redirect must come out the same. (The folder half of mimamori's test needs
    /// `IdentifyIn`, which comes with the folder hints.)
    #[test]
    fn corpus_with_internal_ids() {
        let (catalog, _) = fixture_catalog();
        let cases = id_corpus();
        let base = corpus_engine(&catalog);
        let moved = corpus_engine(&renumbered(&catalog));
        let back = |id: i64| match id {
            id if id > RENUMBER_OFFSET => id - RENUMBER_OFFSET,
            id if id < 0 && id > UNTRACKED_BASE => -id, // an untracked AniList entry, as the AniList-keyed engine names it
            id => id,
        };
        let (mut diff, mut redirected) = (0, 0);
        for c in &cases {
            let bm = base.identify_name(&c.name);
            if bm.redirected {
                redirected += 1;
            }
            let want = summary(&bm, &|id| id);
            let got = summary(&moved.identify_name(&c.name), &back);
            if got != want {
                diff += 1;
                if diff <= 20 {
                    eprintln!("{}\n  AniList IDs:  {want}\n  internal IDs: {got}", c.name);
                }
            }
        }
        assert_eq!(diff, 0, "{diff} of {} cases differ", cases.len());
        assert!(
            redirected >= 10,
            "only {redirected} cases go through anime-relations: the comparison proves little"
        );
    }

    /// A series the mapping has no `AniList` ID for is not redirected, and nothing else is
    /// redirected onto it by number. ("No `AniList` ID" is `Some(0)`: a series known only by
    /// another service's ID has no model here yet.)
    #[test]
    fn redirect_without_anilist_id() {
        let tv = |id, anilist_id, title: &str| Series {
            id,
            anilist_id,
            format: "TV".into(),
            episodes: 12,
            titles: vec![Title {
                text: title.into(),
                kind: TitleKind::Main,
            }],
            ..Series::default()
        };
        // Moves episodes past 12 of AniList 7 to AniList 99.
        let tab = table("- 1|1|7:13-? -> 1|1|99:1-?\n");
        let e = Engine::new(
            Options {
                relations: Some(tab),
                ..Options::default()
            },
            &[tv(7, Some(0), "Mal Only"), tv(8, Some(7), "Other Show")],
        );
        assert_eq!(
            e.rel_redirect(7, 13),
            None,
            "series without an AniList ID was redirected"
        );
        // Series 8 is AniList 7: the rule for AniList 7 applies to it, and its target
        // (AniList 99, untracked) is not mistaken for series 99.
        assert_eq!(e.rel_redirect(8, 13), Some((untracked(99), 1)));
        assert_eq!(e.series_of(7), 8);
    }

    #[test]
    fn untracked_ids_are_negative_anilist_ids() {
        assert_eq!(untracked(170_068), -170_068);
    }
}
