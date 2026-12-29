//! The screens in half of a tiled 1280 px window: 640 px, which leaves the page about 380.

use iced::{Element, Settings, Size};
use iced_test::simulator::Simulator;
use mimamori_core::recognition::Match;
use mimamori_core::release::Info;
use mimamori_core::rules::Verdict;
use mimamori_desktop::frame::{self, Sidebar};
use mimamori_desktop::screen::{
    Route, downloads, list, releases, search, series, settings, torrents, up_next,
};
use mimamori_service::app::AppEvent;
use mimamori_service::app_settings::{AppSettings, SourceKind};
use mimamori_service::engine::managed::{RowState, Snapshot, TorrentRow};
use mimamori_service::planner::manual::{Hit, Relation};
use mimamori_service::source::Release;
use mimamori_service::store::LibraryRoot;
use mimamori_service::torrents::Category;
use mimamori_service::views::{AskItem, EpisodeRow, EpisodeState, ListRow, ListTab, SeriesPage};

const WINDOW: Size = Size::new(640.0, 800.0);

/// Every text is on the page, on one line and not cut off at the right edge.
fn fits<M: Clone + 'static>(page: Element<'_, M>, texts: &[&str]) {
    let side = Sidebar::default();
    let el = frame::view(&side, |_| (), page.map(|_| ()), "");
    let mut ui = Simulator::with_size(Settings::default(), WINDOW, el);
    for t in texts {
        let b = ui.find(*t).unwrap_or_else(|_| panic!("no {t}")).bounds();
        assert!(b.x + b.width <= WINDOW.width, "{t} is cut off: {b:?}");
        assert!((10.0..34.0).contains(&b.height), "{t} is squeezed: {b:?}");
        assert!(b.width > 20.0, "{t} has no room: {b:?}");
    }
}

#[test]
fn the_anime_list_keeps_titles_and_tabs() {
    let mut st = list::State::default();
    let row = ListRow {
        series_id: 1,
        romaji: "Sousou no Frieren".into(),
        english: String::new(),
        cover: None,
        progress: 6,
        episodes: Some(28),
        score: 8.0,
        format: "TV".into(),
        season: Some(2026),
        new_on_disk: 2,
    };
    let rows = vec![(ListTab::Watching, vec![row])];
    st.update(list::Message::Loaded(Ok(rows)));
    let texts = [
        "Sousou no Frieren",
        "2 new on disk",
        "6 / 28",
        "Dropped 0",
        "Table",
        "Covers",
    ];
    fits(st.view(), &texts);
}

#[test]
fn the_series_page_keeps_its_title_and_buttons() {
    let mut st = series::State::default();
    st.enter(&Route::Series(7));
    st.update(series::Message::Loaded(Ok(Box::new(series::Data {
        page: SeriesPage {
            series_id: 7,
            title: "Frieren".into(),
            romaji: "Frieren".into(),
            english: String::new(),
            native: String::new(),
            format: "TV".into(),
            episodes: Some(24),
            season_year: Some(2024),
            airing_status: "FINISHED".into(),
            studio: None,
            cover: None,
            list_status: "CURRENT".into(),
            progress: 6,
            entry: None,
            folder: Some("/a".into()),
        },
        episodes: vec![EpisodeRow {
            ep: 7,
            state: EpisodeState::OnDisk { path: "/7".into() },
        }],
        score_format: None,
    }))));
    let texts = [
        "Frieren",
        "Progress",
        "Play episode 7",
        "Open folder",
        "Your entry",
        "Rewatches",
        "Finished",
    ];
    fits(st.view(), &texts);
}

#[test]
fn a_download_keeps_its_name_and_buttons() {
    let mut st = downloads::State::default();
    let row = TorrentRow {
        infohash: "a".into(),
        name: "Sintel".into(),
        series_id: None,
        state: RowState::Downloading,
        finished: false,
        progress: 0.42,
        have_bytes: 42,
        total_bytes: 100,
        down_bps: 0,
        up_bps: 0,
        ratio: 0.0,
        seed_ratio_limit: 1.0,
        seeded_secs: 0,
        seed_time_limit_secs: 0,
    };
    st.event(&AppEvent::Torrents(Snapshot {
        rows: vec![row],
        ..Snapshot::default()
    }));
    let texts = ["Sintel", "Pause", "Open folder", "Remove", "Pause all"];
    fits(st.view(), &texts);
    st.update(downloads::Message::Remove("a".into()));
    let texts = [
        "Remove this torrent?",
        "Keep the files",
        "Delete the files",
        "Cancel",
    ];
    fits(st.view(), &texts);
}

