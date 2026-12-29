//! Settings (docs/UI.md "Settings"): one scrolling page of groups, each row a label with a
//! hint and its control. Every setting lives in the database. This part holds the `AniList`,
//! Library, Player and App groups.
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use iced::widget::{
    Column, Id, button, checkbox, column, container, mouse_area, operation, pick_list, radio, row,
    scrollable, selector, text, text_input,
};
use iced::{Element, Length, Task};
use mimamori_service::app::{AppEvent, Closed, Ctx, Handle};
use mimamori_service::app_settings::{
    self, AppSettings, PlayerKind, PlayerSetting, RESOLUTIONS, SourceKind,
};
use mimamori_service::dispatch::SETTING_MODE;
use mimamori_service::engine::managed::{
    EngineSettings, SETTING_DOWNLOAD_LIMIT, SETTING_LISTEN_PORT, SETTING_MAX_ACTIVE,
    SETTING_SEED_ACTION, SETTING_SEED_RATIO, SETTING_SEED_TIME, SETTING_UPLOAD_LIMIT, SETTING_UPNP,
    SeedAction,
};
use mimamori_service::orchestrator::result::Kind as RunKind;
use mimamori_service::orchestrator::scheduler::Command;
use mimamori_service::store::{self, LibraryRoot, Store};
use mimamori_service::update::Newer;
use mimamori_service::{login, player};

use super::{Action, Route};
use crate::theme;

const CLOSED: &str = "The service has stopped.";
const DAY: i64 = 86_400;
const NOT_A_NUMBER: &str = "Enter a number.";
const LAST_SOURCE: &str = "Keep at least one source.";

/// The scrolling page.
const PAGE: &str = "settings-page";

/// Every setting, with its group: what the finder offers.
pub const ROWS: [(&str, &str); 21] = [
    ("Account", "AniList"),
    ("Library folder", "Library"),
    ("More folders", "Library"),
    ("Player", "Player"),
    ("Path", "Player"),
    ("Extra arguments", "Player"),
    ("Sources", "Releases"),
    ("New episodes", "Releases"),
    ("Resolution", "Releases"),
    ("Preferred groups", "Releases"),
    ("Download limit", "Downloads"),
    ("Upload limit", "Downloads"),
    ("Active downloads", "Downloads"),
    ("When a download finishes", "Downloads"),
    ("Seed ratio", "Downloads"),
    ("Seed time", "Downloads"),
    ("Listening port", "Downloads"),
    ("UPnP", "Downloads"),
    ("Look for a newer version", "App"),
    ("Keep running in the tray", "App"),
    ("Notifications", "App"),
];

/// What the page shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Data {
    pub account: Option<String>,
    /// The ID of the user's `AniList` client, when one is stored.
    pub client_id: Option<u64>,
    /// Seconds until the login expires (negative once expired); `Some` within 14 days only.
    pub expires_in: Option<i64>,
    pub roots: Vec<LibraryRoot>,
    /// The id of the root new series go into.
    pub download_root: Option<i64>,
    pub app: AppSettings,
    pub found_player: Option<PathBuf>,
}

/// The settings the Releases and Downloads groups edit beyond `Data`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Extra {
    /// New episodes download on their own (`downloads.mode` is "auto").
    pub mode_auto: bool,
    /// The global preferred groups, by rank.
    pub groups: Vec<String>,
    pub engine: EngineSettings,
}

/// A text box of the Releases and Downloads groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Groups,
    DownloadLimit,
    UploadLimit,
    MaxActive,
    SeedRatio,
    SeedTime,
    ListenPort,
}

/// One engine setting, in the engine's units.
#[derive(Debug, Clone, PartialEq)]
pub enum Engine {
    /// Bytes per second.
    DownloadLimit(u64),
    UploadLimit(u64),
    MaxActive(u32),
    SeedAction(SeedAction),
    SeedRatio(f64),
    /// Seconds.
    SeedTime(i64),
    ListenPort(i64),
    Upnp(bool),
}

