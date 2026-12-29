//! The watched rule and the tracker (step 10): `docs/research/player-tracking.md`, "Watched
//! rule" and its mpv scenario table, as event sequences. An episode counts as watched when the
//! furthest played position reaches 85 % of the duration and the union of the played ranges is
//! at least 50 % of it. The test files of the research were 60 s long, so 85 % is 51.0 s (exact
//! in f64) and 50 % is 30.0 s.

use std::path::PathBuf;

use mimamori_core::watch::{
    EndReason, PLAYED, PlayerEvent, REACHED, Ranges, SEEK_TOLERANCE, Tracker, Update, Verdict,
    is_watched,
};

fn ep(n: u32) -> PathBuf {
    PathBuf::from(format!("/library/Show/Show - {n:02}.mkv"))
}

fn start(n: u32, entry: Option<i64>) -> PlayerEvent {
    PlayerEvent::FileStarted { path: ep(n), entry }
}

fn ended(entry: Option<i64>, reason: EndReason) -> PlayerEvent {
    PlayerEvent::FileEnded { entry, reason }
}

/// Positions `from..=to` in steps of `step` seconds (whole numbers, so every value is exact).
fn positions(from: u32, to: u32, step: u32) -> Vec<PlayerEvent> {
    (from..=to)
        .step_by(step as usize)
        .map(|p| PlayerEvent::Position(f64::from(p)))
        .collect()
}

/// Feeds every event; returns each update with the index of the event that produced it.
fn run(t: &mut Tracker, events: &[PlayerEvent]) -> Vec<(usize, Update)> {
    let mut out = Vec::new();
    for (i, e) in events.iter().enumerate() {
        for u in t.feed(e) {
            out.push((i, u));
        }
    }
    out
}

fn watched_at(updates: &[(usize, Update)], events: &[PlayerEvent]) -> Vec<PlayerEvent> {
    updates
        .iter()
        .filter(|(_, u)| matches!(u, Update::Watched(_)))
        .map(|(i, _)| events[*i].clone())
        .collect()
}

fn ends(updates: &[(usize, Update)]) -> Vec<Verdict> {
    updates
        .iter()
        .filter_map(|(_, u)| match u {
            Update::Ended(v) => Some(v.clone()),
            Update::Watched(_) => None,
        })
        .collect()
}

fn pairs(v: &Verdict) -> Vec<(f64, f64)> {
    v.played.pairs().to_vec()
}

// ---- the rule and the ranges ---------------------------------------------------------

#[test]
fn constants_are_the_research_numbers() {
    assert_eq!(REACHED, 0.85);
    assert_eq!(PLAYED, 0.50);
    assert_eq!(SEEK_TOLERANCE, 5.0);
}

#[test]
fn the_rule_needs_both_reach_and_coverage() {
    let d = Some(60.0);
    assert!(is_watched(d, &Ranges::from_pairs(&[(0.0, 51.0)])));
    assert!(
        !is_watched(d, &Ranges::from_pairs(&[(0.0, 50.0)])),
        "reach 50 < 51"
    );
    assert!(
        is_watched(d, &Ranges::from_pairs(&[(21.0, 51.0)])),
        "30 s played, reached 51"
    );
    assert!(
        !is_watched(d, &Ranges::from_pairs(&[(0.0, 1.0), (57.0, 60.0)])),
        "skip: reached the end with 4 s played"
    );
    assert!(
        !is_watched(None, &Ranges::from_pairs(&[(0.0, 60.0)])),
        "unknown duration"
    );
    assert!(!is_watched(Some(0.0), &Ranges::from_pairs(&[(0.0, 60.0)])));
}

#[test]
fn ranges_merge_overlapping_and_touching() {
    let mut r = Ranges::new();
    r.add(0.0, 10.0);
    r.add(10.0, 20.0);
    assert_eq!(r.pairs(), [(0.0, 20.0)]);
    r.add(30.0, 40.0);
    assert_eq!(r.pairs(), [(0.0, 20.0), (30.0, 40.0)]);
    r.add(5.0, 35.0);
    assert_eq!(r.pairs(), [(0.0, 40.0)]);
    r.add(5.0, 5.0);
    r.add(7.0, 3.0);
    r.add(f64::NAN, 50.0);
    r.add(41.0, f64::INFINITY);
    assert_eq!(
        r.pairs(),
        [(0.0, 40.0)],
        "empty, reversed and non-finite ranges are ignored"
    );
    assert_eq!(r.total(), 40.0);
    assert_eq!(r.max_end(), 40.0);
    assert_eq!(Ranges::new().max_end(), 0.0);
    assert_eq!(Ranges::new().total(), 0.0);
}

