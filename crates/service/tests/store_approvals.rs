//! The ask list's rows (#109, P4b), ported from mimamori v0.1.0 `internal/store/approvals.go`
//! (`InsertApproval`, `GetApproval`, `ListApprovals`, `CountPendingApprovals`,
//! `DecideApproval`, `SetApprovalNote`, `ExpireApprovals`, `ReopenApproval`). There is no
//! oracle file for these: the expectations below are Go's SQL. The desktop's `approvals` row
//! keeps the pick's own fields only; the release (title, link, view URL, source, group, size,
//! seeders, batch flag) is read from the `releases` row of the same info hash, any case
//! (decision 2026-12-17-49, "Approvals"); without one it reads as empty text and zeros.

use mimamori_service::store::{
    self, Approval, ApprovalStatus, DECIDED_RETENTION, NewApproval, Store, count_pending_approvals,
    decide_approval, expire_approvals, get_approval, insert_approval, list_approvals,
    reopen_approval, set_approval_note,
};
use rusqlite::{Connection, params};

const DAY: i64 = 86_400;

fn open() -> Store {
    let st = Store::open_in_memory().expect("open");
    st.conn()
        .execute_batch(
            "INSERT INTO series (id, title_romaji, updated_at) VALUES (7, 'Show', 0), (8, 'Other', 0);",
        )
        .expect("seed series");
    st
}

