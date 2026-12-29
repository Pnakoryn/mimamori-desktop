//! The service handle: threads, calls and events (step 10).

pub mod wiring;

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mimamori_core::rules::Preferences;
use rusqlite::Connection;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use crate::anilist_service::AniListService;
use crate::app_settings::AppSettings;
use crate::approval;
use crate::diskguard;
use crate::dispatch;
use crate::engine::librqbit::{LibrqbitEngine, LibrqbitOptions};
use crate::engine::managed::{EngineSettings, ManagedEngine, ManagedOptions, Snapshot, Ticker};
use crate::engine::{self, TorrentEngine};
use crate::follow;
use crate::login;
use crate::manual::ManualService;
use crate::orchestrator::deliver::Deliver;
use crate::orchestrator::notify::Event;
use crate::orchestrator::scheduler::{
    Command, NextRuns, Runner, Schedule, Scheduler, Waiter, Wake,
};
use crate::orchestrator::{Kind, Options, Orchestrator, RunResult};
use crate::paths::Dirs;
use crate::planner;
use crate::source::Source;
use crate::store::{self, Store};
use wiring::{Wiring, system_now};

/// How often the Downloads snapshot is sent.
pub const TORRENTS_EVERY: Duration = Duration::from_secs(1);
/// How often the managed engine ticks.
pub const TICK_EVERY: Duration = Duration::from_secs(1);

/// A waiter timeout long enough to mean "until a message".
/// How often the worker checks whether today's backup is made.
pub const BACKUP_CHECK_EVERY: Duration = Duration::from_secs(3600);

/// Makes today's backup when due and reports the result as the problem "backup".
fn backup(st: &Store, dirs: &Dirs, deliver: &Deliver, ev: &UnboundedSender<AppEvent>) {
    let now = now_secs();
    let err = crate::backup::run_if_due(st.conn(), &dirs.backups(), now)
        .err()
        .map(|e| e.to_string());
    if let Some(e) = deliver.problem(st, "backup", "the daily backup", err.as_deref(), now) {
        let _ = ev.send(AppEvent::Notify(e));
    }
}

const FOREVER: Duration = Duration::from_hours(24);

/// How the service starts.
pub struct StartOptions {
    /// The inner torrent engine; `None` starts librqbit.
    pub engine: Option<Arc<dyn TorrentEngine>>,
    /// Builds no source and no list.
    pub offline: bool,
}

/// Why the service could not start.
#[derive(Debug)]
pub enum StartError {
    Io(std::io::Error),
    Store(store::Error),
    Engine(engine::Error),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::Io(e) => write!(f, "app folders: {e}"),
            StartError::Store(e) => write!(f, "database: {e}"),
            StartError::Engine(e) => write!(f, "torrent engine: {e}"),
        }
    }
}

impl std::error::Error for StartError {}

/// The service has stopped (or the call panicked).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the service has stopped")
    }
}

impl std::error::Error for Closed {}

/// An episode's progress seen through the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerUpdate {
    pub series_id: i64,
    pub ep: u32,
    pub watched: bool,
}

/// What the service tells the UI.
#[derive(Clone, Debug)]
pub enum AppEvent {
    RunFinished {
        kind: Kind,
        error: Option<String>,
    },
    /// A notification, already through `Deliver`.
    Notify(Event),
    Torrents(Snapshot),
    LoginExpiring {
        days_left: i64,
    },
    Player(PlayerUpdate),
}

/// The service's events, for an Iced subscription.
pub struct Events(pub UnboundedReceiver<AppEvent>);

/// What a call gets besides the store.
pub struct Ctx<'a> {
    pub dirs: &'a Dirs,
    pub engine: &'a Arc<ManagedEngine>,
    /// The user's account; `None` while logged out.
    pub list: Option<&'a AniListService>,
    /// `AniList` for search and seasons, also while logged out; `None` offline.
    pub browse: Option<&'a AniListService>,
    pub follow: Option<&'a follow::Service<'a>>,
    pub manual: &'a ManualService<'a>,
    /// nyaa.si for the torrent search by hand; `None` offline.
    pub nyaa: Option<&'a dyn Source>,
    pub guard: Option<&'a diskguard::Guard>,
    pub events: &'a UnboundedSender<AppEvent>,
    /// Unix seconds.
    pub now: i64,
}

