//! The disk guard over the store (#109): the threshold and the last state live in settings,
//! the watched folders are the library roots.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::Value;

use crate::store;
use mimamori_core::diskguard as rules;
pub use mimamori_core::diskguard::{Dir, Status};

pub const SETTING_MIN_FREE: &str = "disk.min_free";
pub const DEFAULT_MIN_FREE: u64 = 5 << 30;
pub const SETTING_LOW: &str = "disk_space.low";

/// Reads the free bytes of a folder.
pub type Free = Arc<dyn Fn(&Path) -> std::io::Result<u64> + Send + Sync>;

/// # Errors
/// The system's error when the folder cannot be measured.
pub fn free_space(path: &Path) -> std::io::Result<u64> {
    fs4::available_space(path)
}

pub struct Guard {
    pub min: u64,
    pub dirs: Vec<PathBuf>,
    pub free: Free,
}

/// A change of state the owner is told about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crossing {
    pub low: bool,
    pub title: String,
    pub message: String,
}

impl Guard {
    /// Reads `disk.min_free` and the library roots; measures nothing.
    ///
    /// # Errors
    /// `Error::Json` for a threshold that is not an integer, `Error::Invalid` for a negative
    /// one, `Error::Sqlite` on query failure.
    pub fn load(c: &Connection, free: Free) -> Result<Guard, store::Error> {
        let min = match store::get_setting(c, SETTING_MIN_FREE)? {
            None | Some(Value::Null) => DEFAULT_MIN_FREE,
            Some(v) => u64::try_from(serde_json::from_value::<i64>(v)?).map_err(|_| {
                store::Error::Invalid("disk.min_free: must be 0 (off) or more".to_owned())
            })?,
        };
        let mut dirs: Vec<PathBuf> = Vec::new();
        for r in store::list_library_roots(c)? {
            let p = PathBuf::from(r.path);
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
        Ok(Guard { min, dirs, free })
    }

    /// Free space of every folder, whether or not the guard is on.
    #[must_use]
    pub fn measure(&self) -> Status {
        let dirs = self
            .dirs
            .iter()
            .map(|p| Dir {
                path: p.display().to_string(),
                free: (self.free)(p).map_err(|e| e.to_string()),
            })
            .collect();
        rules::measure(self.min, dirs)
    }

    /// The guard's state; the zero `Status` when it is off.
    #[must_use]
    pub fn status(&self, c: &Connection) -> Status {
        if self.min == 0 {
            return Status::default();
        }
        let m = self.measure();
        let stored = !m.low
            && m.unreadable()
            && matches!(
                store::get_setting(c, SETTING_LOW),
                Ok(Some(Value::Bool(true)))
            );
        rules::status(self.min, m.dirs, stored)
    }

    /// The state, and the crossing since the last observation (remembered in the store).
    ///
    /// # Errors
    /// `Error::Json` when the stored state is not a boolean; a store error otherwise.
    pub fn observe(
        &self,
        c: &Connection,
        now: i64,
    ) -> Result<(Status, Option<Crossing>), store::Error> {
        let st = self.status(c);
        if self.min == 0 || !st.measured() {
            return Ok((st, None));
        }
        let was = match store::get_setting(c, SETTING_LOW)? {
            None | Some(Value::Null) => false,
            Some(v) => serde_json::from_value::<bool>(v)?,
        };
        let Some(low) = rules::crossing(&st, was) else {
            return Ok((st, None));
        };
        store::set_setting(c, SETTING_LOW, &Value::Bool(low), now)?;
        let crossing = if low {
            Crossing {
                low,
                title: "Low disk space: new downloads paused".to_owned(),
                message: st.reason() + ". Downloads resume when space recovers.",
            }
        } else {
            Crossing {
                low,
                title: "Disk space recovered: downloads resume".to_owned(),
                message: format!(
                    "All watched folders have at least {} free again.",
                    rules::human(st.min)
                ),
            }
        };
        Ok((st, Some(crossing)))
    }
}
