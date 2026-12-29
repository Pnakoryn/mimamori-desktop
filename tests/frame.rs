//! The desktop frame (step 10): Graphite tokens, the sidebar, the keyboard table and the back
//! history. Token values: mimamori `internal/web/ui/static/app.css` `:root` (docs/UI.md, "Look");
//! labels and keys: docs/UI.md, "Frame" and "Keyboard".

use iced::Color;
use iced::keyboard::{Key, Modifiers, key::Named};
use iced::widget::text;
use mimamori_desktop::frame::{self, Sidebar};
use mimamori_desktop::keys::{Shortcut, shortcut};
use mimamori_desktop::screen::{History, Nav, Route};
use mimamori_desktop::theme;

#[derive(Debug, Clone, PartialEq)]
enum Msg {
    Nav(Nav),
}

fn ch(c: &str) -> Key {
    Key::Character(c.into())
}

#[test]
fn tokens_are_graphite() {
    assert_eq!(theme::BG, Color::from_rgb8(0x0f, 0x0e, 0x0d));
    assert_eq!(theme::SURFACE, Color::from_rgb8(0x18, 0x16, 0x14));
    assert_eq!(theme::ACCENT, Color::from_rgb8(0xff, 0x7a, 0x1a));
    assert_eq!(theme::TEXT, Color::from_rgb8(0xec, 0xe8, 0xe3));
    assert_eq!(theme::theme().palette().background, theme::BG);
    assert_eq!(theme::theme().palette().primary, theme::ACCENT);
}

#[test]
fn speeds() {
    assert_eq!(frame::speed(0), "0 B/s");
    assert_eq!(frame::speed(925_000), "925 KB/s");
    assert_eq!(frame::speed(10_900_000), "10.9 MB/s");
    assert_eq!(
        frame::speeds_line(10_900_000, 925_000),
        "down 10.9 MB/s  up 925 KB/s"
    );
}

#[test]
fn sizes() {
    assert_eq!(frame::size(1_400_000_000), "1.4 GB");
    assert_eq!(frame::size(350_000_000), "350 MB");
    assert_eq!(frame::size(12_000), "12 KB");
    assert_eq!(frame::size(512), "512 B");
}

#[test]
fn sync_line() {
    let now = 1_000_000;
    assert_eq!(
        frame::sync_line(Some(now - 120), now, false, 0),
        "AniList: synced 2 min ago"
    );
    assert_eq!(
        frame::sync_line(Some(now - 10), now, false, 0),
        "AniList: synced just now"
    );
    assert_eq!(
        frame::sync_line(Some(now - 7200), now, false, 0),
        "AniList: synced 2 h ago"
    );
    assert_eq!(
        frame::sync_line(Some(now - 172_800), now, false, 0),
        "AniList: synced 2 d ago"
    );
    assert_eq!(
        frame::sync_line(None, now, false, 0),
        "AniList: not synced yet"
    );
    assert_eq!(
        frame::sync_line(Some(now), now, true, 0),
        "AniList: not reachable"
    );
    assert_eq!(
        frame::sync_line(Some(now), now, true, 1),
        "AniList: 1 edit waiting"
    );
    assert_eq!(
        frame::sync_line(None, now, false, 3),
        "AniList: 3 edits waiting"
    );
}

#[test]
fn command_digits_go_to_the_six_screens() {
    let want = [
        Nav::UpNext,
        Nav::List,
        Nav::Seasons,
        Nav::Search,
        Nav::Downloads,
        Nav::Settings,
    ];
    for (i, n) in want.into_iter().enumerate() {
        let k = ch(&(i + 1).to_string());
        assert_eq!(
            shortcut(&k, Modifiers::COMMAND, &Route::Series(7)),
            Some(Shortcut::Go(n))
        );
        assert_eq!(
            shortcut(&k, Modifiers::empty(), &Route::UpNext),
            None,
            "a typed digit"
        );
    }
    assert_eq!(shortcut(&ch("7"), Modifiers::COMMAND, &Route::UpNext), None);
    assert_eq!(
        shortcut(&ch("f"), Modifiers::COMMAND, &Route::List),
        Some(Shortcut::FocusSearch)
    );
    assert_eq!(
        shortcut(&ch("k"), Modifiers::COMMAND, &Route::List),
        Some(Shortcut::Finder)
    );
    assert_eq!(shortcut(&ch("k"), Modifiers::COMMAND, &Route::Setup), None);
}