impl Engine {
    fn key(&self) -> &'static str {
        match self {
            Engine::DownloadLimit(_) => SETTING_DOWNLOAD_LIMIT,
            Engine::UploadLimit(_) => SETTING_UPLOAD_LIMIT,
            Engine::MaxActive(_) => SETTING_MAX_ACTIVE,
            Engine::SeedAction(_) => SETTING_SEED_ACTION,
            Engine::SeedRatio(_) => SETTING_SEED_RATIO,
            Engine::SeedTime(_) => SETTING_SEED_TIME,
            Engine::ListenPort(_) => SETTING_LISTEN_PORT,
            Engine::Upnp(_) => SETTING_UPNP,
        }
    }

    fn write(&self, st: &Store, now: i64) -> Result<(), store::Error> {
        let (c, key) = (st.conn(), self.key());
        match self {
            Engine::DownloadLimit(n) | Engine::UploadLimit(n) => {
                store::set_setting(c, key, &(*n).into(), now)
            }
            Engine::MaxActive(n) => store::set_setting(c, key, &(*n).into(), now),
            Engine::SeedAction(a) => store::set_setting(c, key, &a.as_str().into(), now),
            Engine::SeedRatio(r) => store::set_setting(c, key, &(*r).into(), now),
            Engine::SeedTime(n) | Engine::ListenPort(n) => {
                store::set_setting(c, key, &(*n).into(), now)
            }
            Engine::Upnp(on) => store::set_setting(c, key, &(*on).into(), now),
        }
    }
}

/// The two things a finished download can do after seeding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finish(pub SeedAction);

const FINISH: [Finish; 2] = [Finish(SeedAction::Stop), Finish(SeedAction::Remove)];

impl fmt::Display for Finish {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            SeedAction::Stop => "Keep seeding to the limit, then stop",
            SeedAction::Remove => {
                "Keep seeding to the limit, then remove the torrent and keep the files"
            }
        })
    }
}

/// The players the pick list offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Mpv,
    Mpc,
}

const CHOICES: [Choice; 2] = [Choice::Mpv, Choice::Mpc];

impl Choice {
    fn kind(self) -> PlayerKind {
        match self {
            Choice::Mpv => PlayerKind::Mpv,
            Choice::Mpc => PlayerKind::Mpc,
        }
    }

