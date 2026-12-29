//! Downloads (docs/UI.md "Downloads"): the engine snapshot with its limits, a Downloading and a
//! Seeding section, Pause all, and per-row Pause/Resume and Open folder.
use std::collections::BTreeMap;
use std::path::Path;

use iced::widget::{
    Column, button, column, container, progress_bar, responsive, row, scrollable, text, text_input,
};
use iced::{Element, Length, Task};
use mimamori_service::app::{AppEvent, Closed, Handle};
use mimamori_service::engine::TorrentEngine;
use mimamori_service::engine::managed::{RowState, Snapshot, TorrentRow};
use mimamori_service::store;
use mimamori_service::torrents::{self, Pick};

use super::{Action, Route, narrow, pair};
use crate::{frame, theme};

const CLOSED: &str = "The service has stopped.";

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// Series titles by id.
    Loaded(Result<BTreeMap<i64, String>, String>),
    /// A fresh engine snapshot.
    Fresh(Snapshot),
    /// A request failed.
    Failed(String),
    /// The save path of a download, to open.
    Folder(Result<Option<String>, String>),
    PauseAll,
    ResumeAll,
    Pause(String),
    Resume(String),
    OpenFolder(String),
    /// The magnet box.
    Magnet(String),
    AddMagnet,
    PickFile,
    /// The answer of an add.
    Added(Result<(), String>),
    /// Ask what to do with the files of this torrent.
    Remove(String),
    KeepTorrent,
    ConfirmRemove {
        hash: String,
        delete_files: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Load,
    PauseAll,
    ResumeAll,
    Pause(String),
    Resume(String),
    OpenFolder(String),
    AddMagnet(String),
    PickFile,
    Remove { hash: String, delete_files: bool },
}

fn closed<T>(r: Result<Result<T, String>, Closed>) -> Result<T, String> {
    r.unwrap_or_else(|Closed| Err(CLOSED.to_string()))
}

/// Runs an engine action, then takes a fresh snapshot.
fn act(
    h: &Handle,
    f: impl FnOnce(&mimamori_service::engine::managed::ManagedEngine) -> Result<(), String>
    + Send
    + 'static,
) -> Task<Message> {
    let h2 = h.clone();
    let h3 = h.clone();
    Task::perform(
        async move { h3.call(move |_, ctx| f(ctx.engine)).await },
        closed,
    )
    .then(move |r| match r {
        Ok(()) => Task::done(Message::Fresh(h2.snapshot())),
        Err(e) => Task::done(Message::Failed(e)),
    })
}

/// Adds a torrent by hand, then takes a fresh snapshot.
fn add(h: &Handle, pick: Pick) -> Task<Message> {
    let (h2, h3) = (h.clone(), h.clone());
    Task::perform(
        async move {
            h2.call(move |st, ctx| {
                torrents::add(st.conn(), ctx.engine.as_ref(), ctx.guard, pick).map(|_| ())
            })
            .await
        },
        closed,
    )
    .then(move |r| {
        Task::batch([
            Task::done(Message::Added(r)),
            Task::done(Message::Fresh(h3.snapshot())),
        ])
    })
}

pub fn request(h: &Handle, r: Request) -> Task<Message> {
    match r {
        Request::Load => {
            let h2 = h.clone();
            Task::batch([
                Task::done(Message::Fresh(h.snapshot())),
                Task::perform(
                    async move {
                        h2.call(|st, _| {
                            store::list_series(st.conn())
                                .map(|all| {
                                    all.into_iter()
                                        .map(|s| {
                                            let t = if s.title_romaji.is_empty() {
                                                s.title_english
                                            } else {
                                                s.title_romaji
                                            };
                                            (s.id, t)
                                        })
                                        .collect::<BTreeMap<_, _>>()
                                })
                                .map_err(|e| e.to_string())
                        })
                        .await
                    },
                    |r| Message::Loaded(closed(r)),
                ),
            ])
        }
        Request::PauseAll => act(h, |e| e.pause_all().map_err(|e| e.to_string())),
        Request::ResumeAll => act(h, |e| e.resume_all().map_err(|e| e.to_string())),
        Request::Pause(hash) => act(h, move |e| {
            TorrentEngine::pause(e, &hash).map_err(|e| e.to_string())
        }),
        Request::Resume(hash) => act(h, move |e| {
            TorrentEngine::resume(e, &hash).map_err(|e| e.to_string())
        }),
        Request::AddMagnet(link) => add(h, Pick::Magnet(link)),
        Request::PickFile => {
            let h2 = h.clone();
            Task::future(crate::open::pick_torrent()).then(move |b| match b {
                Some(bytes) => add(&h2, Pick::File(bytes)),
                None => Task::none(),
            })
        }
        Request::Remove { hash, delete_files } => act(h, move |e| {
            TorrentEngine::remove(e, &hash, delete_files).map_err(|e| e.to_string())
        }),
        Request::OpenFolder(hash) => {
            let hash = hash.to_lowercase();
            let h2 = h.clone();
            Task::perform(
                async move {
                    h2.call(move |st, _| {
                        store::list_engine_torrents(st.conn())
                            .map(|all| {
                                all.into_iter()
                                    .find(|t| t.info_hash == hash)
                                    .map(|t| t.save_path)
                                    .filter(|p| !p.is_empty())
                            })
                            .map_err(|e| e.to_string())
                    })
                    .await
                },
                |r| Message::Folder(closed(r)),
            )
        }
    }
}

