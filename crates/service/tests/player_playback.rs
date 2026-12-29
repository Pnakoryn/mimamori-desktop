//! What a player verdict changes (step 10): the stored playback of an episode (resume point,
//! played ranges), the episode ledger, and the `AniList` entry through the offline queue.
//! Progress only moves forward. Owner's decision (step 10, R2): a series in PLANNING or not on
//! the list becomes CURRENT at its first watched episode; the last episode (episodes known and
//! ep == episodes) sets COMPLETED with the finish date, today in UTC. R4: leaving PLANNING (or no
//! entry) sets an empty start date to today. R5: the last episode of a REPEATING entry sets
//! COMPLETED, the finish date and one more rewatch.

use std::path::PathBuf;

use mimamori_core::watch::{EndReason, Ranges, Verdict};
use mimamori_service::listsync::Edit;
use mimamori_service::player::playback::{self, Recorded, Stored, WATCHED_REASON};
use mimamori_service::store::Store;
use rusqlite::{Connection, OptionalExtension, params};

/// 2026-12-21 12:00:00 UTC (`date -u -d '2026-12-21 12:00' +%s`).
const NOW: i64 = 1_797_854_400;

fn store() -> Store {
    Store::open_in_memory().expect("store")
}

/// A series with `episodes`, its `AniList` id unless `anilist` is false, and its list entry
/// (status, progress) when given; as `tests/list_queue.rs`'s `seed`.
fn seed(st: &Store, id: i64, episodes: Option<i64>, anilist: bool, entry: Option<(&str, i64)>) {
    let c = st.conn();
    c.execute(
        "INSERT INTO series (id, episodes, updated_at) VALUES (?1, ?2, 1)",
        params![id, episodes],
    )
    .expect("series");
    if anilist {
        c.execute(
            "INSERT INTO external_ids (namespace, external_id, series_id, source, entry, updated_at)
             VALUES ('anilist', ?1, ?2, 'list:anilist', 1, 1)",
            params![id.to_string(), id],
        )
        .expect("external id");
    }
    if let Some((status, progress)) = entry {
        c.execute(
            "INSERT INTO series_list_entries (series_id, instance, status, progress, updated_at)
             VALUES (?1, 'anilist', ?2, ?3, 1)",
            params![id, status, progress],
        )
        .expect("list entry");
    }
}

fn verdict(watched: bool, resume_at: Option<f64>, played: &[(f64, f64)]) -> Verdict {
    let played = Ranges::from_pairs(played);
    Verdict {
        path: PathBuf::from("/library/Show/Show - 04.mkv"),
        entry: Some(1),
        duration: Some(1420.0),
        max_played: played.max_end(),
        played,
        resume_at,
        seeks: 0,
        end: Some(if watched {
            EndReason::Eof
        } else {
            EndReason::Quit
        }),
        watched,
    }
}

/// (state, actor, reason) of an episode's ledger row.
fn ledger(c: &Connection, id: i64, ep: u32) -> Option<(String, String, String)> {
    c.query_row(
        "SELECT state, actor, reason FROM episode_state WHERE series_id = ?1 AND episode = ?2",
        params![id, ep],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .expect("ledger")
}

/// (status, progress, `completed_at`) of the queued edit.
fn queued(c: &Connection, id: i64) -> Option<(Option<String>, Option<i64>, Option<String>)> {
    c.query_row(
        "SELECT status, progress, completed_at FROM list_edit_queue WHERE series_id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .expect("queue")
}

/// (status, progress) of the local list entry.
fn entry(c: &Connection, id: i64) -> Option<(String, i64)> {
    c.query_row(
        "SELECT status, progress FROM series_list_entries WHERE series_id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .expect("entry")
}

fn progress_edit(p: i64, status: Option<&str>, completed_at: Option<&str>) -> Edit {
    Edit {
        progress: Some(p),
        status: status.map(str::to_owned),
        completed_at: completed_at.map(str::to_owned),
        ..Edit::default()
    }
}

/// `progress_edit` that also sets the start date to today (R4).
fn started_edit(p: i64, status: &str, completed_at: Option<&str>) -> Edit {
    Edit {
        started_at: Some("2026-12-21".to_owned()),
        ..progress_edit(p, Some(status), completed_at)
    }
}

/// The local entry's (`started_at`, `completed_at`, `repeat_count`).
fn dates(c: &Connection, id: i64) -> (String, String, i64) {
    c.query_row(
        "SELECT started_at, completed_at, repeat_count FROM series_list_entries WHERE series_id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .expect("dates")
}

#[test]
fn the_playback_table() {
    let st = store();
    let cols: Vec<(String, String, i64, i64)> = st
        .conn()
        .prepare("PRAGMA table_info(playback)")
        .expect("info")
        .query_map([], |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(5)?)))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("columns");
    let want = [
        ("series_id", "INTEGER", 1, 1),
        ("episode", "INTEGER", 1, 2),
        ("position", "REAL", 0, 0),
        ("duration", "REAL", 0, 0),
        ("ranges_json", "TEXT", 1, 0),
        ("watched_at", "INTEGER", 0, 0),
        ("updated_at", "INTEGER", 1, 0),
    ];
    let want: Vec<(String, String, i64, i64)> = want
        .iter()
        .map(|(n, t, nn, pk)| ((*n).to_owned(), (*t).to_owned(), *nn, *pk))
        .collect();
    assert_eq!(cols, want, "(name, type, not null, primary key position)");
    assert_eq!(
        st.schema_version().expect("version"),
        1,
        "no migration 0002"
    );
}

#[test]
fn an_early_quit_stores_the_resume_point_only() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("CURRENT", 3)));
    assert_eq!(playback::load(st.conn(), 1, 4).expect("load"), None);
    let v = verdict(false, Some(300.0), &[(0.0, 120.0), (200.0, 300.0)]);
    let r = playback::record(&mut st, 1, 4, &v, NOW).expect("record");
    assert_eq!(r, Recorded::default());
    assert_eq!(
        playback::load(st.conn(), 1, 4).expect("load"),
        Some(Stored {
            position: Some(300.0),
            duration: Some(1420.0),
            played: Ranges::from_pairs(&[(0.0, 120.0), (200.0, 300.0)]),
            watched_at: None,
        })
    );
    let raw: String = st
        .conn()
        .query_row("SELECT ranges_json FROM playback", [], |r| r.get(0))
        .expect("raw");
    assert_eq!(raw, "[[0.0,120.0],[200.0,300.0]]");
    assert_eq!(ledger(st.conn(), 1, 4), None);
    assert_eq!(queued(st.conn(), 1), None);
    assert_eq!(entry(st.conn(), 1), Some(("CURRENT".to_owned(), 3)));
}

