//! Draws every screen with sample data into PNG files, to look at next to the mockups in
//! `docs/ui/`. It checks nothing, so it only runs when asked:
//! `SHOTS=<empty folder> cargo test --test render -- --ignored`, with `WIDTH=640` for half of a
//! tiled window.

use std::path::{Path, PathBuf};

use iced::widget::{Space, container};
use iced::{Background, Color, Element, Length, Settings, Size, gradient};
use iced_test::simulator::Simulator;
use mimamori_core::recognition::Match;
use mimamori_core::release::Info;
use mimamori_core::rules::Verdict;
use mimamori_core::season::Season;
use mimamori_desktop::finder;
use mimamori_desktop::frame::{self, Sidebar};
use mimamori_desktop::screen::{
    Nav, Route, downloads, list, releases, search, seasons, series, settings, setup, torrents,
    up_next,
};
use mimamori_desktop::theme;
use mimamori_service::app::AppEvent;
use mimamori_service::app_settings::{AppSettings, PlayerKind, SourceKind};
use mimamori_service::engine::managed::{RowState, Snapshot, TorrentRow};
use mimamori_service::planner::manual::{Hit, ManualResult, Relation};
use mimamori_service::source::Release;
use mimamori_service::store::LibraryRoot;
use mimamori_service::torrents::Category;
use mimamori_service::update::Newer;
use mimamori_service::views::{
    AskItem, EpisodeRow, EpisodeState, ListRow, ListTab, PickSummary, SeriesNames, SeriesPage,
    UpNextItem, YourEntry,
};

const WINDOW: Size = Size::new(1280.0, 900.0);

#[derive(Clone, Debug)]
struct Click;

fn save(dir: &Path, name: &str, size: Size, el: Element<'_, Click>) {
    let mut ui = Simulator::with_size(Settings::default(), size, el);
    // Covers are read on another thread: the first drawing only asks for them.
    let _ = ui.snapshot(&theme::theme()).expect("snapshot");
    std::thread::sleep(std::time::Duration::from_millis(300));
    ui.snapshot(&theme::theme())
        .expect("snapshot")
        .matches_image(dir.join(name))
        .expect("write the image");
}

fn screen(dir: &Path, name: &str, nav: Nav, message: &str, content: Element<'_, Click>) {
    let side = Sidebar {
        current: Some(nav),
        up_next: 6,
        downloads: 2,
        down_bps: 10_900_000,
        up_bps: 925_000,
        sync: "AniList: synced 2 min ago".into(),
        update: String::new(),
    };
    let el = frame::view(&side, |_| Click, content, message);
    let width = std::env::var("WIDTH").map_or(WINDOW.width, |w| w.parse().expect("WIDTH"));
    save(dir, name, Size::new(width, WINDOW.height), el);
}

/// A made-up cover, as in the mockups; the file `snapshot` writes (it adds the renderer's name).
fn cover(dir: &Path, name: &str, from: u32, to: u32) -> PathBuf {
    let rgb = |c: u32| {
        let [_, r, g, b] = c.to_be_bytes();
        Color::from_rgb8(r, g, b)
    };
    let fill = gradient::Linear::new(std::f32::consts::PI)
        .add_stop(0.0, rgb(from))
        .add_stop(1.0, rgb(to));
    let el = container(Space::new().width(Length::Fill).height(Length::Fill))
        .style(move |_| container::Style {
            background: Some(Background::Gradient(fill.into())),
            ..container::Style::default()
        })
        .into();
    save(dir, name, Size::new(230.0, 325.0), el);
    std::fs::read_dir(dir)
        .expect("read the folder")
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .is_some_and(|f| f.to_string_lossy().starts_with(&format!("{name}-")))
        })
        .expect("the cover")
}

