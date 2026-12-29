//! The desktop's full list fields (#68): `Client::list_full` and `Client::save_full`, which
//! read and write what Go's `list`/`save_entry` leave out (score, rewatches, notes, dates and
//! `updatedAt`), and `AniListService`, the blocking `listsync::ListService` over the client.
//! Against the scripted fake server; no network.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use mimamori_core::metadata::ExternalId;
use mimamori_service::anilist::{Client, FullEntry, FullUpdate, Now, Options, Sleep};
use mimamori_service::anilist_service::AniListService;
use mimamori_service::listsync::{Edit, EntryUpdate, ListService, MediaLookup, NotFound};
use serde_json::json;

#[path = "common/fake_http.rs"]
mod fake_http;

use fake_http::{Reply, Request, Server};

const VIEWER: &str = r#"{"data":{"Viewer":{"id":42,"name":"alice","mediaListOptions":{"scoreFormat":"POINT_10_DECIMAL"}}}}"#;

/// One media as `AniList` sends it inside an entry.
const MEDIA: &str = r#"{"id":1003,"idMal":2003,
 "title":{"romaji":"Mori no Tomodachi","english":"Friends of the Forest","native":null},
 "synonyms":[],"format":"TV","status":"FINISHED","episodes":12,"seasonYear":2020,
 "nextAiringEpisode":null,"relations":{"edges":[]}}"#;

fn ok(body: &str) -> Reply {
    Reply {
        status: 200,
        headers: BTreeMap::new(),
        body: body.to_owned(),
        ..Reply::default()
    }
}

fn client(server: &Server) -> Client {
    let now: Now = Arc::new(|| Duration::from_hours(500_000));
    let sleep: Sleep = Arc::new(|_| Box::pin(async {}));
    Client::new(Options {
        url: server.url().to_owned(),
        token: Some("tok".to_owned()),
        now,
        sleep,
    })
}

fn anilist(id: &str) -> ExternalId {
    ExternalId {
        namespace: "anilist".to_owned(),
        id: id.to_owned(),
    }
}

/// The list reply: one complete entry, and one with every optional field null.
fn list_reply() -> String {
    format!(
        r#"{{"data":{{"MediaListCollection":{{"hasNextChunk":false,"lists":[{{"entries":[
{{"status":"COMPLETED","progress":12,"score":8.5,"repeat":2,"notes":"great",
  "startedAt":{{"year":2026,"month":3,"day":null}},"completedAt":{{"year":2026,"month":4,"day":9}},
  "updatedAt":1799000000,"media":{MEDIA}}},
{{"status":"PLANNING","progress":0,"score":0,"repeat":0,"notes":null,
  "startedAt":{{"year":null,"month":null,"day":null}},"completedAt":null,
  "updatedAt":null,"media":{}}}
]}}]}}}}}}"#,
        MEDIA.replace("1003", "1004").replace("2003", "2004")
    )
}

fn finish(server: Server, script_len: usize) -> Vec<Request> {
    let (requests, unused) = server.finish(script_len);
    assert_eq!(unused, 0, "unused replies");
    requests
}

#[tokio::test]
async fn list_full_reads_every_field() {
    let server = Server::start(vec![ok(VIEWER), ok(&list_reply())]);
    let got = client(&server).list_full(&[]).await.expect("list_full");
    let requests = finish(server, 2);

    assert_eq!(got.len(), 2);
    let FullEntry {
        entry,
        score,
        repeat,
        notes,
        started_at,
        completed_at,
        updated_at,
    } = &got[0];
    assert_eq!(entry.id, anilist("1003"));
    assert_eq!((entry.status.as_str(), entry.progress), ("COMPLETED", 12));
    assert_eq!((*score, *repeat, notes.as_str()), (8.5, 2, "great"));
    assert_eq!(
        (started_at.as_str(), completed_at.as_str()),
        ("2026-03", "2026-04-09")
    );
    assert_eq!(*updated_at, Some(1_799_000_000));

    let b = &got[1];
    assert_eq!(b.entry.id, anilist("1004"));
    assert_eq!((b.score, b.repeat, b.notes.as_str()), (0.0, 0, ""));
    assert_eq!((b.started_at.as_str(), b.completed_at.as_str()), ("", ""));
    assert_eq!(b.updated_at, None);

    // The viewer, then one chunk with Go's paging variables.
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].variables,
        json!({"userId": 42, "statuses": null, "chunk": 1, "perChunk": 500})
    );
    let q = &requests[1].query;
    for field in [
        "score",
        "repeat",
        "notes",
        "startedAt { year month day }",
        "completedAt { year month day }",
        "updatedAt",
    ] {
        assert!(q.contains(field), "list query lacks {field}: {q}");
    }
}

