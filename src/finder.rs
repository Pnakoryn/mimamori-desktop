//! The finder (docs/UI.md "Finder"): a box over the page that goes to a series, a screen or a
//! setting, or does something, by a few letters. It searches only what is stored.

use std::cmp::Reverse;

use iced::keyboard::{Key as Press, Modifiers, key::Named};
use iced::widget::text::Wrapping;
use iced::widget::{Column, button, column, container, mouse_area, opaque, row, text, text_input};
use iced::{Element, Length, Task};
use mimamori_core::finder::Key;
use mimamori_service::app::{Closed, Handle};
use mimamori_service::views::{self, SeriesNames};

use crate::screen::{Nav, settings, status_label};
use crate::theme;

pub const BOX: &str = "finder-box";
const WIDTH: f32 = 600.0;

/// What a result opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Series(i64),
    Screen(Nav),
    Setting(&'static str),
    Action(Act),
}

/// Something the finder can do: what a button does on this page, or anywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Play {
        series_id: i64,
        ep: u32,
    },
    Watched {
        series_id: i64,
        ep: u32,
    },
    Status {
        series_id: i64,
        status: &'static str,
    },
    OpenFolder(i64),
    CheckNow,
    Rescan,
    PauseAll,
    ResumeAll,
}

impl Target {
    fn kind(self) -> Kind {
        match self {
            Target::Series(_) => Kind::Series,
            Target::Screen(_) => Kind::Screens,
            Target::Setting(_) => Kind::Settings,
            Target::Action(_) => Kind::Actions,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Series,
    Screens,
    Settings,
    Actions,
}

impl Kind {
    /// Of equally good matches the first kind wins: going somewhere before doing something.
    const ALL: [Kind; 4] = [Kind::Series, Kind::Screens, Kind::Settings, Kind::Actions];

    fn label(self) -> &'static str {
        match self {
            Kind::Series => "Series",
            Kind::Screens => "Screens",
            Kind::Settings => "Settings",
            Kind::Actions => "Actions",
        }
    }

    /// How many results it shows: together they fit on a small screen without scrolling.
    fn most(self) -> usize {
        match self {
            Kind::Series => 5,
            Kind::Screens | Kind::Settings | Kind::Actions => 3,
        }
    }
}

/// Something the finder can open.
#[derive(Debug, Clone)]
pub struct Entry {
    target: Target,
    name: String,
    /// Said next to the name.
    note: String,
    key: Key,
    /// Other names, each with its key; the one that matched is said instead of the note.
    others: Vec<(String, Key)>,
}

impl Entry {
    fn new(target: Target, name: &str, note: &str) -> Self {
        Self {
            target,
            name: name.to_owned(),
            note: note.to_owned(),
            key: Key::new(name),
            others: Vec::new(),
        }
    }

    /// An action, found by `also` too.
    #[must_use]
    pub fn action(act: Act, name: &str, note: &str, also: Option<&str>) -> Self {
        let mut e = Self::new(Target::Action(act), name, note);
        e.others = also
            .map(|t| (t.to_owned(), Key::new(t)))
            .into_iter()
            .collect();
        e
    }

    #[must_use]
    pub fn target(&self) -> Target {
        self.target
    }

    #[must_use]
    pub fn series(s: SeriesNames) -> Self {
        let mut e = Self::new(
            Target::Series(s.series_id),
            &s.title,
            status_label(&s.list_status),
        );
        e.others = s
            .others
            .into_iter()
            .map(|t| {
                let key = Key::new(&t);
                (t, key)
            })
            .collect();
        e
    }

