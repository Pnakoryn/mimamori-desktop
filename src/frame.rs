//! The frame around every screen: sidebar and message bar (docs/UI.md "Frame").

use iced::widget::{Space, button, column, container, row, text};
use iced::{Element, Length};

use crate::screen::Nav;
use crate::theme;

/// What the sidebar shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sidebar {
    pub current: Option<Nav>,
    pub up_next: u32,
    pub downloads: u32,
    pub down_bps: u64,
    pub up_bps: u64,
    pub sync: String,
    /// The newer version that is out; empty without one.
    pub update: String,
}

/// Transfer speed in decimal units.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn speed(bps: u64) -> String {
    if bps < 1000 {
        format!("{bps} B/s")
    } else if bps < 1_000_000 {
        format!("{:.0} KB/s", bps as f64 / 1e3)
    } else {
        format!("{:.1} MB/s", bps as f64 / 1e6)
    }
}

#[must_use]
pub fn speeds_line(down: u64, up: u64) -> String {
    format!("down {}  up {}", speed(down), speed(up))
}

/// A byte size in decimal units.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else if bytes >= 1_000_000 {
        format!("{:.0} MB", bytes as f64 / 1e6)
    } else if bytes >= 1000 {
        format!("{:.0} KB", bytes as f64 / 1e3)
    } else {
        format!("{bytes} B")
    }
}

/// The `AniList` sync line of the sidebar footer.
#[must_use]
pub fn sync_line(last: Option<i64>, now: i64, failed: bool, pending: usize) -> String {
    let what = if pending == 1 {
        "1 edit waiting".to_string()
    } else if pending > 1 {
        format!("{pending} edits waiting")
    } else if failed {
        "not reachable".to_string()
    } else if let Some(last) = last {
        let age = now - last;
        if age < 60 {
            "synced just now".to_string()
        } else if age < 3600 {
            format!("synced {} min ago", age / 60)
        } else if age < 86_400 {
            format!("synced {} h ago", age / 3600)
        } else {
            format!("synced {} d ago", age / 86_400)
        }
    } else {
        "not synced yet".to_string()
    };
    format!("AniList: {what}")
}

fn nav_row<'a, M: Clone + 'a>(side: &Sidebar, n: Nav, on_nav: fn(Nav) -> M) -> Element<'a, M> {
    let current = side.current == Some(n);
    let count = match n {
        Nav::UpNext => side.up_next,
        Nav::Downloads => side.downloads,
        _ => 0,
    };
    let mark: Element<'a, M> = if current {
        text("■")
            .color(theme::ACCENT)
            .size(theme::T_BASE)
            .width(Length::Fixed(theme::T_BASE))
            .into()
    } else {
        Space::new().width(Length::Fixed(theme::T_BASE)).into()
    };
    let mut r = row![mark, text(n.label()).size(theme::T_BASE)]
        .spacing(theme::S2)
        .align_y(iced::Alignment::Center);
    if count > 0 {
        r = r.push(Space::new().width(Length::Fill)).push(
            container(
                text(count.to_string())
                    .font(theme::DISPLAY)
                    .size(theme::T_SM),
            )
            .padding([0.0, theme::S2])
            .style(theme::badge),
        );
    }
    button(r)
        .width(Length::Fill)
        .padding([theme::S2, theme::S3])
        .style(theme::nav_row(current))
        .on_press(on_nav(n))
        .into()
}

/// The sidebar, `content` and a one-line message bar.
pub fn view<'a, M: Clone + 'a>(
    side: &'a Sidebar,
    on_nav: fn(Nav) -> M,
    content: Element<'a, M>,
    message: &'a str,
) -> Element<'a, M> {
    let mut nav = column![].spacing(theme::S1);
    for n in Nav::ALL {
        nav = nav.push(nav_row(side, n, on_nav));
    }
    let update: Element<'a, M> = if side.update.is_empty() {
        Space::new().into()
    } else {
        button(text(format!("Version {} is out", side.update)).size(theme::T_SM))
            .style(theme::secondary_button)
            .on_press(on_nav(Nav::Settings))
            .into()
    };
    let sidebar = container(
        column![
            text("mimamori").font(theme::DISPLAY).size(theme::T_LG),
            nav,
            Space::new().height(Length::Fill),
            update,
            column![
                text(speeds_line(side.down_bps, side.up_bps))
                    .size(theme::T_SM)
                    .style(theme::muted_text),
                text(side.sync.as_str())
                    .size(theme::T_SM)
                    .style(theme::muted_text),
            ]
            .spacing(theme::S1),
        ]
        .spacing(theme::S4),
    )
    .padding(theme::S3)
    .width(Length::Fixed(theme::SIDEBAR_WIDTH))
    .height(Length::Fill)
    .style(theme::sidebar);

    let bar = container(text(message).size(theme::T_SM))
        .padding([theme::S2, theme::S4])
        .width(Length::Fill);
    // An empty bar keeps its height, so the page does not jump when a message comes.
    let bar = if message.is_empty() {
        bar
    } else {
        bar.style(theme::message_bar)
    };

    row![
        sidebar,
        column![
            container(content)
                .padding(theme::S5)
                .width(Length::Fill)
                .height(Length::Fill),
            bar
        ]
        .width(Length::Fill)
    ]
    .into()
}
