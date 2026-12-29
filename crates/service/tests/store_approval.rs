//! Port step 9 (#109): the approval service (`mimamori_service::approval`), ported from
//! mimamori v0.1.0 `internal/approval` (`approval.go`). Every case of
//! `testdata/go-oracle/store_approval.json` must give what Go gave: the result or the error
//! text, the engine calls in order, the engine's torrents after the call, and every table.
//!
//! Translation of a case:
//! - Go's fake client (`call.client`) becomes a `FakeEngine`: its torrents tagged `mimamori`
//!   (`set`), `list_error`/`add_error`/`remove_error` (`fail`), `add_errors` (`fail_add`).
//! - The library root `/library` is a fresh temporary folder (the dispatcher creates series
//!   folders in it); every text the port writes (results, errors, engine calls, store columns)
//!   is compared with that folder written as `/library`, as the generator did.
//! - `call.config`: `min_free_space` is the guard's threshold (0: off) over the library root,
//!   whose free space is unreadable when `library_readable` is false; `mode` "approve" is
//!   `Options::queue`; `folder_template` the folder template.
//! - A reject mode is parsed by the caller (`parse_reject_mode`) before the call; for
//!   `decide_all` rejecting with an unknown mode Go expired the overdue picks first, so the
//!   test calls `expire` before it reports the mode's error.
//!
//! Intended differences from Go, and only these (`GO_ONLY`):
//! - Tags and category become `series_id`: an add's `mimamori-<id>` tag is its `series_id`, and
//!   every engine torrent is the app's. Go's `List("mimamori")` never saw a torrent without the
//!   tag, so such torrents are left out of the engine and of `client_after`.
//! - A series folder outside the library root (`edge/series folder outside root`): desktop
//!   folders are relative to a library root (decision 2026-12-17-51), so the case cannot be
//!   seeded and is skipped.
//! - A download whose hash has a Go approvals row but no Go releases row (#130): the desktop
//!   keeps an approval's release in `releases`, so a reason the call writes in `episode_state`
//!   or `episode_history` names the approval's title where Go's says `torrent <hash>`
//!   (`retitle_rows`); in the app a pending approval always has its releases row.
//! - A seen release stays in the desktop's catalog (#130): the `releases` rows the harness
//!   derived from the seed's approvals are still there after `expire` purges a decided
//!   approval (`want_releases`).
//! - One infohash is one release: approvals keep no release copy and read `releases` joined
//!   case-insensitively by infohash, so a seed with two approvals of one hash (any case) whose
//!   release fields differ cannot be stored; such cases are skipped (`one_hash_two_releases`).

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::engine_fake::{Call, FakeEngine, Op};
use mimamori_core::ledger::EpisodeState;
use mimamori_service::approval::{self, Batch, Outcome, RejectMode, Service};
use mimamori_service::diskguard::{Free, Guard};
use mimamori_service::dispatch::{self, Entry};
use mimamori_service::engine::{Source, State, TorrentStatus};
use mimamori_service::ledger;
use mimamori_service::store::{self, Approval, Store};
use serde_json::{Value, json};

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 5] = [
    "tags and category become series_id; torrents without the mimamori tag are not the app's",
    "a series folder outside the library root cannot exist (edge/series folder outside root)",
    "a download whose hash has a Go approvals row but no Go releases row: the desktop keeps an approval's release in `releases` (#130), so a reason the call writes names the approval's title where Go's says `torrent <hash>` (`retitle_rows`); in the app a pending approval always has its releases row",
    "the desktop keeps a seen release in its catalog (#130): the releases rows derived from the seed's approvals stay after the approval expires or is decided and purged (`want_releases`)",
    "one infohash is one release: approvals keep no release copy and read `releases` joined case-insensitively by infohash, so a seed with two approvals of the same hash (any case) but differing release fields (title, link, view_url, source, grp, size, seeders, batch) is a Go state the desktop cannot store; those cases are skipped (`one_hash_two_releases`)",
];

/// Cases skipped for a `GO_ONLY` reason.
const SKIPPED: [&str; 1] = ["edge/series folder outside root"];

/// How many cases `one_hash_two_releases` skips (`GO_ONLY[4]`).
const ONE_HASH_TWO_RELEASES: usize = 136;

/// The release fields Go's approvals row carried a copy of.
const RELEASE_FIELDS: [&str; 8] = [
    "title", "link", "view_url", "source", "grp", "size", "seeders", "batch",
];