impl Ctx<'_> {
    /// The ask-list decisions over the engine, with the dispatch options of the settings.
    ///
    /// # Errors
    /// The dispatch options failing to read.
    pub fn approvals(&self, c: &Connection) -> Result<approval::Service<'_>, store::Error> {
        Ok(approval::Service {
            engine: self.engine.as_ref(),
            guard: self.guard,
            opts: dispatch::Options::read(c, system_now())?,
        })
    }
}

type JobFn = Box<dyn FnOnce(&mut Store, &Ctx<'_>) + Send>;

/// The worker's messages.
enum Msg {
    Job(JobFn),
    RunDone {
        kind: Kind,
        error: Option<String>,
        events: Vec<Event>,
    },
    Problem {
        key: &'static str,
        what: &'static str,
        err: Option<String>,
    },
    Reload,
    Stop,
}

/// The scheduler's messages.
enum Ctl {
    Cmd(Command),
    Reload,
    Stop,
}

struct Threads {
    scheduler: JoinHandle<()>,
    pump: JoinHandle<()>,
    pump_stop: Sender<()>,
    ticker: Ticker,
    worker: JoinHandle<()>,
}

struct Inner {
    dirs: Dirs,
    engine: Arc<ManagedEngine>,
    worker: Sender<Msg>,
    ctl: Sender<Ctl>,
    next: NextRuns,
    threads: Mutex<Option<Threads>>,
}

/// The one object the UI holds: the scheduler, the worker and the engine on their own threads.
#[derive(Clone)]
pub struct Handle(Arc<Inner>);

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl Handle {
    /// Creates the folders, starts the engine and the threads.
    ///
    /// # Errors
    /// The folders, the database or the torrent engine failing.
    pub fn start(dirs: Dirs, opts: StartOptions) -> Result<(Handle, Events), StartError> {
        dirs.create_all().map_err(StartError::Io)?;
        let open = || Store::open(&dirs.db()).map_err(StartError::Store);
        let (worker_st, sched_st, engine_st) = (open()?, open()?, open()?);
        let settings = EngineSettings::read(engine_st.conn()).map_err(StartError::Store)?;
        let inner: Arc<dyn TorrentEngine> = match opts.engine {
            Some(e) => e,
            None => Arc::new(
                LibrqbitEngine::start(LibrqbitOptions::production(dirs.torrents(), &settings))
                    .map_err(StartError::Engine)?,
            ),
        };
        let (engine, restore_errors) = ManagedEngine::start(
            inner,
            engine_st,
            ManagedOptions {
                settings,
                now: system_now(),
            },
        )
        .map_err(StartError::Engine)?;
        let engine = Arc::new(engine);
        let ticker = engine.spawn_ticker(TICK_EVERY);

        let (ev_tx, ev_rx) = unbounded_channel();
        let (w_tx, w_rx) = mpsc::channel();
        let (c_tx, c_rx) = mpsc::channel();
        let next = NextRuns::default();
        let _ = w_tx.send(Msg::Problem {
            key: "engine.restore",
            what: "restoring the downloads",
            err: (!restore_errors.is_empty()).then(|| restore_errors.join("\n")),
        });

        let worker = {
            let w = Worker {
                st: worker_st,
                dirs: dirs.clone(),
                engine: Arc::clone(&engine),
                events: ev_tx.clone(),
                deliver: Deliver::new(),
                offline: opts.offline,
                wiring: None,
            };
            std::thread::spawn(move || w.run(&w_rx))
        };
        let scheduler = {
            let s = SchedThread {
                st: sched_st,
                dirs: dirs.clone(),
                engine: Arc::clone(&engine),
                worker: w_tx.clone(),
                offline: opts.offline,
                next: next.clone(),
            };
            std::thread::spawn(move || s.run(c_rx))
        };
        let (pump_stop, pump_rx) = mpsc::channel::<()>();
        let pump = {
            let engine = Arc::clone(&engine);
            std::thread::spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = pump_rx.recv_timeout(TORRENTS_EVERY) {
                    let _ = ev_tx.send(AppEvent::Torrents(engine.snapshot()));
                }
            })
        };

        let h = Handle(Arc::new(Inner {
            dirs,
            engine,
            worker: w_tx,
            ctl: c_tx,
            next,
            threads: Mutex::new(Some(Threads {
                scheduler,
                pump,
                pump_stop,
                ticker,
                worker,
            })),
        }));
        Ok((h, Events(ev_rx)))
    }

    /// Runs `f` on the worker thread, after the calls queued before it.
    ///
    /// # Errors
    /// `Closed` after `shutdown`, or when `f` panicked.
    pub async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store, &Ctx<'_>) -> T + Send + 'static,
    ) -> Result<T, Closed> {
        let (tx, rx) = oneshot::channel();
        let job: JobFn = Box::new(move |st, ctx| {
            let _ = tx.send(f(st, ctx));
        });
        self.0.worker.send(Msg::Job(job)).map_err(|_| Closed)?;
        rx.await.map_err(|_| Closed)
    }

    /// Sends a command to the scheduler.
    pub fn command(&self, c: Command) {
        let _ = self.0.ctl.send(Ctl::Cmd(c));
    }

    /// Applies changed settings: the scheduler and the worker rebuild their services.
    pub fn reload(&self) {
        let _ = self.0.ctl.send(Ctl::Reload);
        let _ = self.0.worker.send(Msg::Reload);
    }

    /// When each job is due next.
    #[must_use]
    pub fn next_runs(&self) -> NextRuns {
        self.0.next.clone()
    }

    /// The Downloads view now.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.0.engine.snapshot()
    }

    #[must_use]
    pub fn dirs(&self) -> &Dirs {
        &self.0.dirs
    }

    /// Stops the scheduler (after its run), the pump, the ticker, the worker (after the queued
    /// calls) and closes the engine. Twice is fine.
    pub fn shutdown(&self) {
        let Some(t) = self
            .0
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let _ = self.0.ctl.send(Ctl::Stop);
        let _ = t.scheduler.join();
        drop(t.pump_stop);
        let _ = t.pump.join();
        t.ticker.stop();
        let _ = self.0.worker.send(Msg::Stop);
        let _ = t.worker.join();
        let _ = TorrentEngine::close(self.0.engine.as_ref());
    }
}