    fn of(kind: PlayerKind) -> Choice {
        match kind {
            PlayerKind::Mpv => Choice::Mpv,
            PlayerKind::Mpc => Choice::Mpc,
        }
    }
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Choice::Mpv => "mpv",
            Choice::Mpc => "MPC-HC/BE",
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Loaded(Result<Data, String>),
    /// A request failed, or loading left a warning.
    Failed(String),
    LoggedOut(Result<(), String>),
    LogOut,
    Login(crate::login::Message),
    /// The login's result: the user's name.
    LoggedIn(Result<String, String>),
    ChangeLibrary,
    AddFolder,
    Remove(i64),
    Kind(Choice),
    PathInput(String),
    PathSubmit,
    ArgsInput(String),
    ArgsSubmit,
    Tray(bool),
    UpdateCheck(bool),
    /// The newer version's page.
    OpenUpdate,
    Notify(bool),
    LoadedExtra(Extra),
    Source(SourceKind, bool),
    Mode(bool),
    Resolution(&'static str),
    Input(Field, String),
    Submit(Field),
    Finish(Finish),
    Upnp(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    ScrollTo(&'static str),
    Login(crate::login::Request),
    Load,
    Logout,
    /// Ask for a folder, make it the download root, scan.
    ChangeLibrary,
    /// Ask for a folder and add it as a root, scan.
    AddFolder,
    RemoveRoot(i64),
    SetPlayer(PlayerSetting),
    SetTray(bool),
    SetUpdateCheck(bool),
    OpenUpdate(String),
    SetNotify(bool),
    SetSources(Vec<SourceKind>),
    /// `true` downloads new episodes on its own.
    SetMode(bool),
    SetResolution(String),
    /// The global preferred groups, by rank.
    SetGroups(Vec<String>),
    SetEngine(Engine),
}

type Loaded = Result<(Data, Extra, Option<String>), String>;

fn closed<T>(r: Result<Result<T, String>, Closed>) -> Result<T, String> {
    r.unwrap_or_else(|Closed| Err(CLOSED.to_string()))
}

/// Reads the page's data; the second half is a login error to show in the message bar.
fn load(st: &mut Store, ctx: &Ctx<'_>) -> Loaded {
    let c = st.conn();
    let (account, expires_in, warn) = match login::load(c, &ctx.dirs.config) {
        Ok(Some((_, rec))) => (
            // A token without its record still works; only the name is unknown.
            Some(
                rec.as_ref()
                    .map_or_else(|| "Logged in".to_owned(), |r| r.user_name.clone()),
            ),
            rec.as_ref().and_then(|r| login::expiry_warning(r, ctx.now)),
            None,
        ),
        Ok(None) => (None, None, None),
        Err(e) => (None, None, Some(e.to_string())),
    };
    let roots = store::list_library_roots(c).map_err(|e| e.to_string())?;
    let download_root = store::download_root(c)
        .map_err(|e| e.to_string())?
        .map(|r| r.id);
    let app = AppSettings::read(c);
    let found_player = app
        .player
        .as_ref()
        .and_then(|p| player::find(p.kind, &p.path));
    let mode_auto = store::get_setting(c, SETTING_MODE)
        .map_err(|e| e.to_string())?
        .is_some_and(|v| v.as_str() == Some("auto"));
    let groups = store::list_group_priority(c)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|g| g.series_id == 0)
        .map(|g| g.group)
        .collect();
    // A bad engine setting shows the defaults and a note in the message bar.
    let (engine, engine_warn) = match EngineSettings::read(c) {
        Ok(e) => (e, None),
        Err(e) => (EngineSettings::default(), Some(e.to_string())),
    };
    Ok((
        Data {
            account,
            client_id: login::client_id(c),
            expires_in,
            roots,
            download_root,
            app,
            found_player,
        },
        Extra {
            mode_auto,
            groups,
            engine,
        },
        warn.or(engine_warn),
    ))
}

/// Scrolls the page until the row `name` is at its top, or as far as it goes.
fn scroll_to(name: &'static str) -> Task<Message> {
    let ids = [Id::new(PAGE), Id::new(name)];
    let tops = selector::find_all(move |c: selector::Candidate<'_>| {
        c.id()
            .is_some_and(|id| ids.contains(id))
            .then(|| c.bounds().y)
    });
    tops.then(|tops| match tops[..] {
        [page, row] => operation::scroll_to(
            PAGE,
            operation::AbsoluteOffset {
                x: 0.0,
                y: row - page,
            },
        ),
        _ => Task::none(),
    })
}

/// Turns a load into the messages for the screen.
fn loaded(r: Loaded) -> Task<Message> {
    match r {
        Ok((data, extra, warn)) => {
            let t = Task::batch([
                Task::done(Message::Loaded(Ok(data))),
                Task::done(Message::LoadedExtra(extra)),
            ]);
            match warn {
                Some(w) => Task::batch([t, Task::done(Message::Failed(w))]),
                None => t,
            }
        }
        Err(e) => Task::done(Message::Failed(e)),
    }
}

/// Writes, then reloads the data; `scan` starts a library scan after a good write.
fn save(
    h: &Handle,
    scan: bool,
    f: impl FnOnce(&mut Store, &Ctx<'_>) -> Result<(), store::Error> + Send + 'static,
) -> Task<Message> {
    let h2 = h.clone();
    Task::perform(
        async move {
            let r = closed(
                h2.call(move |st, ctx| {
                    f(st, ctx).map_err(|e| e.to_string())?;
                    load(st, ctx)
                })
                .await,
            );
            if scan && r.is_ok() {
                h2.command(Command::Run {
                    kind: RunKind::Scan,
                    series_ids: vec![],
                });
            }
            r
        },
        std::convert::identity,
    )
    .then(loaded)
}

/// Writes, then always reloads the data (so a refused value shows the stored one); a refusal
/// goes to the message bar. With `reload`, a good write makes the scheduler and the worker
/// rebuild their sources and rules.
fn save_live(
    h: &Handle,
    reload: bool,
    f: impl FnOnce(&mut Store, &Ctx<'_>) -> Result<(), String> + Send + 'static,
) -> Task<Message> {
    let h2 = h.clone();
    Task::perform(
        async move {
            let r = closed(
                h2.call(move |st, ctx| {
                    let refused = f(st, ctx).err();
                    let ok = refused.is_none();
                    load(st, ctx).map(|(d, x, warn)| (d, x, refused.or(warn), ok))
                })
                .await,
            );
            r.map(|(d, x, warn, ok)| {
                if ok && reload {
                    h2.reload();
                }
                (d, x, warn)
            })
        },
        std::convert::identity,
    )
    .then(loaded)
}

/// Writes one engine setting, then applies the whole set live; a refusal restores the old value.
fn set_engine(st: &mut Store, ctx: &Ctx<'_>, e: &Engine) -> Result<(), String> {
    let c = st.conn();
    let key = e.key();
    let prev = store::get_setting(c, key).map_err(|e| e.to_string())?;
    e.write(st, ctx.now).map_err(|e| e.to_string())?;
    let applied = EngineSettings::read(st.conn())
        .map_err(|e| e.to_string())
        .and_then(|s| ctx.engine.set_settings(s).map_err(|e| e.to_string()));
    if applied.is_err() {
        let _ = match prev {
            Some(v) => store::set_setting(st.conn(), key, &v, ctx.now),
            None => store::delete_setting(st.conn(), key),
        };
    }
    applied
}

/// Asks for a folder, then saves with it.
fn pick(
    h: &Handle,
    f: fn(&mut Store, &Ctx<'_>, PathBuf) -> Result<(), store::Error>,
) -> Task<Message> {
    let h = h.clone();
    Task::perform(
        crate::open::pick_folder("Library folder"),
        std::convert::identity,
    )
    .then(move |p| match p {
        None => Task::none(),
        Some(p) => {
            let f2 = move |st: &mut Store, ctx: &Ctx<'_>| f(st, ctx, p);
            save(&h, true, f2)
        }
    })
}

pub fn request(h: &Handle, r: Request) -> Task<Message> {
    match r {
        Request::ScrollTo(name) => scroll_to(name),
        Request::Load => {
            let h2 = h.clone();
            Task::perform(
                async move { closed(h2.call(load).await) },
                std::convert::identity,
            )
            .then(loaded)
        }
        Request::Login(r) => crate::login::request(h, &r).map(Message::LoggedIn),
        Request::Logout => {
            let h2 = h.clone();
            Task::perform(
                async move {
                    let r = closed(
                        h2.call(|st, ctx| {
                            login::logout(st.conn(), &ctx.dirs.config).map_err(|e| e.to_string())
                        })
                        .await,
                    );
                    if r.is_ok() {
                        h2.reload();
                    }
                    r
                },
                Message::LoggedOut,
            )
        }
        Request::ChangeLibrary => pick(h, |st, ctx, path| {
            let id = store::add_library_root(st.conn(), &path, ctx.now)?;
            store::set_download_root(st.conn(), id, ctx.now)
        }),
        Request::AddFolder => pick(h, |st, ctx, path| {
            store::add_library_root(st.conn(), &path, ctx.now).map(|_| ())
        }),
        Request::RemoveRoot(id) => save(h, true, move |st, _| {
            store::remove_library_root(st.conn(), id)
        }),
        Request::SetPlayer(p) => save(h, false, move |st, ctx| {
            app_settings::set_player(st.conn(), Some(&p), ctx.now)
        }),
        Request::OpenUpdate(url) => match crate::open::url(&url) {
            Ok(()) => Task::none(),
            Err(e) => Task::done(Message::Failed(format!("Could not open the browser: {e}"))),
        },
        Request::SetUpdateCheck(on) => save(h, false, move |st, ctx| {
            app_settings::set_update_check(st.conn(), on, ctx.now)
        }),
        Request::SetTray(on) => save(h, false, move |st, ctx| {
            app_settings::set_tray(st.conn(), on, ctx.now)
        }),
        Request::SetNotify(on) => save(h, false, move |st, ctx| {
            app_settings::set_notify(st.conn(), on, ctx.now)
        }),
        Request::SetSources(list) => save_live(h, true, move |st, ctx| {
            app_settings::set_sources(st.conn(), &list, ctx.now).map_err(|e| e.to_string())
        }),
        Request::SetMode(auto) => save_live(h, true, move |st, ctx| {
            let mode = if auto { "auto" } else { "ask" };
            store::set_setting(st.conn(), SETTING_MODE, &mode.into(), ctx.now)
                .map_err(|e| e.to_string())
        }),
        Request::SetResolution(res) => save_live(h, true, move |st, ctx| {
            app_settings::set_resolution(st, &res, ctx.now).map_err(|e| e.to_string())
        }),
        Request::SetGroups(names) => save_live(h, true, move |st, _| {
            store::replace_group_priority(st.conn(), 0, &names).map_err(|e| e.to_string())
        }),
        Request::SetEngine(e) => save_live(h, false, move |st, ctx| set_engine(st, ctx, &e)),
    }
}

#[derive(Debug, Default)]
pub struct State {
    data: Option<Data>,
    login: crate::login::Form,
    /// The newer version the update check found.
    pub newer: Option<Newer>,
    /// The text boxes' contents.
    path: String,
    args: String,
    /// `None` until the Releases and Downloads settings have loaded; their groups stay hidden.
    extra: Option<Extra>,
    /// The Releases and Downloads text boxes.
    boxes: BTreeMap<Field, String>,
    /// The boxes whose text is not a number.
    bad: Vec<Field>,
    /// The row the finder opened.
    marked: Option<&'static str>,
    /// The page still has to scroll to that row.
    scroll: bool,
}

/// A whole number of `unit`s, rounded up, for the box.
fn per(n: impl TryInto<u64>, unit: u64) -> String {
    n.try_into().unwrap_or(0).div_ceil(unit).to_string()
}

fn number<T: std::str::FromStr>(text: &str) -> Option<T> {
    text.trim().parse().ok()
}

impl State {
    #[allow(clippy::unused_self)]
    pub fn event(&mut self, _e: &AppEvent) -> Action<Request> {
        Action::None
    }

    /// Marks the row `name` and scrolls to it once the page has loaded; `None` clears the mark.
    pub fn mark(&mut self, name: Option<&'static str>) {
        self.marked = name;
        self.scroll = name.is_some();
    }

    /// The scroll that waits, once every group shows.
    fn scrolled(&mut self) -> Action<Request> {
        match self.marked {
            Some(name) if self.scroll && self.data.is_some() && self.extra.is_some() => {
                self.scroll = false;
                Action::Request(Request::ScrollTo(name))
            }
            _ => Action::None,
        }
    }

    pub fn enter(&mut self, route: &Route) -> Action<Request> {
        if matches!(route, Route::Settings) {
            Action::Request(Request::Load)
        } else {
            Action::None
        }
    }

    /// The boxes' texts for the loaded settings.
    fn fill(&mut self, x: &Extra) {
        let e = &x.engine;
        self.boxes = BTreeMap::from([
            (Field::Groups, x.groups.join(", ")),
            (Field::DownloadLimit, per(e.download_limit, 1000)),
            (Field::UploadLimit, per(e.upload_limit, 1000)),
            (Field::MaxActive, e.max_active.to_string()),
            (Field::SeedRatio, e.seed_ratio.to_string()),
            (Field::SeedTime, per(e.seed_time, 3600)),
            (Field::ListenPort, e.listen_port.to_string()),
        ]);
        self.bad.clear();
    }

    /// The engine setting a box holds; `None` when it is not a number.
    fn parse(&self, f: Field) -> Option<Engine> {
        let t = self.boxes.get(&f).map_or("", String::as_str);
        match f {
            Field::Groups => None,
            Field::DownloadLimit => number::<u64>(t)?
                .checked_mul(1000)
                .map(Engine::DownloadLimit),
            Field::UploadLimit => number::<u64>(t)?.checked_mul(1000).map(Engine::UploadLimit),
            Field::MaxActive => number(t).map(Engine::MaxActive),
            Field::SeedRatio => number::<f64>(t)
                .filter(|r| r.is_finite())
                .map(Engine::SeedRatio),
            Field::SeedTime => number::<i64>(t)?.checked_mul(3600).map(Engine::SeedTime),
            Field::ListenPort => number(t).map(Engine::ListenPort),
        }
    }

    fn submit(&mut self, f: Field) -> Action<Request> {
        if f == Field::Groups {
            let names = self.boxes.get(&f).map_or("", String::as_str);
            let names = names
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect();
            return Action::Request(Request::SetGroups(names));
        }
        if let Some(e) = self.parse(f) {
            return Action::Request(Request::SetEngine(e));
        }
        if !self.bad.contains(&f) {
            self.bad.push(f);
        }
        Action::None
    }

    fn toggle_source(&self, kind: SourceKind, on: bool) -> Action<Request> {
        let Some(d) = &self.data else {
            return Action::None;
        };
        let list: Vec<SourceKind> = [SourceKind::Nyaa, SourceKind::SubsPlease]
            .into_iter()
            .filter(|k| {
                if *k == kind {
                    on
                } else {
                    d.app.sources.contains(k)
                }
            })
            .collect();
        if list.is_empty() {
            Action::Say(LAST_SOURCE.into())
        } else {
            Action::Request(Request::SetSources(list))
        }
    }

    /// The player setting with the chosen kind (or the current one) and the boxes' texts.
    fn player_with(&self, kind: Option<PlayerKind>) -> Option<PlayerSetting> {
        let kind = kind.or_else(|| {
            self.data
                .as_ref()
                .and_then(|d| d.app.player.as_ref())
                .map(|p| p.kind)
        })?;
        Some(PlayerSetting {
            kind,
            path: self.path.trim().to_owned(),
            args: self.args.trim().to_owned(),
        })
    }

    fn save_player(&self, kind: Option<PlayerKind>) -> Action<Request> {
        match self.player_with(kind) {
            Some(p) => Action::Request(Request::SetPlayer(p)),
            None => Action::Say("Choose a player first.".into()),
        }
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Loaded(Ok(d)) => {
                let (path, args) = d
                    .app
                    .player
                    .as_ref()
                    .map_or_default(|p| (p.path.clone(), p.args.clone()));
                self.login.fill(d.client_id);
                self.path = path;
                self.args = args;
                self.data = Some(d);
                self.scrolled()
            }
            Message::Loaded(Err(e)) | Message::Failed(e) | Message::LoggedOut(Err(e)) => {
                Action::Say(e)
            }
            Message::LoggedOut(Ok(())) => Action::Request(Request::Load),
            Message::Login(m) => match self.login.update(m) {
                Ok(Some(r)) => Action::Request(Request::Login(r)),
                Ok(None) => Action::None,
                Err(e) => Action::Say(e),
            },
            Message::LoggedIn(Ok(_)) => {
                self.login.ended();
                Action::Request(Request::Load)
            }
            Message::LoggedIn(Err(e)) => {
                self.login.ended();
                Action::Say(e)
            }
            Message::LogOut => Action::Request(Request::Logout),
            Message::ChangeLibrary => Action::Request(Request::ChangeLibrary),
            Message::AddFolder => Action::Request(Request::AddFolder),
            Message::Remove(id) => Action::Request(Request::RemoveRoot(id)),
            Message::Kind(c) => self.save_player(Some(c.kind())),
            Message::PathInput(s) => {
                self.path = s;
                Action::None
            }
            Message::ArgsInput(s) => {
                self.args = s;
                Action::None
            }
            Message::PathSubmit | Message::ArgsSubmit => self.save_player(None),
            Message::UpdateCheck(on) => Action::Request(Request::SetUpdateCheck(on)),
            Message::OpenUpdate => match &self.newer {
                Some(n) => Action::Request(Request::OpenUpdate(n.url.clone())),
                None => Action::None,
            },
            Message::Tray(on) => Action::Request(Request::SetTray(on)),
            Message::Notify(on) => Action::Request(Request::SetNotify(on)),
            Message::LoadedExtra(x) => {
                self.fill(&x);
                self.extra = Some(x);
                self.scrolled()
            }
            Message::Source(kind, on) => self.toggle_source(kind, on),
            Message::Mode(auto) => Action::Request(Request::SetMode(auto)),
            Message::Resolution(r) => Action::Request(Request::SetResolution(r.to_owned())),
            Message::Input(f, s) => {
                self.boxes.insert(f, s);
                self.bad.retain(|b| *b != f);
                Action::None
            }
            Message::Submit(f) => self.submit(f),
            Message::Finish(Finish(a)) => {
                Action::Request(Request::SetEngine(Engine::SeedAction(a)))
            }
            Message::Upnp(on) => Action::Request(Request::SetEngine(Engine::Upnp(on))),
        }
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let title = text("Settings").font(theme::DISPLAY).size(theme::T_XL);
        let Some(d) = &self.data else {
            return column![title].into();
        };
        let mut page = column![
            self.anilist_group(d),
            self.library_group(d),
            self.player_group(d),
        ]
        .spacing(theme::S5)
        .width(Length::Fill);
        if let Some(x) = &self.extra {
            page = page
                .push(self.releases_group(d, x))
                .push(self.downloads_group(x));
        }
        page = page.push(self.app_group(d));
        column![
            title,
            scrollable(page)
                .id(PAGE)
                .spacing(theme::S2)
                .width(Length::Fill)
                .height(Length::Fill)
        ]
        .spacing(theme::S4)
        .into()
    }

    fn anilist_group<'a>(&'a self, d: &'a Data) -> Element<'a, Message> {
        let mut control = row![text(d.account.as_deref().unwrap_or("Not logged in"))]
            .spacing(theme::S3)
            .align_y(iced::Alignment::Center);
        if d.account.is_some() {
            control = control.push(
                button("Log out")
                    .on_press(Message::LogOut)
                    .style(theme::secondary_button),
            );
        }
        let mut rows = vec![self.setting(
            "Account",
            "For your list, automatic releases and watched progress. Everything else works without it.",
            control.wrap().into(),
        )];
        if d.account.is_none() {
            // Under the row, not in its control column, which is too narrow for it in half a screen.
            rows.push(self.login.view().map(Message::Login));
        }
        if let Some(s) = d.expires_in {
            let line = if s <= 0 {
                "The login has expired.".to_owned()
            } else {
                format!("The login expires in {} days.", (s / DAY).max(1))
            };
            rows.push(
                text(line)
                    .size(theme::T_SM)
                    .style(theme::state_text(theme::State::Warn))
                    .into(),
            );
        }
        group("AniList", rows)
    }

    #[allow(clippy::unused_self)]
    fn library_group<'a>(&'a self, d: &'a Data) -> Element<'a, Message> {
        let main = d
            .roots
            .iter()
            .find(|r| Some(r.id) == d.download_root)
            .map_or_else(
                || text("No library folder.").style(theme::muted_text),
                |r| text(r.path.as_str()),
            );
        let mut more = Column::new().spacing(theme::S2);
        for r in d.roots.iter().filter(|r| Some(r.id) != d.download_root) {
            more = more.push(
                row![
                    text(r.path.as_str()).width(Length::Fill),
                    button("Remove")
                        .on_press(Message::Remove(r.id))
                        .style(theme::secondary_button),
                ]
                .spacing(theme::S3)
                .align_y(iced::Alignment::Center),
            );
        }
        more = more.push(
            button("Add folder…")
                .on_press(Message::AddFolder)
                .style(theme::secondary_button),
        );
        group(
            "Library",
            vec![
                self.setting(
                    "Library folder",
                    "Downloads go here.",
                    row![
                        main,
                        button("Change…")
                            .on_press(Message::ChangeLibrary)
                            .style(theme::secondary_button),
                    ]
                    .spacing(theme::S3)
                    .align_y(iced::Alignment::Center)
                    .wrap()
                    .into(),
                ),
                self.setting("More folders", "Scanned, never written to.", more.into()),
            ],
        )
    }

    fn player_group<'a>(&'a self, d: &'a Data) -> Element<'a, Message> {
        let selected = d.app.player.as_ref().map(|p| Choice::of(p.kind));
        let mut kind =
            Column::new()
                .spacing(theme::S2)
                .push(pick_list(CHOICES, selected, Message::Kind));
        if d.app.player.is_some() {
            kind = kind.push(match &d.found_player {
                Some(p) => text(format!("Found: {}", p.display()))
                    .size(theme::T_SM)
                    .style(theme::muted_text),
                None => text("Not found; set the path.")
                    .size(theme::T_SM)
                    .style(theme::state_text(theme::State::Warn)),
            });
        }
        let path = text_input("Find it on PATH", &self.path)
            .on_input(Message::PathInput)
            .on_submit(Message::PathSubmit)
            .size(theme::T_BASE)
            .padding(theme::S2);
        let args = text_input("", &self.args)
            .on_input(Message::ArgsInput)
            .on_submit(Message::ArgsSubmit)
            .size(theme::T_BASE)
            .padding(theme::S2);
        group(
            "Player",
            vec![
                self.setting("Player", "Plays the episodes you open.", kind.into()),
                self.setting("Path", "Empty: find it on PATH.", path.into()),
                self.setting("Extra arguments", "Split on spaces.", args.into()),
            ],
        )
    }

    /// A text box with its "Enter a number." line.
    fn boxed(&self, f: Field, placeholder: &str) -> Element<'_, Message> {
        let input = text_input(placeholder, self.boxes.get(&f).map_or("", String::as_str))
            .on_input(move |s| Message::Input(f, s))
            .on_submit(Message::Submit(f))
            .size(theme::T_BASE)
            .padding(theme::S2);
        let mut c = Column::new().spacing(theme::S1).push(input);
        if self.bad.contains(&f) {
            c = c.push(
                text(NOT_A_NUMBER)
                    .size(theme::T_SM)
                    .style(theme::state_text(theme::State::Bad)),
            );
        }
        c.into()
    }

    fn releases_group<'a>(&'a self, d: &'a Data, x: &Extra) -> Element<'a, Message> {
        let source = |kind: SourceKind, label: &'a str| {
            checkbox(d.app.sources.contains(&kind))
                .label(label)
                .on_toggle(move |on| Message::Source(kind, on))
        };
        let auto = x.mode_auto;
        let resolution = RESOLUTIONS.into_iter().find(|r| *r == d.app.resolution);
        group(
            "Releases",
            vec![
                self.setting(
                    "Sources",
                    "Where releases are searched.",
                    row![
                        source(SourceKind::Nyaa, "nyaa.si"),
                        source(SourceKind::SubsPlease, "SubsPlease"),
                    ]
                    .spacing(theme::S4)
                    .into(),
                ),
                self.setting(
                    "New episodes",
                    "What happens when a new episode is found.",
                    column![
                        mode_radio("Ask me", false, auto),
                        mode_radio("Download automatically", true, auto),
                    ]
                    .spacing(theme::S2)
                    .into(),
                ),
                self.setting(
                    "Resolution",
                    "The one ranked first.",
                    pick_list(RESOLUTIONS, resolution, Message::Resolution).into(),
                ),
                self.setting(
                    "Preferred groups",
                    "Comma-separated, best first.",
                    self.boxed(Field::Groups, "SubsPlease, Erai-raws"),
                ),
            ],
        )
    }

    fn downloads_group(&self, x: &Extra) -> Element<'_, Message> {
        let finish = FINISH.into_iter().find(|f| f.0 == x.engine.seed_action);
        group(
            "Downloads",
            vec![
                self.setting(
                    "Download limit",
                    "KB/s; 0 is no limit.",
                    self.boxed(Field::DownloadLimit, "0"),
                ),
                self.setting(
                    "Upload limit",
                    "KB/s; 0 is no limit.",
                    self.boxed(Field::UploadLimit, "0"),
                ),
                self.setting(
                    "Active downloads",
                    "At once; 0 is no limit.",
                    self.boxed(Field::MaxActive, "0"),
                ),
                self.setting(
                    "When a download finishes",
                    "After the seed ratio or time.",
                    pick_list(FINISH, finish, Message::Finish).into(),
                ),
                self.setting(
                    "Seed ratio",
                    "0 is no limit.",
                    self.boxed(Field::SeedRatio, "0"),
                ),
                self.setting(
                    "Seed time",
                    "Hours; 0 is no limit.",
                    self.boxed(Field::SeedTime, "0"),
                ),
                self.setting(
                    "Listening port",
                    "1 to 65535.",
                    self.boxed(Field::ListenPort, "6881"),
                ),
                self.setting(
                    "UPnP",
                    "Opens the port on the router.",
                    checkbox(x.engine.upnp)
                        .label("UPnP")
                        .on_toggle(Message::Upnp)
                        .into(),
                ),
                text("Connections are not encrypted. Port forwarding is UPnP only.")
                    .size(theme::T_SM)
                    .style(theme::muted_text)
                    .into(),
            ],
        )
    }

