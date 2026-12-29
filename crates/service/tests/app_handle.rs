//! The service handle (step 10): `app::Handle` runs the scheduler, a worker for the UI's calls
//! and the managed engine on their own threads, and sends `AppEvent`s. Every test runs offline
//! (no sources, no `AniList`) over the step-9 `FakeEngine`.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use common::engine_fake::{FakeEngine, Op};
use mimamori_service::app::{AppEvent, Closed, Events, Handle, StartOptions};
use mimamori_service::app_settings;
use mimamori_service::engine::{AddRequest, Source, TorrentEngine};
use mimamori_service::orchestrator::Kind;
use mimamori_service::orchestrator::notify::EventKind;
use mimamori_service::orchestrator::scheduler::Command;
use mimamori_service::paths::Dirs;
use mimamori_service::store::{self, EngineTorrent, Store};

const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn dirs(name: &str) -> Dirs {
    let root: PathBuf =
        std::env::temp_dir().join(format!("mimamori-handle-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let d = Dirs::under(&root);
    d.create_all().expect("dirs");
    d
}

/// Marks the first-run setup done, so the scheduler runs its jobs.
fn set_up(d: &Dirs) {
    let st = Store::open(&d.db()).expect("store");
    app_settings::set_setup_done(st.conn(), true, 0).expect("setup");
}

fn start(d: &Dirs, fake: &Arc<FakeEngine>) -> (Handle, Events) {
    let inner: Arc<dyn TorrentEngine> = fake.clone();
    Handle::start(
        d.clone(),
        StartOptions {
            engine: Some(inner),
            offline: true,
        },
    )
    .expect("start")
}

/// The next event that `pick` accepts, within `secs`; `None` on timeout.
async fn wait_for<T>(
    ev: &mut Events,
    secs: u64,
    mut pick: impl FnMut(&AppEvent) -> Option<T>,
) -> Option<T> {
    tokio::time::timeout(Duration::from_secs(secs), async {
        while let Some(e) = ev.0.recv().await {
            if let Some(t) = pick(&e) {
                return Some(t);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

fn finished(e: &AppEvent) -> Option<Kind> {
    match e {
        AppEvent::RunFinished { kind, .. } => Some(*kind),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_run_on_the_worker_until_shutdown() {
    let d = dirs("call");
    let fake = Arc::new(FakeEngine::new());
    let (h, _ev) = start(&d, &fake);
    let db = d.db();
    let got = h
        .call(move |st, ctx| {
            (
                st.schema_version().expect("schema"),
                ctx.dirs.db() == db,
                ctx.list.is_none() && ctx.follow.is_none(),
                ctx.manual.source.is_none(),
            )
        })
        .await
        .expect("call");
    assert_eq!(got, (1, true, true, true));
    let other = h.clone();
    h.shutdown();
    assert!(fake.closed(), "shutdown closes the engine");
    assert_eq!(other.call(|_, _| 1).await, Err(Closed));
    other.shutdown(); // twice is fine
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_call_leaves_the_worker_running() {
    let d = dirs("panic");
    let fake = Arc::new(FakeEngine::new());
    let (h, _ev) = start(&d, &fake);
    let r: Result<(), Closed> = h.call(|_, _| panic!("boom")).await;
    assert_eq!(r, Err(Closed));
    assert_eq!(h.call(|_, _| 2).await, Ok(2));
    h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_runs_before_the_setup() {
    let d = dirs("idle");
    let fake = Arc::new(FakeEngine::new());
    let (h, mut ev) = start(&d, &fake);
    h.command(Command::CheckNow);
    assert_eq!(wait_for(&mut ev, 3, finished).await, None);
    assert!(h.next_runs().get().is_empty());
    h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_runs_before_the_setup() {
    // The setup's library step scans the folder it chose before setup is done.
    let d = dirs("setup-scan");
    let fake = Arc::new(FakeEngine::new());
    let (h, mut ev) = start(&d, &fake);
    h.command(Command::Run {
        kind: Kind::Scan,
        series_ids: Vec::new(),
    });
    let scan = wait_for(&mut ev, 30, |e| finished(e).filter(|k| *k == Kind::Scan)).await;
    assert_eq!(scan, Some(Kind::Scan));
    assert!(h.next_runs().get().is_empty());
    h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_and_commands_run_once_set_up() {
    let d = dirs("jobs");
    set_up(&d);
    let fake = Arc::new(FakeEngine::new());
    let (h, mut ev) = start(&d, &fake);
    // The scheduler's start order: sync first (orchestrator/scheduler.rs, `Scheduler::run`).
    assert_eq!(wait_for(&mut ev, 20, finished).await, Some(Kind::Sync));
    assert!(!h.next_runs().get().is_empty());
    h.command(Command::Run {
        kind: Kind::Scan,
        series_ids: Vec::new(),
    });
    let scan = wait_for(&mut ev, 30, |e| finished(e).filter(|k| *k == Kind::Scan)).await;
    assert_eq!(scan, Some(Kind::Scan));
    h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_an_account_the_sync_is_no_problem() {
    let d = dirs("no-account");
    set_up(&d);
    let fake = Arc::new(FakeEngine::new());
    let (h, mut ev) = start(&d, &fake);
    let mut problems = Vec::new();
    let sync = wait_for(&mut ev, 20, |e| {
        if let AppEvent::Notify(n) = e {
            problems.push(n.title.clone());
        }
        finished(e)
    })
    .await;
    assert_eq!(sync, Some(Kind::Sync));
    assert_eq!(problems, Vec::<String>::new());
    h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn reload_keeps_the_service_running() {
    let d = dirs("reload");
    set_up(&d);
    let fake = Arc::new(FakeEngine::new());
    let (h, mut ev) = start(&d, &fake);
    assert_eq!(wait_for(&mut ev, 20, finished).await, Some(Kind::Sync));
    h.reload();
    assert_eq!(h.call(|_, _| 3).await, Ok(3));
    // A rebuilt scheduler runs its due jobs again; the feeds are due at every start.
    let feeds = wait_for(&mut ev, 30, |e| finished(e).filter(|k| *k == Kind::Feeds)).await;
    assert_eq!(feeds, Some(Kind::Feeds));
    h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn torrents_reach_the_snapshot_and_the_events() {
    let d = dirs("torrents");
    let fake = Arc::new(FakeEngine::new());
    let (h, mut ev) = start(&d, &fake);
    let save = d.data.join("library");
    h.call(move |_, ctx| {
        ctx.engine.add(&AddRequest {
            info_hash: HASH.to_owned(),
            source: Source::Link(format!("magnet:?xt=urn:btih:{HASH}")),
            save_path: save,
            series_id: None,
            paused: false,
            reuse_files: false,
        })
    })
    .await
    .expect("call")
    .expect("add");
    assert_eq!(h.snapshot().rows.len(), 1);
    let n = wait_for(&mut ev, 5, |e| match e {
        AppEvent::Torrents(s) if !s.rows.is_empty() => Some(s.rows.len()),
        _ => None,
    })
    .await;
    assert_eq!(n, Some(1), "the snapshot is sent every second");
    h.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_cannot_be_restored_is_a_problem() {
    let d = dirs("restore");
    {
        let st = Store::open(&d.db()).expect("store");
        store::upsert_engine_torrent(
            st.conn(),
            &EngineTorrent {
                info_hash: HASH.to_owned(),
                series_id: None,
                name: "Show 01".to_owned(),
                link: format!("magnet:?xt=urn:btih:{HASH}"),
                torrent: None,
                save_path: d.data.join("library").display().to_string(),
                stopped: false,
                seeded: false,
                uploaded: 0,
                added_at: 0,
                completed_at: None,
            },
        )
        .expect("row");
    }
    let fake = Arc::new(FakeEngine::new());
    fake.fail(Op::Add, Some("disk full".to_owned()));
    let (h, mut ev) = start(&d, &fake);
    let title = wait_for(&mut ev, 5, |e| match e {
        AppEvent::Notify(n) if n.kind == EventKind::Problem => Some(n.title.clone()),
        _ => None,
    })
    .await;
    assert_eq!(title.as_deref(), Some("Problem: restoring the downloads"));
    h.shutdown();
}
