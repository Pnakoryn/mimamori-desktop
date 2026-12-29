//! The series page's episode rows on fixed data (no service handle).
use iced_test::simulator;
use jiff::tz::TimeZone;
use mimamori_desktop::screen::series::{Data, Message, Request, State};
use mimamori_desktop::screen::{Action, Route};
use mimamori_service::views::{EpisodeRow, EpisodeState, PickSummary, SeriesPage};
use std::path::PathBuf;

fn page() -> SeriesPage {
    SeriesPage {
        series_id: 7,
        title: "Frieren".into(),
        romaji: "Sousou no Frieren".into(),
        english: String::new(),
        native: String::new(),
        format: "TV".into(),
        episodes: Some(12),
        season_year: Some(2023),
        airing_status: "RELEASING".into(),
        studio: None,
        cover: None,
        list_status: "CURRENT".into(),
        progress: 0,
        entry: None,
        folder: None,
    }
}

fn row(ep: u32, state: EpisodeState) -> EpisodeRow {
    EpisodeRow { ep, state }
}

fn base() -> State {
    let pick = PickSummary {
        approval_id: 41,
        title: "Pick A".into(),
        size: 1_400_000_000,
        seeders: 1204,
        reasons: vec![],
        infohash: "abc".into(),
    };
    let mut s = State::default();
    s.set_time_zone(TimeZone::UTC);
    s.enter(&Route::Series(7));
    s.update(Message::Loaded(Ok(Box::new(Data {
        page: page(),
        episodes: vec![
            row(1, EpisodeState::Watched),
            row(
                2,
                EpisodeState::OnDisk {
                    path: PathBuf::from("/lib/2.mkv"),
                },
            ),
            row(3, EpisodeState::Released { pick: Some(pick) }),
            row(4, EpisodeState::Downloading { progress: 0.42 }),
            row(5, EpisodeState::Airs { at: 1_798_273_800 }),
        ],
        score_format: None,
    }))));
    s
}

fn found(s: &State, t: &str) -> bool {
    simulator(s.view()).find(t).is_ok()
}

fn clicked(s: &mut State, label: &str) -> Action<Request> {
    let mut ui = simulator(s.view());
    ui.click(label).unwrap();
    let msgs: Vec<_> = ui.into_messages().collect();
    assert!(!msgs.is_empty(), "no message from {label}");
    let mut last = Action::None;
    for m in msgs {
        last = s.update(m);
    }
    last
}

#[test]
fn rows_show_their_state_in_words() {
    let s = base();
    for t in [
        "Episodes",
        "Episode 5",
        "Watched",
        "On disk",
        "Released",
        "Downloading 42 %",
        "Airs Sat 08:30",
        "Pick A",
        "1.4 GB",
        "1204 seeders",
    ] {
        assert!(found(&s, t), "missing {t}");
    }
}

#[test]
fn download_approves_the_pick() {
    let mut s = base();
    assert_eq!(
        clicked(&mut s, "Download"),
        Action::Request(Request::Download {
            series_id: 7,
            approval_id: 41,
            title: "Pick A".into()
        })
    );
}

#[test]
fn other_releases_opens_the_release_list() {
    let mut s = base();
    assert_eq!(
        clicked(&mut s, "Other releases"),
        Action::Go(Route::Releases {
            series_id: 7,
            ep: 3
        })
    );
}

#[test]
fn skip_episode_skips_it() {
    let mut s = base();
    assert_eq!(
        clicked(&mut s, "Skip episode"),
        Action::Request(Request::Skip {
            series_id: 7,
            ep: 3
        })
    );
}

#[test]
fn play_on_a_row_plays_that_episode() {
    let mut s = base();
    assert_eq!(
        clicked(&mut s, "Play"),
        Action::Request(Request::Play {
            series_id: 7,
            ep: 2,
            title: "Frieren".into()
        })
    );
}

/// The page with one episode in `state`.
fn only(state: EpisodeState) -> State {
    let mut s = State::default();
    s.enter(&Route::Series(7));
    s.update(Message::Loaded(Ok(Box::new(Data {
        page: page(),
        episodes: vec![row(4, state)],
        score_format: None,
    }))));
    s
}

#[test]
fn the_rows_without_a_pick_say_their_state() {
    let s = only(EpisodeState::NotWanted);
    assert!(found(&s, "Not wanted") && !found(&s, "Other releases"));
    let s = only(EpisodeState::Unknown);
    assert!(found(&s, "Not known yet") && !found(&s, "Other releases"));
    let s = only(EpisodeState::Released { pick: None });
    assert!(found(&s, "Released") && !found(&s, "Download"));
    assert!(found(&s, "Other releases") && found(&s, "Skip episode"));
}
