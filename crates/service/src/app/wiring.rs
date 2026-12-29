//! What a service thread owns: sources, `AniList`, the orchestrator's deps (step 10).

use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use mimamori_core::gates;
use mimamori_core::relations;
use mimamori_core::rules::Preferences;
use rusqlite::Connection;

use crate::anilist::{self, Now};
use crate::anilist_service::AniListService;
use crate::app_settings::{AppSettings, SourceKind};
use crate::diskguard;
use crate::engine::TorrentEngine;
use crate::follow;
use crate::listsync::{self, List, Mapping, Syncer};
use crate::login;
use crate::manual::ManualService;
use crate::orchestrator::{Deps, ScheduleSource};
use crate::paths::Dirs;
use crate::planner;
use crate::source::{ConnStore, Source, nyaa, subsplease};
use crate::store::{self, Store};

/// Why a wiring could not be built.
#[derive(Debug)]
pub enum Error {
    Store(store::Error),
    Source(String),
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Store(e) => write!(f, "wiring: {e}"),
            Error::Source(e) => write!(f, "wiring: {e}"),
            Error::Io(e) => write!(f, "wiring: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Store(e)
    }
}

/// The system clock since the Unix epoch.
#[must_use]
pub fn system_now() -> Now {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
    })
}

/// A source's own connection to the database: `Store` is not `Sync` and the source's cache
/// is called from its runtime.
fn conn_store(dirs: &Dirs) -> Result<Arc<ConnStore>, Error> {
    Ok(Arc::new(ConnStore::new(Store::open(&dirs.db())?)))
}

/// The services of one thread, built from the settings, the secrets file and the folders.
pub struct Wiring {
    nyaa: Option<nyaa::Service>,
    subsplease: Option<subsplease::Service>,
    list: Option<AniListService>,
    /// `AniList` without a token, for browsing while logged out.
    anonymous: Option<AniListService>,
    first: Option<SourceKind>,
    relations: Arc<relations::Table>,
}

impl Wiring {
    /// Builds the services; sends no request. `offline` builds no source and no list.
    ///
    /// # Errors
    /// A store, client or io failure; the relations table failing to parse.
    pub fn build(c: &Connection, dirs: &Dirs, offline: bool) -> Result<Wiring, Error> {
        let relations =
            relations::Table::embedded().map_err(|e| Error::Source(format!("relations: {e}")))?;
        let mut w = Wiring {
            nyaa: None,
            subsplease: None,
            list: None,
            anonymous: None,
            first: None,
            relations: Arc::new(relations),
        };
        if offline {
            return Ok(w);
        }
        let client = nyaa::Client::new(nyaa::Options {
            store: Some(conn_store(dirs)?),
            ..nyaa::Options::production()
        })
        .map_err(|e| Error::Source(e.to_string()))?;
        w.nyaa = Some(nyaa::Service::new(client).map_err(Error::Io)?);
        let settings = AppSettings::read(c);
        w.first = settings.sources.first().copied();
        for kind in &settings.sources {
            match kind {
                // Built below: the search by hand needs it whatever the settings say.
                SourceKind::Nyaa => {}
                SourceKind::SubsPlease => {
                    let client = subsplease::Client::new(subsplease::Options {
                        resolution: settings.resolution.trim_end_matches('p').to_owned(),
                        store: Some(conn_store(dirs)?),
                        ..subsplease::Options::production()
                    })
                    .map_err(|e| Error::Source(e.to_string()))?;
                    w.subsplease = Some(subsplease::Service::new(client).map_err(Error::Io)?);
                }
            }
        }
        let service = |token| {
            AniListService::new(anilist::Client::new(anilist::Options::production(token)))
                .map_err(Error::Io)
        };
        match login::load(c, &dirs.config)? {
            Some((token, _)) => w.list = Some(service(Some(token))?),
            None => w.anonymous = Some(service(None)?),
        }
        Ok(w)
    }

    /// The source of the planned and manual searches: the first enabled one.
    #[must_use]
    pub fn source(&self) -> Option<&dyn Source> {
        match self.first? {
            SourceKind::Nyaa => self.nyaa.as_ref().map(|s| s as &dyn Source),
            SourceKind::SubsPlease => self.subsplease.as_ref().map(|s| s as &dyn Source),
        }
    }

    /// nyaa.si for the search by hand (#199), also when it is off as an automatic source.
    #[must_use]
    pub fn nyaa(&self) -> Option<&dyn Source> {
        self.nyaa.as_ref().map(|s| s as &dyn Source)
    }

    /// The sources with an airing feed: `SubsPlease` alone.
    #[must_use]
    pub fn airing(&self) -> Vec<&dyn Source> {
        self.subsplease.iter().map(|s| s as &dyn Source).collect()
    }

    #[must_use]
    pub fn schedule(&self) -> Option<&dyn ScheduleSource> {
        self.subsplease.as_ref().map(|s| s as &dyn ScheduleSource)
    }

    #[must_use]
    pub fn list(&self) -> Option<&AniListService> {
        self.list.as_ref()
    }

    /// `AniList` for search and seasons, which need no account; `None` offline.
    #[must_use]
    pub fn browse(&self) -> Option<&AniListService> {
        self.list.as_ref().or(self.anonymous.as_ref())
    }

    #[must_use]
    pub fn manual(&self) -> ManualService<'_> {
        ManualService {
            source: self.source(),
            relations: Some(Arc::clone(&self.relations)),
            preferences: Preferences::default(),
            options: planner::Options::default(),
        }
    }

    /// Lends the list syncer and the follow service (`None` without a list).
    pub fn with_follow<R>(
        &self,
        f: impl FnOnce(Option<&Syncer<'_>>, Option<&follow::Service<'_>>) -> R,
    ) -> R {
        let Some(svc) = self.list.as_ref() else {
            return f(None, None);
        };
        let statuses = listsync::STATUSES.iter().map(|s| (*s).to_owned()).collect();
        let syncer = Syncer::new(
            Some(List {
                service: svc,
                statuses,
            }),
            None,
            Mapping::default(),
        );
        let follow = follow::Service {
            lists: Some(&syncer),
            base: gates::Config::default(),
        };
        f(Some(&syncer), Some(&follow))
    }

    /// Lends the orchestrator's deps. The store's rules and gates decide after the seed.
    pub fn with_deps<R>(&self, engine: &dyn TorrentEngine, f: impl FnOnce(Deps<'_>) -> R) -> R {
        self.with_follow(|list, follow| {
            f(Deps {
                engine,
                source: self.source(),
                airing: self.airing(),
                schedule: self.schedule(),
                list,
                follow,
                hooks: None,
                relations: Some(Arc::clone(&self.relations)),
                preferences: Preferences::default(),
                gates: gates::Config::default(),
                planner: planner::Options::default(),
                free: Arc::new(diskguard::free_space),
                now: system_now(),
            })
        })
    }
}
