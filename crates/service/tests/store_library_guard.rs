//! Port step 6 (#51), the removal guard and hard links: the cases of
//! `testdata/go-oracle/store_library.json` tagged `guard` or `links` (held removals,
//! problems, unreadable folders, confirmations, a root that is empty or gone, names of one
//! file) replay with every step. Cases that need an unreadable folder are skipped when the
//! tests run as root, as Go's generator skips them. Below them, scanning several roots
//! (`docs/decisions/2026-12-17-51-library-roots.md`): a root that fails becomes a problem
//! of that root and the others are scanned; the scan fails only when every root fails.

mod common;
#[path = "common/library_edit_ops.rs"]
mod library_edit_ops;
#[path = "common/library_ops.rs"]
mod library_ops;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use common::library::{Replay, StepResult, engine, privileged, tags};
use library_ops::{int, problem};
use mimamori_core::library::FileStatus;
use mimamori_core::recognition::Engine;
use mimamori_service::library::{self, Options, ProblemKind};
use mimamori_service::store::{Store, list_local_files};
use serde_json::{Value, json};

fn run_guard(r: &mut Replay<'_>, step: &Value, now: i64) -> Option<StepResult> {
    if let Some(out) = library_edit_ops::run_edit(r, step, now) {
        return Some(out);
    }
    let out = match step["op"].as_str().expect("op") {
        "confirm_removal" => library::confirm_removal(r.st.conn(), int(step, "series_id"))
            .map(|()| Value::Null)
            .map_err(|e| e.to_string()),
        "load_problems" => library::load_problems(r.st.conn())
            .map(|ps| json!(ps.iter().map(problem).collect::<Vec<_>>()))
            .map_err(|e| e.to_string()),
        _ => return None,
    };
    Some(out)
}

/// A case that makes a folder unreadable: it cannot hold when the tests run as root.
fn needs_unprivileged(case: &Value) -> bool {
    let steps = case["steps"].as_array().map_or(&[][..], Vec::as_slice);
    let tree = case["tree"].as_array().map_or(&[][..], Vec::as_slice);
    steps.iter().any(|s| s["op"] == "chmod") || tree.iter().any(|e| e.get("mode").is_some())
}

#[test]
fn guard_and_links_match_go() {
    let root = privileged();
    let select = |case: &Value| !tags(case).is_empty() && (!root || !needs_unprivileged(case));
    // 92 cases are tagged; 16 of them make a folder unreadable.
    library_ops::replay_cases(&select, if root { 76 } else { 92 }, &run_guard);
}

// ---- several roots ----

static N: AtomicU64 = AtomicU64::new(0);

/// Two roots `a` (id 1) and `b` (id 2) in a new scratch folder; series 7 "Show" has a
/// folder "Show" in each: in `a` one the app created, in `b` its own folder, mapped by
/// hand. Episode 1 is in `a`, 2 in `b`.
struct Lib {
    dir: PathBuf,
    st: Store,
    eng: Engine,
    opts: Options,
}

impl Lib {
    fn new() -> Lib {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mimamori-guard-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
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
                "INSERT INTO series (id, title_romaji, episodes, tracked, updated_at)
                 VALUES (7, 'Show', 12, 1, 0);
                 INSERT INTO library_folders
                     (root_id, path, series_id, confidence, method, scanned_at, own)
                 VALUES (1, 'Show', 7, 1, 'created', 0, 0), (2, 'Show', 7, 1, 'manual', 0, 1);",
            )
            .expect("series");
        let eng = engine(st.conn(), &[]);
        let l = Lib {
            dir,
            st,
            eng,
            opts: Options {
                video_extensions: vec!["mkv".to_owned()],
                ..Options::default()
            },
        };
        l.write("a/Show/Show - 01.mkv");
        l.write("b/Show/Show - 02.mkv");
        l
    }

    fn write(&self, rel: &str) {
        let p = self.dir.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        fs::write(&p, rel).expect("write");
    }

    fn scan(&mut self, now: i64) -> Result<library::Report, String> {
        library::scan(&mut self.st, &mut self.eng, &self.opts, false, now)
            .map_err(|e| e.to_string())
    }

    /// (root id, path, status) of every `local_files` row.
    fn files(&self) -> Vec<(i64, String, FileStatus)> {
        list_local_files(self.st.conn())
            .expect("files")
            .into_iter()
            .map(|f| (f.root_id, f.path, f.status))
            .collect()
    }

    fn root(&self, name: &str) -> String {
        self.dir.join(name).to_str().expect("utf-8").to_owned()
    }
}

