//! The system tray and what closing the window does
//! (docs/decisions/2026-12-13-6-tray-background.md, docs/decisions/2026-12-13-7-tray.md).
//! The OS-specific parts live in `linux` (ksni) and `other` (tray-icon).

use tokio::sync::mpsc::UnboundedSender;

use crate::theme;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(target_os = "linux"))]
mod other;

#[cfg(target_os = "linux")]
pub use linux::Tray;
#[cfg(not(target_os = "linux"))]
pub use other::Tray;

/// What the tray is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayStatus {
    /// Shown by a tray host.
    Running,
    /// Wanted, but no tray host was found.
    NoHost,
    /// Switched off in Settings.
    Off,
}

/// Which one-time notices were already given.
#[derive(Debug, Clone, Copy, Default)]
pub struct Told {
    pub tray: bool,
    pub no_host: bool,
}

/// What closing the window does; `tell` asks for the one-time notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    Hide { tell: bool },
    Quit { tell: bool },
}

/// Decide what closing the window does.
#[must_use]
pub fn on_close(status: TrayStatus, keep_in_tray: bool, told: Told) -> Close {
    match (status, keep_in_tray) {
        (TrayStatus::Running, true) => Close::Hide { tell: !told.tray },
        (TrayStatus::NoHost, true) => Close::Quit {
            tell: !told.no_host,
        },
        _ => Close::Quit { tell: false },
    }
}

/// What a tray click asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMsg {
    Show,
    PauseAll,
    ResumeAll,
    Quit,
}

const ICON_SIZE: u32 = 32;

/// The icon: a plain square in the accent colour, as RGBA.
#[must_use]
pub fn icon_rgba() -> Vec<u8> {
    let px = theme::ACCENT.into_rgba8();
    (0..ICON_SIZE * ICON_SIZE).flat_map(|_| px).collect()
}

fn pause_label(paused: bool) -> &'static str {
    if paused {
        "Resume downloads"
    } else {
        "Pause downloads"
    }
}

/// Start the tray; clicks arrive on `tx`.
pub async fn start(tx: UnboundedSender<TrayMsg>) -> (TrayStatus, Option<Tray>) {
    #[cfg(target_os = "linux")]
    {
        linux::start(tx).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        other::start(tx)
    }
}

/// Make the menu say "Resume downloads" while paused.
pub async fn set_paused(t: &Tray, paused: bool) {
    #[cfg(target_os = "linux")]
    {
        linux::set_paused(t, paused).await;
    }
    #[cfg(not(target_os = "linux"))]
    {
        other::set_paused(t, paused);
    }
}
