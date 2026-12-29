//! Releases for an episode (docs/UI.md "Releases"): the split and the page.

use iced_test::simulator;
use mimamori_core::recognition::Match;
use mimamori_core::release::Info;
use mimamori_core::rules::Verdict;
use mimamori_desktop::screen::releases::{Done, Message, Request, State, split};
use mimamori_desktop::screen::{Action, Route};
use mimamori_service::planner::manual::{Hit, ManualResult, Relation};
use mimamori_service::source::Release;

fn hit(title: &str, hash: &str, relation: Relation, accepted: bool, rank: u32, eps: &[u32]) -> Hit {
    Hit {
        release: Release {
            title: title.into(),
            info_hash: hash.into(),
            size: 1_400_000_000,
            seeders: 12,
            ..Release::default()
        },
        info: Info::default(),
        matched: Match::default(),
        sources: vec!["nyaa".into()],
        relation,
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
        reasons: if accepted {
            vec!["best of bucket".into()]
        } else {
            vec!["re-encode".into()]
        },
        episodes: eps.to_vec(),
        name_episodes: eps.to_vec(),
        batch: false,
        have: Vec::new(),
        held: Vec::new(),
        tracked: None,
        not_locked_group: false,
    }
}

fn result() -> ManualResult {
    ManualResult {
        series_id: 5,
        series_title: "Frieren".into(),
        at: None,
        text: String::new(),
        queries: Vec::new(),
        errors: Vec::new(),
        hits: vec![
            hit("Second pick", "b2", Relation::Series, true, 2, &[3]),
            hit("First pick", "a1", Relation::Series, true, 1, &[3]),
            hit("Reencoded one", "c3", Relation::Series, false, 0, &[3]),
            hit("Other show", "d4", Relation::Other, true, 1, &[3]),
            hit("Wrong episode", "e5", Relation::Series, true, 3, &[4]),
        ],
    }
}

fn state() -> State {
    let mut s = State::default();
    s.enter(&Route::Releases {
        series_id: 5,
        ep: 3,
    });
    s.update(Message::Loaded(Ok(split(result(), 3))));
    s
}

fn titles(v: &[Hit]) -> Vec<&str> {
    v.iter().map(|h| h.release.info_hash.as_str()).collect()
}

fn click(s: &mut State, label: &str) -> Action<Request> {
    let mut ui = simulator(s.view());
    ui.click(label).unwrap();
    let msgs: Vec<_> = ui.into_messages().collect();
    assert_eq!(msgs.len(), 1);
    s.update(msgs.into_iter().next().unwrap())
}

#[test]
fn split_ranks_and_leaves_out() {
    let l = split(result(), 3);
    assert_eq!(titles(&l.ranked), ["a1", "b2"]);
    assert_eq!(titles(&l.left_out), ["c3"]);
}

#[test]
fn page_shows_the_rows() {
    let s = state();
    let mut ui = simulator(s.view());
    assert!(ui.find("Releases for episode 3").is_ok());
    assert!(ui.find("re-encode").is_ok());
    assert!(ui.find("Download anyway").is_ok());
    assert!(ui.find("Why: best of bucket").is_ok());
}

#[test]
fn enter_and_search_again() {
    let mut s = State::default();
    assert_eq!(
        s.enter(&Route::Releases {
            series_id: 5,
            ep: 3
        }),
        Action::Request(Request::Load {
            series_id: 5,
            ep: 3,
            fresh: false
        })
    );
    s.update(Message::Loaded(Ok(split(result(), 3))));
    assert_eq!(
        click(&mut s, "Search again"),
        Action::Request(Request::Load {
            series_id: 5,
            ep: 3,
            fresh: true
        })
    );
}

#[test]
fn download_grabs_the_top_release() {
    let mut s = state();
    assert_eq!(
        click(&mut s, "Download"),
        Action::Request(Request::Grab {
            series_id: 5,
            hash: "a1".into(),
            title: "First pick".into(),
            confirm: false
        })
    );
}

#[test]
fn download_anyway_grabs_a_left_out_release() {
    let mut s = state();
    assert_eq!(
        click(&mut s, "Download anyway"),
        Action::Request(Request::Grab {
            series_id: 5,
            hash: "c3".into(),
            title: "Reencoded one".into(),
            confirm: false
        })
    );
}

#[test]
fn needs_confirm_turns_the_button_into_download_anyway() {
    let mut s = state();
    let a = s.update(Message::Done(Done::NeedsConfirm("a1".into())));
    assert!(matches!(a, Action::Say(_)));
    assert_eq!(
        click(&mut s, "Download anyway"),
        Action::Request(Request::Grab {
            series_id: 5,
            hash: "a1".into(),
            title: "First pick".into(),
            confirm: true
        })
    );
}

#[test]
fn back_goes_back() {
    let mut s = state();
    assert_eq!(click(&mut s, "Back"), Action::Back);
}

#[test]
fn empty_page_says_so() {
    let mut s = State::default();
    s.update(Message::Loaded(Ok(split(
        ManualResult {
            hits: Vec::new(),
            ..result()
        },
        3,
    ))));
    let mut ui = simulator(s.view());
    assert!(ui.find("No releases found for this episode.").is_ok());
}
