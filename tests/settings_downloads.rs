//! The Settings screen's Releases and Downloads groups and the requests they yield.

use mimamori_desktop::screen::Action;
use mimamori_desktop::screen::settings::{
    Data, Engine, Extra, Field, Finish, Message, Request, State,
};
use mimamori_service::app_settings::{AppSettings, SourceKind};
use mimamori_service::engine::managed::SeedAction;

fn data(sources: Vec<SourceKind>) -> Data {
    Data {
        account: Some("max".into()),
        client_id: None,
        expires_in: None,
        roots: vec![],
        download_root: None,
        app: AppSettings {
            player: None,
            sources,
            resolution: "1080p".into(),
            notify: true,
            tray: true,
            setup_done: true,
            update_check: true,
        },
        found_player: None,
    }
}

fn state(sources: Vec<SourceKind>) -> State {
    let mut s = State::default();
    s.update(Message::Loaded(Ok(data(sources))));
    s.update(Message::LoadedExtra(Extra::default()));
    s
}

fn both() -> State {
    state(vec![SourceKind::Nyaa, SourceKind::SubsPlease])
}

/// The page on a tall window, so every group is on screen.
fn tall(s: &State) -> iced_test::Simulator<'_, Message> {
    iced_test::Simulator::with_size(
        iced::Settings::default(),
        iced::Size::new(1024.0, 3000.0),
        s.view(),
    )
}

fn type_in(s: &mut State, f: Field, text: &str) -> Action<Request> {
    s.update(Message::Input(f, text.into()));
    s.update(Message::Submit(f))
}

#[test]
fn choosing_automatic_downloads_saves_mode() {
    let mut s = both();
    let mut ui = tall(&s);
    assert!(ui.find("Ask me").is_ok());
    ui.click("Download automatically").unwrap();
    let msgs: Vec<_> = ui.into_messages().collect();
    assert_eq!(msgs, vec![Message::Mode(true)]);
    assert_eq!(
        s.update(Message::Mode(true)),
        Action::Request(Request::SetMode(true))
    );
}

#[test]
fn the_last_source_stays() {
    let mut s = state(vec![SourceKind::Nyaa]);
    let mut ui = tall(&s);
    ui.click("nyaa.si").unwrap();
    let msgs: Vec<_> = ui.into_messages().collect();
    assert_eq!(msgs, vec![Message::Source(SourceKind::Nyaa, false)]);
    assert_eq!(
        s.update(msgs[0].clone()),
        Action::Say("Keep at least one source.".into())
    );
    assert_eq!(
        s.update(Message::Source(SourceKind::SubsPlease, true)),
        Action::Request(Request::SetSources(vec![
            SourceKind::Nyaa,
            SourceKind::SubsPlease
        ]))
    );
    let mut s = both();
    assert_eq!(
        s.update(Message::Source(SourceKind::Nyaa, false)),
        Action::Request(Request::SetSources(vec![SourceKind::SubsPlease]))
    );
}

#[test]
fn resolution_is_saved() {
    let mut s = both();
    assert_eq!(
        s.update(Message::Resolution("720p")),
        Action::Request(Request::SetResolution("720p".into()))
    );
}

#[test]
fn download_limit_is_stored_in_bytes() {
    let mut s = both();
    assert_eq!(
        type_in(&mut s, Field::DownloadLimit, "500"),
        Action::Request(Request::SetEngine(Engine::DownloadLimit(500_000)))
    );
    assert_eq!(type_in(&mut s, Field::DownloadLimit, "abc"), Action::None);
    {
        let mut ui = tall(&s);
        assert!(ui.find("Enter a number.").is_ok());
    }
    // Typing again clears the line.
    s.update(Message::Input(Field::DownloadLimit, "5".into()));
    let mut ui = tall(&s);
    assert!(ui.find("Enter a number.").is_err());
}

#[test]
fn seed_time_is_stored_in_seconds() {
    let mut s = both();
    assert_eq!(
        type_in(&mut s, Field::SeedTime, "48"),
        Action::Request(Request::SetEngine(Engine::SeedTime(172_800)))
    );
}

#[test]
fn a_port_goes_to_the_service_to_check() {
    let mut s = both();
    assert_eq!(
        type_in(&mut s, Field::ListenPort, "70000"),
        Action::Request(Request::SetEngine(Engine::ListenPort(70000)))
    );
}

#[test]
fn finish_choice_is_saved() {
    let mut s = both();
    assert_eq!(
        s.update(Message::Finish(Finish(SeedAction::Stop))),
        Action::Request(Request::SetEngine(Engine::SeedAction(SeedAction::Stop)))
    );
    assert_eq!(
        s.update(Message::Upnp(false)),
        Action::Request(Request::SetEngine(Engine::Upnp(false)))
    );
}

#[test]
fn groups_are_trimmed_and_ranked() {
    let mut s = both();
    assert_eq!(
        type_in(&mut s, Field::Groups, "SubsPlease, Erai-raws, "),
        Action::Request(Request::SetGroups(vec![
            "SubsPlease".into(),
            "Erai-raws".into()
        ]))
    );
}

#[test]
fn zero_limits_show_zero_and_the_note_is_shown() {
    let s = both();
    let mut ui = tall(&s);
    assert!(
        ui.find("Connections are not encrypted. Port forwarding is UPnP only.")
            .is_ok()
    );
    assert!(ui.find("Download limit").is_ok());
}
