//! The tray on Linux: a `StatusNotifierItem` through ksni (D-Bus, no GTK).

use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem, TrayMethods};
use tokio::sync::mpsc::UnboundedSender;

use super::{ICON_SIZE, TrayMsg, TrayStatus, icon_rgba, pause_label};

struct AppTray {
    tx: UnboundedSender<TrayMsg>,
    paused: bool,
}

impl AppTray {
    fn item(label: &str, msg: TrayMsg) -> MenuItem<Self> {
        StandardItem {
            label: label.into(),
            activate: Box::new(move |t: &mut Self| {
                let _ = t.tx.send(msg);
            }),
            ..StandardItem::default()
        }
        .into()
    }
}

impl ksni::Tray for AppTray {
    fn id(&self) -> String {
        "mimamori-desktop".into()
    }

    fn title(&self) -> String {
        "mimamori".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        // ksni wants ARGB32; the icon is RGBA.
        let data = icon_rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, a]| [a, r, g, b])
            .collect();
        let side = i32::try_from(ICON_SIZE).unwrap_or(32);
        vec![Icon {
            width: side,
            height: side,
            data,
        }]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayMsg::Show);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let pause = if self.paused {
            TrayMsg::ResumeAll
        } else {
            TrayMsg::PauseAll
        };
        vec![
            Self::item("Show window", TrayMsg::Show),
            Self::item(pause_label(self.paused), pause),
            Self::item("Quit", TrayMsg::Quit),
        ]
    }
}

/// The running tray.
#[derive(Clone)]
pub struct Tray(ksni::Handle<AppTray>);

impl std::fmt::Debug for Tray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tray")
    }
}

pub async fn start(tx: UnboundedSender<TrayMsg>) -> (TrayStatus, Option<Tray>) {
    match (AppTray { tx, paused: false }).spawn().await {
        Ok(h) => (TrayStatus::Running, Some(Tray(h))),
        // Watcher, WontShow and Dbus all mean there is no tray to show.
        Err(_) => (TrayStatus::NoHost, None),
    }
}

pub async fn set_paused(t: &Tray, paused: bool) {
    t.0.update(|a| a.paused = paused).await;
}