    fn app_group<'a>(&'a self, d: &'a Data) -> Element<'a, Message> {
        let toggle = |label: &'static str, hint: &'static str, on: bool, f: fn(bool) -> Message| {
            self.row(
                label,
                column![
                    checkbox(on).label(label).on_toggle(f),
                    text(hint).size(theme::T_SM).style(theme::muted_text),
                ]
                .spacing(theme::S1)
                .into(),
            )
        };
        let mut version =
            column![text(concat!("Version ", env!("CARGO_PKG_VERSION")))].spacing(theme::S2);
        if let Some(n) = &self.newer {
            version = version
                .push(text(format!("Version {} is out.", n.version)).font(theme::DISPLAY))
                .push(text(n.notes.as_str()).size(theme::T_SM))
                .push(
                    button("Open the download page")
                        .on_press(Message::OpenUpdate)
                        .style(theme::primary_button),
                );
        }
        let mut rows: Vec<Element<'a, Message>> = vec![version.into()];
        rows.extend([
            toggle(
                "Look for a newer version",
                "Asks the download page at start and once a day.",
                d.app.update_check,
                Message::UpdateCheck,
            ),
            toggle(
                "Keep running in the tray",
                "Closing the window leaves the app running.",
                d.app.tray,
                Message::Tray,
            ),
            toggle(
                "Notifications",
                "New releases to OK, finished episodes, and anything that needs you.",
                d.app.notify,
                Message::Notify,
            ),
        ]);
        group("App", rows)
    }

