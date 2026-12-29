//! Anime list (docs/UI.md "Anime list"): the local copy of the `AniList` list in tabs per
//! status, a filter, a Table / Covers switch and progress −/+ in each row.
use std::collections::BTreeMap;

use iced::widget::{
    Space, button, column, container, image, responsive, row, rule, scrollable, text, text_input,
};
use iced::{Element, Length, Task};
use mimamori_service::app::{AppEvent, Handle};
use mimamori_service::listsync::{self, Edit};
use mimamori_service::views::{self, ListRow, ListTab};

use super::{Action, Route, narrow};
use crate::theme;

type Tab = ListTab;

const CLOSED: &str = "The service has stopped.";
const THUMB: (f32, f32) = (40.0, 56.0);
const CARD: (f32, f32) = (130.0, 184.0);

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Loaded(Result<Vec<(Tab, Vec<ListRow>)>, String>),
    Tab(Tab),
    Filter(String),
    FilterSubmit,
    ShowCovers(bool),
    Open(i64),
    Step { series_id: i64, delta: i64 },
    Saved(Result<String, String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Load,
    Progress { series_id: i64, progress: i64 },
}

#[allow(clippy::needless_pass_by_value)] // the app passes the request by value
pub fn request(h: &Handle, r: Request) -> Task<Message> {
    let h = h.clone();
    match r {
        Request::Load => Task::perform(
            async move {
                h.call(|st, ctx| {
                    let covers = ctx.dirs.covers();
                    Tab::ALL
                        .iter()
                        .map(|&t| {
                            views::list_rows(st.conn(), &covers, t)
                                .map(|rows| (t, rows))
                                .map_err(|e| e.to_string())
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .await
                .map_err(|_| CLOSED.to_string())
                .and_then(|r| r)
            },
            Message::Loaded,
        ),
        Request::Progress {
            series_id,
            progress,
        } => {
            let reload = request(&h, Request::Load);
            Task::perform(
                async move {
                    h.call(move |st, ctx| {
                        let edit = Edit {
                            progress: Some(progress),
                            ..Edit::default()
                        };
                        listsync::queue::queue_edit(st, series_id, &edit, ctx.now)
                            .map_err(|e| e.to_string())?;
                        let Some(svc) = ctx.list else {
                            return Ok(super::LOGGED_OUT.to_string());
                        };
                        Ok(match listsync::queue::flush(st, svc, ctx.now) {
                            Err(_) => super::OFFLINE.to_string(),
                            Ok(f) => super::saved_text(&f, series_id),
                        })
                    })
                    .await
                    .map_err(|_| CLOSED.to_string())
                    .and_then(|r| r)
                },
                Message::Saved,
            )
            // The row shows the step before it is saved: reload the rows, so an edit that was
            // refused, dropped or not saved does not stay on screen.
            .chain(reload)
        }
    }
}

#[derive(Debug)]
pub struct State {
    rows: BTreeMap<Tab, Vec<ListRow>>,
    tab: Tab,
    filter: String,
    covers: bool,
    /// No account: the list is empty for that reason.
    pub logged_out: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            rows: BTreeMap::new(),
            tab: Tab::Watching,
            filter: String::new(),
            covers: false,
            logged_out: false,
        }
    }
}

fn tab_label(t: Tab) -> &'static str {
    match t {
        Tab::Watching => "Watching",
        Tab::Planning => "Planning",
        Tab::Completed => "Completed",
        Tab::Paused => "Paused",
        Tab::Dropped => "Dropped",
    }
}

fn title(r: &ListRow) -> &str {
    if r.romaji.is_empty() {
        &r.english
    } else {
        &r.romaji
    }
}

fn progress_text(r: &ListRow) -> String {
    match r.episodes {
        Some(e) => format!("{} / {e}", r.progress),
        None => format!("{} / ?", r.progress),
    }
}

fn score_text(s: f64) -> String {
    if s == 0.0 {
        String::new()
    } else {
        format!("{s}")
    }
}

impl State {
    pub fn event(&mut self, e: &AppEvent) -> Action<Request> {
        match e {
            AppEvent::RunFinished { .. } => Action::Request(Request::Load),
            _ => Action::None,
        }
    }

    pub fn enter(&mut self, route: &Route) -> Action<Request> {
        if *route == Route::List {
            Action::Request(Request::Load)
        } else {
            Action::None
        }
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Loaded(Ok(data)) => {
                self.rows = data.into_iter().collect();
                Action::None
            }
            Message::Loaded(Err(e)) | Message::Saved(Err(e)) => Action::Say(e),
            Message::Tab(t) => {
                self.tab = t;
                Action::None
            }
            Message::Filter(f) => {
                self.filter = f;
                Action::None
            }
            Message::FilterSubmit => Action::None,
            Message::ShowCovers(c) => {
                self.covers = c;
                Action::None
            }
            Message::Open(id) => Action::Go(Route::Series(id)),
            Message::Step { series_id, delta } => self.step(series_id, delta),
            Message::Saved(Ok(s)) => {
                if s.is_empty() {
                    Action::None
                } else {
                    Action::Say(s)
                }
            }
        }
    }

    fn step(&mut self, series_id: i64, delta: i64) -> Action<Request> {
        let Some(r) = self
            .rows
            .values_mut()
            .flatten()
            .find(|r| r.series_id == series_id)
        else {
            return Action::None;
        };
        let p = r.progress + delta;
        if p < 0 || r.episodes.is_some_and(|e| e > 0 && p > e) {
            return Action::None;
        }
        r.progress = p;
        Action::Request(Request::Progress {
            series_id,
            progress: p,
        })
    }

    fn shown(&self) -> Vec<&ListRow> {
        let f = self.filter.to_lowercase();
        self.rows
            .get(&self.tab)
            .into_iter()
            .flatten()
            .filter(|r| {
                f.is_empty()
                    || r.romaji.to_lowercase().contains(&f)
                    || r.english.to_lowercase().contains(&f)
            })
            .collect()
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let tabs = row(Tab::ALL.iter().map(|&t| {
            let n = self.rows.get(&t).map_or(0, Vec::len);
            button(text(format!("{} {n}", tab_label(t))))
                .style(theme::tab(t == self.tab))
                .on_press(Message::Tab(t))
                .into()
        }))
        .spacing(theme::S1)
        .wrap();

        let switch = |label: &'static str, covers: bool| {
            button(label)
                .style(if self.covers == covers {
                    theme::secondary_button
                } else {
                    theme::text_button
                })
                .on_press(Message::ShowCovers(covers))
        };
        let controls = row![
            container(
                container(
                    text_input("Filter", &self.filter)
                        .on_input(Message::Filter)
                        .on_submit(Message::FilterSubmit),
                )
                .max_width(260.0),
            )
            .width(Length::Fill),
            switch("Table", false),
            switch("Covers", true),
        ]
        .spacing(theme::S2)
        .align_y(iced::Alignment::Center);

        column![
            text("Anime list").font(theme::DISPLAY).size(theme::T_XL),
            tabs,
            controls,
            responsive(|size| {
                scrollable(self.body(narrow(size)))
                    .spacing(theme::S2)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }),
        ]
        .spacing(theme::S3)
        .into()
    }

    fn body(&self, narrow: bool) -> Element<'_, Message> {
        let shown = self.shown();
        if shown.is_empty() {
            let why = if self.logged_out && self.rows.values().all(Vec::is_empty) {
                "Your AniList list shows here after you log in in Settings."
            } else {
                "Nothing here."
            };
            text(why).style(theme::muted_text).into()
        } else if self.covers {
            row(shown.into_iter().map(cover_card))
                .spacing(theme::S3)
                .wrap()
                .into()
        } else {
            column![table_head(narrow), rule::horizontal(1).style(theme::line)]
                .extend(shown.into_iter().map(|r| table_row(r, narrow)))
                .spacing(theme::S2)
                .into()
        }
    }
}

