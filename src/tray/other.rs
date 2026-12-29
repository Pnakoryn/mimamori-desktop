//! The tray on Windows and macOS: tray-icon, built on the main thread (macOS requires it).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::mpsc::UnboundedSender;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::{ICON_SIZE, TrayMsg, TrayStatus, icon_rgba, pause_label};

/// Read by the forwarding thread to tell pause from resume.
static PAUSED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The tray icon and the pause item, which must stay on the main thread.
    static HOLD: RefCell<Option<(TrayIcon, MenuItem)>> = const { RefCell::new(None) };
}

/// A marker: the icon itself lives in `HOLD` on the main thread.
#[derive(Debug, Clone)]
pub struct Tray;

fn build() -> Result<(TrayIcon, MenuItem, [MenuItem; 2]), String> {
    let show = MenuItem::new("Show window", true, None);
    let pause = MenuItem::new(pause_label(false), true, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append_items(&[&show, &pause, &quit])
        .map_err(|e| e.to_string())?;
    let icon = Icon::from_rgba(icon_rgba(), ICON_SIZE, ICON_SIZE).map_err(|e| e.to_string())?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("mimamori")
        .with_icon(icon)
        .build()
        .map_err(|e| e.to_string())?;
    Ok((tray, pause, [show, quit]))
}

/// Call on the main thread.
pub fn start(tx: UnboundedSender<TrayMsg>) -> (TrayStatus, Option<Tray>) {
    let (tray, pause, [show, quit]) = match build() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("mimamori: tray: {e}");
            return (TrayStatus::NoHost, None);
        }
    };
    let (show_id, pause_id, quit_id) = (show.id().clone(), pause.id().clone(), quit.id().clone());
    let menu_tx = tx.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = MenuEvent::receiver().recv() {
            let msg = if ev.id == show_id {
                TrayMsg::Show
            } else if ev.id == quit_id {
                TrayMsg::Quit
            } else if ev.id == pause_id {
                if PAUSED.load(Ordering::Relaxed) {
                    TrayMsg::ResumeAll
                } else {
                    TrayMsg::PauseAll
                }
            } else {
                continue;
            };
            if menu_tx.send(msg).is_err() {
                break;
            }
        }
    });
    std::thread::spawn(move || {
        while let Ok(ev) = TrayIconEvent::receiver().recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
                && tx.send(TrayMsg::Show).is_err()
            {
                break;
            }
        }
    });
    HOLD.with(|h| *h.borrow_mut() = Some((tray, pause)));
    (TrayStatus::Running, Some(Tray))
}

/// Call on the main thread.
pub fn set_paused(_: &Tray, paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
    HOLD.with(|h| {
        if let Some((_, item)) = h.borrow().as_ref() {
            item.set_text(pause_label(paused));
        }
    });
}