#[derive(Debug, Default)]
pub struct State {
    snapshot: Option<Snapshot>,
    titles: BTreeMap<i64, String>,
    magnet: String,
    /// The torrent whose removal waits for a second click.
    removing: Option<String>,
}

impl State {
    pub fn event(&mut self, e: &AppEvent) -> Action<Request> {
        if let AppEvent::Torrents(s) = e {
            self.snapshot = Some(s.clone());
        }
        Action::None
    }

    pub fn enter(&mut self, route: &Route) -> Action<Request> {
        if matches!(route, Route::Downloads) {
            Action::Request(Request::Load)
        } else {
            Action::None
        }
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Loaded(Ok(t)) => {
                self.titles = t;
                Action::None
            }
            Message::Loaded(Err(e)) | Message::Failed(e) | Message::Folder(Err(e)) => {
                Action::Say(e)
            }
            Message::Fresh(s) => {
                self.snapshot = Some(s);
                Action::None
            }
            Message::Folder(Ok(Some(p))) => match crate::open::path(Path::new(&p)) {
                Ok(()) => Action::None,
                Err(e) => Action::Say(format!("Could not open the folder: {e}")),
            },
            Message::Folder(Ok(None)) => Action::Say("This download has no folder yet.".into()),
            Message::PauseAll => Action::Request(Request::PauseAll),
            Message::ResumeAll => Action::Request(Request::ResumeAll),
            Message::Pause(h) => Action::Request(Request::Pause(h)),
            Message::Resume(h) => Action::Request(Request::Resume(h)),
            Message::OpenFolder(h) => Action::Request(Request::OpenFolder(h)),
            Message::Magnet(s) => {
                self.magnet = s;
                Action::None
            }
            Message::AddMagnet if self.magnet.trim().is_empty() => Action::None,
            Message::AddMagnet => Action::Request(Request::AddMagnet(self.magnet.clone())),
            Message::PickFile => Action::Request(Request::PickFile),
            Message::Added(Ok(())) => {
                self.magnet.clear();
                Action::Say("Added to Downloads.".into())
            }
            Message::Added(Err(e)) => Action::Say(e),
            Message::Remove(h) => {
                self.removing = Some(h);
                Action::None
            }
            Message::KeepTorrent => {
                self.removing = None;
                Action::None
            }
            Message::ConfirmRemove { hash, delete_files } => {
                self.removing = None;
                Action::Request(Request::Remove { hash, delete_files })
            }
        }
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        responsive(|size| self.page(narrow(size))).into()
    }

    fn page(&self, narrow: bool) -> Element<'_, Message> {
        let mut page = Column::new().spacing(theme::S4);
        let Some(snap) = &self.snapshot else {
            return page
                .push(text("Downloads").font(theme::DISPLAY).size(theme::T_XL))
                .into();
        };
        page = page.push(header(snap)).push(self.add_view());
        if let Some(e) = &snap.error {
            page = page.push(
                text(format!("The downloads could not be read: {e}"))
                    .size(theme::T_SM)
                    .style(theme::muted_text),
            );
        }
        if snap.rows.is_empty() {
            page = page.push(text("No downloads.").style(theme::muted_text));
        }
        for (label, finished) in [("Downloading", false), ("Seeding", true)] {
            let rows: Vec<_> = snap
                .rows
                .iter()
                .filter(|r| r.finished == finished)
                .collect();
            if rows.is_empty() {
                continue;
            }
            page = page.push(text(label).font(theme::DISPLAY).size(theme::T_LG));
            for r in rows {
                page = page.push(self.row_view(r, narrow));
            }
        }
        scrollable(page)
            .spacing(theme::S2)
            .width(Length::Fill)
            .into()
    }

    fn add_view(&self) -> Element<'_, Message> {
        row![
            text_input("Paste a magnet link", &self.magnet)
                .on_input(Message::Magnet)
                .on_submit(Message::AddMagnet)
                .size(theme::T_BASE)
                .padding(theme::S2),
            button("Add")
                .on_press_maybe((!self.magnet.trim().is_empty()).then_some(Message::AddMagnet))
                .style(theme::secondary_button),
            button("Open .torrent file…")
                .on_press(Message::PickFile)
                .style(theme::secondary_button),
        ]
        .spacing(theme::S3)
        .align_y(iced::Alignment::Center)
        .into()
    }

    fn row_view<'a>(&'a self, r: &'a TorrentRow, narrow: bool) -> Element<'a, Message> {
        let small = |t: String| text(t).size(theme::T_SM).style(theme::muted_text);
        let series = r.series_id.and_then(|id| self.titles.get(&id));
        let heading = series.map_or(r.name.as_str(), String::as_str);
        let mut info = column![text(heading).font(theme::DISPLAY).size(theme::T_BASE)]
            .spacing(theme::S1)
            .width(Length::Fill);
        if series.is_some() {
            info = info.push(small(r.name.clone()));
        }
        let have = if r.finished || r.total_bytes == 0 {
            if r.finished { 1.0 } else { 0.0 }
        } else {
            r.progress.clamp(0.0, 1.0)
        };
        #[allow(clippy::cast_possible_truncation)]
        let bar = progress_bar(0.0..=1.0, have as f32)
            .girth(theme::S2)
            .style(theme::inflight_bar)
            .length(Length::Fill);
        let mut facts = row![small(frame::size(r.total_bytes))].spacing(theme::S4);
        if r.finished {
            let ratio = if r.seed_ratio_limit == 0.0 {
                format!("ratio {:.2}", r.ratio)
            } else {
                format!("ratio {:.2} / {:.2}", r.ratio, r.seed_ratio_limit)
            };
            facts = facts
                .push(small(ratio))
                .push(small(format!("up {}", frame::speed(r.up_bps))));
        } else {
            let pct = if r.total_bytes == 0 {
                0.0
            } else {
                have * 100.0
            };
            facts = facts
                .push(small(format!("{pct:.0} %")))
                .push(small(frame::speeds_line(r.down_bps, r.up_bps)));
        }
        match &r.state {
            RowState::Queued => facts = facts.push(small("Queued".into())),
            RowState::Paused => facts = facts.push(small("Paused".into())),
            RowState::Error(e) => {
                facts = facts.push(
                    text(format!("Error: {e}"))
                        .size(theme::T_SM)
                        .style(theme::state_text(theme::State::Bad)),
                );
            }
            RowState::Downloading | RowState::Seeding => {}
        }
        let toggle = if r.state == RowState::Paused {
            button("Resume").on_press(Message::Resume(r.infohash.clone()))
        } else {
            button("Pause").on_press(Message::Pause(r.infohash.clone()))
        };
        let info = info
            .push(bar)
            .push(facts.wrap().vertical_spacing(theme::S1));
        let mut actions = row![
            toggle.style(theme::secondary_button),
            button("Open folder")
                .on_press(Message::OpenFolder(r.infohash.clone()))
                .style(theme::text_button),
        ]
        .spacing(theme::S3);
        let removing = self.removing.as_ref() == Some(&r.infohash);
        if !removing {
            actions = actions.push(
                button("Remove")
                    .on_press(Message::Remove(r.infohash.clone()))
                    .style(theme::text_button),
            );
        }
        let mut card = Column::new()
            .spacing(theme::S3)
            .push(pair(info, actions, narrow));
        if removing {
            let confirm = |label, delete_files| {
                button(label)
                    .on_press(Message::ConfirmRemove {
                        hash: r.infohash.clone(),
                        delete_files,
                    })
                    .style(theme::secondary_button)
            };
            let answers = row![
                confirm("Keep the files", false),
                confirm("Delete the files", true),
                button("Cancel")
                    .on_press(Message::KeepTorrent)
                    .style(theme::secondary_button),
            ]
            .spacing(theme::S2);
            let ask = text("Remove this torrent?").width(Length::Fill);
            card = card.push(pair(ask, answers, narrow));
        }
        container(card).padding(theme::S3).style(theme::card).into()
    }
}

fn header(snap: &Snapshot) -> Element<'_, Message> {
    let limit = |bps: u64, lim: Option<u64>| match lim {
        Some(l) => format!("{} / {} limit", frame::speed(bps), frame::speed(l)),
        None => frame::speed(bps),
    };
    let speeds = format!(
        "down {}  up {}",
        limit(snap.down_bps, snap.down_limit),
        limit(snap.up_bps, snap.up_limit)
    );
    let (label, msg) = if snap.paused_all {
        ("Resume all", Message::ResumeAll)
    } else {
        ("Pause all", Message::PauseAll)
    };
    row![
        text("Downloads").font(theme::DISPLAY).size(theme::T_XL),
        text(speeds)
            .style(theme::muted_text)
            .width(Length::Fill)
            .align_x(iced::Alignment::End),
        button(label).on_press(msg).style(theme::secondary_button),
    ]
    .spacing(theme::S3)
    .align_y(iced::Alignment::Center)
    .into()
}