    /// A label with a one-line hint on the left, its control on the right.
    fn setting<'a>(
        &self,
        label: &'static str,
        hint: &'a str,
        control: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let line = row![
            column![
                text(label),
                text(hint).size(theme::T_SM).style(theme::muted_text),
            ]
            .spacing(theme::S1)
            .width(Length::FillPortion(2)),
            container(control).width(Length::FillPortion(3)),
        ]
        .spacing(theme::S4);
        self.row(label, line.into())
    }

    /// The row of the setting `name`, marked when the finder opened it.
    fn row<'a>(&self, name: &'static str, what: Element<'a, Message>) -> Element<'a, Message> {
        debug_assert!(ROWS.iter().any(|r| r.0 == name), "{name} is not in ROWS");
        let row = container(what).id(name).width(Length::Fill);
        if self.marked == Some(name) {
            row.padding(theme::S2).style(theme::marked).into()
        } else {
            row.into()
        }
    }
}

/// A radio whose label is a text widget (a radio's own label cannot be found by the tests),
/// pressable as a whole.
fn mode_radio(label: &str, auto: bool, current: bool) -> Element<'_, Message> {
    mouse_area(
        row![radio("", auto, Some(current), Message::Mode), text(label)]
            .spacing(theme::S2)
            .align_y(iced::Alignment::Center),
    )
    .on_press(Message::Mode(auto))
    .into()
}

/// A heading over rows.
fn group<'a>(title: &'a str, rows: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    column![
        text(title).font(theme::DISPLAY).size(theme::T_LG),
        Column::with_children(rows).spacing(theme::S3),
    ]
    .spacing(theme::S3)
    .into()
}