/// `GO_ONLY[4]`: the seed has two approvals of one infohash (any case) whose release fields
/// differ.
fn one_hash_two_releases(case: &Value) -> bool {
    let rows = case["seed"]["approvals"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let hash = |r: &Value| r["infohash"].as_str().unwrap_or("").to_lowercase();
    rows.iter().enumerate().any(|(i, a)| {
        rows[i + 1..]
            .iter()
            .any(|b| hash(a) == hash(b) && RELEASE_FIELDS.iter().any(|&f| a[f] != b[f]))
    })
}

/// The root every Go path is written under.
const GO_ROOT: &str = "/library";

/// One torrent of Go's fake client, translated.
struct Torrent {
    tagged: bool,
    status: TorrentStatus,
}

/// A case, decoded before any call so a shape mismatch shows before the port runs.
struct Case {
    raw: Value,
    name: String,
    func: String,
    now: i64,
    by: String,
    id: i64,
    ids: Vec<i64>,
    mode: String,
    approve: bool,
    min_free: u64,
    readable: bool,
    queue: bool,
    template: String,
    torrents: Vec<Torrent>,
    list_error: String,
    add_error: String,
    add_errors: BTreeMap<String, String>,
    remove_error: String,
    want_error: String,
    want_result: Value,
    want_calls: Vec<Value>,
    want_after: Vec<Value>,
}

fn text(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn state_of(s: &str) -> State {
    match s {
        "queued" => State::Queued,
        "downloading" => State::Downloading,
        "completed" => State::Completed,
        "stalled" => State::Stalled,
        "failed" => State::Failed,
        other => panic!("unknown torrent state {other:?}"),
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

/// The series of Go's `mimamori-<id>` tag.
fn series_of(tags: &[Value]) -> Option<i64> {
    tags.iter()
        .filter_map(Value::as_str)
        .find_map(|t| t.strip_prefix("mimamori-")?.parse().ok())
}

fn torrent(v: &Value) -> Torrent {
    let tags = v["tags"].as_array().expect("tags");
    Torrent {
        tagged: tags.iter().any(|t| t == "mimamori"),
        status: TorrentStatus {
            hash: text(&v["hash"]),
            name: text(&v["name"]),
            series_id: series_of(tags),
            save_path: text(&v["save_path"]),
            content_path: text(&v["content_path"]),
            state: state_of(v["state"].as_str().expect("state")),
            client_state: text(&v["client_state"]),
            progress: v["progress"].as_f64().expect("progress"),
            stopped: v["stopped"].as_bool().expect("stopped"),
            seeds: u32::try_from(int(&v["seeds"])).expect("seeds"),
            peers: 0,
            have_bytes: u64::try_from(int(&v["downloaded"])).expect("downloaded"),
            total_bytes: 0,
            uploaded: 0,
            down_bps: 0,
            up_bps: 0,
            error: text(&v["error"]),
        },
    }
}

/// A torrent as compared: Go's fake leaves `client_state` empty on what it adds, so only a
/// refusal or an error state is compared.
fn torrent_json(t: &TorrentStatus) -> Value {
    let client_state = match t.client_state.as_str() {
        s @ ("refused" | "error") => s,
        _ => "",
    };
    json!({
        "hash": t.hash.to_lowercase(), "name": t.name, "state": state_name(t.state),
        "save_path": t.save_path, "stopped": t.stopped, "series_id": t.series_id,
        "error": t.error, "progress": t.progress, "client_state": client_state,
    })
}

fn decode(raw: &Value) -> Case {
    let call = &raw["call"];
    let cfg = &call["config"];
    let client = &call["client"];
    let want = &raw["want"];
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    Case {
        raw: raw.clone(),
        name: text(&raw["name"]),
        func: text(&call["fn"]),
        now: int(&call["now"]),
        by: call["by"].as_str().unwrap_or("").to_owned(),
        id: call["id"].as_i64().unwrap_or(0),
        ids: list(&call["ids"]).iter().map(int).collect(),
        mode: call["mode"].as_str().unwrap_or("").to_owned(),
        approve: call["approve"].as_bool().unwrap_or(false),
        min_free: cfg["min_free_space"].as_u64().expect("min_free_space"),
        readable: cfg["library_readable"].as_bool().expect("library_readable"),
        queue: match cfg["mode"].as_str().expect("mode") {
            "approve" => true,
            "auto" => false,
            other => panic!("unknown mode {other:?}"),
        },
        template: text(&cfg["folder_template"]),
        torrents: list(&client["torrents"]).iter().map(torrent).collect(),
        list_error: text(&client["list_error"]),
        add_error: text(&client["add_error"]),
        add_errors: client["add_errors"]
            .as_object()
            .expect("add_errors")
            .iter()
            .map(|(h, e)| (h.to_lowercase(), text(e)))
            .collect(),
        remove_error: text(&client["remove_error"]),
        want_error: text(&want["error"]),
        want_result: want["result"].clone(),
        want_calls: list(&want["client_calls"]),
        want_after: list(&want["client_after"])
            .iter()
            .map(torrent)
            .filter(|t| t.tagged)
            .map(|t| torrent_json(&t.status))
            .collect(),
    }
}

/// `s` with the temporary root written as Go's `/library`.
fn unroot(s: &str, root: &Path) -> String {
    common::go_text(s, &root.display().to_string(), GO_ROOT)
}

fn approval_json(a: &Approval) -> Value {
    json!({
        "id": a.id, "series_id": a.series_id, "infohash": a.info_hash, "title": a.title,
        "link": a.link, "view_url": a.view_url, "source": a.source, "group": a.group,
        "size": a.size, "seeders": a.seeders, "batch": a.batch, "episodes": a.episodes,
        "ep_from": a.ep_from, "ep_to": a.ep_to, "reasons": a.reasons,
        "run_id": a.run_id.unwrap_or(0), "status": a.status.as_str(),
        "created_at": a.created_at, "expires_at": a.expires_at,
        "decided_at": a.decided_at.unwrap_or(0), "decided_by": a.decided_by, "note": a.note,
    })
}

fn entry_json(e: &Entry, root: &Path) -> Value {
    json!({
        "action": e.action.as_str(),
        "save_path": unroot(&e.save_path, root),
        "error": unroot(e.err.as_deref().unwrap_or(""), root),
        "approval_id": e.approval_id.unwrap_or(0),
    })
}

fn outcome_json(o: &Outcome, root: &Path) -> Value {
    json!({
        "approval": approval_json(&o.approval),
        "entry": o.entry.as_ref().map_or(Value::Null, |e| entry_json(e, root)),
    })
}

fn batch_json(b: &Batch, root: &Path) -> Value {
    json!({
        "done": b.done.iter().map(|o| outcome_json(o, root)).collect::<Vec<_>>(),
        "failed": b.failed.iter()
            .map(|f| json!({"id": f.id, "error": unroot(&f.err, root)}))
            .collect::<Vec<_>>(),
    })
}

/// Go writes an empty batch list as null.
fn want_result(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        for k in ["done", "failed"] {
            if o.get(k).is_some_and(Value::is_null) {
                o.insert(k.to_owned(), json!([]));
            }
        }
    }
    common::norm(&v)
}

fn call_json(c: &Call, root: &Path) -> Value {
    match c {
        Call::Add(r) => {
            let link = match &r.source {
                Source::Link(l) => l.clone(),
                Source::File(_) => String::new(),
            };
            let tags = r.series_id.map_or_else(
                || json!(["mimamori"]),
                |id| json!(["mimamori", format!("mimamori-{id}")]),
            );
            json!({
                "op": "add", "hash": r.info_hash.to_lowercase(), "link": link,
                "save_path": unroot(&r.save_path.display().to_string(), root), "tags": tags,
                "category": "anime", "stopped": r.paused,
            })
        }
        Call::List => json!({"op": "list", "tag": "mimamori"}),
        Call::Remove { hash, delete_files } => {
            json!({"op": "remove", "hash": hash.to_lowercase(), "delete_files": delete_files})
        }
        other => json!({"op": format!("{other:?}")}),
    }
}

fn want_call(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(h) = v.get("hash").and_then(Value::as_str) {
        let h = h.to_lowercase();
        v["hash"] = Value::from(h);
    }
    v
}

/// Writes the temporary root as `/library` in every text column of the store.
fn unroot_store(c: &rusqlite::Connection, root: &Path) {
    let root = root.display().to_string();
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .expect("tables")
        .query_map([], |r| r.get(0))
        .expect("tables")
        .collect::<Result<_, _>>()
        .expect("tables");
    for t in tables {
        let cols: Vec<(String, String)> = c
            .prepare(&format!("PRAGMA table_info({t})"))
            .expect("columns")
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
            .expect("columns")
            .collect::<Result<_, _>>()
            .expect("columns");
        for (col, ty) in cols.into_iter().filter(|(_, ty)| ty == "TEXT") {
            let _ = ty;
            c.execute(
                &format!(
                    "UPDATE {t} SET {col} = {} WHERE instr({col}, ?1) > 0",
                    if cfg!(windows) {
                        format!("replace(replace({col}, ?1, ?2), '\\', '/')")
                    } else {
                        format!("replace({col}, ?1, ?2)")
                    }
                ),
                [root.as_str(), GO_ROOT],
            )
            .expect("unroot");
        }
    }
}

/// `GO_ONLY[2]`: Go's approvals rows of the seed whose hash has no seed `releases` row, as
/// (hash, title). The harness turns each into a `releases` row (`common::to_desktop`).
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

/// `text` with each whole `torrent <hash>` of `titles` (Go's reason without a title) replaced
/// by the hash's title.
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

/// `GO_ONLY[2]` on Go's `table` rows after the call: only the reasons the call wrote. A row equal
/// to a seed row is the seed's, and an `episode_state` row that kept its seed row's reason (only
/// its download moved) kept the seed's text: both stay as Go wrote them.
fn retitle_rows(case: &Value, table: &str, rows: &mut [Value]) {
    let titles = approval_only(case);
    if titles.is_empty() {
        return;
    }
    let seed: Vec<Value> = case["seed"][table]
        .as_array()
        .map_or_else(Vec::new, |rs| rs.iter().map(common::normalize).collect());
    let kept = |r: &Value| {
        table == "episode_state"
            && seed.iter().any(|s| {
                ["series_id", "episode", "reason"]
                    .iter()
                    .all(|k| s[k] == r[k])
            })
    };
    for r in rows.iter_mut().filter(|r| !seed.contains(r) && !kept(r)) {
        if let Some(reason) = r.get_mut("reason")
            && let Some(s) = reason.as_str()
        {
            *reason = Value::from(retitle_text(s, &titles));
        }
    }
}

/// `GO_ONLY[3]`: Go's `releases` after the call plus each row the harness derived from the
/// seed's approvals whose hash is not there yet, normalised like `common::dump`.
fn want_releases(case: &Value, masked: &[String]) -> Vec<Value> {
    let mut derived = serde_json::Map::new();
    derived.insert("approvals".into(), case["seed"]["approvals"].clone());
    common::to_desktop(&mut derived);
    let derived = derived
        .remove("releases")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let mut state = common::want_state(case);
    common::add_releases(&mut state, derived);
    let mut rows: Vec<Value> = state
        .get("releases")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| a.iter().map(common::normalize).collect());
    common::mask_rows("releases", &mut rows, masked);
    common::sorted(rows)
}

/// `common::compare_tables` with `GO_ONLY[2]` and `GO_ONLY[3]` applied to Go's side.
fn compare_tables(c: &rusqlite::Connection, case: &Value, masked: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for table in common::TABLES {
        let got = common::dump(c, table, masked);
        let want = match table {
            "releases" => want_releases(case, masked),
            "episode_state" | "episode_history" => {
                let mut want = common::want_rows(case, table, masked);
                retitle_rows(case, table, &mut want);
                common::sorted(want)
            }
            _ => common::want_rows(case, table, masked),
        };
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

/// Runs the case's call; returns the result (null on an error) and the error text.
fn call(svc: &Service<'_>, st: &mut Store, c: &Case, root: &Path) -> (Value, String) {
    let one = |r: Result<Outcome, approval::Error>| match r {
        Ok(o) => (outcome_json(&o, root), String::new()),
        Err(e) => (Value::Null, unroot(&e.to_string(), root)),
    };
    let many = |r: Result<Batch, approval::Error>| match r {
        Ok(b) => (batch_json(&b, root), String::new()),
        Err(e) => (Value::Null, unroot(&e.to_string(), root)),
    };
    let mode = approval::parse_reject_mode(&c.mode);
    match c.func.as_str() {
        "approve" => one(svc.approve(st, c.id, &c.by)),
        "reject" => match mode {
            Ok(m) => one(svc.reject(st, c.id, &c.by, m)),
            Err(e) => (Value::Null, e.to_string()),
        },
        "approve_all" => many(svc.approve_all(st, &c.by, &c.ids)),
        "reject_all" => match mode {
            Ok(m) => many(svc.reject_all(st, &c.by, m, &c.ids)),
            Err(e) => (Value::Null, e.to_string()),
        },
        "decide_all" => match (c.approve, mode) {
            (true, m) => {
                many(svc.decide_all(st, true, &c.by, m.unwrap_or(RejectMode::Block), &c.ids))
            }
            (false, Ok(m)) => many(svc.decide_all(st, false, &c.by, m, &c.ids)),
            (false, Err(e)) => {
                // Go's DecideAll expired the overdue picks before RejectAll read the mode.
                svc.expire(st).expect("expire before the mode error");
                (Value::Null, e.to_string())
            }
        },
        "expire" => match svc.expire(st) {
            Ok(n) => (json!({"expired": n}), String::new()),
            Err(e) => (Value::Null, e.to_string()),
        },
        other => panic!("unknown fn {other:?}"),
    }
}

fn fresh_root(i: usize) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-approval-{}-{i}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the library root");
    dir
}

fn run_case(c: &Case, i: usize, masked: &[String]) -> Vec<String> {
    let root = fresh_root(i);
    let mut st = common::seeded(&c.raw);
    st.conn()
        .execute(
            "UPDATE library_roots SET path = ?1",
            [root.display().to_string()],
        )
        .expect("move the root");
    let eng = FakeEngine::new();
    for t in c.torrents.iter().filter(|t| t.tagged) {
        eng.set(t.status.clone());
    }
    for (op, e) in [
        (Op::List, &c.list_error),
        (Op::Add, &c.add_error),
        (Op::Remove, &c.remove_error),
    ] {
        if !e.is_empty() {
            eng.fail(op, Some(e.clone()));
        }
    }
    for (h, e) in &c.add_errors {
        eng.fail_add(h, Some(e.clone()));
    }
    let free: Free = if c.readable {
        Arc::new(|_: &Path| Ok(1 << 50))
    } else {
        Arc::new(|_: &Path| Err(std::io::Error::other("the library is not mounted")))
    };
    let guard = Guard {
        min: c.min_free,
        dirs: vec![root.clone()],
        free,
    };
    let now = c.now;
    let opts = dispatch::Options {
        queue: c.queue,
        approval_expiry: dispatch::DEFAULT_APPROVAL_EXPIRY,
        stall_timeout: dispatch::DEFAULT_STALL_TIMEOUT,
        folder_template: c.template.clone(),
        now: Arc::new(move || Duration::from_secs(u64::try_from(now).expect("now"))),
    };
    let svc = Service {
        engine: &eng,
        guard: Some(&guard),
        opts,
    };
    let (got, err) = call(&svc, &mut st, c, &root);
    let mut out = Vec::new();
    if err != c.want_error {
        out.push(format!(
            "{}: error\n  got  {err:?}\n  want {:?}",
            c.name, c.want_error
        ));
    }
    if common::norm(&got) != want_result(&c.want_result) {
        out.push(format!(
            "{}: result\n  got  {got}\n  want {}",
            c.name, c.want_result
        ));
    }
    let calls: Vec<Value> = eng.calls().iter().map(|k| call_json(k, &root)).collect();
    let want_calls: Vec<Value> = c.want_calls.iter().map(want_call).collect();
    if calls != want_calls {
        out.push(format!(
            "{}: engine calls\n  got  {}\n  want {}",
            c.name,
            Value::Array(calls),
            Value::Array(want_calls)
        ));
    }
    let after: Vec<Value> = eng
        .torrents()
        .iter()
        .map(|t| {
            let mut t = t.clone();
            t.save_path = unroot(&t.save_path, &root);
            t.error = unroot(&t.error, &root);
            torrent_json(&t)
        })
        .collect();
    if common::norm(&Value::Array(after.clone()))
        != common::norm(&Value::Array(c.want_after.clone()))
    {
        out.push(format!(
            "{}: engine torrents after\n  got  {}\n  want {}",
            c.name,
            Value::Array(after),
            Value::Array(c.want_after.clone())
        ));
    }
    unroot_store(st.conn(), &root);
    out.extend(compare_tables(st.conn(), &c.raw, masked));
    let _ = std::fs::remove_dir_all(&root);
    out
}

/// Windows allows no colon in a folder name, and the generator seeded some (`Re:Zero [0]`).
/// The app never makes one: `sanitize_name` drops it.
fn without_colons(v: &mut Value) {
    match v {
        Value::String(s) => {
            for (seeded, allowed) in [
                ("Re:Zero [", "ReZero ["),
                ("Mushoku Tensei: Part 2 [", "Mushoku Tensei Part 2 ["),
            ] {
                *s = s.replace(seeded, allowed);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(without_colons),
        Value::Object(o) => o.values_mut().for_each(without_colons),
        _ => {}
    }
}

#[test]
fn approval_matches_go() {
    assert_eq!(GO_ONLY.len(), 5);
    let mut file = common::oracle("store_approval.json");
    if cfg!(windows) {
        without_colons(&mut file);
    }
    let masked = common::masked(&file);
    let all: Vec<Case> = common::cases(&file).iter().map(decode).collect();
    assert!(all.len() >= 611, "{} cases, want at least 611", all.len());
    let named: Vec<&Case> = all
        .iter()
        .filter(|c| !SKIPPED.contains(&c.name.as_str()))
        .collect();
    assert_eq!(
        all.len() - named.len(),
        SKIPPED.len(),
        "a skipped case is gone"
    );
    let cases: Vec<&Case> = named
        .iter()
        .copied()
        .filter(|c| !one_hash_two_releases(&c.raw))
        .collect();
    assert_eq!(
        named.len() - cases.len(),
        ONE_HASH_TWO_RELEASES,
        "cases with one hash and two releases (GO_ONLY[4])"
    );
    println!(
        "approval: {} compared, {} skipped by name, {} skipped as one hash with two releases",
        cases.len(),
        SKIPPED.len(),
        ONE_HASH_TWO_RELEASES
    );
    let mut bad = Vec::new();
    for (i, c) in cases.iter().enumerate() {
        bad.extend(run_case(c, i, &masked));
    }
    common::assert_none("approval", &bad, cases.len());
}

#[test]
fn reject_mode_parses_as_go() {
    assert_eq!(
        approval::parse_reject_mode("").ok(),
        Some(RejectMode::Block)
    );
    assert_eq!(
        approval::parse_reject_mode("block").ok(),
        Some(RejectMode::Block)
    );
    assert_eq!(
        approval::parse_reject_mode("skip").ok(),
        Some(RejectMode::Skip)
    );
    let err = approval::parse_reject_mode("Skip").expect_err("case matters");
    assert_eq!(
        err.to_string(),
        "reject mode must be \"block\" or \"skip\", not \"Skip\""
    );
    assert_eq!(
        approval::Error::NotPending.to_string(),
        "approval: the pick is not pending (decided already, or expired)"
    );
    assert_eq!(
        approval::Error::Store(store::Error::NotFound).to_string(),
        "store: not found"
    );
    assert_eq!(
        approval::Error::Add {
            title: "[Grp] Seven - 03 [1080p]".to_owned(),
            err: "release has no info hash".to_owned()
        }
        .to_string(),
        "add \"[Grp] Seven - 03 [1080p]\": release has no info hash"
    );
}

/// `ledger::set_tx` is `ledger::set` inside the caller's transaction: the same transitions and
/// rows, and nothing written when the transaction rolls back.
#[test]
fn set_tx_is_set_in_a_transaction() {
    let file = common::oracle("store_approval.json");
    let case = common::cases(&file)
        .iter()
        .find(|c| c["name"] == "TestRejectModes/bogus mode")
        .expect("the TestRejectModes seed");
    let eps = [3, 4, 5, 6];
    let dump =
        |st: &Store| ["episode_state", "episode_history"].map(|t| common::dump(st.conn(), t, &[]));
    let mut plain = common::seeded(case);
    let want = ledger::set(
        &mut plain,
        1,
        &eps,
        EpisodeState::Skipped,
        "approval",
        approval::REJECT_REASON,
        100,
    );
    let mut in_tx = common::seeded(case);
    let got = in_tx.transaction(|c| {
        ledger::set_tx(
            c,
            1,
            &eps,
            EpisodeState::Skipped,
            "approval",
            approval::REJECT_REASON,
            100,
        )
    });
    assert_eq!(format!("{got:?}"), format!("{want:?}"));
    assert!(want.is_ok_and(|ts| ts.len() == eps.len()));
    assert_eq!(dump(&in_tx), dump(&plain));

    let mut rolled = common::seeded(case);
    let before = dump(&rolled);
    let r: Result<(), store::Error> = rolled.transaction(|c| {
        ledger::set_tx(
            c,
            1,
            &eps,
            EpisodeState::Skipped,
            "approval",
            approval::REJECT_REASON,
            100,
        )?;
        Err(store::Error::Other("roll back".to_owned()))
    });
    assert!(r.is_err());
    assert_eq!(dump(&rolled), before);
}
