//! The `AniList` login of setup and Settings: the user's own client ID, the browser, then the
//! token, then a first sync.
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iced::widget::{button, column, row, text, text_input};
use iced::{Element, Task};
use mimamori_service::app::{Closed, Handle};
use mimamori_service::login;
use mimamori_service::orchestrator::Kind;
use mimamori_service::orchestrator::scheduler::Command;

use crate::theme;

const NO_ID: &str = "Enter the ID of your AniList client: a number.";

/// Stops the login that waits for the browser. There is one at a time: the screens offer the
/// next only once it has ended.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// The part of the login both screens show: the box for the client ID, and a login under way.
#[derive(Debug, Default)]
pub struct Form {
    id: String,
    running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Input(String),
    OpenPage,
    CopyRedirect,
    LogIn,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    LogIn(u64),
    Cancel,
    OpenPage,
    CopyRedirect,
}

impl Form {
    /// The stored ID, unless something is typed already.
    pub fn fill(&mut self, id: Option<u64>) {
        if self.id.is_empty() {
            self.id = id.map_or_default(|id| id.to_string());
        }
    }

    /// The login has ended, either way.
    pub fn ended(&mut self) {
        self.running = false;
    }

    #[must_use]
    pub fn running(&self) -> bool {
        self.running
    }

    /// What to do about a message, if anything.
    ///
    /// # Errors
    /// The text to show when the box holds no ID.
    pub fn update(&mut self, m: Message) -> Result<Option<Request>, String> {
        Ok(match m {
            Message::Input(s) => {
                self.id = s;
                None
            }
            Message::OpenPage => Some(Request::OpenPage),
            Message::CopyRedirect => Some(Request::CopyRedirect),
            Message::Cancel => Some(Request::Cancel),
            Message::LogIn if self.running => None,
            Message::LogIn => {
                let id = login::parse_client_id(&self.id).ok_or(NO_ID)?;
                self.running = true;
                Some(Request::LogIn(id))
            }
        })
    }

    #[must_use]
    pub fn view(&self) -> Element<'_, Message> {
        let step = |s| text(s).size(theme::T_SM).style(theme::muted_text);
        let mut buttons = row![
            button("Log in with AniList")
                .style(theme::primary_button)
                .on_press_maybe((!self.running).then_some(Message::LogIn))
        ]
        .spacing(theme::S3);
        if self.running {
            buttons = buttons.push(
                button("Cancel")
                    .style(theme::secondary_button)
                    .on_press(Message::Cancel),
            );
        }
        column![
            step(
                "1. Create an API client on AniList. It is free, takes a minute and is only yours."
            ),
            button("Open AniList's developer page")
                .style(theme::secondary_button)
                .on_press_maybe((!self.running).then_some(Message::OpenPage)),
            step("2. Give it any name and exactly this redirect URL:"),
            row![
                text(login::Login::redirect_uri(login::PORT)),
                button("Copy")
                    .style(theme::secondary_button)
                    .on_press(Message::CopyRedirect),
            ]
            .spacing(theme::S3)
            .align_y(iced::Alignment::Center)
            .wrap(),
            step("3. Enter the client's ID here. The secret is not needed."),
            text_input("Client ID", &self.id)
                .on_input(Message::Input)
                .on_submit(Message::LogIn)
                .size(theme::T_BASE)
                .padding(theme::S2),
            buttons,
        ]
        .spacing(theme::S2)
        .into()
    }
}

/// Does what the form asks; a login ends with the user's name, or why it failed.
pub fn request(h: &Handle, r: &Request) -> Task<Result<String, String>> {
    match r {
        Request::LogIn(id) => start(h, *id),
        Request::Cancel => {
            CANCEL.store(true, Ordering::Relaxed);
            Task::none()
        }
        Request::OpenPage => match crate::open::url(login::CLIENTS_PAGE) {
            Ok(()) => Task::none(),
            Err(e) => Task::done(Err(format!("Could not open the browser: {e}"))),
        },
        Request::CopyRedirect => iced::clipboard::write(login::Login::redirect_uri(login::PORT)),
    }
}

/// Keep the ID, then log in through the browser.
fn start(h: &Handle, id: u64) -> Task<Result<String, String>> {
    CANCEL.store(false, Ordering::Relaxed);
    let h = h.clone();
    let keep = h.clone();
    Task::perform(
        async move {
            keep.call(move |st, ctx| login::set_client_id(st.conn(), id, ctx.now))
                .await
                .map_err(|Closed| "The service has stopped.".to_owned())?
                .map_err(|e| e.to_string())?;
            tokio::task::spawn_blocking(move || {
                login::wait_for_browser(
                    id,
                    login::PORT,
                    Duration::from_secs(300),
                    &CANCEL,
                    &mut |u| crate::open::url(u),
                )
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
        },
        |r| r,
    )
    .then(move |r| match r {
        Err(e) => Task::done(Err(e)),
        Ok(token) => {
            let h = h.clone();
            Task::perform(finish(h, token), |r| r)
        }
    })
}

/// Stores the token, lets the services pick it up and syncs the list. During setup the
/// scheduler drops the sync; its first run after setup does it.
async fn finish(h: Handle, token: String) -> Result<String, String> {
    let name = h
        .call(move |st, ctx| {
            login::finish(st.conn(), &ctx.dirs.config, &token, ctx.now)
                .map(|rec| rec.user_name)
                .map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|Closed| Err("The service has stopped.".to_owned()))?;
    h.reload();
    h.command(Command::Run {
        kind: Kind::Sync,
        series_ids: Vec::new(),
    });
    Ok(name)
}
