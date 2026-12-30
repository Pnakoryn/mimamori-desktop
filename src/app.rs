//! The Iced daemon: state, routing, keyboard and the window.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iced::keyboard;
use iced::widget::{center, container, operation, stack};
use iced::{Element, Size, Subscription, Task, window};
use mimamori_service::app::{AppEvent, Closed, Events, Handle, StartOptions};
use mimamori_service::app_settings::AppSettings;
use mimamori_service::engine::managed::{RowState, Snapshot};
use mimamori_service::orchestrator::Kind;
use mimamori_service::orchestrator::scheduler::Command;
use mimamori_service::paths::Dirs;
use mimamori_service::update::{self, Newer};
use mimamori_service::views::{self, Counts};
use mimamori_service::{listsync, login, store};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::events::{self, Rx};
use crate::finder::{self, Act, Outcome, Target};
use crate::frame::{self, Sidebar};
use crate::keys::{self, Shortcut};
use crate::notify;
use crate::screen::{
    self, Action, History, Nav, Route, downloads, list, releases, search, seasons, series,
    settings, setup, torrents, up_next,
};
use crate::single::{self, Claim};
use crate::theme;
use crate::tray::{self, Close, Told, Tray, TrayMsg, TrayStatus};

#[derive(Debug, Default)]
pub struct Screens {
    up_next: up_next::State,
    list: list::State,
    series: series::State,
    releases: releases::State,
    seasons: seasons::State,
    search: search::State,
    torrents: torrents::State,
    downloads: downloads::State,
    settings: settings::State,
    setup: setup::State,
}

/// The start of the tray, which answers later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayStart {
    /// It answered, or was never asked for.
    Done,
    Asked,
    /// The window closed meanwhile; what that does depends on the answer.
    CloseWaits,
}

type Shared<T> = Arc<Mutex<Option<UnboundedReceiver<T>>>>;

pub struct App {
    history: History,
    sidebar: Sidebar,
    message: String,
    screens: Screens,
    /// Open while there is one.
    finder: Option<finder::State>,
    /// The run the user asked for, until it ends.
    asked: Option<Kind>,
    handle: Handle,
    events: Shared<AppEvent>,
    show: Shared<()>,
    window: Option<window::Id>,
    tray: Option<Tray>,
    tray_status: TrayStatus,
    tray_start: TrayStart,
    tray_rx: Shared<TrayMsg>,
    told: Told,
    paused_all: bool,
    last_sync: Option<i64>,
    sync_failed: bool,
    pending_edits: usize,
    logged_out: bool,
}

const UPDATE_EVERY: Duration = Duration::from_hours(24);

const SETTING_TOLD_TRAY: &str = "app.told_tray";
const SETTING_TOLD_NO_TRAY: &str = "app.told_no_tray";

/// Unix seconds.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// What a `Torrents` snapshot sets in the sidebar: speeds and the running downloads.
fn apply_torrents(sidebar: &mut Sidebar, s: &Snapshot) {
    sidebar.down_bps = s.down_bps;
    sidebar.up_bps = s.up_bps;
    let n = s
        .rows
        .iter()
        .filter(|r| r.state == RowState::Downloading)
        .count();
    sidebar.downloads = u32::try_from(n).unwrap_or(u32::MAX);
}

/// `packaging/mimamori-desktop.svg` at 64 px.
const ICON: &[u8] = include_bytes!("../packaging/mimamori-desktop.png");

const WINDOW: Size = Size::new(1280.0, 900.0);

/// Whether the window fits on a screen of this logical size, with 100 px for its title bar and
/// a taskbar.
fn fits(screen: Size) -> bool {
    screen.width >= WINDOW.width && screen.height >= WINDOW.height + 100.0
}

/// Opens the window in the middle of the screen, or maximised when it would not fit.
fn open_window() -> (window::Id, Task<Message>) {
    let (id, open) = window::open(window_settings());
    let sized = open.then(|id| {
        window::monitor_size(id).then(move |screen| {
            if screen.is_some_and(|s| !fits(s)) {
                window::maximize(id, true)
            } else {
                Task::none()
            }
        })
    });
    (id, sized)
}

