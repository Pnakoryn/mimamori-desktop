//! Up next (docs/UI.md "Up next"): the series with an episode ready to watch, and in ask mode
//! the releases waiting for the owner's OK.
use iced::widget::{
    Column, Space, button, column, container, image, responsive, row, scrollable, text,
};
use iced::{Element, Length, Task};
use mimamori_service::app::{AppEvent, Closed, Ctx, Handle};
use mimamori_service::player::{self, Kind};
use mimamori_service::views::{self, AskItem, UpNextItem};
use mimamori_service::{approval, dispatch, store};

use super::{Action, Route, narrow, pair};
use crate::finder::{Act, Entry};
use crate::{frame, theme};

const CLOSED: &str = "The service has stopped.";
/// The cover of a ready card and of an ask.
const CARD: (f32, f32) = (150.0, 212.0);
const THUMB: (f32, f32) = (48.0, 68.0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Data {
    pub ready: Vec<UpNextItem>,
    pub asks: Vec<AskItem>,
    pub ask_mode: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Loaded(Result<Data, String>),
    /// A ready card, by index.
    Play(usize),
    /// An ask, by index.
    Download(usize),
    Other(usize),
    NotThisOne(usize),
    /// An action's said text, then the reloaded lists.
    Done(Result<String, String>, Result<Data, String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Load,
    Play {
        series_id: i64,
        ep: u32,
        title: String,
    },
    Approve {
        id: i64,
        title: String,
    },
    NotThisOne {
        id: i64,
    },
}

fn load(st: &mut store::Store, ctx: &Ctx<'_>) -> Result<Data, String> {
    let c = st.conn();
    let covers = ctx.dirs.covers();
    let ready = views::up_next(c, &covers, ctx.now).map_err(|e| e.to_string())?;
    let asks = views::pending_asks(c, &covers, ctx.now).map_err(|e| e.to_string())?;
    let mode = store::get_setting(c, dispatch::SETTING_MODE).map_err(|e| e.to_string())?;
    let ask_mode = mode.as_ref().and_then(|v| v.as_str()) != Some("auto");
    Ok(Data {
        ready,
        asks,
        ask_mode,
    })
}

fn closed<T>(r: Result<Result<T, String>, Closed>) -> Result<T, String> {
    r.unwrap_or_else(|Closed| Err(CLOSED.to_string()))
}

/// Runs an action, then reloads the lists in the same call.
fn act(
    h: &Handle,
    f: impl FnOnce(&mut store::Store, &Ctx<'_>) -> Result<String, String> + Send + 'static,
) -> Task<Message> {
    let h = h.clone();
    Task::perform(
        async move {
            h.call(move |st, ctx| {
                let said = f(st, ctx);
                (said, load(st, ctx))
            })
            .await
        },
        |r| match r {
            Ok((said, data)) => Message::Done(said, data),
            Err(Closed) => Message::Done(Err(CLOSED.to_string()), Err(CLOSED.to_string())),
        },
    )
}

pub fn request(h: &Handle, r: Request) -> Task<Message> {
    match r {
        Request::Load => {
            let h = h.clone();
            Task::perform(async move { h.call(load).await }, |r| {
                Message::Loaded(closed(r))
            })
        }
        Request::Play {
            series_id,
            ep,
            title,
        } => act(h, move |st, ctx| {
            let started = player::play(st, ctx, series_id, ep).map_err(|e| e.to_string())?;
            let name = match player::configured(st.conn()).map(|p| p.kind) {
                Ok(Kind::Mpc) => "MPC-HC/BE",
                _ => "mpv",
            };
            let mut said = format!("Opened {title} episode {ep} in {name}…");
            if let Some(w) = started.warning {
                said.push(' ');
                said.push_str(&w);
            }
            Ok(said)
        }),
        Request::Approve { id, title } => act(h, move |st, ctx| {
            ctx.approvals(st.conn())
                .map_err(|e| e.to_string())?
                .approve(st, id, approval::BY_USER)
                .map_err(|e| e.to_string())?;
            Ok(format!("Downloading {title}"))
        }),
        Request::NotThisOne { id } => act(h, move |st, ctx| {
            ctx.approvals(st.conn())
                .map_err(|e| e.to_string())?
                .reject(st, id, approval::BY_USER, approval::RejectMode::Block)
                .map_err(|e| e.to_string())?;
            Ok("Blocked this release; the next best one is offered later.".to_string())
        }),
    }
}

#[derive(Debug, Default)]
pub struct State {
    data: Option<Data>,
    /// No account: there is no list to pick from.
    pub logged_out: bool,
}

impl State {
    pub fn event(&mut self, e: &AppEvent) -> Action<Request> {
        match e {
            AppEvent::Player(_) | AppEvent::RunFinished { .. } => Action::Request(Request::Load),
            _ => Action::None,
        }
    }

    pub fn enter(&mut self, route: &Route) -> Action<Request> {
        if matches!(route, Route::UpNext) {
            Action::Request(Request::Load)
        } else {
            Action::None
        }
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Loaded(Ok(d)) => {
                self.data = Some(d);
                Action::None
            }
            Message::Loaded(Err(e)) => Action::Say(e),
            Message::Done(said, data) => {
                if let Ok(d) = data {
                    self.data = Some(d);
                }
                Action::Say(said.unwrap_or_else(|e| e))
            }
            Message::Play(i) => self.play(i),
            Message::Download(i) => self.ask(i).map_or(Action::None, |a| {
                Action::Request(Request::Approve {
                    id: a.approval_id,
                    title: a.release_title.clone(),
                })
            }),
            Message::NotThisOne(i) => self.ask(i).map_or(Action::None, |a| {
                Action::Request(Request::NotThisOne { id: a.approval_id })
            }),
            Message::Other(i) => self.ask(i).map_or(Action::None, |a| {
                Action::Go(Route::Releases {
                    series_id: a.series_id,
                    ep: a.ep_from.unwrap_or(1),
                })
            }),
        }
    }

    fn play(&self, i: usize) -> Action<Request> {
        self.data
            .as_ref()
            .and_then(|d| d.ready.get(i))
            .map_or(Action::None, |r| {
                Action::Request(Request::Play {
                    series_id: r.series_id,
                    ep: r.next_ep,
                    title: r.title.clone(),
                })
            })
    }

    /// What the finder offers here: play the first ready episode, as Enter does.
    #[must_use]
    pub fn finder_action(&self) -> Option<Entry> {
        let r = self.data.as_ref()?.ready.first()?;
        let act = Act::Play {
            series_id: r.series_id,
            ep: r.next_ep,
        };
        let name = format!("Play episode {}", r.next_ep);
        Some(Entry::action(act, &name, &r.title, Some("Play next")))
    }

    fn ask(&self, i: usize) -> Option<&AskItem> {
        self.data.as_ref().and_then(|d| d.asks.get(i))
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        responsive(|size| self.page(narrow(size))).into()
    }

    fn page(&self, narrow: bool) -> Element<'_, Message> {
        let mut page = Column::new().spacing(theme::S4);
        page = page.push(text("Up next").font(theme::DISPLAY).size(theme::T_XL));
        let Some(d) = &self.data else {
            return page.into();
        };
        let show_asks = d.ask_mode && !d.asks.is_empty();
        if d.ready.is_empty() && !show_asks {
            let why = if self.logged_out {
                "Nothing here without an AniList account. Log in in Settings to see what's next on your list, or find something in Search."
            } else {
                "Nothing to watch yet."
            };
            page = page.push(text(why).style(theme::muted_text));
        }
        if !d.ready.is_empty() {
            page = page.push(
                text("Ready to watch")
                    .font(theme::DISPLAY)
                    .size(theme::T_LG),
            );
            page = page.push(
                row(d.ready.iter().enumerate().map(|(i, r)| ready_card(i, r)))
                    .spacing(theme::S3)
                    .wrap()
                    .vertical_spacing(theme::S3),
            );
        }
        if show_asks {
            page = page.push(
                text("New releases waiting for your OK")
                    .font(theme::DISPLAY)
                    .size(theme::T_LG),
            );
            for (i, a) in d.asks.iter().enumerate() {
                page = page.push(ask_row(i, a, narrow));
            }
        }
        scrollable(page)
            .spacing(theme::S2)
            .width(Length::Fill)
            .into()
    }

    pub fn shortcut(&mut self, s: crate::keys::Shortcut) -> Action<Request> {
        match s {
            crate::keys::Shortcut::Enter => self.play(0),
            _ => Action::None,
        }
    }
}

fn cover<'a>(path: Option<&std::path::PathBuf>, (w, h): (f32, f32)) -> Element<'a, Message> {
    if let Some(p) = path {
        image(p.clone())
            .width(w)
            .height(h)
            .content_fit(iced::ContentFit::Cover)
            .into()
    } else {
        container(Space::new())
            .width(w)
            .height(h)
            .style(theme::card)
            .into()
    }
}

fn ready_card(i: usize, r: &UpNextItem) -> Element<'_, Message> {
    let ep = if r.on_disk >= 2 {
        format!("Episode {}  ({} on disk)", r.next_ep, r.on_disk)
    } else {
        format!("Episode {}", r.next_ep)
    };
    let card = column![
        cover(r.cover.as_ref(), CARD),
        text(r.title.as_str())
            .font(theme::DISPLAY)
            .size(theme::T_SM),
        text(ep).size(theme::T_SM).style(theme::muted_text),
        button(text("Play").width(Length::Fill).center())
            .width(Length::Fill)
            .on_press(Message::Play(i))
            .style(theme::primary_button),
    ]
    .spacing(theme::S1)
    .width(Length::Fixed(CARD.0));
    container(card).padding(theme::S2).style(theme::card).into()
}

