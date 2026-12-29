//! One scan of one library root (Go's `scan` run: `library.go`, `settle.go`, `shows.go`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use mimamori_core::gates::quote;
use mimamori_core::library::names::{
    FolderKind, classify_folder, extension, is_show_season_folder, kind_number, parse_file,
    parsed_json, sanitize_name, show_season, skip_dir, skip_file, split_show_year, underscore_half,
};
use mimamori_core::library::{
    FileStatus, IgnoreKind, LibraryFolder, LocalFile, display_title, find_attention,
};
use mimamori_core::recognition::{Engine, FolderContents, Layout, Level, Match, Method, normalize};
use mimamori_core::release::{Info, Kind, parse};

use super::{Options, Problem, ProblemKind, Report, merge_problems};
use crate::ledger;
use crate::recognition::load_catalog;
use crate::store::{
    Error, FileOverride, LibraryRoot, LibrarySeries, OverrideKind, Store, add_folder_title,
    cache_get, delete_library_folder, delete_local_file, keep_gone_own_folder, list_file_overrides,
    list_library_folders, list_library_roots, list_library_series, list_local_files,
    set_own_folder, upsert_library_folder, upsert_local_file,
};

/// The lowest confidence worth showing as a best guess.
const MIN_SUGGESTION: f64 = 0.5;
/// The files read to settle one folder, at most.
const MAX_SETTLE_FILES: usize = 500;
/// The confidence of a tied folder settled by the other folders.
const SCORE_UNCLAIMED: f64 = 0.85;
/// The method of a row that a by-hand choice placed.
const OVERRIDE_METHOD: &str = "override";

const FOLDER_MANUAL: &str = "manual";
const FOLDER_AUTO: &str = "auto";
const FOLDER_CREATED: &str = "created";
const FOLDER_NONE: &str = "none";

/// What a scan covers.
#[derive(Clone, Copy, Debug)]
pub(super) enum Scope {
    /// The whole root (Go's `Scan`).
    Whole,
    /// The top-level folders holding a series (Go's `ScanSeries`).
    Series(i64),
}

/// What a folder says about the files inside it (Go's `folderCtx`).
#[derive(Clone, Debug, Default)]
struct Ctx {
    /// The folder's series, 0 when it has none.
    series: i64,
    conf: f64,
    /// A mapping the user made (or the app created): a file name naming another series
    /// does not override it.
    strong: bool,
    /// The release type of the files inside (a "Specials" folder).
    typ: Kind,
    /// The reason when the folder holds no episodes.
    extras: String,
    /// Set in a "Season NN" folder of a show folder whose series has a show mapping with an
    /// episode offset.
    show_season: u32,
    ep_offset: u32,
    /// Why there is no series.
    reason: String,
    /// The best guess when there is no series.
    suggestion: i64,
    /// A season the folder states that the catalog could not resolve.
    season: u32,
    /// The series of the nearest folder above that had one.
    outer: i64,
}

impl Ctx {
    /// What of the context, beyond its series, changes how a file inside is identified.
    fn context(&self) -> String {
        format!(
            "layout={}+{} type={} season={}",
            self.show_season,
            self.ep_offset,
            kind_number(self.typ),
            self.season
        )
    }
}

/// A series' own folder.
#[derive(Clone, Debug)]
struct Own {
    root_id: i64,
    path: String,
    locked: bool,
}

/// The state of one scan run.
struct Run<'a> {
    st: &'a mut Store,
    eng: &'a mut Engine,
    root_id: i64,
    root: PathBuf,
    roots: BTreeMap<i64, PathBuf>,
    exts: BTreeSet<String>,
    full: bool,
    now: i64,
    series: BTreeMap<i64, LibrarySeries>,
    own: BTreeMap<i64, Own>,
    /// folder path -> series, from the own folders locked by hand.
    locked: BTreeMap<String, i64>,
    /// This root's folder rows, without own folders kept only as gone (Go had no row).
    folders: BTreeMap<String, LibraryFolder>,
    files: BTreeMap<String, LocalFile>,
    overrides: BTreeMap<String, FileOverride>,

    tops: BTreeMap<String, Ctx>,
    shows: BTreeMap<String, bool>,
    out_folders: BTreeMap<String, LibraryFolder>,
    out_files: BTreeMap<String, LocalFile>,
    changed: BTreeSet<String>,
    claims: BTreeMap<i64, String>,
    ties: BTreeMap<String, Vec<i64>>,
    new_titles: Vec<(i64, String)>,
    franchise: HashMap<(i64, i64), bool>,
    rescanned: usize,
    /// Folders that were listed but disappeared while they were walked.
    unstable: Vec<String>,
    /// Unreadable folders and files.
    problems: Vec<Problem>,
    /// The guard's thresholds (Go's `maxPct`, `minSeries`, `minLibrary`).
    max_pct: u64,
    min_series: u64,
    min_library: u64,
    /// `(device, inode)` of every file statted, for the hard-link check.
    #[cfg(unix)]
    ids: BTreeMap<String, (u64, u64)>,
}

/// Why a root was not scanned: the scan goes on with the other roots.
pub(super) struct RootFailure {
    /// The error `scan` returns when every root failed.
    pub error: String,
    /// The text of the root problem.
    pub message: String,
    /// The root could not be read. With a single root Go records no problem for that.
    pub unreadable: bool,
}

/// A folder's entries sorted by name, as Go's `os.ReadDir`: (name, is a directory).
fn read_dir(dir: &Path) -> io::Result<Vec<(String, bool)>> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let Ok(name) = e.file_name().into_string() else {
            continue; // a name that is not UTF-8 cannot be stored
        };
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        out.push((name, is_dir));
    }
    out.sort();
    Ok(out)
}

fn is_dir(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_dir())
}

/// Go's `strings.EqualFold`, close enough for titles.
fn eq_fold(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn conf(c: f64) -> String {
    format!("{c:.2}")
}

fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

/// The text of an IO error as Go prints the underlying error.
fn io_text(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied => "permission denied".to_owned(),
        io::ErrorKind::NotFound => "no such file or directory".to_owned(),
        _ => e.to_string(),
    }
}

fn mtime_secs(m: &fs::Metadata) -> i64 {
    match m.modified().map(|t| t.duration_since(UNIX_EPOCH)) {
        Ok(Ok(d)) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Ok(Err(e)) => {
            let d = e.duration();
            let s = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
            if d.subsec_nanos() > 0 { -s - 1 } else { -s }
        }
        Err(_) => 0,
    }
}