impl Drop for Lib {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn present(root: i64, path: &str) -> (i64, String, FileStatus) {
    (root, path.to_owned(), FileStatus::Present)
}

#[test]
fn a_scan_covers_every_root() {
    let mut l = Lib::new();
    let rep = l.scan(100).expect("scan");
    assert!(
        rep.problems.is_empty(),
        "{:?}",
        rep.problems.iter().map(problem).collect::<Vec<_>>()
    );
    assert_eq!(
        l.files(),
        vec![
            present(1, "Show/Show - 01.mkv"),
            present(2, "Show/Show - 02.mkv")
        ]
    );
    let inv = library::load_inventory(l.st.conn()).expect("inventory");
    assert_eq!(inv.get(&7), Some(&vec![1, 2]));
    let rep = library::scan_series(&mut l.st, &mut l.eng, &l.opts, 7, false, 101).expect("series");
    assert!(rep.problems.is_empty());
    assert_eq!(
        l.files().len(),
        2,
        "scan_series covers the series' folders in both roots"
    );
}

#[test]
fn an_empty_root_is_a_problem_of_that_root() {
    let mut l = Lib::new();
    l.scan(100).expect("first scan");
    fs::remove_dir_all(l.dir.join("b").join("Show")).expect("empty b");
    l.write("a/Show/Show - 03.mkv");
    let rep = l.scan(200).expect("root a still scans");
    let msg = format!(
        "library root {} is empty but 1 files are on record; not scanning (is the mount missing?). Nothing was marked removed.",
        l.root("b")
    );
    assert_eq!(rep.problems.len(), 1);
    let p = &rep.problems[0];
    assert_eq!(
        (p.kind, p.root_id, p.series_id, p.message.as_str(), p.at),
        (ProblemKind::Root, 2, 0, msg.as_str(), 200)
    );
    assert_eq!(
        l.files(),
        vec![
            present(1, "Show/Show - 01.mkv"),
            present(1, "Show/Show - 03.mkv"),
            present(2, "Show/Show - 02.mkv"),
        ],
        "root b's files stay on record"
    );
    let stored = library::load_problems(l.st.conn()).expect("problems");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].root_id, 2);
    // The root is back: its problem goes, nothing was lost.
    l.write("b/Show/Show - 02.mkv");
    let rep = l.scan(300).expect("scan");
    assert!(rep.problems.is_empty());
    assert!(
        library::load_problems(l.st.conn())
            .expect("problems")
            .is_empty()
    );
    assert_eq!(l.files().len(), 3);
}

#[test]
fn a_missing_root_is_a_problem_of_that_root() {
    let mut l = Lib::new();
    l.scan(100).expect("first scan");
    fs::remove_dir_all(l.dir.join("b")).expect("unmount b");
    let rep = l.scan(200).expect("root a still scans");
    assert_eq!(rep.problems.len(), 1);
    let p = &rep.problems[0];
    assert_eq!((p.kind, p.root_id, p.series_id), (ProblemKind::Root, 2, 0));
    let prefix = format!("library: read {}: ", l.root("b"));
    assert!(p.message.starts_with(&prefix), "{}", p.message);
    assert_eq!(l.files().len(), 2, "root b's file stays on record");
}

#[test]
fn the_scan_fails_only_when_every_root_fails() {
    let mut l = Lib::new();
    l.scan(100).expect("first scan");
    fs::remove_dir_all(l.dir.join("a").join("Show")).expect("empty a");
    fs::remove_dir_all(l.dir.join("b")).expect("unmount b");
    let err = l.scan(200).expect_err("nothing to scan");
    assert_eq!(
        err,
        format!(
            "library root {} is empty but 1 files are on record; not scanning (is the mount missing?)",
            l.root("a")
        ),
        "the error is the lowest root's"
    );
    let stored = library::load_problems(l.st.conn()).expect("problems");
    let roots: Vec<i64> = stored.iter().map(|p| p.root_id).collect();
    assert_eq!(roots, vec![1, 2], "each root's problem is recorded");
    assert_eq!(l.files().len(), 2);
    let (_, stale) = library::scan_stale(l.st.conn()).expect("stale");
    assert!(!stale, "the first scan's state stands");
}

#[test]
fn an_empty_new_root_is_fine() {
    let mut l = Lib::new();
    l.scan(100).expect("first scan");
    let c = l.dir.join("c");
    fs::create_dir_all(&c).expect("c");
    l.st.conn()
        .execute(
            "INSERT INTO library_roots (id, path, added_at) VALUES (3, ?1, 150)",
            [c.to_str().expect("utf-8")],
        )
        .expect("root c");
    let rep = l.scan(200).expect("scan");
    assert!(rep.problems.is_empty());
}

#[cfg(unix)] // The app does not look for hard links on Windows.
#[test]
fn hard_links_count_once_within_a_root_only() {
    use mimamori_core::library::IgnoreKind;
    let mut l = Lib::new();
    // A second name of episode 1 in root a, and one in root b.
    fs::create_dir_all(l.dir.join("a/Downloads/x")).expect("dir");
    fs::hard_link(
        l.dir.join("a/Show/Show - 01.mkv"),
        l.dir.join("a/Downloads/x/Show - 01.mkv"),
    )
    .expect("link a");
    fs::hard_link(
        l.dir.join("a/Show/Show - 01.mkv"),
        l.dir.join("b/Show/Show - 01.mkv"),
    )
    .expect("link b");
    l.scan(100).expect("scan");
    let files = list_local_files(l.st.conn()).expect("files");
    let kind = |root: i64, path: &str| {
        files
            .iter()
            .find(|f| f.root_id == root && f.path == path)
            .map_or_else(
                || panic!("no row {root} {path}"),
                |f| (f.status, f.ignore_kind),
            )
    };
    assert_eq!(kind(1, "Show/Show - 01.mkv").0, FileStatus::Present);
    assert_eq!(
        kind(1, "Downloads/x/Show - 01.mkv"),
        (FileStatus::Ignored, IgnoreKind::Hardlink)
    );
    assert_eq!(
        kind(2, "Show/Show - 01.mkv").0,
        FileStatus::Present,
        "other roots are not compared"
    );
}
