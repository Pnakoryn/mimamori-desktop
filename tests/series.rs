//! The series page (part 1) on fixed data (no service handle).
use iced_test::simulator;
use mimamori_desktop::keys::Shortcut;
use mimamori_desktop::screen::series::{Data, Field, Message, Request, State, score_labels};
use mimamori_desktop::screen::{Action, Route};
use mimamori_service::views::{EpisodeRow, EpisodeState, SeriesPage, YourEntry};
use std::path::PathBuf;

fn page(progress: i64, eps: Option<i64>) -> SeriesPage {
    SeriesPage {
        series_id: 7,
        title: "Frieren".into(),
        romaji: "Sousou no Frieren".into(),
        english: "Frieren: Beyond Journey's End".into(),
        native: String::new(),
        format: "TV".into(),
        episodes: eps,
        season_year: Some(2023),
        airing_status: "FINISHED".into(),
        studio: Some("Madhouse".into()),
        cover: None,
        list_status: "CURRENT".into(),
        progress,
        entry: Some(YourEntry {
            status: "CURRENT".into(),
            progress,
            score: 7.0,
            repeat_count: 0,
            started_at: "2023-09".into(),
            completed_at: String::new(),
            notes: "good".into(),
        }),
        folder: Some(PathBuf::from("/lib/Frieren")),
    }
}

fn on_disk(ep: u32) -> EpisodeRow {
    EpisodeRow {
        ep,
        state: EpisodeState::OnDisk {
            path: PathBuf::from(format!("/lib/Frieren/{ep}.mkv")),
        },
    }
}

fn state(p: SeriesPage, episodes: Vec<EpisodeRow>, fmt: Option<&str>) -> State {
    let mut s = State::default();
    s.enter(&Route::Series(p.series_id));
    s.update(Message::Loaded(Ok(Box::new(Data {
        page: p,
        episodes,
        score_format: fmt.map(String::from),
    }))));
    s
}

#[test]
fn a_late_reload_of_another_series_is_ignored() {
    let mut s = State::default();
    s.enter(&Route::Series(8));
    s.update(Message::Loaded(Ok(Box::new(Data {
        page: page(3, Some(12)),
        episodes: vec![],
        score_format: None,
    }))));
    assert!(!found(&s, "Sousou no Frieren"));
    s.enter(&Route::Series(7));
    s.update(Message::Loaded(Ok(Box::new(Data {
        page: page(3, Some(12)),
        episodes: vec![],
        score_format: None,
    }))));
    assert!(found(&s, "Sousou no Frieren"));
}

