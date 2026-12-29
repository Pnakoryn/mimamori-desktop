//! Anime recognition, ported from mimamori (`internal/recognition`).
//!
//! [`normalize`] reduces a title to a canonical form so that spelling variants ("Season 2",
//! "2nd Season", "II", "S2") compare equal; the similarity functions score how close two
//! normalised titles are. The [`Engine`] indexes a catalog of [`Series`] by those forms and
//! identifies a release name against it: the series, its episodes in that series' own
//! numbering (anime-relations applied), a confidence and the [`Method`].

mod catalog;
mod engine;
mod fuzzy;
mod gomath;
mod hint;
mod identify;
mod ids;
mod lookup;
mod merge;
mod normalize;
mod overrides;
mod resolve;
mod settle;
#[cfg(test)]
mod testutil;
mod walk;

pub use catalog::{Series, Title, TitleKind};
pub use engine::{DEFAULT_THRESHOLD, Engine, Options};
pub use fuzzy::{jaro_winkler, levenshtein_similarity, overlap_score, similarity};
pub use hint::Layout;
pub use identify::{Candidate, Match, Method};
pub use ids::untracked;
pub use merge::{merge_catalog_names, merge_names};
pub use normalize::{Level, normalize, trigram_similarity, trigrams};
pub use overrides::{
    Ignore, Overrides, Pin, PinKind, normalize_info_hash, normalize_prefix, validate_pattern,
};
pub use settle::FolderContents;
