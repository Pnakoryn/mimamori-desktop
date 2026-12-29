//! The daily copy of the database.

use std::fmt;
use std::path::{Path, PathBuf};

use mimamori_core::rules::utc_date;
use rusqlite::Connection;

use crate::store;

/// How many daily copies are kept.
pub const KEEP: usize = 7;
pub const PREFIX: &str = "mimamori-";
pub const SUFFIX: &str = ".db";

#[derive(Debug)]
pub enum Error {
    Store(store::Error),
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Store(e) => write!(f, "backup: {e}"),
            Error::Io(e) => write!(f, "backup: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// The copy's file name for the UTC day of `now`.
#[must_use]
pub fn file_name(now: i64) -> String {
    format!("{PREFIX}{}{SUFFIX}", utc_date(now))
}

/// True for exactly `mimamori-DDDD-DD-DD.db`.
fn is_backup_name(name: &str) -> bool {
    let Some(date) = name
        .strip_prefix(PREFIX)
        .and_then(|n| n.strip_suffix(SUFFIX))
    else {
        return false;
    };
    date.len() == 10
        && date.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// Removes all but the newest `keep` backups in `dir`; returns the names removed.
///
/// # Errors
/// A read or remove failure.
pub fn prune(dir: &Path, keep: usize) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if is_backup_name(&name) {
            names.push(name);
        }
    }
    names.sort();
    let drop = names.len().saturating_sub(keep);
    names.truncate(drop);
    for n in &names {
        std::fs::remove_file(dir.join(n))?;
    }
    Ok(names)
}

/// Makes today's copy unless it exists, then prunes. Returns the new file.
///
/// # Errors
/// The folder, the copy or the pruning failed.
pub fn run_if_due(c: &Connection, dir: &Path, now: i64) -> Result<Option<PathBuf>, Error> {
    std::fs::create_dir_all(dir)?;
    let dest = dir.join(file_name(now));
    if dest.exists() {
        return Ok(None);
    }
    let Some(text) = dest.to_str() else {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the backup path is not UTF-8",
        )));
    };
    if let Err(e) = c.execute("VACUUM INTO ?1", [text]) {
        let _ = std::fs::remove_file(&dest);
        return Err(Error::Store(e.into()));
    }
    prune(dir, KEEP)?;
    Ok(Some(dest))
}
