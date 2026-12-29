//! The offline edit queue (#68, decision 3): an edit is applied to the local list entry at
//! once and queued; `flush` sends the queue when `AniList` is reachable. The newer change wins
//! by `AniList`'s `updatedAt`; a local edit that loses, and one `AniList` refuses, is dropped
//! with a notice.

use std::collections::VecDeque;
use std::sync::Mutex;

use mimamori_core::metadata::ExternalId;
use mimamori_service::listsync::queue::{self, Dropped, Flushed, Notice, Pending};
use mimamori_service::listsync::{
    Account, Edit, Entry, EntryUpdate, Error, ListService, NotFound, ServiceError,
};
use mimamori_service::store::Store;
use rusqlite::{Connection, params};

// ---- a scripted list service --------------------------------------------------------

enum Save {
    Ok(Box<Entry>),
    NotFound(&'static str),
    Down(&'static str),
}

struct Fake {
    list: Result<Vec<Entry>, &'static str>,
    saves: Mutex<VecDeque<Save>>,
    calls: Mutex<Vec<String>>,
}

impl Fake {
    fn new(list: Vec<Entry>, saves: Vec<Save>) -> Fake {
        Fake {
            list: Ok(list),
            saves: Mutex::new(saves.into()),
            calls: Mutex::new(Vec::new()),
        }
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }
}

impl ListService for Fake {
    fn can_write(&self) -> bool {
        true
    }
    fn viewer(&self) -> Result<Account, ServiceError> {
        Err("not scripted".into())
    }
    fn list(&self, statuses: &[&str]) -> Result<Vec<Entry>, ServiceError> {
        self.calls
            .lock()
            .expect("calls")
            .push(format!("list {statuses:?}"));
        self.list.clone().map_err(Into::into)
    }
    fn save_entry(&self, _: &ExternalId, _: &EntryUpdate) -> Result<Entry, ServiceError> {
        Err("save_entry is not the queue's call".into())
    }
    fn delete_entry(&self, _: &ExternalId) -> Result<(), ServiceError> {
        Err("delete_entry is not the queue's call".into())
    }
    fn save_edit(&self, id: &ExternalId, edit: &Edit) -> Result<Entry, ServiceError> {
        self.calls
            .lock()
            .expect("calls")
            .push(format!("save_edit {id} {edit:?}"));
        match self.saves.lock().expect("saves").pop_front() {
            Some(Save::Ok(e)) => Ok(*e),
            Some(Save::NotFound(t)) => Err(Box::new(NotFound(t.to_owned()))),
            Some(Save::Down(t)) => Err(t.into()),
            None => Err("no save scripted".into()),
        }
    }
}

// ---- the store ----------------------------------------------------------------------

fn anilist(id: i64) -> ExternalId {
    ExternalId {
        namespace: "anilist".to_owned(),
        id: id.to_string(),
    }
}

/// A series with its `AniList` id; `entry` adds its list entry: (status, progress, list `updatedAt`).
fn seed(st: &Store, id: i64, entry: Option<(&str, i64, Option<i64>)>) {
    let c = st.conn();
    c.execute("INSERT INTO series (id, updated_at) VALUES (?1, 1)", [id])
        .expect("series");
    c.execute(
        "INSERT INTO external_ids (namespace, external_id, series_id, source, entry, updated_at)
         VALUES ('anilist', ?1, ?2, 'list:anilist', 1, 1)",
        params![id.to_string(), id],
    )
    .expect("external id");
    if let Some((status, progress, list_updated_at)) = entry {
        c.execute(
            "INSERT INTO series_list_entries (series_id, instance, status, progress, score,
                notes, list_updated_at, updated_at)
             VALUES (?1, 'anilist', ?2, ?3, 7, 'old', ?4, 1)",
            params![id, status, progress, list_updated_at],
        )
        .expect("list entry");
    }
}

/// (status, progress, score, repeat, started, completed, notes, list `updatedAt`).
type Row = (String, i64, f64, i64, String, String, String, Option<i64>);

fn entry_row(c: &Connection, id: i64) -> Option<Row> {
    c.query_row(
        "SELECT status, progress, score, repeat_count, started_at, completed_at, notes,
                list_updated_at
         FROM series_list_entries WHERE series_id = ?1 AND instance = 'anilist'",
        [id],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        },
    )
    .ok()
}

