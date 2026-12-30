//! Series page, part 1 (docs/UI.md "Series page"): the header, your entry with queued edits,
//! Play episode N and the series folder. The episode list is added below the entry.
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use iced::widget::{
    Column, Container, Space, button, column, container, image, pick_list, responsive, row, rule,
    scrollable, text, text_input,
};
use iced::{Alignment, Element, Length, Task};
use mimamori_service::app::{AppEvent, Ctx, Handle};
use mimamori_service::listsync::{self, Edit, ListService};
use mimamori_service::player;
use mimamori_service::store::Store;
use mimamori_service::views::{self, EpisodeRow, EpisodeState, SeriesPage, YourEntry};
use mimamori_service::{approval, ledger};

use super::{Action, Route, narrow, status_label};
use crate::finder::{Act, Entry};
use crate::keys::Shortcut;
use crate::{frame, theme};

const CLOSED: &str = "The service has stopped.";
const NOT_FOUND: &str = "This series is not in the catalog.";
const NOT_A_COUNT: &str = "Rewatches must be a whole number, 0 or more.";
const COVER: (f32, f32) = (180.0, 255.0);
const LABEL_W: f32 = 90.0;
const ENTRY_W: f32 = 380.0;
/// How long after the last key a box is saved.
const SETTLE: Duration = Duration::from_secs(1);

const STATUSES: [&str; 6] = [
    "CURRENT",
    "PLANNING",
    "COMPLETED",
    "PAUSED",
    "DROPPED",
    "REPEATING",
];

/// Everything the page shows, read in one service call.
#[derive(Debug, Clone, PartialEq)]
pub struct Data {
    pub page: SeriesPage,
    pub episodes: Vec<EpisodeRow>,
    /// The account's `AniList` score format; `None` when it could not be read.
    pub score_format: Option<String>,
}

/// A status in the drop-down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusOption(pub &'static str);

impl fmt::Display for StatusOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(status_label(self.0))
    }
}

/// A score in a score drop-down.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoreOption {
    pub value: f64,
    label: String,
}

impl fmt::Display for ScoreOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

/// How a score format is edited.
#[derive(Debug, Clone, PartialEq)]
enum ScoreInput {
    /// A number box up to `max`; `decimal` allows one decimal.
    Box {
        max: f64,
        decimal: bool,
    },
    List(Vec<ScoreOption>),
}

fn score_input(format: &str) -> Option<ScoreInput> {
    let numbers = |max: u8| {
        ScoreInput::List(
            (0..=max)
                .map(|n| ScoreOption {
                    value: f64::from(n),
                    label: if n == 0 {
                        "No score".to_string()
                    } else {
                        n.to_string()
                    },
                })
                .collect(),
        )
    };
    match format {
        "POINT_100" => Some(ScoreInput::Box {
            max: 100.0,
            decimal: false,
        }),
        "POINT_10_DECIMAL" => Some(ScoreInput::Box {
            max: 10.0,
            decimal: true,
        }),
        "POINT_10" => Some(numbers(10)),
        "POINT_5" => Some(numbers(5)),
        "POINT_3" => Some(ScoreInput::List(
            ["No score", ":(", ":|", ":)"]
                .iter()
                .enumerate()
                .map(|(i, l)| ScoreOption {
                    value: f64::from(u8::try_from(i).unwrap_or(0)),
                    label: (*l).to_string(),
                })
                .collect(),
        )),
        _ => None,
    }
}

