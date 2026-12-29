//! `AniListService`: the blocking `listsync::ListService` and `MediaLookup` over the async
//! `AniList` client (#68). It runs each call on its own current-thread tokio runtime, so list
//! sync stays synchronous like the rest of the store code
//! (`docs/decisions/2026-12-17-68-desktop-list-fields.md`).

use std::collections::BTreeMap;

use mimamori_core::metadata::{ExternalId, Media, SeasonEntry};
use tokio::runtime::{Builder, Runtime};

use crate::anilist::{self, Client, FullEntry, FullUpdate};
use crate::listsync::{
    Account, Edit, Entry, EntryUpdate, ListService, MediaLookup, NotFound, ServiceError,
};

/// The `AniList` account as a blocking list service and media lookup.
///
/// Call its methods from a plain thread, never inside an async runtime: each one runs
/// `Runtime::block_on`, which panics there.
pub struct AniListService {
    client: Client,
    rt: Runtime,
}

impl AniListService {
    /// Wraps `client` with a current-thread runtime.
    ///
    /// # Errors
    /// The runtime cannot be built.
    pub fn new(client: Client) -> std::io::Result<AniListService> {
        let rt = Builder::new_current_thread().enable_all().build()?;
        Ok(AniListService { client, rt })
    }
}

/// A client error for list sync: not found becomes `listsync::NotFound`, with the same text.
fn service_error(e: anilist::Error) -> ServiceError {
    if e.is_not_found() {
        Box::new(NotFound(e.to_string()))
    } else {
        Box::new(e)
    }
}

fn to_entry(f: FullEntry) -> Entry {
    Entry {
        id: f.entry.id,
        ids: f.entry.ids,
        status: f.entry.status,
        progress: f.entry.progress,
        score: f.score,
        repeat_count: f.repeat,
        started_at: f.started_at,
        completed_at: f.completed_at,
        notes: f.notes,
        updated_at: f.updated_at,
        media: f.entry.media,
    }
}

impl AniListService {
    fn save(&self, id: &ExternalId, u: &FullUpdate) -> Result<Entry, ServiceError> {
        self.rt
            .block_on(self.client.save_full(id, u))
            .map(to_entry)
            .map_err(service_error)
    }
}

/// Each method blocks: call it from a plain thread, never inside an async runtime.
impl ListService for AniListService {
    fn can_write(&self) -> bool {
        true
    }

    fn viewer(&self) -> Result<Account, ServiceError> {
        let u = self
            .rt
            .block_on(self.client.viewer())
            .map_err(service_error)?;
        Ok(Account {
            id: u.id.to_string(),
            name: u.name,
            score_format: u.score_format,
        })
    }

    fn list(&self, statuses: &[&str]) -> Result<Vec<Entry>, ServiceError> {
        let statuses: Vec<String> = statuses.iter().map(|s| (*s).to_owned()).collect();
        let got = self
            .rt
            .block_on(self.client.list_full(&statuses))
            .map_err(service_error)?;
        Ok(got.into_iter().map(to_entry).collect())
    }

    fn save_entry(&self, id: &ExternalId, update: &EntryUpdate) -> Result<Entry, ServiceError> {
        self.save(
            id,
            &FullUpdate {
                status: Some(update.status.clone()),
                progress: update.progress,
                ..FullUpdate::default()
            },
        )
    }

    fn save_edit(&self, id: &ExternalId, edit: &Edit) -> Result<Entry, ServiceError> {
        self.save(
            id,
            &FullUpdate {
                status: edit.status.clone(),
                progress: edit.progress,
                score: edit.score,
                repeat: edit.repeat_count,
                notes: edit.notes.clone(),
                started_at: edit.started_at.clone(),
                completed_at: edit.completed_at.clone(),
            },
        )
    }

    fn delete_entry(&self, id: &ExternalId) -> Result<(), ServiceError> {
        self.rt
            .block_on(self.client.delete_entry(id))
            .map_err(service_error)
    }
}

/// Blocks: call it from a plain thread, never inside an async runtime.
impl MediaLookup for AniListService {
    fn lookup(&self, ids: &[ExternalId]) -> Result<Vec<Media>, ServiceError> {
        self.rt
            .block_on(self.client.lookup(ids))
            .map_err(service_error)
    }
}

/// The reads behind the Search and Seasons screens. Block: call them from the service worker,
/// never inside an async runtime.
impl AniListService {
    /// # Errors
    /// The error text of a failed request.
    pub fn search(&self, q: &str) -> Result<Vec<Media>, String> {
        self.rt
            .block_on(self.client.search(q))
            .map_err(|e| e.to_string())
    }

    /// # Errors
    /// The error text of a failed request.
    pub fn season(&self, season: &str, year: i64) -> Result<Vec<SeasonEntry>, String> {
        self.rt
            .block_on(self.client.season(season, year))
            .map_err(|e| e.to_string())
    }

    /// # Errors
    /// The error text of a failed request.
    pub fn studios(&self, ids: &[i64]) -> Result<BTreeMap<i64, String>, String> {
        self.rt
            .block_on(self.client.studios(ids))
            .map_err(|e| e.to_string())
    }
}