    /// The best score of its names, whether that is the name shown, and the note that goes with it.
    fn find(&self, query: &Key) -> Option<(i32, bool, &str)> {
        let own = self.key.score(query).map(|s| (s, true, self.note.as_str()));
        let other = self
            .others
            .iter()
            .filter_map(|(t, k)| Some((k.score(query)?, false, t.as_str())))
            .max_by_key(|o| o.0);
        // Its own name wins a tie.
        match (own, other) {
            (Some(a), Some(b)) => Some(if b.0 > a.0 { b } else { a }),
            (a, b) => a.or(b),
        }
    }
}

/// The actions that every page has.
#[must_use]
pub fn everywhere(paused_all: bool) -> [Entry; 3] {
    [
        Entry::action(
            Act::CheckNow,
            "Check now",
            "AniList, library and new releases",
            Some("Sync"),
        ),
        if paused_all {
            Entry::action(Act::ResumeAll, "Resume downloads", "", None)
        } else {
            Entry::action(Act::PauseAll, "Pause downloads", "", None)
        },
        Entry::action(Act::Rescan, "Rescan library", "", None),
    ]
}

/// The screens and the settings, which are always there.
fn fixed() -> Vec<Entry> {
    let screens = Nav::ALL.map(|n| Entry::new(Target::Screen(n), n.label(), ""));
    let settings = settings::ROWS.map(|(name, group)| {
        let mut e = Entry::new(Target::Setting(name), name, group);
        // "player path" finds the player's path.
        e.others = vec![(group.to_owned(), Key::new(&format!("{group} {name}")))];
        e
    });
    screens.into_iter().chain(settings).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Hit {
    target: Target,
    name: String,
    note: String,
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Result<Vec<Entry>, String>),
    Input(String),
    Open(Target),
    Close,
}

/// What the app does after a message or a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    Close,
    Open(Target),
    Say(String),
}

#[derive(Debug, Default)]
pub struct State {
    query: String,
    entries: Vec<Entry>,
    /// In the order shown, so by kind.
    hits: Vec<Hit>,
    picked: usize,
}

impl State {
    /// A finder with the screens, the settings and these actions; the series come with [`load`].
    #[must_use]
    pub fn new(actions: Vec<Entry>) -> Self {
        let mut s = Self {
            entries: fixed(),
            ..Self::default()
        };
        s.entries.extend(actions);
        s.search();
        s
    }

    pub fn update(&mut self, m: Message) -> Outcome {
        match m {
            Message::Loaded(Ok(series)) => {
                self.entries.extend(series);
                self.search();
                Outcome::Nothing
            }
            Message::Loaded(Err(e)) => Outcome::Say(e),
            Message::Input(q) => {
                self.query = q;
                self.search();
                Outcome::Nothing
            }
            Message::Open(t) => Outcome::Open(t),
            Message::Close => Outcome::Close,
        }
    }

    /// A key press, whether or not the box took it too.
    pub fn press(&mut self, key: &Press, mods: Modifiers) -> Outcome {
        match key {
            Press::Named(Named::Escape) => return Outcome::Close,
            Press::Character(c) if mods.command() && c.eq_ignore_ascii_case("k") => {
                return Outcome::Close;
            }
            Press::Named(Named::Enter) => {
                if let Some(h) = self.hits.get(self.picked) {
                    return Outcome::Open(h.target);
                }
            }
            Press::Named(Named::ArrowDown) if !self.hits.is_empty() => {
                self.picked = (self.picked + 1) % self.hits.len();
            }
            Press::Named(Named::ArrowUp) if !self.hits.is_empty() => {
                self.picked = self.picked.checked_sub(1).unwrap_or(self.hits.len() - 1);
            }
            _ => {}
        }
        Outcome::Nothing
    }

    /// Fills the results for the text in the box; without a text, the screens and
    /// the first actions.
    fn search(&mut self) {
        self.picked = 0;
        if self.query.trim().is_empty() {
            let of = |k| self.entries.iter().filter(move |e| e.target.kind() == k);
            self.hits = of(Kind::Screens)
                .chain(of(Kind::Actions).take(Kind::Actions.most()))
                .map(|e| e.hit(&e.note))
                .collect();
            return;
        }
        let query = Key::new(&self.query);
        let mut kinds: Vec<(i32, Vec<Hit>)> = Kind::ALL
            .into_iter()
            .filter_map(|k| {
                let mut found: Vec<(i32, bool, &Entry, &str)> = self
                    .entries
                    .iter()
                    .filter(|e| e.target.kind() == k)
                    .filter_map(|e| {
                        e.find(&query)
                            .map(|(score, own, note)| (score, own, e, note))
                    })
                    .collect();
                // Of equal matches, one in the name shown comes first, then the shorter name;
                // actions keep their order, the likeliest first.
                found.sort_by_key(|(score, own, e, _)| {
                    let len = if k == Kind::Actions { 0 } else { e.name.len() };
                    (Reverse(*score), !own, len)
                });
                let best = found.first()?.0;
                let hits = found.iter().take(k.most()).map(|(_, _, e, n)| e.hit(n));
                Some((best, hits.collect()))
            })
            .collect();
        // The kind of the best match comes first, so Enter opens that one.
        kinds.sort_by_key(|(best, _)| Reverse(*best));
        self.hits = kinds.into_iter().flat_map(|(_, hits)| hits).collect();
    }