#[test]
fn watched_marks_the_ledger_and_queues_the_progress() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("CURRENT", 3)));
    st.conn()
        .execute(
            "INSERT INTO episode_state (series_id, episode, state, actor, updated_at)
             VALUES (1, 4, 'on_disk', 'library', 1)",
            [],
        )
        .expect("on disk");
    let v = verdict(true, None, &[(0.0, 1420.0)]);
    let r = playback::record(&mut st, 1, 4, &v, NOW).expect("record");
    assert_eq!(
        r,
        Recorded {
            ledger: true,
            list: Some(progress_edit(4, None, None)),
            list_refused: None,
        }
    );
    assert_eq!(
        ledger(st.conn(), 1, 4),
        Some((
            "watched".to_owned(),
            "user".to_owned(),
            WATCHED_REASON.to_owned()
        ))
    );
    assert_eq!(WATCHED_REASON, "watched in the player");
    assert_eq!(queued(st.conn(), 1), Some((None, Some(4), None)));
    assert_eq!(entry(st.conn(), 1), Some(("CURRENT".to_owned(), 4)));
    let s = playback::load(st.conn(), 1, 4).expect("load").expect("row");
    assert_eq!((s.position, s.watched_at), (None, Some(NOW)));

    // The same verdict again (the user watches it twice): nothing new, the first time stays.
    let r = playback::record(&mut st, 1, 4, &v, NOW + 60).expect("again");
    assert_eq!(r, Recorded::default());
    let s = playback::load(st.conn(), 1, 4).expect("load").expect("row");
    assert_eq!(s.watched_at, Some(NOW));
}

#[test]
fn progress_only_moves_forward() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("PLANNING", 5)));
    let r = playback::record(&mut st, 1, 4, &verdict(true, None, &[(0.0, 1420.0)]), NOW)
        .expect("record");
    assert!(r.ledger);
    assert_eq!(
        r.list, None,
        "episode 4 is behind progress 5: no edit, status untouched"
    );
    assert_eq!(queued(st.conn(), 1), None);
    assert_eq!(entry(st.conn(), 1), Some(("PLANNING".to_owned(), 5)));
}

#[test]
fn planning_becomes_current() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("PLANNING", 0)));
    let r = playback::record(&mut st, 1, 1, &verdict(true, None, &[(0.0, 1420.0)]), NOW)
        .expect("record");
    assert_eq!(r.list, Some(started_edit(1, "CURRENT", None)));
    assert_eq!(entry(st.conn(), 1), Some(("CURRENT".to_owned(), 1)));
    assert_eq!(
        dates(st.conn(), 1),
        ("2026-12-21".to_owned(), String::new(), 0)
    );
}

#[test]
fn a_start_date_already_set_stays() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("PLANNING", 0)));
    st.conn()
        .execute(
            "UPDATE series_list_entries SET started_at = '2026-01-05' WHERE series_id = 1",
            [],
        )
        .expect("start date");
    let r = playback::record(&mut st, 1, 1, &verdict(true, None, &[(0.0, 1420.0)]), NOW)
        .expect("record");
    assert_eq!(r.list, Some(progress_edit(1, Some("CURRENT"), None)));
    assert_eq!(dates(st.conn(), 1).0, "2026-01-05");
}