/// Runs one scan of `root`: begin, read the root, walk, commit, reconcile.
pub(super) fn run(
    st: &mut Store,
    eng: &mut Engine,
    opts: &Options,
    root: &LibraryRoot,
    scope: Scope,
    full: bool,
    now: i64,
) -> Result<Result<Report, RootFailure>, Error> {
    let mut r = Run::begin(st, eng, opts, root, full, now)?;
    let entries = match read_dir(&r.root) {
        Ok(e) => e,
        Err(e) => {
            let m = format!("library: read {}: {}", root.path, io_text(&e));
            return Ok(Err(RootFailure {
                error: m.clone(),
                message: m,
                unreadable: true,
            }));
        }
    };
    match scope {
        Scope::Whole => {
            if let Some(f) = r.check_root(entries.len()) {
                return Ok(Err(f));
            }
            let mut tops = Vec::new();
            for (name, dir) in entries {
                if dir {
                    if !skip_dir(&name) {
                        tops.push(name);
                    }
                    continue;
                }
                let fc = Ctx {
                    reason: "not in a series folder".to_owned(),
                    ..Ctx::default()
                };
                r.file(&name, &name, &fc);
            }
            r.walk_tops(&tops)?;
            r.commit(&|_| true, true).map(Ok)
        }
        Scope::Series(id) => {
            if let Some(f) = r.check_root(entries.len()) {
                return Ok(Err(f));
            }
            // Rows under a top that is gone are in scope too: they are removed.
            let set = r.series_tops(id);
            let tops: Vec<String> = set.iter().filter(|t| is_dir(&r.abs(t))).cloned().collect();
            r.walk_tops(&tops)?;
            let in_scope = |p: &str| set.contains(p.split('/').next().unwrap_or(p));
            r.commit(&in_scope, false).map(Ok)
        }
    }
}

/// What the guard decided: the held paths, the problems and the series examined.
type Guarded = (BTreeSet<String>, Vec<Problem>, BTreeSet<i64>);

/// The file paths kept in a problem, at most.
const PROBLEM_FILES: usize = 10;

fn sample(paths: &[String]) -> Vec<String> {
    paths.iter().take(PROBLEM_FILES).cloned().collect()
}

fn top_of(rel: &str) -> Option<&str> {
    let top = rel.split('/').next().unwrap_or("");
    (!top.is_empty() && top != "." && top != "..").then_some(top)
}

