//! The Seasons screen on fixed cards (docs/UI.md "Seasons"), without a service.

use iced_test::simulator;
use mimamori_core::season::Season;
use mimamori_desktop::screen::Action;
use mimamori_desktop::screen::seasons::{Card, Message, Request, State};

fn fall() -> Season {
    Season {
        name: "FALL".into(),
        year: 2026,
    }
}

fn card(id: i64, title: &str, status: &str) -> Card {
    Card {
        anilist_id: id,
        series_id: 0,
        title: title.into(),
        format: "TV".into(),
        episodes: 28,
        studio: "MADHOUSE".into(),
        status: status.into(),
        cover_url: String::new(),
    }
}

/// A state showing `cards` of fall 2026.
fn state(cards: Vec<Card>) -> State {
    let mut s = State::at(fall());
    let _ = s.update(Message::Loaded(fall(), Ok(cards)));
    s
}

fn click(s: &mut State, label: &str) -> Action<Request> {
    let mut ui = simulator(s.view());
    ui.click(label).expect("a widget with that label");
    let msgs: Vec<Message> = ui.into_messages().collect();
    let mut last = Action::None;
    for m in msgs {
        last = s.update(m);
    }
    last
}

#[test]
fn shows_label_and_list_state() {
    let s = state(vec![card(1, "Alpha", "CURRENT"), card(2, "Beta", "")]);
    let mut ui = simulator(s.view());
    assert!(ui.find("Fall 2026").is_ok());
    assert!(ui.find("On your list: Watching").is_ok());
    assert!(ui.find("Add to Planning").is_ok());
    assert!(ui.find("TV · 28 episodes · MADHOUSE").is_ok());
}

#[test]
fn add_to_planning_asks_with_the_anilist_id() {
    let mut s = state(vec![card(7, "Beta", "")]);
    assert_eq!(
        click(&mut s, "Add to Planning"),
        Action::Request(Request::AddToPlanning {
            anilist_id: 7,
            title: "Beta".into()
        })
    );
}

#[test]
fn replies_mark_their_own_card() {
    let mut s = state(vec![card(1, "Alpha", ""), card(2, "Beta", "")]);
    // Both adds in flight; A succeeds, B fails.
    let _ = s.update(Message::Added(1, Ok("Added Alpha to Planning.".into())));
    let _ = s.update(Message::Added(2, Err("boom".into())));
    let mut ui = simulator(s.view());
    assert!(ui.find("On your list: Planning").is_ok(), "Alpha is marked");
    assert!(ui.find("Add to Planning").is_ok(), "Beta is not marked");
}

#[test]
fn steps_between_seasons() {
    let mut s = state(vec![card(1, "Alpha", "")]);
    assert_eq!(
        click(&mut s, ">"),
        Action::Request(Request::Load(Season {
            name: "WINTER".into(),
            year: 2027
        }))
    );
    assert_eq!(click(&mut s, "<"), Action::Request(Request::Load(fall())));
}

#[test]
fn other_season_is_dropped() {
    let mut s = state(vec![card(1, "Alpha", "")]);
    let other = Season {
        name: "WINTER".into(),
        year: 2027,
    };
    let _ = s.update(Message::Loaded(other, Ok(vec![card(2, "Gamma", "")])));
    let mut ui = simulator(s.view());
    assert!(ui.find("Alpha").is_ok());
    assert!(ui.find("Gamma").is_err());
}

#[test]
fn empty_season() {
    let s = state(vec![]);
    let mut ui = simulator(s.view());
    assert!(ui.find("No series in this season yet.").is_ok());
}