/// The worker thread: runs the UI's calls and delivers the notifications.
struct Worker {
    st: Store,
    dirs: Dirs,
    engine: Arc<ManagedEngine>,
    events: UnboundedSender<AppEvent>,
    deliver: Deliver,
    offline: bool,
    wiring: Option<Wiring>,
}

impl Worker {
    fn run(mut self, rx: &Receiver<Msg>) {
        self.build();
        self.check_login();
        loop {
            backup(&self.st, &self.dirs, &self.deliver, &self.events);
            let m = match rx.recv_timeout(BACKUP_CHECK_EVERY) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            match m {
                Msg::Job(job) => self.job(job),
                Msg::RunDone {
                    kind,
                    error,
                    events,
                } => {
                    let now = now_secs();
                    for e in self.deliver.filter_all(&self.st, events, now) {
                        self.send(AppEvent::Notify(e));
                    }
                    self.send(AppEvent::RunFinished { kind, error });
                    if matches!(kind, Kind::Sync | Kind::Run) {
                        self.check_login();
                    }
                }
                Msg::Problem { key, what, err } => {
                    if let Some(e) =
                        self.deliver
                            .problem(&self.st, key, what, err.as_deref(), now_secs())
                    {
                        self.send(AppEvent::Notify(e));
                    }
                }
                Msg::Reload => self.build(),
                Msg::Stop => break,
            }
        }
    }

    fn send(&self, e: AppEvent) {
        let _ = self.events.send(e);
    }

    fn build(&mut self) {
        self.wiring = Wiring::build(self.st.conn(), &self.dirs, self.offline).ok();
    }

    fn check_login(&self) {
        let Ok(Some((_, Some(rec)))) = login::load(self.st.conn(), &self.dirs.config) else {
            return;
        };
        let now = now_secs();
        if let Some(left) = login::expiry_warning(&rec, now) {
            self.send(AppEvent::LoginExpiring {
                days_left: left.div_euclid(86_400),
            });
        }
        if let Some(e) = self.deliver.login_expiry(&self.st, &rec, now) {
            self.send(AppEvent::Notify(e));
        }
    }

    fn job(&mut self, job: JobFn) {
        let guard = diskguard::Guard::load(self.st.conn(), Arc::new(diskguard::free_space)).ok();
        let Worker {
            st,
            dirs,
            engine,
            events,
            wiring,
            ..
        } = self;
        let base = Ctx {
            dirs,
            engine,
            list: None,
            browse: None,
            follow: None,
            manual: &ManualService {
                source: None,
                relations: None,
                preferences: Preferences::default(),
                options: planner::Options::default(),
            },
            nyaa: None,
            guard: guard.as_ref(),
            events,
            now: now_secs(),
        };
        if let Some(w) = wiring.as_ref() {
            let manual = w.manual();
            w.with_follow(|_, follow| {
                exec(
                    job,
                    st,
                    &Ctx {
                        list: w.list(),
                        browse: w.browse(),
                        nyaa: w.nyaa(),
                        follow,
                        manual: &manual,
                        ..base
                    },
                );
            });
        } else {
            exec(job, st, &base);
        }
    }
}

