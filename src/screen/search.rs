//! Search (docs/UI.md "Search"): one box searches `AniList`; each hit has its cover, title,
//! format, episodes, year, studio and either its list status or "Add to Planning".
use std::collections::BTreeMap;
use std::path::PathBuf;

use iced::widget::{
    Space, button, column, container, image, responsive, row, scrollable, text, text_input,
};
use iced::{Element, Length, Task};
use mimamori_core::layout::display_title;
use mimamori_service::app::{AppEvent, Handle};
use mimamori_service::browse::{self, SearchHit};
use mimamori_service::{covers, follow, http};

use super::{Action, Route, narrow, pair, status_label};
use crate::theme;

/// Widget id that Ctrl+F focuses.
pub const BOX: &str = "search-box";

const COVER_W: f32 = 60.0;
const COVER_H: f32 = 85.0;
const STOPPED: &str = "The service has stopped.";

/// One search result as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub anilist_id: i64,
    pub title: String,
    pub format: String,
    pub episodes: i64,
    pub year: i64,
    pub studio: String,
    /// The list status of a series on the list; empty otherwise.
    pub status: String,
    pub cover_url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// The Torrents tab, searching this text when it is not empty.
    Torrents(String),
    Query(String),
    Submit,
    /// The hits of a query.
    Searched(String, Result<Vec<Hit>, String>),
    /// The cover files that exist for the hits.
    CoversLoaded(BTreeMap<i64, PathBuf>),
    AddToPlanning {
        anilist_id: i64,
        title: String,
    },
    /// The answer of a follow.
    Added {
        anilist_id: i64,
        title: String,
        result: Result<(), String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Search(String),
    /// `AniList` id to cover URL.
    Covers(BTreeMap<i64, String>),
    AddToPlanning {
        anilist_id: i64,
        title: String,
    },
}

fn to_hit(h: SearchHit) -> (Hit, Option<PathBuf>) {
    (
        Hit {
            anilist_id: h.anilist_id,
            title: display_title(h.anilist_id, &h.romaji, &h.english, &h.native),
            format: h.format,
            episodes: h.episodes,
            year: h.year,
            studio: h.studio,
            status: h.list_status.unwrap_or_default(),
            cover_url: h.cover_url,
        },
        h.cover,
    )
}

fn search(
    st: &mut mimamori_service::store::Store,
    ctx: &mimamori_service::app::Ctx<'_>,
    q: &str,
) -> Result<Vec<Hit>, String> {
    let Some(svc) = ctx.browse else {
        return Err("AniList is not available.".to_owned());
    };
    browse::search(
        st.conn(),
        &ctx.dirs.covers(),
        &mut |q| svc.search(q),
        &mut |ids| svc.studios(ids),
        q,
        ctx.now,
    )
    .map(|hits| hits.into_iter().map(|h| to_hit(h).0).collect())
    .map_err(|e| e.to_string())
}