fn store() -> Store {
    Store::open_in_memory().expect("store")
}

/// The entry `AniList` holds after a save, or in its list.
fn remote(id: i64, status: &str, progress: i64, updated_at: Option<i64>) -> Entry {
    Entry {
        id: anilist(id),
        ids: vec![anilist(id)],
        status: status.to_owned(),
        progress,
        score: 9.0,
        notes: "remote".to_owned(),
        updated_at,
        ..Entry::default()
    }
}

fn progress(p: i64) -> Edit {
    Edit {
        progress: Some(p),
        ..Edit::default()
    }
}

// ---- queue_edit ---------------------------------------------------------------------

#[test]
fn an_edit_is_applied_locally_and_queued() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    queue::queue_edit(&mut st, 1, &progress(4), 2000).expect("edit");
    let notes = Edit {
        notes: Some("new".into()),
        started_at: Some("2026-03".into()),
        ..Edit::default()
    };
    queue::queue_edit(&mut st, 1, &notes, 2100).expect("edit");
    queue::queue_edit(&mut st, 1, &progress(5), 2200).expect("edit");

    // The local entry shows every edit at once; AniList's updatedAt is untouched.
    let row = entry_row(st.conn(), 1).expect("entry");
    assert_eq!(
        row,
        (
            "CURRENT".into(),
            5,
            7.0,
            0,
            "2026-03".into(),
            String::new(),
            "new".into(),
            Some(1000)
        )
    );
    // One pending edit per entry: the fields merged (the later value wins), the base is the
    // updatedAt the first edit saw, and the time is the last edit's.
    let want = Pending {
        series_id: 1,
        id: anilist(1),
        edit: Edit {
            progress: Some(5),
            notes: Some("new".into()),
            started_at: Some("2026-03".into()),
            ..Edit::default()
        },
        base_updated_at: Some(1000),
        queued_at: 2200,
    };
    assert_eq!(queue::pending(st.conn()).expect("pending"), vec![want]);
}

#[test]
fn an_edit_of_a_show_not_on_the_list_needs_a_status() {
    let mut st = store();
    seed(&st, 2, None);
    let err = queue::queue_edit(&mut st, 2, &progress(1), 10).expect_err("no status");
    assert!(matches!(err, Error::Refused(_)), "{err}");
    let add = Edit {
        status: Some("PLANNING".into()),
        ..Edit::default()
    };
    queue::queue_edit(&mut st, 2, &add, 10).expect("add");
    let row = entry_row(st.conn(), 2).expect("entry");
    assert_eq!((row.0.as_str(), row.1, row.7), ("PLANNING", 0, None));
    let p = queue::pending(st.conn()).expect("pending");
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].base_updated_at, None);
}

#[test]
fn invalid_edits_are_refused_and_change_nothing() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    let bad = [
        (1, Edit::default()),
        (
            1,
            Edit {
                status: Some("WATCHING".into()),
                ..Edit::default()
            },
        ),
        (1, progress(-1)),
        (
            1,
            Edit {
                repeat_count: Some(-2),
                ..Edit::default()
            },
        ),
        (
            1,
            Edit {
                started_at: Some("2026-02-30".into()),
                ..Edit::default()
            },
        ),
        (
            1,
            Edit {
                completed_at: Some(String::new()),
                ..Edit::default()
            },
        ),
        (99, progress(1)),
    ];
    for (id, e) in bad {
        let err = queue::queue_edit(&mut st, id, &e, 2000).expect_err("refused");
        assert!(matches!(err, Error::Refused(_)), "{e:?}: {err}");
    }
    assert_eq!(queue::pending(st.conn()).expect("pending"), vec![]);
    assert_eq!(entry_row(st.conn(), 1).expect("entry").1, 3);
}

