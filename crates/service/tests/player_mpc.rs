//! The MPC-HC / MPC-BE adapter (step 10): `docs/research/player-tracking.md`, "MPC-HC (clsid2)
//! and MPC-BE". The adapter polls `GET /variables.html` (one element per variable, `id` = its
//! name; `position` and `duration` in ms; `state` 0 stopped, 1 paused, 2 playing) and turns the
//! differences into player events. The page below has the research's shape; MPC itself was not
//! available, so it is not a capture (a host step compares a real page).

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use mimamori_service::player::mpc::{self, Mpc, Poller, Vars};
use mimamori_service::player::{EndReason, LaunchRequest, PlayerEvent};

fn page(filepath: &str, state: i64, position_ms: u64, duration_ms: u64) -> String {
    let statestring = match state {
        0 => "Stopped",
        1 => "Paused",
        2 => "Playing",
        _ => "N/A",
    };
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <title>MPC-HC WebServer - Variables</title>\n</head>\n<body class=\"page-variables\">\n\
         <p id=\"file\">x.mkv</p>\n<p id=\"filepath\">{filepath}</p>\n\
         <p id=\"filedir\">C:\\Anime</p>\n<p id=\"state\">{state}</p>\n\
         <p id=\"statestring\">{statestring}</p>\n<p id=\"position\">{position_ms}</p>\n\
         <p id=\"positionstring\">00:00:00</p>\n<p id=\"duration\">{duration_ms}</p>\n\
         <p id=\"durationstring\">00:00:00</p>\n<p id=\"volumelevel\">100</p>\n\
         <p id=\"muted\">0</p>\n<p id=\"playbackrate\">1</p>\n<p id=\"version\">2.3.4</p>\n\
         </body>\n</html>\n"
    )
}

const A: &str = r"C:\Anime\Tom &amp; Jerry\Tom &amp; Jerry - 01.mkv";
const A_PATH: &str = r"C:\Anime\Tom & Jerry\Tom & Jerry - 01.mkv";
const B: &str = r"C:\Anime\Show\Show - 02.mkv";

fn vars(filepath: &str, state: i64, position_ms: f64, duration_ms: f64) -> Vars {
    Vars {
        filepath: filepath.to_owned(),
        state,
        position_ms,
        duration_ms,
        rate: 1.0,
    }
}

#[test]
fn the_variables_page_parses() {
    assert_eq!(
        mpc::parse_variables(&page(A, 2, 61_500, 1_420_500)),
        Some(vars(A_PATH, 2, 61_500.0, 1_420_500.0)),
        "HTML entities in the path are decoded"
    );
    let rate = page(B, 1, 0, 1000).replace(
        "<p id=\"playbackrate\">1</p>",
        "<p id=\"playbackrate\">1.5</p>",
    );
    assert_eq!(mpc::parse_variables(&rate).map(|v| v.rate), Some(1.5));
    let no_rate = page(B, 1, 0, 1000).replace("<p id=\"playbackrate\">1</p>", "");
    assert_eq!(mpc::parse_variables(&no_rate).map(|v| v.rate), Some(1.0));
    assert_eq!(mpc::parse_variables("<html>not MPC</html>"), None);
    let bad = page(B, 2, 0, 1000).replace("<p id=\"position\">0</p>", "<p id=\"position\">x</p>");
    assert_eq!(mpc::parse_variables(&bad), None);
}

#[test]
fn polls_become_player_events() {
    let mut p = Poller::new();
    let mut step = |v: Vars| p.step(&v, 1.0);
    assert_eq!(
        step(vars(A_PATH, 2, 0.0, 60_000.0)),
        [
            PlayerEvent::FileStarted {
                path: PathBuf::from(A_PATH),
                entry: None
            },
            PlayerEvent::Duration(60.0),
            PlayerEvent::Paused(false),
            PlayerEvent::Position(0.0),
        ]
    );
    assert_eq!(
        step(vars(A_PATH, 2, 1000.0, 60_000.0)),
        [PlayerEvent::Position(1.0)]
    );
    assert_eq!(
        step(vars(A_PATH, 1, 1500.0, 60_000.0)),
        [PlayerEvent::Paused(true), PlayerEvent::Position(1.5)]
    );
    assert!(
        step(vars(A_PATH, 1, 1500.0, 60_000.0)).is_empty(),
        "nothing changed"
    );
    assert_eq!(
        step(vars(A_PATH, 2, 3500.0, 60_000.0)),
        [PlayerEvent::Paused(false), PlayerEvent::Position(3.5)],
        "2 s in a 1 s poll at 1x is within the poll plus one second"
    );
    assert_eq!(
        step(vars(A_PATH, 2, 30_000.0, 60_000.0)),
        [PlayerEvent::Seek, PlayerEvent::Position(30.0)],
        "a forward jump"
    );
    assert_eq!(
        step(vars(A_PATH, 2, 10_000.0, 60_000.0)),
        [PlayerEvent::Seek, PlayerEvent::Position(10.0)],
        "a rewind"
    );
    assert_eq!(
        step(vars(B, 2, 0.0, 1_420_500.0)),
        [
            PlayerEvent::FileEnded {
                entry: None,
                reason: EndReason::Stopped
            },
            PlayerEvent::FileStarted {
                path: PathBuf::from(B),
                entry: None
            },
            PlayerEvent::Duration(1420.5),
            PlayerEvent::Paused(false),
            PlayerEvent::Position(0.0),
        ],
        "another file: the first ends far from its end"
    );
}

