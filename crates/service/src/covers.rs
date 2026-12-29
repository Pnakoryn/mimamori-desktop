//! Cover images (#68, step 7), ported from mimamori v0.1.0 `internal/covers`. Fetching fails
//! closed: only https URLs on the `AniList` image host, only image types, at most 2 MiB. The
//! HTTP getter is injected. Go's `Small` is not ported: the UI scales covers itself.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, params};

use crate::store;

/// The one host covers may come from.
pub const HOST: &str = "s4.anilist.co";
/// The largest cover kept.
pub const MAX_BYTES: u64 = 2 << 20;

/// A covers failure.
#[derive(Debug)]
pub enum Error {
    Store(store::Error),
    Io(std::io::Error),
    Unsafe,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Store(e) => e.fmt(f),
            Error::Io(e) => e.fmt(f),
            Error::Unsafe => f.write_str("covers: unsafe file name"),
        }
    }
}

impl std::error::Error for Error {}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Store(e)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Store(e.into())
    }
}

/// One GET's answer. The production getter never follows redirects and gives up after 15 s.
pub struct Reply {
    pub status: u16,
    pub content_type: String,
    pub body: Box<dyn Read + Send>,
}

pub type Get<'a> = dyn Fn(&str) -> Result<Reply, String> + Sync + 'a;
pub type Allow<'a> = dyn Fn(&str) -> bool + Sync + 'a;

/// What a fetch did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FetchResult {
    pub fetched: usize,
    pub failed: usize,
    pub skipped: usize,
}

/// Whether `raw` may be fetched: https (any case), exactly the `AniList` image host, no
/// userinfo, no port, no control bytes and valid escapes in the path (as Go's `url.Parse`).
#[must_use]
pub fn allowed_url(raw: &str) -> bool {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let Some((scheme, rest)) = raw.split_once(':') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let Some(rest) = rest.strip_prefix("//") else {
        return false;
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    if &rest[..end] != HOST {
        return false;
    }
    let path = &rest[end..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    let b = path.as_bytes();
    b.iter().enumerate().all(|(i, &c)| {
        c != b'%'
            || (b.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
    })
}

/// The extension for an image Content-Type, `None` for anything else (Go's `mime.ParseMediaType`).
fn ext_for(content_type: &str) -> Option<&'static str> {
    let (mt, params) = content_type
        .split_once(';')
        .map_or((content_type, None), |(m, p)| (m, Some(p)));
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c))
    };
    let mt = mt.trim().to_ascii_lowercase();
    let (t, s) = mt.split_once('/')?;
    if !token(t) || !token(s) {
        return None;
    }
    if let Some(p) = params {
        // A parameter must be `key=value`; a malformed one is an error in Go.
        for part in p.split(';') {
            let part = part.trim();
            if !part.is_empty() && !part.contains('=') {
                return None;
            }
        }
    }
    match mt.as_str() {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

/// Whether a stored cover file name is a plain file name.
#[must_use]
pub fn safe_name(file: &str) -> bool {
    !file.is_empty() && !file.contains("..") && !file.contains(['/', '\\'])
}

/// Where the covers of season entries live, apart from the series covers.
#[must_use]
pub fn anilist_dir(covers: &Path) -> PathBuf {
    covers.join("anilist")
}

fn mkdir(dir: &Path, mode: u32) -> Result<(), Error> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, mode);
    #[cfg(not(unix))]
    let _ = mode;
    b.create(dir)
        .map_err(|e| Error::Store(store::Error::Other(format!("covers: {e}"))))
}

/// Go's `os.Remove`: a file, else an empty folder.
fn os_remove(p: &Path) {
    if fs::remove_file(p).is_err() {
        let _ = fs::remove_dir(p);
    }
}

/// Downloads one cover into `dir` as `<id>.<ext>` and removes the other `<id>.*`.
fn fetch_one(get: &Get<'_>, dir: &Path, id: i64, raw: &str) -> Result<String, String> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let reply = get(raw)?;
    if reply.status != 200 {
        return Err(format!("status {}", reply.status));
    }
    let ext = ext_for(&reply.content_type).ok_or_else(|| {
        format!(
            "content type {:?} is not an allowed image",
            reply.content_type
        )
    })?;
    let tmp = dir.join(format!(
        ".cover-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let res = (|| -> std::io::Result<Option<()>> {
        let mut f = fs::File::create(&tmp)?;
        let mut buf = Vec::new();
        reply.body.take(MAX_BYTES + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_BYTES {
            return Ok(None);
        }
        f.write_all(&buf)?;
        drop(f);
        #[cfg(unix)]
        fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
        Ok(Some(()))
    })();
    let name = format!("{id}.{ext}");
    let res = match res {
        Ok(Some(())) => fs::rename(&tmp, dir.join(&name)).map_err(|e| e.to_string()),
        Ok(None) => Err("larger than 2 MiB".to_owned()),
        Err(e) => Err(e.to_string()),
    };
    let _ = fs::remove_file(&tmp);
    res?;
    let prefix = format!("{id}.");
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if n.starts_with(&prefix) && n != name {
                os_remove(&e.path());
            }
        }
    }
    Ok(name)
}

