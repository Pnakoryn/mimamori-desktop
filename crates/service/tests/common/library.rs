//! Replays the cases of `testdata/go-oracle/store_library.json` (#51): the library scanner of
//! mimamori v0.1.0, step by step, over a file tree.
//!
//! A case is `{"name", "seed", "tree", "untracked", "options", "steps", "want"}` (see the
//! generator's header). `seed` and each `want[i].tables` are deltas `{table: {"added",
//! "removed"}}` by whole row; `base` (top level) holds the fixture catalog. Go's root is
//! `/library` in every string, a scratch folder outside it `@outside`.
//!
//! Go's rows are normalised before they were written, and the Rust rows are normalised the
//! same way here before comparing:
//! - `local_files.id` is null, and every `local_file_id` is that file's path (Go inserts a
//!   scan's files in map order).
//! - Where Go picked an episode's file at random among files of one step, its
//!   `local_file_id`, `local_path` and `reason` read `@tie` (`episode_state`, `episode_history`
//!   and the scan result's ledger), from that step on.
//!
//! The steps run in order on one store and one file tree, as in Go. The replay handles the
//! file operations (`remove`, `rename`, `write`, `mkdir`, `link`, `chmod`) and
//! `new_scanner` (a new recognition engine from the store's catalog without the untracked
//! series); a test passes every other step to its own `run` function.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use mimamori_core::recognition::{Engine, Options};
use mimamori_core::relations::Table;
use mimamori_service::recognition::load_catalog;
use mimamori_service::store::Store;
use rusqlite::Connection;
use serde_json::{Map, Value};

use super::{TABLES, dump, mask_rows, normalize, seed_into, seeded_state, sorted, to_desktop};

/// Go's root in every string of the oracle.
pub const ROOT_TEXT: &str = "/library";
/// Go's scratch folder outside the root.
pub const OUTSIDE_TEXT: &str = "@outside";
/// Go's marker of a randomly picked file.
pub const TIE: &str = "@tie";

/// The video extensions of Go's test scanner (`helpers_test.go` `newScanner`).
pub const VIDEO_EXTENSIONS: [&str; 2] = ["mkv", "mp4"];

/// Tables holding the fixture catalog: compared only after a step Go changed them in, and
/// after a case's last step (dumping 8,000 rows per step is slow).
const HEAVY: [&str; 3] = ["series", "series_titles", "series_relations"];

/// Reads `testdata/go-oracle/store_library.json`.
pub fn oracle() -> Value {
    super::oracle("store_library.json")
}

/// The scanner thresholds a case sets (`max_removed_percent`, `min_mass_files`,
/// `min_mass_library`); absent ones are Go's defaults.
pub fn case_options(case: &Value) -> BTreeMap<String, u64> {
    case["options"].as_object().map_or_else(BTreeMap::new, |o| {
        o.iter()
            .map(|(k, v)| (k.clone(), v.as_u64().expect("option")))
            .collect()
    })
}

fn ids(v: &Value) -> Vec<i64> {
    v.as_array().map_or_else(Vec::new, |a| {
        a.iter().map(|x| x.as_i64().expect("id")).collect()
    })
}

/// Applies `{table: {"added", "removed"}}`: each removed row goes once (by JSON equality),
/// added rows are appended.
pub fn apply_deltas(state: &mut Map<String, Value>, deltas: &Value) {
    let Some(deltas) = deltas.as_object() else {
        return;
    };
    for (table, d) in deltas {
        let rows = state
            .entry(table.clone())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("rows");
        for r in d["removed"].as_array().map_or(&[][..], Vec::as_slice) {
            let i = rows
                .iter()
                .position(|x| x == r)
                .unwrap_or_else(|| panic!("a delta removes a row Go did not have: {table} {r}"));
            rows.swap_remove(i);
        }
        rows.extend(d["added"].as_array().cloned().unwrap_or_default());
    }
}

/// Whether this system can hold the case's files. Windows has no `:`, `|` or `?` in names (many
/// release titles do) and no modes, and the app does not look for hard links there.
pub fn runs_here(case: &Value) -> bool {
    if cfg!(unix) {
        return true;
    }
    let name = |p: &str| {
        p.split('/').all(|s| {
            matches!(s, "." | "..")
                || !(s.contains(['<', '>', ':', '"', '|', '?', '*', '\\'])
                    || s.ends_with(['.', ' ']))
        })
    };
    let entries = |k: &str| case[k].as_array().cloned().unwrap_or_default();
    entries("tree").iter().chain(&entries("steps")).all(|e| {
        let paths = ["path", "dir", "from", "to"];
        e.get("mode").is_none()
            && e.get("link_of").is_none()
            && paths.iter().filter_map(|k| e[*k].as_str()).all(name)
    })
}

