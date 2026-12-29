//! Closing the window (docs/decisions/2026-12-13-6-tray-background.md,
//! docs/decisions/2026-12-13-7-tray.md): with a tray it hides and says so the first time;
//! without a tray host it quits and says so the first time; with the tray switched off it quits.

use mimamori_desktop::tray::{Close, Told, TrayStatus, on_close};

#[test]
fn a_running_tray_keeps_the_app() {
    let none = Told::default();
    assert_eq!(
        on_close(TrayStatus::Running, true, none),
        Close::Hide { tell: true }
    );
    let told = Told {
        tray: true,
        no_host: false,
    };
    assert_eq!(
        on_close(TrayStatus::Running, true, told),
        Close::Hide { tell: false }
    );
}

#[test]
fn no_tray_host_quits_and_says_so_once() {
    assert_eq!(
        on_close(TrayStatus::NoHost, true, Told::default()),
        Close::Quit { tell: true }
    );
    let told = Told {
        tray: false,
        no_host: true,
    };
    assert_eq!(
        on_close(TrayStatus::NoHost, true, told),
        Close::Quit { tell: false }
    );
}

#[test]
fn the_tray_switched_off_quits_silently() {
    for status in [TrayStatus::Running, TrayStatus::NoHost, TrayStatus::Off] {
        assert_eq!(
            on_close(status, false, Told::default()),
            Close::Quit { tell: false }
        );
    }
    assert_eq!(
        on_close(TrayStatus::Off, true, Told::default()),
        Close::Quit { tell: false }
    );
}
