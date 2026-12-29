//! The Search screen (step 10): requests, stale results and rows.

use iced_test::{selector, simulator};
use mimamori_desktop::screen::search::{self, Hit, Message, Request, State};
use mimamori_desktop::screen::{Action, Route};

fn hit(id: i64, title: &str, status: &str) -> Hit {
    Hit {
        anilist_id: id,
        title: title.into(),
        format: "TV".into(),
        episodes: 28,
        year: 2023,
        studio: "MADHOUSE".into(),
        status: status.into(),
        cover_url: String::new(),
    }
}

fn state(query: &str, hits: Vec<Hit>) -> State {
    let mut s = State::default();
    s.update(Message::Query(query.into()));
    s.update(Message::Searched(query.into(), Ok(hits)));
    s
}

#[test]
fn submit_searches_and_empty_does_nothing() {
    let mut s = State::default();
    assert_eq!(s.update(Message::Submit), Action::None);
    s.update(Message::Query("  ".into()));
    assert_eq!(s.update(Message::Submit), Action::None);
    s.update(Message::Query("frieren".into()));
    assert_eq!(
        s.update(Message::Submit),
        Action::Request(Request::Search("frieren".into()))
    );
}

#[test]
fn box_has_its_id() {
    assert_eq!(search::BOX, "search-box");
    let s = State::default();
    let mut ui = simulator(s.view());
    assert!(ui.find(selector::id(search::BOX)).is_ok());
}

#[test]
fn list_status_or_add_button() {
    let s = state(
        "frieren",
        vec![hit(1, "Listed show", "PLANNING"), hit(2, "New show", "")],
    );
    let mut ui = simulator(s.view());
    assert!(ui.find("On your list: Planning").is_ok());
    assert!(ui.find("Add to Planning").is_ok());
    ui.click("Add to Planning").unwrap();
    let msgs: Vec<Message> = ui.into_messages().collect();
    let mut s = s;
    let mut act = Action::None;
    for m in msgs {
        act = s.update(m);
    }
    assert_eq!(
        act,
        Action::Request(Request::AddToPlanning {
            anilist_id: 2,
            title: "New show".into()
        })
    );
}

#[test]
fn facts_line() {
    let s = state("x", vec![hit(1, "One", "")]);
    let mut ui = simulator(s.view());
    assert!(ui.find("TV · 28 episodes · 2023 · MADHOUSE").is_ok());
}

#[test]
fn stale_result_is_dropped() {
    let mut s = state("frieren", vec![hit(1, "One", "")]);
    s.update(Message::Searched(
        "frie".into(),
        Ok(vec![hit(2, "Two", "")]),
    ));
    let mut ui = simulator(s.view());
    assert!(ui.find("One").is_ok());
    assert!(ui.find("Two").is_err());
}

#[test]
fn nothing_found() {
    let s = state("x", vec![]);
    let mut ui = simulator(s.view());
    assert!(ui.find("Nothing found.").is_ok());
}

#[test]
fn added_marks_the_row() {
    let mut s = state("x", vec![hit(2, "New show", "")]);
    let a = s.update(Message::Added {
        anilist_id: 2,
        title: "New show".into(),
        result: Ok(()),
    });
    assert_eq!(a, Action::Say("Added New show to Planning.".into()));
    let mut ui = simulator(s.view());
    assert!(ui.find("On your list: Planning").is_ok());
}

#[test]
fn logged_out_a_hit_leads_to_its_torrents() {
    let mut s = state("x", vec![hit(1, "One", "")]);
    s.logged_out = true;
    let mut ui = simulator(s.view());
    assert!(ui.find("Add to Planning").is_err());
    ui.click("Find torrents").unwrap();
    let msgs: Vec<Message> = ui.into_messages().collect();
    assert_eq!(msgs, vec![Message::Torrents("One".into())]);
    assert_eq!(
        s.update(Message::Torrents("One".into())),
        Action::Go(Route::Torrents("One".into()))
    );
}
