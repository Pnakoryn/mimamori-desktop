//! The Up next screen: cards, asks and the actions they yield.

use mimamori_desktop::frame;
use mimamori_desktop::keys::Shortcut;
use mimamori_desktop::screen::up_next::{Data, Message, Request, State};
use mimamori_desktop::screen::{Action, Route};
use mimamori_service::app::AppEvent;
use mimamori_service::orchestrator::Kind;
use mimamori_service::views::{AskItem, UpNextItem};

fn item(id: i64, title: &str, ep: u32, on_disk: u32) -> UpNextItem {
    UpNextItem {
        series_id: id,
        title: title.into(),
        cover: None,
        next_ep: ep,
        on_disk,
    }
}

fn ask(id: i64, series: i64, title: &str) -> AskItem {
    AskItem {
        approval_id: id,
        series_id: series,
        series_title: title.into(),
        ep_from: Some(9),
        ep_to: Some(9),
        release_title: "[SubsPlease] Frieren - 09".into(),
        why: vec!["1080p".into(), "SubsPlease".into()],
        size: 1_400_000_000,
        cover: None,
    }
}

fn state(d: Data) -> State {
    let mut st = State::default();
    st.update(Message::Loaded(Ok(d)));
    st
}

fn data(ready: Vec<UpNextItem>, asks: Vec<AskItem>, ask_mode: bool) -> Data {
    Data {
        ready,
        asks,
        ask_mode,
    }
}

fn click(st: &mut State, label: &str) -> Action<Request> {
    let mut ui = iced_test::simulator(st.view());
    ui.click(label).expect("button");
    let msgs: Vec<Message> = ui.into_messages().collect();
    assert_eq!(msgs.len(), 1);
    st.update(msgs.into_iter().next().unwrap())
}

#[test]
fn ready_cards() {
    let mut st = state(data(
        vec![item(1, "Alpha Show", 7, 2), item(2, "Beta Show", 11, 1)],
        vec![],
        true,
    ));
    {
        let mut ui = iced_test::simulator(st.view());
        for t in [
            "Up next",
            "Ready to watch",
            "Alpha Show",
            "Episode 7  (2 on disk)",
            "Beta Show",
            "Episode 11",
        ] {
            assert!(ui.find(t).is_ok(), "{t}");
        }
    }
    assert_eq!(
        click(&mut st, "Play"),
        Action::Request(Request::Play {
            series_id: 1,
            ep: 7,
            title: "Alpha Show".into()
        })
    );
}

#[test]
fn asks_and_buttons() {
    let mut st = state(data(vec![], vec![ask(5, 3, "Gamma Show")], true));
    {
        let mut ui = iced_test::simulator(st.view());
        for t in [
            "New releases waiting for your OK",
            "Gamma Show  -  episode 9",
            "[SubsPlease] Frieren - 09",
            "Why this one: 1080p, SubsPlease",
            &frame::size(1_400_000_000),
        ] {
            assert!(ui.find(t).is_ok(), "{t}");
        }
    }
    assert_eq!(
        click(&mut st, "Download"),
        Action::Request(Request::Approve {
            id: 5,
            title: "[SubsPlease] Frieren - 09".into()
        })
    );
    assert_eq!(
        click(&mut st, "Not this one"),
        Action::Request(Request::NotThisOne { id: 5 })
    );
    assert_eq!(
        click(&mut st, "Other releases"),
        Action::Go(Route::Releases {
            series_id: 3,
            ep: 9
        })
    );
}

#[test]
fn auto_mode_hides_asks() {
    let st = state(data(
        vec![item(1, "Alpha Show", 7, 1)],
        vec![ask(5, 3, "Gamma Show")],
        false,
    ));
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.find("New releases waiting for your OK").is_err());
}

#[test]
fn nothing_to_watch() {
    let st = state(data(vec![], vec![ask(5, 3, "Gamma Show")], false));
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.find("Nothing to watch yet.").is_ok());
}

#[test]
fn enter_plays_first_ready() {
    let mut st = state(data(
        vec![item(1, "Alpha Show", 7, 1), item(2, "Beta Show", 3, 1)],
        vec![],
        true,
    ));
    assert_eq!(
        st.shortcut(Shortcut::Enter),
        Action::Request(Request::Play {
            series_id: 1,
            ep: 7,
            title: "Alpha Show".into()
        })
    );
    let mut empty = state(data(vec![], vec![], true));
    assert_eq!(empty.shortcut(Shortcut::Enter), Action::None);
}

#[test]
fn run_finished_reloads() {
    let mut st = State::default();
    let a = st.event(&AppEvent::RunFinished {
        kind: Kind::Sync,
        error: None,
    });
    assert_eq!(a, Action::Request(Request::Load));
}