/// A `releases` row as the planner stores one (`parsed_json` holds the parsed group).
fn release(c: &Connection, hash: &str, title: &str, group: Option<&str>, batch: bool) {
    let parsed = group.map_or_else(|| "{}".to_owned(), |g| format!(r#"{{"Group":"{g}"}}"#));
    c.execute(
        "INSERT INTO releases (infohash, source, title, link, view_url, size, seeders, parsed_json, is_batch, first_seen, last_seen)
         VALUES (?1, 'nyaa', ?2, ?3, ?4, 1234, 56, ?5, ?6, 0, 0)",
        params![
            hash,
            title,
            format!("https://nyaa.si/download/{hash}.torrent"),
            format!("https://nyaa.si/view/{hash}"),
            parsed,
            batch
        ],
    )
    .expect("insert release");
}

fn new(hash: &str, created_at: i64) -> NewApproval {
    NewApproval {
        series_id: 7,
        info_hash: hash.to_owned(),
        episodes: vec![1, 2],
        ep_from: Some(1),
        ep_to: Some(2),
        reasons: vec!["best of 3".to_owned()],
        run_id: Some(4),
        created_at,
        expires_at: created_at + 7 * DAY,
    }
}

fn ids(list: &[Approval]) -> Vec<i64> {
    list.iter().map(|a| a.id).collect()
}

#[test]
fn insert_and_get_read_the_release_by_hash() {
    let st = open();
    let c = st.conn();
    release(c, "aa", "[Grp] Show - 01", Some("Grp"), true);
    let id = insert_approval(c, &new("aa", 1000)).expect("insert");
    let a = get_approval(c, id).expect("get");
    assert_eq!(
        a,
        Approval {
            id,
            series_id: 7,
            info_hash: "aa".into(),
            title: "[Grp] Show - 01".into(),
            link: "https://nyaa.si/download/aa.torrent".into(),
            view_url: "https://nyaa.si/view/aa".into(),
            source: "nyaa".into(),
            group: "Grp".into(),
            size: 1234,
            seeders: 56,
            batch: true,
            episodes: vec![1, 2],
            ep_from: Some(1),
            ep_to: Some(2),
            reasons: vec!["best of 3".into()],
            run_id: Some(4),
            status: ApprovalStatus::Pending,
            created_at: 1000,
            expires_at: 1000 + 7 * DAY,
            decided_at: None,
            decided_by: String::new(),
            note: String::new(),
        }
    );
    assert!(matches!(get_approval(c, 999), Err(store::Error::NotFound)));
}

#[test]
fn a_missing_release_reads_as_empty_and_the_hash_matches_any_case() {
    let st = open();
    let c = st.conn();
    release(c, "ABCD", "[Grp] Upper", None, false);
    let upper = insert_approval(c, &new("abcd", 1000)).expect("insert");
    let lower = insert_approval(c, &new("EFAB", 1000)).expect("insert");
    release(c, "efab", "[X] lower", Some("X"), false);
    let missing = insert_approval(c, &new("ffff", 1000)).expect("insert");
    let a = get_approval(c, upper).expect("get");
    assert_eq!(
        (a.title.as_str(), a.group.as_str(), a.batch),
        ("[Grp] Upper", "", false),
        "no group parsed: empty"
    );
    assert_eq!(a.info_hash, "abcd", "the approval's hash as stored");
    let b = get_approval(c, lower).expect("get");
    assert_eq!(
        (b.info_hash.as_str(), b.title.as_str()),
        ("EFAB", "[X] lower")
    );
    let m = get_approval(c, missing).expect("get");
    assert_eq!(
        (
            m.title.as_str(),
            m.link.as_str(),
            m.view_url.as_str(),
            m.source.as_str()
        ),
        ("", "", "", "")
    );
    assert_eq!(
        (m.group.as_str(), m.size, m.seeders, m.batch),
        ("", 0, 0, false)
    );
    assert_eq!(
        list_approvals(c, 0, &[]).expect("list").len(),
        3,
        "one row each"
    );
}

#[test]
fn a_release_in_two_cases_gives_one_row_preferring_the_exact_hash() {
    let st = open();
    let c = st.conn();
    release(c, "ABCD", "upper", None, false);
    release(c, "abcd", "exact", None, false);
    let id = insert_approval(c, &new("abcd", 1000)).expect("insert");
    assert_eq!(get_approval(c, id).expect("get").title, "exact");
    assert_eq!(list_approvals(c, 0, &[]).expect("list").len(), 1);
}

#[test]
fn insert_stores_empty_lists_and_no_run() {
    let st = open();
    let c = st.conn();
    let mut n = new("aa", 1000);
    n.episodes = Vec::new();
    n.reasons = Vec::new();
    n.run_id = None;
    n.ep_from = None;
    n.ep_to = Some(3);
    let id = insert_approval(c, &n).expect("insert");
    let (eps, reasons, run, status, by): (String, String, Option<i64>, String, String) = c
        .query_row(
            "SELECT episodes, reasons, run_id, status, decided_by FROM approvals WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .expect("row");
    assert_eq!(
        (
            eps.as_str(),
            reasons.as_str(),
            run,
            status.as_str(),
            by.as_str()
        ),
        ("[]", "[]", None, "pending", "")
    );
    let a = get_approval(c, id).expect("get");
    assert_eq!(
        (a.ep_from, a.ep_to),
        (None, None),
        "a range needs both ends"
    );
    let mut zero = new("bb", 1000);
    zero.run_id = Some(0);
    let id = insert_approval(c, &zero).expect("insert");
    assert_eq!(
        get_approval(c, id).expect("get").run_id,
        None,
        "run 0 is no run"
    );
}

#[test]
fn list_pending_oldest_first_then_decided_newest_first() {
    let st = open();
    let c = st.conn();
    let pa = insert_approval(c, &new("a", 100)).expect("insert");
    let pb = insert_approval(c, &new("b", 100)).expect("insert");
    let pd = insert_approval(c, &new("d", 100)).expect("insert");
    let pe = insert_approval(c, &new("e", 100)).expect("insert");
    let pf = insert_approval(c, &new("f", 100)).expect("insert");
    assert!(decide_approval(c, pb, ApprovalStatus::Approved, "user", 200).expect("decide"));
    assert!(decide_approval(c, pe, ApprovalStatus::Rejected, "user", 200).expect("decide"));
    assert_eq!(
        ids(&list_approvals(c, 0, &[]).expect("list")),
        vec![pa, pd, pf, pe, pb]
    );
    assert_eq!(ids(&list_approvals(c, 2, &[]).expect("list")), vec![pa, pd]);
    assert_eq!(
        ids(
            &list_approvals(c, 0, &[ApprovalStatus::Approved, ApprovalStatus::Rejected])
                .expect("list")
        ),
        vec![pe, pb]
    );
    assert_eq!(
        ids(&list_approvals(c, 0, &[ApprovalStatus::Pending]).expect("list")),
        vec![pa, pd, pf]
    );
    assert!(
        list_approvals(c, 0, &[ApprovalStatus::Expired])
            .expect("list")
            .is_empty()
    );
    assert_eq!(count_pending_approvals(c).expect("count"), 3);
}

#[test]
fn decide_only_a_pending_unexpired_approval_once() {
    let st = open();
    let c = st.conn();
    let id = insert_approval(c, &new("aa", 1000)).expect("insert");
    let expires = 1000 + 7 * DAY;
    assert!(
        !decide_approval(c, id, ApprovalStatus::Approved, "user", expires).expect("decide"),
        "expires_at is not after now: too late"
    );
    assert!(decide_approval(c, id, ApprovalStatus::Approved, "user", expires - 1).expect("decide"));
    assert!(
        !decide_approval(c, id, ApprovalStatus::Rejected, "user", expires - 1).expect("decide"),
        "decided already"
    );
    assert!(!decide_approval(c, 999, ApprovalStatus::Approved, "user", 1).expect("decide"));
    let a = get_approval(c, id).expect("get");
    assert_eq!(
        (a.status, a.decided_at, a.decided_by.as_str()),
        (ApprovalStatus::Approved, Some(expires - 1), "user")
    );
}

#[test]
fn note_and_reopen() {
    let st = open();
    let c = st.conn();
    let id = insert_approval(c, &new("aa", 1000)).expect("insert");
    set_approval_note(c, id, "added").expect("note");
    assert_eq!(get_approval(c, id).expect("get").note, "added");
    set_approval_note(c, 999, "nobody").expect("a missing id is no error");
    reopen_approval(c, id, "not approved: stays").expect("reopen");
    let a = get_approval(c, id).expect("get");
    assert_eq!(
        (a.status, a.note.as_str()),
        (ApprovalStatus::Pending, "added")
    );
    assert!(decide_approval(c, id, ApprovalStatus::Approved, "user", 2000).expect("decide"));
    reopen_approval(c, id, "add to client: boom").expect("reopen");
    let a = get_approval(c, id).expect("get");
    assert_eq!(
        (
            a.status,
            a.decided_at,
            a.decided_by.as_str(),
            a.note.as_str()
        ),
        (ApprovalStatus::Pending, None, "", "add to client: boom")
    );
    assert!(decide_approval(c, id, ApprovalStatus::Rejected, "user", 2000).expect("decide"));
    reopen_approval(c, id, "rejected stays").expect("reopen");
    assert_eq!(
        get_approval(c, id).expect("get").status,
        ApprovalStatus::Rejected
    );
}

#[test]
fn expire_marks_overdue_pending_and_purges_old_decided() {
    let st = open();
    let c = st.conn();
    let now = 1_000 * DAY;
    let mut overdue = new("a", now - 8 * DAY);
    overdue.expires_at = now;
    let overdue = insert_approval(c, &overdue).expect("insert");
    let fresh = insert_approval(c, &new("b", now)).expect("insert");
    // Created long ago, but decided before it expired.
    let mut long = new("c", now - 200 * DAY);
    long.expires_at = now + DAY;
    let old = insert_approval(c, &long).expect("insert");
    assert!(
        decide_approval(
            c,
            old,
            ApprovalStatus::Rejected,
            "user",
            now - DECIDED_RETENTION - 1
        )
        .expect("decide")
    );
    long.info_hash = "d".into();
    let edge = insert_approval(c, &long).expect("insert");
    assert!(
        decide_approval(
            c,
            edge,
            ApprovalStatus::Approved,
            "user",
            now - DECIDED_RETENTION
        )
        .expect("decide")
    );
    assert_eq!(expire_approvals(c, now).expect("expire"), 1);
    let a = get_approval(c, overdue).expect("get");
    assert_eq!(
        (a.status, a.decided_at, a.decided_by.as_str()),
        (ApprovalStatus::Expired, Some(now), "expiry")
    );
    assert_eq!(
        get_approval(c, fresh).expect("get").status,
        ApprovalStatus::Pending
    );
    assert!(
        matches!(get_approval(c, old), Err(store::Error::NotFound)),
        "purged"
    );
    assert_eq!(
        get_approval(c, edge).expect("get").status,
        ApprovalStatus::Approved,
        "exactly 90 days: kept"
    );
    assert_eq!(expire_approvals(c, now).expect("expire"), 0);
}

#[test]
fn status_texts() {
    for (s, text) in [
        (ApprovalStatus::Pending, "pending"),
        (ApprovalStatus::Approved, "approved"),
        (ApprovalStatus::Rejected, "rejected"),
        (ApprovalStatus::Expired, "expired"),
    ] {
        assert_eq!(s.as_str(), text);
        assert_eq!(ApprovalStatus::parse(text), Some(s));
    }
    assert_eq!(ApprovalStatus::parse("Pending"), None);
    assert_eq!(ApprovalStatus::parse(""), None);
}