/// A case's file tree in a fresh temporary directory: `root` is the library root,
/// `outside` the scratch folder. Dropping it restores permissions and deletes it.
pub struct Tree {
    pub dir: PathBuf,
    pub root: PathBuf,
    pub outside: PathBuf,
    chmodded: RefCell<Vec<PathBuf>>,
}

/// Numbers the scratch folders of one test process, so tests replaying the same case in
/// parallel never share one.
static SCRATCH: AtomicU64 = AtomicU64::new(0);

fn scratch(prefix: &str) -> PathBuf {
    let n = SCRATCH.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("mimamori-{prefix}-{}-{n}", std::process::id()))
}

impl Tree {
    /// Builds `case["tree"]` under a new directory named after `tag`.
    pub fn build(case: &Value, tag: &str) -> Tree {
        let dir = scratch(&format!("library-{tag}"));
        if dir.exists() {
            restore_perms(&dir);
            fs::remove_dir_all(&dir).expect("clear old tree");
        }
        let t = Tree {
            root: dir.join("library"),
            outside: dir.join("outside"),
            dir,
            chmodded: RefCell::new(Vec::new()),
        };
        fs::create_dir_all(&t.root).expect("root");
        fs::create_dir_all(&t.outside).expect("outside");
        let entries = case["tree"].as_array().map_or(&[][..], Vec::as_slice);
        for e in entries {
            if let (Some(p), Some(size), Some(mtime)) =
                (e["path"].as_str(), e["size"].as_u64(), e["mtime"].as_u64())
            {
                t.write(p, size, mtime);
            }
        }
        for e in entries {
            if let (Some(p), Some(of)) = (e["path"].as_str(), e["link_of"].as_str()) {
                fs::hard_link(t.abs(of), t.abs(p)).expect("link");
            }
        }
        for e in entries {
            if let Some(d) = e["dir"].as_str() {
                let p = t.abs(d);
                fs::create_dir_all(&p).expect("dir");
                if let Some(mode) = e["mode"].as_u64() {
                    t.chmod(&p, mode);
                }
            }
        }
        t
    }

    /// A path of the oracle (relative to the root, or under `@outside`) on this machine.
    pub fn abs(&self, p: &str) -> PathBuf {
        match p.strip_prefix(OUTSIDE_TEXT) {
            Some(rest) => self.outside.join(rest.trim_start_matches('/')),
            None => self.root.join(p),
        }
    }

