//! What the owner changes between scans, ported from mimamori v0.1.0 `library/folder.go`
//! (`MapFolder`, `EnsureFolder`) onto the desktop schema: a series' own folder is the
//! `library_folders` row with `own = 1`, and a new folder goes to the download root
//! (`docs/decisions/2026-12-17-51-library-roots.md`).

use std::fs;
use std::path::{Component, Path, PathBuf};

use mimamori_core::library::LibraryFolder;
use mimamori_core::library::names::{folder_name, sanitize_folder};
use rusqlite::{Connection, params};

use crate::store::{
    Error, LibraryRoot, Store, download_root, list_library_folders, list_library_roots,
    list_library_series, set_own_folder, upsert_library_folder,
};

/// `path` below `root`, lexically cleaned, slash-separated; `None` for the root itself or a
/// path that escapes it.
fn clean_below(path: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for c in path.components() {
        match c {
            Component::Normal(p) => parts.push(p.to_str()?.to_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The root and the root-relative path `dir` names: an absolute path inside a root, or a
/// path relative to the download root.
fn resolve(c: &Connection, dir: &str) -> Result<Option<(i64, String)>, Error> {
    let p = Path::new(dir);
    if p.is_absolute() || dir.starts_with('/') {
        let mut roots = list_library_roots(c)?;
        roots.sort_by_key(|r| std::cmp::Reverse(r.path.len()));
        for r in roots {
            if let Ok(rest) = p.strip_prefix(&r.path) {
                return Ok(clean_below(rest).map(|rel| (r.id, rel)));
            }
        }
        return Ok(None);
    }
    Ok(download_root(c)?.and_then(|r| clean_below(p).map(|rel| (r.id, rel))))
}

fn abs_path(root: &LibraryRoot, rel: &str) -> PathBuf {
    rel.split('/')
        .fold(PathBuf::from(&root.path), |p, s| p.join(s))
}

/// Ports `MapFolder`: locks a library folder to a series by hand, the manual mapping that
/// beats any auto-match, and makes it the series' own folder. `dir` is absolute (inside a
/// root) or relative to the download root; it does not have to exist yet. An empty `dir`
/// takes the own folder from the series: its row stays, unless it was never scanned.
///
/// # Errors
/// `Error::Other` with Go's text when `dir` is inside no root; `Error::Sqlite` on a store
/// failure.
pub fn map_folder(st: &mut Store, series_id: i64, dir: &str) -> Result<(), Error> {
    if dir.is_empty() {
        return st.transaction(|c| {
            c.execute(
                "DELETE FROM library_folders WHERE series_id = ?1 AND own = 1 AND scanned_at = 0",
                [series_id],
            )?;
            c.execute(
                "UPDATE library_folders SET own = 0 WHERE series_id = ?1 AND own = 1",
                [series_id],
            )?;
            Ok(())
        });
    }
    let Some((root_id, rel)) = resolve(st.conn(), dir)? else {
        return Err(Error::Other(format!(
            "library: {dir:?} is not inside the library root"
        )));
    };
    st.transaction(|c| {
        let old = list_library_folders(c)?
            .into_iter()
            .find(|f| f.root_id == root_id && f.path == rel);
        // A scanned folder row takes the mapping now, so "needs attention" about the
        // folder's files clears without waiting for the next scan.
        if let Some(mut f) = old {
            (f.series_id, f.confidence, f.method) = (Some(series_id), 1.0, "manual".to_owned());
            (f.suggestion, f.candidates) = (None, Vec::new());
            upsert_library_folder(c, &f)?;
        }
        if !set_own_folder(c, series_id, root_id, &rel)? {
            c.execute(
                "INSERT INTO library_folders (root_id, path, series_id, confidence, method,
                        scanned_at, own)
                 VALUES (?1, ?2, ?3, 1, 'manual', 0, 1)",
                params![root_id, rel, series_id],
            )?;
        }
        Ok(())
    })
}

/// Ports `EnsureFolder`: the absolute path of the series' library folder, created when
/// needed. A series without one gets a folder named by `template` in the download root,
/// recorded as its own; if that name is taken by a folder of another series, ` [<id>]` is
/// appended. Only the dispatcher calls this, right before it adds a download.
///
/// # Errors
/// `Error::NotFound` for an unknown series; `Error::Other` when there is no root or the
/// folder cannot be created; `Error::Sqlite` on a store failure.
pub fn ensure_folder(
    st: &mut Store,
    template: &str,
    series_id: i64,
    now: i64,
) -> Result<PathBuf, Error> {
    let series = list_library_series(st.conn())?
        .into_iter()
        .find(|s| s.id == series_id)
        .ok_or(Error::NotFound)?;
    let folders = list_library_folders(st.conn())?;
    let own = folders
        .iter()
        .find(|f| f.own && f.series_id == Some(series_id))
        .map(|f| (f.root_id, f.path.clone()));
    let (root_id, rel, new) = if let Some((root_id, rel)) = own {
        (root_id, rel, false)
    } else {
        let root = download_root(st.conn())?
            .ok_or_else(|| Error::Other("library: ensure folder: no library root".to_owned()))?;
        let mut rel = folder_name(
            template,
            [
                &series.title_romaji,
                &series.title_english,
                &series.title_native,
            ],
            series.season_year,
            series_id,
        );
        let taken = |rel: &str| {
            folders.iter().any(|f| {
                f.root_id == root.id
                    && f.path.eq_ignore_ascii_case(rel)
                    && f.series_id.is_some_and(|id| id != series_id)
            })
        };
        if taken(&rel) {
            rel = sanitize_folder(&format!("{rel} [{series_id}]"));
        }
        (root.id, rel, true)
    };
    let root = list_library_roots(st.conn())?
        .into_iter()
        .find(|r| r.id == root_id)
        .ok_or_else(|| Error::Other(format!("library: ensure folder: root {root_id} is gone")))?;
    let abs = abs_path(&root, &rel);
    make_dir(&abs).map_err(|e| Error::Other(format!("library: ensure folder: {e}")))?;
    if new {
        st.transaction(|c| {
            upsert_library_folder(
                c,
                &LibraryFolder {
                    root_id,
                    path: rel.clone(),
                    series_id: Some(series_id),
                    confidence: 1.0,
                    method: "created".to_owned(),
                    suggestion: None,
                    candidates: Vec::new(),
                    notes: String::new(),
                    scanned_at: now,
                    own: true,
                },
            )?;
            set_own_folder(c, series_id, root_id, &rel)?;
            Ok(())
        })?;
    }
    Ok(abs)
}

/// Series folders are group-writable for the download client (Go: mode 0o775).
fn make_dir(p: &Path) -> std::io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o775);
    b.create(p)
}
