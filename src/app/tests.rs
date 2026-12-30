//! The app without a window: its messages, its tasks and the real service over a stand-in
//! engine, offline.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use iced::futures::StreamExt;
use iced_test::core::renderer::Headless;
use iced_test::core::widget::operation::{Operation, Outcome as Ran};
use iced_test::runtime::user_interface::{Cache, UserInterface};
use iced_test::runtime::{Action as Runtime, task::into_stream};
use iced_test::selector::{Candidate, Selector};
use mimamori_service::engine::managed::TorrentRow;
use mimamori_service::engine::{AddRequest, Error, Limits, State, TorrentEngine, TorrentStatus};
use mimamori_service::store::{self, Store};
use mimamori_service::{app_settings, diskguard};

use super::*;

const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// An engine that only keeps its table.
#[derive(Default)]
struct Table(Mutex<BTreeMap<String, TorrentStatus>>);

impl Table {
    fn all(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, TorrentStatus>> {
        self.0.lock().expect("table")
    }
}

impl TorrentEngine for Table {
    fn add(&self, req: &AddRequest) -> Result<(), Error> {
        let row = TorrentStatus {
            hash: req.info_hash.clone(),
            name: "Some show".into(),
            series_id: req.series_id,
            save_path: req.save_path.display().to_string(),
            content_path: String::new(),
            state: State::Downloading,
            client_state: "downloading".into(),
            progress: 0.25,
            stopped: req.paused,
            seeds: 1,
            peers: 0,
            have_bytes: 25,
            total_bytes: 100,
            uploaded: 0,
            down_bps: 1_000,
            up_bps: 0,
            error: String::new(),
        };
        self.all().insert(req.info_hash.clone(), row);
        Ok(())
    }

    fn list(&self) -> Result<Vec<TorrentStatus>, Error> {
        Ok(self.all().values().cloned().collect())
    }

    fn pause(&self, _: &str) -> Result<(), Error> {
        Ok(())
    }

    fn resume(&self, _: &str) -> Result<(), Error> {
        Ok(())
    }

    fn remove(&self, hash: &str, _: bool) -> Result<(), Error> {
        self.all().remove(hash);
        Ok(())
    }

    fn set_limits(&self, _: Limits) -> Result<(), Error> {
        Ok(())
    }