    fn write(&self, p: &str, size: u64, mtime: u64) {
        let abs = self.abs(p);
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).expect("parent");
        }
        fs::write(&abs, "x".repeat(usize::try_from(size).expect("size")))
            .unwrap_or_else(|e| panic!("write {}: {e}", abs.display()));
        let f = fs::File::options().write(true).open(&abs).expect("open");
        f.set_modified(UNIX_EPOCH + Duration::from_secs(mtime))
            .expect("mtime");
    }

    fn chmod(&self, p: &Path, mode: u64) {
        let mode = u32::try_from(mode).expect("mode");
        set_mode(p, mode).expect("chmod");
        self.chmodded.borrow_mut().push(p.to_owned());
    }

    /// Runs a file operation step; `None` for any other step.
    pub fn fs_op(&self, step: &Value) -> Option<Result<(), String>> {
        let s = |k: &str| step[k].as_str().unwrap_or_else(|| panic!("{k} of {step}"));
        let n = |k: &str| step[k].as_u64().unwrap_or_else(|| panic!("{k} of {step}"));
        let r = match step["op"].as_str()? {
            "remove" => {
                let p = self.abs(s("path"));
                if p.is_dir() {
                    fs::remove_dir_all(&p)
                } else if p.exists() {
                    fs::remove_file(&p)
                } else {
                    Ok(())
                }
            }
            "rename" => {
                let to = self.abs(s("to"));
                fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
                fs::rename(self.abs(s("from")), to)
            }
            "write" => {
                self.write(s("path"), n("size"), n("mtime"));
                Ok(())
            }
            "mkdir" => fs::create_dir_all(self.abs(s("path"))),
            "link" => fs::hard_link(self.abs(s("link_of")), self.abs(s("path"))),
            "chmod" => {
                self.chmod(&self.abs(s("path")), n("mode"));
                Ok(())
            }
            _ => return None,
        };
        Some(r.map_err(|e| e.to_string()))
    }

    /// `s` with this tree's root and scratch folder spelled as in the oracle.
    pub fn text(&self, s: &str) -> String {
        let root = self.root.to_string_lossy();
        let outside = self.outside.to_string_lossy();
        let s = super::go_text(s, &root, ROOT_TEXT);
        super::go_text(&s, &outside, OUTSIDE_TEXT)
    }

    /// Every string inside `v` through [`Tree::text`].
    pub fn text_value(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.text(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.text_value(x)).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| (k.clone(), self.text_value(x)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

/// Sets the mode of `p`; Windows has none, so there every folder stays readable.
fn set_mode(p: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(mode))?;
    #[cfg(not(unix))]
    let _ = (p, mode);
    Ok(())
}

fn restore_perms(dir: &Path) {
    let _ = set_mode(dir, 0o755);
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && !p.is_symlink() {
                restore_perms(&p);
            }
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        for p in self.chmodded.borrow().iter() {
            let _ = set_mode(p, 0o755);
        }
        restore_perms(&self.dir);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Whether a directory with mode 0 can still be read (the tests run as root): the cases
/// with a `chmod` step then cannot hold, as in Go's generator, which skips them under root.
pub fn privileged() -> bool {
    let d = scratch("privileged");
    let _ = fs::create_dir_all(&d);
    let _ = set_mode(&d, 0o000);
    let readable = fs::read_dir(&d).is_ok();
    let _ = set_mode(&d, 0o755);
    let _ = fs::remove_dir_all(&d);
    readable
}

fn fill_masked(state: &mut Map<String, Value>) {
    // The oracle writes masked wall-clock columns as null; series.updated_at is NOT NULL.
    if let Some(rows) = state.get_mut("series").and_then(Value::as_array_mut) {
        for r in rows {
            if r["updated_at"].is_null() {
                r["updated_at"] = Value::from(0);
            }
        }
    }
}

static TEMPLATE: OnceLock<PathBuf> = OnceLock::new();

/// A database file holding the oracle's `base` (the fixture catalog), written once per test
/// process: seeding 8,000 rows per case is slow.
fn template(file: &Value) -> &'static Path {
    TEMPLATE.get_or_init(|| {
        let name = "mimamori-library-template-";
        // Nothing runs at the end of a test process, so each run removes the folders of the
        // ones that ended (they are megabytes, and `/tmp` may be memory).
        #[cfg(target_os = "linux")]
        for e in fs::read_dir(std::env::temp_dir()).expect("temp").flatten() {
            if let Some(pid) = e.file_name().to_str().and_then(|f| f.strip_prefix(name))
                && !Path::new("/proc").join(pid).exists()
            {
                let _ = fs::remove_dir_all(e.path());
            }
        }
        let dir = std::env::temp_dir().join(format!("{name}{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("template dir");
        let p = dir.join("base.db");
        let mut base = file["base"].as_object().cloned().unwrap_or_default();
        fill_masked(&mut base);
        let mut st = Store::open(&p).expect("template");
        seed_into(&mut st, base, &Value::from("base"));
        st.conn()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .expect("checkpoint");
        p
    })
}

/// A store holding Go's tables `state` (translated), with the root at `root`. A case
/// without a `seed` starts from a copy of the template.
pub fn store(
    file: &Value,
    case: &Value,
    state: &Map<String, Value>,
    root: &Path,
    dir: &Path,
) -> Store {
    let st = if case["seed"].as_object().is_none_or(Map::is_empty) {
        let p = dir.join("store.db");
        fs::copy(template(file), &p).expect("copy template");
        Store::open(&p).expect("open copy")
    } else {
        let mut seed = state.clone();
        fill_masked(&mut seed);
        seeded_state(seed, &case["name"])
    };
    st.conn()
        .execute(
            "UPDATE library_roots SET path = ?1",
            [root.to_str().expect("utf-8 root")],
        )
        .expect("root path");
    st
}

/// Whether table `t` of `c` holds exactly the template's rows.
fn same_as_template(file: &Value, c: &Connection, t: &str) -> bool {
    let tpl = template(file).to_str().expect("utf-8 path").to_owned();
    c.execute("ATTACH DATABASE ?1 AS tpl", [&tpl])
        .expect("attach");
    let count = |sql: String| -> i64 { c.query_row(&sql, [], |r| r.get(0)).expect("except") };
    let extra = count(format!(
        "SELECT count(*) FROM (SELECT * FROM main.{t} EXCEPT SELECT * FROM tpl.{t})"
    ));
    let missing = count(format!(
        "SELECT count(*) FROM (SELECT * FROM tpl.{t} EXCEPT SELECT * FROM main.{t})"
    ));
    c.execute("DETACH DATABASE tpl", []).expect("detach");
    extra == 0 && missing == 0
}

/// Engines already built, by catalog and untracked series: building one takes 0.4 s in a
/// debug build, and most cases start from the same catalog.
static ENGINES: OnceLock<Mutex<HashMap<u64, Engine>>> = OnceLock::new();

/// Go's test engine (`newScanner`): the store's catalog with the embedded anime-relations,
/// without the untracked series.
pub fn engine(c: &Connection, untracked: &[i64]) -> Engine {
    let cat = load_catalog(c).expect("catalog");
    let mut h = DefaultHasher::new();
    format!("{cat:?}").hash(&mut h);
    untracked.hash(&mut h);
    let key = h.finish();
    let cache = ENGINES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(e) = cache.lock().expect("engines").get(&key) {
        return e.clone();
    }
    let rel = Table::embedded().expect("relations");
    let mut e = Engine::new(
        Options {
            relations: Some(Arc::new(rel)),
            ..Options::default()
        },
        &cat,
    );
    e.remove(untracked);
    cache.lock().expect("engines").insert(key, e.clone());
    e
}

/// What the replay knows about ids and ties of one case.
#[derive(Default)]
pub struct Norm {
    ids: BTreeMap<i64, String>,
    ties: BTreeSet<(i64, i64)>,
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        v.as_f64().and_then(|f| {
            #[allow(clippy::cast_possible_truncation)]
            let i = f as i64;
            #[allow(clippy::cast_precision_loss)]
            let same = (i as f64 - f).abs() < f64::EPSILON;
            same.then_some(i)
        })
    })
}

impl Norm {
    /// Notes the path of every `local_files` row, for the `local_file_id` replacement.
    pub fn learn_ids(&mut self, c: &Connection) {
        let mut st = c.prepare("SELECT id, path FROM local_files").expect("ids");
        let rows = st
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .expect("ids");
        for r in rows {
            let (id, p) = r.expect("id row");
            self.ids.insert(id, p);
        }
    }

    /// Notes the (series, episode) pairs Go marked as ties in its state or in a result.
    pub fn learn_ties(&mut self, go_state: &Map<String, Value>, result: &Value) {
        let mut rows: Vec<&Value> = Vec::new();
        for t in ["episode_state", "episode_history"] {
            if let Some(a) = go_state.get(t).and_then(Value::as_array) {
                rows.extend(a);
            }
        }
        if let Some(a) = result["ledger"].as_array() {
            rows.extend(a);
        }
        for r in rows {
            if (r["local_file_id"] == TIE || r["local_path"] == TIE || r["reason"] == TIE)
                && let (Some(s), Some(e)) = (int(&r["series_id"]), int(&r["episode"]))
            {
                self.ties.insert((s, e));
            }
        }
    }

    fn fix(&self, row: &mut Map<String, Value>, local_files: bool) {
        if local_files {
            row.insert("id".into(), Value::Null);
            return;
        }
        if let Some(id) = row.get("local_file_id").and_then(int) {
            let p = self
                .ids
                .get(&id)
                .cloned()
                .unwrap_or_else(|| format!("@unknown {id}"));
            row.insert("local_file_id".into(), Value::from(p));
        }
        if let (Some(s), Some(e)) = (
            row.get("series_id").and_then(int),
            row.get("episode").and_then(int),
        ) && self.ties.contains(&(s, e))
        {
            for c in ["local_file_id", "local_path", "reason"] {
                if row.contains_key(c) {
                    row.insert(c.into(), Value::from(TIE));
                }
            }
        }
    }

    /// A step result from the Rust side, normalised like Go's: the tree's paths spelled as
    /// in the oracle, the ledger's file ids as paths, ties marked, numbers as f64.
    pub fn result(&self, tree: &Tree, v: &Value) -> Value {
        let mut v = tree.text_value(v);
        if let Some(l) = v.get_mut("ledger").and_then(Value::as_array_mut) {
            for t in l {
                if let Some(o) = t.as_object_mut() {
                    self.fix(o, false);
                }
            }
        }
        normalize(&v)
    }

    /// The Rust store's tables, normalised like Go's.
    pub fn rust_tables(
        &self,
        c: &Connection,
        tree: &Tree,
        masked: &[String],
        tables: &[&str],
    ) -> BTreeMap<String, Vec<Value>> {
        let mut out = BTreeMap::new();
        for &t in tables {
            let mut rows: Vec<Value> = dump(c, t, &[]).iter().map(|r| tree.text_value(r)).collect();
            for r in &mut rows {
                if let Some(o) = r.as_object_mut() {
                    self.fix(o, t == "local_files");
                }
            }
            mask_rows(t, &mut rows, masked);
            out.insert(t.to_owned(), sorted(rows));
        }
        out
    }
}

/// Go's tables in `state`, translated and normalised for comparing.
pub fn go_tables(
    state: &Map<String, Value>,
    masked: &[String],
    tables: &[&str],
) -> BTreeMap<String, Vec<Value>> {
    let mut s = state.clone();
    to_desktop(&mut s);
    let mut out = BTreeMap::new();
    for &t in tables {
        let mut rows: Vec<Value> = s
            .get(t)
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |a| a.iter().map(normalize).collect());
        mask_rows(t, &mut rows, masked);
        out.insert(t.to_owned(), sorted(rows));
    }
    out
}

