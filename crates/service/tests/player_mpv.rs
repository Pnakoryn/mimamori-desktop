//! The mpv adapter (step 10) against a fake mpv: a Unix socket or named pipe in the test that checks
//! the commands the adapter sends and answers with mpv's JSON IPC lines. The wire order is the
//! one `docs/research/player-tracking.md` ("mpv 0.42") recorded; the line shapes are mpv's JSON
//! IPC (`{"event":"start-file","playlist_entry_id":1}`, `{"event":"property-change","id":1,
//! "name":"time-pos","data":0.0}`, `{"data":{"playlist_entry_id":1},"request_id":100,
//! "error":"success"}`).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{GenericFilePath, ListenerOptions, Stream};
use mimamori_service::player::mpv::{self, Mpv};
use mimamori_service::player::{EndReason, LaunchRequest, Player, PlayerEvent};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(5);

/// A fresh, empty folder with a short path (a Unix socket path must stay under ~104 bytes).
fn temp_dir(name: &str) -> PathBuf {
    let base = std::env::temp_dir();
    let base = if base.as_os_str().len() > 40 {
        PathBuf::from("/tmp")
    } else {
        base
    };
    let dir = base.join(format!("mm-mpv-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Where the fake mpv of a test listens.
fn endpoint(name: &str) -> PathBuf {
    let dir = temp_dir(name);
    if cfg!(windows) {
        PathBuf::from(format!(r"\\.\pipe\mm-mpv-{}-{name}", std::process::id()))
    } else {
        dir.join("mpv.sock")
    }
}

fn ep(n: u32) -> PathBuf {
    PathBuf::from(format!("/library/Show/Show - {n:02}.mkv"))
}

fn req(files: Vec<PathBuf>, start: Option<f64>) -> LaunchRequest {
    LaunchRequest {
        files,
        start,
        extra_args: Vec::new(),
    }
}

/// The commands the adapter must send first, as JSON values: one `observe_property` per
/// property (id = request id), then one `loadfile` per file (request id 100 + index); the
/// resume point goes only with the first file.
fn handshake(files: &[PathBuf], start: Option<f64>) -> Vec<Value> {
    let mut want: Vec<Value> = [
        "time-pos",
        "duration",
        "pause",
        "eof-reached",
        "playlist-pos",
        "playlist-count",
    ]
    .iter()
    .enumerate()
    .map(|(i, p)| json!({"command": ["observe_property", i + 1, p], "request_id": i + 1}))
    .collect();
    for (i, f) in files.iter().enumerate() {
        let path = f.to_str().expect("utf-8 path");
        let cmd = match start {
            Some(s) if i == 0 => json!(["loadfile", path, "append-play", -1, format!("start={s}")]),
            _ => json!(["loadfile", path, "append-play"]),
        };
        want.push(json!({"command": cmd, "request_id": 100 + i}));
    }
    want
}

/// A fake mpv: accepts one client, reads `expect` command lines, writes `script`, then reads
/// what else the client sends until `stop_after` lines arrived (0: none), and closes.
fn fake_mpv(
    socket: &Path,
    expect: usize,
    script: Vec<String>,
    stop_after: usize,
) -> JoinHandle<(Vec<Value>, Vec<Value>)> {
    let name = socket
        .as_os_str()
        .to_fs_name::<GenericFilePath>()
        .expect("name");
    let listener = ListenerOptions::new()
        .name(name)
        .create_sync()
        .expect("bind");
    thread::spawn(move || {
        let conn = listener.accept().expect("accept");
        let mut r = BufReader::new(&conn);
        let mut w = &conn;
        let read = |r: &mut BufReader<&Stream>, n: usize| -> Vec<Value> {
            (0..n)
                .map(|_| {
                    let mut l = String::new();
                    r.read_line(&mut l).expect("read");
                    serde_json::from_str(&l).expect("a JSON line")
                })
                .collect()
        };
        let first = read(&mut r, expect);
        for l in script {
            w.write_all(l.as_bytes()).expect("write");
            w.write_all(b"\n").expect("write");
        }
        let later = read(&mut r, stop_after);
        (first, later)
    })
}

fn ok(id: u64) -> String {
    json!({"request_id": id, "error": "success", "data": null}).to_string()
}

fn loaded(id: u64, entry: i64) -> String {
    json!({"request_id": id, "error": "success", "data": {"playlist_entry_id": entry}}).to_string()
}

fn prop(id: u64, name: &str, data: &Value) -> String {
    json!({"event": "property-change", "id": id, "name": name, "data": data}).to_string()
}

fn event(name: &str, entry: Option<i64>, reason: Option<&str>) -> String {
    let mut v = json!({ "event": name });
    if let Some(e) = entry {
        v["playlist_entry_id"] = json!(e);
    }
    if let Some(r) = reason {
        v["reason"] = json!(r);
    }
    v.to_string()
}

/// Collects events until `until` matches one (included).
fn collect(rx: &Receiver<PlayerEvent>, until: impl Fn(&PlayerEvent) -> bool) -> Vec<PlayerEvent> {
    let mut out = Vec::new();
    loop {
        let e = rx.recv_timeout(WAIT).expect("an event in time");
        let stop = until(&e);
        out.push(e);
        if stop {
            return out;
        }
    }
}

fn replies(n: usize) -> Vec<String> {
    (1..=6).map(ok).take(n).collect()
}

#[test]
fn two_files_map_to_player_events() {
    let sock = endpoint("two");
    let files = vec![ep(1), ep(2)];
    let mut script = replies(6);
    script.extend([
        loaded(100, 1),
        loaded(101, 2),
        event("start-file", Some(1), None),
        prop(5, "playlist-pos", &json!(0)),
        prop(6, "playlist-count", &json!(2)),
        prop(2, "duration", &json!(60.0)),
        prop(3, "pause", &json!(false)),
        prop(4, "eof-reached", &json!(false)),
        prop(1, "time-pos", &json!(0.0)),
        prop(1, "time-pos", &json!(0.04)),
        prop(1, "time-pos", &json!(1.0)),
        prop(1, "time-pos", &json!(1.5)),
        prop(1, "time-pos", &json!(2.2)),
        event("seek", None, None),
        prop(1, "time-pos", &json!(30.0)),
        prop(1, "time-pos", &json!(30.3)),
        prop(4, "eof-reached", &json!(true)),
        event("end-file", Some(1), Some("eof")),
        event("start-file", Some(2), None),
        prop(5, "playlist-pos", &json!(1)),
        prop(1, "time-pos", &Value::Null),
        "this is not JSON".to_owned(),
        json!({"event": "client-message", "args": []}).to_string(),
        prop(1, "time-pos", &json!(5.0)),
        event("end-file", Some(2), Some("quit")),
    ]);
    let server = fake_mpv(&sock, 8, script, 1);
    let mut s = mpv::attach(&sock, None, &req(files.clone(), Some(45.0)), WAIT).expect("attach");
    let got = collect(s.events(), |e| {
        matches!(e, PlayerEvent::FileEnded { entry: Some(2), .. })
    });
    s.close().expect("close");
    let rest = collect(s.events(), |e| matches!(e, PlayerEvent::Exited { .. }));
    let (first, later) = server.join().expect("server");

    assert_eq!(first, handshake(&files, Some(45.0)));
    assert_eq!(
        later,
        [json!({"command": ["quit"]})],
        "close asks mpv to quit"
    );
    assert_eq!(
        got,
        [
            PlayerEvent::FileStarted {
                path: ep(1),
                entry: Some(1)
            },
            PlayerEvent::PlaylistPos { pos: 0, count: 2 },
            PlayerEvent::Duration(60.0),
            PlayerEvent::Paused(false),
            PlayerEvent::Position(0.0),
            PlayerEvent::Position(1.0),
            PlayerEvent::Position(2.2),
            PlayerEvent::Seek,
            PlayerEvent::Position(30.0),
            PlayerEvent::FileEnded {
                entry: Some(1),
                reason: EndReason::Eof
            },
            PlayerEvent::FileStarted {
                path: ep(2),
                entry: Some(2)
            },
            PlayerEvent::PlaylistPos { pos: 1, count: 2 },
            PlayerEvent::Position(5.0),
            PlayerEvent::FileEnded {
                entry: Some(2),
                reason: EndReason::Quit
            },
        ]
    );
    assert_eq!(rest, [PlayerEvent::Exited { code: None }]);
}

/// mpv may announce the file before it answers `loadfile`: the events wait for the answer, so
/// the file's path is known and the order stays.
#[test]
fn events_before_the_loadfile_answer_keep_their_order() {
    let sock = endpoint("early");
    let files = vec![ep(3)];
    let mut script = replies(6);
    script.extend([
        event("start-file", Some(7), None),
        prop(2, "duration", &json!(1420.5)),
        loaded(100, 7),
        prop(1, "time-pos", &json!(3.0)),
        json!({"event": "end-file", "reason": "error", "playlist_entry_id": 7,
               "file_error": "unrecognized file format"})
        .to_string(),
    ]);
    let server = fake_mpv(&sock, 7, script, 0);
    let s = mpv::attach(&sock, None, &req(files.clone(), None), WAIT).expect("attach");
    let got = collect(s.events(), |e| matches!(e, PlayerEvent::Exited { .. }));
    let (first, _) = server.join().expect("server");
    assert_eq!(first, handshake(&files, None));
    assert_eq!(
        got,
        [
            PlayerEvent::FileStarted {
                path: ep(3),
                entry: Some(7)
            },
            PlayerEvent::Duration(1420.5),
            PlayerEvent::Position(3.0),
            PlayerEvent::FileEnded {
                entry: Some(7),
                reason: EndReason::Error("unrecognized file format".to_owned())
            },
            PlayerEvent::Exited { code: None },
        ]
    );
}

/// `end-file` reasons: `stop` and `redirect` are Stopped; an entry ends once.
#[test]
fn end_reasons_and_one_end_per_entry() {
    let sock = endpoint("reasons");
    let files = vec![ep(1), ep(2)];
    let mut script = replies(6);
    script.extend([
        loaded(100, 1),
        loaded(101, 2),
        event("start-file", Some(1), None),
        event("end-file", Some(1), Some("stop")),
        event("end-file", Some(1), Some("eof")),
        event("start-file", Some(2), None),
        event("end-file", Some(2), Some("redirect")),
    ]);
    let server = fake_mpv(&sock, 8, script, 0);
    let s = mpv::attach(&sock, None, &req(files, None), WAIT).expect("attach");
    let got = collect(s.events(), |e| matches!(e, PlayerEvent::Exited { .. }));
    server.join().expect("server");
    let ends: Vec<&PlayerEvent> = got
        .iter()
        .filter(|e| matches!(e, PlayerEvent::FileEnded { .. }))
        .collect();
    assert_eq!(
        ends,
        [
            &PlayerEvent::FileEnded {
                entry: Some(1),
                reason: EndReason::Stopped
            },
            &PlayerEvent::FileEnded {
                entry: Some(2),
                reason: EndReason::Stopped
            },
        ]
    );
}

#[test]
fn a_refused_loadfile_fails_the_attach() {
    let sock = endpoint("refused");
    let mut script = replies(6);
    script.push(json!({"request_id": 100, "error": "invalid parameter"}).to_string());
    let server = fake_mpv(&sock, 7, script, 0);
    let err = mpv::attach(&sock, None, &req(vec![ep(1)], None), WAIT)
        .err()
        .expect("refused");
    assert!(err.to_string().contains("invalid parameter"), "{err}");
    server.join().expect("server");
}

#[test]
fn no_socket_times_out() {
    let sock = endpoint("none");
    let t0 = Instant::now();
    let err = mpv::attach(
        &sock,
        None,
        &req(vec![ep(1)], None),
        Duration::from_millis(300),
    )
    .err()
    .expect("no server");
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
}

/// The user's own arguments come first, so the adapter's `--idle=once` and IPC option win.
#[test]
fn launch_arguments() {
    let m = Mpv {
        program: PathBuf::from("mpv"),
        socket_dir: PathBuf::from("/run/user/1000/mimamori"),
        connect_timeout: mpv::CONNECT_TIMEOUT,
    };
    let r = LaunchRequest {
        files: vec![ep(1)],
        start: Some(12.5),
        extra_args: vec!["--fs".to_owned(), "--volume=50".to_owned()],
    };
    let args = m.args(Path::new("/run/user/1000/mimamori/mpv-1-0.sock"), &r);
    assert_eq!(
        args,
        [
            "--fs",
            "--volume=50",
            "--idle=once",
            "--input-ipc-server=/run/user/1000/mimamori/mpv-1-0.sock"
        ]
    );
    assert_eq!(mpv::CONNECT_TIMEOUT, Duration::from_secs(5));
}

/// A program that exits without opening the socket fails the launch at once, not after the
/// timeout (`sleep`, and `hostname` on Windows, refuse mpv's options and exit).
#[test]
fn a_player_that_exits_fails_the_launch() {
    let dir = temp_dir("exits");
    let m = Mpv {
        program: PathBuf::from(if cfg!(windows) { "hostname" } else { "sleep" }),
        socket_dir: dir,
        connect_timeout: Duration::from_secs(20),
    };
    let t0 = Instant::now();
    assert!(m.launch(req(vec![ep(1)], None)).is_err());
    assert!(t0.elapsed() < Duration::from_secs(10));
}