#[test]
fn a_series_without_an_anilist_id_is_refused() {
    let mut st = store();
    st.conn()
        .execute(
            "INSERT INTO series (id, updated_at) VALUES (1000000000, 1)",
            [],
        )
        .expect("series");
    let err = queue::queue_edit(&mut st, 1_000_000_000, &progress(1), 5).expect_err("no id");
    assert!(matches!(err, Error::Refused(_)), "{err}");
}

// ---- flush --------------------------------------------------------------------------

#[test]
fn nothing_queued_calls_nothing() {
    let mut st = store();
    let fake = Fake::new(vec![], vec![]);
    assert_eq!(
        queue::flush(&mut st, &fake, 10).expect("flush"),
        Flushed::default()
    );
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[test]
fn a_newer_local_edit_is_sent() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    queue::queue_edit(&mut st, 1, &progress(4), 2000).expect("edit");
    // AniList changed the entry (1500) after the base but before the edit: the edit is newer.
    let fake = Fake::new(
        vec![remote(1, "CURRENT", 3, Some(1500))],
        vec![Save::Ok(Box::new(remote(1, "CURRENT", 4, Some(2050))))],
    );
    let got = queue::flush(&mut st, &fake, 2100).expect("flush");
    assert_eq!(
        got,
        Flushed {
            sent: 1,
            notices: vec![],
            kept: 0
        }
    );
    assert_eq!(
        fake.calls(),
        vec![
            "list []".to_owned(),
            format!("save_edit anilist:1 {:?}", progress(4)),
        ]
    );
    assert_eq!(queue::pending(st.conn()).expect("pending"), vec![]);
    // The local entry is now AniList's answer.
    let row = entry_row(st.conn(), 1).expect("entry");
    assert_eq!(
        (row.1, row.2, row.6.as_str(), row.7),
        (4, 9.0, "remote", Some(2050))
    );
}

#[test]
fn an_edit_at_the_same_second_is_sent() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    queue::queue_edit(&mut st, 1, &progress(4), 2000).expect("edit");
    let fake = Fake::new(
        vec![remote(1, "CURRENT", 3, Some(2000))],
        vec![Save::Ok(Box::new(remote(1, "CURRENT", 4, Some(2001))))],
    );
    assert_eq!(queue::flush(&mut st, &fake, 2100).expect("flush").sent, 1);
}

#[test]
fn a_newer_remote_change_wins_with_a_notice() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    queue::queue_edit(&mut st, 1, &progress(4), 2000).expect("edit");
    let fake = Fake::new(vec![remote(1, "COMPLETED", 12, Some(2500))], vec![]);
    let got = queue::flush(&mut st, &fake, 3000).expect("flush");
    assert_eq!(
        got,
        Flushed {
            sent: 0,
            notices: vec![Notice {
                series_id: 1,
                id: anilist(1),
                edit: progress(4),
                reason: Dropped::Newer {
                    remote_updated_at: 2500
                },
            }],
            kept: 0,
        }
    );
    assert_eq!(fake.calls(), vec!["list []".to_owned()]);
    assert_eq!(queue::pending(st.conn()).expect("pending"), vec![]);
    // The local entry shows the winner.
    let row = entry_row(st.conn(), 1).expect("entry");
    assert_eq!(
        (row.0.as_str(), row.1, row.7),
        ("COMPLETED", 12, Some(2500))
    );
}

#[test]
fn an_entry_removed_on_anilist_drops_the_edit() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    queue::queue_edit(&mut st, 1, &progress(4), 2000).expect("edit");
    let fake = Fake::new(vec![], vec![]);
    let got = queue::flush(&mut st, &fake, 3000).expect("flush");
    assert_eq!(got.sent, 0);
    assert_eq!(got.notices.len(), 1);
    assert_eq!(got.notices[0].reason, Dropped::Removed);
    assert_eq!(fake.calls(), vec!["list []".to_owned()]);
    assert_eq!(queue::pending(st.conn()).expect("pending"), vec![]);
    assert_eq!(entry_row(st.conn(), 1), None, "the local entry goes too");
}