fn ask_row(i: usize, a: &AskItem, narrow: bool) -> Element<'_, Message> {
    let eps = match (a.ep_from, a.ep_to) {
        (Some(f), Some(t)) if t > f => format!("  -  episodes {f}-{t}"),
        (Some(f), _) => format!("  -  episode {f}"),
        _ => String::new(),
    };
    let size = frame::size(u64::try_from(a.size).unwrap_or(0));
    let info = column![
        text(format!("{}{eps}", a.series_title))
            .font(theme::DISPLAY)
            .size(theme::T_BASE),
        text(a.release_title.as_str())
            .size(theme::T_SM)
            .style(theme::muted_text),
        text(format!("Why this one: {}", a.why.join(", "))).size(theme::T_SM),
    ]
    .spacing(theme::S1)
    .width(Length::Fill);
    let actions = row![
        text(size).style(theme::muted_text),
        button("Download")
            .on_press(Message::Download(i))
            .style(theme::primary_button),
        button("Other releases")
            .on_press(Message::Other(i))
            .style(theme::secondary_button),
        button("Not this one")
            .on_press(Message::NotThisOne(i))
            .style(theme::text_button),
    ]
    .spacing(theme::S3)
    .align_y(iced::Alignment::Center);
    let line = row![cover(a.cover.as_ref(), THUMB), pair(info, actions, narrow)]
        .spacing(theme::S3)
        .align_y(iced::Alignment::Center);
    container(line)
        .padding(theme::S3)
        .width(Length::Fill)
        .style(theme::card)
        .into()
}
