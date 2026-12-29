//! The world of one `testdata/go-oracle/store_dispatch.json` case (#109, step 9), shared by
//! `store_dispatch.rs` (Dispatch), `store_dispatch_queue.rs` (Grab, Approve) and
//! `store_dispatch_track.rs` (Track): the seeded store under a temporary library root, Go's
//! fake client as a `FakeEngine`, the disk guard with injected free space, the options, and
//! the comparisons of the client calls, the torrents after the call and every table.
//!
//! Go's fake client (the generator's `odClient`) becomes the `FakeEngine`:
//! - `torrents`: every torrent that carries the tag `mimamori` (Go lists with that tag), its
//!   `mimamori-<id>` tag as `series_id` (Go's `seriesFromTags`: the first such tag with an id
//!   above 0); `state` is `client::TorrentState`; save and content paths under `/library` move
//!   to the temporary root. A torrent without the `mimamori` tag is left out: Go's List never
//!   returns it, and every torrent of the built-in engine is ours (`GO_ONLY`).
//! - `list_error`, `add_error`, `remove_error` make every list, add, remove fail with that text
//!   (`FakeEngine::fail`); `add_errors[hash]` the adds of that hash (`fail_add`); `refused`
//!   hashes are added as the refusal of a file in the way (`refuse`).
//! - `want.client_calls`: compared as `{op: add, hash, link, save_path, stopped, series_id,
//!   reuse_files}`, `{op: list}`, `{op: remove, hash, delete_files}`; hashes lower-cased.
//!   Go's tags and category are not compared (`GO_ONLY`); `reuse_files` is the desktop's own
//!   field and must be true exactly when the add replaces a download row of its hash (Go's
//!   `again`: a completed or failed download the planner or the owner asked for again).
//! - `want.client_after`: the torrents tagged `mimamori` after the call, compared by hash,
//!   name, state, save path, stopped, series, progress, error, and whether it is a refusal
//!   (the fake's `client_state` of a new add differs from Go's empty text).
//!
//! The library root is `/library` in every Go row, path and text; here it is a temporary
//! folder (`library::ensure_folder` creates the series folders), and every text column of the
//! store is moved there after seeding and back before the comparison.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mimamori_core::recognition::Match;
use mimamori_core::release::{Episodes, Info};
use mimamori_service::diskguard::Guard;
use mimamori_service::dispatch::{Entry, Options};
use mimamori_service::engine::{CLIENT_STATE_REFUSED, Source, State, TorrentStatus};
use mimamori_service::ledger::Transition;
use mimamori_service::planner::Pick;
use mimamori_service::source;
use mimamori_service::store::Store;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::common::engine_fake::{Call, FakeEngine, Op};
use crate::common::{self, TABLES};

/// Go's library root in every row, path and text of the file.
pub const GO_ROOT: &str = "/library";

/// The allowed differences from Go of the three dispatch tests, and only these.
pub const GO_ONLY: [&str; 7] = [
    "no dry run: the dry-run cases are not in the file (decision 2026-12-13-6-ask-mode-default)",
    "tags and category become series_id: Go's tags and category of an add are not compared, and a torrent without the mimamori tag (which Go's List(tag) never returns) is not in the fake engine",
    "the series_from_tags section: there are no tags (series_id replaces them)",
    "a new torrent's client_state: the fake's own text, Go's empty one; only a refusal is compared",
    "SQLite's error texts (Go's modernc driver, rusqlite here) are compared up to the text that wraps them: `queue for approval: `",
    "the state_of section: the mapping is private; the adoption cases pin it",
    "a download whose hash has a Go approvals row but no Go releases row: the desktop keeps an approval's release in `releases` (#130), so a reason the call writes names the approval's title where Go's says `torrent <hash>` (`retitle`); in the app a pending approval always has its releases row",
];

/// The cases of `fun` (`dispatch`, `grab`, `approve`, `track`).
pub fn cases_of<'a>(file: &'a Value, fun: &str) -> Vec<&'a Value> {
    common::cases(file)
        .iter()
        .filter(|c| c["call"]["fn"] == fun)
        .collect()
}

/// A fresh folder for one test's library roots.
pub fn base_dir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-dispatch-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the test folder");
    dir
}

pub fn str_of(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

pub fn i64_of(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

pub fn u32_of(v: &Value) -> u32 {
    v.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or_else(|| panic!("not a u32: {v}"))
}

pub fn u32s(v: &Value) -> Vec<u32> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(u32_of)
        .collect()
}

pub fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(str_of)
        .collect()
}

