//! The engine trait (#109, P1): the contract on `FakeEngine`, the error texts, the refusal
//! helpers (Go's `Torrent.Refused` and `FileInTheWay`, client.go) and `Lister`, the adapter the
//! wanted calculation reads the engine through.

mod common;

use std::path::Path;

use common::absolute;
use common::engine_contract::{self, temp_dir};
use common::engine_fake::{Call, FakeEngine, Op, refusal_text, status};
use mimamori_service::client::{TorrentLister, TorrentState};
use mimamori_service::engine::{
    self, AddRequest, CLIENT_STATE_REFUSED, Error, Lister, Source, State, TorrentEngine,
};

#[test]
fn contract_on_the_fake() {
    let dir = temp_dir("fake-contract");
    let torrents = engine_contract::torrents(&dir);
    let fake = FakeEngine::new();
    for t in &torrents {
        fake.register(t);
    }
    engine_contract::run(&fake, &dir, &torrents);
}

#[test]
fn error_texts() {
    let cases = [
        (Error::Closed, "engine: shut down"),
        (
            Error::Refused {
                path: "/library/Show/ep1.mkv".to_owned(),
            },
            "/library/Show/ep1.mkv already exists; the torrent would write over it",
        ),
        (
            Error::HashMismatch {
                got: "aaaa".to_owned(),
                want: "bbbb".to_owned(),
            },
            "engine: the torrent's info hash is aaaa, not the release's bbbb",
        ),
        (
            Error::Invalid("engine: the add names no torrent".to_owned()),
            "engine: the add names no torrent",
        ),
        (
            Error::NotFound("abcd".to_owned()),
            "engine: no torrent abcd",
        ),
        (Error::Store("sqlite: busy".to_owned()), "sqlite: busy"),
        (
            Error::Failed("tracker said no".to_owned()),
            "tracker said no",
        ),
    ];
    for (e, want) in cases {
        assert_eq!(e.to_string(), want, "{e:?}");
    }
}

#[test]
fn refusal_helpers() {
    let file = absolute("/library/Show/ep1.mkv");
    let mut t = status("ABCD", "abcd", "/library/Show", Some(1));
    assert_eq!(t.hash, "abcd", "the fake lower-cases hashes");
    assert!(!t.refused());
    assert_eq!(t.file_in_the_way(), None);
    t.state = State::Failed;
    CLIENT_STATE_REFUSED.clone_into(&mut t.client_state);
    t.error = refusal_text(&file);
    assert!(t.refused());
    assert_eq!(t.file_in_the_way(), Some(file.as_str()));
    t.client_state = "error".to_owned();
    assert!(!t.refused(), "a failure that is no refusal");
    // Go's FileInTheWay: the suffix, and an absolute path before it.
    let cases = [
        (
            "/a/b already exists; the torrent would write over it",
            (!cfg!(windows)).then_some("/a/b"),
        ),
        (
            "C:/a/b already exists; the torrent would write over it",
            cfg!(windows).then_some("C:/a/b"),
        ),
        ("a/b already exists; the torrent would write over it", None),
        ("/a/b already exists", None),
        ("", None),
        ("stalled: no progress for 6h0m0s", None),
    ];
    for (reason, want) in cases {
        assert_eq!(engine::file_in_the_way(reason), want, "{reason:?}");
    }
}

#[test]
fn lister_lists_every_torrent() {
    let fake = FakeEngine::new();
    let mut a = status("bbbb", "b", "/library/B", None);
    a.state = State::Completed;
    fake.set(a);
    fake.set(status("AAAA", "a", "/library/A", Some(4)));
    let got = Lister(&fake).list("mimamori").expect("list");
    let got: Vec<(String, TorrentState)> = got.into_iter().map(|t| (t.hash, t.state)).collect();
    assert_eq!(
        got,
        vec![
            ("aaaa".to_owned(), TorrentState::Queued),
            ("bbbb".to_owned(), TorrentState::Completed),
        ],
        "every engine torrent is ours, whatever the tag"
    );
    fake.fail(Op::List, Some("connection refused".to_owned()));
    let err = Lister(&fake).list("").expect_err("a failed list");
    assert_eq!(err.to_string(), "connection refused");
}

#[test]
fn a_link_refusal_is_listed_and_replaced_by_a_new_try() {
    let fake = FakeEngine::new();
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let req = AddRequest {
        info_hash: hash.to_owned(),
        source: Source::Link(format!("magnet:?xt=urn:btih:{hash}")),
        save_path: absolute("/library/Show").into(),
        series_id: Some(5),
        paused: false,
        reuse_files: false,
    };
    fake.refuse(hash, true);
    fake.add(&req)
        .expect("a link add returns before the refusal");
    let t = fake.get(hash).expect("listed");
    assert!(t.refused());
    assert_eq!(
        t.file_in_the_way(),
        Path::new(&absolute("/library/Show")).join(hash).to_str()
    );
    fake.refuse(hash, false);
    fake.add(&req).expect("a new try");
    let t = fake.get(hash).expect("listed");
    assert!(!t.refused(), "the refusal was replaced: {t:?}");
    assert_eq!(t.state, State::Queued);
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| matches!(c, Call::Add(_)))
            .count(),
        2
    );
}

#[test]
fn failures_on_request() {
    let fake = FakeEngine::new();
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let req = AddRequest {
        info_hash: hash.to_owned(),
        source: Source::Link("https://nyaa.si/download/1.torrent".to_owned()),
        save_path: absolute("/library/Show").into(),
        series_id: None,
        paused: true,
        reuse_files: false,
    };
    fake.fail_add(hash, Some("add refused".to_owned()));
    assert_eq!(fake.add(&req), Err(Error::Failed("add refused".to_owned())));
    fake.fail_add(hash, None);
    fake.add(&req).expect("add");
    assert!(fake.get(hash).expect("listed").stopped, "paused add");
    fake.fail(Op::Remove, Some("remove failed".to_owned()));
    assert_eq!(
        fake.remove(hash, false),
        Err(Error::Failed("remove failed".to_owned()))
    );
    fake.fail(Op::Remove, None);
    fake.delete(hash);
    assert!(fake.list().expect("list").is_empty(), "vanished");
    assert_eq!(
        fake.take_calls(),
        vec![
            Call::Add(req.clone()),
            Call::Add(req.clone()),
            Call::Remove {
                hash: hash.to_owned(),
                delete_files: false
            },
            Call::List,
        ]
    );
    assert!(fake.calls().is_empty());
}