    fn close(&self) -> Result<(), Error> {
        Ok(())
    }
}

/// A booted app and what runs its tasks.
struct Running {
    app: App,
    rt: tokio::runtime::Runtime,
    engine: Arc<Table>,
    dir: PathBuf,
    /// What the widgets remember between two views: focus and scroll places.
    widgets: Option<Cache>,
    renderer: iced::Renderer,
}

/// Boots the app in an empty folder. No desktop notifications: tests must not pop any up.
fn boot(name: &str, setup_done: bool, tray: bool) -> Running {
    let dir = std::env::temp_dir().join(format!("mimamori-app-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dirs = Dirs::under(&dir);
    dirs.create_all().expect("folders");
    {
        let st = Store::open(&dirs.db()).expect("store");
        app_settings::set_notify(st.conn(), false, 0).expect("notify off");
        app_settings::set_setup_done(st.conn(), setup_done, 0).expect("setup");
        // Whether the machine's temp folder is full is not what these tests are about.
        store::set_setting(st.conn(), diskguard::SETTING_MIN_FREE, &0.into(), 0)
            .expect("disk guard");
    }
    let engine = Arc::new(Table::default());
    let inner: Arc<dyn TorrentEngine> = engine.clone();
    let (handle, events) = Handle::start(
        dirs,
        StartOptions {
            engine: Some(inner),
            offline: true,
        },
    )
    .expect("service");
    let (_show, show) = unbounded_channel();
    let (tx, rx) = unbounded_channel();
    let init = TrayInit {
        enabled: tray,
        told: Told::default(),
        tx,
        rx,
    };
    let parts = Mutex::new(Some((handle, events, show, setup_done, init)));
    let (app, task) = boot_with(&parts);
    let mut r = Running {
        app,
        rt: tokio::runtime::Runtime::new().expect("runtime"),
        engine,
        dir,
        widgets: Some(Cache::new()),
        renderer: iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
            iced::Font::DEFAULT,
            iced::Pixels(16.0),
            Some("tiny-skia"),
        ))
        .expect("renderer"),
    };
    // The boot task of an enabled tray would put an icon into the desktop's tray.
    if !tray {
        r.run(task);
    }
    r
}

impl Running {
    /// Runs a task to its end, with every task its messages lead to; true when the app exits.
    fn run(&mut self, task: Task<Message>) -> bool {
        let mut exits = false;
        let mut waiting = vec![task];
        while let Some(task) = waiting.pop() {
            let Some(mut stream) = into_stream(task) else {
                continue;
            };
            while let Some(a) = self.rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(20), stream.next())
                    .await
                    .expect("the task ends")
            }) {
                match a {
                    Runtime::Output(m) => waiting.push(self.app.update(m)),
                    Runtime::Exit => exits = true,
                    Runtime::Widget(op) => self.operate(op),
                    // There is no window here.
                    _ => {}
                }
            }
        }
        exits
    }

    /// Runs `op` on the widgets, in a window of the usual size.
    fn operate(&mut self, op: Box<dyn Operation>) {
        let cache = self.widgets.take().expect("cache");
        let mut ui = UserInterface::build(
            self.app.view(window::Id::unique()),
            window_settings().size,
            cache,
            &mut self.renderer,
        );
        let mut next = Some(op);
        while let Some(mut op) = next.take() {
            ui.operate(&self.renderer, &mut op);
            if let Ran::Chain(op) = op.finish() {
                next = Some(op);
            }
        }
        self.widgets = Some(ui.into_cache());
    }

    /// What `pick` takes from the first widget it wants, as the user sees it now.
    fn widget<T: Send + Clone + 'static>(
        &mut self,
        pick: impl FnMut(Candidate<'_>) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let found = Arc::new(Mutex::new(None));
        let out = found.clone();
        self.operate(Box::new(iced_test::core::widget::operation::map(
            pick.find(),
            move |t| *out.lock().expect("found") = t,
        )));
        found.lock().expect("found").take()
    }

    fn press(&mut self, key: keyboard::Key, modifiers: keyboard::Modifiers) {
        self.key(key, modifiers, false);
    }

    fn key(&mut self, key: keyboard::Key, modifiers: keyboard::Modifiers, repeat: bool) {
        self.send(Message::Key(keyboard::Event::KeyPressed {
            modified_key: key.clone(),
            key,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat,
        }));
    }

    /// Opens the finder, types `text` and presses Enter.
    fn find(&mut self, text: &str) {
        self.press(
            keyboard::Key::Character("k".into()),
            keyboard::Modifiers::COMMAND,
        );
        self.send(Message::Finder(finder::Message::Input(text.into())));
        self.press(
            keyboard::Key::Named(keyboard::key::Named::Enter),
            keyboard::Modifiers::empty(),
        );
    }

    fn send(&mut self, m: Message) -> bool {
        let task = self.app.update(m);
        self.run(task)
    }

    fn click(&mut self, label: &str) {
        let msgs: Vec<_> = {
            let mut ui = iced_test::simulator(self.app.view(window::Id::unique()));
            ui.click(label).unwrap_or_else(|_| panic!("click {label}"));
            ui.into_messages().collect()
        };
        assert!(!msgs.is_empty(), "{label} does nothing");
        for m in msgs {
            self.send(m);
        }
    }

    fn shows(&self, text: &str) -> bool {
        iced_test::simulator(self.app.view(window::Id::unique()))
            .find(text)
            .is_ok()
    }

    /// Hands the app the service's events until `text` shows.
    fn wait_for(&mut self, text: &str) {
        let events = self.app.events.clone();
        for _ in 0..200 {
            if self.shows(text) {
                return;
            }
            let next = events
                .lock()
                .expect("events")
                .as_mut()
                .and_then(|rx| rx.try_recv().ok());
            match next {
                Some(e) => {
                    self.send(Message::Service(Arc::new(e)));
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        panic!(
            "{text:?} never showed; the message is {:?}",
            self.app.message
        );
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.app.handle.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn library(r: &Running) -> PathBuf {
    r.dir.join("Anime")
}

fn has_folder(p: &Path, name: &str) -> bool {
    std::fs::create_dir_all(p.join(name)).is_ok()
}

#[test]
fn a_first_run_without_an_account_ends_in_a_download() {
    let mut r = boot("first-run", false, false);
    let lib = library(&r);
    assert!(has_folder(&lib, "Some old show"));
    r.click("Continue without an account");
    // Not the default folder: that is the developer's own.
    let pick = setup::Message::Picked(Some(lib.clone()));
    r.send(Message::Setup(pick));
    r.click("Next");
    r.wait_for("Found 1 series in the folder.");
    // The players found depend on the computer.
    r.send(Message::Setup(setup::Message::Players(vec![(
        app_settings::PlayerKind::Mpv,
        Some("/usr/bin/mpv".into()),
    )])));
    r.click("Start");
    assert_eq!(*r.app.history.current(), Route::UpNext);
    assert!(r.shows("AniList: not logged in"));
    r.click("Anime list");
    assert!(r.shows("Your AniList list shows here after you log in in Settings."));

    r.click("Downloads");
    let magnet = format!("magnet:?xt=urn:btih:{HASH}&dn=Some+show");
    r.send(Message::Downloads(downloads::Message::Magnet(magnet)));
    r.click("Add");
    assert!(r.shows("Added to Downloads."));
    r.wait_for("Some show");
    let saved = r.engine.all()[HASH].clone();
    assert_eq!(
        (saved.save_path, saved.series_id),
        (lib.display().to_string(), None)
    );
    r.click("Remove");
    r.click("Keep the files");
    assert!(r.engine.all().is_empty());
}

#[test]
fn the_finder_goes_to_a_series_and_a_screen() {
    let mut r = boot("finder", true, false);
    {
        let st = Store::open(&Dirs::under(&r.dir).db()).expect("store");
        st.conn()
            .execute(
                "INSERT INTO series (id, title_romaji, title_english, updated_at)
                 VALUES (7, 'Sousou no Frieren', 'Beyond Journeys End', 0)",
                [],
            )
            .expect("series");
    }
    r.press(
        keyboard::Key::Character("k".into()),
        keyboard::Modifiers::COMMAND,
    );
    let focused = r.widget(|c| match c {
        Candidate::Focusable { id, state, .. } if id == Some(&finder::BOX.into()) => {
            Some(state.is_focused())
        }
        _ => None,
    });
    assert_eq!(focused, Some(true), "one can type at once");
    r.key(
        keyboard::Key::Character("k".into()),
        keyboard::Modifiers::COMMAND,
        true,
    );
    assert!(r.app.finder.is_some(), "a held Ctrl+K leaves it open");
    r.press(
        keyboard::Key::Named(keyboard::key::Named::Escape),
        keyboard::Modifiers::empty(),
    );
    assert!(r.app.finder.is_none());
    assert_eq!(*r.app.history.current(), Route::UpNext);

    r.find("journey");
    assert_eq!(*r.app.history.current(), Route::Series(7));
    assert!(r.app.finder.is_none());
    r.app.history.back();
    assert_eq!(*r.app.history.current(), Route::UpNext);
    r.find("downl");
    assert_eq!(*r.app.history.current(), Route::Downloads);
}

#[test]
fn the_finder_acts_on_the_page() {
    let mut r = boot("finder-actions", true, false);
    let progress = |r: &Running| {
        let st = Store::open(&Dirs::under(&r.dir).db()).expect("store");
        views::series_page(st.conn(), &r.dir, 7, 0)
            .expect("page")
            .map(|p| (p.list_status, p.progress))
    };
    {
        let st = Store::open(&Dirs::under(&r.dir).db()).expect("store");
        st.conn()
            .execute_batch(
                "INSERT INTO series (id, title_romaji, episodes, airing_status, updated_at)
                 VALUES (7, 'Sousou no Frieren', 2, 'FINISHED', 0);
                 INSERT INTO external_ids
                 (namespace, external_id, series_id, source, entry, updated_at)
                 VALUES ('anilist', '7', 7, 'sync', 1, 0);",
            )
            .expect("series");
    }
    r.find("frieren");
    // Not on the list yet, so there is no episode to mark.
    r.find("follow");
    assert_eq!(progress(&r), Some(("CURRENT".into(), 0)));
    r.find("mark");
    assert_eq!(progress(&r), Some(("CURRENT".into(), 1)));
    assert_eq!(*r.app.history.current(), Route::Series(7), "the page stays");

    // Offered while the finder was open, but marked by the player meanwhile.
    let late = Act::Watched {
        series_id: 7,
        ep: 1,
    };
    r.press(
        keyboard::Key::Character("k".into()),
        keyboard::Modifiers::COMMAND,
    );
    r.send(Message::Finder(finder::Message::Open(Target::Action(late))));
    assert_eq!(progress(&r), Some(("CURRENT".into(), 1)));
    assert!(r.shows("This changed meanwhile; nothing was done."));

    r.find("pause");
    let status = progress(&r).map(|p| p.0);
    assert_eq!(status.as_deref(), Some("CURRENT"), "it is the downloads");

    r.find("rescan");
    assert!(r.shows("Rescanning the library…"));
    r.wait_for("Library rescanned.");
    r.find("check now");
    assert!(r.shows("Checking now…"));
    // The test app has no sources.
    r.wait_for("The check failed: plan: no release source configured");
}

#[test]
fn the_finder_scrolls_to_a_setting() {
    let top = |r: &mut Running, name: &'static str| {
        r.widget(move |c| (c.id() == Some(&name.into())).then(|| c.visible_bounds().map(|b| b.y)))
            .flatten()
    };
    let mut r = boot("finder-setting", true, false);
    r.send(Message::Nav(Nav::Settings));
    assert_eq!(top(&mut r, "Notifications"), None, "it starts out of sight");
    r.find("notif");
    assert_eq!(*r.app.history.current(), Route::Settings);
    assert!(top(&mut r, "Notifications").is_some());
    // One in the middle ends at the top of the page.
    r.find("sources");
    let page = top(&mut r, "settings-page").expect("page");
    let row = top(&mut r, "Sources").expect("row");
    assert!((row - page).abs() < 1.0, "{row} in {page}");
}

/// The finder offers exactly the rows the page has: a new row fails here in a debug build.
#[test]
fn every_setting_the_finder_offers_is_on_the_page() {
    let mut r = boot("finder-rows", true, false);
    r.send(Message::Nav(Nav::Settings));
    for (name, group) in settings::ROWS {
        let there = r.widget(move |c| (c.id() == Some(&name.into())).then_some(()));
        assert!(there.is_some(), "{name}");
        assert!(r.shows(group), "{group}");
    }
}

#[test]
fn a_close_waits_for_a_tray_that_is_starting() {
    let close = |r: &mut Running| {
        let id = r.app.window.expect("a window");
        r.send(Message::WindowClosed(id))
    };
    // The tray comes up: the app stays.
    let mut r = boot("tray-up", true, true);
    assert!(!close(&mut r));
    assert!(!r.send(Message::TrayStarted((TrayStatus::Running, None))));
    // No tray: it quits then.
    let mut r = boot("tray-none", true, true);
    assert!(!close(&mut r));
    assert!(!told(&r, SETTING_TOLD_NO_TRAY));
    assert!(r.send(Message::TrayStarted((TrayStatus::NoHost, None))));
    assert!(
        told(&r, SETTING_TOLD_NO_TRAY),
        "the next close says nothing"
    );
}

/// Whether the notice is remembered in the database (the service may have stopped).
fn told(r: &Running, key: &str) -> bool {
    let st = Store::open(&Dirs::under(&r.dir).db()).expect("store");
    store::get_setting(st.conn(), key).expect("setting") == Some(true.into())
}

#[test]
fn a_failed_update_check_keeps_the_notice() {
    let mut r = boot("update", true, false);
    let newer = Newer {
        version: "9.9.9".into(),
        notes: String::new(),
        url: "https://example.org".into(),
    };
    r.send(Message::Update(Ok(Some(newer))));
    r.send(Message::Update(Err("no network".into())));
    assert_eq!(r.app.sidebar.update, "9.9.9");
    r.send(Message::Update(Ok(None)));
    assert_eq!(r.app.sidebar.update, "");
}

#[test]
fn the_window_has_the_icon() {
    assert!(window_settings().icon.is_some());
}

#[test]
fn a_torrents_event_reaches_the_sidebar() {
    let mut r = boot("torrents", true, false);
    r.send(Message::Service(Arc::new(AppEvent::Torrents(Snapshot {
        rows: vec![row(RowState::Downloading, false)],
        paused_all: true,
        ..Snapshot::default()
    }))));
    assert_eq!(r.app.sidebar.downloads, 1);
    assert!(r.app.paused_all);
}

#[test]
fn a_message_goes_with_its_page() {
    let mut r = boot("message", true, false);
    r.send(Message::Nav(Nav::Downloads));
    r.send(Message::Downloads(downloads::Message::Magnet("x".into())));
    r.send(Message::Downloads(downloads::Message::AddMagnet));
    assert!(!r.app.message.is_empty());
    r.send(Message::Nav(Nav::Search));
    assert_eq!(r.app.message, "");
}

fn row(state: RowState, finished: bool) -> TorrentRow {
    TorrentRow {
        infohash: "h".into(),
        name: "n".into(),
        series_id: None,
        state,
        finished,
        progress: 0.0,
        have_bytes: 0,
        total_bytes: 0,
        down_bps: 0,
        up_bps: 0,
        ratio: 0.0,
        seed_ratio_limit: 0.0,
        seeded_secs: 0,
        seed_time_limit_secs: 0,
    }
}

#[test]
fn torrents_set_downloads_and_speeds() {
    let snapshot = Snapshot {
        rows: vec![
            row(RowState::Downloading, false),
            row(RowState::Downloading, false),
            row(RowState::Seeding, true),
        ],
        down_bps: 2_000,
        up_bps: 500,
        ..Snapshot::default()
    };
    let mut sidebar = Sidebar::default();
    apply_torrents(&mut sidebar, &snapshot);
    assert_eq!(sidebar.downloads, 2);
    assert_eq!(sidebar.down_bps, 2_000);
    assert_eq!(sidebar.up_bps, 500);
}

#[test]
fn the_window_fits_or_is_maximised() {
    for (w, h, fits) in [
        (1920.0, 1080.0, true),
        (1280.0, 1000.0, true),
        (1536.0, 864.0, false), // Full HD at 125 %
        (1366.0, 768.0, false),
        (1280.0, 999.0, false),
        (1080.0, 1920.0, false), // turned on its side
    ] {
        assert_eq!(super::fits(iced::Size::new(w, h)), fits, "{w}x{h}");
    }
}