    /// The box and its results over a dimmed page.
    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let input = text_input(
            "Go to a series, screen or setting, or do something",
            &self.query,
        )
        .id(BOX)
        .on_input(Message::Input)
        .size(theme::T_LG)
        .padding(theme::S3);
        let mut list = Column::new();
        let mut kind = None;
        for (i, h) in self.hits.iter().enumerate() {
            let k = h.target.kind();
            if kind != Some(k) {
                kind = Some(k);
                list = list.push(
                    container(
                        text(k.label())
                            .font(theme::DISPLAY)
                            .size(theme::T_SM)
                            .style(theme::muted_text),
                    )
                    .padding([theme::S1, theme::S2]),
                );
            }
            list = list.push(result(h, i == self.picked));
        }
        if self.hits.is_empty() {
            list = list.push(
                container(text("Nothing found.").style(theme::muted_text)).padding(theme::S2),
            );
        }
        let card = container(column![input, list].spacing(theme::S2))
            .padding(theme::S3)
            .max_width(WIDTH)
            .style(theme::card);
        opaque(
            mouse_area(
                container(opaque(card))
                    .padding([theme::S6 * 2.0, theme::S4])
                    .center_x(Length::Fill)
                    .height(Length::Fill)
                    .style(theme::dimmed),
            )
            .on_press(Message::Close),
        )
    }
}

impl Entry {
    fn hit(&self, note: &str) -> Hit {
        Hit {
            target: self.target,
            name: self.name.clone(),
            note: note.to_owned(),
        }
    }
}

/// One line: a long name or note is cut off, never wrapped.
fn result(h: &Hit, picked: bool) -> Element<'_, Message> {
    let mut line = row![
        container(text(h.name.as_str()).wrapping(Wrapping::None))
            .width(Length::FillPortion(3))
            .clip(true)
    ]
    .spacing(theme::S3)
    .align_y(iced::Alignment::Center);
    if !h.note.is_empty() {
        line = line.push(
            container(
                text(h.note.as_str())
                    .size(theme::T_SM)
                    .wrapping(Wrapping::None)
                    .style(theme::muted_text),
            )
            .width(Length::FillPortion(2))
            .clip(true),
        );
    }
    button(line)
        .width(Length::Fill)
        .padding([theme::S1, theme::S2])
        .style(theme::nav_row(picked))
        .on_press(Message::Open(h.target))
        .into()
}

