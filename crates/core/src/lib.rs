//! Pure logic ported from mimamori: release parser, recognition, anime-relations, rules and
//! ranking, wanted episodes, folder layout. No IO and no async
//! (`docs/decisions/2026-12-13-7-workspace-runtime.md`).
pub mod anilist;
pub mod diskguard;
pub mod engine;
pub mod finder;
pub mod gates;
pub mod idmap;
pub mod layout;
pub mod ledger;
pub mod library;
pub mod metadata;
pub mod planner;
pub mod recognition;
pub mod relations;
pub mod release;
pub mod rules;
pub mod season;
pub mod upgrade;
pub mod wanted;
pub mod watch;