pub fn opt_u32(v: &Value) -> Option<u32> {
    (!v.is_null()).then(|| u32_of(v))
}

/// A Go `planner.Pick` as the generator writes it (`odPickJSON`).
pub fn pick(v: &Value) -> Pick {
    let r = &v["release"];
    let matched = Match {
        episodes: v["match_episodes"].as_array().map(|a| Episodes {
            first: a[0].as_f64().expect("first"),
            last: a[1].as_f64().expect("last"),
        }),
        ..Match::default()
    };
    Pick {
        series_id: i64_of(&v["series_id"]),
        series_title: str_of(&v["series_title"]),
        episodes: u32s(&v["episodes"]),
        batch: v["batch"].as_bool().expect("batch"),
        release: source::Release {
            source: str_of(&r["source"]),
            info_hash: str_of(&r["infohash"]),
            title: str_of(&r["title"]),
            link: str_of(&r["link"]),
            view_url: str_of(&r["view_url"]),
            size: i64_of(&r["size"]),
            seeders: i64_of(&r["seeders"]),
            ..source::Release::default()
        },
        info: Info {
            group: str_of(&v["group"]),
            ..Info::default()
        },
        matched,
        reasons: strings(&v["reasons"]),
    }
}

/// `/library` and below moved to `root`; other paths as they are.
pub fn to_local(p: &str, root: &str) -> String {
    match p.strip_prefix(GO_ROOT) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{root}{rest}"),
        _ => p.to_owned(),
    }
}

/// `root` in a text back to `/library`.
pub fn to_go(s: &str, root: &str) -> String {
    crate::common::go_text(s, root, GO_ROOT)
}

fn client_state(s: &str) -> State {
    match s {
        "queued" => State::Queued,
        "downloading" => State::Downloading,
        "completed" => State::Completed,
        "stalled" => State::Stalled,
        "failed" => State::Failed,
        other => panic!("unknown client state {other:?}"),
    }
}

fn state_name(s: State) -> &'static str {
    match s {
        State::Queued => "queued",
        State::Downloading => "downloading",
        State::Completed => "completed",
        State::Stalled => "stalled",
        State::Failed => "failed",
    }
}

/// Whether Go's client lists the torrent: it carries the tag `mimamori` (ours).
fn ours(t: &Value) -> bool {
    strings(&t["tags"]).iter().any(|g| g == "mimamori")
}

/// Go's `seriesFromTags`: the first `mimamori-<id>` tag with an id above 0.
fn series_of(t: &Value) -> Option<i64> {
    strings(&t["tags"]).iter().find_map(|g| {
        g.strip_prefix("mimamori-")?
            .parse::<i64>()
            .ok()
            .filter(|&id| id > 0)
    })
}

/// A torrent of Go's fake client as the engine lists it; `None` when it is not ours.
pub fn torrent(t: &Value, root: &str) -> Option<TorrentStatus> {
    if !ours(t) {
        return None;
    }
    let series_id = series_of(t);
    Some(TorrentStatus {
        hash: str_of(&t["hash"]).to_lowercase(),
        name: str_of(&t["name"]),
        series_id,
        save_path: to_local(&str_of(&t["save_path"]), root),
        content_path: to_local(&str_of(&t["content_path"]), root),
        state: client_state(t["state"].as_str().expect("state")),
        client_state: str_of(&t["client_state"]),
        progress: t["progress"].as_f64().expect("progress"),
        stopped: t["stopped"].as_bool().expect("stopped"),
        seeds: u32_of(&t["seeds"]),
        peers: 0,
        have_bytes: t["downloaded"].as_u64().expect("downloaded"),
        total_bytes: 0,
        uploaded: 0,
        down_bps: 0,
        up_bps: 0,
        error: str_of(&t["error"]),
    })
}

/// One case's world, built before any call.
pub struct World {
    pub st: Store,
    pub engine: FakeEngine,
    pub guard: Option<Guard>,
    pub opts: Options,
    /// The temporary library root.
    pub root: String,
    /// Lower-cased hashes of the seed's downloads rows.
    pub known: Vec<String>,
}

