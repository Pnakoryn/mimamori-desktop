//! First-run setup: the three steps and the actions they yield.

use std::path::PathBuf;

use mimamori_desktop::login;
use mimamori_desktop::screen::setup::{Data, Message, Request, State};
use mimamori_desktop::screen::{Action, Route};
use mimamori_service::app::AppEvent;
use mimamori_service::app_settings::{PlayerKind, PlayerSetting};
use mimamori_service::orchestrator::Kind;

fn state() -> State {
    let mut st = State::default();
    st.update(Message::Loaded(Ok(Data {
        account: None,
        client_id: Some(1234),
        folder: Some(PathBuf::from("/home/yui/Videos/Anime")),
    })));
    st
}

/// Click `label`, feed the messages back, and return the last action.
fn click(st: &mut State, label: &str) -> Action<Request> {
    let mut ui = iced_test::simulator(st.view());
    ui.click(label).unwrap_or_else(|_| panic!("click {label}"));
    let msgs: Vec<_> = ui.into_messages().collect();
    let mut last = Action::None;
    for m in msgs {
        last = st.update(m);
    }
    last
}

fn shows(st: &State, text: &str) -> bool {
    iced_test::simulator(st.view()).find(text).is_ok()
}

#[test]
fn next_waits_for_the_login() {
    let mut st = state();
    assert!(shows(&st, "Log in with AniList"));
    assert!(shows(
        &st,
        "Log in with AniList. Your browser opens; come back here when it says you are logged in."
    ));
    assert!(matches!(click(&mut st, "Next"), Action::None));
    assert!(!shows(&st, "Library folder"));
    assert!(matches!(
        click(&mut st, "Log in with AniList"),
        Action::Request(Request::Login(login::Request::LogIn(1234)))
    ));
    st.update(Message::LoggedIn(Ok("yui".into())));
    assert!(shows(&st, "Logged in as yui."));
    click(&mut st, "Next");
    assert!(shows(&st, "Library folder"));
}

#[test]
fn the_login_needs_a_client_id_of_your_own() {
    let mut st = State::default();
    assert!(shows(&st, "http://127.0.0.1:47920/anilist"));
    assert!(matches!(
        click(&mut st, "Open AniList's developer page"),
        Action::Request(Request::Login(login::Request::OpenPage))
    ));
    assert!(matches!(
        click(&mut st, "Copy"),
        Action::Request(Request::Login(login::Request::CopyRedirect))
    ));
    let no_id = "Enter the ID of your AniList client: a number.";
    assert!(matches!(
        click(&mut st, "Log in with AniList"),
        Action::None
    ));
    assert!(shows(&st, no_id));
    st.update(Message::Login(login::Message::Input(" 77 ".into())));
    assert!(!shows(&st, no_id));
    // A stored ID that loads late does not replace what is typed.
    st.update(Message::Loaded(Ok(Data {
        account: None,
        client_id: Some(1234),
        folder: None,
    })));
    assert!(matches!(
        click(&mut st, "Log in with AniList"),
        Action::Request(Request::Login(login::Request::LogIn(77)))
    ));
    // A wrong ID leaves the browser on AniList's error page: Cancel ends the wait.
    assert!(matches!(
        click(&mut st, "Cancel"),
        Action::Request(Request::Login(login::Request::Cancel))
    ));
}

#[test]
fn setup_goes_on_without_an_account() {
    let mut st = state();
    click(&mut st, "Continue without an account");
    assert!(shows(&st, "Library folder"));
    // Back offers the login again; after it there is nothing to skip.
    click(&mut st, "Back");
    st.update(Message::LoggedIn(Ok("yui".into())));
    assert!(!shows(&st, "Continue without an account"));
}

#[test]
fn a_failed_login_shows_its_text_and_can_be_retried() {
    let mut st = state();
    click(&mut st, "Log in with AniList");
    st.update(Message::LoggedIn(Err("AniList login: timed out".into())));
    assert!(shows(&st, "AniList login: timed out"));
    assert!(matches!(
        click(&mut st, "Log in with AniList"),
        Action::Request(Request::Login(login::Request::LogIn(1234)))
    ));
}

fn at_library() -> State {
    let mut st = state();
    st.update(Message::LoggedIn(Ok("yui".into())));
    click(&mut st, "Next");
    st
}

