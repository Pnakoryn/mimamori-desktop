//! Following and unfollowing a show with one `AniList` account (#68, step 7), ported from
//! mimamori v0.1.0 `internal/follow`: `Service::follow`, `add_library` and `unfollow` over the
//! list `Syncer` (`store_listsync.rs`). Every case of `testdata/go-oracle/store_follow.json`
//! must give Go's result and error, send the fake account the same calls, leave its list and
//! every table as Go left them, with the same number of rows.
//!
//! Intended differences from Go, and only these:
//! - Go reads the clock; Rust takes `now` (`call.now`): the wanted episodes of a follow are
//!   those at `now` (the generator checked Go's against the same calculation at that time).
//! - Go's service reads the gates of the settings it is given; Rust takes them as `base`
//!   (`call.base`, `config.Defaults()`'s), with the stored `wanted.gates` laid over as before.
//! - `CheckNow` and `Next` are not ported (step 9), so `Followed` has no `check` or `next`.
//! - An error whose Go text holds `json: ` (a stored setting or series override that does not
//!   decode) is matched as any error: the rest is `encoding/json`'s. Every other error text is
//!   exact; `want.invalid`, `no_lists`, `refused`, `list_site` and `not_found` are
//!   `Error::Invalid`, `Error::NoLists`, and the wrapped `listsync::Error`'s `Refused`,
//!   `ListSite` and `is_not_found()`.

mod common;

use common::list_fake::{FakeList, FakeMeta, ext_id, flag, strings};
use mimamori_core::gates::Config;
use mimamori_service::follow::{Error, Request, Service, UnfollowRequest};
use mimamori_service::listsync::{self, List, ListService, Mapping, MediaLookup, Syncer};
use mimamori_service::store::Store;
use serde_json::{Value, json};

/// The functions this test covers, with the number of oracle cases of each.
const CALLS: [(&str, usize); 3] = [("follow", 98), ("add_library", 39), ("unfollow", 61)];

fn fn_of(case: &Value) -> &str {
    case["call"]["fn"].as_str().expect("fn")
}