#[test]
fn a_show_added_offline_is_sent_although_anilist_lacks_it() {
    let mut st = store();
    seed(&st, 2, None);
    let add = Edit {
        status: Some("PLANNING".into()),
        ..Edit::default()
    };
    queue::queue_edit(&mut st, 2, &add, 2000).expect("add");
    let fake = Fake::new(
        vec![],
        vec![Save::Ok(Box::new(remote(2, "PLANNING", 0, Some(2100))))],
    );
    let got = queue::flush(&mut st, &fake, 2200).expect("flush");
    assert_eq!(
        got,
        Flushed {
            sent: 1,
            notices: vec![],
            kept: 0
        }
    );
    assert_eq!(entry_row(st.conn(), 2).expect("entry").7, Some(2100));
}

#[test]
fn a_refused_edit_is_dropped_with_a_notice() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    queue::queue_edit(&mut st, 1, &progress(4), 2000).expect("edit");
    let fake = Fake::new(
        vec![remote(1, "CURRENT", 3, Some(1000))],
        vec![Save::NotFound("anilist: anime 1: not found")],
    );
    let got = queue::flush(&mut st, &fake, 3000).expect("flush");
    assert_eq!(got.sent, 0);
    assert_eq!(got.kept, 0);
    assert_eq!(
        got.notices[0].reason,
        Dropped::Refused("anilist: anime 1: not found".into())
    );
    assert_eq!(queue::pending(st.conn()).expect("pending"), vec![]);
}

#[test]
fn a_failure_keeps_the_rest_for_later_in_order() {
    let mut st = store();
    for id in [1, 2, 3] {
        seed(&st, id, Some(("CURRENT", 3, Some(1000))));
    }
    // Queued out of id order: the oldest edit goes first.
    queue::queue_edit(&mut st, 3, &progress(4), 2000).expect("edit");
    queue::queue_edit(&mut st, 1, &progress(4), 2001).expect("edit");
    queue::queue_edit(&mut st, 2, &progress(4), 2002).expect("edit");
    let fake = Fake::new(
        vec![
            remote(1, "CURRENT", 3, Some(1000)),
            remote(2, "CURRENT", 3, Some(1000)),
            remote(3, "CURRENT", 3, Some(1000)),
        ],
        vec![
            Save::Ok(Box::new(remote(3, "CURRENT", 4, Some(2100)))),
            Save::Down("anilist: connection refused"),
        ],
    );
    let got = queue::flush(&mut st, &fake, 2200).expect("flush");
    assert_eq!(
        got,
        Flushed {
            sent: 1,
            notices: vec![],
            kept: 2
        }
    );
    let calls = fake.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[1].starts_with("save_edit anilist:3 "), "{calls:?}");
    assert!(calls[2].starts_with("save_edit anilist:1 "), "{calls:?}");
    let left: Vec<i64> = queue::pending(st.conn())
        .expect("pending")
        .iter()
        .map(|p| p.series_id)
        .collect();
    assert_eq!(left, vec![1, 2]);
}

#[test]
fn an_unreachable_list_changes_nothing() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    queue::queue_edit(&mut st, 1, &progress(4), 2000).expect("edit");
    let fake = Fake {
        list: Err("anilist: connection refused"),
        saves: Mutex::new(VecDeque::new()),
        calls: Mutex::new(Vec::new()),
    };
    let err = queue::flush(&mut st, &fake, 3000).expect_err("offline");
    assert!(matches!(err, Error::List(_)), "{err}");
    assert_eq!(queue::pending(st.conn()).expect("pending").len(), 1);
    assert_eq!(entry_row(st.conn(), 1).expect("entry").1, 4);
}

#[test]
fn deleting_a_series_deletes_its_queued_edit() {
    let mut st = store();
    seed(&st, 1, Some(("CURRENT", 3, Some(1000))));
    queue::queue_edit(&mut st, 1, &progress(4), 2000).expect("edit");
    st.conn()
        .execute("DELETE FROM series WHERE id = 1", [])
        .expect("delete");
    assert_eq!(queue::pending(st.conn()).expect("pending"), vec![]);
}