/// The score options of a format, as shown; empty for a number box or an unknown format.
#[must_use]
pub fn score_labels(format: &str) -> Vec<String> {
    match score_input(format) {
        Some(ScoreInput::List(o)) => o.into_iter().map(|o| o.label).collect(),
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Rewatches,
    Started,
    Finished,
    Notes,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Loaded(Result<Box<Data>, String>),
    Status(&'static str),
    Step(i64),
    Score(f64),
    ScoreInput(String),
    ScoreSubmit,
    Input(Field, String),
    /// Enter in a box: save it now.
    Submit(Field),
    /// The box rested since this change; saves it unless it changed again.
    Settled(Field, u64),
    Play,
    /// Play this episode, from its row.
    PlayEpisode(u32),
    /// Approve the pick shown on this episode's row.
    Download(u32),
    OtherReleases(u32),
    Skip(u32),
    OpenFolder,
    Back,
    Saved(Result<String, String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Load(i64),
    /// Save what was typed on the series being left, and load the one opened.
    SaveAndLoad {
        series_id: i64,
        edit: Edit,
        load: i64,
    },
    /// Wait for the box to rest, then `Settled`.
    Settle(Field, u64),
    Edit {
        series_id: i64,
        edit: Edit,
    },
    Play {
        series_id: i64,
        ep: u32,
        title: String,
    },
    OpenFolder(PathBuf),
    Download {
        series_id: i64,
        approval_id: i64,
        title: String,
    },
    Skip {
        series_id: i64,
        ep: u32,
    },
}

fn closed<T>(r: Result<Result<T, String>, impl Sized>) -> Result<T, String> {
    r.map_err(|_| CLOSED.to_string()).and_then(|r| r)
}

fn load(h: &Handle, id: i64) -> Task<Message> {
    let h = h.clone();
    Task::perform(
        async move {
            closed(
                h.call(move |st, ctx| {
                    let page = views::series_page(st.conn(), &ctx.dirs.covers(), id, ctx.now)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| NOT_FOUND.to_string())?;
                    let episodes =
                        views::episodes(st.conn(), id, ctx.now).map_err(|e| e.to_string())?;
                    let score_format = ctx
                        .list
                        .and_then(|svc| svc.viewer().ok())
                        .map(|a| a.score_format)
                        .filter(|f| !f.is_empty());
                    Ok(Box::new(Data {
                        page,
                        episodes,
                        score_format,
                    }))
                })
                .await,
            )
        },
        Message::Loaded,
    )
}

fn player_name(k: player::Kind) -> &'static str {
    match k {
        player::Kind::Mpv => "mpv",
        player::Kind::Mpc => "MPC-HC/BE",
    }
}

/// Runs an action, says its text, then reloads the page.
fn act(
    h: &Handle,
    series_id: i64,
    f: impl FnOnce(&mut Store, &Ctx<'_>) -> Result<String, String> + Send + 'static,
) -> Task<Message> {
    let reload = load(h, series_id);
    let h = h.clone();
    Task::perform(async move { closed(h.call(f).await) }, Message::Saved).chain(reload)
}

pub fn request(h: &Handle, r: Request) -> Task<Message> {
    match r {
        Request::Load(id) => load(h, id),
        Request::Edit { series_id, edit } => {
            let reload = load(h, series_id);
            let h = h.clone();
            Task::perform(
                async move {
                    closed(
                        h.call(move |st, ctx| {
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
                        .await,
                    )
                },
                Message::Saved,
            )
            .chain(reload)
        }
        Request::Play {
            series_id,
            ep,
            title,
        } => {
            let h = h.clone();
            Task::perform(
                async move {
                    closed(
                        h.call(move |st, ctx| {
                            let started =
                                player::play(st, ctx, series_id, ep).map_err(|e| e.to_string())?;
                            let kind = player::configured(st.conn())
                                .map_err(|e| e.to_string())?
                                .kind;
                            let mut said =
                                format!("Opened {title} episode {ep} in {}…", player_name(kind));
                            if let Some(w) = started.warning {
                                said = format!("{said} {w}");
                            }
                            Ok(said)
                        })
                        .await,
                    )
                },
                Message::Saved,
            )
        }
        Request::Download {
            series_id,
            approval_id,
            title,
        } => act(h, series_id, move |st, ctx| {
            ctx.approvals(st.conn())
                .map_err(|e| e.to_string())?
                .approve(st, approval_id, approval::BY_USER)
                .map_err(|e| e.to_string())?;
            Ok(format!("Downloading {title}"))
        }),
        Request::Skip { series_id, ep } => act(h, series_id, move |st, ctx| {
            ledger::skip(st, series_id, &[ep], "", ctx.now).map_err(|e| e.to_string())?;
            Ok(format!("Skipped episode {ep}."))
        }),
        Request::SaveAndLoad {
            series_id,
            edit,
            load,
        } => Task::batch([
            request(h, Request::Edit { series_id, edit }),
            request(h, Request::Load(load)),
        ]),
        Request::Settle(f, n) => {
            Task::perform(tokio::time::sleep(SETTLE), move |()| Message::Settled(f, n))
        }
        Request::OpenFolder(p) => Task::perform(
            async move {
                crate::open::path(&p)
                    .map(|()| String::new())
                    .map_err(|e| e.to_string())
            },
            Message::Saved,
        ),
    }
}

#[derive(Debug, Default)]
pub struct State {
    id: i64,
    data: Option<Data>,
    /// The last score format read; the account's, so it holds across series.
    score_format: Option<String>,
    score: String,
    rewatches: String,
    started: String,
    finished: String,
    notes: String,
    /// The boxes with text not saved yet, each with the number of its last change.
    unsaved: Vec<(Field, u64)>,
    changes: u64,
    /// `None` means the system zone.
    tz: Option<jiff::tz::TimeZone>,
}

fn score_text(s: f64) -> String {
    if s == 0.0 {
        String::new()
    } else {
        format!("{s}")
    }
}

fn edit_of(f: impl FnOnce(&mut Edit)) -> Edit {
    let mut e = Edit::default();
    f(&mut e);
    e
}

impl State {
    pub fn event(&mut self, e: &AppEvent) -> Action<Request> {
        let mine = match e {
            AppEvent::Player(p) => p.series_id == self.id,
            AppEvent::RunFinished { .. } => true,
            _ => false,
        };
        if mine && self.id != 0 {
            Action::Request(Request::Load(self.id))
        } else {
            Action::None
        }
    }

    pub fn enter(&mut self, route: &Route) -> Action<Request> {
        let Route::Series(id) = route else {
            return Action::None;
        };
        let left = self.unsaved_edit();
        self.unsaved.clear();
        self.id = *id;
        self.data = None;
        Action::Request(match left {
            Some((series_id, edit)) => Request::SaveAndLoad {
                series_id,
                edit,
                load: *id,
            },
            None => Request::Load(*id),
        })
    }

    pub fn update(&mut self, m: Message) -> Action<Request> {
        match m {
            Message::Loaded(Ok(d)) => {
                // A reload chained after an edit can arrive after another series was opened.
                if d.page.series_id == self.id {
                    self.load(d);
                }
                Action::None
            }
            Message::Loaded(Err(e)) | Message::Saved(Err(e)) => Action::Say(e),
            Message::Saved(Ok(s)) if s.is_empty() => Action::None,
            Message::Saved(Ok(s)) => Action::Say(s),
            Message::Status(s) => {
                let same = self.data.as_ref().is_some_and(|d| d.page.list_status == s);
                if same {
                    Action::None
                } else {
                    self.edit(edit_of(|e| e.status = Some(s.to_string())))
                }
            }
            Message::Step(delta) => self.step(delta),
            Message::Score(v) => self.set_score(v),
            Message::ScoreInput(t) => {
                self.score = t;
                Action::None
            }
            Message::ScoreSubmit => self.submit_score(),
            Message::Input(f, t) => {
                *self.buffer(f) = t;
                self.changes += 1;
                self.unsaved.retain(|(g, _)| *g != f);
                self.unsaved.push((f, self.changes));
                Action::Request(Request::Settle(f, self.changes))
            }
            Message::Submit(f) => {
                self.unsaved.retain(|(g, _)| *g != f);
                self.submit(f)
            }
            Message::Settled(f, n) if self.unsaved.contains(&(f, n)) && self.complete(f) => {
                self.unsaved.retain(|(g, _)| *g != f);
                self.submit(f)
            }
            Message::Settled(f, n) => {
                // Left empty: nothing to keep, so the next reload fills it again.
                if self.text(f).trim().is_empty() {
                    self.unsaved.retain(|u| *u != (f, n));
                }
                Action::None
            }
            Message::Play => self.play(),
            Message::PlayEpisode(ep) => self.play_episode(ep),
            Message::Download(ep) => self.download(ep),
            Message::OtherReleases(ep) => Action::Go(Route::Releases {
                series_id: self.id,
                ep,
            }),
            Message::Skip(ep) => Action::Request(Request::Skip {
                series_id: self.id,
                ep,
            }),
            Message::OpenFolder => match self.data.as_ref().and_then(|d| d.page.folder.clone()) {
                Some(p) => Action::Request(Request::OpenFolder(p)),
                None => Action::None,
            },
            Message::Back => Action::Back,
        }
    }

    pub fn shortcut(&mut self, s: Shortcut) -> Action<Request> {
        match s {
            Shortcut::Enter => self.play(),
            Shortcut::Plus => self.step(1),
            Shortcut::Minus => self.step(-1),
            _ => Action::None,
        }
    }

    fn load(&mut self, d: Box<Data>) {
        if d.score_format.is_some() {
            self.score_format.clone_from(&d.score_format);
        }
        let e = d.page.entry.clone().unwrap_or(YourEntry {
            status: String::new(),
            progress: 0,
            score: 0.0,
            repeat_count: 0,
            started_at: String::new(),
            completed_at: String::new(),
            notes: String::new(),
        });
        self.score = score_text(e.score);
        // A reload (after an edit or a sync) leaves the boxes the user is typing in alone.
        for (f, v) in [
            (Field::Rewatches, e.repeat_count.to_string()),
            (Field::Started, e.started_at),
            (Field::Finished, e.completed_at),
            (Field::Notes, e.notes),
        ] {
            if !self.unsaved.iter().any(|(g, _)| *g == f) {
                *self.buffer(f) = v;
            }
        }
        self.data = Some(*d);
    }

    fn buffer(&mut self, f: Field) -> &mut String {
        match f {
            Field::Rewatches => &mut self.rewatches,
            Field::Started => &mut self.started,
            Field::Finished => &mut self.finished,
            Field::Notes => &mut self.notes,
        }
    }

    fn edit(&self, edit: Edit) -> Action<Request> {
        Action::Request(Request::Edit {
            series_id: self.id,
            edit,
        })
    }

    fn entry(&self) -> Option<&YourEntry> {
        self.data.as_ref().and_then(|d| d.page.entry.as_ref())
    }

    fn step(&mut self, delta: i64) -> Action<Request> {
        let Some(d) = self.data.as_mut() else {
            return Action::None;
        };
        let p = d.page.progress + delta;
        if p < 0 || d.page.episodes.is_some_and(|e| e > 0 && p > e) {
            return Action::None;
        }
        d.page.progress = p;
        if let Some(e) = d.page.entry.as_mut() {
            e.progress = p;
        }
        self.edit(edit_of(|e| e.progress = Some(p)))
    }

    fn set_score(&self, v: f64) -> Action<Request> {
        let stored = self.entry().map_or(0.0, |e| e.score);
        if (v - stored).abs() < f64::EPSILON {
            Action::None
        } else {
            self.edit(edit_of(|e| e.score = Some(v)))
        }
    }

    fn submit_score(&self) -> Action<Request> {
        let Some(ScoreInput::Box { max, decimal }) =
            self.score_format.as_deref().and_then(score_input)
        else {
            return Action::None;
        };
        let bad = || Action::Say(format!("Score must be 0 to {max}."));
        let t = self.score.trim();
        let v = if t.is_empty() {
            0.0
        } else {
            match t.parse::<f64>() {
                Ok(v) if v.is_finite() => v,
                _ => return bad(),
            }
        };
        let v = if decimal {
            (v * 10.0).round() / 10.0
        } else {
            v
        };
        if v < 0.0 || v > max || (!decimal && v.fract() != 0.0) {
            return bad();
        }
        self.set_score(v)
    }

    /// What the boxes still hold when the page is left within the second they rest.
    fn unsaved_edit(&self) -> Option<(i64, Edit)> {
        let mut all = Edit::default();
        for (f, _) in self.unsaved.iter().filter(|(f, _)| self.complete(*f)) {
            if let Action::Request(Request::Edit { edit, .. }) = self.submit(*f) {
                all.repeat_count = edit.repeat_count.or(all.repeat_count);
                all.started_at = edit.started_at.or(all.started_at);
                all.completed_at = edit.completed_at.or(all.completed_at);
                all.notes = edit.notes.or(all.notes);
            }
        }
        (all != Edit::default()).then_some((self.id, all))
    }

    fn text(&self, f: Field) -> &str {
        match f {
            Field::Rewatches => &self.rewatches,
            Field::Started => &self.started,
            Field::Finished => &self.finished,
            Field::Notes => &self.notes,
        }
    }

    /// Whether a box that rested holds a whole value: a date half typed waits for the rest.
    fn complete(&self, f: Field) -> bool {
        let date = |s: &str| s.len() == 10 && s.parse::<jiff::civil::Date>().is_ok();
        match f {
            Field::Rewatches => self.rewatches.trim().parse::<u32>().is_ok(),
            Field::Started => date(self.started.trim()),
            Field::Finished => date(self.finished.trim()),
            Field::Notes => true,
        }
    }

    fn submit(&self, f: Field) -> Action<Request> {
        let stored = self.entry();
        match f {
            Field::Rewatches => {
                let Ok(n) = self.rewatches.trim().parse::<i64>() else {
                    return Action::Say(NOT_A_COUNT.to_string());
                };
                if n < 0 {
                    return Action::Say(NOT_A_COUNT.to_string());
                }
                if n == stored.map_or(0, |e| e.repeat_count) {
                    return Action::None;
                }
                self.edit(edit_of(|e| e.repeat_count = Some(n)))
            }
            Field::Started | Field::Finished => {
                let (now, was) = if f == Field::Started {
                    (&self.started, stored.map(|e| &e.started_at))
                } else {
                    (&self.finished, stored.map(|e| &e.completed_at))
                };
                let now = now.trim();
                // Dates cannot be cleared yet, so an empty box sends nothing.
                if now.is_empty() || was.is_some_and(|w| w == now) {
                    return Action::None;
                }
                let v = Some(now.to_string());
                self.edit(edit_of(|e| {
                    if f == Field::Started {
                        e.started_at = v;
                    } else {
                        e.completed_at = v;
                    }
                }))
            }
            Field::Notes => {
                if stored.map_or("", |e| e.notes.as_str()) == self.notes {
                    return Action::None;
                }
                let n = self.notes.clone();
                self.edit(edit_of(|e| e.notes = Some(n)))
            }
        }
    }

    /// The lowest episode above the progress that is on disk.
    fn next_on_disk(&self) -> Option<u32> {
        let d = self.data.as_ref()?;
        d.episodes
            .iter()
            .filter(|r| matches!(r.state, EpisodeState::OnDisk { .. }))
            .map(|r| r.ep)
            .filter(|&ep| i64::from(ep) > d.page.progress)
            .min()
    }

    /// The episode after the progress, when it has aired and the series is on the list.
    fn next_unwatched(&self) -> Option<u32> {
        let d = self.data.as_ref()?;
        let ep = u32::try_from(d.page.progress + 1).ok()?;
        let aired = d.episodes.iter().any(|r| {
            r.ep == ep && !matches!(r.state, EpisodeState::Airs { .. } | EpisodeState::Unknown)
        });
        (aired && !d.page.list_status.is_empty()).then_some(ep)
    }

    /// What the finder offers on this page, the likeliest first.
    #[must_use]
    pub fn finder_actions(&self) -> Vec<Entry> {
        let Some(d) = &self.data else {
            return Vec::new();
        };
        let (series_id, title) = (self.id, d.page.title.as_str());
        let mut all = Vec::new();
        if let Some(ep) = self.next_on_disk() {
            let name = format!("Play episode {ep}");
            let act = Act::Play { series_id, ep };
            all.push(Entry::action(act, &name, title, Some("Play next")));
        }
        if let Some(ep) = self.next_unwatched() {
            let name = format!("Mark episode {ep} watched");
            let act = Act::Watched { series_id, ep };
            all.push(Entry::action(act, &name, title, None));
        }
        if d.page.folder.is_some() {
            all.push(Entry::action(
                Act::OpenFolder(series_id),
                "Open folder",
                title,
                None,
            ));
        }
        all
    }

    /// The other lists the finder can move the series to.
    #[must_use]
    pub fn finder_statuses(&self) -> Vec<Entry> {
        let Some(d) = &self.data else {
            return Vec::new();
        };
        let now = d.page.list_status.as_str();
        let verb = if now.is_empty() { "Add" } else { "Move" };
        STATUSES
            .into_iter()
            .filter(|s| *s != now)
            .map(|status| {
                let name = format!("{verb} to {}", status_label(status));
                let act = Act::Status {
                    series_id: self.id,
                    status,
                };
                let also = (status == "CURRENT").then_some("Follow");
                Entry::action(act, &name, &d.page.title, also)
            })
            .collect()
    }

    fn play(&self) -> Action<Request> {
        self.next_on_disk()
            .map_or(Action::None, |ep| self.play_episode(ep))
    }

    fn play_episode(&self, ep: u32) -> Action<Request> {
        match self.data.as_ref() {
            Some(d) => Action::Request(Request::Play {
                series_id: self.id,
                ep,
                title: d.page.title.clone(),
            }),
            None => Action::None,
        }
    }

    /// Approves the pick shown on the episode's row.
    fn download(&self, ep: u32) -> Action<Request> {
        let pick = self.data.as_ref().and_then(|d| {
            d.episodes.iter().find_map(|r| match &r.state {
                EpisodeState::Released { pick: Some(p) } if r.ep == ep => Some(p),
                _ => None,
            })
        });
        pick.map_or(Action::None, |p| {
            Action::Request(Request::Download {
                series_id: self.id,
                approval_id: p.approval_id,
                title: p.title.clone(),
            })
        })
    }

    /// Shows times in this zone instead of the system's.
    pub fn set_time_zone(&mut self, tz: jiff::tz::TimeZone) {
        self.tz = Some(tz);
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let Some(d) = &self.data else {
            return text("Loading…").style(theme::muted_text).into();
        };
        responsive(|size| {
            scrollable(
                self.top(&d.page, narrow(size))
                    .push(self.episodes_view(&d.episodes))
                    .spacing(theme::S4),
            )
            .spacing(theme::S2)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        })
        .into()
    }

    /// Everything above the episodes: side by side, or in a narrow window below each other.
    fn top<'a>(&'a self, p: &'a SeriesPage, narrow: bool) -> Column<'a, Message> {
        let names = column![
            button("Back")
                .padding(0)
                .style(theme::text_button)
                .on_press(Message::Back),
            titles(p),
        ]
        .spacing(theme::S3)
        .width(Length::Fill);
        if narrow {
            column![
                row![cover(p), names].spacing(theme::S4),
                self.status_view(p),
                self.actions(p),
                self.entry_view().width(Length::Fill),
            ]
        } else {
            column![
                row![
                    cover(p),
                    names.push(self.status_view(p)).push(self.actions(p)),
                    self.entry_view().width(Length::Fixed(ENTRY_W)),
                ]
                .spacing(theme::S4)
            ]
        }
    }

    fn actions<'a>(&self, p: &SeriesPage) -> Element<'a, Message> {
        let mut r = row![].spacing(theme::S2);
        if let Some(ep) = self.next_on_disk() {
            r = r.push(
                button(text(format!("Play episode {ep}")))
                    .style(theme::primary_button)
                    .on_press(Message::Play),
            );
        }
        if p.folder.is_some() {
            r = r.push(
                button("Open folder")
                    .style(theme::secondary_button)
                    .on_press(Message::OpenFolder),
            );
        }
        r.into()
    }

    fn status_view<'a>(&'a self, p: &'a SeriesPage) -> Element<'a, Message> {
        let labelled = |label: &'static str, w: Element<'a, Message>| {
            row![text(label).width(Length::Fixed(LABEL_W)), w]
                .spacing(theme::S3)
                .align_y(Alignment::Center)
        };
        let options = STATUSES.map(StatusOption);
        let selected = options.iter().find(|o| o.0 == p.list_status).cloned();
        let status = pick_list(options, selected, |o: StatusOption| Message::Status(o.0))
            .placeholder("Not on your list");
        let step = |label: &'static str, delta: i64| {
            button(label)
                .style(theme::secondary_button)
                .on_press(Message::Step(delta))
        };
        let progress = row![
            step("−", -1),
            text(match p.episodes {
                Some(e) => format!("{} / {e}", p.progress),
                None => format!("{} / ?", p.progress),
            }),
            step("+", 1)
        ]
        .spacing(theme::S2)
        .align_y(Alignment::Center);
        column![
            labelled("Status", status.into()),
            labelled("Progress", progress.into()),
            labelled("Score", self.score_view(p)),
        ]
        .spacing(theme::S2)
        .into()
    }

    fn entry_view(&self) -> Container<'_, Message> {
        let boxed = |label: &'static str, ph: &'static str, f: Field| {
            column![
                text(label).size(theme::T_SM).style(theme::muted_text),
                text_input(ph, self.text(f))
                    .on_input(move |t| Message::Input(f, t))
                    .on_submit(Message::Submit(f)),
            ]
            .spacing(theme::S1)
            .width(Length::Fill)
        };
        container(
            column![
                text("Your entry").font(theme::DISPLAY).size(theme::T_BASE),
                row![
                    boxed("Rewatches", "0", Field::Rewatches),
                    boxed("Started", "YYYY-MM-DD", Field::Started),
                    boxed("Finished", "YYYY-MM-DD", Field::Finished),
                ]
                .spacing(theme::S2),
                boxed("Notes", "", Field::Notes),
                text("Saved to AniList as you type; queued while offline.")
                    .size(theme::T_SM)
                    .style(theme::muted_text),
            ]
            .spacing(theme::S2),
        )
        .padding(theme::S3)
        .style(theme::card)
    }

    fn score_view<'a>(&'a self, p: &SeriesPage) -> Element<'a, Message> {
        let stored = p.entry.as_ref().map_or(0.0, |e| e.score);
        match self.score_format.as_deref().and_then(score_input) {
            Some(ScoreInput::Box { .. }) => text_input("No score", &self.score)
                .on_input(Message::ScoreInput)
                .on_submit(Message::ScoreSubmit)
                .width(Length::Fixed(120.0))
                .into(),
            Some(ScoreInput::List(options)) => {
                let selected = options
                    .iter()
                    .find(|o| (o.value - stored).abs() < f64::EPSILON)
                    .cloned();
                pick_list(options, selected, |o: ScoreOption| Message::Score(o.value)).into()
            }
            None => row![
                text(score_text(stored)),
                text("Connect to AniList to change the score.").style(theme::muted_text)
            ]
            .spacing(theme::S3)
            .into(),
        }
    }

    /// One row per episode with its state in words.
    fn episodes_view<'a>(&'a self, rows: &'a [EpisodeRow]) -> Element<'a, Message> {
        let tz = self.tz.clone().unwrap_or_else(jiff::tz::TimeZone::system);
        let mut list = column![
            text("Episodes").font(theme::DISPLAY).size(theme::T_LG),
            rule::horizontal(1).style(theme::line)
        ]
        .spacing(theme::S2);
        for r in rows {
            list = list.push(episode_row(r, &tz));
        }
        list.into()
    }
}