#[test]
fn ranges_from_unsorted_pairs_and_merge() {
    let r = Ranges::from_pairs(&[(20.0, 30.0), (0.0, 10.0), (5.0, 12.0)]);
    assert_eq!(r.pairs(), [(0.0, 12.0), (20.0, 30.0)]);
    let mut a = Ranges::from_pairs(&[(0.0, 45.0)]);
    a.merge(&Ranges::from_pairs(&[(45.0, 60.0)]));
    assert_eq!(a.pairs(), [(0.0, 60.0)]);
    assert_eq!(a.total(), 60.0);
}

// ---- the research scenarios (mpv 0.42, 60 s files) ----------------------------------

/// `full`: a 2-file playlist. Episode 1 plays to EOF and is watched at 51 s; episode 2 seeks
/// +15 s, rewinds, pauses, seeks again and quits at 27 s: not watched.
#[test]
fn scenario_full() {
    let mut ev = vec![start(1, Some(1)), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 59, 1));
    ev.push(ended(Some(1), EndReason::Eof));
    ev.push(start(2, Some(2)));
    ev.push(PlayerEvent::Duration(60.0));
    ev.extend(positions(0, 10, 1));
    ev.push(PlayerEvent::Seek);
    ev.extend(positions(25, 27, 1));
    ev.push(PlayerEvent::Seek);
    ev.extend(positions(5, 12, 1));
    ev.push(PlayerEvent::Paused(true));
    ev.push(PlayerEvent::Position(12.0));
    ev.push(PlayerEvent::Paused(false));
    ev.extend(positions(13, 20, 1));
    ev.push(PlayerEvent::Seek);
    ev.extend(positions(26, 27, 1));
    ev.push(ended(Some(2), EndReason::Quit));
    ev.push(PlayerEvent::Exited { code: Some(0) });

    let mut t = Tracker::new();
    let up = run(&mut t, &ev);
    assert_eq!(watched_at(&up, &ev), [PlayerEvent::Position(51.0)]);
    let e = ends(&up);
    assert_eq!(e.len(), 2, "one end per file, none extra on exit");

    assert_eq!(e[0].path, ep(1));
    assert_eq!(e[0].entry, Some(1));
    assert!(e[0].watched);
    assert_eq!(pairs(&e[0]), [(0.0, 60.0)], "EOF closes the last second");
    assert_eq!(e[0].max_played, 60.0);
    assert_eq!(e[0].resume_at, None);
    assert_eq!(e[0].end, Some(EndReason::Eof));

    assert_eq!(e[1].path, ep(2));
    assert!(!e[1].watched);
    assert_eq!(pairs(&e[1]), [(0.0, 20.0), (25.0, 27.0)]);
    assert_eq!(e[1].played.total(), 22.0);
    assert_eq!(e[1].seeks, 3);
    assert_eq!(e[1].resume_at, Some(27.0));
    assert_eq!(e[1].end, Some(EndReason::Quit));
    assert_eq!(e[1].duration, Some(60.0));
}

/// `skip`: a seek from 1 s to 57 s, then EOF: 4 s played, not watched.
#[test]
fn scenario_skip() {
    let mut ev = vec![start(1, Some(1)), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 1, 1));
    ev.push(PlayerEvent::Seek);
    ev.extend(positions(57, 59, 1));
    ev.push(ended(Some(1), EndReason::Eof));
    let up = run(&mut Tracker::new(), &ev);
    assert!(watched_at(&up, &ev).is_empty());
    let e = ends(&up);
    assert_eq!(pairs(&e[0]), [(0.0, 1.0), (57.0, 60.0)]);
    assert_eq!(e[0].played.total(), 4.0);
    assert_eq!(e[0].max_played, 60.0);
    assert!(!e[0].watched);
    assert_eq!(
        e[0].resume_at, None,
        "it ended at EOF: the next play starts over"
    );
}

/// `ed-quit`: quit at 54 s (90 %): watched.
#[test]
fn scenario_ed_quit() {
    let mut ev = vec![start(1, Some(1)), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 54, 1));
    ev.push(ended(Some(1), EndReason::Quit));
    let up = run(&mut Tracker::new(), &ev);
    assert_eq!(watched_at(&up, &ev), [PlayerEvent::Position(51.0)]);
    let e = ends(&up);
    assert!(e[0].watched);
    assert_eq!(
        e[0].resume_at, None,
        "a watched episode has no resume point"
    );
}

