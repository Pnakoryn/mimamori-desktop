//! Cover images (#68, step 7), ported from mimamori v0.1.0 `internal/covers`: `safe_name`,
//! `allowed_url`, `file_of`, `fetch`, `fetch_anilist`, `prune_anilist` and `remove` over a
//! real folder, with a fake image host. Go's `Small` is not ported: the UI scales covers.
//! Every case of
//! `testdata/go-oracle/store_covers.json` must give what Go gave, ask the host for the same
//! paths, leave the same files and every table as Go left them.
//!
//! The host is `{srv}`: the oracle writes the test server's URL so, and the fake `get` here
//! serves the case's `server` replies for URLs under it (a 404 for other paths). A case with
//! `call.allow == "prefix"` allows URLs under `{srv}`, as the Go tests' unexported `fetch`
//! does; `"real"` uses `allowed_url`.
//!
//! Intended differences from Go, and only these:
//! - HTTP is the injected `get` (production: a client that never follows redirects).
//! - `prune_anilist` takes `max_age_secs` and `now` as Unix seconds.
//! - Errors match by kind: `exact` the text, `not_found` an `Io` error of kind `NotFound`,
//!   `prefix` the start of the text, `any` any error.

mod common;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use mimamori_service::covers::{
    self, Error, FetchResult, Reply, allowed_url, fetch, fetch_anilist, file_of, prune_anilist,
    remove, safe_name,
};
use mimamori_service::store::Store;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

/// The calls with the number of oracle cases of each.
const CALLS: [(&str, usize); 7] = [
    ("fetch", 52),
    ("fetch_anilist", 47),
    ("prune_anilist", 7),
    ("remove", 6),
    ("file_of", 8),
    ("safe_name", 19),
    ("allowed_url", 27),
];