impl World {
    /// The store, engine, guard and options of `case`; `dir` is this case's own empty folder.
    pub fn new(case: &Value, dir: &Path) -> World {
        let call = &case["call"];
        let root_dir = dir.join("lib");
        std::fs::create_dir_all(&root_dir).expect("create the library root");
        let root = root_dir.display().to_string();
        assert!(
            !root.contains(GO_ROOT),
            "the temporary root {root} must not contain {GO_ROOT}"
        );
        let st = common::seeded(case);
        reroot(st.conn(), GO_ROOT, &root);
        let engine = FakeEngine::new();
        let client = &call["client"];
        for t in client["torrents"].as_array().expect("torrents") {
            if let Some(t) = torrent(t, &root) {
                engine.set(t);
            }
        }
        for (key, op) in [
            ("list_error", Op::List),
            ("add_error", Op::Add),
            ("remove_error", Op::Remove),
        ] {
            let text = str_of(&client[key]);
            if !text.is_empty() {
                engine.fail(op, Some(text));
            }
        }
        for (hash, text) in client["add_errors"].as_object().expect("add_errors") {
            engine.fail_add(hash, Some(str_of(text)));
        }
        for hash in strings(&client["refused"]) {
            engine.refuse(&hash, true);
        }
        let known = case["seed"]["downloads"]
            .as_array()
            .map_or_else(Vec::new, |rows| {
                rows.iter()
                    .map(|r| str_of(&r["infohash"]).to_lowercase())
                    .collect()
            });
        let now = u64::try_from(i64_of(&call["now"])).expect("now");
        let o = &call["options"];
        let opts = Options {
            queue: o["queue"].as_bool().expect("queue"),
            approval_expiry: i64_of(&o["approval_expiry"]),
            stall_timeout: i64_of(&o["stall_timeout"]),
            folder_template: str_of(&o["folder_template"]),
            now: Arc::new(move || Duration::from_secs(now)),
        };
        World {
            st,
            engine,
            guard: guard(&call["space"]),
            opts,
            root,
            known,
        }
    }

    /// The store's text back under `/library`, ready for `compare_tables`.
    pub fn unroot(&self) {
        reroot(self.st.conn(), &self.root, GO_ROOT);
    }

    /// The engine calls of the call in Go's shape (`want.client_calls`).
    pub fn calls(&self) -> Value {
        Value::Array(
            self.engine
                .calls()
                .iter()
                .map(|c| match c {
                    Call::Add(r) => json!({
                        "op": "add",
                        "hash": r.info_hash.to_lowercase(),
                        "link": match &r.source {
                            Source::Link(l) => l.clone(),
                            Source::File(_) => "<a .torrent file>".to_owned(),
                        },
                        "save_path": to_go(&r.save_path.display().to_string(), &self.root),
                        "stopped": r.paused,
                        "series_id": r.series_id,
                        "reuse_files": r.reuse_files,
                    }),
                    Call::List => json!({"op": "list"}),
                    Call::Remove { hash, delete_files } => json!({
                        "op": "remove", "hash": hash.to_lowercase(), "delete_files": delete_files,
                    }),
                    other => json!({"op": format!("{other:?}")}),
                })
                .collect(),
        )
    }

    /// The torrents after the call in the compared shape (`want.client_after`).
    pub fn after(&self) -> Value {
        Value::Array(
            self.engine
                .torrents()
                .iter()
                .map(|t| {
                    json!({
                        "hash": t.hash.to_lowercase(), "name": t.name, "state": state_name(t.state),
                        "save_path": to_go(&t.save_path, &self.root), "stopped": t.stopped,
                        "series_id": t.series_id, "progress": t.progress,
                        "error": to_go(&t.error, &self.root), "refused": t.client_state == CLIENT_STATE_REFUSED,
                    })
                })
                .collect(),
        )
    }

    /// Every table against Go's, SQLite's texts scrubbed (`scrub`); mismatch lines.
    pub fn compare_tables(&self, case: &Value) -> Vec<String> {
        self.unroot();
        let mut out = Vec::new();
        for table in TABLES {
            let mut got = common::dump(self.st.conn(), table, &[]);
            let mut want = common::want_rows(case, table, &[]);
            if matches!(table, "episode_state" | "episode_history") {
                retitle_rows(case, table, &mut want);
            }
            got.iter_mut().for_each(scrub);
            want.iter_mut().for_each(scrub);
            let (got, want) = (common::sorted(got), common::sorted(want));
            if got != want {
                out.push(format!(
                    "{}: table {table}:\n  got  {}\n  want {}",
                    case["name"],
                    Value::Array(got),
                    Value::Array(want)
                ));
            }
        }
        out
    }
}