/// Downloads the cover of every series that has a cover URL and no file yet into `dir`.
/// A failure does not stop the others.
///
/// # Errors
/// The series cannot be read, or `dir` cannot be made.
pub fn fetch(
    c: &Connection,
    get: &Get<'_>,
    dir: &Path,
    allow: &Allow<'_>,
) -> Result<FetchResult, Error> {
    let mut res = FetchResult::default();
    let series: Vec<(i64, String)> = c
        .prepare(
            "SELECT id, cover_url FROM series
             WHERE COALESCE(cover_url, '') <> '' AND COALESCE(cover_file, '') = '' ORDER BY id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut made = false;
    for (id, url) in series {
        if !allow(&url) {
            res.skipped += 1;
            continue;
        }
        if !made {
            mkdir(dir, 0o755)?;
            made = true;
        }
        let done = fetch_one(get, dir, id, &url).and_then(|file| {
            match c.execute(
                "UPDATE series SET cover_file = ?1 WHERE id = ?2 AND cover_url = ?3",
                params![file, id, url],
            ) {
                Ok(n) if n > 0 => Ok(()),
                Ok(_) => Err("not found".to_owned()),
                Err(e) => Err(e.to_string()),
            }
        });
        if done.is_ok() {
            res.fetched += 1;
        } else {
            res.failed += 1;
        }
    }
    Ok(res)
}

/// Downloads the cover of every `AniList` id in `want` (id to URL) that has a URL and no file in
/// `dir` yet, one by one.
///
/// # Errors
/// `dir` cannot be made.
pub fn fetch_anilist(
    get: &Get<'_>,
    dir: &Path,
    want: &BTreeMap<i64, String>,
    allow: &Allow<'_>,
) -> Result<FetchResult, Error> {
    let mut res = FetchResult::default();
    let mut made = false;
    for (&id, raw) in want {
        if raw.is_empty() || file_of(dir, id).is_some() {
            continue;
        }
        if !allow(raw) {
            res.skipped += 1;
            continue;
        }
        if !made {
            mkdir(dir, 0o750)?;
            made = true;
        }
        if fetch_one(get, dir, id, raw).is_ok() {
            res.fetched += 1;
        } else {
            res.failed += 1;
        }
    }
    Ok(res)
}

/// The stored file name of an `AniList` id's cover in `dir`.
#[must_use]
pub fn file_of(dir: &Path, id: i64) -> Option<String> {
    ["jpg", "png", "webp", "gif"]
        .iter()
        .map(|ext| format!("{id}.{ext}"))
        .find(|name| fs::metadata(dir.join(name)).is_ok())
}

/// Deletes the files in `dir` (and their small versions) last modified more than
/// `max_age_secs` before `now` (Unix seconds); how many covers it removed. A missing `dir` is 0.
///
/// # Errors
/// `dir` cannot be read.
pub fn prune_anilist(dir: &Path, max_age_secs: i64, now: i64) -> Result<usize, Error> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(Error::Io(e)),
    };
    let mut n = 0;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type().is_ok_and(|t| t.is_dir())
            || name.starts_with('.')
            || name.ends_with(".small.jpg")
        {
            continue;
        }
        let Ok(mtime) = e.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        let mtime_ns = match mtime.duration_since(UNIX_EPOCH) {
            Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
            Err(e) => -i128::try_from(e.duration().as_nanos()).unwrap_or(i128::MAX),
        };
        if i128::from(now) * 1_000_000_000 - mtime_ns <= i128::from(max_age_secs) * 1_000_000_000 {
            continue;
        }
        remove(dir, &name);
        n += 1;
    }
    Ok(n)
}

/// Deletes the cover file of a series and its small version; a missing file or an unsafe name
/// is ignored.
pub fn remove(dir: &Path, file: &str) {
    if file.is_empty() || !safe_name(file) {
        return;
    }
    os_remove(&dir.join(file));
    let stem = file.rfind('.').map_or(file, |i| &file[..i]);
    os_remove(&dir.join(format!("{stem}.small.jpg")));
}