/// Reads the stored series.
pub fn load(h: &Handle) -> Task<Message> {
    let h = h.clone();
    Task::perform(
        async move {
            let names = h
                .call(|st, _| views::series_names(st.conn()))
                .await
                .map_err(|Closed| "The service has stopped.".to_owned())?
                .map_err(|e| e.to_string())?;
            Ok(names.into_iter().map(Entry::series).collect())
        },
        Message::Loaded,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(id: i64, title: &str, others: &[&str], status: &str) -> Entry {
        Entry::series(SeriesNames {
            series_id: id,
            title: title.into(),
            others: others.iter().map(|t| (*t).to_owned()).collect(),
            list_status: status.into(),
        })
    }

    fn finder(query: &str) -> State {
        let play = Act::Play {
            series_id: 1,
            ep: 5,
        };
        let mut actions = vec![Entry::action(play, "Play episode 5", "Frieren", None)];
        actions.extend(everywhere(false));
        let mut s = State::new(actions);
        s.update(Message::Loaded(Ok(vec![
            series(
                1,
                "Sousou no Frieren",
                &["Frieren: Beyond Journey's End", "葬送のフリーレン"],
                "CURRENT",
            ),
            series(2, "Shingeki no Kyojin", &["Attack on Titan"], ""),
            series(3, "Oshi no Ko 2nd Season", &[], "PLANNING"),
        ])));
        s.update(Message::Input(query.into()));
        s
    }

    fn first(query: &str) -> Option<(Target, String)> {
        let s = finder(query);
        s.hits.first().map(|h| (h.target, h.note.clone()))
    }

    #[test]
    fn a_few_letters_find_each_kind() {
        let found = |t, note: &str| Some((t, note.to_owned()));
        assert_eq!(first("frie"), found(Target::Series(1), "Watching"));
        // Another title: it is said, since the name shown does not hold the letters.
        assert_eq!(first("titan"), found(Target::Series(2), "Attack on Titan"));
        assert_eq!(first("oshi s2"), found(Target::Series(3), "Planning"));
        assert_eq!(first("down"), found(Target::Screen(Nav::Downloads), ""));
        assert_eq!(
            first("seed rat"),
            found(Target::Setting("Seed ratio"), "Downloads")
        );
        assert_eq!(
            first("player path"),
            found(Target::Setting("Path"), "Player")
        );
        assert_eq!(first("zzzz"), None);

        let mut s = finder("");
        let both = [
            series(8, "Short", &["Front"], ""),
            series(9, "A longer name: Fresh", &[], ""),
        ];
        s.update(Message::Loaded(Ok(both.into())));
        s.update(Message::Input("fr".into()));
        let ids: Vec<_> = s.hits.iter().map(|h| h.target).take(3).collect();
        let want = [1, 9, 8].map(Target::Series);
        assert_eq!(ids, want, "the name shown wins a tie");
    }

    #[test]
    fn an_empty_box_offers_the_screens_and_the_first_actions() {
        let s = finder("  ");
        let targets: Vec<_> = s.hits.iter().map(|h| h.target).collect();
        assert_eq!(targets[..6], Nav::ALL.map(Target::Screen));
        let play = Act::Play {
            series_id: 1,
            ep: 5,
        };
        let acts = [play, Act::CheckNow, Act::PauseAll].map(Target::Action);
        assert_eq!(targets[6..], acts, "the page's own come first");
    }

    #[test]
    fn actions_are_found_but_never_beat_a_place_on_a_tie() {
        let act = |q| first(q).map(|h| h.0);
        let play = Act::Play {
            series_id: 1,
            ep: 5,
        };
        assert_eq!(act("play"), Some(Target::Action(play)), "not the player");
        assert_eq!(act("play e"), Some(Target::Action(play)));
        assert_eq!(act("player"), Some(Target::Setting("Player")));
        assert_eq!(act("check"), Some(Target::Action(Act::CheckNow)));
        assert_eq!(act("sync"), Some(Target::Action(Act::CheckNow)));
        assert_eq!(act("rescan"), Some(Target::Action(Act::Rescan)));
        assert_eq!(act("pause"), Some(Target::Action(Act::PauseAll)));
        assert_eq!(act("downloads"), Some(Target::Screen(Nav::Downloads)));
        let resume = everywhere(true).map(|e| e.target());
        assert!(resume.contains(&Target::Action(Act::ResumeAll)));
    }

    #[test]
    fn the_keys_move_open_and_close() {
        let none = Modifiers::empty();
        let named = Press::Named;
        let mut s = finder("");
        assert_eq!(s.press(&named(Named::ArrowUp), none), Outcome::Nothing);
        assert_eq!(
            s.press(&named(Named::Enter), none),
            Outcome::Open(Target::Action(Act::PauseAll)),
            "up from the first goes to the last"
        );
        s.press(&named(Named::ArrowDown), none);
        s.press(&named(Named::ArrowDown), none);
        assert_eq!(
            s.press(&named(Named::Enter), none),
            Outcome::Open(Target::Screen(Nav::List))
        );
        assert_eq!(s.press(&named(Named::Escape), none), Outcome::Close);
        let k = Press::Character("k".into());
        assert_eq!(s.press(&k, Modifiers::COMMAND), Outcome::Close);
        assert_eq!(s.press(&k, none), Outcome::Nothing);

        let mut s = finder("zzzz");
        for key in [Named::ArrowDown, Named::ArrowUp, Named::Enter] {
            assert_eq!(s.press(&named(key), none), Outcome::Nothing);
        }
    }
}