#[tokio::test]
async fn list_full_rejects_a_bad_date_from_the_server() {
    let body = list_reply().replace(r#""month":4,"day":9"#, r#""month":null,"day":9"#);
    let server = Server::start(vec![ok(VIEWER), ok(&body)]);
    let err = client(&server)
        .list_full(&[])
        .await
        .expect_err("day without month");
    finish(server, 2);
    assert!(err.to_string().starts_with("anilist: "), "{err}");
}

fn saved(fields: &str) -> String {
    format!(r#"{{"data":{{"SaveMediaListEntry":{{"id":9,{fields},"media":{MEDIA}}}}}}}"#)
}

#[tokio::test]
async fn save_full_sends_only_the_set_fields() {
    let reply = saved(
        r#""status":"CURRENT","progress":3,"score":0,"repeat":1,"notes":"",
           "startedAt":{"year":2026,"month":3,"day":null},"completedAt":{"year":null,"month":null,"day":null},
           "updatedAt":1800000001"#,
    );
    let server = Server::start(vec![ok(&reply), ok(&reply)]);
    let c = client(&server);
    let all = FullUpdate {
        status: Some("CURRENT".to_owned()),
        progress: Some(3),
        score: Some(0.0),
        repeat: Some(1),
        notes: Some(String::new()),
        started_at: Some("2026-03".to_owned()),
        completed_at: Some("2026".to_owned()),
    };
    let got = c
        .save_full(&anilist("1003"), &all)
        .await
        .expect("save_full");
    let only_notes = FullUpdate {
        notes: Some("n".to_owned()),
        ..FullUpdate::default()
    };
    c.save_full(&anilist("1003"), &only_notes)
        .await
        .expect("save_full notes");
    let requests = finish(server, 2);

    assert_eq!(
        (got.entry.status.as_str(), got.entry.progress),
        ("CURRENT", 3)
    );
    assert_eq!((got.score, got.repeat, got.notes.as_str()), (0.0, 1, ""));
    assert_eq!(
        (got.started_at.as_str(), got.completed_at.as_str()),
        ("2026-03", "")
    );
    assert_eq!(got.updated_at, Some(1_800_000_001));

    // A score of 0 and empty notes are sent (they clear the field); missing date parts are null.
    assert_eq!(
        requests[0].variables,
        json!({
            "mediaId": 1003, "status": "CURRENT", "progress": 3, "score": 0.0, "repeat": 1,
            "notes": "", "startedAt": {"year": 2026, "month": 3, "day": null},
            "completedAt": {"year": 2026, "month": null, "day": null}
        })
    );
    assert_eq!(
        requests[1].variables,
        json!({"mediaId": 1003, "notes": "n"})
    );
    for field in ["$repeat: Int", "$notes: String", "updatedAt"] {
        assert!(
            requests[0].query.contains(field),
            "save query lacks {field}"
        );
    }
}

#[tokio::test]
async fn save_full_checks_its_input_before_any_request() {
    let server = Server::start(vec![]);
    let c = client(&server);
    let bad = |u: FullUpdate| u;
    for (u, want) in [
        (
            bad(FullUpdate {
                status: Some("WATCHING".into()),
                ..FullUpdate::default()
            }),
            "anilist: unknown list status \"WATCHING\"",
        ),
        (
            bad(FullUpdate {
                progress: Some(-1),
                ..FullUpdate::default()
            }),
            "anilist: progress -1",
        ),
        (
            bad(FullUpdate {
                repeat: Some(-1),
                ..FullUpdate::default()
            }),
            "anilist: repeat count -1",
        ),
        (
            bad(FullUpdate {
                started_at: Some("2026-13".into()),
                ..FullUpdate::default()
            }),
            "anilist: invalid date \"2026-13\"",
        ),
        (
            bad(FullUpdate {
                completed_at: Some("26".into()),
                ..FullUpdate::default()
            }),
            "anilist: invalid date \"26\"",
        ),
        (
            bad(FullUpdate {
                started_at: Some("2026-02-30".into()),
                ..FullUpdate::default()
            }),
            "anilist: invalid date \"2026-02-30\"",
        ),
        (
            bad(FullUpdate {
                started_at: Some(String::new()),
                ..FullUpdate::default()
            }),
            "anilist: invalid date \"\"",
        ),
    ] {
        let err = c.save_full(&anilist("1003"), &u).await.expect_err(want);
        assert_eq!(err.to_string(), want);
    }
    let err = c
        .save_full(
            &ExternalId {
                namespace: "mal".into(),
                id: "1".into(),
            },
            &FullUpdate::default(),
        )
        .await;
    assert!(err.is_err());
    let requests = finish(server, 0);
    assert!(requests.is_empty(), "{requests:?}");
}

#[tokio::test]
async fn save_full_not_found_is_marked() {
    let server = Server::start(vec![Reply {
        status: 404,
        headers: BTreeMap::new(),
        body: r#"{"errors":[{"message":"Not Found.","status":404}],"data":null}"#.to_owned(),
        ..Reply::default()
    }]);
    let err = client(&server)
        .save_full(
            &anilist("1003"),
            &FullUpdate {
                progress: Some(1),
                ..FullUpdate::default()
            },
        )
        .await
        .expect_err("404");
    finish(server, 1);
    assert!(err.is_not_found(), "{err}");
    assert_eq!(err.to_string(), "anilist: anime 1003: not found");
}

// ---- the blocking adapter -----------------------------------------------------------

#[test]
fn service_lists_with_the_desktop_fields() {
    let server = Server::start(vec![ok(VIEWER), ok(VIEWER), ok(&list_reply())]);
    let svc = AniListService::new(client(&server)).expect("service");
    assert!(svc.can_write());
    let acct = svc.viewer().expect("viewer");
    assert_eq!(
        (
            acct.id.as_str(),
            acct.name.as_str(),
            acct.score_format.as_str()
        ),
        ("42", "alice", "POINT_10_DECIMAL")
    );
    let got = svc.list(&["COMPLETED", "PLANNING"]).expect("list");
    let requests = finish(server, 3);
    assert_eq!(
        requests[2].variables["statuses"],
        json!(["COMPLETED", "PLANNING"])
    );

    assert_eq!(got.len(), 2);
    let e = &got[0];
    assert_eq!(e.id, anilist("1003"));
    assert_eq!(e.media.id, anilist("1003"));
    assert!(e.ids.contains(&ExternalId {
        namespace: "mal".into(),
        id: "2003".into()
    }));
    assert_eq!(
        (e.status.as_str(), e.progress, e.score, e.repeat_count),
        ("COMPLETED", 12, 8.5, 2)
    );
    assert_eq!(
        (
            e.started_at.as_str(),
            e.completed_at.as_str(),
            e.notes.as_str()
        ),
        ("2026-03", "2026-04-09", "great")
    );
    assert_eq!(e.updated_at, Some(1_799_000_000));
    assert_eq!(got[1].updated_at, None);
}

#[test]
fn service_saves_edits_and_entries() {
    let reply = saved(
        r#""status":"PAUSED","progress":4,"score":6,"repeat":0,"notes":"x",
           "startedAt":null,"completedAt":null,"updatedAt":1800000002"#,
    );
    let server = Server::start(vec![ok(&reply), ok(&reply)]);
    let svc = AniListService::new(client(&server)).expect("service");
    let edit = Edit {
        status: Some("PAUSED".into()),
        score: Some(6.0),
        notes: Some("x".into()),
        ..Edit::default()
    };
    let e = svc.save_edit(&anilist("1003"), &edit).expect("save_edit");
    assert_eq!(
        (e.status.as_str(), e.progress, e.score, e.notes.as_str()),
        ("PAUSED", 4, 6.0, "x")
    );
    assert_eq!(e.updated_at, Some(1_800_000_002));
    let e = svc
        .save_entry(
            &anilist("1003"),
            &EntryUpdate {
                status: "PAUSED".into(),
                progress: Some(4),
            },
        )
        .expect("save_entry");
    assert_eq!(e.progress, 4);
    let requests = finish(server, 2);
    assert_eq!(
        requests[0].variables,
        json!({"mediaId": 1003, "status": "PAUSED", "score": 6.0, "notes": "x"})
    );
    assert_eq!(
        requests[1].variables,
        json!({"mediaId": 1003, "status": "PAUSED", "progress": 4})
    );
}

#[test]
fn service_not_found_is_listsync_not_found() {
    let not_found = Reply {
        status: 404,
        headers: BTreeMap::new(),
        body: r#"{"errors":[{"message":"Not Found.","status":404}],"data":null}"#.to_owned(),
        ..Reply::default()
    };
    let server = Server::start(vec![not_found.clone(), not_found]);
    let svc = AniListService::new(client(&server)).expect("service");
    let err = svc
        .save_edit(
            &anilist("1003"),
            &Edit {
                progress: Some(1),
                ..Edit::default()
            },
        )
        .expect_err("404");
    assert!(err.downcast_ref::<NotFound>().is_some(), "{err}");
    assert_eq!(err.to_string(), "anilist: anime 1003: not found");
    let err = svc
        .save_entry(
            &anilist("1003"),
            &EntryUpdate {
                status: "CURRENT".into(),
                progress: None,
            },
        )
        .expect_err("404");
    assert!(err.downcast_ref::<NotFound>().is_some(), "{err}");
    finish(server, 2);
}

#[test]
fn service_looks_media_up() {
    let body = format!(r#"{{"data":{{"Page":{{"media":[{MEDIA}]}}}}}}"#);
    let server = Server::start(vec![ok(&body)]);
    let svc = AniListService::new(client(&server)).expect("service");
    let got = svc.lookup(&[anilist("1003")]).expect("lookup");
    finish(server, 1);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, anilist("1003"));
}

#[test]
fn service_errors_are_the_clients_texts() {
    let server = Server::start(vec![Reply {
        status: 401,
        headers: BTreeMap::new(),
        body: r#"{"errors":[{"message":"Invalid token","status":401}],"data":null}"#.to_owned(),
        ..Reply::default()
    }]);
    let svc = AniListService::new(client(&server)).expect("service");
    let err = svc.viewer().expect_err("401");
    finish(server, 1);
    assert!(err.downcast_ref::<NotFound>().is_none());
    assert!(err.to_string().starts_with("anilist: "), "{err}");
}