/// Rows only in `got` or only in `want`, per table, a few of each.
pub fn table_diff(
    got: &BTreeMap<String, Vec<Value>>,
    want: &BTreeMap<String, Vec<Value>>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (t, g) in got {
        let w = &want[t];
        if g == w {
            continue;
        }
        let gs: Vec<String> = g.iter().map(Value::to_string).collect();
        let ws: Vec<String> = w.iter().map(Value::to_string).collect();
        let only_got: Vec<&String> = gs.iter().filter(|r| !ws.contains(r)).take(3).collect();
        let only_want: Vec<&String> = ws.iter().filter(|r| !gs.contains(r)).take(3).collect();
        out.push(format!(
            "table {t} ({} rows, want {}):\n    only got:  {only_got:?}\n    only want: {only_want:?}",
            g.len(),
            w.len()
        ));
    }
    out
}

/// Compares a step's error with Go's. Exact, except that an error Go reports as
/// `library: read /library: <OS text>` matches on that prefix (the OS text differs).
pub fn error_matches(got: Option<&str>, want: Option<&str>) -> bool {
    const READ: &str = "library: read /library: ";
    match (got, want) {
        (None, None) => true,
        (Some(g), Some(w)) if w.starts_with(READ) => g.starts_with(READ),
        (Some(g), Some(w)) => g == w,
        _ => false,
    }
}