fn torrent(name: &str, series_id: Option<i64>, state: RowState, finished: bool) -> TorrentRow {
    TorrentRow {
        infohash: name.to_lowercase(),
        name: name.into(),
        series_id,
        state,
        finished,
        progress: 0.42,
        have_bytes: 588_000_000,
        total_bytes: 1_400_000_000,
        down_bps: 8_200_000,
        up_bps: 310_000,
        ratio: 0.31,
        seed_ratio_limit: 1.0,
        seeded_secs: 0,
        seed_time_limit_secs: 0,
    }
}

fn release(hash: &str, title: &str, seeders: i64, size: i64) -> Release {
    Release {
        info_hash: hash.into(),
        title: title.into(),
        seeders,
        size,
        trusted: seeders > 100,
        pub_date: Some(1_798_000_000),
        ..Release::default()
    }
}

fn hit(title: &str, accepted: bool, rank: u32, reason: &str) -> Hit {
    Hit {
        release: release(title, title, 1204, 1_400_000_000),
        info: Info::default(),
        matched: Match::default(),
        sources: vec!["nyaa".into()],
        relation: Relation::Series,
        other_id: 0,
        other_title: String::new(),
        accepted,
        rank,
        of: 2,
        verdict: if accepted {
            Verdict::Picked
        } else {
            Verdict::Rejected
        },
        reasons: vec![reason.into()],
        episodes: vec![9],
        name_episodes: vec![9],
        batch: false,
        have: Vec::new(),
        held: Vec::new(),
        tracked: None,
        not_locked_group: false,
    }
}

fn up_next_and_list(dir: &Path, covers: &[PathBuf]) {
    let ready = |id: i64, title: &str, next_ep, on_disk| UpNextItem {
        series_id: id,
        title: title.into(),
        cover: Some(covers[usize::try_from(id).expect("id") % covers.len()].clone()),
        next_ep,
        on_disk,
    };
    let ask = |id: i64, title: &str, ep: u32| AskItem {
        approval_id: id,
        series_id: id,
        series_title: title.into(),
        ep_from: Some(ep),
        ep_to: Some(ep),
        release_title: format!("[SubsPlease] {title} - 09 (1080p) [A1B2C3D4].mkv"),
        why: vec!["1080p".into(), "your preferred group SubsPlease".into()],
        size: 1_400_000_000,
        cover: Some(covers[0].clone()),
    };
    let mut st = up_next::State::default();
    st.update(up_next::Message::Loaded(Ok(up_next::Data {
        ready: vec![
            ready(0, "Sousou no Frieren", 7, 2),
            ready(1, "Kusuriya no Hitorigoto", 11, 1),
            ready(2, "Dungeon Meshi", 4, 6),
        ],
        asks: vec![ask(1, "Sousou no Frieren", 9), ask(2, "Spy x Family", 3)],
        ask_mode: true,
    })));
    screen(dir, "up-next", Nav::UpNext, "", st.view().map(|_| Click));

    let row = |id: i64, romaji: &str, progress, episodes, new_on_disk| ListRow {
        series_id: id,
        romaji: romaji.into(),
        english: String::new(),
        cover: Some(covers[usize::try_from(id).expect("id") % covers.len()].clone()),
        progress,
        episodes: Some(episodes),
        score: 8.0,
        format: "TV".into(),
        season: Some(2026),
        new_on_disk,
    };
    let mut st = list::State::default();
    st.update(list::Message::Loaded(Ok(vec![(
        ListTab::Watching,
        vec![
            row(0, "Sousou no Frieren", 6, 28, 2),
            row(1, "Kusuriya no Hitorigoto", 10, 24, 1),
            row(2, "Spy x Family", 2, 13, 0),
        ],
    )])));
    let msg = "Sousou no Frieren: progress 6.";
    screen(dir, "anime-list", Nav::List, msg, st.view().map(|_| Click));
    st.update(list::Message::ShowCovers(true));
    screen(dir, "grid", Nav::List, "", st.view().map(|_| Click));
}

