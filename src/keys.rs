//! The keyboard table (docs/UI.md "Keyboard").

use iced::keyboard::{Key, Modifiers, key::Named};

use crate::screen::{Nav, Route};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Go(Nav),
    FocusSearch,
    Finder,
    Enter,
    Plus,
    Minus,
    Back,
}

/// Whether holding `key` down counts once: a held Ctrl+K would open and close the finder in turn,
/// and a held Enter would press on in the page it opened.
#[must_use]
pub fn once(key: &Key) -> bool {
    match key {
        Key::Named(Named::Enter | Named::Escape) => true,
        Key::Character(c) => c.eq_ignore_ascii_case("k"),
        _ => false,
    }
}

/// The shortcut a key press means on `route`, if any.
///
/// The app feeds this from `keyboard::listen`, which sees only events no widget captured, so a
/// key typed into a text box never triggers a shortcut. Every `text_input` a screen adds must
/// therefore set `on_submit`, so Enter is captured too.
#[must_use]
pub fn shortcut(key: &Key, mods: Modifiers, route: &Route) -> Option<Shortcut> {
    if *route == Route::Setup || mods.alt() {
        return None;
    }
    let series = matches!(route, Route::Series(_));
    if mods.command() {
        let Key::Character(c) = key else {
            return None;
        };
        return match c.as_str() {
            "1" => Some(Shortcut::Go(Nav::UpNext)),
            "2" => Some(Shortcut::Go(Nav::List)),
            "3" => Some(Shortcut::Go(Nav::Seasons)),
            "4" => Some(Shortcut::Go(Nav::Search)),
            "5" => Some(Shortcut::Go(Nav::Downloads)),
            "6" => Some(Shortcut::Go(Nav::Settings)),
            "f" | "F" => Some(Shortcut::FocusSearch),
            "k" | "K" => Some(Shortcut::Finder),
            _ => None,
        };
    }
    match key {
        Key::Named(Named::Enter) if series || *route == Route::UpNext => Some(Shortcut::Enter),
        Key::Named(Named::Escape) if series || matches!(route, Route::Releases { .. }) => {
            Some(Shortcut::Back)
        }
        Key::Character(c) if series && c.as_str() == "+" => Some(Shortcut::Plus),
        Key::Character(c) if series && c.as_str() == "-" => Some(Shortcut::Minus),
        _ => None,
    }
}
