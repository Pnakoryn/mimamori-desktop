//! OS notifications for the service's delivered events.

use mimamori_service::app::AppEvent;

/// `(title, message)` of a delivered notification; the service already filtered it.
#[must_use]
pub fn from_event(e: &AppEvent) -> Option<(String, String)> {
    match e {
        AppEvent::Notify(ev) => Some((ev.title.clone(), ev.message.clone())),
        _ => None,
    }
}

/// Show a desktop notification on a short thread, so a slow daemon never blocks the UI.
/// A failure (no daemon) goes to stderr and is otherwise ignored.
pub fn show(title: &str, body: &str) {
    if cfg!(test) {
        return; // Tests must not pop anything up on the desktop.
    }
    let (title, body) = (title.to_owned(), body.to_owned());
    std::thread::spawn(move || {
        if let Err(e) = notify_rust::Notification::new()
            .appname("mimamori")
            .summary(&title)
            .body(&body)
            .show()
        {
            eprintln!("mimamori: notification: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use mimamori_service::orchestrator::Kind;
    use mimamori_service::orchestrator::notify::{Event, EventKind};

    #[test]
    fn notify_event_gives_title_and_message() {
        let e = AppEvent::Notify(Event {
            kind: EventKind::Completed,
            title: "Downloaded".into(),
            message: "Frieren episode 7".into(),
            key: String::new(),
            repeat: 0,
        });
        assert_eq!(
            from_event(&e),
            Some(("Downloaded".into(), "Frieren episode 7".into()))
        );
    }

    #[test]
    fn other_events_give_none() {
        let e = AppEvent::RunFinished {
            kind: Kind::Sync,
            error: None,
        };
        assert_eq!(from_event(&e), None);
    }
}