/// `keep-open`: mpv pauses at the end and the adapter maps `eof-reached` to an EOF end; the
/// quit later ends nothing more.
#[test]
fn scenario_keep_open() {
    let mut ev = vec![start(1, Some(1)), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 59, 1));
    ev.push(PlayerEvent::Paused(true));
    ev.push(ended(Some(1), EndReason::Eof));
    ev.push(PlayerEvent::Exited { code: Some(0) });
    let up = run(&mut Tracker::new(), &ev);
    assert_eq!(watched_at(&up, &ev).len(), 1);
    let e = ends(&up);
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].end, Some(EndReason::Eof));
    assert_eq!(pairs(&e[0]), [(0.0, 60.0)]);
}

/// `next`: `playlist-next` at 30 s: not watched, resume at 30.
#[test]
fn scenario_next() {
    let mut ev = vec![start(1, Some(1)), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 30, 1));
    ev.push(ended(Some(1), EndReason::Stopped));
    let up = run(&mut Tracker::new(), &ev);
    let e = ends(&up);
    assert!(!e[0].watched);
    assert_eq!(pairs(&e[0]), [(0.0, 30.0)]);
    assert_eq!(e[0].resume_at, Some(30.0));
    assert_eq!(e[0].end, Some(EndReason::Stopped));
}

/// `kill`: `kill -9` at 40 s: no end-file, the channel closes; progress is kept.
#[test]
fn scenario_kill() {
    let mut ev = vec![start(1, Some(1)), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 40, 1));
    ev.push(PlayerEvent::Exited { code: None });
    let up = run(&mut Tracker::new(), &ev);
    let e = ends(&up);
    assert_eq!(e.len(), 1);
    assert!(!e[0].watched);
    assert_eq!(
        e[0].end, None,
        "the player went away without ending the file"
    );
    assert_eq!(pairs(&e[0]), [(0.0, 40.0)]);
    assert_eq!(e[0].resume_at, Some(40.0));
}

/// `resume`: an earlier session played 0-45 s; the relaunch starts at 45 (a seek first) and
/// plays to EOF: the stored ranges count, watched at 51 s.
#[test]
fn scenario_resume() {
    let mut t = Tracker::new();
    t.remember(ep(1), Ranges::from_pairs(&[(0.0, 45.0)]));
    t.remember(ep(9), Ranges::from_pairs(&[(0.0, 60.0)]));
    let mut ev = vec![
        start(1, Some(1)),
        PlayerEvent::Duration(60.0),
        PlayerEvent::Seek,
    ];
    ev.extend(positions(45, 59, 1));
    ev.push(ended(Some(1), EndReason::Eof));
    let up = run(&mut t, &ev);
    assert_eq!(watched_at(&up, &ev), [PlayerEvent::Position(51.0)]);
    let e = ends(&up);
    assert_eq!(
        pairs(&e[0]),
        [(0.0, 60.0)],
        "history of another path does not count"
    );
}

// ---- the rows of the "How each user action counts" table -----------------------------

/// Playback speed: coverage is media time, so 2x (2 s per position) counts in full.
#[test]
fn double_speed_counts_in_full() {
    let mut ev = vec![start(1, None), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 58, 2));
    ev.push(ended(None, EndReason::Eof));
    let up = run(&mut Tracker::new(), &ev);
    assert_eq!(watched_at(&up, &ev), [PlayerEvent::Position(52.0)]);
    assert_eq!(pairs(&ends(&up)[0]), [(0.0, 60.0)]);
}

/// A jump of 5 s or less without a seek event counts as played; a longer one does not.
#[test]
fn jumps_up_to_the_tolerance_count() {
    let mut ev = vec![start(1, None), PlayerEvent::Duration(600.0)];
    ev.extend(positions(0, 10, 1));
    ev.push(PlayerEvent::Position(15.0));
    ev.push(PlayerEvent::Position(21.0));
    ev.extend(positions(22, 24, 1));
    ev.push(ended(None, EndReason::Quit));
    let up = run(&mut Tracker::new(), &ev);
    assert_eq!(pairs(&ends(&up)[0]), [(0.0, 15.0), (21.0, 24.0)]);
}

/// After a seek event the next position is never continuous playback, even a small jump.
#[test]
fn a_seek_breaks_the_range() {
    let mut ev = vec![start(1, None), PlayerEvent::Duration(600.0)];
    ev.extend(positions(0, 10, 1));
    ev.push(PlayerEvent::Seek);
    ev.extend(positions(12, 14, 1));
    ev.push(ended(None, EndReason::Quit));
    let up = run(&mut Tracker::new(), &ev);
    let e = ends(&up);
    assert_eq!(pairs(&e[0]), [(0.0, 10.0), (12.0, 14.0)]);
    assert_eq!(e[0].seeks, 1);
}