fn cover(p: &SeriesPage) -> Element<'_, Message> {
    match &p.cover {
        Some(path) => image(path.clone())
            .width(Length::Fixed(COVER.0))
            .height(Length::Fixed(COVER.1))
            .into(),
        None => container(Space::new())
            .width(Length::Fixed(COVER.0))
            .height(Length::Fixed(COVER.1))
            .style(theme::card)
            .into(),
    }
}

fn titles(p: &SeriesPage) -> Element<'_, Message> {
    let heading = if p.romaji.is_empty() {
        &p.title
    } else {
        &p.romaji
    };
    let mut titles = column![
        text(heading.as_str())
            .font(theme::DISPLAY)
            .size(theme::T_XL)
    ]
    .spacing(theme::S1);
    for other in [&p.english, &p.native] {
        if !other.is_empty() && other != heading {
            titles = titles.push(text(other.as_str()).style(theme::muted_text));
        }
    }
    let mut parts = Vec::new();
    if !p.format.is_empty() {
        parts.push(p.format.clone());
    }
    if let Some(n) = p.episodes {
        parts.push(format!("{n} episodes"));
    }
    if let Some(y) = p.season_year {
        parts.push(y.to_string());
    }
    if let Some(s) = p.studio.as_ref().filter(|s| !s.is_empty()) {
        parts.push(s.clone());
    }
    titles = titles.push(text(parts.join(" · ")).style(theme::muted_text));
    titles.into()
}

