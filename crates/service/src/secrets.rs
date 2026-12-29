//! The secrets file: one user-only JSON object of string values in the app's config folder
//! (`docs/decisions/2026-12-13-6-secrets-file.md`, `docs/decisions/2026-12-17-68-desktop-login.md`).
//!
//! The values never appear in an error message, a log line or a `Debug` output.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The file's name inside the folder the caller passes.
pub const FILE: &str = "secrets.json";

type Map = BTreeMap<String, String>;

/// The secret `name`; `None` when the folder, the file or the name is missing.
///
/// On Unix a file readable by others is first set to mode 0600.
///
/// # Errors
/// An IO error, or `InvalidData` when the file is not a JSON object of strings.
pub fn get(dir: &Path, name: &str) -> io::Result<Option<String>> {
    let path = dir.join(FILE);
    #[cfg(unix)]
    tighten(&path)?;
    Ok(read(&path)?.and_then(|mut m| m.remove(name)))
}

/// Store `value` as the secret `name`, creating the folder (mode 0700 on Unix) when missing.
///
/// # Errors
/// An IO error, or `InvalidData` when the current file is not a JSON object of strings (it is
/// left as it is).
pub fn set(dir: &Path, name: &str, value: &str) -> io::Result<()> {
    let path = dir.join(FILE);
    let mut m = read(&path)?.unwrap_or_default();
    m.insert(name.to_owned(), value.to_owned());
    create_dir(dir)?;
    write(dir, &path, &m)
}

/// Remove the secret `name`; `true` when it was there.
///
/// # Errors
/// An IO error, or `InvalidData` when the current file is not a JSON object of strings.
pub fn clear(dir: &Path, name: &str) -> io::Result<bool> {
    let path = dir.join(FILE);
    let Some(mut m) = read(&path)? else {
        return Ok(false);
    };
    if m.remove(name).is_none() {
        return Ok(false);
    }
    write(dir, &path, &m)?;
    Ok(true)
}

fn read(path: &Path) -> io::Result<Option<Map>> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // serde_json's message can quote a value; keep only the position.
    serde_json::from_slice(&raw).map(Some).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: not a JSON object of strings (line {}, column {})",
                path.display(),
                e.line(),
                e.column()
            ),
        )
    })
}

#[cfg(unix)]
fn tighten(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(meta) if meta.permissions().mode() & 0o077 != 0 => {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn create_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// Write `m` to a 0600 temporary file next to `path`, then rename it over `path`.
fn write(dir: &Path, path: &Path, m: &Map) -> io::Result<()> {
    let tmp: PathBuf = dir.join(format!(".{FILE}.tmp-{}", std::process::id()));
    let body = serde_json::to_vec_pretty(m).map_err(io::Error::other)?;
    // A leftover from a crashed write may have another mode; start afresh.
    let _ = fs::remove_file(&tmp);
    let result = write_new(&tmp, &body).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_new(tmp: &Path, body: &[u8]) -> io::Result<()> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(tmp)?;
    f.write_all(body)?;
    f.sync_all()
}