/// Rewind: a backwards jump adds nothing, and replaying a part is not counted twice.
#[test]
fn rewinding_is_not_double_counted() {
    let mut ev = vec![start(1, None), PlayerEvent::Duration(600.0)];
    ev.extend(positions(0, 20, 1));
    ev.extend(positions(10, 25, 1));
    ev.push(ended(None, EndReason::Quit));
    let up = run(&mut Tracker::new(), &ev);
    let e = ends(&up);
    assert_eq!(pairs(&e[0]), [(0.0, 25.0)]);
    assert_eq!(e[0].played.total(), 25.0);
    assert_eq!(e[0].resume_at, Some(25.0));
}

/// Pause: positions while paused add nothing; playback continues from the last one.
#[test]
fn paused_time_does_not_count() {
    let mut ev = vec![start(1, None), PlayerEvent::Duration(600.0)];
    ev.extend(positions(0, 10, 1));
    ev.push(PlayerEvent::Paused(true));
    ev.extend(positions(11, 20, 1));
    ev.push(PlayerEvent::Paused(false));
    ev.extend(positions(21, 25, 1));
    ev.push(ended(None, EndReason::Quit));
    let up = run(&mut Tracker::new(), &ev);
    assert_eq!(pairs(&ends(&up)[0]), [(0.0, 10.0), (20.0, 25.0)]);
}

/// Unknown duration (a stream, a broken file): no verdict, ever.
#[test]
fn unknown_duration_gives_no_verdict() {
    let mut ev = vec![start(1, None), PlayerEvent::Duration(0.0)];
    ev.extend(positions(0, 59, 1));
    ev.push(ended(None, EndReason::Eof));
    let up = run(&mut Tracker::new(), &ev);
    assert!(watched_at(&up, &ev).is_empty());
    let e = ends(&up);
    assert_eq!(e[0].duration, None);
    assert_eq!(
        pairs(&e[0]),
        [(0.0, 59.0)],
        "no duration: EOF cannot close the range"
    );
}

/// "Watched" is reported once per file, also when the user watches it again.
#[test]
fn watched_is_reported_once() {
    let mut ev = vec![start(1, None), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 59, 1));
    ev.push(PlayerEvent::Seek);
    ev.extend(positions(0, 59, 1));
    ev.push(ended(None, EndReason::Eof));
    let up = run(&mut Tracker::new(), &ev);
    assert_eq!(watched_at(&up, &ev).len(), 1);
}

/// Each file is judged on its own: episode 3 crosses the threshold while episode 2 did not.
#[test]
fn files_are_judged_on_their_own() {
    let mut ev = vec![start(2, Some(1)), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 20, 1));
    ev.push(ended(Some(1), EndReason::Stopped));
    ev.push(start(3, Some(2)));
    ev.push(PlayerEvent::Duration(60.0));
    ev.extend(positions(0, 59, 1));
    ev.push(ended(Some(2), EndReason::Eof));
    let up = run(&mut Tracker::new(), &ev);
    let watched: Vec<PathBuf> = up
        .iter()
        .filter_map(|(_, u)| match u {
            Update::Watched(v) => Some(v.path.clone()),
            Update::Ended(_) => None,
        })
        .collect();
    assert_eq!(watched, [ep(3)]);
    let e = ends(&up);
    assert_eq!((e[0].path.clone(), e[0].watched), (ep(2), false));
    assert_eq!((e[1].path.clone(), e[1].watched), (ep(3), true));
}

/// A file that starts while another has not ended ends the other first (no end reason).
#[test]
fn a_new_file_ends_the_open_one() {
    let mut ev = vec![start(1, Some(1)), PlayerEvent::Duration(60.0)];
    ev.extend(positions(0, 5, 1));
    ev.push(start(2, Some(2)));
    let up = run(&mut Tracker::new(), &ev);
    let e = ends(&up);
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].path, ep(1));
    assert_eq!(e[0].end, None);
    assert_eq!(e[0].resume_at, Some(5.0));
}

/// Events before the first file and after the exit change nothing.
#[test]
fn events_outside_a_file_are_ignored() {
    let mut t = Tracker::new();
    assert!(t.feed(&PlayerEvent::Position(10.0)).is_empty());
    assert!(t.feed(&PlayerEvent::Seek).is_empty());
    assert!(t.feed(&ended(None, EndReason::Eof)).is_empty());
    assert!(t.feed(&PlayerEvent::Exited { code: Some(0) }).is_empty());
    assert!(t.feed(&start(1, None)).is_empty());
    assert!(t.feed(&PlayerEvent::Exited { code: Some(0) }).is_empty());
}
