//! Torrents, the second tab of Search (docs/UI.md "Search", #199): a free-text search of
//! nyaa.si; Download adds a result to the library folder without a series.
use std::collections::BTreeSet;

use iced::widget::{
    Space, button, column, container, pick_list, row, scrollable, text, text_input,
};
use iced::{Element, Length, Task};
use mimamori_service::app::{AppEvent, Handle};
use mimamori_service::source::Release;
use mimamori_service::torrents::{self, Category, Pick};

use super::{Action, Route, search};
use crate::{frame, theme};

/// Widget id of the box.
pub const BOX: &str = "torrents-box";

const STOPPED: &str = "The service has stopped.";

/// The order of the results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    Seeders,
    Newest,
}

const SEEDERS: &str = "Most seeders first";
const NEWEST: &str = "Newest first";

fn category_label(c: Category) -> &'static str {
    match c {
        Category::English => "Anime, English-translated",
        Category::AllAnime => "All anime",
        Category::Raw => "Anime, raw",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// The Anime tab.
    Anime,
    Query(String),
    Submit,
    PickCategory(&'static str),
    PickOrder(&'static str),
    /// The results of a query in a category.
    Searched(String, Category, Result<Vec<Release>, String>),
    /// Download the result with this hash.
    Download(String),
    Added(String, Result<(), String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Search(String, Category),
    Download { info_hash: String, link: String },
}

pub fn request(h: &Handle, r: Request) -> Task<Message> {
    let h = h.clone();
    match r {
        Request::Search(q, cat) => {
            let query = q.clone();
            Task::perform(
                async move {
                    h.call(move |_, ctx| {
                        let src = ctx.nyaa.ok_or("nyaa.si is not available.")?;
                        torrents::search(src, &q, cat)
                    })
                    .await
                    .unwrap_or_else(|_| Err(STOPPED.to_owned()))
                },
                move |res| Message::Searched(query.clone(), cat, res),
            )
        }
        Request::Download { info_hash, link } => {
            let hash = info_hash.clone();
            Task::perform(
                async move {
                    h.call(move |st, ctx| {
                        torrents::add(
                            st.conn(),
                            ctx.engine.as_ref(),
                            ctx.guard,
                            Pick::Release { info_hash, link },
                        )
                        .map(|_| ())
                    })
                    .await
                    .unwrap_or_else(|_| Err(STOPPED.to_owned()))
                },
                move |res| Message::Added(hash.clone(), res),
            )
        }
    }
}

#[derive(Debug, Default)]
pub struct State {
    query: String,
    category: Category,
    order: Order,
    /// The search under way; only its answer counts.
    asked: Option<(String, Category)>,
    results: Option<Vec<Release>>,
    /// The hashes in Downloads.
    have: BTreeSet<String>,
}

impl State {
    pub fn event(&mut self, e: &AppEvent) -> Action<Request> {
        if let AppEvent::Torrents(s) = e {
            self.have = s.rows.iter().map(|r| r.infohash.clone()).collect();
        }
        Action::None
    }

    /// A route with a query searches it; the tab alone keeps what was there.
    pub fn enter(&mut self, route: &Route) -> Action<Request> {
        match route {
            Route::Torrents(q) if !q.is_empty() && *q != self.query => {
                self.query.clone_from(q);
                self.results = None;
                self.search()
            }
            _ => Action::None,
        }
    }

    fn search(&mut self) -> Action<Request> {
        let q = self.query.trim();
        if q.is_empty() {
            return Action::None;
        }
        let q = q.to_owned();
        self.asked = Some((q.clone(), self.category));
        Action::Request(Request::Search(q, self.category))
    }

    fn sort(&mut self) {
        if let Some(rs) = &mut self.results {
            match self.order {
                Order::Seeders => rs.sort_by_key(|r| std::cmp::Reverse(r.seeders)),
                Order::Newest => rs.sort_by_key(|r| std::cmp::Reverse(r.pub_date)),
            }
        }
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Anime => Action::Go(Route::Search),
            Message::Query(q) => {
                self.query = q;
                Action::None
            }
            Message::Submit => self.search(),
            Message::PickCategory(label) => {
                self.category = Category::ALL
                    .into_iter()
                    .find(|c| category_label(*c) == label)
                    .unwrap_or_default();
                self.search()
            }
            Message::PickOrder(label) => {
                self.order = if label == NEWEST {
                    Order::Newest
                } else {
                    Order::Seeders
                };
                self.sort();
                Action::None
            }
            Message::Searched(q, cat, res) => {
                if self.asked != Some((q, cat)) {
                    return Action::None;
                }
                self.asked = None;
                match res {
                    Ok(rs) => {
                        self.results = Some(rs);
                        self.sort();
                        Action::None
                    }
                    Err(e) => Action::Say(format!("The search failed: {e}")),
                }
            }
            Message::Download(hash) => {
                match self.results.iter().flatten().find(|r| r.info_hash == hash) {
                    Some(r) => Action::Request(Request::Download {
                        info_hash: hash,
                        link: r.link.clone(),
                    }),
                    None => Action::None,
                }
            }
            Message::Added(hash, Ok(())) => {
                self.have.insert(hash);
                Action::Say("Added to Downloads.".into())
            }
            Message::Added(_, Err(e)) => Action::Say(e),
        }
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let input = text_input("Search nyaa.si", &self.query)
            .id(BOX)
            .on_input(Message::Query)
            .on_submit(Message::Submit)
            .size(theme::T_BASE)
            .padding(theme::S2);
        let order = match self.order {
            Order::Seeders => SEEDERS,
            Order::Newest => NEWEST,
        };
        let filters = row![
            pick_list(
                Category::ALL.map(category_label),
                Some(category_label(self.category)),
                Message::PickCategory
            ),
            pick_list([SEEDERS, NEWEST], Some(order), Message::PickOrder),
        ]
        .spacing(theme::S3)
        .wrap();
        let mut col = column![
            text("Search").font(theme::DISPLAY).size(theme::T_XL),
            search::tabs(false, Message::Anime),
            input,
            filters,
            text("Downloads go to your library folder.")
                .size(theme::T_SM)
                .style(theme::muted_text),
        ]
        .spacing(theme::S3);
        if self.asked.is_some() {
            col = col.push(text("Searching…").style(theme::muted_text));
        }
        match &self.results {
            Some(rs) if rs.is_empty() => col = col.push(text("Nothing found.")),
            Some(rs) => {
                let mut list = column![].spacing(theme::S2);
                for r in rs {
                    list = list.push(self.row(r));
                }
                col = col.push(scrollable(list).spacing(theme::S2).height(Length::Fill));
            }
            None => {}
        }
        container(col).width(Length::Fill).into()
    }

    fn row<'a>(&'a self, r: &'a Release) -> Element<'a, Message> {
        let action: Element<'a, Message> = if self.have.contains(&r.info_hash) {
            text("In Downloads").style(theme::muted_text).into()
        } else {
            button("Download")
                .style(theme::primary_button)
                .on_press(Message::Download(r.info_hash.clone()))
                .into()
        };
        container(
            row![
                column![
                    text(r.title.as_str()),
                    text(facts(r)).size(theme::T_SM).style(theme::muted_text),
                ]
                .spacing(theme::S1)
                .width(Length::Fill),
                Space::new().width(theme::S3),
                action,
            ]
            .align_y(iced::Alignment::Center),
        )
        .padding(theme::S3)
        .width(Length::Fill)
        .style(theme::card)
        .into()
    }
}

/// "1.4 GB · 512 seeders · 2026-12-20 · trusted", leaving out what is unknown.
fn facts(r: &Release) -> String {
    let mut parts = Vec::new();
    if let Ok(n @ 1..) = u64::try_from(r.size) {
        parts.push(frame::size(n));
    }
    parts.push(if r.seeders == 1 {
        "1 seeder".to_owned()
    } else {
        format!("{} seeders", r.seeders)
    });
    if let Some(t) = r
        .pub_date
        .and_then(|t| jiff::Timestamp::from_second(t).ok())
    {
        parts.push(t.strftime("%Y-%m-%d").to_string());
    }
    if r.trusted {
        parts.push("trusted".to_owned());
    }
    if r.remake {
        parts.push("remake".to_owned());
    }
    parts.join(" · ")
}