fn series_and_releases(dir: &Path, covers: &[PathBuf]) {
    let ep = |ep, state| EpisodeRow { ep, state };
    let pick = PickSummary {
        approval_id: 1,
        title: "[SubsPlease] Sousou no Frieren - 09 (1080p) [A1B2C3D4].mkv".into(),
        size: 1_400_000_000,
        seeders: 1204,
        reasons: vec![],
        infohash: "a".into(),
    };
    let mut st = series::State::default();
    st.enter(&Route::Series(7));
    st.update(series::Message::Loaded(Ok(Box::new(series::Data {
        page: SeriesPage {
            series_id: 7,
            title: "Sousou no Frieren".into(),
            romaji: "Sousou no Frieren".into(),
            english: "Frieren: Beyond Journey's End".into(),
            native: "葬送のフリーレン".into(),
            format: "TV".into(),
            episodes: Some(28),
            season_year: Some(2026),
            airing_status: "RELEASING".into(),
            studio: Some("Madhouse".into()),
            cover: Some(covers[0].clone()),
            list_status: "CURRENT".into(),
            progress: 6,
            entry: Some(YourEntry {
                status: "CURRENT".into(),
                progress: 6,
                score: 9.0,
                repeat_count: 0,
                started_at: "2026-10-03".into(),
                completed_at: String::new(),
                notes: String::new(),
            }),
            folder: Some(PathBuf::from("/home/yui/Videos/Anime/Sousou no Frieren")),
        },
        episodes: vec![
            ep(5, EpisodeState::Watched),
            ep(6, EpisodeState::Watched),
            ep(7, EpisodeState::OnDisk { path: "/7".into() }),
            ep(8, EpisodeState::Downloading { progress: 0.42 }),
            ep(9, EpisodeState::Released { pick: Some(pick) }),
            ep(10, EpisodeState::Airs { at: 1_798_273_800 }),
        ],
        score_format: Some("POINT_10".into()),
    }))));
    screen(dir, "detail", Nav::List, "", st.view().map(|_| Click));

    let mut st = releases::State::default();
    let route = Route::Releases {
        series_id: 7,
        ep: 9,
    };
    st.enter(&route);
    let found = ManualResult {
        series_id: 7,
        series_title: "Sousou no Frieren".into(),
        at: None,
        text: String::new(),
        queries: Vec::new(),
        errors: Vec::new(),
        hits: vec![
            hit(
                "[SubsPlease] Sousou no Frieren - 09 (1080p)",
                true,
                1,
                "1080p",
            ),
            hit(
                "[Erai-raws] Sousou no Frieren - 09 [1080p]",
                true,
                2,
                "1080p",
            ),
            hit(
                "[Mini] Sousou no Frieren - 09 [x265]",
                false,
                0,
                "re-encode",
            ),
        ],
    };
    st.update(releases::Message::Loaded(Ok(releases::split(found, 9))));
    screen(dir, "releases", Nav::List, "", st.view().map(|_| Click));
}