fn window_settings() -> window::Settings {
    window::Settings {
        size: WINDOW,
        position: window::Position::Centered,
        icon: window::icon::from_file_data(ICON, None).ok(),
        // The desktop finds the window's name and icon through the desktop entry of this id.
        #[cfg(target_os = "linux")]
        platform_specific: window::settings::PlatformSpecific {
            application_id: "mimamori-desktop".to_owned(),
            ..window::settings::PlatformSpecific::default()
        },
        ..window::Settings::default()
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Nav(Nav),
    Key(keyboard::Event),
    Finder(finder::Message),
    Service(Arc<AppEvent>),
    Show,
    WindowClosed(window::Id),
    /// The window closed; carries the `app.tray` setting read just now.
    Closing(bool),
    TrayStarted((TrayStatus, Option<Tray>)),
    Tray(Arc<TrayMsg>),
    TrayDone(Result<(), String>),
    /// The sidebar's counts, the edits waiting, the last sync and whether nobody is logged in.
    Counts(Result<(Counts, usize, Option<i64>, bool), Closed>),
    /// Look for a newer version, when the setting is on.
    CheckUpdate,
    Update(Result<Option<Newer>, String>),
    Quit,
    Exited,
    UpNext(up_next::Message),
    List(list::Message),
    Series(series::Message),
    Releases(releases::Message),
    Seasons(seasons::Message),
    Search(search::Message),
    Torrents(torrents::Message),
    Downloads(downloads::Message),
    Settings(settings::Message),
    Setup(setup::Message),
}

impl App {
    #[must_use]
    pub fn new(
        start: Route,
        handle: Handle,
        events: Shared<AppEvent>,
        show: Shared<()>,
        window: Option<window::Id>,
        tray_rx: Shared<TrayMsg>,
        told: Told,
    ) -> Self {
        let history = History::new(start);
        let sidebar = Sidebar {
            current: history.section(),
            ..Sidebar::default()
        };
        Self {
            history,
            sidebar,
            message: String::new(),
            screens: Screens::default(),
            finder: None,
            asked: None,
            handle,
            events,
            show,
            window,
            tray: None,
            tray_status: TrayStatus::Off,
            tray_start: TrayStart::Done,
            tray_rx,
            told,
            paused_all: false,
            last_sync: None,
            sync_failed: false,
            pending_edits: 0,
            logged_out: false,
        }
    }

    fn counts(&self) -> Task<Message> {
        let h = self.handle.clone();
        Task::perform(
            async move {
                h.call(|st, ctx| {
                    (
                        views::sidebar_counts(st.conn(), ctx.now).unwrap_or_default(),
                        listsync::queue::pending(st.conn()).map_or(0, |p| p.len()),
                        store::last_run_start(
                            st.conn(),
                            &[Kind::Sync.as_str(), Kind::Run.as_str()],
                        )
                        .ok()
                        .flatten(),
                        matches!(login::load(st.conn(), &ctx.dirs.config), Ok(None)),
                    )
                })
                .await
            },
            Message::Counts,
        )
    }

    fn refresh_sync(&mut self) {
        if self.logged_out {
            "AniList: not logged in".clone_into(&mut self.sidebar.sync);
            return;
        }
        self.sidebar.sync =
            frame::sync_line(self.last_sync, now(), self.sync_failed, self.pending_edits);
    }

    fn service(&mut self, e: &AppEvent) -> Task<Message> {
        let mut tasks = Vec::new();
        if let Some((t, b)) = notify::from_event(e) {
            notify::show(&t, &b);
        }
        match e {
            AppEvent::Torrents(s) => {
                apply_torrents(&mut self.sidebar, s);
                if s.paused_all != self.paused_all {
                    self.paused_all = s.paused_all;
                    if let Some(t) = &self.tray {
                        iced::futures::executor::block_on(tray::set_paused(t, s.paused_all));
                    }
                }
            }
            AppEvent::RunFinished { kind, error } => {
                if matches!(kind, Kind::Sync | Kind::Run) {
                    self.sync_failed = error.is_some();
                    self.refresh_sync();
                }
                if self.asked == Some(*kind) {
                    self.asked = None;
                    self.message = match (error, kind) {
                        (Some(e), Kind::Scan) => format!("The rescan failed: {e}"),
                        (Some(e), _) => format!("The check failed: {e}"),
                        (None, Kind::Scan) => "Library rescanned.".to_owned(),
                        (None, _) => "Check finished.".to_owned(),
                    };
                }
                tasks.push(self.counts());
            }
            AppEvent::Player(_) => tasks.push(self.counts()),
            _ => {}
        }
        tasks.push(self.screen_event(e));
        Task::batch(tasks)
    }

    /// Hand a service event to the current screen.
    fn screen_event(&mut self, e: &AppEvent) -> Task<Message> {
        match self.history.current() {
            Route::UpNext => {
                let a = self.screens.up_next.event(e);
                self.act(a, |app, r| {
                    screen::up_next::request(&app.handle, r).map(Message::UpNext)
                })
            }
            Route::List => {
                let a = self.screens.list.event(e);
                self.act(a, |app, r| {
                    screen::list::request(&app.handle, r).map(Message::List)
                })
            }
            Route::Seasons => {
                let a = self.screens.seasons.event(e);
                self.act(a, |app, r| {
                    screen::seasons::request(&app.handle, r).map(Message::Seasons)
                })
            }
            Route::Search => {
                let a = self.screens.search.event(e);
                self.act(a, |app, r| {
                    screen::search::request(&app.handle, r).map(Message::Search)
                })
            }
            Route::Torrents(_) => {
                let a = self.screens.torrents.event(e);
                self.act(a, |app, r| {
                    screen::torrents::request(&app.handle, r).map(Message::Torrents)
                })
            }
            Route::Downloads => {
                let a = self.screens.downloads.event(e);
                self.act(a, |app, r| {
                    screen::downloads::request(&app.handle, r).map(Message::Downloads)
                })
            }
            Route::Settings => {
                let a = self.screens.settings.event(e);
                self.act(a, |app, r| {
                    screen::settings::request(&app.handle, r).map(Message::Settings)
                })
            }
            Route::Series(_) => {
                let a = self.screens.series.event(e);
                self.act(a, |app, r| {
                    screen::series::request(&app.handle, r).map(Message::Series)
                })
            }
            Route::Releases { .. } => {
                let a = self.screens.releases.event(e);
                self.act(a, |app, r| {
                    screen::releases::request(&app.handle, r).map(Message::Releases)
                })
            }
            Route::Setup => {
                let a = self.screens.setup.event(e);
                self.act(a, |app, r| {
                    screen::setup::request(&app.handle, r).map(Message::Setup)
                })
            }
        }
    }

    fn show_window(&mut self) -> Task<Message> {
        if let Some(id) = self.window {
            window::gain_focus(id)
        } else {
            let (id, open) = open_window();
            self.window = Some(id);
            open
        }
    }

    /// The window closed: hide it into the tray or quit, and give each notice once.
    fn closing(&mut self, keep: bool) -> Task<Message> {
        if keep && self.tray_start != TrayStart::Done {
            self.tray_start = TrayStart::CloseWaits;
            return Task::none();
        }
        let close = tray::on_close(self.tray_status, keep, self.told);
        let (key, tell, title, body) = match close {
            Close::Hide { tell } => (
                SETTING_TOLD_TRAY,
                tell,
                "mimamori is still running",
                "Closing the window keeps mimamori in the tray. Quit from the tray menu.",
            ),
            Close::Quit { tell } => (
                SETTING_TOLD_NO_TRAY,
                tell,
                "mimamori quit",
                "No system tray was found, so closing the window quits mimamori.",
            ),
        };
        let mut told = Task::none();
        if tell {
            notify::show(title, body);
            if key == SETTING_TOLD_TRAY {
                self.told.tray = true;
            } else {
                self.told.no_host = true;
            }
            let h = self.handle.clone();
            told = Task::perform(
                async move {
                    h.call(move |st, _| {
                        let _ = store::set_setting(st.conn(), key, &true.into(), now());
                    })
                    .await
                },
                |_| (),
            )
            .discard();
        }
        if matches!(close, Close::Quit { .. }) {
            // The service stops only after the notice is remembered.
            told.chain(self.quit())
        } else {
            told
        }
    }

    fn tray_started(&mut self, status: TrayStatus, tray: Option<Tray>) -> Task<Message> {
        self.tray_status = status;
        let start = std::mem::replace(&mut self.tray_start, TrayStart::Done);
        self.tray = tray;
        // A Torrents snapshot handled before the tray was up did not reach its menu.
        if let Some(t) = &self.tray {
            iced::futures::executor::block_on(tray::set_paused(t, self.paused_all));
        }
        // Shown again meanwhile (a second start): the close no longer counts.
        if start == TrayStart::CloseWaits && self.window.is_none() {
            self.closing(true)
        } else {
            Task::none()
        }
    }

    fn say_err(&mut self, r: Result<(), String>) -> Task<Message> {
        if let Err(e) = r {
            self.message = e;
        }
        Task::none()
    }

    fn tray_msg(&mut self, m: TrayMsg) -> Task<Message> {
        let pause = match m {
            TrayMsg::Show => return self.show_window(),
            TrayMsg::Quit => return self.quit(),
            TrayMsg::PauseAll => true,
            TrayMsg::ResumeAll => false,
        };
        let h = self.handle.clone();
        Task::perform(
            async move {
                h.call(move |_, ctx| {
                    if pause {
                        ctx.engine.pause_all()
                    } else {
                        ctx.engine.resume_all()
                    }
                    .map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|Closed| Err("the service is stopped".to_string()))
            },
            Message::TrayDone,
        )
    }

    /// Stop the service off the UI thread, then exit.
    fn quit(&self) -> Task<Message> {
        let h = self.handle.clone();
        Task::perform(
            async move {
                let _ = tokio::task::spawn_blocking(move || h.shutdown()).await;
            },
            |()| Message::Exited,
        )
    }

    /// Asks the release feed off the UI thread; a failed check says nothing and the next day's
    /// tries again.
    fn check_update(&self) -> Task<Message> {
        let h = self.handle.clone();
        Task::perform(
            async move {
                let on = h
                    .call(|st, _| AppSettings::read(st.conn()).update_check)
                    .await;
                if on != Ok(true) {
                    return Ok(None);
                }
                tokio::task::spawn_blocking(|| {
                    update::check(update::FEED, env!("CARGO_PKG_VERSION"))
                })
                .await
                .map_err(|e| e.to_string())?
            },
            Message::Update,
        )
    }

    fn counted(
        &mut self,
        (c, pending, last, logged_out): &(Counts, usize, Option<i64>, bool),
    ) -> Task<Message> {
        self.logged_out = *logged_out;
        self.screens.up_next.logged_out = *logged_out;
        self.screens.list.logged_out = *logged_out;
        self.screens.seasons.logged_out = *logged_out;
        self.screens.search.logged_out = *logged_out;
        self.sidebar.up_next = u32::try_from(c.up_next).unwrap_or(u32::MAX);
        self.pending_edits = *pending;
        self.last_sync = *last;
        self.refresh_sync();
        Task::none()
    }

    fn settings(&mut self, m: settings::Message) -> Task<Message> {
        let account = matches!(
            m,
            settings::Message::LoggedIn(Ok(_)) | settings::Message::LoggedOut(Ok(()))
        );
        let a = self.screens.settings.update(m);
        let t = self.act(a, |app, r| {
            screen::settings::request(&app.handle, r).map(Message::Settings)
        });
        if account {
            Task::batch([t, self.counts()])
        } else {
            t
        }
    }

    fn setup(&mut self, m: setup::Message) -> Task<Message> {
        let done = matches!(m, setup::Message::Finished(Ok(())));
        let a = self.screens.setup.update(m);
        let t = self.act(a, |app, r| {
            screen::setup::request(&app.handle, r).map(Message::Setup)
        });
        if done {
            Task::batch([t, self.counts()])
        } else {
            t
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Nav(n) => {
                self.history.top(n);
                self.enter()
            }
            Message::Key(keyboard::Event::KeyPressed {
                key,
                modifiers,
                repeat,
                ..
            }) if !(repeat && keys::once(&key)) => self.press(&key, modifiers),
            Message::Finder(m) => match self.finder.as_mut().map(|f| f.update(m)) {
                Some(o) => self.found(o),
                None => Task::none(),
            },
            // A failed update check says nothing and leaves a notice already shown.
            Message::Key(_) | Message::Counts(Err(Closed)) | Message::Update(Err(_)) => {
                Task::none()
            }
            Message::Service(e) => self.service(&e),
            Message::Show => self.show_window(),
            Message::WindowClosed(id) => {
                if self.window == Some(id) {
                    self.window = None;
                    self.finder = None;
                    let h = self.handle.clone();
                    Task::perform(
                        async move { h.call(|st, _| AppSettings::read(st.conn()).tray).await },
                        |r| Message::Closing(r.unwrap_or(false)),
                    )
                } else {
                    Task::none()
                }
            }
            Message::Closing(keep) => self.closing(keep),
            Message::TrayStarted((status, tray)) => self.tray_started(status, tray),
            Message::Tray(m) => self.tray_msg(*m),
            Message::TrayDone(r) => self.say_err(r),
            Message::Counts(Ok(c)) => self.counted(&c),
            Message::CheckUpdate => self.check_update(),
            Message::Update(Ok(n)) => {
                self.sidebar.update = n.as_ref().map_or_else(String::new, |n| n.version.clone());
                self.screens.settings.newer = n;
                Task::none()
            }
            Message::Quit => self.quit(),
            Message::Exited => iced::exit(),
            Message::UpNext(m) => {
                let a = self.screens.up_next.update(m);
                self.act(a, |app, r| {
                    screen::up_next::request(&app.handle, r).map(Message::UpNext)
                })
            }
            Message::List(m) => {
                let a = self.screens.list.update(m);
                self.act(a, |app, r| {
                    screen::list::request(&app.handle, r).map(Message::List)
                })
            }
            Message::Series(m) => {
                let a = self.screens.series.update(m);
                self.act(a, |app, r| {
                    screen::series::request(&app.handle, r).map(Message::Series)
                })
            }
            Message::Releases(m) => {
                let a = self.screens.releases.update(m);
                self.act(a, |app, r| {
                    screen::releases::request(&app.handle, r).map(Message::Releases)
                })
            }
            Message::Seasons(m) => {
                let a = self.screens.seasons.update(m);
                self.act(a, |app, r| {
                    screen::seasons::request(&app.handle, r).map(Message::Seasons)
                })
            }
            Message::Search(m) => {
                let a = self.screens.search.update(m);
                self.act(a, |app, r| {
                    screen::search::request(&app.handle, r).map(Message::Search)
                })
            }
            Message::Torrents(m) => {
                let a = self.screens.torrents.update(m);
                self.act(a, |app, r| {
                    screen::torrents::request(&app.handle, r).map(Message::Torrents)
                })
            }
            Message::Downloads(m) => {
                let a = self.screens.downloads.update(m);
                self.act(a, |app, r| {
                    screen::downloads::request(&app.handle, r).map(Message::Downloads)
                })
            }
            Message::Settings(m) => self.settings(m),
            Message::Setup(m) => self.setup(m),
        }
    }

    /// A key press: the finder's while it is open, else a shortcut of the page.
    fn press(&mut self, key: &keyboard::Key, modifiers: keyboard::Modifiers) -> Task<Message> {
        if let Some(f) = &mut self.finder {
            let o = f.press(key, modifiers);
            return self.found(o);
        }
        match keys::shortcut(key, modifiers, self.history.current()) {
            Some(s) => self.shortcut(s),
            None => Task::none(),
        }
    }

    /// What a message or a key in the finder leads to.
    fn found(&mut self, o: Outcome) -> Task<Message> {
        match o {
            Outcome::Nothing => return Task::none(),
            Outcome::Say(e) => return self.say_err(Err(e)),
            Outcome::Close => {
                self.finder = None;
                return Task::none();
            }
            Outcome::Open(Target::Series(id)) => self.history.go(Route::Series(id)),
            Outcome::Open(Target::Screen(n)) => self.history.top(n),
            Outcome::Open(Target::Setting(name)) => {
                self.history.top(Nav::Settings);
                let t = self.enter();
                self.screens.settings.mark(Some(name));
                return t;
            }
            Outcome::Open(Target::Action(a)) => {
                self.finder = None;
                return self.act_on(a);
            }
        }
        self.enter()
    }

    /// The actions the finder offers on this page.
    fn actions(&self) -> Vec<finder::Entry> {
        let mut all = match self.history.current() {
            Route::UpNext => self.screens.up_next.finder_action().into_iter().collect(),
            Route::Series(_) => self.screens.series.finder_actions(),
            _ => Vec::new(),
        };
        all.extend(finder::everywhere(self.paused_all));
        // Last, so that "pause" means the downloads before the list "Paused".
        if matches!(self.history.current(), Route::Series(_)) {
            all.extend(self.screens.series.finder_statuses());
        }
        all
    }

    /// Does what the finder offered, as the page's own button would.
    fn act_on(&mut self, a: Act) -> Task<Message> {
        // The player or a run may have changed the page while the finder was open.
        let there = Target::Action(a);
        if !self.actions().iter().any(|e| e.target() == there) {
            "This changed meanwhile; nothing was done.".clone_into(&mut self.message);
            return Task::none();
        }
        let m = match a {
            Act::Play { .. } if *self.history.current() == Route::UpNext => {
                Message::UpNext(up_next::Message::Play(0))
            }
            Act::Play { ep, .. } => Message::Series(series::Message::PlayEpisode(ep)),
            Act::Watched { .. } => Message::Series(series::Message::Step(1)),
            Act::Status { status, .. } => Message::Series(series::Message::Status(status)),
            Act::OpenFolder(_) => Message::Series(series::Message::OpenFolder),
            Act::PauseAll => Message::Tray(Arc::new(TrayMsg::PauseAll)),
            Act::ResumeAll => Message::Tray(Arc::new(TrayMsg::ResumeAll)),
            Act::CheckNow => {
                self.ask(Kind::Run, Command::CheckNow, "Checking now…");
                return Task::none();
            }
            Act::Rescan => {
                let scan = Command::Run {
                    kind: Kind::Scan,
                    series_ids: Vec::new(),
                };
                self.ask(Kind::Scan, scan, "Rescanning the library…");
                return Task::none();
            }
        };
        self.update(m)
    }

    /// Starts a run and says so; its end is said when it comes.
    fn ask(&mut self, kind: Kind, c: Command, said: &str) {
        self.handle.command(c);
        self.asked = Some(kind);
        said.clone_into(&mut self.message);
    }

    fn shortcut(&mut self, s: Shortcut) -> Task<Message> {
        match s {
            Shortcut::Go(n) => {
                self.history.top(n);
                self.enter()
            }
            Shortcut::FocusSearch => {
                self.history.top(Nav::Search);
                let t = self.enter();
                Task::batch([t, operation::focus(search::BOX)])
            }
            Shortcut::Finder => {
                self.finder = Some(finder::State::new(self.actions()));
                Task::batch([
                    operation::focus(finder::BOX),
                    finder::load(&self.handle).map(Message::Finder),
                ])
            }
            Shortcut::Back => {
                self.history.back();
                self.enter()
            }
            Shortcut::Enter | Shortcut::Plus | Shortcut::Minus => match self.history.current() {
                Route::UpNext => {
                    let a = self.screens.up_next.shortcut(s);
                    self.act(a, |app, r| {
                        screen::up_next::request(&app.handle, r).map(Message::UpNext)
                    })
                }
                Route::Series(_) => {
                    let a = self.screens.series.shortcut(s);
                    self.act(a, |app, r| {
                        screen::series::request(&app.handle, r).map(Message::Series)
                    })
                }
                _ => Task::none(),
            },
        }
    }

    fn act<R>(
        &mut self,
        a: Action<R>,
        run: impl FnOnce(&mut Self, R) -> Task<Message>,
    ) -> Task<Message> {
        match a {
            Action::None => Task::none(),
            Action::Go(r) => {
                self.history.go(r);
                self.enter()
            }
            Action::Back => {
                self.history.back();
                self.enter()
            }
            Action::Say(s) => {
                self.message = s;
                Task::none()
            }
            Action::Request(r) => run(self, r),
        }
    }

    /// Tell the new current route's screen it is shown.
    fn enter(&mut self) -> Task<Message> {
        // What the last page said is about that page.
        self.message.clear();
        self.finder = None;
        self.screens.settings.mark(None);
        self.sidebar.current = self.history.section();
        let route = self.history.current().clone();
        let s = &mut self.screens;
        match route {
            Route::UpNext => {
                let a = s.up_next.enter(&route);
                self.act(a, |app, r| {
                    screen::up_next::request(&app.handle, r).map(Message::UpNext)
                })
            }
            Route::List => {
                let a = s.list.enter(&route);
                self.act(a, |app, r| {
                    screen::list::request(&app.handle, r).map(Message::List)
                })
            }
            Route::Seasons => {
                let a = s.seasons.enter(&route);
                self.act(a, |app, r| {
                    screen::seasons::request(&app.handle, r).map(Message::Seasons)
                })
            }
            Route::Search => {
                let a = s.search.enter(&route);
                self.act(a, |app, r| {
                    screen::search::request(&app.handle, r).map(Message::Search)
                })
            }
            Route::Torrents(_) => {
                let a = s.torrents.enter(&route);
                self.act(a, |app, r| {
                    screen::torrents::request(&app.handle, r).map(Message::Torrents)
                })
            }
            Route::Downloads => {
                let a = s.downloads.enter(&route);
                self.act(a, |app, r| {
                    screen::downloads::request(&app.handle, r).map(Message::Downloads)
                })
            }
            Route::Settings => {
                let a = s.settings.enter(&route);
                self.act(a, |app, r| {
                    screen::settings::request(&app.handle, r).map(Message::Settings)
                })
            }
            Route::Series(_) => {
                let a = s.series.enter(&route);
                self.act(a, |app, r| {
                    screen::series::request(&app.handle, r).map(Message::Series)
                })
            }
            Route::Releases { .. } => {
                let a = s.releases.enter(&route);
                self.act(a, |app, r| {
                    screen::releases::request(&app.handle, r).map(Message::Releases)
                })
            }
            Route::Setup => {
                let a = s.setup.enter(&route);
                self.act(a, |app, r| {
                    screen::setup::request(&app.handle, r).map(Message::Setup)
                })
            }
        }
    }

    #[must_use]
    pub fn view(&self, _: window::Id) -> Element<'_, Message> {
        let s = &self.screens;
        let content: Element<'_, Message> = match self.history.current() {
            Route::Setup => {
                return container(center(s.setup.view().map(Message::Setup)))
                    .width(iced::Length::Fill)
                    .height(iced::Length::Fill)
                    .into();
            }
            Route::UpNext => s.up_next.view().map(Message::UpNext),
            Route::List => s.list.view().map(Message::List),
            Route::Seasons => s.seasons.view().map(Message::Seasons),
            Route::Search => s.search.view().map(Message::Search),
            Route::Torrents(_) => s.torrents.view().map(Message::Torrents),
            Route::Downloads => s.downloads.view().map(Message::Downloads),
            Route::Settings => s.settings.view().map(Message::Settings),
            Route::Series(_) => s.series.view().map(Message::Series),
            Route::Releases { .. } => s.releases.view().map(Message::Releases),
        };
        // Always a stack, so that opening the finder does not reset the page under it.
        stack![frame::view(
            &self.sidebar,
            Message::Nav,
            content,
            &self.message
        )]
        .push(self.finder.as_ref().map(|f| f.view().map(Message::Finder)))
        .into()
    }

    /// Only keys no widget captured arrive here (see `keys::shortcut`), except while the finder
    /// is open: its box would keep Escape for itself.
    pub fn subscription(&self) -> Subscription<Message> {
        let keys = if self.finder.is_some() {
            iced::event::listen_with(|e, _, _| match e {
                iced::Event::Keyboard(e) => Some(Message::Key(e)),
                _ => None,
            })
        } else {
            keyboard::listen().map(Message::Key)
        };
        Subscription::batch([
            keys,
            iced::time::every(UPDATE_EVERY).map(|_| Message::CheckUpdate),
            events::subscription(Rx(self.events.clone(), "service")).map(Message::Service),
            events::subscription(Rx(self.show.clone(), "show")).map(|_| Message::Show),
            events::subscription(Rx(self.tray_rx.clone(), "tray")).map(Message::Tray),
            window::close_events().map(Message::WindowClosed),
        ])
    }
}

