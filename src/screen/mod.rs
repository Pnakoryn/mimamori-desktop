//! Screens, routes, the back history and what a screen asks the app to do.

pub mod downloads;
pub mod list;
pub mod releases;
pub mod search;
pub mod seasons;
pub mod series;
pub mod settings;
pub mod setup;
pub mod torrents;
pub mod up_next;

use iced::Element;
use iced::widget::{Row, column, row};
use mimamori_service::listsync::queue::{Dropped, Flushed};

use crate::theme;

pub(crate) const OFFLINE: &str = "Saved; it goes to AniList when it is reachable.";
pub(crate) const LOGGED_OUT: &str = "Saved here; it goes to AniList after you log in.";
const NEWER: &str = "AniList has a newer change for this entry; the list shows it.";
const REMOVED: &str = "The entry was removed on AniList.";

/// The message bar's text after a flush: empty when `AniList` took the edit of `series_id`. A
/// flush also sends edits that waited; what became of those is not said here.
fn saved_text(f: &Flushed, series_id: i64) -> String {
    let notice = f.notices.iter().find(|n| n.series_id == series_id);
    match notice.map(|n| &n.reason) {
        Some(Dropped::Newer { .. }) => NEWER.to_string(),
        Some(Dropped::Removed) => REMOVED.to_string(),
        Some(Dropped::Refused(t)) => format!("AniList refused the edit: {t}"),
        None if f.kept > 0 => OFFLINE.to_string(),
        None => String::new(),
    }
}

/// Below this page width a screen puts things under each other instead of side by side: half of
/// a tiled 1280 px screen leaves the page about 380 px.
const NARROW: f32 = 700.0;

fn narrow(page: iced::Size) -> bool {
    page.width < NARROW
}

/// `what` with its buttons next to it, or below it in a narrow window.
fn pair<'a, M: 'a>(
    what: impl Into<Element<'a, M>>,
    buttons: Row<'a, M>,
    narrow: bool,
) -> Element<'a, M> {
    if narrow {
        column![what.into(), buttons.wrap().vertical_spacing(theme::S2)]
            .spacing(theme::S2)
            .into()
    } else {
        row![what.into(), buttons]
            .spacing(theme::S3)
            .align_y(iced::Alignment::Center)
            .into()
    }
}

/// A sidebar row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    UpNext,
    List,
    Seasons,
    Search,
    Downloads,
    Settings,
}

impl Nav {
    pub const ALL: [Nav; 6] = [
        Nav::UpNext,
        Nav::List,
        Nav::Seasons,
        Nav::Search,
        Nav::Downloads,
        Nav::Settings,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Nav::UpNext => "Up next",
            Nav::List => "Anime list",
            Nav::Seasons => "Seasons",
            Nav::Search => "Search",
            Nav::Downloads => "Downloads",
            Nav::Settings => "Settings",
        }
    }

    #[must_use]
    pub fn route(self) -> Route {
        match self {
            Nav::UpNext => Route::UpNext,
            Nav::List => Route::List,
            Nav::Seasons => Route::Seasons,
            Nav::Search => Route::Search,
            Nav::Downloads => Route::Downloads,
            Nav::Settings => Route::Settings,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    UpNext,
    List,
    Seasons,
    Search,
    /// The Torrents tab of Search; a query that is not empty is searched.
    Torrents(String),
    Downloads,
    Settings,
    Series(i64),
    Releases {
        series_id: i64,
        ep: u32,
    },
    Setup,
}

impl Route {
    /// The sidebar row of a top-level route.
    #[must_use]
    pub fn nav(&self) -> Option<Nav> {
        match self {
            Route::UpNext => Some(Nav::UpNext),
            Route::List => Some(Nav::List),
            Route::Seasons => Some(Nav::Seasons),
            Route::Search | Route::Torrents(_) => Some(Nav::Search),
            Route::Downloads => Some(Nav::Downloads),
            Route::Settings => Some(Nav::Settings),
            Route::Series(_) | Route::Releases { .. } | Route::Setup => None,
        }
    }
}

/// What a screen's `update` asks the app to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action<R> {
    None,
    Go(Route),
    Back,
    /// Set the message bar.
    Say(String),
    /// Ask the service (handled from u2 on).
    Request(R),
}

/// The words for `AniList`'s list statuses.
#[must_use]
pub fn status_label(status: &str) -> &'static str {
    match status {
        "CURRENT" => "Watching",
        "PLANNING" => "Planning",
        "COMPLETED" => "Completed",
        "PAUSED" => "Paused",
        "DROPPED" => "Dropped",
        "REPEATING" => "Rewatching",
        _ => "",
    }
}

/// The routes visited, for Back.
#[derive(Debug, Clone)]
pub struct History {
    current: Route,
    stack: Vec<Route>,
    section: Option<Nav>,
}

impl History {
    #[must_use]
    pub fn new(start: Route) -> Self {
        let section = start.nav();
        Self {
            current: start,
            stack: Vec::new(),
            section,
        }
    }

    #[must_use]
    pub fn current(&self) -> &Route {
        &self.current
    }

    /// The sidebar row marked as current: the last top-level route; none during setup.
    #[must_use]
    pub fn section(&self) -> Option<Nav> {
        if self.current == Route::Setup {
            None
        } else {
            self.section
        }
    }

    /// A sidebar click or Ctrl+N: clears the back stack.
    pub fn top(&mut self, n: Nav) {
        self.stack.clear();
        self.current = n.route();
        self.section = Some(n);
    }

    pub fn go(&mut self, r: Route) {
        if r == self.current {
            return;
        }
        let prev = std::mem::replace(&mut self.current, r);
        if prev != Route::Setup {
            self.stack.push(prev);
        }
        if let Some(n) = self.current.nav() {
            self.section = Some(n);
        }
    }

    pub fn back(&mut self) {
        self.current = self.stack.pop().unwrap_or(Route::UpNext);
        if let Some(n) = self.current.nav() {
            self.section = Some(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mimamori_service::listsync::Edit;
    use mimamori_service::listsync::queue::Notice;

    fn notice(reason: Dropped) -> Notice {
        Notice {
            series_id: 1,
            id: mimamori_core::metadata::ExternalId {
                namespace: "anilist".into(),
                id: "1".into(),
            },
            edit: Edit::default(),
            reason,
        }
    }

    #[test]
    fn a_flush_that_did_not_send_the_edit_says_so() {
        assert_eq!(saved_text(&Flushed::default(), 1), "");
        let kept = Flushed {
            kept: 1,
            ..Flushed::default()
        };
        assert_eq!(saved_text(&kept, 1), OFFLINE);
        let newer = Flushed {
            notices: vec![notice(Dropped::Newer {
                remote_updated_at: 5,
            })],
            ..Flushed::default()
        };
        assert_eq!(saved_text(&newer, 1), NEWER);
        let removed = Flushed {
            notices: vec![notice(Dropped::Removed)],
            ..Flushed::default()
        };
        assert_eq!(saved_text(&removed, 1), REMOVED);
        let refused = Flushed {
            notices: vec![notice(Dropped::Refused("bad score".into()))],
            ..Flushed::default()
        };
        assert_eq!(
            saved_text(&refused, 1),
            "AniList refused the edit: bad score"
        );
    }

    #[test]
    fn a_notice_about_another_series_is_not_said() {
        let other = Flushed {
            notices: vec![notice(Dropped::Removed)],
            ..Flushed::default()
        };
        assert_eq!(saved_text(&other, 2), "");
    }
}
