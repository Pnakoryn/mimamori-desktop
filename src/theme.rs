//! Graphite tokens and the shared widget styles (docs/UI.md "Look"). The only file that holds
//! colours: a view never uses a colour literal. Values: mimamori `app.css` `:root`.

use iced::theme::Palette;
use iced::widget::{button, container, progress_bar, rule, text};
use iced::{Background, Border, Color, Font, Theme};

pub const BG: Color = Color::from_rgb8(0x0f, 0x0e, 0x0d);
pub const SURFACE: Color = Color::from_rgb8(0x18, 0x16, 0x14);
pub const SURFACE_2: Color = Color::from_rgb8(0x23, 0x20, 0x1d);
pub const LINE: Color = Color::from_rgb8(0x34, 0x30, 0x2b);
pub const LINE_STRONG: Color = Color::from_rgb8(0x80, 0x77, 0x6d);
pub const TEXT: Color = Color::from_rgb8(0xec, 0xe8, 0xe3);
pub const MUTED: Color = Color::from_rgb8(0xa6, 0x9e, 0x94);
pub const ACCENT: Color = Color::from_rgb8(0xff, 0x7a, 0x1a);
pub const ACCENT_HOVER: Color = Color::from_rgb8(0xff, 0x95, 0x47);
pub const ACCENT_TEXT: Color = Color::from_rgb8(0x1a, 0x0d, 0x02);
pub const INFLIGHT: Color = Color::from_rgb8(0xc9, 0xbb, 0xff);
pub const INFLIGHT_BG: Color = Color::from_rgb8(0x2a, 0x21, 0x47);
pub const OK: Color = Color::from_rgb8(0x7f, 0xd4, 0x9b);
pub const WARN: Color = Color::from_rgb8(0xe8, 0xcf, 0x4a);
pub const BAD: Color = Color::from_rgb8(0xff, 0x70, 0x88);

pub const RADIUS: f32 = 2.0;
pub const SIDEBAR_WIDTH: f32 = 210.0;

pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
pub const S5: f32 = 24.0;
pub const S6: f32 = 32.0;

pub const T_SM: f32 = 13.0;
pub const T_BASE: f32 = 15.0;
pub const T_LG: f32 = 17.0;
pub const T_XL: f32 = 21.6;

/// Headings, the wordmark and counts.
pub const DISPLAY: Font = Font {
    weight: iced::font::Weight::Bold,
    ..Font::MONOSPACE
};

/// A state colour: always shown with a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ok,
    Warn,
    Bad,
}

#[must_use]
pub fn theme() -> Theme {
    Theme::custom(
        "Graphite",
        Palette {
            background: BG,
            text: TEXT,
            primary: ACCENT,
            success: OK,
            warning: WARN,
            danger: BAD,
        },
    )
}

fn border(color: Color) -> Border {
    Border {
        color,
        width: 1.0,
        radius: RADIUS.into(),
    }
}

fn btn(bg: Option<Color>, text_color: Color, line: Color) -> button::Style {
    button::Style {
        background: bg.map(Background::Color),
        text_color,
        border: border(line),
        ..button::Style::default()
    }
}

/// A button that does nothing now: no fill, muted text.
fn disabled_button() -> button::Style {
    btn(None, MUTED, LINE)
}

#[must_use]
pub fn primary_button(_: &Theme, status: button::Status) -> button::Style {
    if status == button::Status::Disabled {
        return disabled_button();
    }
    let bg = if status == button::Status::Hovered {
        ACCENT_HOVER
    } else {
        ACCENT
    };
    btn(Some(bg), ACCENT_TEXT, bg)
}

#[must_use]
pub fn secondary_button(_: &Theme, status: button::Status) -> button::Style {
    if status == button::Status::Disabled {
        return disabled_button();
    }
    let line = if status == button::Status::Hovered {
        LINE_STRONG
    } else {
        LINE
    };
    btn(Some(SURFACE_2), TEXT, line)
}

#[must_use]
pub fn text_button(_: &Theme, _: button::Status) -> button::Style {
    btn(None, TEXT, Color::TRANSPARENT)
}

/// The line under a heading or a table's head.
#[must_use]
pub fn line(_: &Theme) -> rule::Style {
    rule::Style {
        color: LINE,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

/// A tab: the open one is orange.
pub fn tab(open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |t, status| {
        if open {
            btn(Some(ACCENT), ACCENT_TEXT, ACCENT)
        } else {
            nav_row(false)(t, status)
        }
    }
}

/// A sidebar row.
pub fn nav_row(current: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = status == button::Status::Hovered;
        let bg = (current || hovered).then_some(SURFACE_2);
        btn(bg, TEXT, Color::TRANSPARENT)
    }
}

fn boxed(bg: Color, line: Color) -> container::Style {
    container::Style {
        text_color: Some(TEXT),
        background: Some(Background::Color(bg)),
        border: border(line),
        ..container::Style::default()
    }
}

#[must_use]
pub fn card(_: &Theme) -> container::Style {
    boxed(SURFACE, LINE)
}

#[must_use]
pub fn sidebar(_: &Theme) -> container::Style {
    boxed(SURFACE, Color::TRANSPARENT)
}

#[must_use]
pub fn message_bar(_: &Theme) -> container::Style {
    boxed(SURFACE_2, Color::TRANSPARENT)
}

/// The row the finder opened.
#[must_use]
pub fn marked(_: &Theme) -> container::Style {
    boxed(SURFACE_2, LINE)
}

/// The page under the finder.
#[must_use]
pub fn dimmed(_: &Theme) -> container::Style {
    boxed(BG.scale_alpha(0.7), Color::TRANSPARENT)
}

/// A filled count.
#[must_use]
pub fn badge(_: &Theme) -> container::Style {
    container::Style {
        text_color: Some(ACCENT_TEXT),
        ..boxed(ACCENT, ACCENT)
    }
}

#[must_use]
pub fn muted_text(_: &Theme) -> text::Style {
    text::Style { color: Some(MUTED) }
}

pub fn state_text(state: State) -> impl Fn(&Theme) -> text::Style {
    move |_| text::Style {
        color: Some(match state {
            State::Ok => OK,
            State::Warn => WARN,
            State::Bad => BAD,
        }),
    }
}

/// A progress bar for work in flight.
#[must_use]
pub fn inflight_bar(_: &Theme) -> progress_bar::Style {
    progress_bar::Style {
        background: Background::Color(INFLIGHT_BG),
        bar: Background::Color(INFLIGHT),
        border: border(Color::TRANSPARENT),
    }
}
