//! The Anime list screen on fixed rows (no service handle).
use iced_test::simulator;
use mimamori_desktop::screen::Action;
use mimamori_desktop::screen::Route;
use mimamori_desktop::screen::list::{Message, Request, State};
use mimamori_service::views::{ListRow, ListTab};

fn row(id: i64, romaji: &str, english: &str, progress: i64, eps: Option<i64>) -> ListRow {
    ListRow {
        series_id: id,
        romaji: romaji.into(),
        english: english.into(),
        cover: None,
        progress,
        episodes: eps,
        score: 0.0,
        format: "TV".into(),
        season: Some(2024),
        new_on_disk: 0,
    }
}

fn state(rows: Vec<(ListTab, Vec<ListRow>)>) -> State {
    let mut s = State::default();
    s.update(Message::Loaded(Ok(rows)));
    s
}

fn base() -> State {
    state(vec![
        (
            ListTab::Watching,
            vec![
                row(1, "Sousou no Frieren", "Frieren: Beyond", 11, Some(12)),
                row(2, "Alpha Show", "", 12, Some(12)),
                row(3, "Beta Show", "", 0, None),
            ],
        ),
        (
            ListTab::Planning,
            vec![row(4, "Delta Show", "", 0, Some(5))],
        ),
    ])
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
fn tabs_show_counts_and_rows() {
    let s = base();
    assert!(found(&s, "Watching 3"));
    assert!(found(&s, "Planning 1"));
    for t in ["Sousou no Frieren", "Alpha Show", "Beta Show"] {
        assert!(found(&s, t), "{t}");
    }
    assert!(!found(&s, "Delta Show"));
}

#[test]
fn filter_matches_both_titles_ignoring_case() {
    let mut s = base();
    s.update(Message::Filter("frie".into()));
    assert!(found(&s, "Sousou no Frieren"));
    assert!(!found(&s, "Alpha Show"));
    s.update(Message::Filter("BEYOND".into()));
    assert!(found(&s, "Sousou no Frieren"));
    s.update(Message::Filter("zzz".into()));
    assert!(found(&s, "Nothing here."));
    s.update(Message::Filter(String::new()));
    assert!(found(&s, "Alpha Show") && found(&s, "Beta Show"));
}

#[test]
fn new_on_disk_shows_only_when_positive() {
    let mut r = row(1, "Alpha Show", "", 1, Some(12));
    r.new_on_disk = 2;
    let s = state(vec![(ListTab::Watching, vec![r])]);
    assert!(found(&s, "2 new on disk"));
    let s = state(vec![(
        ListTab::Watching,
        vec![row(1, "Alpha Show", "", 1, None)],
    )]);
    assert!(!found(&s, "0 new on disk"));
}

#[test]
fn plus_and_minus_respect_bounds() {
    let mut s = state(vec![(
        ListTab::Watching,
        vec![row(1, "Alpha Show", "", 11, Some(12))],
    )]);
    assert_eq!(
        clicked(&mut s, "+"),
        Action::Request(Request::Progress {
            series_id: 1,
            progress: 12
        })
    );
    assert!(found(&s, "12 / 12"));
    assert_eq!(
        s.update(Message::Step {
            series_id: 1,
            delta: 1
        }),
        Action::None
    );

    let mut s = state(vec![(
        ListTab::Watching,
        vec![row(1, "Alpha Show", "", 0, None)],
    )]);
    assert!(found(&s, "0 / ?"));
    assert_eq!(clicked(&mut s, "−"), Action::None);
}

#[test]
fn title_opens_series() {
    let mut s = base();
    assert_eq!(clicked(&mut s, "Beta Show"), Action::Go(Route::Series(3)));
}

#[test]
fn covers_view_keeps_titles_and_tab_switch_works() {
    let mut s = base();
    clicked(&mut s, "Covers");
    assert!(found(&s, "Alpha Show"));
    assert!(found(&s, "11 / 12"));
    clicked(&mut s, "Planning 1");
    assert!(found(&s, "Delta Show"));
}

#[test]
fn score_text_and_saved() {
    let mut r = row(1, "Alpha Show", "", 1, None);
    r.score = 8.5;
    let mut r2 = row(2, "Beta Show", "", 1, None);
    r2.score = 8.0;
    let mut s = state(vec![(ListTab::Watching, vec![r, r2])]);
    assert!(found(&s, "8.5") && found(&s, "8"));
    assert_eq!(s.update(Message::Saved(Ok(String::new()))), Action::None);
    assert_eq!(
        s.update(Message::Saved(Err("x".into()))),
        Action::Say("x".into())
    );
    assert_eq!(s.enter(&Route::List), Action::Request(Request::Load));
}
