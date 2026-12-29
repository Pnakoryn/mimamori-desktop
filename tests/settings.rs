//! The Settings screen: the `AniList`, Library, Player and App groups and the actions they yield.

use mimamori_desktop::login;
use mimamori_desktop::screen::settings::{Data, Message, Request, State};
use mimamori_desktop::screen::{Action, Route};
use mimamori_service::app_settings::{AppSettings, SourceKind};
use mimamori_service::store::LibraryRoot;

fn app(notify: bool) -> AppSettings {
    AppSettings {
        player: None,
        sources: vec![SourceKind::Nyaa],
        resolution: "1080p".into(),
        notify,
        tray: true,
        setup_done: true,
        update_check: true,
    }
}

fn data(expires_in: Option<i64>) -> Data {
    Data {
        account: Some("max".into()),
        client_id: None,
        expires_in,
        roots: vec![
            LibraryRoot {
                id: 1,
                path: "/videos/Anime".into(),
            },
            LibraryRoot {
                id: 2,
                path: "/mnt/old".into(),
            },
        ],
        download_root: Some(1),
        app: app(true),
        found_player: None,
    }
}

fn state(d: Data) -> State {
    let mut s = State::default();
    s.update(Message::Loaded(Ok(d)));
    s
}

#[test]
fn login_expiry_lines() {
    let s = state(data(Some(3 * 86_400)));
    let mut ui = iced_test::simulator(s.view());
    assert!(ui.find("max").is_ok());
    assert!(ui.find("The login expires in 3 days.").is_ok());

    let s = state(data(Some(-5)));
    let mut ui = iced_test::simulator(s.view());
    assert!(ui.find("The login has expired.").is_ok());

    let s = state(data(None));
    let mut ui = iced_test::simulator(s.view());
    assert!(ui.find("max").is_ok());
    assert!(ui.find("The login has expired.").is_err());
    assert!(ui.find("The login expires in 3 days.").is_err());
}

/// Click `label`, feed the messages back, and return the last action.
fn press(s: &mut State, label: &str) -> Action<Request> {
    let mut ui = iced_test::simulator(s.view());
    ui.click(label).unwrap_or_else(|_| panic!("click {label}"));
    let msgs: Vec<_> = ui.into_messages().collect();
    msgs.into_iter().fold(Action::None, |_, m| s.update(m))
}

#[test]
fn log_out_stays_and_offers_the_login() {
    let mut s = state(data(None));
    assert_eq!(press(&mut s, "Log out"), Action::Request(Request::Logout));
    assert_eq!(
        s.update(Message::LoggedOut(Ok(()))),
        Action::Request(Request::Load)
    );
    let mut s = state(Data {
        account: None,
        client_id: Some(1234),
        ..data(None)
    });
    let mut ui = iced_test::simulator(s.view());
    assert!(ui.find("Not logged in").is_ok());
    assert!(ui.find("Log out").is_err());
    drop(ui);
    assert_eq!(
        press(&mut s, "Log in with AniList"),
        Action::Request(Request::Login(login::Request::LogIn(1234)))
    );
    // One login at a time; a failed one can be tried again.
    assert_eq!(press(&mut s, "Log in with AniList"), Action::None);
    assert_eq!(
        press(&mut s, "Cancel"),
        Action::Request(Request::Login(login::Request::Cancel))
    );
    assert_eq!(
        s.update(Message::LoggedIn(Err("timed out".into()))),
        Action::Say("timed out".into())
    );
    assert_eq!(
        press(&mut s, "Log in with AniList"),
        Action::Request(Request::Login(login::Request::LogIn(1234)))
    );
    assert_eq!(
        s.update(Message::LoggedIn(Ok("yui".into()))),
        Action::Request(Request::Load)
    );
}

#[test]
fn library_roots() {
    let mut s = state(data(None));
    let mut ui = iced_test::simulator(s.view());
    assert!(ui.find("/videos/Anime").is_ok());
    assert!(ui.find("Change…").is_ok());
    assert!(ui.find("/mnt/old").is_ok());
    assert!(ui.find("Add folder…").is_ok());
    ui.click("Remove").unwrap();
    let msgs: Vec<_> = ui.into_messages().collect();
    assert_eq!(msgs.len(), 1);
    let act = s.update(msgs.into_iter().next().unwrap());
    assert_eq!(act, Action::Request(Request::RemoveRoot(2)));

    // Only the extra folder has a Remove: with it gone, there is none.
    let mut d = data(None);
    d.roots.truncate(1);
    let s = state(d);
    let mut ui = iced_test::simulator(s.view());
    assert!(ui.find("Remove").is_err());
}

#[test]
fn notifications_toggle_saves() {
    let mut s = state(data(None));
    let mut ui = iced_test::simulator(s.view());
    ui.click("Notifications").unwrap();
    let msgs: Vec<_> = ui.into_messages().collect();
    assert_eq!(msgs.len(), 1);
    let act = s.update(msgs.into_iter().next().unwrap());
    assert_eq!(act, Action::Request(Request::SetNotify(false)));
}

#[test]
fn no_update_check() {
    let s = state(data(None));
    let mut ui = iced_test::simulator(s.view());
    assert!(ui.find("Check for updates").is_err());
    assert!(ui.find("Keep running in the tray").is_ok());
}

#[test]
fn enter_loads() {
    let mut s = State::default();
    assert_eq!(s.enter(&Route::Settings), Action::Request(Request::Load));
    assert_eq!(s.enter(&Route::List), Action::None);
}

#[test]
fn a_newer_version_links_to_its_page() {
    let mut s = state(data(None));
    assert!(
        iced_test::simulator(s.view())
            .find("Open the download page")
            .is_err()
    );
    s.newer = Some(mimamori_service::update::Newer {
        version: "9.0.0".into(),
        url: "https://example.org/r".into(),
        notes: "Fixes.".into(),
    });
    let mut ui = iced_test::Simulator::with_size(
        iced::Settings::default(),
        iced::Size::new(1024.0, 3000.0),
        s.view(),
    );
    assert!(ui.find("Version 9.0.0 is out.").is_ok());
    ui.click("Open the download page").unwrap();
    let msgs: Vec<_> = ui.into_messages().collect();
    assert_eq!(msgs, vec![Message::OpenUpdate]);
    assert_eq!(
        s.update(Message::OpenUpdate),
        Action::Request(Request::OpenUpdate("https://example.org/r".into()))
    );
}