/// Runs a call; a panic drops the call's sender, so its caller gets `Closed`.
fn exec(job: JobFn, st: &mut Store, ctx: &Ctx<'_>) {
    let _ = catch_unwind(AssertUnwindSafe(|| job(st, ctx)));
}

/// The scheduler's waiter: commands, a reload or a stop over a channel.
struct AppWaiter {
    rx: Receiver<Ctl>,
    reload: bool,
}

impl AppWaiter {
    fn wake(&mut self, c: Ctl) -> Wake {
        match c {
            Ctl::Cmd(c) => Wake::Command(c),
            Ctl::Reload => {
                self.reload = true;
                Wake::Command(Command::Stop)
            }
            Ctl::Stop => Wake::Command(Command::Stop),
        }
    }
}

impl Waiter for AppWaiter {
    fn wait(&mut self, timeout: Duration) -> Wake {
        if timeout.is_zero() {
            return match self.rx.try_recv() {
                Ok(c) => self.wake(c),
                Err(TryRecvError::Empty) => Wake::Elapsed,
                Err(TryRecvError::Disconnected) => Wake::Command(Command::Stop),
            };
        }
        match self.rx.recv_timeout(timeout) {
            Ok(c) => self.wake(c),
            Err(RecvTimeoutError::Timeout) => Wake::Elapsed,
            Err(RecvTimeoutError::Disconnected) => Wake::Command(Command::Stop),
        }
    }
}

/// Leaves the list sync out while logged out: it would fail every time, and there is nothing to
/// tell the user (#199).
struct AccountRunner<'a> {
    account: bool,
    orc: Orchestrator<'a>,
}

impl Runner for AccountRunner<'_> {
    fn run(&mut self, st: &mut Store, opts: &Options) -> RunResult {
        self.orc.run(
            st,
            &Options {
                sync: opts.sync && self.account,
                ..opts.clone()
            },
        )
    }
}

/// The scheduler thread: builds the wiring and runs the scheduler until a stop.
struct SchedThread {
    st: Store,
    dirs: Dirs,
    engine: Arc<ManagedEngine>,
    worker: Sender<Msg>,
    offline: bool,
    next: NextRuns,
}

impl SchedThread {
    fn problem(&self, key: &'static str, what: &'static str, err: Option<String>) {
        let _ = self.worker.send(Msg::Problem { key, what, err });
    }

    fn run(mut self, rx: Receiver<Ctl>) {
        let mut waiter = AppWaiter { rx, reload: false };
        loop {
            waiter.reload = false;
            let ok = match Wiring::build(self.st.conn(), &self.dirs, self.offline) {
                Err(e) => {
                    self.problem(
                        "wiring",
                        "starting the release sources and AniList",
                        Some(e.to_string()),
                    );
                    false
                }
                Ok(w) => {
                    self.problem("wiring", "starting the release sources and AniList", None);
                    let r = self.schedule(&w, &mut waiter);
                    let ok = r.is_ok();
                    self.problem("scheduler", "the scheduler", r.err().map(|e| e.to_string()));
                    ok
                }
            };
            if !ok && !waiter.reload {
                // Wait for a reload that can recover, or a stop.
                while waiter.wait(FOREVER) != Wake::Command(Command::Stop) {}
            }
            if !waiter.reload {
                return;
            }
        }
    }

    fn schedule(&mut self, w: &Wiring, waiter: &mut AppWaiter) -> Result<(), store::Error> {
        let st = &mut self.st;
        let worker = &self.worker;
        let next = &self.next;
        w.with_deps(self.engine.as_ref(), |deps| {
            let mut orc = AccountRunner {
                account: deps.list.is_some(),
                orc: Orchestrator::new(deps),
            };
            let schedule = Schedule::read(st.conn());
            let mut s = Scheduler::new(&mut orc, schedule, system_now());
            s.tune = Some(Box::new(Schedule::read));
            s.ready = Some(Box::new(|c| AppSettings::read(c).setup_done));
            let worker = worker.clone();
            s.after_run = Some(Box::new(move |kind, r| {
                let _ = worker.send(Msg::RunDone {
                    kind,
                    error: r.error.clone(),
                    events: r.events.clone(),
                });
            }));
            s.next = next.clone();
            s.run(st, waiter)
        })
    }
}
