//! The Torrents tab of Search (#199): the query, the order, Download and what is already there.

use iced_test::simulator;
use mimamori_desktop::screen::torrents::{Message, Request, State};
use mimamori_desktop::screen::{Action, Nav, Route, search};
use mimamori_service::app::AppEvent;
use mimamori_service::engine::managed::{RowState, Snapshot, TorrentRow};
use mimamori_service::source::Release;
use mimamori_service::torrents::Category;

fn rel(hash: &str, title: &str, seeders: i64, at: i64) -> Release {
    Release {
        info_hash: hash.into(),
        title: title.into(),
        link: format!("https://nyaa.si/download/{hash}.torrent"),
        size: 1_400_000_000,
        seeders,
        pub_date: Some(at),
        ..Release::default()
    }
}

/// A finished search with two results, the second with more seeders.
fn state() -> State {
    let mut st = State::default();
    assert_eq!(
        st.enter(&Route::Torrents("show".into())),
        Action::Request(Request::Search("show".into(), Category::English))
    );
    st.update(Message::Searched(
        "show".into(),
        Category::English,
        Ok(vec![
            rel("aa", "Newer", 5, 1_798_273_800),
            rel("bb", "Popular", 50, 1_798_000_000),
        ]),
    ));
    st
}

/// Click `label`, feed the messages back, and return the last action.
fn click(st: &mut State, label: &str) -> Action<Request> {
    let mut ui = simulator(st.view());
    ui.click(label).unwrap_or_else(|_| panic!("click {label}"));
    let msgs: Vec<_> = ui.into_messages().collect();
    msgs.into_iter().fold(Action::None, |_, m| st.update(m))
}

fn shows(st: &State, text: &str) -> bool {
    simulator(st.view()).find(text).is_ok()
}

#[test]
fn the_first_download_button_is_the_best_seeded_or_the_newest() {
    let mut st = state();
    let link = |h: &str| {
        Action::Request(Request::Download {
            info_hash: h.into(),
            link: format!("https://nyaa.si/download/{h}.torrent"),
        })
    };
    assert_eq!(click(&mut st, "Download"), link("bb"));
    st.update(Message::PickOrder("Newest first"));
    assert_eq!(click(&mut st, "Download"), link("aa"));
    assert!(shows(&st, "1.4 GB · 5 seeders · 2026-12-26"));
}

#[test]
fn an_added_result_and_one_in_downloads_have_no_button() {
    let mut st = state();
    st.update(Message::Added("aa".into(), Ok(())));
    let row = TorrentRow {
        infohash: "bb".into(),
        name: "Popular".into(),
        series_id: None,
        state: RowState::Downloading,
        finished: false,
        progress: 0.0,
        have_bytes: 0,
        total_bytes: 0,
        down_bps: 0,
        up_bps: 0,
        ratio: 0.0,
        seed_ratio_limit: 0.0,
        seeded_secs: 0,
        seed_time_limit_secs: 0,
    };
    assert!(shows(&st, "In Downloads"));
    assert!(shows(&st, "Download"));
    st.event(&AppEvent::Torrents(Snapshot {
        rows: vec![
            TorrentRow {
                infohash: "aa".into(),
                ..row.clone()
            },
            row,
        ],
        ..Snapshot::default()
    }));
    assert!(!shows(&st, "Download"));
}

#[test]
fn a_failed_add_or_search_says_why() {
    let mut st = state();
    assert_eq!(
        st.update(Message::Added("aa".into(), Err("no space".into()))),
        Action::Say("no space".into())
    );
    assert!(!shows(&st, "In Downloads"));
    st.update(Message::Submit);
    assert_eq!(
        st.update(Message::Searched(
            "show".into(),
            Category::English,
            Err("offline".into())
        )),
        Action::Say("The search failed: offline".into())
    );
}

#[test]
fn a_new_category_searches_again_and_drops_the_old_answer() {
    let mut st = state();
    assert_eq!(
        st.update(Message::PickCategory("Anime, raw")),
        Action::Request(Request::Search("show".into(), Category::Raw))
    );
    st.update(Message::Searched(
        "show".into(),
        Category::English,
        Ok(Vec::new()),
    ));
    assert!(shows(&st, "Newer"));
    st.update(Message::Searched(
        "show".into(),
        Category::Raw,
        Ok(Vec::new()),
    ));
    assert!(shows(&st, "Nothing found."));
}

#[test]
fn the_tabs_lead_to_each_other() {
    assert_eq!(Route::Torrents(String::new()).nav(), Some(Nav::Search));
    let mut st = State::default();
    assert_eq!(click(&mut st, "Anime"), Action::Go(Route::Search));
    let s = search::State::default();
    let mut ui = simulator(s.view());
    ui.click("Torrents").expect("click Torrents");
    assert_eq!(
        ui.into_messages().collect::<Vec<_>>(),
        vec![search::Message::Torrents(String::new())]
    );
}

#[test]
fn typing_on_does_not_leave_the_search_hanging() {
    let mut st = State::default();
    st.enter(&Route::Torrents("show".into()));
    assert!(shows(&st, "Searching…"));
    st.update(Message::Query("shows".into()));
    st.update(Message::Searched(
        "show".into(),
        Category::English,
        Ok(vec![rel("aa", "Found", 5, 0)]),
    ));
    assert!(!shows(&st, "Searching…"));
    assert!(shows(&st, "Found"));
}