impl<'a> Run<'a> {
    fn begin(
        st: &'a mut Store,
        eng: &'a mut Engine,
        opts: &Options,
        root: &LibraryRoot,
        full: bool,
        now: i64,
    ) -> Result<Run<'a>, Error> {
        let c = st.conn();
        let roots: BTreeMap<i64, PathBuf> = list_library_roots(c)?
            .into_iter()
            .map(|r| (r.id, PathBuf::from(r.path)))
            .collect();
        let series: BTreeMap<i64, LibrarySeries> = list_library_series(c)?
            .into_iter()
            .map(|s| (s.id, s))
            .collect();
        let mut own = BTreeMap::new();
        let mut folders = BTreeMap::new();
        for f in list_library_folders(c)? {
            if f.own
                && let Some(id) = f.series_id
            {
                own.insert(
                    id,
                    Own {
                        root_id: f.root_id,
                        path: f.path.clone(),
                        locked: f.method == FOLDER_MANUAL,
                    },
                );
            }
            // An own folder kept only as gone stands for Go's folder_path without a row.
            if f.root_id == root.id && !(f.own && f.scanned_at == 0) {
                folders.insert(f.path.clone(), f);
            }
        }
        let files: BTreeMap<String, LocalFile> = list_local_files(c)?
            .into_iter()
            .filter(|f| f.root_id == root.id)
            .map(|f| (f.path.clone(), f))
            .collect();
        let overrides = list_file_overrides(c, root.id)?;
        let exts = opts
            .video_extensions
            .iter()
            .map(|e| format!(".{}", e.trim_start_matches('.').to_lowercase()))
            .collect();
        let mut r = Run {
            st,
            eng,
            root_id: root.id,
            root: PathBuf::from(&root.path),
            roots,
            exts,
            full,
            now,
            series,
            own,
            locked: BTreeMap::new(),
            folders,
            files,
            overrides,
            tops: BTreeMap::new(),
            shows: BTreeMap::new(),
            out_folders: BTreeMap::new(),
            out_files: BTreeMap::new(),
            changed: BTreeSet::new(),
            claims: BTreeMap::new(),
            ties: BTreeMap::new(),
            new_titles: Vec::new(),
            franchise: HashMap::new(),
            rescanned: 0,
            unstable: Vec::new(),
            problems: Vec::new(),
            max_pct: u64::from(if opts.max_removed_percent == 0 {
                50
            } else {
                opts.max_removed_percent
            }),
            min_series: u64::from(if opts.min_mass_files == 0 {
                4
            } else {
                opts.min_mass_files
            }),
            min_library: u64::from(if opts.min_mass_library == 0 {
                10
            } else {
                opts.min_mass_library
            }),
            #[cfg(unix)]
            ids: BTreeMap::new(),
        };
        let locked: Vec<(i64, String)> = r
            .own
            .iter()
            .filter(|(_, o)| o.locked && o.root_id == root.id)
            .map(|(id, o)| (*id, o.path.clone()))
            .collect();
        for (id, p) in locked {
            r.locked.insert(p.clone(), id);
            // A folder the user mapped by hand names the series, unless it is a "Season 02"
            // or "Specials" folder.
            let base = p.rsplit('/').next().unwrap_or(&p).to_owned();
            if classify_folder(&base).0 == FolderKind::Other {
                r.new_titles.push((id, base));
            }
        }
        Ok(r)
    }

    fn abs(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// The guard's root check (removals.go `checkRoot`): refuses to scan a root that is
    /// empty while present files are on record.
    fn check_root(&self, entries: usize) -> Option<RootFailure> {
        if entries > 0 {
            return None;
        }
        let present = self
            .files
            .values()
            .filter(|f| f.status == FileStatus::Present)
            .count();
        if present == 0 {
            return None;
        }
        let msg = format!(
            "library root {} is empty but {present} files are on record; not scanning (is the mount missing?)",
            self.root.display()
        );
        Some(RootFailure {
            message: format!("{msg}. Nothing was marked removed."),
            error: msg,
            unreadable: false,
        })
    }

    /// The top-level folders holding series `id` (Go's `ScanSeries` scope).
    fn series_tops(&self, id: i64) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        for f in self.folders.values() {
            if f.series_id == Some(id)
                && let Some(t) = top_of(&f.path)
            {
                set.insert(t.to_owned());
            }
        }
        for f in self.files.values() {
            if f.series_id == Some(id)
                && let Some(t) = top_of(&f.path)
            {
                set.insert(t.to_owned());
            }
        }
        if let Some(o) = self.own.get(&id).filter(|o| o.root_id == self.root_id)
            && let Some(t) = top_of(&o.path)
        {
            set.insert(t.to_owned());
        }
        set
    }

    fn walk_tops(&mut self, tops: &[String]) -> Result<(), Error> {
        for name in tops {
            self.top(name);
        }
        self.settle();
        self.refresh_engine()?;
        for name in tops {
            let fc = self.tops.get(name).cloned().unwrap_or_default();
            self.walk(name, &fc);
        }
        self.dedupe();
        Ok(())
    }

    fn title(&self, id: i64) -> String {
        match self.series.get(&id) {
            Some(s) => display_title(&s.title_romaji, &s.title_english, &s.title_native, s.id),
            None => format!("AniList {id}"),
        }
    }

    fn same_franchise(&mut self, a: i64, b: i64) -> bool {
        let k = (a.min(b), a.max(b));
        if let Some(&v) = self.franchise.get(&k) {
            return v;
        }
        let v = self.eng.same_franchise(a, b);
        self.franchise.insert(k, v);
        v
    }

    fn folder(&self, path: &str) -> LibraryFolder {
        LibraryFolder {
            root_id: self.root_id,
            path: path.to_owned(),
            series_id: None,
            confidence: 0.0,
            method: String::new(),
            suggestion: None,
            candidates: Vec::new(),
            notes: String::new(),
            scanned_at: self.now,
            own: false,
        }
    }

    /// Maps a top-level folder.
    fn top(&mut self, name: &str) {
        let mut f = self.folder(name);
        let mut fc = Ctx::default();
        let show = self.is_show_folder(name);
        self.shows.insert(name.to_owned(), show);
        let created = self.folders.get(name).and_then(|old| {
            old.series_id
                .filter(|id| old.method == FOLDER_CREATED && self.series.contains_key(id))
        });
        if let Some(&id) = self.locked.get(name) {
            fc = Ctx {
                series: id,
                conf: 1.0,
                strong: true,
                ..Ctx::default()
            };
            (f.series_id, f.confidence, f.method) = (Some(id), 1.0, FOLDER_MANUAL.to_owned());
        } else if let Some(id) = created {
            fc = Ctx {
                series: id,
                conf: 1.0,
                strong: true,
                ..Ctx::default()
            };
            (f.series_id, f.confidence, f.method) = (Some(id), 1.0, FOLDER_CREATED.to_owned());
        } else if let Some(id) = self.show_one(name) {
            // A show folder: the files directly inside belong to its season 1.
            fc = Ctx {
                series: id,
                conf: 1.0,
                ..Ctx::default()
            };
            (f.series_id, f.confidence, f.method) = (Some(id), 1.0, FOLDER_AUTO.to_owned());
            f.notes = format!("show mapping {} season 1", quote(name));
            self.new_titles.push((id, name.to_owned()));
            self.claim(id, name);
        } else {
            let (m, clean) = self.identify_folder_name(name);
            if m.identified {
                let id = m.series_id;
                fc = Ctx {
                    series: id,
                    conf: m.confidence,
                    ..Ctx::default()
                };
                (f.series_id, f.confidence, f.method) =
                    (Some(id), m.confidence, FOLDER_AUTO.to_owned());
                f.notes = m.notes.join("; ");
                if clean {
                    self.new_titles.push((id, name.to_owned()));
                    self.claim(id, name);
                }
            } else {
                (f.method, f.confidence) = (FOLDER_NONE.to_owned(), m.confidence);
                fc.reason = format!("folder {} is not mapped to a series", quote(name));
                if m.tied.len() > 1 {
                    self.ties.insert(name.to_owned(), m.tied.clone());
                }
                if m.series_id != 0 && m.confidence >= MIN_SUGGESTION {
                    let sid = m.series_id;
                    (f.suggestion, fc.suggestion) = (Some(sid), sid);
                    f.notes = format!("best guess {} at {}", self.title(sid), conf(m.confidence));
                    if !m.notes.is_empty() {
                        f.notes.push_str(": ");
                        f.notes.push_str(&m.notes.join("; "));
                    }
                }
            }
        }
        self.tops.insert(name.to_owned(), fc);
        self.out_folders.insert(name.to_owned(), f);
    }

    /// Identifies a top-level folder name as a bare title first, then parsed as a release
    /// name. The flag is true for a bare-title match: only those folders become a series'
    /// folder and add a folder title.
    fn identify_folder_name(&self, name: &str) -> (Match, bool) {
        let m = self.eng.identify_title(name);
        if m.identified {
            return (m, true);
        }
        let info = parse(name);
        if info.title.is_empty() {
            return (m, false);
        }
        let m2 = self.eng.identify(&info);
        if m2.identified || m2.confidence > m.confidence {
            return (m2, false);
        }
        (m, false)
    }

    /// Makes `name` the series' own folder when it has none (or an unlocked one that is
    /// gone).
    fn claim(&mut self, id: i64, name: &str) {
        if self.claims.contains_key(&id) {
            return;
        }
        if let Some(o) = self.own.get(&id) {
            if o.locked {
                return;
            }
            if let Some(root) = self.roots.get(&o.root_id)
                && is_dir(&root.join(&o.path))
            {
                return;
            }
        }
        self.claims.insert(id, name.to_owned());
    }

    /// Stores new folder titles and re-indexes their series, so files named like their
    /// folder are recognised in the same scan.
    fn refresh_engine(&mut self) -> Result<(), Error> {
        if self.new_titles.is_empty() {
            return Ok(());
        }
        let titles = std::mem::take(&mut self.new_titles);
        let added: BTreeSet<i64> = self.st.transaction(|c| {
            let mut added = BTreeSet::new();
            for (id, name) in &titles {
                if add_folder_title(c, *id, name, &normalize(name, Level::Full))? {
                    added.insert(*id);
                }
            }
            Ok(added)
        })?;
        if added.is_empty() {
            return Ok(());
        }
        let upd: Vec<_> = load_catalog(self.st.conn())?
            .into_iter()
            .filter(|s| added.contains(&s.id))
            .collect();
        self.eng.upsert(&upd);
        Ok(())
    }

    /// Scans the folder `rel` with context `fc`, recursively.
    fn walk(&mut self, rel: &str, fc: &Ctx) {
        let entries = match read_dir(&self.abs(rel)) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Removed while scanning: the files on record under it are kept.
                self.unstable.push(rel.to_owned());
                return;
            }
            Err(e) => {
                self.unreadable(rel, true, fc, &e);
                return;
            }
        };
        let mut subdirs = Vec::new();
        for (name, dir) in entries {
            if dir {
                if !skip_dir(&name) {
                    subdirs.push(name);
                }
                continue;
            }
            self.file(&format!("{rel}/{name}"), &name, fc);
        }
        for name in subdirs {
            let p = format!("{rel}/{name}");
            let sub = self.sub(&p, &name, fc);
            self.walk(&p, &sub);
        }
    }

    /// The context of subfolder `name` (at path `p`) from its parent's.
    fn sub(&mut self, p: &str, name: &str, parent: &Ctx) -> Ctx {
        let mut fc = self.sub_ctx(p, name, parent);
        if fc.series == 0 && fc.outer == 0 {
            fc.outer = if parent.series != 0 {
                parent.series
            } else {
                parent.outer
            };
        }
        fc
    }

    fn sub_ctx(&mut self, p: &str, name: &str, parent: &Ctx) -> Ctx {
        if let Some(&id) = self.locked.get(p) {
            let mut f = self.folder(p);
            (f.series_id, f.confidence, f.method) = (Some(id), 1.0, FOLDER_MANUAL.to_owned());
            self.out_folders.insert(p.to_owned(), f);
            let mut fc = Ctx {
                series: id,
                conf: 1.0,
                strong: true,
                ..Ctx::default()
            };
            self.layout_offset(&mut fc, id, name);
            return fc;
        }
        let show = p.split('/').next().unwrap_or(p);
        if format!("{show}/{name}") == p
            && self.shows.get(show).copied().unwrap_or(false)
            && let Some(n) = show_season(name)
            && let Some(fc) = self.show_sub(p, show, n, parent)
        {
            return fc;
        }
        if !parent.extras.is_empty() {
            return parent.clone();
        }
        let (kind, season, typ) = classify_folder(name);
        match kind {
            FolderKind::Extras => {
                return Ctx {
                    extras: format!("in the extras folder {}", quote(name)),
                    ..Ctx::default()
                };
            }
            FolderKind::Special => {
                let mut fc = parent.clone();
                fc.typ = typ;
                return fc;
            }
            FolderKind::Season => {
                if parent.series == 0 {
                    return Ctx {
                        reason: format!("season folder {} is inside an unmapped folder", quote(p)),
                        suggestion: parent.suggestion,
                        season,
                        ..Ctx::default()
                    };
                }
                let info = Info {
                    season,
                    version: 1,
                    ..Info::default()
                };
                let m = self.eng.identify_in(&info, parent.series, parent.conf);
                let what = format!("season {season} of {}", self.title(parent.series));
                let mut fc = self.derived(p, parent, &m, &what, true);
                if fc.series == 0 {
                    fc.season = season;
                }
                return fc;
            }
            FolderKind::Other => {}
        }
        let info = parse(name);
        if info.title.is_empty() && info.season == 0 && info.part <= 1 && info.kind == Kind::Tv {
            return parent.clone(); // a folder name that says nothing ("1080p", "BD")
        }
        let (m, _) = self.place(&info, parent);
        if m.identified {
            if m.series_id == parent.series {
                return parent.clone();
            }
            return self.derived(p, parent, &m, "", false);
        }
        if info.season <= 1 && info.part <= 1 && info.kind == Kind::Tv {
            // Nothing in the name contradicts the parent: the files inside decide.
            return parent.clone();
        }
        let mut fc = self.derived(p, parent, &m, &quote(name), false);
        (fc.season, fc.typ) = (info.season, info.kind);
        fc
    }

    /// Records a subfolder that maps to another series than its parent (or fails to) and
    /// returns its context. With `claim`, the folder may become the series' own folder.
    fn derived(&mut self, p: &str, parent: &Ctx, m: &Match, what: &str, claim: bool) -> Ctx {
        let mut f = self.folder(p);
        f.confidence = m.confidence;
        f.notes = m.notes.join("; ");
        if m.identified {
            let id = m.series_id;
            (f.series_id, f.method) = (Some(id), FOLDER_AUTO.to_owned());
            self.out_folders.insert(p.to_owned(), f);
            if claim {
                self.claim(id, p);
            }
            return Ctx {
                series: id,
                conf: m.confidence,
                strong: parent.strong,
                ..Ctx::default()
            };
        }
        (f.method, f.candidates) = (FOLDER_NONE.to_owned(), m.tied.clone());
        let mut fc = Ctx {
            reason: format!("could not resolve {what} for folder {}", quote(p)),
            ..Ctx::default()
        };
        if !m.notes.is_empty() {
            fc.reason.push_str(": ");
            fc.reason.push_str(&m.notes.join("; "));
        }
        if m.series_id != 0 && m.confidence >= MIN_SUGGESTION {
            (f.suggestion, fc.suggestion) = (Some(m.series_id), m.series_id);
        }
        self.out_folders.insert(p.to_owned(), f);
        fc
    }

    /// Identifies a parsed name inside a folder: by its own name and with the folder's
    /// series as a hint, then picks the result (see `choose`). The flag is true when the
    /// result is Go's zero `Match` (neither was tried), whose method is empty.
    fn place(&mut self, info: &Info, fc: &Ctx) -> (Match, bool) {
        let own = (!info.title.is_empty()).then(|| self.eng.identify(info));
        let hinted = (fc.series != 0).then(|| {
            let l = Layout {
                season: fc.show_season,
                offset: fc.ep_offset,
            };
            self.eng.identify_in_layout(info, fc.series, fc.conf, l)
        });
        self.choose(own, hinted, fc)
    }

    /// Decides between the identification of a name on its own and with the folder's
    /// series as a hint (Go's `choose`, rules 1-7).
    fn choose(&mut self, own: Option<Match>, hinted: Option<Match>, fc: &Ctx) -> (Match, bool) {
        let o = own.clone().unwrap_or_default();
        let h = hinted.clone().unwrap_or_default();
        let pick_own = |m: Option<Match>| (m.clone().unwrap_or_default(), m.is_none());
        let same = o.identified && fc.series != 0 && self.same_franchise(o.series_id, fc.series);
        if o.identified && fc.series != 0 && !same && !fc.strong {
            let mut m = o;
            m.notes.push(format!(
                "the name belongs to another series than its folder ({})",
                self.title(fc.series)
            ));
            return (m, false);
        }
        if same
            && o.series_id != fc.series
            && !o.redirected
            && o.method != Method::Merged
            && o.series_id != self.eng.franchise_root(o.series_id)
        {
            return pick_own(own);
        }
        if h.identified && h.series_id == fc.series && !h.redirected {
            return pick_own(hinted);
        }
        if o.identified && (o.series_id == fc.series || fc.series == 0) {
            return pick_own(own);
        }
        if h.identified {
            return pick_own(hinted);
        }
        if o.identified {
            return pick_own(own);
        }
        if o.confidence > h.confidence {
            return pick_own(own);
        }
        pick_own(hinted)
    }

    /// Scans one file at path `p`. A file that cannot be read keeps its row.
    fn file(&mut self, p: &str, name: &str, fc: &Ctx) {
        if skip_file(name) || !self.exts.contains(&extension(name).to_lowercase()) {
            return;
        }
        let meta = match fs::metadata(self.abs(p)) {
            Ok(m) => m,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    self.unreadable(p, false, fc, &e);
                }
                return;
            }
        };
        if meta.is_dir() {
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.ids.insert(p.to_owned(), (meta.dev(), meta.ino()));
        }
        let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
        let mtime = mtime_secs(&meta);
        let mut ov = self.overrides.get(p).cloned();
        if ov.as_ref().is_some_and(|o| {
            o.kind == OverrideKind::Episode && !self.series.contains_key(&o.series_id)
        }) {
            ov = None; // its series is gone: identify the file as if it had no override
        }
        if let Some(old) = self.files.get(p)
            && !self.full
            && old.size == size
            && old.mtime == mtime
            && match &ov {
                Some(o) => same_override(old, o),
                None => old.method != OVERRIDE_METHOD && self.unchanged(old, fc),
            }
        {
            self.out_files.insert(p.to_owned(), old.clone());
            return;
        }
        self.rescanned += 1;
        let (mut info, extra) = parse_file(name);
        let mut f = LocalFile {
            id: 0,
            root_id: self.root_id,
            path: p.to_owned(),
            series_id: None,
            size,
            mtime,
            ep_from: None,
            ep_to: None,
            group: info.group.clone(),
            resolution: if info.resolution > 0 {
                format!("{}p", info.resolution)
            } else {
                String::new()
            },
            version: i64::from(info.version.max(1)),
            parsed_json: parsed_json(&info),
            status: FileStatus::Unknown,
            confidence: 0.0,
            method: String::new(),
            reason: String::new(),
            folder_series_id: (fc.series != 0).then_some(fc.series),
            suggestion: None,
            scanned_at: self.now,
            context: fc.context(),
            ignore_kind: IgnoreKind::None,
        };
        if let Some(o) = &ov {
            apply_override(&mut f, o);
        } else if !fc.extras.is_empty() {
            (f.status, f.reason, f.ignore_kind) =
                (FileStatus::Ignored, fc.extras.clone(), IgnoreKind::Extras);
        } else if extra {
            (f.status, f.ignore_kind) = (FileStatus::Ignored, IgnoreKind::NotEpisode);
            f.reason = "not an episode (opening, ending, preview or menu)".into();
        } else {
            self.identify(&mut f, &mut info, fc);
        }
        self.out_files.insert(p.to_owned(), f);
        self.changed.insert(p.to_owned());
    }

    /// Handles a folder (`dir`) or file at `p` that exists but cannot be read: its rows stay
    /// on record, and a problem names the path and the error.
    fn unreadable(&mut self, p: &str, dir: bool, fc: &Ctx, err: &io::Error) {
        let prefix = format!("{p}/");
        let mut kept = 0;
        for (fp, f) in &self.files {
            if !self.out_files.contains_key(fp) && (fp == p || dir && fp.starts_with(&prefix)) {
                self.out_files.insert(fp.clone(), f.clone());
                kept += 1;
            }
        }
        if dir {
            for (fp, f) in &self.folders {
                if !self.out_folders.contains_key(fp) && (fp == p || fp.starts_with(&prefix)) {
                    self.out_folders.insert(fp.clone(), f.clone());
                }
            }
        }
        let what = if dir { "folder" } else { "file" };
        self.problems.push(Problem {
            kind: ProblemKind::Unreadable,
            root_id: self.root_id,
            series_id: fc.series,
            message: format!(
                "the {what} {} cannot be read ({}); kept {kept} {} on record, nothing marked removed",
                quote(p),
                io_text(err),
                plural(kept, "file", "files")
            ),
            files: vec![p.to_owned()],
            at: self.now,
        });
    }

    /// Whether a file's previous result still stands: it was ignored, or placed with the same
    /// folder hint and context. Unknown files are always identified again.
    fn unchanged(&self, old: &LocalFile, fc: &Ctx) -> bool {
        match old.status {
            FileStatus::Ignored => match old.ignore_kind {
                // Decided against its links, which may be gone; a later-added entry for the
                // special may place it.
                IgnoreKind::Hardlink | IgnoreKind::Special => false,
                k => fc.extras.is_empty() != (k == IgnoreKind::Extras),
            },
            FileStatus::Present => {
                old.folder_series_id.unwrap_or(0) == fc.series
                    && old.context == fc.context()
                    && old
                        .series_id
                        .is_some_and(|id| self.series.contains_key(&id))
            }
            FileStatus::Unknown => false,
        }
    }

    /// Places one episode file.
    fn identify(&mut self, f: &mut LocalFile, info: &mut Info, fc: &Ctx) {
        if fc.season > 0 && info.season == 0 {
            info.season = fc.season;
        }
        if fc.typ != Kind::Tv
            && info.kind == Kind::Tv
            && info.episodes.is_none_or(|e| e.first.fract() == 0.0)
        {
            info.kind = fc.typ;
        }
        let (m, zero) = self.place(info, fc);
        f.confidence = m.confidence;
        f.method = if zero {
            String::new()
        } else {
            m.method.to_string()
        };
        let notes = m.notes.join("; ");
        if (!m.identified || m.episodes.is_none()) && self.keep_special(f, info, fc, &m) {
            return;
        }
        if m.identified
            && let Some(e) = m.episodes
        {
            (f.series_id, f.status) = (Some(m.series_id), FileStatus::Present);
            (f.ep_from, f.ep_to) = (Some(e.first), Some(e.last));
            f.reason = notes;
            return;
        }
        f.status = FileStatus::Unknown;
        if m.identified {
            f.reason = format!(
                "identified as {} but the episode number is unknown",
                self.title(m.series_id)
            );
        } else if m.series_id != 0 && m.confidence >= MIN_SUGGESTION {
            f.reason = format!(
                "best guess {} at {} is below the threshold",
                self.title(m.series_id),
                conf(m.confidence)
            );
            if !notes.is_empty() {
                f.reason.push_str(": ");
                f.reason.push_str(&notes);
            }
        } else if !fc.reason.is_empty() {
            f.reason.clone_from(&fc.reason);
        } else {
            f.reason = "no series matches the name".into();
        }
        if m.series_id != 0 && m.confidence >= MIN_SUGGESTION {
            f.suggestion = Some(m.series_id);
        } else if fc.suggestion != 0 {
            f.suggestion = Some(fc.suggestion);
        }
    }

    /// Ignores a file marked as a special that the scan ties to the folder's series or its
    /// franchise: it stays an extra of that series. Reports whether it did.
    fn keep_special(&mut self, f: &mut LocalFile, info: &Info, fc: &Ctx, m: &Match) -> bool {
        let folder = if fc.series != 0 { fc.series } else { fc.outer };
        if folder == 0 || m.series_id == 0 || (!m.identified && m.confidence < MIN_SUGGESTION) {
            return false;
        }
        let special = matches!(info.kind, Kind::Special | Kind::Ova)
            || matches!(fc.typ, Kind::Special | Kind::Ova)
            || underscore_half(&info.title)
            || info.episodes.is_some_and(|e| e.first.fract() != 0.0);
        if !special || (m.series_id != folder && !self.same_franchise(m.series_id, folder)) {
            return false;
        }
        (f.status, f.ignore_kind) = (FileStatus::Ignored, IgnoreKind::Special);
        f.reason = format!("a special of {}, kept as an extra", self.title(folder));
        f.suggestion = Some(m.series_id);
        true
    }

    // ---- settle.go ----

    /// Maps the tied top-level folders it can tell apart, after every top-level folder was
    /// identified.
    fn settle(&mut self) {
        let names: Vec<String> = self.ties.keys().cloned().collect();
        for name in names {
            let tied = self.ties[&name].clone();
            let contents = self.contents(&name);
            let mut m = self.eng.settle(&tied, &contents);
            if !m.identified
                && m.tied.len() > 1
                && SCORE_UNCLAIMED >= self.eng.threshold()
                && let Some(id) = self.unclaimed(&name, &m.tied)
            {
                m = Match {
                    series_id: id,
                    confidence: SCORE_UNCLAIMED,
                    method: Method::Contents,
                    identified: true,
                    notes: vec![format!(
                        "the folder name fits {} series; the others have folders of their own",
                        m.tied.len()
                    )],
                    ..Match::default()
                };
            }
            let mut f = self
                .out_folders
                .get(&name)
                .cloned()
                .unwrap_or_else(|| self.folder(&name));
            if m.identified {
                let id = m.series_id;
                (f.series_id, f.confidence, f.method, f.suggestion) =
                    (Some(id), m.confidence, FOLDER_AUTO.to_owned(), None);
                f.notes = m.notes.join("; ");
                self.tops.insert(
                    name.clone(),
                    Ctx {
                        series: id,
                        conf: m.confidence,
                        ..Ctx::default()
                    },
                );
                self.claim(id, &name);
            } else {
                f.candidates.clone_from(&m.tied);
                f.notes = m.notes.join("; ");
                let fc = self.tops.entry(name.clone()).or_default();
                fc.reason.push_str(": ");
                fc.reason.push_str(&f.notes);
            }
            self.out_folders.insert(name, f);
        }
    }

    /// The one candidate no other folder is mapped to, if there is exactly one.
    fn unclaimed(&self, name: &str, cands: &[i64]) -> Option<i64> {
        let mut claimed = BTreeSet::new();
        for (p, f) in &self.out_folders {
            if p != name
                && let Some(id) = f.series_id
            {
                claimed.insert(id);
            }
        }
        for (p, f) in &self.folders {
            // Folders outside a scan_series scope keep their rows.
            if !self.out_folders.contains_key(p)
                && p != name
                && let Some(id) = f.series_id
            {
                claimed.insert(id);
            }
        }
        let free: Vec<i64> = cands
            .iter()
            .copied()
            .filter(|id| !claimed.contains(id))
            .collect();
        (free.len() == 1).then(|| free[0])
    }

    /// What the top-level folder holds, for `Engine::settle`: the parsed episode files, also
    /// in subfolders that say nothing of their own, and whether it has season folders.
    fn contents(&self, name: &str) -> FolderContents {
        let mut fc = FolderContents {
            name: name.to_owned(),
            ..FolderContents::default()
        };
        self.contents_walk(name, 0, &mut fc);
        fc
    }

    fn contents_walk(&self, rel: &str, depth: usize, fc: &mut FolderContents) {
        let Ok(entries) = read_dir(&self.abs(rel)) else {
            return;
        };
        for (n, dir) in entries {
            if fc.files.len() >= MAX_SETTLE_FILES {
                return;
            }
            if dir {
                let p = format!("{rel}/{n}");
                if skip_dir(&n) || depth >= 3 || self.locked.contains_key(&p) {
                    continue;
                }
                match classify_folder(&n).0 {
                    FolderKind::Season => fc.season_folders = true,
                    FolderKind::Other => self.contents_walk(&p, depth + 1, fc),
                    // Special and extras folders hold no regular episodes.
                    FolderKind::Special | FolderKind::Extras => {}
                }
                continue;
            }
            if skip_file(&n) || !self.exts.contains(&extension(&n).to_lowercase()) {
                continue;
            }
            let (info, extra) = parse_file(&n);
            if !extra {
                fc.files.push(info);
            }
        }
    }

    // ---- shows.go ----

    /// Whether the top-level folder holds at least one "Season NN" folder.
    fn is_show_folder(&self, name: &str) -> bool {
        read_dir(&self.abs(name))
            .is_ok_and(|es| es.iter().any(|(n, dir)| *dir && is_show_season_folder(n)))
    }

    /// The series whose show mapping names the show folder and the season, `None` when none
    /// or several do.
    fn by_show_mapping(&mut self, folder: &str, season: u32) -> Option<i64> {
        let full = sanitize_name(folder);
        let (title, year) = split_show_year(&full);
        let named = |s: &LibrarySeries, n: u32| {
            if s.show_season != Some(i64::from(n)) || s.show_title.is_empty() {
                return false;
            }
            let t = sanitize_name(&s.show_title);
            eq_fold(&t, &full) || (year != 0 && eq_fold(&t, &title))
        };
        let mut hits: Vec<i64> = self
            .series
            .values()
            .filter(|s| named(s, season))
            .map(|s| s.id)
            .collect();
        if hits.len() > 1 && year != 0 {
            let anchors: Vec<i64> = self
                .series
                .values()
                .filter(|s| named(s, 1) && s.season_year == Some(i64::from(year)))
                .map(|s| s.id)
                .collect();
            if anchors.len() != 1 {
                return None;
            }
            let a = anchors[0];
            hits.retain(|&id| id == a || self.eng.same_franchise(id, a));
        }
        (hits.len() == 1).then(|| hits[0])
    }

    /// Maps the Season folder (season `n`, at path `p`) of the show folder `show`. `None`
    /// leaves it to the rules of other subfolders.
    fn show_sub(&mut self, p: &str, show: &str, n: u32, parent: &Ctx) -> Option<Ctx> {
        if let Some(id) = self.by_show_mapping(show, n) {
            let mut f = self.folder(p);
            (f.series_id, f.confidence, f.method) = (Some(id), 1.0, FOLDER_AUTO.to_owned());
            f.notes = format!("show mapping {} season {n}", quote(show));
            self.out_folders.insert(p.to_owned(), f);
            self.claim(id, p);
            let mut fc = Ctx {
                series: id,
                conf: 1.0,
                strong: parent.strong,
                ..Ctx::default()
            };
            let base = p.rsplit('/').next().unwrap_or(p);
            self.layout_offset(&mut fc, id, base);
            return Some(fc);
        }
        if n == 0 || parent.series != 0 {
            return None;
        }
        // The show folder is unmapped: identify its name, then the season in the franchise.
        let what = format!("season {n} of show {}", quote(show));
        let (m, _) = self.identify_folder_name(show);
        if m.identified {
            let base = Ctx {
                series: m.series_id,
                conf: m.confidence,
                ..Ctx::default()
            };
            let info = Info {
                season: n,
                version: 1,
                ..Info::default()
            };
            let m2 = self.eng.identify_in(&info, m.series_id, m.confidence);
            let mut fc = self.derived(p, &base, &m2, &what, true);
            if fc.series == 0 {
                fc.season = n;
            }
            return Some(fc);
        }
        let mut fc = self.derived(p, parent, &Match::default(), &what, false);
        (fc.season, fc.suggestion) = (n, parent.suggestion);
        Some(fc)
    }

    /// The season-1 series of the show folder `name` by show mapping.
    fn show_one(&mut self, name: &str) -> Option<i64> {
        if !self.shows.get(name).copied().unwrap_or(false) {
            return None;
        }
        self.by_show_mapping(name, 1)
    }

    /// Marks `fc` as a layout season folder when `name` is "Season NN" of the series' show
    /// mapping and the mapping has an episode offset.
    fn layout_offset(&self, fc: &mut Ctx, id: i64, name: &str) {
        let Some(s) = self.series.get(&id) else {
            return;
        };
        let Some(n) = show_season(name) else {
            return;
        };
        if s.show_ep_offset == 0 || s.show_season != Some(i64::from(n)) {
            return;
        }
        fc.show_season = n;
        fc.ep_offset = u32::try_from(s.show_ep_offset).unwrap_or(0);
    }

    // ---- commit ----

    /// Hard links (links.go `dedupe`): names of one file count once. Only within this root.
    #[cfg(unix)]
    fn dedupe(&mut self) {
        let mut by_id: BTreeMap<(u64, u64), Vec<String>> = BTreeMap::new();
        for (p, id) in &self.ids {
            if self.out_files.contains_key(p) {
                by_id.entry(*id).or_default().push(p.clone());
            }
        }
        for mut names in by_id.into_values().filter(|g| g.len() > 1) {
            // `names` is in path order; the sort is stable.
            let rank = |p: &String| usize::from(self.out_files[p].status != FileStatus::Present);
            names.sort_by_key(|p| (rank(p), p.matches('/').count()));
            let reason = format!("hard link of {} (counted once)", names[0]);
            for p in &names[1..] {
                let f = self.out_files.get_mut(p).expect("grouped from out_files");
                if f.status == FileStatus::Ignored
                    && (f.ignore_kind != IgnoreKind::Hardlink || f.reason == reason)
                {
                    continue; // not an episode for another reason, or already so
                }
                f.status = FileStatus::Ignored;
                f.ignore_kind = IgnoreKind::Hardlink;
                f.reason.clone_from(&reason);
                (f.series_id, f.ep_from, f.ep_to, f.suggestion) = (None, None, None, None);
                self.changed.insert(p.clone());
            }
        }
    }

    /// No hard-link check on other platforms.
    #[cfg(not(unix))]
    fn dedupe(&mut self) {}

    /// The guard (removals.go `guard`): which vanished rows to hold back, the problems found
    /// and the series examined. Rows that never counted as an episode are never held.
    fn guard(&self, in_scope: &dyn Fn(&str) -> bool) -> Result<Guarded, Error> {
        #[derive(Default)]
        struct Tally {
            total: u64,
            vanish: Vec<String>,
        }
        let mut per: BTreeMap<i64, Tally> = BTreeMap::new();
        let mut examined = BTreeSet::new();
        let (mut all_total, mut all_vanished) = (0u64, 0u64);
        for (p, f) in &self.files {
            let Some(id) = f.series_id else { continue };
            if f.status != FileStatus::Present || !in_scope(p) {
                continue;
            }
            let t = per.entry(id).or_default();
            examined.insert(id);
            t.total += 1;
            all_total += 1;
            if !self.out_files.contains_key(p) {
                t.vanish.push(p.clone());
                all_vanished += 1;
            }
        }
        let over = |n: u64, total: u64, min: u64| total >= min && n * 100 > total * self.max_pct;
        let global = over(all_vanished, all_total, self.min_library);
        let mut held = BTreeSet::new();
        let mut problems = Vec::new();
        for (id, t) in per {
            let mut vanish = t.vanish; // in path order
            vanish.sort();
            let (unstable, rest): (Vec<String>, Vec<String>) =
                vanish.into_iter().partition(|p| self.under_unstable(p));
            if !unstable.is_empty() {
                held.extend(unstable.iter().cloned());
                problems.push(Problem {
                    kind: ProblemKind::Folder,
                    root_id: self.root_id,
                    series_id: id,
                    at: self.now,
                    files: sample(&unstable),
                    message: format!(
                        "{}: a folder disappeared while it was scanned; kept {} {} on record, nothing marked removed",
                        self.title(id),
                        unstable.len(),
                        plural(unstable.len(), "file", "files")
                    ),
                });
            }
            if rest.is_empty() {
                continue;
            }
            let by_series = over(rest.len() as u64, t.total, self.min_series);
            if (!by_series && !global) || self.confirmed(id)? {
                continue;
            }
            held.extend(rest.iter().cloned());
            let msg = if by_series {
                format!(
                    "{}: {} of {} files vanished at once (more than {}%); kept them on record, nothing marked removed",
                    self.title(id),
                    rest.len(),
                    t.total,
                    self.max_pct
                )
            } else {
                format!(
                    "{}: {} files vanished, as did {all_vanished} of {all_total} across the library (more than {}%); kept them on record, nothing marked removed",
                    self.title(id),
                    rest.len(),
                    self.max_pct
                )
            };
            problems.push(Problem {
                kind: ProblemKind::MassRemoval,
                root_id: self.root_id,
                series_id: id,
                at: self.now,
                files: sample(&rest),
                message: format!(
                    "{msg}. If you deleted them, confirm the removal on the series page."
                ),
            });
        }
        Ok((held, problems, examined))
    }

    /// Whether `p` is inside a folder that disappeared during the scan.
    fn under_unstable(&self, p: &str) -> bool {
        self.unstable.iter().any(|u| {
            p == u
                || p.strip_prefix(u.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        })
    }

    fn confirmed(&self, series_id: i64) -> Result<bool, Error> {
        Ok(
            cache_get(self.st.conn(), &super::confirm_key(series_id), self.now)?
                .is_some_and(|v| v == b"1"),
        )
    }

    /// Writes the scan's results: changed files, folder rows and claims; removes rows of
    /// files (and, on a whole-root scan, folders) in scope that are gone. Then the problems
    /// and the ledger.
    fn commit(self, in_scope: &dyn Fn(&str) -> bool, whole: bool) -> Result<Report, Error> {
        let (held, mut problems, mut examined) = self.guard(in_scope)?;
        for p in &self.problems {
            examined.insert(p.series_id); // replaces the series' earlier problems
        }
        problems.extend(self.problems.iter().cloned());
        let mut rep = Report {
            rescanned: self.rescanned,
            held: held.len(),
            problems: problems.clone(),
            ..Report::default()
        };
        let root_id = self.root_id;
        let gone_on_disk = |p: &str| {
            whole
                || fs::metadata(self.root.join(p))
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        };
        let gone: Vec<(String, bool)> = self
            .folders
            .iter()
            .filter(|(p, old)| {
                !self.out_folders.contains_key(*p)
                    && in_scope(p)
                    && old.method != FOLDER_MANUAL
                    && gone_on_disk(p)
            })
            .map(|(p, old)| {
                let keep_own = old.own
                    && old
                        .series_id
                        .is_some_and(|id| !self.claims.contains_key(&id));
                (p.clone(), keep_own)
            })
            .collect();
        let removed: Vec<String> = self
            .files
            .keys()
            .filter(|p| !self.out_files.contains_key(*p) && in_scope(p) && !held.contains(*p))
            .cloned()
            .collect();
        let (out_files, changed, out_folders, claims) = (
            &self.out_files,
            &self.changed,
            &self.out_folders,
            &self.claims,
        );
        self.st.transaction(|c| {
            for p in changed {
                upsert_local_file(c, &out_files[p])?;
            }
            for p in &removed {
                delete_local_file(c, root_id, p)?;
            }
            for f in out_folders.values() {
                upsert_library_folder(c, f)?;
            }
            for (p, keep_own) in &gone {
                if *keep_own {
                    keep_gone_own_folder(c, root_id, p)?;
                } else {
                    delete_library_folder(c, root_id, p)?;
                }
            }
            for (id, p) in claims {
                set_own_folder(c, *id, root_id, p)?;
            }
            Ok(())
        })?;
        rep.removed = removed.len();
        merge_problems(self.st.conn(), root_id, &examined, whole, &problems)
            .map_err(|e| Error::Other(format!("library: problems: {e}")))?;
        // Files that appeared or disappeared move their episodes in the ledger.
        rep.ledger = ledger::reconcile(&mut *self.st, self.now)
            .map_err(|e| Error::Other(format!("library: episode ledger: {e}")))?;
        rep.folders = self.out_folders.into_values().collect();
        rep.files = self.out_files.into_values().collect();
        rep.attention = find_attention(&rep.folders, &rep.files);
        Ok(rep)
    }
}

