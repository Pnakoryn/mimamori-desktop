//! Everything with IO: storage, list services, release sources, the torrent engine, player
//! adapters and the tracker, the scheduler, settings and secrets
//! (`docs/decisions/2026-12-13-7-workspace-runtime.md`).

pub mod anilist;
pub mod anilist_service;
pub mod app;
pub mod app_settings;
pub mod approval;
pub mod backup;
pub mod browse;
pub mod client;
pub mod covers;
pub mod diskguard;
pub mod dispatch;
pub mod engine;
pub mod follow;
pub mod franchise;
pub mod http;
pub mod idmap;
pub mod layout;
pub mod ledger;
pub mod library;
pub mod listsync;
pub mod login;
pub mod manual;
pub mod orchestrator;
pub mod paths;
pub mod planner;
pub mod player;
pub mod recognition;
pub mod rules;
pub mod season;
pub mod secrets;
pub mod source;
pub mod store;
pub mod torrents;
pub mod update;
pub mod views;
pub mod wanted;
