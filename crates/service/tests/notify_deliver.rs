//! Delivery of the notification events (step 10): `orchestrator::deliver::Deliver`, a port of
//! Go's `notify.Manager` (`Emit`, `Problem`) with the desktop's one switch (`notify.enabled`),
//! the kinds the owner chose and the `AniList` login reminder. The Go oracle cases run through
//! `Deliver::with_kinds` in `orchestrator_notify.rs`; this file checks what they do not.

use mimamori_service::app_settings;
use mimamori_service::login::TokenRecord;
use mimamori_service::orchestrator::deliver::{Deliver, NOTIFIED, PROBLEM_TTL};
use mimamori_service::orchestrator::notify::{Event, EventKind};
use mimamori_service::store::{self, Store};

const T0: i64 = 1_792_411_200;
const DAY: i64 = 86_400;

fn ev(kind: EventKind, title: &str, key: &str, repeat: i64) -> Event {
    Event {
        kind,
        title: title.to_owned(),
        message: "text".to_owned(),
        key: key.to_owned(),
        repeat,
    }
}

fn step(name: &str, err: &str) -> Event {
    Event {
        kind: EventKind::Problem,
        title: format!("the {name} step"),
        message: err.to_owned(),
        key: format!("step.{name}"),
        repeat: 0,
    }
}

#[test]
fn the_owners_kinds() {
    use EventKind::{
        Added, Approval, Attention, Completed, DiskSpace, Failed, GroupWait, Problem, Stalled,
        TokenExpiry, Unidentified,
    };
    assert_eq!(
        NOTIFIED,
        [
            Approval,
            Completed,
            DiskSpace,
            Stalled,
            Failed,
            Problem,
            TokenExpiry
        ]
    );
    let st = Store::open_in_memory().expect("store");
    let d = Deliver::new();
    for k in [Added, Attention, Unidentified, GroupWait] {
        assert_eq!(
            d.filter(&st, ev(k, "x", "", 0), T0),
            None,
            "{k:?} is not sent"
        );
    }
    for k in [Approval, Completed, DiskSpace, Stalled, Failed, TokenExpiry] {
        let e = ev(k, "x", "", 0);
        assert_eq!(d.filter(&st, e.clone(), T0), Some(e), "{k:?} is sent");
    }
    assert_eq!(EventKind::TokenExpiry.as_str(), "token_expiry");
}

#[test]
fn the_switch_turns_everything_off() {
    let st = Store::open_in_memory().expect("store");
    app_settings::set_notify(st.conn(), false, T0).expect("off");
    let d = Deliver::new();
    assert_eq!(
        d.filter(&st, ev(EventKind::Completed, "x", "", 0), T0),
        None
    );
    assert_eq!(
        d.problem(&st, "backup", "the daily backup", Some("boom"), T0),
        None
    );
    assert_eq!(
        store::cache_get(st.conn(), "problem.backup", T0).expect("read"),
        None,
        "a failure is stored only while sending (Go's Manager.Problem)"
    );
    app_settings::set_notify(st.conn(), true, T0).expect("on");
    let sent = d
        .problem(&st, "backup", "the daily backup", Some("boom"), T0)
        .expect("the first failure after turning it on is sent");
    assert_eq!(sent.title, "Problem: the daily backup");
}

#[test]
fn a_repeat_waits_its_window_also_across_restarts() {
    let st = Store::open_in_memory().expect("store");
    let e = ev(EventKind::Approval, "1 release waits", "series:7", DAY);
    assert!(Deliver::new().filter(&st, e.clone(), T0).is_some());
    assert_eq!(
        Deliver::new().filter(&st, e.clone(), T0 + 60),
        None,
        "a new Deliver"
    );
    assert!(
        Deliver::new().filter(&st, e.clone(), T0 + DAY).is_some(),
        "window over"
    );
    let unkeyed = ev(EventKind::Approval, "x", "", DAY);
    assert!(Deliver::new().filter(&st, unkeyed.clone(), T0).is_some());
    assert!(
        Deliver::new().filter(&st, unkeyed, T0).is_some(),
        "no key: every time"
    );
}

#[test]
fn a_problem_then_its_recovery_once_each() {
    // Go's TestProblemSendsOnStartAndRecovery (anime-downloader internal/notify/notify_test.go).
    let st = Store::open_in_memory().expect("store");
    let d = Deliver::new();
    let first = d
        .problem(&st, "backup", "the backup", Some("boom"), T0)
        .expect("first failure");
    assert_eq!(
        (first.kind, first.title.as_str(), first.message.as_str()),
        (EventKind::Problem, "Problem: the backup", "boom")
    );
    assert_eq!(
        d.problem(&st, "backup", "the backup", Some("boom"), T0 + 1),
        None
    );
    let back = d
        .problem(&st, "backup", "the backup", None, T0 + 2)
        .expect("recovery");
    assert_eq!(
        (back.title.as_str(), back.message.as_str()),
        ("Recovered: the backup", "It works again.")
    );
    assert_eq!(d.problem(&st, "backup", "the backup", None, T0 + 3), None);
    assert_eq!(PROBLEM_TTL, 400 * DAY, "Go's problemTTL");
}

#[test]
fn step_problems_go_through_problem() {
    let st = Store::open_in_memory().expect("store");
    let d = Deliver::new();
    assert_eq!(
        d.filter(&st, step("sync", ""), T0),
        None,
        "ok and never failed"
    );
    let sent = d.filter_all(
        &st,
        vec![step("sync", "anilist: 500"), step("sync", "anilist: 500")],
        T0,
    );
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].title, "Problem: the sync step");
    assert_eq!(sent[0].message, "anilist: 500");
    let back = d.filter(&st, step("sync", ""), T0 + 60).expect("recovered");
    assert_eq!(back.title, "Recovered: the sync step");
}

fn record(expires_at: Option<i64>) -> TokenRecord {
    TokenRecord {
        saved_at: T0 - 300 * DAY,
        expires_at,
        user_id: 1,
        user_name: "max".to_owned(),
    }
}

#[test]
fn the_login_reminder() {
    let st = Store::open_in_memory().expect("store");
    let d = Deliver::new();
    assert_eq!(d.login_expiry(&st, &record(None), T0), None, "no expiry");
    assert_eq!(
        d.login_expiry(&st, &record(Some(T0 + 15 * DAY)), T0),
        None,
        "more than 14 days left"
    );
    // T0 is 2026-10-19 12:00 UTC; plus 10.5 days is 2026-10-30 00:00 (checked with Python's
    // datetime).
    let e = d
        .login_expiry(&st, &record(Some(T0 + 10 * DAY + DAY / 2)), T0)
        .expect("within 14 days");
    assert_eq!(e.kind, EventKind::TokenExpiry);
    assert_eq!(e.title, "AniList login expires soon");
    assert_eq!(
        e.message,
        "The AniList login expires on 2026-10-30 (in 10 days). Log in again under Settings, AniList."
    );
    assert_eq!((e.key.as_str(), e.repeat), ("anilist", DAY));
    assert_eq!(
        d.login_expiry(&st, &record(Some(T0 + 10 * DAY)), T0 + 3600),
        None,
        "once a day"
    );
    let e = d
        .login_expiry(&st, &record(Some(T0 - DAY)), T0 + DAY)
        .expect("expired, a day later");
    assert_eq!(
        e.message,
        "The AniList login expired on 2026-10-18. Log in again under Settings, AniList."
    );
}