/// The tray at boot: the setting, the notices already given, and the click channel.
struct TrayInit {
    enabled: bool,
    told: Told,
    tx: UnboundedSender<TrayMsg>,
    rx: UnboundedReceiver<TrayMsg>,
}

/// What `boot` takes once.
type Parts = (Handle, Events, UnboundedReceiver<()>, bool, TrayInit);

fn boot_with(parts: &Mutex<Option<Parts>>) -> (App, Task<Message>) {
    let (handle, events, show, setup_done, tray_init) = parts
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .expect("booted once");
    let (id, open) = open_window();
    let start = if setup_done {
        Route::UpNext
    } else {
        Route::Setup
    };
    let mut app = App::new(
        start,
        handle,
        Arc::new(Mutex::new(Some(events.0))),
        Arc::new(Mutex::new(Some(show))),
        Some(id),
        Arc::new(Mutex::new(Some(tray_init.rx))),
        tray_init.told,
    );
    let counts = if setup_done {
        app.counts()
    } else {
        Task::none()
    };
    let tray = if tray_init.enabled {
        app.tray_start = TrayStart::Asked;
        start_tray(tray_init.tx)
    } else {
        Task::none()
    };
    // The start screen gets its `enter` request like any screen the user goes to: Setup loads
    // the library folder and the account, Up next its rows.
    let entered = app.enter();
    let update = app.check_update();
    (app, Task::batch([open, counts, tray, entered, update]))
}