/// "Airs <weekday> <HH:MM>" in the given zone.
#[must_use]
pub fn airs_text(at: i64, tz: &jiff::tz::TimeZone) -> String {
    match jiff::Timestamp::from_second(at) {
        Ok(ts) => format!(
            "Airs {}",
            ts.to_zoned_datetime(tz.clone()).strftime("%a %H:%M")
        ),
        Err(_) => "Not known yet".to_owned(),
    }
}

fn episode_row<'a>(r: &'a EpisodeRow, tz: &jiff::tz::TimeZone) -> Element<'a, Message> {
    let ep = r.ep;
    let mut line = row![text(format!("Episode {}", r.ep)).width(Length::Fixed(LABEL_W))]
        .spacing(theme::S3)
        .align_y(Alignment::Center);
    let word = |t: &'static str| text(t).width(Length::Fixed(LABEL_W));
    match &r.state {
        EpisodeState::Watched => {
            line = line.push(word("Watched").style(theme::state_text(theme::State::Ok)));
        }
        EpisodeState::OnDisk { .. } => {
            line = line.push(word("On disk").width(Length::Fill)).push(
                button("Play")
                    .style(theme::secondary_button)
                    .on_press(Message::PlayEpisode(ep)),
            );
        }
        EpisodeState::Downloading { progress } => {
            line = line.push(
                text(format!("Downloading {:.0} %", progress * 100.0))
                    .style(|_| text::Style {
                        color: Some(theme::INFLIGHT),
                    })
                    .width(Length::Fixed(LABEL_W * 1.5)),
            );
        }
        EpisodeState::Released { pick } => {
            line = line.push(word("Released"));
            if let Some(p) = pick {
                line = line
                    .push(
                        text(p.title.as_str())
                            .style(theme::muted_text)
                            .width(Length::Fill),
                    )
                    .push(text(frame::size(u64::try_from(p.size).unwrap_or(0))))
                    .push(text(format!("{} seeders", p.seeders)))
                    .push(
                        button("Download")
                            .style(theme::primary_button)
                            .on_press(Message::Download(ep)),
                    );
            } else {
                line = line.push(Space::new().width(Length::Fill));
            }
            line = line
                .push(
                    button("Other releases")
                        .style(theme::secondary_button)
                        .on_press(Message::OtherReleases(ep)),
                )
                .push(
                    button("Skip episode")
                        .style(theme::text_button)
                        .on_press(Message::Skip(ep)),
                );
        }
        EpisodeState::Airs { at } => line = line.push(text(airs_text(*at, tz))),
        EpisodeState::NotWanted => {
            line = line.push(text("Not wanted").style(theme::muted_text));
        }
        EpisodeState::Unknown => {
            line = line.push(text("Not known yet").style(theme::muted_text));
        }
    }
    line.into()
}