fn browse(dir: &Path, covers: &[PathBuf]) {
    let fall = Season {
        name: "FALL".into(),
        year: 2026,
    };
    let titles = [
        "Sousou no Frieren S2",
        "Kusuriya no Hitorigoto S3",
        "Hoshi no Umi",
    ];
    let ids = || (1_i64..).zip(titles);
    let paths = || ids().map(|(id, _)| (id, covers[usize::try_from(id).expect("id") - 1].clone()));
    let status = |id| if id == 3 { "" } else { "CURRENT" };
    let mut st = seasons::State::at(fall.clone());
    let cards = ids()
        .map(|(id, title)| seasons::Card {
            anilist_id: id,
            series_id: 0,
            title: title.into(),
            format: "TV".into(),
            episodes: 28,
            studio: "Madhouse".into(),
            status: status(id).into(),
            cover_url: String::new(),
        })
        .collect();
    st.update(seasons::Message::Loaded(fall, Ok(cards)));
    st.update(seasons::Message::CoversDone(paths().collect()));
    screen(dir, "seasons", Nav::Seasons, "", st.view().map(|_| Click));

    let mut st = search::State::default();
    st.update(search::Message::Query("frieren".into()));
    let hits = ids()
        .map(|(id, title)| search::Hit {
            anilist_id: id,
            title: title.into(),
            format: "TV".into(),
            episodes: 28,
            year: 2026,
            studio: "Madhouse".into(),
            status: status(id).into(),
            cover_url: String::new(),
        })
        .collect();
    st.update(search::Message::Searched("frieren".into(), Ok(hits)));
    st.update(search::Message::CoversLoaded(paths().collect()));
    screen(dir, "search", Nav::Search, "", st.view().map(|_| Click));

    let mut st = torrents::State::default();
    st.update(torrents::Message::Query("frieren".into()));
    st.update(torrents::Message::Submit);
    let results = vec![
        release(
            "a",
            "[SubsPlease] Sousou no Frieren - 28 (1080p) [ABCDEF12].mkv",
            412,
            1_400_000_000,
        ),
        release(
            "b",
            "[Erai-raws] Sousou no Frieren 2nd Season [1080p CR WEBRip HEVC AAC][MultiSub] (unofficial batch)",
            41,
            7_086_000_000,
        ),
        release(
            "c",
            "[Group] 葬送のフリーレン - 01 [720p].mkv",
            1,
            350_000_000,
        ),
    ];
    st.update(torrents::Message::Searched(
        "frieren".into(),
        Category::English,
        Ok(results),
    ));
    st.update(torrents::Message::Added("a".into(), Ok(())));
    let msg = "Added to Downloads.";
    screen(dir, "torrents", Nav::Search, msg, st.view().map(|_| Click));
}

/// The finder over the settings.
fn finders(dir: &Path, st: &settings::State) {
    for (name, query) in [
        ("finder", ""),
        ("finder-found", "fr"),
        ("finder-none", "zzz"),
    ] {
        let mut f = finder::State::new(finder::everywhere(false).into());
        let series = |id, title: &str, other: &str, status: &str| {
            finder::Entry::series(SeriesNames {
                series_id: id,
                title: title.into(),
                others: vec![other.into()],
                list_status: status.into(),
            })
        };
        f.update(finder::Message::Loaded(Ok(vec![
            series(
                1,
                "Sousou no Frieren",
                "Frieren: Beyond Journey's End",
                "CURRENT",
            ),
            series(
                2,
                "Tensei Shitara Slime Datta Ken: Guren no Kizuna-hen, the Movie",
                "Free",
                "PLANNING",
            ),
            series(
                3,
                "Kimetsu no Yaiba",
                "Demon Slayer: Front of the Infinity Castle and the Rest",
                "",
            ),
        ])));
        f.update(finder::Message::Input(query.into()));
        let side = Sidebar {
            current: Some(Nav::Settings),
            ..Sidebar::default()
        };
        let page = frame::view(&side, |_| Click, st.view().map(|_| Click), "");
        let width = std::env::var("WIDTH").map_or(WINDOW.width, |w| w.parse().expect("WIDTH"));
        let el = iced::widget::stack![page, f.view().map(|_| Click)].into();
        save(dir, name, Size::new(width, WINDOW.height), el);
    }
}