pub fn request(h: &Handle, r: Request) -> Task<Message> {
    let h = h.clone();
    match r {
        Request::Search(q) => Task::perform(
            async move {
                let query = q.clone();
                let res = h
                    .call(move |st, ctx| search(st, ctx, &q))
                    .await
                    .unwrap_or_else(|_| Err(STOPPED.to_owned()));
                (query, res)
            },
            |(q, res)| Message::Searched(q, res),
        ),
        Request::Covers(want) => Task::perform(
            async move {
                h.call(move |_, ctx| {
                    let dir = covers::anilist_dir(&ctx.dirs.covers());
                    if let Ok(get) = http::BlockingGet::new() {
                        // a failed download only leaves the placeholder
                        let _ = covers::fetch_anilist(
                            &|u| get.get(u),
                            &dir,
                            &want,
                            &covers::allowed_url,
                        );
                    }
                    want.keys()
                        .filter_map(|&id| covers::file_of(&dir, id).map(|f| (id, dir.join(f))))
                        .collect::<BTreeMap<_, _>>()
                })
                .await
                .unwrap_or_default()
            },
            Message::CoversLoaded,
        ),
        Request::AddToPlanning { anilist_id, title } => Task::perform(
            async move {
                let res = h
                    .call(move |st, ctx| {
                        let Some(f) = ctx.follow else {
                            return Err("Log in to AniList to add shows.".to_owned());
                        };
                        let req = follow::Request {
                            anilist_id,
                            status: "PLANNING".into(),
                            ..Default::default()
                        };
                        f.follow(st, &req, ctx.now)
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .unwrap_or_else(|_| Err(STOPPED.to_owned()));
                (title, res)
            },
            move |(title, result)| Message::Added {
                anilist_id,
                title,
                result,
            },
        ),
    }
}

#[derive(Debug, Default)]
pub struct State {
    pub query: String,
    pub results: Option<Vec<Hit>>,
    pub covers: BTreeMap<i64, PathBuf>,
    /// No account: a hit cannot go on the list.
    pub logged_out: bool,
}

impl State {
    pub fn event(&mut self, _e: &AppEvent) -> Action<Request> {
        Action::None
    }

    pub fn enter(&mut self, _route: &Route) -> Action<Request> {
        Action::None
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Torrents(q) => Action::Go(Route::Torrents(q)),
            Message::Query(q) => {
                self.query = q;
                Action::None
            }
            Message::Submit => {
                let q = self.query.trim();
                if q.is_empty() {
                    Action::None
                } else {
                    Action::Request(Request::Search(q.to_owned()))
                }
            }
            Message::Searched(q, res) => {
                if q != self.query.trim() {
                    return Action::None;
                }
                match res {
                    Ok(hits) => {
                        let want: BTreeMap<i64, String> = hits
                            .iter()
                            .filter(|h| !self.covers.contains_key(&h.anilist_id))
                            .map(|h| (h.anilist_id, h.cover_url.clone()))
                            .collect();
                        self.results = Some(hits);
                        if want.is_empty() {
                            Action::None
                        } else {
                            Action::Request(Request::Covers(want))
                        }
                    }
                    Err(e) => Action::Say(e),
                }
            }
            Message::CoversLoaded(map) => {
                self.covers.extend(map);
                Action::None
            }
            Message::AddToPlanning { anilist_id, title } => {
                Action::Request(Request::AddToPlanning { anilist_id, title })
            }
            Message::Added {
                anilist_id,
                title,
                result,
            } => match result {
                Ok(()) => {
                    // the row turns into "On your list: Planning" without a new search
                    if let Some(hits) = &mut self.results {
                        for h in hits.iter_mut().filter(|h| h.anilist_id == anilist_id) {
                            "PLANNING".clone_into(&mut h.status);
                        }
                    }
                    Action::Say(format!("Added {title} to Planning."))
                }
                Err(e) => Action::Say(e),
            },
        }
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let input = text_input("Search AniList", &self.query)
            .id(BOX)
            .on_input(Message::Query)
            .on_submit(Message::Submit)
            .size(theme::T_BASE)
            .padding(theme::S2);
        let mut col = column![
            text("Search").font(theme::DISPLAY).size(theme::T_XL),
            tabs(true, Message::Torrents(String::new())),
            input
        ]
        .spacing(theme::S3);
        match &self.results {
            Some(hits) if hits.is_empty() => col = col.push(text("Nothing found.")),
            Some(hits) => {
                col = col.push(responsive(|size| {
                    let rows = hits.iter().map(|h| self.row(h, narrow(size)));
                    scrollable(column(rows).spacing(theme::S2))
                        .spacing(theme::S2)
                        .height(Length::Fill)
                        .into()
                }));
            }
            None => {}
        }
        container(col).width(Length::Fill).into()
    }

    fn row<'a>(&'a self, h: &'a Hit, narrow: bool) -> Element<'a, Message> {
        let cover: Element<'a, Message> = match self.covers.get(&h.anilist_id) {
            Some(p) => image(p.clone())
                .width(Length::Fixed(COVER_W))
                .height(Length::Fixed(COVER_H))
                .into(),
            None => container(Space::new())
                .width(Length::Fixed(COVER_W))
                .height(Length::Fixed(COVER_H))
                .style(theme::card)
                .into(),
        };
        let mut action = row![
            button("Find torrents")
                .style(theme::secondary_button)
                .on_press(Message::Torrents(h.title.clone()))
        ]
        .spacing(theme::S3)
        .align_y(iced::Alignment::Center);
        if !h.status.is_empty() {
            action = action.push(text(format!("On your list: {}", status_label(&h.status))));
        } else if !self.logged_out {
            action = action.push(
                button(text("Add to Planning"))
                    .style(theme::primary_button)
                    .on_press(Message::AddToPlanning {
                        anilist_id: h.anilist_id,
                        title: h.title.clone(),
                    }),
            );
        }
        let body = column![
            text(h.title.as_str()).size(theme::T_LG),
            text(facts(h)).size(theme::T_SM).style(theme::muted_text),
        ]
        .spacing(theme::S1)
        .width(Length::Fill);
        container(
            row![cover, pair(body, action, narrow)]
                .spacing(theme::S3)
                .align_y(iced::Alignment::Center),
        )
        .padding(theme::S2)
        .width(Length::Fill)
        .style(theme::card)
        .into()
    }
}

/// The two tabs of Search; `other` is sent by the one that is not open.
pub(super) fn tabs<'a, M: Clone + 'a>(anime: bool, other: M) -> Element<'a, M> {
    let tab = |label: &'static str, open: bool| {
        button(label)
            .style(theme::tab(open))
            .padding([theme::S2, theme::S3])
            .on_press_maybe((!open).then(|| other.clone()))
    };
    row![tab("Anime", anime), tab("Torrents", !anime)]
        .spacing(theme::S2)
        .into()
}

/// "TV · 28 episodes · 2023 · MADHOUSE", leaving out what is unknown.
fn facts(h: &Hit) -> String {
    let mut parts = Vec::new();
    if !h.format.is_empty() {
        parts.push(h.format.clone());
    }
    if h.episodes > 0 {
        parts.push(format!("{} episodes", h.episodes));
    }
    if h.year > 0 {
        parts.push(h.year.to_string());
    }
    if !h.studio.is_empty() {
        parts.push(h.studio.clone());
    }
    parts.join(" · ")
}