/// What one step of the Rust side returned: its result (JSON shaped like Go's) or its
/// error text.
pub type StepResult = Result<Value, String>;

/// The state of a replay a test's `run` function works on.
pub struct Replay<'a> {
    pub case: &'a Value,
    pub tree: Tree,
    pub st: Store,
    pub eng: Engine,
}

/// Replays `case` (index `idx` in the file); `run` executes every step that is not a file
/// operation or `new_scanner`. Returns the first mismatch, if any: a failing step leaves
/// the store unlike Go's, so the case stops there.
#[allow(clippy::too_many_lines)]
pub fn replay(
    file: &Value,
    case: &Value,
    idx: usize,
    masked: &[String],
    run: &mut dyn FnMut(&mut Replay<'_>, &Value) -> StepResult,
) -> Option<String> {
    let name = case["name"].as_str().unwrap_or("?");
    let mut state = {
        let mut s = file["base"].as_object().cloned().unwrap_or_default();
        apply_deltas(&mut s, &case["seed"]);
        s
    };
    let tree = Tree::build(case, &idx.to_string());
    let st = store(file, case, &state, &tree.root, &tree.dir);
    // Catalog tables Go changed so far (all of them for a seeded case): compared row by row;
    // the others must still equal the template.
    let mut touched: BTreeSet<&str> = BTreeSet::new();
    if !case["seed"].as_object().is_none_or(Map::is_empty) {
        touched.extend(HEAVY);
    }
    let eng = engine(st.conn(), &ids(&case["untracked"]));
    let mut r = Replay {
        case,
        tree,
        st,
        eng,
    };
    let mut norm = Norm::default();
    norm.learn_ids(r.st.conn());
    let light: Vec<&str> = TABLES
        .iter()
        .copied()
        .filter(|t| !HEAVY.contains(t))
        .collect();
    let diff = table_diff(
        &norm.rust_tables(r.st.conn(), &r.tree, masked, &light),
        &go_tables(&state, masked, &light),
    );
    assert!(
        diff.is_empty(),
        "{name}: the seed does not load as Go had it: {diff:?}"
    );
    let steps = case["steps"].as_array().expect("steps");
    let wants = case["want"].as_array().expect("want");
    assert_eq!(steps.len(), wants.len(), "{name}: steps and want");
    for (i, (step, want)) in steps.iter().zip(wants).enumerate() {
        norm.learn_ids(r.st.conn());
        let got: StepResult = if let Some(res) = r.tree.fs_op(step) {
            res.map(|()| Value::Null)
        } else if step["op"] == "new_scanner" {
            let un = if step.get("untracked").is_some() {
                ids(&step["untracked"])
            } else {
                ids(&case["untracked"])
            };
            r.eng = engine(r.st.conn(), &un);
            Ok(Value::Null)
        } else {
            run(&mut r, step)
        };
        norm.learn_ids(r.st.conn());
        apply_deltas(&mut state, &want["tables"]);
        norm.learn_ties(&state, &want["result"]);
        let at = format!("{name}: step {i} {step}");
        let want_err = want["error"].as_str();
        match &got {
            Err(e) => {
                let e = r.tree.text(e);
                if !error_matches(Some(&e), want_err) {
                    return Some(format!("{at}: error {e:?}, want {want_err:?}"));
                }
            }
            Ok(v) => {
                if want_err.is_some() {
                    return Some(format!("{at}: got {v}, want error {want_err:?}"));
                }
                let got = norm.result(&r.tree, v);
                let w = normalize(&want["result"]);
                if got != w {
                    return Some(format!("{at}: result\n  got  {got}\n  want {w}"));
                }
            }
        }
        let last = i + 1 == steps.len();
        let changed = want["tables"].as_object();
        for t in HEAVY {
            if changed.is_some_and(|c| c.contains_key(t)) {
                touched.insert(t);
            }
        }
        let tables: Vec<&str> = TABLES
            .iter()
            .copied()
            .filter(|t| {
                !HEAVY.contains(t)
                    || (touched.contains(t)
                        && (last || changed.is_some_and(|c| c.contains_key(*t))))
            })
            .collect();
        if last {
            for t in HEAVY {
                if !touched.contains(t) && !same_as_template(file, r.st.conn(), t) {
                    return Some(format!("{at}: table {t} changed; Go left it as it was"));
                }
            }
        }
        let got = norm.rust_tables(r.st.conn(), &r.tree, masked, &tables);
        let w = go_tables(&state, masked, &tables);
        let diff = table_diff(&got, &w);
        if !diff.is_empty() {
            return Some(format!("{at}: tables\n  {}", diff.join("\n  ")));
        }
    }
    None
}

/// Features a case exercises, read from what Go recorded: `guard` (a held removal, a
/// library problem, a root that failed, an unreadable folder or a confirmation), `links`
/// (a file ignored as a hard link of another).
pub fn tags(case: &Value) -> BTreeSet<&'static str> {
    let mut out = BTreeSet::new();
    let steps = case["steps"].as_array().map_or(&[][..], Vec::as_slice);
    let wants = case["want"].as_array().map_or(&[][..], Vec::as_slice);
    for (s, w) in steps.iter().zip(wants) {
        let op = s["op"].as_str().unwrap_or("");
        if matches!(op, "chmod" | "confirm_removal" | "load_problems") {
            out.insert("guard");
        }
        if matches!(op, "scan" | "scan_series")
            && (w["error"].is_string()
                || w["result"]["held"].as_u64().unwrap_or(0) > 0
                || w["result"]["problems"]
                    .as_array()
                    .is_some_and(|p| !p.is_empty()))
        {
            out.insert("guard");
        }
        if let Some(t) = w["tables"].as_object() {
            for d in t.values() {
                for r in d["added"].as_array().map_or(&[][..], Vec::as_slice) {
                    if r["reason"]
                        .as_str()
                        .is_some_and(|x| x.starts_with("hard link of "))
                    {
                        out.insert("links");
                    }
                    if r["key"] == "library:problems"
                        && r["value"].as_str().is_some_and(|v| v != "[]")
                    {
                        out.insert("guard");
                    }
                }
            }
        }
    }
    out
}