/// The oracle's name for the test host.
const SRV: &str = "{srv}";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gen {
    repeat: String,
    n: usize,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Body {
    b64: Option<String>,
    #[serde(rename = "gen")]
    generated: Option<Gen>,
}

impl Body {
    fn bytes(&self) -> Vec<u8> {
        match (&self.b64, &self.generated) {
            (Some(b), None) => STANDARD.decode(b).expect("base64 body"),
            (None, Some(g)) => g.repeat.repeat(g.n).into_bytes(),
            (None, None) => Vec::new(),
            (Some(_), Some(_)) => panic!("a body with b64 and gen"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileIn {
    path: String,
    content: Body,
    mtime: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerReply {
    status: u16,
    content_type: String,
    location: Option<String>,
    body: Body,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    #[serde(rename = "fn")]
    func: String,
    allow: Option<String>,
    dir: Option<String>,
    want: Option<BTreeMap<String, String>>,
    file: Option<String>,
    id: Option<i64>,
    max_age_secs: Option<i64>,
    now: Option<i64>,
    url: Option<String>,
}

#[derive(Deserialize, PartialEq, Eq, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct FileOut {
    path: String,
    size: Option<u64>,
    sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Want {
    result: Value,
    error: Option<String>,
    error_kind: Option<String>,
    error_prefix: Option<String>,
    tables: Map<String, Value>,
    files: Vec<FileOut>,
    requests: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    seed: Value,
    files: Vec<FileIn>,
    server: BTreeMap<String, ServerReply>,
    call: Call,
    want: Want,
}

fn decode(case: &Value) -> Case {
    let c: Case =
        serde_json::from_value(case.clone()).unwrap_or_else(|e| panic!("{}: {e}", case["name"]));
    for f in &c.files {
        assert!(
            !f.path.starts_with('/') && !f.path.split('/').any(|p| p == ".."),
            "{}: file {}",
            c.name,
            f.path
        );
    }
    for f in &c.want.files {
        assert_eq!(
            f.path.ends_with('/'),
            f.sha256.is_none(),
            "{}: only a folder has no digest: {}",
            c.name,
            f.path
        );
    }
    c
}

/// A fresh folder for one case.
fn scratch(n: usize) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let k = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("mimamori-covers-{}-{n}-{k}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("clear scratch");
    }
    fs::create_dir_all(&dir).expect("scratch");
    dir
}

/// Writes the case's files (a path ending in "/" is a folder) with their mtimes.
fn lay_out(root: &Path, files: &[FileIn]) {
    for f in files {
        let p = root.join(&f.path);
        if f.path.ends_with('/') {
            fs::create_dir_all(&p).expect("folder");
            continue;
        }
        fs::create_dir_all(p.parent().expect("parent")).expect("folder");
        fs::write(&p, f.content.bytes()).expect("write file");
        let at =
            UNIX_EPOCH + Duration::from_secs(u64::try_from(f.mtime).expect("mtime after 1970"));
        fs::File::options()
            .write(true)
            .open(&p)
            .and_then(|h| h.set_modified(at))
            .expect("set mtime");
    }
}

/// Every file and folder under `root`, as the oracle lists them, sorted by path.
fn listing(root: &Path) -> Vec<FileOut> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<FileOut>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries {
            let p = e.expect("entry").path();
            let rel = p
                .strip_prefix(root)
                .expect("under root")
                .to_string_lossy()
                .replace('\\', "/");
            if p.is_dir() {
                out.push(FileOut {
                    path: format!("{rel}/"),
                    size: None,
                    sha256: None,
                });
                walk(root, &p, out);
            } else {
                let raw = fs::read(&p).expect("read file");
                out.push(FileOut {
                    path: rel,
                    size: Some(raw.len() as u64),
                    sha256: Some(hex(&Sha256::digest(&raw))),
                });
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// Go's listing against ours: same paths, sizes and digests.
fn check_files(name: &str, got: &[FileOut], want: &[FileOut]) -> Option<String> {
    (got != want).then(|| {
        format!(
            "{name}: files\n  got  {:?}\n  want {:?}",
            got.iter().map(|f| &f.path).collect::<Vec<_>>(),
            want.iter().map(|f| &f.path).collect::<Vec<_>>()
        )
    })
}

fn fetch_json(r: FetchResult) -> Value {
    serde_json::json!({"fetched": r.fetched, "failed": r.failed, "skipped": r.skipped})
}

fn check_error(name: &str, want: &Want, e: &Error) -> Option<String> {
    let text = want.error.as_deref().unwrap_or_default();
    let ok = match want.error_kind.as_deref() {
        Some("exact") => e.to_string() == text,
        Some("not_found") => {
            matches!(e, Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound)
        }
        Some("prefix") => e
            .to_string()
            .starts_with(want.error_prefix.as_deref().expect("error_prefix")),
        Some("any") => true,
        other => return Some(format!("{name}: error {e}, want none ({other:?})")),
    };
    (!ok).then(|| format!("{name}: error {e:?} ({e}), want {text:?}"))
}

/// Makes the case's call on `dir`; a call that reads the store seeds one into `st`.
fn invoke(
    c: &Case,
    dir: &Path,
    get: &covers::Get<'_>,
    allow: &covers::Allow<'_>,
    st: &mut Option<Store>,
) -> Result<Value, Error> {
    let name = c.name.as_str();
    let file = c.call.file.as_deref().unwrap_or_default();
    match c.call.func.as_str() {
        "fetch" => {
            let store = st.insert(common::seeded(&serde_json::json!({
                "name": name, "seed": c.seed,
            })));
            fetch(store.conn(), get, dir, allow).map(fetch_json)
        }
        "fetch_anilist" => {
            let want: BTreeMap<i64, String> = c
                .call
                .want
                .as_ref()
                .expect("want")
                .iter()
                .map(|(k, v)| (k.parse().expect("AniList id"), v.clone()))
                .collect();
            fetch_anilist(get, dir, &want, allow).map(fetch_json)
        }
        "prune_anilist" => prune_anilist(
            dir,
            c.call.max_age_secs.expect("max_age_secs"),
            c.call.now.expect("now"),
        )
        .map(Value::from),
        "remove" => {
            remove(dir, file);
            Ok(Value::Null)
        }
        "file_of" => {
            let found = file_of(dir, c.call.id.expect("id"));
            let ok = found.is_some();
            Ok(serde_json::json!({"name": found.unwrap_or_default(), "ok": ok}))
        }
        "safe_name" => Ok(Value::from(safe_name(file))),
        "allowed_url" => Ok(Value::from(allowed_url(
            c.call.url.as_deref().unwrap_or_default(),
        ))),
        other => panic!("{name}: unknown fn {other}"),
    }
}

/// Runs one case in `root`; the mismatches.
fn run(c: &Case, root: &Path) -> Vec<String> {
    let name = c.name.as_str();
    let mut bad = Vec::new();
    let asked = Mutex::new(Vec::new());
    let get = |url: &str| -> Result<Reply, String> {
        let path = url
            .strip_prefix(SRV)
            .ok_or_else(|| format!("{name}: a request to {url}"))?;
        asked.lock().expect("asked").push(path.to_owned());
        Ok(c.server.get(path).map_or_else(
            || Reply {
                status: 404,
                content_type: "text/plain; charset=utf-8".to_owned(),
                body: Box::new(Cursor::new(b"404 page not found\n".to_vec())),
            },
            |r| {
                assert!(
                    r.location.is_none() || r.status / 100 == 3,
                    "{name}: location"
                );
                Reply {
                    status: r.status,
                    content_type: r.content_type.clone(),
                    body: Box::new(Cursor::new(r.body.bytes())),
                }
            },
        ))
    };
    let prefix = |u: &str| u.starts_with(SRV);
    let allow: &covers::Allow<'_> = match c.call.allow.as_deref() {
        Some("prefix") => &prefix,
        _ => &allowed_url,
    };
    let dir = root.join(c.call.dir.as_deref().unwrap_or_default());
    let mut st = None;
    let got = invoke(c, &dir, &get, allow, &mut st);
    match (&got, &c.want.error) {
        (Ok(v), None) => {
            if common::norm(v) != common::norm(&c.want.result) {
                bad.push(format!("{name}: result {v}, want {}", c.want.result));
            }
        }
        (Ok(v), Some(e)) => bad.push(format!("{name}: got {v}, want error {e:?}")),
        (Err(e), _) => bad.extend(check_error(name, &c.want, e)),
    }
    let mut requests = asked.into_inner().expect("asked");
    requests.sort();
    if requests != c.want.requests {
        bad.push(format!(
            "{name}: requests {requests:?}, want {:?}",
            c.want.requests
        ));
    }
    bad.extend(check_files(name, &listing(root), &c.want.files));
    if let Some(store) = &st {
        let case = serde_json::json!({
            "name": name, "seed": c.seed, "want": {"tables": c.want.tables},
        });
        bad.extend(common::compare_tables(store.conn(), &case, &[]));
    } else {
        assert!(c.want.tables.is_empty(), "{name}: tables without a store");
    }
    bad
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_covers.json");
    let cases = common::cases(&file);
    assert_eq!(
        common::masked(&file),
        Vec::<String>::new(),
        "nothing is masked"
    );
    for (func, n) in CALLS {
        let got = cases.iter().filter(|c| c["call"]["fn"] == func).count();
        assert_eq!(got, n, "cases of {func}");
    }
    assert_eq!(cases.len(), CALLS.iter().map(|(_, n)| n).sum::<usize>());
    for (i, case) in cases.iter().enumerate() {
        let c = decode(case);
        let _ = common::seeded(case);
        for r in c.server.values() {
            let _ = r.body.bytes();
        }
        let root = scratch(i);
        lay_out(&root, &c.files);
        fs::remove_dir_all(&root).expect("clean up");
    }
}

#[test]
fn covers_match_go() {
    let file = common::oracle("store_covers.json");
    let cases = common::cases(&file);
    let mut bad = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let c = decode(case);
        let root = scratch(i);
        lay_out(&root, &c.files);
        // Two case names occur twice in the oracle: the index tells them apart.
        bad.extend(run(&c, &root).into_iter().map(|m| format!("#{i} {m}")));
        fs::remove_dir_all(&root).expect("clean up");
    }
    common::assert_none("covers", &bad, cases.len());
}
