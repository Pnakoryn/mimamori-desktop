//! Seasons (docs/UI.md "Seasons"): one `AniList` season at a time, stepped with < and >.
use std::collections::BTreeMap;
use std::path::PathBuf;

use iced::widget::{Space, button, column, container, image, row, scrollable, text};
use iced::{Element, Length, Task};
use mimamori_core::layout::display_title;
use mimamori_core::season::{self, Season};
use mimamori_service::app::{AppEvent, Closed, Ctx, Handle};
use mimamori_service::store::Store;
use mimamori_service::store::get_series_row;
use mimamori_service::{browse, covers, follow, http, season as service_season};

use super::{Action, Route, status_label};
use crate::theme;

const STOPPED: &str = "The service has stopped.";
const COVER_W: f32 = 150.0;
const COVER_H: f32 = 212.0;

/// One series of the season.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub anilist_id: i64,
    pub series_id: i64,
    pub title: String,
    pub format: String,
    pub episodes: i64,
    pub studio: String,
    /// The list status; empty when the series is not on the list.
    pub status: String,
    pub cover_url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Prev,
    Next,
    Loaded(Season, Result<Vec<Card>, String>),
    CoversDone(BTreeMap<i64, PathBuf>),
    Add(usize),
    /// Search torrents of a card, by index.
    Torrents(usize),
    /// The reply to an add, with the `AniList` id it was for.
    Added(i64, Result<String, String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Load(Season),
    Covers(BTreeMap<i64, String>),
    AddToPlanning { anilist_id: i64, title: String },
}

fn flatten<T>(r: Result<Result<T, String>, Closed>) -> Result<T, String> {
    r.map_err(|_| STOPPED.to_owned()).and_then(|r| r)
}

fn title_of(m: &mimamori_core::metadata::Media) -> String {
    let by = |kind: &str| {
        m.titles
            .iter()
            .find(|t| t.kind == kind)
            .map_or("", |t| t.text.as_str())
    };
    display_title(
        m.id.id.parse().unwrap_or(0),
        by("romaji"),
        by("english"),
        by("native"),
    )
}

pub fn request(h: &Handle, r: Request) -> Task<Message> {
    match r {
        Request::Load(s) => {
            let want = s.clone();
            Task::perform(
                call(h, move |st, ctx| -> Result<Vec<Card>, String> {
                    let svc = ctx.browse;
                    let mut lister = |name: &str, year: i64| match svc {
                        Some(svc) => svc.season(name, year),
                        None => Err("AniList is not available.".to_owned()),
                    };
                    let res = service_season::get(st.conn(), &mut lister, &s, ctx.now)
                        .map_err(|e| e.to_string())?;
                    let entries: Vec<_> = res.sequels.into_iter().chain(res.others).collect();
                    let ids: Vec<i64> = entries
                        .iter()
                        .filter_map(|e| e.entry.media.id.id.parse().ok())
                        .collect();
                    let mut lookup = |ids: &[i64]| match svc {
                        Some(svc) => svc.studios(ids),
                        None => Err("AniList is not available".to_owned()),
                    };
                    let studios = browse::studios(st.conn(), &mut lookup, &ids, ctx.now)
                        .map_err(|e| e.to_string())?;
                    let mut cards = Vec::with_capacity(entries.len());
                    for e in entries {
                        let m = &e.entry.media;
                        let anilist_id: i64 = m.id.id.parse().unwrap_or(0);
                        let status = if e.on_list && e.series_id != 0 {
                            get_series_row(st.conn(), e.series_id)
                                .map_err(|e| e.to_string())?
                                .list_status
                        } else {
                            String::new()
                        };
                        cards.push(Card {
                            anilist_id,
                            series_id: e.series_id,
                            title: title_of(m),
                            format: m.format.clone(),
                            episodes: m.episodes,
                            studio: studios.get(&anilist_id).cloned().unwrap_or_default(),
                            status,
                            cover_url: m.cover.clone(),
                        });
                    }
                    Ok(cards)
                }),
                move |r| Message::Loaded(want.clone(), flatten(r)),
            )
        }
        Request::Covers(want) => Task::perform(
            call(
                h,
                move |_st, ctx| -> Result<BTreeMap<i64, PathBuf>, String> {
                    let dir = covers::anilist_dir(&ctx.dirs.covers());
                    let bg = http::BlockingGet::new().map_err(|e| e.to_string())?;
                    let get = |u: &str| bg.get(u);
                    covers::fetch_anilist(&get, &dir, &want, &covers::allowed_url)
                        .map_err(|e| e.to_string())?;
                    Ok(want
                        .keys()
                        .filter_map(|&id| covers::file_of(&dir, id).map(|n| (id, dir.join(n))))
                        .collect())
                },
            ),
            // A cover that failed stays a placeholder; it is not an error.
            |r| Message::CoversDone(flatten(r).unwrap_or_default()),
        ),
        Request::AddToPlanning { anilist_id, title } => Task::perform(
            call(h, move |st, ctx| -> Result<String, String> {
                let svc = ctx
                    .follow
                    .ok_or_else(|| "Log in to AniList first.".to_owned())?;
                let req = follow::Request {
                    anilist_id,
                    status: "PLANNING".into(),
                    ..follow::Request::default()
                };
                svc.follow(st, &req, ctx.now).map_err(|e| e.to_string())?;
                Ok(format!("Added {title} to Planning."))
            }),
            move |r| Message::Added(anilist_id, flatten(r)),
        ),
    }
}

