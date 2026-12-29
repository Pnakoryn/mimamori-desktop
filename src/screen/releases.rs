//! Releases for an episode (docs/UI.md "Releases"): every release the sources found for one
//! episode, ranked first, the ones the rules left out after them, muted.
use iced::widget::{Column, Row, button, column, container, row, scrollable, text};
use iced::{Element, Length, Task};
use mimamori_service::app::{AppEvent, Handle};
use mimamori_service::dispatch;
use mimamori_service::manual;
use mimamori_service::planner::manual::{Hit, ManualResult, Relation};

use super::{Action, Route};
use crate::{frame, theme};

/// The page's data: this episode's releases of the series.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub series_title: String,
    pub ranked: Vec<Hit>,
    pub left_out: Vec<Hit>,
    pub errors: Vec<String>,
}

/// How a grab ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// Started; the message bar text.
    Ok(String),
    /// Failed; the error's text.
    Failed(String),
    /// The release covers held episodes: confirm this hash.
    NeedsConfirm(String),
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Result<Loaded, String>),
    Done(Done),
    /// The service has stopped.
    Closed,
    Download {
        hash: String,
        title: String,
        confirm: bool,
    },
    SearchAgain,
    Back,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Load {
        series_id: i64,
        ep: u32,
        fresh: bool,
    },
    Grab {
        series_id: i64,
        hash: String,
        title: String,
        confirm: bool,
    },
}

const STOPPED: &str = "The service has stopped.";

/// Keeps this episode's hits of the series: ranked by rank, the others in source order.
#[must_use]
pub fn split(result: ManualResult, ep: u32) -> Loaded {
    let (mut ranked, left_out): (Vec<Hit>, Vec<Hit>) = result
        .hits
        .into_iter()
        .filter(|h| {
            h.relation == Relation::Series
                && (h.episodes.contains(&ep)
                    || (h.episodes.is_empty() && h.name_episodes.contains(&ep)))
        })
        .partition(|h| h.accepted);
    ranked.sort_by_key(|h| h.rank);
    Loaded {
        series_title: result.series_title,
        ranked,
        left_out,
        errors: result.errors,
    }
}

pub fn request(handle: &Handle, req: Request) -> Task<Message> {
    let handle = handle.clone();
    match req {
        Request::Load {
            series_id,
            ep,
            fresh,
        } => Task::perform(
            async move {
                handle
                    .call(move |st, ctx| {
                        let found = if fresh {
                            ctx.manual.search(st, series_id, "")
                        } else {
                            match ctx.manual.last(st, series_id) {
                                Err(manual::Error::NoSearch) => {
                                    ctx.manual.search(st, series_id, "")
                                }
                                other => other,
                            }
                        };
                        found.map(|r| split(r, ep)).map_err(|e| e.to_string())
                    })
                    .await
            },
            |r| r.map_or(Message::Closed, Message::Loaded),
        ),
        Request::Grab {
            series_id,
            hash,
            title,
            confirm,
        } => Task::perform(
            async move {
                handle
                    .call(move |st, ctx| {
                        let approval = match ctx.approvals(st.conn()) {
                            Ok(a) => a,
                            Err(e) => return Done::Failed(e.to_string()),
                        };
                        let dispatcher = dispatch::Dispatcher {
                            engine: approval.engine,
                            guard: approval.guard,
                            opts: approval.opts.clone(),
                        };
                        let opts = manual::GrabOptions {
                            confirm,
                            episodes: Vec::new(),
                        };
                        match ctx.manual.grab(st, &dispatcher, series_id, &hash, &opts) {
                            Ok(_) => Done::Ok(format!("Downloading {title}")),
                            Err(manual::Error::NeedsConfirm) => Done::NeedsConfirm(hash),
                            Err(e) => Done::Failed(e.to_string()),
                        }
                    })
                    .await
            },
            |r| r.map_or(Message::Closed, Message::Done),
        ),
    }
}

#[derive(Debug, Default)]
pub struct State {
    series_id: i64,
    ep: u32,
    result: Option<Loaded>,
    /// The info hash whose grab needs a confirmation.
    confirm: Option<String>,
}