#[test]
fn library_step_saves_the_folder_and_shows_the_scan() {
    let mut st = at_library();
    assert!(shows(&st, "/home/yui/Videos/Anime"));
    assert!(shows(&st, "Change…"));
    assert!(matches!(
        click(&mut st, "Change…"),
        Action::Request(Request::PickFolder)
    ));
    st.update(Message::Picked(Some(PathBuf::from("/media/anime"))));
    assert!(shows(&st, "/media/anime"));
    st.update(Message::Picked(Some(PathBuf::from(
        "/home/yui/Videos/Anime",
    ))));
    let Action::Request(Request::SetLibrary(p, None)) = click(&mut st, "Next") else {
        panic!("no SetLibrary");
    };
    assert_eq!(p, PathBuf::from("/home/yui/Videos/Anime"));
    assert!(shows(&st, "Scanning…"));
    let a = st.event(&AppEvent::RunFinished {
        kind: Kind::Scan,
        error: None,
    });
    assert!(matches!(a, Action::Request(Request::CountSeries)));
    st.update(Message::Counted(Ok(3)));
    assert!(shows(&st, "Found 3 series in the folder."));
}

#[test]
fn a_failed_scan_shows_the_error() {
    let mut st = at_library();
    click(&mut st, "Next");
    st.event(&AppEvent::RunFinished {
        kind: Kind::Scan,
        error: Some("unreadable".into()),
    });
    assert!(shows(&st, "The scan failed: unreadable"));
    assert!(shows(&st, "Start"));
}

#[test]
fn start_needs_a_player_and_opens_up_next() {
    let mut st = at_library();
    click(&mut st, "Next");
    assert!(shows(
        &st,
        "New episodes wait for your OK on Up next. You can switch to automatic downloads in Settings."
    ));
    // None found: Start does nothing until one is chosen.
    st.update(Message::Players(vec![
        (PlayerKind::Mpv, None),
        (PlayerKind::Mpc, None),
    ]));
    assert!(matches!(click(&mut st, "Start"), Action::None));
    st.update(Message::PickKind("mpv"));
    st.update(Message::Players(vec![
        (PlayerKind::Mpv, Some(PathBuf::from("/usr/bin/mpv"))),
        (PlayerKind::Mpc, None),
    ]));
    assert!(shows(&st, "Found mpv at /usr/bin/mpv"));
    let Action::Request(Request::Finish(p)) = click(&mut st, "Start") else {
        panic!("no Finish");
    };
    assert_eq!(
        p,
        PlayerSetting {
            kind: PlayerKind::Mpv,
            path: "/usr/bin/mpv".into(),
            args: String::new(),
        }
    );
    assert!(matches!(
        st.update(Message::Finished(Ok(()))),
        Action::Go(Route::UpNext)
    ));
}

#[test]
fn back_returns_to_the_previous_step() {
    let mut st = at_library();
    click(&mut st, "Back");
    assert!(shows(&st, "Logged in as yui."));
}

#[test]
fn another_player_does_not_keep_the_first_ones_path() {
    let mut st = at_library();
    click(&mut st, "Next");
    st.update(Message::Players(vec![
        (PlayerKind::Mpv, Some(PathBuf::from("/usr/bin/mpv"))),
        (
            PlayerKind::Mpc,
            Some(PathBuf::from("/opt/mpc/mpc-hc64.exe")),
        ),
    ]));
    st.update(Message::PickKind("mpv"));
    st.update(Message::PickKind("MPC-HC/BE"));
    let Action::Request(Request::Finish(p)) = click(&mut st, "Start") else {
        panic!("no Finish");
    };
    assert_eq!(p.kind, PlayerKind::Mpc);
    assert_eq!(p.path, "/opt/mpc/mpc-hc64.exe");
}

#[test]
fn another_folder_replaces_the_one_this_setup_added() {
    let mut st = at_library();
    click(&mut st, "Next");
    st.update(Message::Saved(Ok(Some(4))));
    click(&mut st, "Back");
    st.update(Message::Picked(Some(PathBuf::from("/videos"))));
    assert_eq!(
        click(&mut st, "Next"),
        Action::Request(Request::SetLibrary(PathBuf::from("/videos"), Some(4)))
    );
}

#[test]
fn back_waits_for_the_folder_being_saved() {
    let mut st = at_library();
    click(&mut st, "Next");
    // Going back now would send the next folder without the one it replaces.
    click(&mut st, "Back");
    assert!(shows(&st, "Scanning…"));
    st.update(Message::Saved(Err("no space".into())));
    click(&mut st, "Back");
    assert!(shows(&st, "Library folder"));
}

#[test]
fn a_short_window_scrolls_to_the_last_button() {
    let st = state();
    let mut ui = iced_test::Simulator::with_size(
        iced::Settings::default(),
        iced::Size::new(1280.0, 430.0),
        st.view(),
    );
    ui.point_at(iced::Point::new(640.0, 200.0));
    ui.simulate([iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
        delta: iced::mouse::ScrollDelta::Pixels { x: 0.0, y: -2000.0 },
    })]);
    ui.click("Continue without an account").expect("in sight");
    let msgs: Vec<_> = ui.into_messages().collect();
    assert_eq!(msgs, [Message::Skip]);
}