#[test]
fn stopping_near_the_end_is_eof() {
    let mut p = Poller::new();
    p.step(&vars(B, 2, 1_418_000.0, 1_420_500.0), 1.0);
    p.step(&vars(B, 2, 1_419_000.0, 1_420_500.0), 1.0);
    // MPC resets the position when it stops: the last playing position decides.
    assert_eq!(
        p.step(&vars(B, 0, 0.0, 1_420_500.0), 1.0),
        [PlayerEvent::FileEnded {
            entry: None,
            reason: EndReason::Eof
        }]
    );
    assert!(
        p.step(&vars(B, 0, 0.0, 1_420_500.0), 1.0).is_empty(),
        "ends once"
    );
    assert_eq!(
        p.step(&vars(B, 2, 0.0, 1_420_500.0), 1.0)[0],
        PlayerEvent::FileStarted {
            path: PathBuf::from(B),
            entry: None
        },
        "playing it again starts it again"
    );
    assert_eq!(
        p.step(&vars("", -1, 0.0, 0.0), 1.0),
        [PlayerEvent::FileEnded {
            entry: None,
            reason: EndReason::Stopped
        }],
        "the file was closed"
    );
}

#[test]
fn a_faster_rate_widens_the_jump_window() {
    let mut p = Poller::new();
    let mut v = vars(B, 2, 0.0, 600_000.0);
    v.rate = 2.0;
    p.step(&v, 1.0);
    v.position_ms = 2900.0;
    assert_eq!(p.step(&v, 1.0), [PlayerEvent::Position(2.9)]);
    v.position_ms = 6000.0;
    assert_eq!(
        p.step(&v, 1.0),
        [PlayerEvent::Seek, PlayerEvent::Position(6.0)]
    );
}

#[test]
fn launch_arguments() {
    let m = Mpc::new(PathBuf::from(r"C:\Program Files\MPC-HC\mpc-hc64.exe"));
    assert_eq!(m.poll, Duration::from_secs(1));
    assert_eq!(m.ready_timeout, Duration::from_secs(5));
    let r = LaunchRequest {
        files: vec![PathBuf::from(B)],
        start: Some(61.5),
        extra_args: vec!["/fullscreen".to_owned()],
    };
    assert_eq!(
        m.args(13_579, &r),
        [
            "/fullscreen",
            B,
            "/new",
            "/play",
            "/webport",
            "13579",
            "/start",
            "61500"
        ]
    );
    let r = LaunchRequest {
        start: None,
        extra_args: Vec::new(),
        ..r
    };
    assert_eq!(m.args(1, &r), [B, "/new", "/play", "/webport", "1"]);
}

#[test]
fn a_loopback_only_server_is_not_exposed() {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let port = l.local_addr().expect("addr").port();
    assert_eq!(mpc::lan_exposure(port), None);
    let w = mpc::exposure_warning("192.168.1.20:13579".parse().expect("addr"));
    assert!(w.contains("192.168.1.20:13579"), "{w}");
    assert!(w.contains("localhost only"), "{w}");
}

/// A fake MPC: answers each `GET /variables.html` with the next page, then stops listening.
/// Without a player process the session ends after three failed polls.
#[test]
fn a_session_follows_the_pages() {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let port = l.local_addr().expect("addr").port();
    let pages = vec![
        page(B, 2, 0, 60_000),
        page(B, 2, 1000, 60_000),
        page(B, 2, 59_000, 60_000),
        page(B, 0, 0, 60_000),
    ];
    let server = thread::spawn(move || {
        for body in pages {
            let (mut c, _) = l.accept().expect("accept");
            let mut r = BufReader::new(c.try_clone().expect("clone"));
            let mut first = String::new();
            r.read_line(&mut first).expect("request line");
            assert!(first.starts_with("GET /variables.html "), "{first}");
            loop {
                let mut h = String::new();
                r.read_line(&mut h).expect("header");
                if h == "\r\n" || h.is_empty() {
                    break;
                }
            }
            write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("answer");
        }
    });
    let s = mpc::attach(port, None, Duration::from_millis(20)).expect("attach");
    let mut got = Vec::new();
    loop {
        let e = s
            .events()
            .recv_timeout(Duration::from_secs(10))
            .expect("an event in time");
        let done = matches!(e, PlayerEvent::Exited { .. });
        got.push(e);
        if done {
            break;
        }
    }
    server.join().expect("server");
    assert_eq!(
        got,
        [
            PlayerEvent::FileStarted {
                path: PathBuf::from(B),
                entry: None
            },
            PlayerEvent::Duration(60.0),
            PlayerEvent::Paused(false),
            PlayerEvent::Position(0.0),
            PlayerEvent::Position(1.0),
            PlayerEvent::Seek,
            PlayerEvent::Position(59.0),
            PlayerEvent::FileEnded {
                entry: None,
                reason: EndReason::Eof
            },
            PlayerEvent::Exited { code: None },
        ]
    );
}
