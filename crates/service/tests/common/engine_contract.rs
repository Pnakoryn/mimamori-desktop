//! The torrent engine contract (#109), ported from mimamori v0.1.0 `internal/client/clienttest`
//! (`clienttest.go`) for `mimamori_service::engine::TorrentEngine`. `run` checks one engine;
//! `tests/engine_fake.rs` runs it on `FakeEngine`, `tests/engine_librqbit.rs` on the librqbit
//! adapter. Every case holds whatever the engine's peers do: no case waits for a download.
//!
//! The torrents are real `.torrent` files made offline from files under `dir` with librqbit's
//! `create_torrent` (no trackers, 16 KiB pieces): `torrents(dir)` makes the set `run` needs,
//! and a fake engine `register`s them because it reads no bencode.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use librqbit::spawn_utils::BlockingSpawner;
use librqbit::{CreateTorrentOptions, create_torrent};
use mimamori_service::engine::{AddRequest, Error, Limits, Source, TorrentEngine, TorrentStatus};

/// A `.torrent` file: its bytes, info hash (lower-case hex), name and files (path inside the
/// torrent, length), and `source`: the file or folder it was made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestTorrent {
    pub bytes: Vec<u8>,
    pub hash: String,
    pub name: String,
    pub files: Vec<(String, u64)>,
    pub source: PathBuf,
}

impl TestTorrent {
    /// Whether the torrent is one file without a folder of its own.
    #[must_use]
    pub fn single(&self) -> bool {
        self.files.len() == 1 && self.files[0].0 == self.name
    }

    /// The torrent's content under `save_path`: `save_path/name` (the file, or the folder).
    #[must_use]
    pub fn content(&self, save_path: &Path) -> PathBuf {
        save_path.join(&self.name)
    }

    /// The paths of the torrent's files under `save_path`.
    #[must_use]
    pub fn targets(&self, save_path: &Path) -> Vec<PathBuf> {
        if self.single() {
            return vec![save_path.join(&self.name)];
        }
        self.files
            .iter()
            .map(|(f, _)| {
                f.split('/')
                    .fold(save_path.join(&self.name), |p, s| p.join(s))
            })
            .collect()
    }

    /// Copies the torrent's files from `source` to where it writes them under `save_path`.
    pub fn place(&self, save_path: &Path) {
        for (i, target) in self.targets(save_path).into_iter().enumerate() {
            let from = if self.single() {
                self.source.clone()
            } else {
                self.source.join(&self.files[i].0)
            };
            std::fs::create_dir_all(target.parent().expect("parent")).expect("create folder");
            std::fs::copy(&from, &target).expect("copy torrent file");
        }
    }

    /// An add of the `.torrent` file to `save_path`.
    #[must_use]
    pub fn add(&self, save_path: &Path, series_id: Option<i64>) -> AddRequest {
        AddRequest {
            info_hash: self.hash.clone(),
            source: Source::File(self.bytes.clone()),
            save_path: save_path.to_path_buf(),
            series_id,
            paused: false,
            reuse_files: false,
        }
    }
}

/// A fresh, empty folder for one test.
#[must_use]
pub fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-engine-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Deterministic content: `len` bytes that differ with `seed`.
#[must_use]
pub fn content(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i * 31 + usize::from(seed) * 7) % 251).expect("byte"))
        .collect()
}