#[test]
fn screen_keys_only_where_the_table_says() {
    let enter = Key::Named(Named::Enter);
    let esc = Key::Named(Named::Escape);
    let none = Modifiers::empty();
    assert_eq!(
        shortcut(&enter, none, &Route::UpNext),
        Some(Shortcut::Enter)
    );
    assert_eq!(
        shortcut(&enter, none, &Route::Series(1)),
        Some(Shortcut::Enter)
    );
    assert_eq!(shortcut(&enter, none, &Route::List), None);
    assert_eq!(
        shortcut(&ch("+"), none, &Route::Series(1)),
        Some(Shortcut::Plus)
    );
    assert_eq!(
        shortcut(&ch("-"), none, &Route::Series(1)),
        Some(Shortcut::Minus)
    );
    assert_eq!(shortcut(&ch("+"), none, &Route::List), None);
    assert_eq!(
        shortcut(&esc, none, &Route::Series(1)),
        Some(Shortcut::Back)
    );
    assert_eq!(shortcut(&esc, none, &Route::UpNext), None);
}

#[test]
fn setup_has_no_shortcuts() {
    assert_eq!(shortcut(&ch("1"), Modifiers::COMMAND, &Route::Setup), None);
    assert_eq!(
        shortcut(&Key::Named(Named::Enter), Modifiers::empty(), &Route::Setup),
        None
    );
}

#[test]
fn history_goes_back_where_the_user_came_from() {
    let mut h = History::new(Route::UpNext);
    h.top(Nav::List);
    h.go(Route::Series(5));
    assert_eq!(h.section(), Some(Nav::List));
    h.go(Route::Releases {
        series_id: 5,
        ep: 3,
    });
    h.back();
    assert_eq!(h.current(), &Route::Series(5));
    h.back();
    assert_eq!(h.current(), &Route::List);
    h.back();
    assert_eq!(
        h.current(),
        &Route::UpNext,
        "an empty history goes to Up next"
    );
    h.go(Route::Series(9));
    h.top(Nav::Downloads);
    h.back();
    assert_eq!(
        h.current(),
        &Route::UpNext,
        "a sidebar move clears the history"
    );
    let mut first = History::new(Route::Setup);
    assert_eq!(first.section(), None, "first-run setup has no sidebar");
    first.go(Route::UpNext);
    first.back();
    assert_eq!(
        first.current(),
        &Route::UpNext,
        "setup is never gone back to"
    );
}

#[test]
fn sidebar_shows_labels_counts_and_footer() {
    let side = Sidebar {
        current: Some(Nav::UpNext),
        up_next: 6,
        downloads: 0,
        down_bps: 10_900_000,
        up_bps: 925_000,
        sync: "AniList: synced 2 min ago".into(),
        update: String::new(),
    };
    let mut ui = iced_test::simulator(frame::view(
        &side,
        Msg::Nav,
        text("content").into(),
        "Opened Frieren episode 7 in mpv",
    ));
    for label in [
        "mimamori",
        "Up next",
        "Anime list",
        "Seasons",
        "Search",
        "Downloads",
        "Settings",
    ] {
        assert!(ui.find(label).is_ok(), "{label}");
    }
    assert!(ui.find("6").is_ok());
    assert!(ui.find("0").is_err(), "a zero count is not shown");
    assert!(ui.find("down 10.9 MB/s  up 925 KB/s").is_ok());
    assert!(ui.find("AniList: synced 2 min ago").is_ok());
    assert!(ui.find("Opened Frieren episode 7 in mpv").is_ok());
    assert!(ui.click("Seasons").is_ok());
    assert_eq!(
        ui.into_messages().collect::<Vec<_>>(),
        vec![Msg::Nav(Nav::Seasons)]
    );
}