fn base() -> State {
    state(page(3, Some(12)), vec![on_disk(4)], Some("POINT_10"))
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

fn edit(a: Action<Request>) -> mimamori_service::listsync::Edit {
    match a {
        Action::Request(Request::Edit { series_id, edit }) => {
            assert_eq!(series_id, 7);
            edit
        }
        other => panic!("not an edit: {other:?}"),
    }
}

#[test]
fn enter_loads_the_series() {
    let mut s = State::default();
    assert_eq!(
        s.enter(&Route::Series(7)),
        Action::Request(Request::Load(7))
    );
}

#[test]
fn header_shows_title_and_line() {
    let s = base();
    assert!(found(&s, "Sousou no Frieren"));
    assert!(found(&s, "Frieren: Beyond Journey's End"));
    assert!(found(&s, "TV · 12 episodes · 2023 · Madhouse"));
    let mut p = page(3, Some(12));
    p.studio = None;
    let s = state(p, vec![], None);
    assert!(found(&s, "TV · 12 episodes · 2023"));
}

#[test]
fn play_the_next_episode_on_disk() {
    let mut s = base();
    assert!(found(&s, "Play episode 4"));
    let want = Action::Request(Request::Play {
        series_id: 7,
        ep: 4,
        title: "Frieren".into(),
    });
    assert_eq!(clicked(&mut s, "Play episode 4"), want);
    assert_eq!(s.shortcut(Shortcut::Enter), want);

    let mut s = state(page(4, Some(12)), vec![on_disk(4)], None);
    assert!(!found(&s, "Play episode 4"));
    assert_eq!(s.shortcut(Shortcut::Enter), Action::None);
}

#[test]
fn plus_and_minus_step_the_progress() {
    let mut s = base();
    assert!(found(&s, "3 / 12"));
    let e = edit(clicked(&mut s, "+"));
    assert_eq!(e.progress, Some(4));
    assert!(e.status.is_none() && e.score.is_none() && e.notes.is_none());
    assert!(e.repeat_count.is_none() && e.started_at.is_none() && e.completed_at.is_none());

    let mut s = base();
    assert_eq!(edit(s.shortcut(Shortcut::Minus)).progress, Some(2));

    let mut s = state(page(12, Some(12)), vec![], None);
    assert_eq!(clicked(&mut s, "+"), Action::None);
}

#[test]
fn score_in_the_account_format() {
    let mut s = base();
    let e = edit(s.update(Message::Score(8.0)));
    assert_eq!(e.score, Some(8.0));
    assert!(e.progress.is_none() && e.notes.is_none());
    assert_eq!(s.update(Message::Score(7.0)), Action::None);

    let mut s = state(page(3, Some(12)), vec![], Some("POINT_100"));
    s.update(Message::ScoreInput("85".into()));
    assert_eq!(edit(s.update(Message::ScoreSubmit)).score, Some(85.0));
    s.update(Message::ScoreInput("150".into()));
    assert_eq!(
        s.update(Message::ScoreSubmit),
        Action::Say("Score must be 0 to 100.".into())
    );
    s.update(Message::ScoreInput("abc".into()));
    assert!(matches!(s.update(Message::ScoreSubmit), Action::Say(_)));

    let mut s = state(page(3, Some(12)), vec![], Some("POINT_10_DECIMAL"));
    s.update(Message::ScoreInput("7.55".into()));
    assert_eq!(edit(s.update(Message::ScoreSubmit)).score, Some(7.6));

    assert_eq!(score_labels("POINT_3"), ["No score", ":(", ":|", ":)"]);
    let mut s = state(page(3, Some(12)), vec![], Some("POINT_3"));
    assert_eq!(edit(s.update(Message::Score(3.0))).score, Some(3.0));
}

#[test]
fn unknown_format_shows_the_stored_score_read_only() {
    let s = state(page(3, Some(12)), vec![], None);
    assert!(found(&s, "7"));
    assert!(found(&s, "Connect to AniList to change the score."));
}

#[test]
fn notes_save_only_when_changed() {
    let mut s = base();
    assert_eq!(s.update(Message::Submit(Field::Notes)), Action::None);
    s.update(Message::Input(Field::Notes, "great".into()));
    let e = edit(s.update(Message::Submit(Field::Notes)));
    assert_eq!(e.notes.as_deref(), Some("great"));
    assert!(e.progress.is_none());
}

#[test]
fn other_fields_and_status() {
    let mut s = base();
    s.update(Message::Input(Field::Rewatches, "2".into()));
    assert_eq!(
        edit(s.update(Message::Submit(Field::Rewatches))).repeat_count,
        Some(2)
    );
    s.update(Message::Input(Field::Finished, "2024-01-02".into()));
    assert_eq!(
        edit(s.update(Message::Submit(Field::Finished)))
            .completed_at
            .as_deref(),
        Some("2024-01-02")
    );
    assert_eq!(s.update(Message::Submit(Field::Started)), Action::None);
    assert_eq!(s.update(Message::Status("CURRENT")), Action::None);
    assert_eq!(
        edit(s.update(Message::Status("COMPLETED")))
            .status
            .as_deref(),
        Some("COMPLETED")
    );
}

#[test]
fn back_folder_and_not_on_list() {
    let mut s = base();
    assert_eq!(clicked(&mut s, "Back"), Action::Back);
    assert_eq!(
        clicked(&mut s, "Open folder"),
        Action::Request(Request::OpenFolder(PathBuf::from("/lib/Frieren")))
    );
    let mut p = page(0, Some(12));
    p.entry = None;
    p.list_status = String::new();
    p.folder = None;
    let s = state(p, vec![], None);
    assert!(!found(&s, "Open folder"));
}

/// The change number of a `Settle` request.
fn settle(a: Action<Request>) -> (Field, u64) {
    match a {
        Action::Request(Request::Settle(f, n)) => (f, n),
        other => panic!("no Settle: {other:?}"),
    }
}

#[test]
fn a_box_saves_once_the_typing_rests() {
    let mut s = base();
    let (f, first) = settle(s.update(Message::Input(Field::Notes, "gre".into())));
    let (_, last) = settle(s.update(Message::Input(Field::Notes, "great".into())));
    assert_eq!(s.update(Message::Settled(f, first)), Action::None);
    let e = edit(s.update(Message::Settled(f, last)));
    assert_eq!(e.notes.as_deref(), Some("great"));
    // Enter saved it already: nothing is left to send.
    let (f, n) = settle(s.update(Message::Input(Field::Rewatches, "3".into())));
    assert_eq!(
        edit(s.update(Message::Submit(Field::Rewatches))).repeat_count,
        Some(3)
    );
    assert_eq!(s.update(Message::Settled(f, n)), Action::None);
}

#[test]
fn half_a_date_waits_for_the_rest() {
    let mut s = base();
    for part in ["2024-0", "2024-13-01"] {
        let (f, n) = settle(s.update(Message::Input(Field::Finished, part.into())));
        assert_eq!(s.update(Message::Settled(f, n)), Action::None, "{part}");
    }
    let (f, n) = settle(s.update(Message::Input(Field::Finished, "2024-01-02".into())));
    assert_eq!(
        edit(s.update(Message::Settled(f, n)))
            .completed_at
            .as_deref(),
        Some("2024-01-02")
    );
}

#[test]
fn a_reload_keeps_what_is_being_typed() {
    let mut s = base();
    s.update(Message::Input(Field::Notes, "half a sent".into()));
    s.update(Message::Loaded(Ok(Box::new(Data {
        page: page(4, Some(12)),
        episodes: vec![],
        score_format: None,
    }))));
    let e = edit(s.update(Message::Submit(Field::Notes)));
    assert_eq!(e.notes.as_deref(), Some("half a sent"));
}

#[test]
fn a_box_left_empty_fills_again() {
    let mut s = base();
    let (f, n) = settle(s.update(Message::Input(Field::Rewatches, String::new())));
    assert_eq!(s.update(Message::Settled(f, n)), Action::None);
    let mut p = page(3, Some(12));
    p.entry.as_mut().expect("an entry").repeat_count = 4;
    s.update(Message::Loaded(Ok(Box::new(Data {
        page: p,
        episodes: vec![],
        score_format: None,
    }))));
    // The box holds the stored count, so Enter has nothing to save.
    assert_eq!(s.update(Message::Submit(Field::Rewatches)), Action::None);
}

#[test]
fn opening_another_series_saves_what_was_typed() {
    let mut s = base();
    s.update(Message::Input(Field::Notes, "great".into()));
    s.update(Message::Input(Field::Finished, "2024-0".into()));
    let Action::Request(Request::SaveAndLoad {
        series_id,
        edit,
        load,
    }) = s.enter(&Route::Series(8))
    else {
        panic!("nothing saved");
    };
    assert_eq!((series_id, load), (7, 8));
    assert_eq!(edit.notes.as_deref(), Some("great"));
    assert_eq!(edit.completed_at, None, "half a date is not sent");
    // Nothing is left for the next one.
    assert_eq!(
        s.enter(&Route::Series(7)),
        Action::Request(Request::Load(7))
    );
}