fn cover<'a>(r: &ListRow, (w, h): (f32, f32)) -> Element<'a, Message> {
    match &r.cover {
        Some(p) => image(p.clone())
            .width(Length::Fixed(w))
            .height(Length::Fixed(h))
            .into(),
        None => container(Space::new())
            .width(Length::Fixed(w))
            .height(Length::Fixed(h))
            .style(theme::card)
            .into(),
    }
}

fn cover_card(r: &ListRow) -> Element<'_, Message> {
    let open = Message::Open(r.series_id);
    column![
        button(cover(r, CARD))
            .padding(0)
            .style(theme::text_button)
            .on_press(open.clone()),
        button(text(title(r)).size(theme::T_SM))
            .padding(0)
            .style(theme::text_button)
            .on_press(open),
        text(progress_text(r))
            .size(theme::T_SM)
            .style(theme::muted_text),
    ]
    .spacing(theme::S1)
    .width(Length::Fixed(CARD.0))
    .into()
}

/// The widths of the columns after the title: progress, score, type, season.
const COLUMNS: [f32; 4] = [190.0, 50.0, 80.0, 60.0];
/// The progress column when it is the only one after the title.
const PROGRESS_NARROW: f32 = 130.0;

fn columns(narrow: bool) -> &'static [f32] {
    if narrow { &[PROGRESS_NARROW] } else { &COLUMNS }
}

fn table_head<'a>(narrow: bool) -> Element<'a, Message> {
    let label = |t: &'static str| text(t).size(theme::T_SM).style(theme::muted_text);
    let mut head = row![label("Title").width(Length::Fill)].spacing(theme::S3);
    for (t, w) in ["Progress", "Score", "Type", "Season"]
        .into_iter()
        .zip(columns(narrow))
    {
        head = head.push(label(t).width(Length::Fixed(*w)));
    }
    head.into()
}

fn table_row(r: &ListRow, narrow: bool) -> Element<'_, Message> {
    let open = Message::Open(r.series_id);
    let mut name = column![text(title(r))];
    if r.new_on_disk > 0 {
        name = name.push(
            text(format!("{} new on disk", r.new_on_disk))
                .size(theme::T_SM)
                .style(theme::muted_text),
        );
    }
    let step = |label: &'static str, delta: i64| {
        button(label)
            .style(theme::secondary_button)
            .on_press(Message::Step {
                series_id: r.series_id,
                delta,
            })
    };
    let cells = [
        row![step("−", -1), text(progress_text(r)), step("+", 1)]
            .spacing(theme::S2)
            .align_y(iced::Alignment::Center)
            .into(),
        text(score_text(r.score)).into(),
        text(r.format.clone()).into(),
        text(r.season.map_or_else(String::new, |y| y.to_string())).into(),
    ];
    row![
        button(cover(r, THUMB))
            .padding(0)
            .style(theme::text_button)
            .on_press(open.clone()),
        button(name)
            .padding(0)
            .width(Length::Fill)
            .style(theme::text_button)
            .on_press(open),
    ]
    .extend(
        columns(narrow)
            .iter()
            .zip(cells)
            .map(|(w, c): (_, Element<'_, Message>)| container(c).width(Length::Fixed(*w)).into()),
    )
    .spacing(theme::S3)
    .align_y(iced::Alignment::Center)
    .into()
}