/// On Linux ksni runs on the tokio runtime, so it starts as a task.
#[cfg(target_os = "linux")]
fn start_tray(tx: UnboundedSender<TrayMsg>) -> Task<Message> {
    Task::perform(tray::start(tx), Message::TrayStarted)
}

/// tray-icon must be built on the main thread, which boot runs on.
#[cfg(not(target_os = "linux"))]
fn start_tray(tx: UnboundedSender<TrayMsg>) -> Task<Message> {
    Task::done(Message::TrayStarted(iced::futures::executor::block_on(
        tray::start(tx),
    )))
}

/// The fonts the package put next to the binary (`scripts/appimage.sh`), for Japanese titles on
/// a system without a CJK font. None in a plain build.
fn shipped_fonts() -> Vec<Vec<u8>> {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| Some(p.parent()?.parent()?.join("share/mimamori-desktop/fonts")))
    else {
        return Vec::new();
    };
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read(e.path()).ok())
        .collect()
}

/// Run the app.
///
/// # Errors
/// Fails when there is no home folder, the service cannot start, a running start cannot be
/// reached, or the window system cannot start.
pub fn run() -> Result<(), String> {
    let (show_tx, show_rx) = unbounded_channel::<()>();
    match single::claim(single::NAME) {
        Ok(Claim::Second) => return Ok(()),
        Ok(Claim::First(listener)) => {
            single::serve(listener, move || {
                let _ = show_tx.send(());
            });
        }
        Err(e @ single::ClaimError::Bind(_)) => eprintln!("mimamori: single instance: {e}"),
        Err(e @ single::ClaimError::Unreachable(_)) => return Err(e.to_string()),
    }
    let dirs = Dirs::from_os().ok_or_else(|| "no home folder".to_string())?;
    dirs.create_all().map_err(|e| e.to_string())?;
    let (handle, events) = Handle::start(
        dirs,
        StartOptions {
            engine: None,
            offline: false,
        },
    )
    .map_err(|e| e.to_string())?;
    let setup_done = iced::futures::executor::block_on(
        handle.call(|st, _| AppSettings::read(st.conn()).setup_done),
    )
    .unwrap_or(false);
    let (enabled, told_tray, told_no_host) =
        iced::futures::executor::block_on(handle.call(|st, _| {
            let told = |key| {
                store::get_setting(st.conn(), key)
                    .ok()
                    .flatten()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            };
            (
                AppSettings::read(st.conn()).tray,
                told(SETTING_TOLD_TRAY),
                told(SETTING_TOLD_NO_TRAY),
            )
        }))
        .unwrap_or((false, false, false));
    let (tray_tx, tray_rx) = unbounded_channel();
    let tray_init = TrayInit {
        enabled,
        told: Told {
            tray: told_tray,
            no_host: told_no_host,
        },
        tx: tray_tx,
        rx: tray_rx,
    };
    let parts = Mutex::new(Some((handle, events, show_rx, setup_done, tray_init)));
    let mut daemon = iced::daemon(move || boot_with(&parts), App::update, App::view);
    for font in shipped_fonts() {
        daemon = daemon.font(font);
    }
    daemon
        .title(|_: &App, _| "mimamori".into())
        .theme(|_: &App, _| theme::theme())
        .subscription(App::subscription)
        .run()
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