fn i64_of(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn str_of(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

fn base(case: &Value) -> Config {
    serde_json::from_value(case["call"]["base"].clone())
        .unwrap_or_else(|e| panic!("{}: base: {e}", case["name"]))
}

fn request(case: &Value) -> Request {
    let r = &case["call"]["request"];
    Request {
        anilist_id: i64_of(&r["anilist_id"]),
        external_id: ext_id(&r["external_id"]),
        series_id: i64_of(&r["series_id"]),
        status: str_of(&r["status"]),
        download: str_of(&r["download"]),
    }
}

fn unfollow_request(case: &Value) -> UnfollowRequest {
    let r = &case["call"]["request"];
    UnfollowRequest {
        how: str_of(&r["how"]),
        confirm: r["confirm"].as_bool().expect("confirm"),
    }
}

struct Outcome {
    got: Result<Value, Error>,
    calls: Vec<Value>,
    list_after: Vec<Value>,
    metadata_calls: Option<Vec<Value>>,
}

fn run(st: &mut Store, case: &Value) -> Outcome {
    let call = &case["call"];
    let now = i64_of(&call["now"]);
    let fake = (!call["list"].is_null()).then(|| FakeList::from_call(&call["list"]));
    let meta = (!call["metadata"].is_null()).then(|| FakeMeta::from_call(&call["metadata"]));
    let syncer = fake.as_ref().map(|f| {
        Syncer::new(
            Some(List {
                service: f as &dyn ListService,
                statuses: strings(&call["list"]["statuses"]),
            }),
            meta.as_ref().map(|m| m as &dyn MediaLookup),
            Mapping::default(),
        )
    });
    let svc = Service {
        lists: syncer.as_ref(),
        base: base(case),
    };
    let got = match fn_of(case) {
        "follow" => svc.follow(st, &request(case), now).map(|f| {
            json!({
                "series_id": f.series_id, "series_title": f.series_title, "account": f.account,
                "status": f.status, "added": f.added, "monitored": f.monitored,
                "wanted_count": f.wanted_count, "wanted": f.wanted,
            })
        }),
        "add_library" => svc.add_library(st, i64_of(&call["anilist_id"]), now).map(
            |a| json!({"series_id": a.series_id, "series_title": a.series_title, "added": a.added}),
        ),
        "unfollow" => svc
            .unfollow(st, i64_of(&call["series_id"]), &unfollow_request(case), now)
            .map(|u| {
                json!({
                    "series_id": u.series_id, "series_title": u.series_title, "account": u.account,
                    "status": u.status, "wanted_by": u.wanted_by, "monitored": u.monitored,
                })
            }),
        other => panic!("{}: unknown fn {other}", case["name"]),
    };
    Outcome {
        got,
        calls: fake.as_ref().map_or_else(Vec::new, FakeList::calls),
        list_after: fake.as_ref().map_or_else(Vec::new, FakeList::after),
        metadata_calls: meta.as_ref().map(FakeMeta::calls),
    }
}

fn kinds(e: &Error) -> [(&'static str, bool); 5] {
    let list = match e {
        Error::List(l) => Some(l),
        _ => None,
    };
    [
        ("invalid", matches!(e, Error::Invalid(_))),
        ("no_lists", matches!(e, Error::NoLists)),
        ("refused", matches!(list, Some(listsync::Error::Refused(_)))),
        (
            "list_site",
            matches!(list, Some(listsync::Error::ListSite(_))),
        ),
        ("not_found", list.is_some_and(listsync::Error::is_not_found)),
    ]
}

/// What differs from the case's outcome (empty when nothing does).
fn check(case: &Value, out: Outcome) -> Vec<String> {
    let want = &case["want"];
    let name = &case["name"];
    let mut bad = Vec::new();
    if common::norm(&Value::from(out.calls.clone())) != common::norm(&want["calls"]) {
        bad.push(format!(
            "{name}: the account received {:?}, want {}",
            out.calls, want["calls"]
        ));
    }
    if common::norm(&Value::from(out.list_after.clone())) != common::norm(&want["list_after"]) {
        bad.push(format!(
            "{name}: the list afterwards is {:?}, want {}",
            out.list_after, want["list_after"]
        ));
    }
    // Go's generator leaves the key out (or writes null) when it never looked anything up;
    // absent, null and [] all mean "no lookups".
    let want_meta = want
        .get("metadata_calls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if out.metadata_calls.unwrap_or_default() != want_meta {
        bad.push(format!(
            "{name}: metadata lookups differ, want {want_meta:?}"
        ));
    }
    match out.got {
        Ok(v) if want["error"].is_null() => {
            if common::norm(&v) != common::norm(&want["result"]) {
                bad.push(format!(
                    "{name}: result\n  got  {v}\n  want {}",
                    want["result"]
                ));
            }
        }
        Ok(v) => bad.push(format!("{name}: got {v}, want error {}", want["error"])),
        Err(e) if want["error"].is_null() => bad.push(format!("{name}: unexpected error {e}")),
        Err(e) => {
            let text = want["error"].as_str().expect("error");
            if !text.contains("json: ") && e.to_string() != text {
                bad.push(format!("{name}: error {e:?} ({e}), want {text:?}"));
            }
            for (kind, got) in kinds(&e) {
                if got != flag(want, kind) {
                    bad.push(format!("{name}: {kind} is {got} for {e:?}"));
                }
            }
        }
    }
    bad
}

fn row_counts(st: &Store, case: &Value, masked: &[String]) -> Vec<String> {
    common::TABLES
        .iter()
        .filter_map(|t| {
            let got = common::dump(st.conn(), t, masked).len();
            let want = common::want_rows(case, t, masked).len();
            (got != want).then(|| format!("{}: {t} has {got} rows, want {want}", case["name"]))
        })
        .collect()
}

#[test]
fn every_case_decodes() {
    let file = common::oracle("store_follow.json");
    let cases = common::cases(&file);
    let masked = common::masked(&file);
    for (fn_name, n) in CALLS {
        let got = cases.iter().filter(|c| fn_of(c) == fn_name).count();
        assert_eq!(got, n, "cases of {fn_name}");
    }
    assert_eq!(
        cases.len(),
        CALLS.iter().map(|(_, n)| n).sum::<usize>(),
        "every case is of a covered fn"
    );
    for case in cases {
        let name = &case["name"];
        let call = &case["call"];
        let _ = base(case);
        match fn_of(case) {
            "follow" => drop(request(case)),
            "unfollow" => drop(unfollow_request(case)),
            _ => {}
        }
        if !call["list"].is_null() {
            let _ = FakeList::from_call(&call["list"]);
        }
        if !call["metadata"].is_null() {
            let _ = FakeMeta::from_call(&call["metadata"]);
        }
        let st = common::seeded(case);
        let mut seed = case["seed"].as_object().cloned().unwrap_or_default();
        common::to_desktop(&mut seed);
        for t in common::TABLES {
            let rows = seed.get(t).and_then(Value::as_array).map_or(0, Vec::len);
            let seeded = common::dump(st.conn(), t, &masked).len();
            assert_eq!(seeded, rows, "{name}: seeded rows of {t}");
            let _ = common::want_rows(case, t, &masked);
        }
    }
}

#[test]
fn follow_matches_go() {
    let file = common::oracle("store_follow.json");
    let masked = common::masked(&file);
    let cases = common::cases(&file);
    let mut bad = Vec::new();
    for case in cases {
        let mut st = common::seeded(case);
        let out = run(&mut st, case);
        bad.extend(check(case, out));
        bad.extend(common::compare_tables(st.conn(), case, &masked));
        bad.extend(row_counts(&st, case, &masked));
    }
    common::assert_none("follow", &bad, cases.len());
}