#[derive(Debug)]
pub struct State {
    season: Season,
    entries: Option<Vec<Card>>,
    failed: bool,
    covers: BTreeMap<i64, PathBuf>,
    /// No account: a series cannot go on the list.
    pub logged_out: bool,
}

impl Default for State {
    fn default() -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
        Self {
            season: season::of(now),
            entries: None,
            failed: false,
            covers: BTreeMap::new(),
            logged_out: false,
        }
    }
}

impl State {
    /// A screen showing `season`.
    #[must_use]
    pub fn at(season: Season) -> Self {
        Self {
            season,
            ..Self::default()
        }
    }

    #[allow(clippy::unused_self)]
    pub fn event(&mut self, _e: &AppEvent) -> Action<Request> {
        Action::None
    }

    pub fn enter(&mut self, _route: &Route) -> Action<Request> {
        Action::Request(Request::Load(self.season.clone()))
    }

    fn step(&mut self, s: Season) -> Action<Request> {
        self.season = s.clone();
        self.entries = None;
        self.failed = false;
        Action::Request(Request::Load(s))
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Prev => self.step(self.season.prev()),
            Message::Next => self.step(self.season.next()),
            Message::Loaded(s, _) if s != self.season => Action::None,
            Message::Loaded(_, Err(e)) => {
                self.failed = true;
                Action::Say(e)
            }
            Message::Loaded(_, Ok(cards)) => {
                self.failed = false;
                let want: BTreeMap<i64, String> = cards
                    .iter()
                    .filter(|c| !c.cover_url.is_empty() && !self.covers.contains_key(&c.anilist_id))
                    .map(|c| (c.anilist_id, c.cover_url.clone()))
                    .collect();
                self.entries = Some(cards);
                if want.is_empty() {
                    Action::None
                } else {
                    Action::Request(Request::Covers(want))
                }
            }
            Message::CoversDone(files) => {
                self.covers.extend(files);
                Action::None
            }
            Message::Torrents(i) => match self.entries.iter().flatten().nth(i) {
                Some(c) => Action::Go(Route::Torrents(c.title.clone())),
                None => Action::None,
            },
            Message::Add(i) => {
                let Some(c) = self.entries.as_ref().and_then(|e| e.get(i)) else {
                    return Action::None;
                };
                Action::Request(Request::AddToPlanning {
                    anilist_id: c.anilist_id,
                    title: c.title.clone(),
                })
            }
            Message::Added(id, r) => match r {
                Err(e) => Action::Say(e),
                Ok(msg) => {
                    // The card now shows the list status; a reload would read the same.
                    // Matched by AniList id, so replies in any order mark the right card.
                    if let Some(c) = self
                        .entries
                        .as_mut()
                        .and_then(|e| e.iter_mut().find(|c| c.anilist_id == id))
                    {
                        "PLANNING".clone_into(&mut c.status);
                    }
                    Action::Say(msg)
                }
            },
        }
    }

    fn card<'a>(&'a self, i: usize, c: &'a Card) -> Element<'a, Message> {
        let cover: Element<'a, Message> = match self.covers.get(&c.anilist_id) {
            Some(p) => image(p.clone())
                .width(Length::Fixed(COVER_W))
                .height(Length::Fixed(COVER_H))
                .into(),
            None => container(text(""))
                .width(Length::Fixed(COVER_W))
                .height(Length::Fixed(COVER_H))
                .style(theme::card)
                .into(),
        };
        let mut facts = Vec::new();
        if !c.format.is_empty() {
            facts.push(c.format.clone());
        }
        match c.episodes {
            0 => {}
            1 => facts.push("1 episode".to_owned()),
            n => facts.push(format!("{n} episodes")),
        }
        if !c.studio.is_empty() {
            facts.push(c.studio.clone());
        }
        let mut info = column![
            text(c.title.as_str())
                .font(theme::DISPLAY)
                .size(theme::T_SM)
        ]
        .spacing(theme::S1);
        if !facts.is_empty() {
            info = info.push(
                text(facts.join(" · "))
                    .size(theme::T_SM)
                    .style(theme::muted_text),
            );
        }
        info = if c.status.is_empty() && self.logged_out {
            info.push(
                button("Find torrents")
                    .style(theme::secondary_button)
                    .on_press(Message::Torrents(i)),
            )
        } else if c.status.is_empty() {
            info.push(
                button(text("Add to Planning"))
                    .style(theme::secondary_button)
                    .on_press(Message::Add(i)),
            )
        } else {
            info.push(text(format!("On your list: {}", status_label(&c.status))).size(theme::T_SM))
        };
        container(
            column![cover, info]
                .spacing(theme::S1)
                .width(Length::Fixed(COVER_W)),
        )
        .padding(theme::S2)
        .style(theme::card)
        .into()
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let head = row![
            text("Seasons").font(theme::DISPLAY).size(theme::T_XL),
            Space::new().width(Length::Fill),
            button(text("<"))
                .style(theme::secondary_button)
                .on_press(Message::Prev),
            text(self.season.to_string())
                .font(theme::DISPLAY)
                .size(theme::T_BASE),
            button(text(">"))
                .style(theme::secondary_button)
                .on_press(Message::Next),
        ]
        .spacing(theme::S3)
        .align_y(iced::Alignment::Center);
        let body: Element<'_, Message> = match &self.entries {
            _ if self.failed => text("Could not load this season.").into(),
            None => text("Loading…").into(),
            Some(e) if e.is_empty() => text("No series in this season yet.").into(),
            Some(e) => scrollable(
                row(e.iter().enumerate().map(|(i, c)| self.card(i, c)))
                    .spacing(theme::S3)
                    .wrap()
                    .vertical_spacing(theme::S3),
            )
            .spacing(theme::S2)
            .width(Length::Fill)
            .into(),
        };
        column![head, body].spacing(theme::S4).into()
    }
}

/// `Handle::call` as a future that owns its handle, so a `Task` can hold it.
fn call<T: Send + 'static>(
    h: &Handle,
    f: impl FnOnce(&mut Store, &Ctx<'_>) -> T + Send + 'static,
) -> impl std::future::Future<Output = Result<T, Closed>> + 'static {
    let h = h.clone();
    async move { h.call(f).await }
}
