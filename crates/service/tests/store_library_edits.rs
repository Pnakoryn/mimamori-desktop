//! Port step 6 (#51), folder and override edits: `map_folder`, `ensure_folder`,
//! `set_file_override`, `delete_file_override`, `set_show_mapping` and `derive` between
//! scans replay the cases of `testdata/go-oracle/store_library.json` that use them (without
//! the removal guard and hard links: `store_library_guard.rs`). Below them, the library
//! roots: which root a new or mapped folder goes to (`docs/decisions/2026-12-17-51-library-roots.md`).

mod common;
#[path = "common/library_edit_ops.rs"]
mod library_edit_ops;
#[path = "common/library_ops.rs"]
mod library_ops;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use common::library::tags;
use mimamori_core::library::FileOverride;
use mimamori_service::library;
use mimamori_service::store::{Error, Store, delete_file_override, set_file_override, set_setting};
use serde_json::{Value, json};

#[test]
fn edits_match_go() {
    let select = |case: &Value| {
        tags(case).is_empty()
            && case["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .any(|s| library_edit_ops::EDITS.contains(&s["op"].as_str().unwrap_or("")))
    };
    library_ops::replay_cases(&select, 95, &library_edit_ops::run_edit);
}

// ---- several roots ----

static N: AtomicU64 = AtomicU64::new(0);

/// Two library roots `a` (id 1) and `b` (id 2) in a new scratch folder, and the series
/// 7 "Show" and 8 "Other".
struct Roots {
    dir: PathBuf,
    st: Store,
}

impl Roots {
    fn new() -> Roots {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mimamori-roots-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a")).expect("a");
        fs::create_dir_all(dir.join("b")).expect("b");
        let st = Store::open_in_memory().expect("open");
        st.conn()
            .execute(
                "INSERT INTO library_roots (id, path, added_at) VALUES (1, ?1, 0), (2, ?2, 0)",
                [
                    dir.join("a").to_str().expect("utf-8"),
                    dir.join("b").to_str().expect("utf-8"),
                ],
            )
            .expect("roots");
        st.conn()
            .execute_batch(
                "INSERT INTO series (id, title_romaji, updated_at) VALUES (7, 'Show', 0), (8, 'Other', 0);",
            )
            .expect("series");
        Roots { dir, st }
    }

    fn root(&self, id: i64) -> PathBuf {
        self.dir.join(if id == 1 { "a" } else { "b" })
    }

    /// The library folder rows: (root id, path, series, own, method).
    fn folders(&self) -> Vec<(i64, String, Option<i64>, i64, String)> {
        let mut q = self
            .st
            .conn()
            .prepare(
                "SELECT root_id, path, series_id, own, method FROM library_folders
                 ORDER BY root_id, path",
            )
            .expect("prepare");
        q.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
    }
}

impl Drop for Roots {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn row(
    root: i64,
    path: &str,
    series: i64,
    own: i64,
    method: &str,
) -> (i64, String, Option<i64>, i64, String) {
    (root, path.to_owned(), Some(series), own, method.to_owned())
}

#[test]
fn ensure_folder_uses_the_lowest_root_by_default() {
    let mut r = Roots::new();
    let abs = library::ensure_folder(&mut r.st, "{title_romaji}", 7, 50).expect("ensure");
    assert_eq!(abs, r.root(1).join("Show"));
    assert!(abs.is_dir(), "the folder is created");
    assert_eq!(r.folders(), vec![row(1, "Show", 7, 1, "created")]);
    let at: i64 =
        r.st.conn()
            .query_row("SELECT scanned_at FROM library_folders", [], |x| x.get(0))
            .expect("scanned_at");
    assert_eq!(at, 50, "the row is stamped with `now`");
}

#[test]
fn ensure_folder_uses_the_download_root_setting() {
    let mut r = Roots::new();
    set_setting(r.st.conn(), "library.download_root", &json!(2), 0).expect("setting");
    let abs = library::ensure_folder(&mut r.st, "{title_romaji}", 8, 50).expect("ensure");
    assert_eq!(abs, r.root(2).join("Other"));
    assert_eq!(r.folders(), vec![row(2, "Other", 8, 1, "created")]);
    // A series that has its own folder keeps it, whatever the setting says.
    set_setting(r.st.conn(), "library.download_root", &json!(1), 0).expect("setting");
    let again = library::ensure_folder(&mut r.st, "{title_romaji}", 8, 60).expect("again");
    assert_eq!(again, r.root(2).join("Other"));
    assert_eq!(r.folders().len(), 1);
}

#[test]
fn a_download_root_that_is_gone_falls_back_to_the_lowest() {
    let mut r = Roots::new();
    set_setting(r.st.conn(), "library.download_root", &json!(9), 0).expect("setting");
    let abs = library::ensure_folder(&mut r.st, "{title_romaji}", 7, 50).expect("ensure");
    assert_eq!(abs, r.root(1).join("Show"));
}

#[test]
fn ensure_folder_of_an_unknown_series_is_not_found() {
    let mut r = Roots::new();
    let err = library::ensure_folder(&mut r.st, "{title_romaji}", 99, 50).expect_err("unknown");
    assert!(matches!(err, Error::NotFound), "{err}");
    assert_eq!(r.folders(), vec![]);
}

#[test]
fn map_folder_takes_the_root_of_an_absolute_path() {
    let mut r = Roots::new();
    library::ensure_folder(&mut r.st, "{title_romaji}", 7, 50).expect("ensure");
    let dir = r.root(2).join("Show S2");
    library::map_folder(&mut r.st, 7, dir.to_str().expect("utf-8")).expect("map");
    // The mapped folder is the series' own now; the created one stays, no longer its own.
    assert_eq!(
        r.folders(),
        vec![
            row(1, "Show", 7, 0, "created"),
            row(2, "Show S2", 7, 1, "manual")
        ]
    );
}

#[test]
fn map_folder_of_a_relative_path_uses_the_download_root() {
    let mut r = Roots::new();
    set_setting(r.st.conn(), "library.download_root", &json!(2), 0).expect("setting");
    library::map_folder(&mut r.st, 7, "Shows/Show").expect("map");
    assert_eq!(r.folders(), vec![row(2, "Shows/Show", 7, 1, "manual")]);
}

#[test]
fn map_folder_outside_every_root_is_refused() {
    let mut r = Roots::new();
    let outside = r.dir.join("c").join("Show");
    let dir = outside.to_str().expect("utf-8");
    let err = library::map_folder(&mut r.st, 7, dir).expect_err("outside");
    assert_eq!(
        err.to_string(),
        format!("library: {dir:?} is not inside the library root")
    );
    let err = library::map_folder(&mut r.st, 7, "../Show").expect_err("escapes");
    assert_eq!(
        err.to_string(),
        r#"library: "../Show" is not inside the library root"#
    );
    assert_eq!(r.folders(), vec![]);
}

#[test]
fn clearing_a_mapping_never_scanned_deletes_its_row() {
    let mut r = Roots::new();
    library::map_folder(&mut r.st, 7, "Show").expect("map");
    assert_eq!(r.folders(), vec![row(1, "Show", 7, 1, "manual")]);
    library::map_folder(&mut r.st, 7, "").expect("clear");
    assert!(r.folders().is_empty(), "{:?}", r.folders());
}

#[test]
fn file_overrides_are_kept_per_root() {
    let r = Roots::new();
    let o = |root_id: i64| FileOverride {
        root_id,
        path: "x.mkv".to_owned(),
        kind: "extra".to_owned(),
        series_id: 0,
        ep_from: 0.0,
        ep_to: 0.0,
        created_at: 5,
    };
    set_file_override(r.st.conn(), &o(1)).expect("root 1");
    set_file_override(r.st.conn(), &o(2)).expect("root 2");
    delete_file_override(r.st.conn(), 1, "x.mkv").expect("delete");
    let left: Vec<(i64, String)> =
        r.st.conn()
            .prepare("SELECT root_id, path FROM file_overrides")
            .expect("prepare")
            .query_map([], |x| Ok((x.get(0)?, x.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
    assert_eq!(left, vec![(2, "x.mkv".to_owned())]);
}
