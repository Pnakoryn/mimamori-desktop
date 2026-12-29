//! First-run setup (docs/UI.md "Setup"): log in with `AniList`, choose the library folder,
//! choose the player, then Start.
use std::path::PathBuf;

use iced::widget::{
    Column, Space, button, column, container, pick_list, row, scrollable, text, text_input,
};
use iced::{Element, Length, Task};
use mimamori_service::app::{AppEvent, Closed, Handle};
use mimamori_service::app_settings::{self, PlayerKind, PlayerSetting};
use mimamori_service::orchestrator::Kind;
use mimamori_service::orchestrator::scheduler::Command;
use mimamori_service::paths;
use mimamori_service::player;
use mimamori_service::store;

use super::{Action, Route};
use crate::{login, theme};

const CLOSED: &str = "The service has stopped.";
const CARD_WIDTH: f32 = 560.0;
const MPV: &str = "mpv";
const MPC: &str = "MPC-HC/BE";

/// What the first step knows when the screen opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Data {
    /// The logged-in user, when a token is already stored.
    pub account: Option<String>,
    /// The ID of the user's `AniList` client, when one is stored.
    pub client_id: Option<u64>,
    /// The default library folder.
    pub folder: Option<PathBuf>,
}

/// The library scan after the folder is chosen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Scan {
    #[default]
    Idle,
    Running,
    Found(usize),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Loaded(Result<Data, String>),
    Login(login::Message),
    /// Go on without an account.
    Skip,
    /// The login's result: the user's name.
    LoggedIn(Result<String, String>),
    Back,
    Next,
    Change,
    Picked(Option<PathBuf>),
    /// The folder is saved and the scan started.
    /// The id when the folder is new.
    Saved(Result<Option<i64>, String>),
    Counted(Result<usize, String>),
    /// The players found, by kind.
    Players(Vec<(PlayerKind, Option<PathBuf>)>),
    PickKind(&'static str),
    PlayerPath(String),
    /// Enter in the path box.
    Submit,
    Start,
    Finished(Result<(), String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Load,
    Login(login::Request),
    PickFolder,
    /// The folder, and the one this setup saved before, which it replaces.
    SetLibrary(PathBuf, Option<i64>),
    CountSeries,
    Finish(PlayerSetting),
}

fn closed<T>(r: Result<Result<T, String>, Closed>) -> Result<T, String> {
    r.unwrap_or_else(|Closed| Err(CLOSED.to_string()))
}

fn find_players() -> Task<Message> {
    Task::perform(
        async {
            tokio::task::spawn_blocking(|| {
                [PlayerKind::Mpv, PlayerKind::Mpc]
                    .into_iter()
                    .map(|k| (k, player::find(k, "")))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default()
        },
        Message::Players,
    )
}

pub fn request(h: &Handle, r: Request) -> Task<Message> {
    match r {
        Request::Load => {
            let h = h.clone();
            Task::perform(
                async move {
                    h.call(|st, ctx| {
                        let account = mimamori_service::login::load(st.conn(), &ctx.dirs.config)
                            .map_err(|e| e.to_string())?
                            .and_then(|(_, rec)| rec)
                            .map(|rec| rec.user_name);
                        // Back from Log out: offer the folder the library already uses.
                        let current = store::download_root(st.conn())
                            .map_err(|e| e.to_string())?
                            .map(|r| PathBuf::from(r.path));
                        Ok(Data {
                            account,
                            client_id: mimamori_service::login::client_id(st.conn()),
                            folder: current.or_else(paths::default_library),
                        })
                    })
                    .await
                },
                |r| Message::Loaded(closed(r)),
            )
        }
        Request::Login(r) => login::request(h, &r).map(Message::LoggedIn),
        Request::PickFolder => Task::perform(crate::open::pick_folder("Library folder"), |p| {
            Message::Picked(p)
        }),
        Request::SetLibrary(path, before) => {
            let h2 = h.clone();
            let save = Task::perform(
                async move {
                    let h3 = h2.clone();
                    let r = h2
                        .call(move |st, ctx| {
                            std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
                            store::choose_library(st.conn(), &path, before, ctx.now)
                                .map_err(|e| e.to_string())
                        })
                        .await;
                    let r = closed(r);
                    if r.is_ok() {
                        h3.command(Command::Run {
                            kind: Kind::Scan,
                            series_ids: vec![],
                        });
                    }
                    r
                },
                Message::Saved,
            );
            // The player step opens at once: look for the players meanwhile.
            Task::batch([save, find_players()])
        }
        Request::CountSeries => {
            let h = h.clone();
            Task::perform(
                async move {
                    // One top-level folder of the chosen root is one series; the catalog is
                    // still empty before the first sync.
                    h.call(|st, _| {
                        let root = store::download_root(st.conn()).map_err(|e| e.to_string())?;
                        let folders =
                            store::list_library_folders(st.conn()).map_err(|e| e.to_string())?;
                        Ok(
                            root.map_or(0, |r| {
                                folders.iter().filter(|f| f.root_id == r.id).count()
                            }),
                        )
                    })
                    .await
                },
                |r| Message::Counted(closed(r)),
            )
        }
        Request::Finish(p) => {
            let h = h.clone();
            let h2 = h.clone();
            Task::perform(
                async move {
                    h.call(move |st, ctx| {
                        app_settings::set_player(st.conn(), Some(&p), ctx.now)
                            .and_then(|()| app_settings::set_setup_done(st.conn(), true, ctx.now))
                            .map_err(|e| e.to_string())
                    })
                    .await
                },
                closed,
            )
            .map(move |r| {
                if r.is_ok() {
                    // The scheduler starts its jobs.
                    h2.reload();
                }
                Message::Finished(r)
            })
        }
    }
}

#[derive(Debug)]
pub struct State {
    step: u8,
    account: Option<String>,
    login: login::Form,
    error: Option<String>,
    folder: Option<PathBuf>,
    /// The library folder this setup added.
    added: Option<i64>,
    /// The folder is being saved: Back waits, so that the next choice replaces this one.
    saving: bool,
    scan: Scan,
    players: Vec<(PlayerKind, Option<PathBuf>)>,
    player: Option<PlayerSetting>,
    manual_path: String,
}

impl Default for State {
    fn default() -> Self {
        State {
            step: 1,
            account: None,
            login: login::Form::default(),
            error: None,
            folder: None,
            added: None,
            saving: false,
            scan: Scan::Idle,
            players: Vec::new(),
            player: None,
            manual_path: String::new(),
        }
    }
}

fn kind_label(k: PlayerKind) -> &'static str {
    match k {
        PlayerKind::Mpv => MPV,
        PlayerKind::Mpc => MPC,
    }
}

impl State {
    pub fn event(&mut self, e: &AppEvent) -> Action<Request> {
        let AppEvent::RunFinished {
            kind: Kind::Scan,
            error,
        } = e
        else {
            return Action::None;
        };
        match error {
            Some(e) => {
                self.scan = Scan::Failed(e.clone());
                Action::None
            }
            None => Action::Request(Request::CountSeries),
        }
    }

    pub fn enter(&mut self, route: &Route) -> Action<Request> {
        if matches!(route, Route::Setup) {
            *self = State::default();
            Action::Request(Request::Load)
        } else {
            Action::None
        }
    }

    fn found(&self, k: PlayerKind) -> Option<&PathBuf> {
        self.players
            .iter()
            .find(|(p, _)| *p == k)
            .and_then(|(_, path)| path.as_ref())
    }

    fn set_manual(&mut self, kind: PlayerKind) {
        // A path typed or found for another player does not carry over to this one.
        let same_kind = self.player.as_ref().is_some_and(|p| p.kind == kind);
        let path = if self.manual_path.is_empty() || !same_kind {
            self.found(kind)
                .map_or_else(String::new, |p| p.to_string_lossy().into_owned())
        } else {
            self.manual_path.clone()
        };
        self.manual_path.clone_from(&path);
        self.player = Some(PlayerSetting {
            kind,
            path,
            args: String::new(),
        });
    }

    /// The players found; the only one is chosen.
    fn found_players(&mut self, p: Vec<(PlayerKind, Option<PathBuf>)>) {
        self.players = p;
        let mut found = self
            .players
            .iter()
            .filter_map(|(k, p)| p.as_ref().map(|p| (*k, p)));
        if let (Some((kind, path)), None) = (found.next(), found.next()) {
            self.player = Some(PlayerSetting {
                kind,
                path: path.to_string_lossy().into_owned(),
                args: String::new(),
            });
        }
    }

    fn login(&mut self, m: login::Message) -> Action<Request> {
        let r = self.login.update(m);
        self.error = r.as_ref().err().cloned();
        match r {
            Ok(Some(r)) => Action::Request(Request::Login(r)),
            Ok(None) | Err(_) => Action::None,
        }
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Loaded(Ok(d)) => {
                self.login.fill(d.client_id);
                self.account = d.account.or(self.account.take());
                if self.folder.is_none() {
                    self.folder = d.folder;
                }
                Action::None
            }
            Message::Loaded(Err(e)) | Message::Finished(Err(e)) => Action::Say(e),
            Message::Login(m) => self.login(m),
            Message::Skip => {
                self.error = None;
                self.step = 2;
                Action::None
            }
            Message::LoggedIn(Ok(name)) => {
                self.login.ended();
                self.error = None;
                self.account = Some(name);
                Action::None
            }
            Message::LoggedIn(Err(e)) => {
                self.login.ended();
                self.error = Some(e);
                Action::None
            }
            Message::Back if self.saving => Action::None,
            Message::Back => {
                self.step = self.step.saturating_sub(1).max(1);
                Action::None
            }
            Message::Next => match self.step {
                1 if self.account.is_some() => {
                    self.step = 2;
                    Action::None
                }
                2 => match self.folder.clone() {
                    Some(path) => {
                        self.step = 3;
                        self.saving = true;
                        self.scan = Scan::Running;
                        Action::Request(Request::SetLibrary(path, self.added))
                    }
                    None => Action::Say("Choose a library folder first.".into()),
                },
                _ => Action::None,
            },
            Message::Change => Action::Request(Request::PickFolder),
            Message::Picked(p) => {
                if p.is_some() {
                    self.folder = p;
                }
                Action::None
            }
            Message::Saved(Ok(added)) => {
                self.saving = false;
                self.added = added;
                Action::None
            }
            Message::Submit => Action::None,
            Message::Saved(Err(e)) | Message::Counted(Err(e)) => {
                self.saving = false;
                self.scan = Scan::Failed(e);
                Action::None
            }
            Message::Counted(Ok(n)) => {
                self.scan = Scan::Found(n);
                Action::None
            }
            Message::Players(p) => {
                self.found_players(p);
                Action::None
            }
            Message::PickKind(label) => {
                self.set_manual(if label == MPC {
                    PlayerKind::Mpc
                } else {
                    PlayerKind::Mpv
                });
                Action::None
            }
            Message::PlayerPath(s) => {
                self.manual_path = s;
                if let Some(p) = &mut self.player {
                    p.path.clone_from(&self.manual_path);
                }
                Action::None
            }
            Message::Start => match &self.player {
                Some(p) => Action::Request(Request::Finish(p.clone())),
                None => Action::None,
            },
            Message::Finished(Ok(())) => Action::Go(Route::UpNext),
        }
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let steps = [(1, "1 Log in"), (2, "2 Library"), (3, "3 Player")]
            .into_iter()
            .fold(row![].spacing(theme::S4), |r, (n, label)| {
                let mark: Element<'_, Message> = if n == self.step {
                    container(Space::new())
                        .width(theme::S2)
                        .height(theme::S2)
                        .style(theme::badge)
                        .into()
                } else {
                    Space::new().width(theme::S2).height(theme::S2).into()
                };
                let t = text(label).size(theme::T_SM);
                let t = if n == self.step {
                    t
                } else {
                    t.style(theme::muted_text)
                };
                r.push(
                    row![mark, t]
                        .spacing(theme::S2)
                        .align_y(iced::Alignment::Center),
                )
            });
        let body = match self.step {
            1 => self.step_login(),
            2 => self.step_library(),
            _ => self.step_player(),
        };
        let card = container(
            column![
                text("Welcome").font(theme::DISPLAY).size(theme::T_XL),
                steps,
                body,
                self.nav()
            ]
            .spacing(theme::S5),
        )
        .padding(theme::S5)
        .width(CARD_WIDTH)
        .style(theme::card);
        // Scrolls in a window shorter than the card.
        container(scrollable(container(card).center_x(Length::Fill)).width(Length::Fill))
            .center_y(Length::Fill)
            .into()
    }

    fn nav(&self) -> Element<'_, Message> {
        let mut r = row![].spacing(theme::S3);
        if self.step > 1 {
            r = r.push(
                button("Back")
                    .style(theme::secondary_button)
                    .on_press_maybe((!self.saving).then_some(Message::Back)),
            );
        }
        r = r.push(Space::new().width(Length::Fill));
        r = if self.step == 3 {
            r.push(
                button("Start")
                    .style(theme::primary_button)
                    .on_press_maybe(self.player.as_ref().map(|_| Message::Start)),
            )
        } else {
            let ready = if self.step == 1 {
                self.account.is_some()
            } else {
                self.folder.is_some()
            };
            r.push(
                button("Next")
                    .style(theme::primary_button)
                    .on_press_maybe(ready.then_some(Message::Next)),
            )
        };
        r.into()
    }

    fn step_login(&self) -> Element<'_, Message> {
        let mut c = Column::new().spacing(theme::S3).push(text(
            "Log in with AniList. Your browser opens; come back here when it says you are logged in.",
        ));
        c = c.push(match &self.account {
            Some(name) => text(format!("Logged in as {name}."))
                .style(theme::state_text(theme::State::Ok))
                .into(),
            None => self.login.view().map(Message::Login),
        });
        if let Some(e) = &self.error {
            c = c.push(text(e.as_str()).style(theme::state_text(theme::State::Bad)));
        }
        if self.account.is_none() {
            c = c
                .push(
                    text("Without an account you can search, find torrents and download by hand. Your list, automatic releases and watched progress need one; you can log in later in Settings.")
                        .size(theme::T_SM)
                        .style(theme::muted_text),
                )
                .push(
                    button("Continue without an account")
                        .style(theme::secondary_button)
                        .on_press_maybe((!self.login.running()).then_some(Message::Skip)),
                );
        }
        c.into()
    }

    fn scan_line(&self) -> Option<Element<'_, Message>> {
        match &self.scan {
            Scan::Idle => None,
            Scan::Running => Some(text("Scanning…").style(theme::muted_text).into()),
            Scan::Found(n) => Some(text(format!("Found {n} series in the folder.")).into()),
            Scan::Failed(e) => Some(
                text(format!("The scan failed: {e}"))
                    .style(theme::state_text(theme::State::Bad))
                    .into(),
            ),
        }
    }

    fn step_library(&self) -> Element<'_, Message> {
        let folder = self.folder.as_ref().map_or_else(
            || "No folder chosen".to_owned(),
            |p| p.display().to_string(),
        );
        let mut c = Column::new()
            .spacing(theme::S3)
            .push(text("Library folder"))
            .push(
                row![
                    text(folder).width(Length::Fill),
                    button("Change…")
                        .style(theme::secondary_button)
                        .on_press(Message::Change)
                ]
                .spacing(theme::S3)
                .align_y(iced::Alignment::Center),
            );
        if let Some(l) = self.scan_line() {
            c = c.push(l);
        }
        c.into()
    }

    fn step_player(&self) -> Element<'_, Message> {
        let mut c = Column::new().spacing(theme::S3);
        let mut found = self.players.iter().filter(|(_, p)| p.is_some());
        let one = match (found.next(), found.next()) {
            (Some((k, Some(p))), None) => Some((*k, p)),
            _ => None,
        };
        if let Some((k, p)) = one {
            c = c.push(text(format!("Found {} at {}", kind_label(k), p.display())));
        } else {
            let selected = self.player.as_ref().map(|p| kind_label(p.kind));
            c = c
                .push(text("Choose your player"))
                .push(pick_list([MPV, MPC], selected, Message::PickKind))
                .push(
                    text_input("Path (leave empty to search PATH)", &self.manual_path)
                        .on_input(Message::PlayerPath)
                        .on_submit(Message::Submit),
                );
        }
        c = c.push(
            text("New episodes wait for your OK on Up next. You can switch to automatic downloads in Settings.")
                .size(theme::T_SM)
                .style(theme::muted_text),
        );
        if let Some(l) = self.scan_line() {
            c = c.push(l);
        }
        c.into()
    }
}