/// Every text column of every table: `from` replaced by `to`.
fn reroot(c: &Connection, from: &str, to: &str) {
    for table in TABLES {
        let cols: Vec<String> = c
            .prepare(&format!("PRAGMA table_info({table})"))
            .expect("table_info")
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .expect("table_info rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("columns")
            .into_iter()
            .filter(|(_, ty)| ty.eq_ignore_ascii_case("TEXT"))
            .map(|(name, _)| name)
            .collect();
        for col in cols {
            c.execute(
                &format!(
                    "UPDATE {table} SET {col} = {} WHERE instr({col}, ?1) > 0",
                    if cfg!(windows) && to == GO_ROOT {
                        format!("replace(replace({col}, ?1, ?2), '\\', '/')")
                    } else {
                        format!("replace({col}, ?1, ?2)")
                    }
                ),
                [from, to],
            )
            .unwrap_or_else(|e| panic!("reroot {table}.{col}: {e}"));
        }
    }
}

/// The text after `queue for approval: ` is SQLite's own error (Go's driver and rusqlite word
/// it differently): cut it off, in a plain text or a JSON text holding it.
pub fn scrub_text(s: &str) -> String {
    const WRAP: &str = "queue for approval: ";
    let Some(i) = s.find(WRAP) else {
        return s.to_owned();
    };
    let start = i + WRAP.len();
    let end = s[start..].find('"').map_or(s.len(), |j| start + j);
    format!("{}<sqlite error>{}", &s[..start], &s[end..])
}

/// `scrub_text` on every string in `v`.
pub fn scrub(v: &mut Value) {
    match v {
        Value::String(s) => *s = scrub_text(s),
        Value::Array(a) => a.iter_mut().for_each(scrub),
        Value::Object(o) => o.values_mut().for_each(scrub),
        _ => {}
    }
}

/// Go's `call.space` as a guard with the free space injected (null: no guard).
pub fn guard(space: &Value) -> Option<Guard> {
    if space.is_null() {
        return None;
    }
    let mut dirs = Vec::new();
    let mut free: BTreeMap<PathBuf, Result<u64, String>> = BTreeMap::new();
    for d in space["dirs"].as_array().expect("dirs") {
        let p = PathBuf::from(str_of(&d["path"]));
        let err = str_of(&d["error"]);
        let f = if err.is_empty() {
            Ok(d["free"].as_u64().expect("free"))
        } else {
            Err(err)
        };
        dirs.push(p.clone());
        free.insert(p, f);
    }
    Some(Guard {
        min: space["min"].as_u64().expect("min"),
        dirs,
        free: Arc::new(move |p: &Path| match free.get(p) {
            Some(Ok(n)) => Ok(*n),
            Some(Err(e)) => Err(std::io::Error::other(e.clone())),
            None => Ok(0),
        }),
    })
}

/// Go's client calls with the fields both sides have; `known` are the seed's download hashes.
pub fn want_calls(case: &Value, known: &[String]) -> Value {
    Value::Array(
        case["want"]["client_calls"]
            .as_array()
            .expect("client_calls")
            .iter()
            .map(|c| match c["op"].as_str().expect("op") {
                "add" => {
                    let hash = str_of(&c["hash"]).to_lowercase();
                    let series = series_of(c);
                    json!({
                        "op": "add", "reuse_files": known.contains(&hash), "hash": hash,
                        "link": c["link"], "save_path": c["save_path"], "stopped": c["stopped"],
                        "series_id": series,
                    })
                }
                "list" => json!({"op": "list"}),
                "remove" => json!({
                    "op": "remove", "hash": str_of(&c["hash"]).to_lowercase(),
                    "delete_files": c["delete_files"],
                }),
                other => panic!("unknown client call {other}"),
            })
            .collect(),
    )
}

/// Go's torrents after the call that are ours, in the compared shape.
pub fn want_after(case: &Value) -> Value {
    let mut ts: Vec<Value> = case["want"]["client_after"]
        .as_array()
        .expect("client_after")
        .iter()
        .filter(|t| ours(t))
        .map(|t| {
            let series = series_of(t);
            json!({
                "hash": str_of(&t["hash"]).to_lowercase(), "name": t["name"], "state": t["state"],
                "save_path": t["save_path"], "stopped": t["stopped"], "series_id": series,
                "progress": t["progress"].as_f64().expect("progress"), "error": t["error"],
                "refused": t["client_state"] == "refused",
            })
        })
        .collect();
    ts.sort_by_cached_key(|t| t["hash"].as_str().unwrap_or("").to_owned());
    Value::Array(ts)
}

/// A dispatch entry in Go's shape (`odEntryJSON`).
pub fn entry_json(e: &Entry, root: &str) -> Value {
    let mut v = json!({
        "action": e.action.as_str(),
        "approval_id": e.approval_id.unwrap_or(0),
        "error": e.err.clone().unwrap_or_default(),
        "hash": e.info_hash,
        "save_path": to_go(&e.save_path, root),
    });
    scrub(&mut v);
    v
}

/// Ledger transitions in Go's shape (`odLedgerJSON`).
pub fn ledger_json(ts: &[Transition]) -> Value {
    Value::Array(
        ts.iter()
            .map(|t| {
                json!({
                    "series_id": t.series_id, "episode": t.episode,
                    "from": t.from.map_or("", |s| s.as_str()), "to": t.to.as_str(),
                    "actor": t.actor, "reason": t.reason, "download_id": t.download_id,
                    "local_file_id": t.local_file_id, "local_path": t.local_path, "at": t.at,
                })
            })
            .collect(),
    )
}

/// `a` and `b` as JSON with every number as f64 and SQLite texts scrubbed.
pub fn same(a: &Value, b: &Value) -> bool {
    let (mut a, mut b) = (common::norm(a), common::norm(b));
    scrub(&mut a);
    scrub(&mut b);
    a == b
}

/// `GO_ONLY[6]`: Go's approvals rows of the seed whose hash has no seed `releases` row, as
/// (hash, title). The harness turns each into a `releases` row (`common::fold_approvals`).
fn approval_only(case: &Value) -> Vec<(String, String)> {
    let seed = &case["seed"];
    let released: Vec<&str> = seed["releases"].as_array().map_or_else(Vec::new, |rs| {
        rs.iter().filter_map(|r| r["infohash"].as_str()).collect()
    });
    seed["approvals"].as_array().map_or_else(Vec::new, |rs| {
        rs.iter()
            .filter_map(|a| Some((a["infohash"].as_str()?, a["title"].as_str()?)))
            .filter(|(h, t)| !t.is_empty() && !released.contains(h))
            .map(|(h, t)| (h.to_owned(), t.to_owned()))
            .collect()
    })
}

/// `text` with each whole `torrent <hash>` of `titles` (Go's `facts.title` without a title)
/// replaced by the hash's title.
fn retitle_text(text: &str, titles: &[(String, String)]) -> String {
    let mut s = text.to_owned();
    for (hash, title) in titles {
        let needle = format!("torrent {hash}");
        let mut from = 0;
        while let Some(i) = s[from..].find(&needle).map(|i| from + i) {
            let end = i + needle.len();
            if s[end..].starts_with(|c: char| c.is_ascii_alphanumeric()) {
                from = end;
                continue;
            }
            s.replace_range(i..end, title);
            from = i + title.len();
        }
    }
    s
}

/// `GO_ONLY[6]` on one row's or transition's `reason`.
fn retitle(v: &mut Value, titles: &[(String, String)]) {
    if let Some(r) = v.get_mut("reason")
        && let Some(s) = r.as_str()
    {
        *r = Value::from(retitle_text(s, titles));
    }
}

/// `GO_ONLY[6]` on Go's `table` rows after the call: only the rows the call wrote (a row equal to
/// a seed row is the seed's, kept as Go wrote it).
fn retitle_rows(case: &Value, table: &str, rows: &mut [Value]) {
    let titles = approval_only(case);
    if titles.is_empty() {
        return;
    }
    let seed: Vec<Value> = case["seed"][table]
        .as_array()
        .map_or_else(Vec::new, |rs| rs.iter().map(common::normalize).collect());
    for r in rows.iter_mut().filter(|r| !seed.contains(r)) {
        retitle(r, &titles);
    }
}

/// A mismatch line when `got` differs from `want`. Go's ledger transitions of a report (`want`
/// with a `ledger`) are all the call's own: `GO_ONLY[6]` applies to each.
pub fn check(out: &mut Vec<String>, case: &Value, what: &str, got: &Value, want: &Value) {
    let titles = approval_only(case);
    let mut want = want.clone();
    if !titles.is_empty()
        && let Some(ts) = want.get_mut("ledger").and_then(Value::as_array_mut)
    {
        for t in ts {
            retitle(t, &titles);
        }
    }
    let want = &want;
    if !same(got, want) {
        out.push(format!(
            "{}: {what}:\n  got  {got}\n  want {want}",
            case["name"]
        ));
    }
}

/// The client calls, the torrents after the call and every table of `w` against `case`.
pub fn check_world(out: &mut Vec<String>, case: &Value, w: &World) {
    check(
        out,
        case,
        "client calls",
        &w.calls(),
        &want_calls(case, &w.known),
    );
    check(out, case, "client after", &w.after(), &want_after(case));
    out.extend(w.compare_tables(case));
}
