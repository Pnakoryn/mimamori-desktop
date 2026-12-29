//! The app's per-OS folders (`docs/decisions/2026-12-13-7-storage.md`).

use std::path::{Path, PathBuf};

use directories::{ProjectDirs, UserDirs};

/// The folders the app keeps its files in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

impl Dirs {
    /// The OS's folders for the app; `None` when there is no home folder.
    #[must_use]
    pub fn from_os() -> Option<Dirs> {
        let p = ProjectDirs::from("moe", "mimamori", "mimamori-desktop")?;
        Some(Dirs {
            config: p.config_dir().to_path_buf(),
            data: p.data_dir().to_path_buf(),
            cache: p.cache_dir().to_path_buf(),
        })
    }

    /// The folders under one root (tests).
    #[must_use]
    pub fn under(root: &Path) -> Dirs {
        Dirs {
            config: root.join("config"),
            data: root.join("data"),
            cache: root.join("cache"),
        }
    }

    /// The database file.
    #[must_use]
    pub fn db(&self) -> PathBuf {
        self.data.join("mimamori.db")
    }

    /// The daily database copies.
    #[must_use]
    pub fn backups(&self) -> PathBuf {
        self.data.join("backups")
    }

    /// The torrent engine's session folder.
    #[must_use]
    pub fn torrents(&self) -> PathBuf {
        self.data.join("torrents")
    }

    /// The cover image cache.
    #[must_use]
    pub fn covers(&self) -> PathBuf {
        self.cache.join("covers")
    }

    /// Create all six folders.
    ///
    /// # Errors
    /// The first `create_dir_all` failure.
    pub fn create_all(&self) -> std::io::Result<()> {
        for p in [
            &self.config,
            &self.data,
            &self.cache,
            &self.backups(),
            &self.torrents(),
            &self.covers(),
        ] {
            std::fs::create_dir_all(p)?;
        }
        Ok(())
    }
}

/// The default library folder: `<Videos>/Anime`.
#[must_use]
pub fn default_library() -> Option<PathBuf> {
    let u = UserDirs::new()?;
    Some(
        u.video_dir()
            .map_or_else(|| u.home_dir().join("Videos"), Path::to_path_buf)
            .join("Anime"),
    )
}