/// Sets `f` to the owner's by-hand choice.
fn apply_override(f: &mut LocalFile, o: &FileOverride) {
    f.confidence = 1.0;
    OVERRIDE_METHOD.clone_into(&mut f.method);
    match o.kind {
        OverrideKind::Episode => {
            (f.status, f.reason) = (FileStatus::Present, "assigned by hand".to_owned());
            (f.series_id, f.ep_from, f.ep_to) = (Some(o.series_id), Some(o.ep_from), Some(o.ep_to));
        }
        OverrideKind::Extra => {
            (f.status, f.ignore_kind) = (FileStatus::Ignored, IgnoreKind::OverrideExtra);
            f.reason = "kept as an extra by hand".into();
        }
        OverrideKind::Ignore => {
            (f.status, f.ignore_kind) = (FileStatus::Ignored, IgnoreKind::OverrideIgnore);
            f.reason = "ignored by hand".into();
        }
    }
}

/// Whether a stored row already shows the choice `o`.
#[allow(clippy::float_cmp)]
fn same_override(old: &LocalFile, o: &FileOverride) -> bool {
    let mut want = old.clone();
    apply_override(&mut want, o);
    if old.status != want.status || old.reason != want.reason {
        return false;
    }
    if o.kind != OverrideKind::Episode {
        return true;
    }
    old.series_id == Some(o.series_id)
        && old.ep_from == Some(o.ep_from)
        && old.ep_to == Some(o.ep_to)
}