fn the_rest(dir: &Path) {
    let mut st = downloads::State::default();
    st.update(downloads::Message::Loaded(Ok([(
        1,
        "Sousou no Frieren".to_owned(),
    )]
    .into())));
    let rows = vec![
        torrent(
            "[SubsPlease] Sousou no Frieren - 09 (1080p) [A1B2C3D4].mkv",
            Some(1),
            RowState::Downloading,
            false,
        ),
        torrent("Sintel", None, RowState::Paused, false),
        torrent(
            "[SubsPlease] Sousou no Frieren - 08 (1080p) [B2C3D4E5].mkv",
            Some(1),
            RowState::Seeding,
            true,
        ),
    ];
    let remove = rows[2].infohash.clone();
    st.event(&AppEvent::Torrents(Snapshot {
        rows,
        down_bps: 10_900_000,
        up_bps: 925_000,
        up_limit: Some(2_000_000),
        ..Snapshot::default()
    }));
    st.update(downloads::Message::Remove(remove));
    screen(
        dir,
        "downloads",
        Nav::Downloads,
        "",
        st.view().map(|_| Click),
    );

    let mut st = settings::State::default();
    let app = AppSettings {
        player: None,
        sources: vec![SourceKind::Nyaa, SourceKind::SubsPlease],
        resolution: "1080p".into(),
        notify: true,
        tray: true,
        setup_done: true,
        update_check: true,
    };
    st.update(settings::Message::Loaded(Ok(settings::Data {
        account: Some("yui".into()),
        client_id: None,
        expires_in: Some(9 * 86_400),
        roots: vec![
            LibraryRoot {
                id: 1,
                path: "/home/yui/Videos/Anime".into(),
            },
            LibraryRoot {
                id: 2,
                path: "/mnt/nas/anime".into(),
            },
        ],
        download_root: Some(1),
        app: app.clone(),
        found_player: None,
    })));
    st.update(settings::Message::LoadedExtra(settings::Extra::default()));
    st.newer = Some(Newer {
        version: "0.2.0".into(),
        url: "https://example.org".into(),
        notes: "- Faster scans.\n- Fixes for the tray.".into(),
    });
    let side = Sidebar {
        current: Some(Nav::Settings),
        update: "0.2.0".into(),
        ..Sidebar::default()
    };
    let content = st.view().map(|_| Click);
    let el = frame::view(&side, |_| Click, content, "");
    save(dir, "settings", Size::new(1280.0, 1900.0), el);
    st.mark(Some("Resolution"));
    screen(
        dir,
        "settings-marked",
        Nav::Settings,
        "",
        st.view().map(|_| Click),
    );
    st.mark(None);
    finders(dir, &st);

    st.update(settings::Message::Loaded(Ok(settings::Data {
        account: None,
        client_id: Some(1234),
        expires_in: None,
        roots: vec![],
        download_root: None,
        app,
        found_player: None,
    })));
    save(dir, "settings-login", WINDOW, st.view().map(|_| Click));
}

fn first_run(dir: &Path) {
    let mut st = setup::State::default();
    st.update(setup::Message::Loaded(Ok(setup::Data {
        account: None,
        client_id: None,
        folder: Some("/home/yui/Videos/Anime".into()),
    })));
    save(dir, "first-run-1", WINDOW, st.view().map(|_| Click));
    st.update(setup::Message::Skip);
    save(dir, "first-run-2", WINDOW, st.view().map(|_| Click));
    st.update(setup::Message::Next);
    st.update(setup::Message::Counted(Ok(12)));
    st.update(setup::Message::Players(vec![(
        PlayerKind::Mpv,
        Some("/usr/bin/mpv".into()),
    )]));
    save(dir, "first-run-3", WINDOW, st.view().map(|_| Click));
}

#[test]
#[ignore = "writes images; see the top of the file"]
fn every_screen() {
    let dir = PathBuf::from(std::env::var("SHOTS").expect("SHOTS: an empty folder"));
    std::fs::create_dir_all(&dir).expect("folder");
    let covers = [
        cover(&dir, "cover-a", 0x00de_3f3c, 0x006a_6a1c),
        cover(&dir, "cover-b", 0x00db_a03a, 0x003a_6a1c),
        cover(&dir, "cover-c", 0x003f_dfc4, 0x001f_2a6a),
    ];
    up_next_and_list(&dir, &covers);
    series_and_releases(&dir, &covers);
    browse(&dir, &covers);
    the_rest(&dir);
    first_run(&dir);
}