impl State {
    pub fn event(&mut self, _e: &AppEvent) -> Action<Request> {
        Action::None
    }

    pub fn enter(&mut self, route: &Route) -> Action<Request> {
        let Route::Releases { series_id, ep } = *route else {
            return Action::None;
        };
        *self = State {
            series_id,
            ep,
            ..State::default()
        };
        Action::Request(Request::Load {
            series_id,
            ep,
            fresh: false,
        })
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Loaded(Ok(l)) => {
                self.result = Some(l);
                Action::None
            }
            Message::Loaded(Err(e)) | Message::Done(Done::Failed(e)) => Action::Say(e),
            Message::Done(Done::Ok(s)) => {
                self.confirm = None;
                Action::Say(s)
            }
            Message::Done(Done::NeedsConfirm(hash)) => {
                self.confirm = Some(hash);
                Action::Say(manual::Error::NeedsConfirm.to_string())
            }
            Message::Closed => Action::Say(STOPPED.to_string()),
            Message::Download {
                hash,
                title,
                confirm,
            } => Action::Request(Request::Grab {
                series_id: self.series_id,
                hash,
                title,
                confirm,
            }),
            Message::SearchAgain => Action::Request(Request::Load {
                series_id: self.series_id,
                ep: self.ep,
                fresh: true,
            }),
            Message::Back => Action::Back,
        }
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let mut page = Column::new().spacing(theme::S3);
        page = page.push(
            button("Back")
                .padding(0)
                .style(theme::text_button)
                .on_press(Message::Back),
        );
        page = page.push(
            text(format!("Releases for episode {}", self.ep))
                .size(theme::T_XL)
                .font(theme::DISPLAY),
        );
        let Some(l) = &self.result else {
            return page.into();
        };
        page = page.push(text(&l.series_title).style(theme::muted_text));
        page = page.push(
            button("Search again")
                .style(theme::text_button)
                .on_press(Message::SearchAgain),
        );
        for (i, h) in l.ranked.iter().enumerate() {
            page = page.push(self.hit_row(h, i == 0, false));
        }
        for h in &l.left_out {
            page = page.push(self.hit_row(h, false, true));
        }
        for e in &l.errors {
            page = page.push(text(e).size(theme::T_SM).style(theme::muted_text));
        }
        if l.ranked.is_empty() && l.left_out.is_empty() {
            page = page.push(text("No releases found for this episode.").style(theme::muted_text));
        }
        scrollable(page)
            .spacing(theme::S2)
            .width(Length::Fill)
            .into()
    }

    fn hit_row<'a>(&self, h: &'a Hit, top: bool, left_out: bool) -> Element<'a, Message> {
        let r = &h.release;
        let muted = |s: String| text(s).size(theme::T_SM).style(theme::muted_text);
        let size = frame::size(u64::try_from(r.size).unwrap_or(0));
        let mut info = Row::new().spacing(theme::S4);
        info = info
            .push(muted(size))
            .push(muted(format!("{} seeders", r.seeders)));
        let reasons = h.reasons.join(", ");
        let why = if left_out {
            reasons
        } else {
            format!("Why: {reasons}")
        };
        info = info.push(muted(why));
        let title = if left_out {
            text(&r.title).style(theme::muted_text)
        } else {
            text(&r.title)
        };
        let confirming = self.confirm.as_deref() == Some(r.info_hash.as_str());
        let go = |label: &'static str, confirm: bool| {
            button(label).on_press(Message::Download {
                hash: r.info_hash.clone(),
                title: r.title.clone(),
                confirm,
            })
        };
        let action: Element<'a, Message> = if confirming || left_out {
            go("Download anyway", confirming)
                .style(theme::text_button)
                .into()
        } else if top {
            go("Download", false).style(theme::primary_button).into()
        } else {
            go("Download", false).style(theme::secondary_button).into()
        };
        container(
            row![
                column![title, info.wrap().vertical_spacing(theme::S1)]
                    .spacing(theme::S1)
                    .width(Length::Fill),
                action
            ]
            .spacing(theme::S3),
        )
        .padding(theme::S3)
        .style(theme::card)
        .into()
    }
}