#[test]
fn a_release_to_ok_keeps_its_buttons() {
    let mut st = up_next::State::default();
    let ask = AskItem {
        approval_id: 1,
        series_id: 1,
        series_title: "Frieren".into(),
        ep_from: Some(9),
        ep_to: Some(9),
        release_title: "[SubsPlease] Frieren - 09".into(),
        why: vec!["1080p".into()],
        size: 1_400_000_000,
        cover: None,
    };
    st.update(up_next::Message::Loaded(Ok(up_next::Data {
        ready: Vec::new(),
        asks: vec![ask],
        ask_mode: true,
    })));
    let texts = ["Download", "Other releases", "Not this one"];
    fits(st.view(), &texts);
}

fn release(title: &str) -> Release {
    Release {
        info_hash: "aa".into(),
        title: title.into(),
        link: "https://nyaa.si/download/1.torrent".into(),
        size: 1_400_000_000,
        seeders: 12,
        ..Release::default()
    }
}

#[test]
fn settings_keep_the_folder_buttons() {
    let mut st = settings::State::default();
    let root = |id, path: &str| LibraryRoot {
        id,
        path: path.into(),
    };
    st.update(settings::Message::Loaded(Ok(settings::Data {
        account: Some("yui".into()),
        client_id: None,
        expires_in: None,
        roots: vec![root(1, "/home/yui/Videos/Anime"), root(2, "/mnt/old")],
        download_root: Some(1),
        app: AppSettings {
            player: None,
            sources: vec![SourceKind::Nyaa],
            resolution: "1080p".into(),
            notify: true,
            tray: true,
            setup_done: true,
            update_check: true,
        },
        found_player: None,
    })));
    let texts = [
        "/home/yui/Videos/Anime",
        "Log out",
        "Change…",
        "Remove",
        "Add folder…",
    ];
    fits(st.view(), &texts);
}

#[test]
fn the_login_fits_in_settings() {
    let mut st = settings::State::default();
    let root = |id, path: &str| LibraryRoot {
        id,
        path: path.into(),
    };
    st.update(settings::Message::Loaded(Ok(settings::Data {
        account: None,
        client_id: None,
        expires_in: None,
        roots: vec![root(1, "/home/yui/Videos/Anime"), root(2, "/mnt/old")],
        download_root: Some(1),
        app: AppSettings {
            player: None,
            sources: vec![SourceKind::Nyaa],
            resolution: "1080p".into(),
            notify: true,
            tray: true,
            setup_done: true,
            update_check: true,
        },
        found_player: None,
    })));
    let texts = [
        "Open AniList's developer page",
        "http://127.0.0.1:47920/anilist",
        "Copy",
        "Log in with AniList",
    ];
    fits(st.view(), &texts);
}

#[test]
fn an_anime_found_keeps_its_title_and_button() {
    let mut st = search::State::default();
    st.update(search::Message::Query("frieren".into()));
    let hit = search::Hit {
        anilist_id: 1,
        title: "Sousou no Frieren".into(),
        format: "TV".into(),
        episodes: 28,
        year: 2023,
        studio: "MADHOUSE".into(),
        status: String::new(),
        cover_url: String::new(),
    };
    st.update(search::Message::Searched("frieren".into(), Ok(vec![hit])));
    fits(st.view(), &["Sousou no Frieren", "Add to Planning"]);
}

#[test]
fn a_torrent_found_keeps_its_title_and_button() {
    let mut st = torrents::State::default();
    st.enter(&Route::Torrents("sintel".into()));
    st.update(torrents::Message::Searched(
        "sintel".into(),
        Category::English,
        Ok(vec![release("Sintel 1080p")]),
    ));
    fits(st.view(), &["Sintel 1080p", "Download"]);
}

#[test]
fn a_release_keeps_its_title_and_button() {
    let mut st = releases::State::default();
    st.enter(&Route::Releases {
        series_id: 5,
        ep: 3,
    });
    let hit = |title: &str, accepted| Hit {
        release: release(title),
        info: Info::default(),
        matched: Match::default(),
        sources: vec!["nyaa".into()],
        relation: Relation::Series,
        other_id: 0,
        other_title: String::new(),
        accepted,
        rank: 1,
        of: 1,
        verdict: if accepted {
            Verdict::Picked
        } else {
            Verdict::Rejected
        },
        reasons: vec!["1080p".into()],
        episodes: vec![3],
        name_episodes: vec![3],
        batch: false,
        have: Vec::new(),
        held: Vec::new(),
        tracked: None,
        not_locked_group: false,
    };
    st.update(releases::Message::Loaded(Ok(releases::Loaded {
        series_title: "Frieren".into(),
        ranked: vec![hit("Frieren - 03", true)],
        left_out: vec![hit("Frieren - 03 HEVC", false)],
        errors: Vec::new(),
    })));
    let texts = [
        "Frieren - 03",
        "Download",
        "Frieren - 03 HEVC",
        "Download anyway",
    ];
    fits(st.view(), &texts);
}