#[test]
fn a_series_not_on_the_list_is_added_as_current() {
    let mut st = store();
    seed(&st, 1, None, true, None);
    let r = playback::record(&mut st, 1, 2, &verdict(true, None, &[(0.0, 1420.0)]), NOW)
        .expect("record");
    assert_eq!(r.list, Some(started_edit(2, "CURRENT", None)));
    assert_eq!(entry(st.conn(), 1), Some(("CURRENT".to_owned(), 2)));
    assert_eq!(
        queued(st.conn(), 1),
        Some((Some("CURRENT".to_owned()), Some(2), None))
    );
}

#[test]
fn the_last_episode_completes_the_series() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("CURRENT", 11)));
    seed(&st, 2, Some(1), true, Some(("PLANNING", 0)));
    seed(&st, 3, Some(12), true, Some(("COMPLETED", 11)));
    let w = verdict(true, None, &[(0.0, 1420.0)]);
    let r = playback::record(&mut st, 1, 12, &w, NOW).expect("record 1");
    assert_eq!(
        r.list,
        Some(progress_edit(12, Some("COMPLETED"), Some("2026-12-21")))
    );
    assert_eq!(
        queued(st.conn(), 1),
        Some((
            Some("COMPLETED".to_owned()),
            Some(12),
            Some("2026-12-21".to_owned())
        ))
    );
    let r = playback::record(&mut st, 2, 1, &w, NOW).expect("record 2");
    assert_eq!(
        r.list,
        Some(started_edit(1, "COMPLETED", Some("2026-12-21"))),
        "a one-episode show goes from PLANNING straight to COMPLETED, with its start date"
    );
    let r = playback::record(&mut st, 3, 12, &w, NOW).expect("record 3");
    assert_eq!(
        r.list,
        Some(progress_edit(12, None, None)),
        "COMPLETED already: progress only"
    );
}

#[test]
fn the_last_episode_of_a_rewatch_completes_it() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("REPEATING", 11)));
    seed(&st, 2, Some(12), true, Some(("REPEATING", 12)));
    st.conn()
        .execute("UPDATE series_list_entries SET repeat_count = 1", [])
        .expect("one rewatch");
    let w = verdict(true, None, &[(0.0, 1420.0)]);
    let rewatched = Edit {
        repeat_count: Some(2),
        ..progress_edit(12, Some("COMPLETED"), Some("2026-12-21"))
    };
    let r = playback::record(&mut st, 1, 12, &w, NOW).expect("record 1");
    assert_eq!(r.list, Some(rewatched.clone()));
    assert_eq!(entry(st.conn(), 1), Some(("COMPLETED".to_owned(), 12)));
    assert_eq!(
        dates(st.conn(), 1),
        (String::new(), "2026-12-21".to_owned(), 2)
    );
    let r = playback::record(&mut st, 2, 12, &w, NOW).expect("record 2");
    assert_eq!(
        r.list,
        Some(rewatched),
        "a rewatch that kept the old progress still ends at the last episode"
    );
    let r = playback::record(&mut st, 1, 5, &w, NOW).expect("record 3");
    assert_eq!(r.list, None, "COMPLETED at 12: episode 5 changes nothing");
}

#[test]
fn the_finish_date_is_the_utc_day() {
    assert_eq!(playback::finish_date(NOW), "2026-12-21");
    assert_eq!(playback::finish_date(1_797_811_199), "2026-12-20");
    assert_eq!(playback::finish_date(0), "1970-01-01");
}

#[test]
fn a_series_without_an_anilist_id_still_counts_locally() {
    let mut st = store();
    seed(&st, 1_000_000_000, Some(12), false, None);
    let r = playback::record(
        &mut st,
        1_000_000_000,
        3,
        &verdict(true, None, &[(0.0, 1420.0)]),
        NOW,
    )
    .expect("record");
    assert!(r.ledger);
    assert_eq!(r.list, None);
    assert_eq!(
        r.list_refused.as_deref(),
        Some("series 1000000000 has no AniList ID")
    );
    assert_eq!(queued(st.conn(), 1_000_000_000), None);
}

#[test]
fn an_unknown_duration_keeps_the_stored_one() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("CURRENT", 0)));
    playback::record(
        &mut st,
        1,
        1,
        &verdict(false, Some(10.0), &[(0.0, 10.0)]),
        NOW,
    )
    .expect("first");
    let mut v = verdict(false, Some(20.0), &[(0.0, 20.0)]);
    v.duration = None;
    playback::record(&mut st, 1, 1, &v, NOW + 1).expect("second");
    let s = playback::load(st.conn(), 1, 1).expect("load").expect("row");
    assert_eq!(s.duration, Some(1420.0));
    assert_eq!(s.position, Some(20.0));
    assert_eq!(s.played, Ranges::from_pairs(&[(0.0, 20.0)]));
}

#[test]
fn deleting_the_series_deletes_its_playback() {
    let mut st = store();
    seed(&st, 1, Some(12), true, Some(("CURRENT", 0)));
    playback::record(
        &mut st,
        1,
        1,
        &verdict(false, Some(10.0), &[(0.0, 10.0)]),
        NOW,
    )
    .expect("record");
    st.conn()
        .execute("DELETE FROM series WHERE id = 1", [])
        .expect("delete");
    assert_eq!(playback::load(st.conn(), 1, 1).expect("load"), None);
}