/// Makes a torrent named `name` under `dir/src/<seed>/`: one file `name` when `files` is
/// `[(name, len)]`, else a folder `name` holding `files` (paths with `/`). The bytes come from
/// `content(len, seed + index)`.
#[must_use]
pub fn make_torrent(dir: &Path, name: &str, files: &[(&str, usize)], seed: u8) -> TestTorrent {
    let base = dir.join("src").join(seed.to_string());
    let single = files.len() == 1 && files[0].0 == name;
    let source = base.join(name);
    for (i, (f, len)) in files.iter().enumerate() {
        let path = if single {
            source.clone()
        } else {
            source.join(f)
        };
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create source folder");
        let s = seed.wrapping_add(u8::try_from(i).expect("index"));
        std::fs::write(&path, content(*len, s)).expect("write source file");
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let made = rt
        .block_on(async {
            create_torrent(
                &source,
                CreateTorrentOptions {
                    name: None,
                    trackers: Vec::new(),
                    piece_length: Some(16 * 1024),
                },
                &BlockingSpawner::new(1),
            )
            .await
        })
        .expect("create torrent");
    TestTorrent {
        bytes: made.as_bytes().expect("torrent bytes").to_vec(),
        hash: made.info_hash().as_string(),
        name: name.to_owned(),
        files: files
            .iter()
            .map(|(f, len)| ((*f).to_owned(), u64::try_from(*len).expect("length")))
            .collect(),
        source,
    }
}

/// The torrents `run` needs, made under `dir`: 0, 2-6, 9-17 single files, 1, 7, 8 folders.
#[must_use]
pub fn torrents(dir: &Path) -> Vec<TestTorrent> {
    let mut out = Vec::new();
    for i in 0..18u8 {
        let t = match i {
            1 | 7 | 8 => {
                let name = format!("Show {i} Batch");
                make_torrent(
                    dir,
                    &name,
                    &[("01.mkv", 30_000), ("sub/02.mkv", 20_000)],
                    i * 10,
                )
            }
            _ => {
                let name = format!("[Grp] Show {i} - 01.mkv");
                make_torrent(dir, &name, &[(name.as_str(), 40_000)], i * 10)
            }
        };
        out.push(t);
    }
    out
}

/// The listed torrent of `hash`.
fn listed(engine: &dyn TorrentEngine, hash: &str) -> Option<TorrentStatus> {
    engine
        .list()
        .expect("list")
        .into_iter()
        .find(|t| t.hash == hash)
}

/// Waits up to 10 s until the torrent of `hash` is listed and not checking its files
/// (`client_state` "checking"), and returns it.
fn settled(engine: &dyn TorrentEngine, hash: &str) -> TorrentStatus {
    let start = Instant::now();
    loop {
        if let Some(t) = listed(engine, hash)
            && t.client_state != "checking"
        {
            return t;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{hash}: still checking or not listed after 10 s: {:?}",
            listed(engine, hash)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Checks the fields a listed add must have.
fn check_listed(t: &TorrentStatus, want: &TestTorrent, save: &Path, series_id: Option<i64>) {
    let what = &want.name;
    assert_eq!(t.hash, want.hash, "{what}: hash");
    assert_eq!(t.name, want.name, "{what}: name");
    assert_eq!(t.series_id, series_id, "{what}: series_id");
    assert_eq!(t.save_path, save.display().to_string(), "{what}: save_path");
    assert_eq!(
        t.content_path,
        want.content(save).display().to_string(),
        "{what}: content_path"
    );
    assert_eq!(
        t.total_bytes,
        want.files.iter().map(|(_, n)| n).sum::<u64>(),
        "{what}: total_bytes"
    );
    assert!(
        (0.0..=1.0).contains(&t.progress),
        "{what}: progress {}",
        t.progress
    );
    assert!(!t.refused(), "{what}: refused: {t:?}");
}

/// A folder under `dir/save/` for one case.
fn save(dir: &Path, case: &str) -> PathBuf {
    let p = dir.join("save").join(case);
    std::fs::create_dir_all(&p).expect("create save folder");
    p
}

/// A hash no engine holds.
const UNKNOWN: &str = "0123456789abcdef0123456789abcdef01234567";

/// Add and list, the same hash again, a paused add.
fn adds(engine: &dyn TorrentEngine, dir: &Path, t: &[TestTorrent]) {
    // Add and list: listed when add returns, every field as added, sorted by hash.
    let list_dir = save(dir, "list");
    engine.add(&t[0].add(&list_dir, Some(7))).expect("add 0");
    check_listed(
        &listed(engine, &t[0].hash).expect("0 listed when add returns"),
        &t[0],
        &list_dir,
        Some(7),
    );
    engine.add(&t[1].add(&list_dir, Some(8))).expect("add 1");
    let one = listed(engine, &t[1].hash).expect("1 listed when add returns");
    check_listed(&one, &t[1], &list_dir, Some(8));
    assert!(!one.stopped, "an add that is not paused is not stopped");
    let all = engine.list().expect("list");
    assert!(
        all.windows(2).all(|w| w[0].hash < w[1].hash),
        "list is sorted by hash: {:?}",
        all.iter().map(|t| &t.hash).collect::<Vec<_>>()
    );
    assert!(
        all.iter().all(|t| t.hash == t.hash.to_lowercase()),
        "hashes are lower-case"
    );

    // The same hash again: Ok, listed once, a missing series adopted, a set one kept.
    let dup = save(dir, "dup");
    engine.add(&t[2].add(&dup, None)).expect("add 2");
    engine.add(&t[2].add(&dup, None)).expect("add 2 again");
    engine
        .add(&t[2].add(&dup, Some(9)))
        .expect("add 2 with a series");
    engine
        .add(&t[0].add(&list_dir, Some(70)))
        .expect("add 0 again");
    let all = engine.list().expect("list");
    assert_eq!(
        all.iter().filter(|x| x.hash == t[2].hash).count(),
        1,
        "the same hash is listed once"
    );
    assert_eq!(
        listed(engine, &t[2].hash).expect("2").series_id,
        Some(9),
        "a missing series_id is adopted"
    );
    assert_eq!(
        listed(engine, &t[0].hash).expect("0").series_id,
        Some(7),
        "a set series_id is kept"
    );

    // A paused add is listed stopped.
    let stopped = save(dir, "stopped");
    let mut req = t[3].add(&stopped, Some(3));
    req.paused = true;
    engine.add(&req).expect("add 3 paused");
    assert!(
        listed(engine, &t[3].hash).expect("3 listed").stopped,
        "a paused add is listed stopped"
    );
}

/// Pause and resume; remove with and without files.
fn pause_and_remove(engine: &dyn TorrentEngine, dir: &Path, t: &[TestTorrent]) {
    let list_dir = save(dir, "list");
    // Pause and resume, each twice; unknown hashes are NotFound.
    let pr = save(dir, "pause");
    engine.add(&t[4].add(&pr, None)).expect("add 4");
    settled(engine, &t[4].hash);
    engine.pause(&t[4].hash).expect("pause");
    engine.pause(&t[4].hash).expect("pause twice");
    assert!(listed(engine, &t[4].hash).expect("4").stopped, "paused");
    engine.resume(&t[4].hash).expect("resume");
    engine.resume(&t[4].hash).expect("resume twice");
    assert!(!listed(engine, &t[4].hash).expect("4").stopped, "resumed");
    assert_eq!(
        engine.pause(UNKNOWN),
        Err(Error::NotFound(UNKNOWN.to_owned()))
    );
    assert_eq!(
        engine.resume(UNKNOWN),
        Err(Error::NotFound(UNKNOWN.to_owned()))
    );

    // Remove without files: gone from the list, its files stay as they were.
    let keep = save(dir, "keep");
    t[5].place(&keep);
    let mut req = t[5].add(&keep, None);
    req.reuse_files = true;
    engine.add(&req).expect("add 5 over its own files");
    settled(engine, &t[5].hash);
    engine.remove(&t[5].hash, false).expect("remove 5");
    assert!(listed(engine, &t[5].hash).is_none(), "removed");
    assert_eq!(
        std::fs::read(&t[5].targets(&keep)[0]).expect("file kept"),
        std::fs::read(&t[5].source).expect("source"),
        "remove without files keeps them unchanged"
    );

    // Remove with files: the torrent's files and the folders it left empty go, other files
    // stay. An unknown hash is Ok.
    settled(engine, &t[1].hash);
    std::fs::write(list_dir.join("keep.txt"), b"not the torrent's").expect("keep.txt");
    std::fs::create_dir_all(t[1].content(&list_dir)).expect("content folder");
    std::fs::write(t[1].content(&list_dir).join("notes.txt"), b"mine").expect("notes.txt");
    engine
        .remove(&t[1].hash, true)
        .expect("remove 1 with files");
    assert!(listed(engine, &t[1].hash).is_none(), "removed");
    for p in t[1].targets(&list_dir) {
        assert!(!p.exists(), "{} deleted", p.display());
    }
    assert!(
        !t[1].content(&list_dir).join("sub").exists(),
        "the folder the torrent left empty is deleted"
    );
    assert!(
        t[1].content(&list_dir).join("notes.txt").exists(),
        "another file in the torrent's folder stays"
    );
    assert!(list_dir.join("keep.txt").exists(), "another file stays");
    engine
        .remove(UNKNOWN, true)
        .expect("remove of an unknown hash");
    engine
        .remove(UNKNOWN, false)
        .expect("remove of an unknown hash");
}

/// Files in the way, reuse, a hash mismatch, a relative save path.
fn refusals(engine: &dyn TorrentEngine, dir: &Path, t: &[TestTorrent]) {
    // Files in the way: without reuse_files an existing file refuses the torrent, even one
    // with its own bytes; with it, a file of another size refuses. The refusal is add's error
    // (the file list is known at add), nothing is listed and nothing is written.
    let way = save(dir, "way");
    t[6].place(&way);
    let target = t[6].targets(&way)[0].clone();
    assert_eq!(
        engine.add(&t[6].add(&way, None)),
        Err(Error::Refused {
            path: target.display().to_string()
        })
    );
    assert!(
        listed(engine, &t[6].hash).is_none(),
        "a refusal at add is not listed"
    );
    assert_eq!(
        std::fs::read(&target).expect("file in the way"),
        std::fs::read(&t[6].source).expect("source"),
        "the file in the way is unchanged"
    );
    let way7 = save(dir, "way7");
    let targets7 = t[7].targets(&way7);
    std::fs::create_dir_all(targets7[1].parent().expect("parent")).expect("folder");
    std::fs::write(&targets7[1], b"a shorter file").expect("write");
    let mut req = t[7].add(&way7, None);
    req.reuse_files = true;
    assert_eq!(
        engine.add(&req),
        Err(Error::Refused {
            path: targets7[1].display().to_string()
        })
    );
    assert!(listed(engine, &t[7].hash).is_none(), "refused 7 not listed");
    assert!(!targets7[0].exists(), "nothing is written before the check");
    assert_eq!(
        std::fs::read(&targets7[1]).expect("read"),
        b"a shorter file",
        "the file in the way is unchanged"
    );

    // reuse_files: files of the torrent's sizes are kept and the torrent is added.
    let reuse = save(dir, "reuse");
    t[8].place(&reuse);
    let mut req = t[8].add(&reuse, Some(8));
    req.reuse_files = true;
    engine.add(&req).expect("add 8 over matching files");
    check_listed(
        &listed(engine, &t[8].hash).expect("8 listed"),
        &t[8],
        &reuse,
        Some(8),
    );

    // A torrent whose hash is not the release's, and a relative save path.
    let mm = save(dir, "mismatch");
    let mut req = t[9].add(&mm, None);
    req.info_hash.clone_from(&t[0].hash);
    assert_eq!(
        engine.add(&req),
        Err(Error::HashMismatch {
            got: t[9].hash.clone(),
            want: t[0].hash.clone()
        })
    );
    assert!(
        listed(engine, &t[9].hash).is_none(),
        "a mismatch is not listed"
    );
    let req = t[9].add(Path::new("relative/folder"), None);
    let err = engine.add(&req).expect_err("a relative save path");
    assert_eq!(
        err,
        Error::Invalid("engine: save path \"relative/folder\" must be an absolute path".to_owned())
    );
    assert_eq!(
        err.to_string(),
        "engine: save path \"relative/folder\" must be an absolute path"
    );
    assert!(
        listed(engine, &t[9].hash).is_none(),
        "an invalid add is not listed"
    );
}

/// Limits, and eight threads at once.
fn limits_and_threads(engine: &dyn TorrentEngine, dir: &Path, t: &[TestTorrent]) {
    // Limits are accepted.
    engine
        .set_limits(Limits {
            download_bps: 1 << 20,
            upload_bps: 0,
        })
        .expect("set limits");
    engine.set_limits(Limits::default()).expect("unlimited");

    // Eight threads adding and listing at once.
    let threads = save(dir, "threads");
    std::thread::scope(|s| {
        for tt in &t[10..18] {
            let threads = &threads;
            s.spawn(move || {
                let dir = threads.join(&tt.hash);
                std::fs::create_dir_all(&dir).expect("folder");
                engine.add(&tt.add(&dir, Some(10))).expect("concurrent add");
                for _ in 0..5 {
                    engine.list().expect("concurrent list");
                }
                assert!(
                    listed(engine, &tt.hash).is_some(),
                    "listed after a concurrent add"
                );
            });
        }
    });
    let all = engine.list().expect("list");
    for tt in &t[10..18] {
        assert!(all.iter().any(|x| x.hash == tt.hash), "{} listed", tt.name);
    }
}

/// Runs the contract on `engine`, with `torrents(dir)` (registered with a fake engine first)
/// and save paths under `dir/save/`. It closes the engine at the end.
pub fn run(engine: &dyn TorrentEngine, dir: &Path, torrents: &[TestTorrent]) {
    assert!(torrents.len() >= 18, "run needs torrents(dir)");
    let t = torrents;
    adds(engine, dir, t);
    pause_and_remove(engine, dir, t);
    refusals(engine, dir, t);
    limits_and_threads(engine, dir, t);

    let stopped = save(dir, "stopped");
    // After close every call is Closed; close twice is Ok.
    engine.close().expect("close");
    engine.close().expect("close twice");
    assert_eq!(engine.list(), Err(Error::Closed));
    assert_eq!(engine.add(&t[3].add(&stopped, None)), Err(Error::Closed));
    assert_eq!(engine.pause(&t[0].hash), Err(Error::Closed));
    assert_eq!(engine.resume(&t[0].hash), Err(Error::Closed));
    assert_eq!(engine.remove(&t[0].hash, false), Err(Error::Closed));
    assert_eq!(engine.set_limits(Limits::default()), Err(Error::Closed));
    assert_eq!(Error::Closed.to_string(), "engine: shut down");
}
