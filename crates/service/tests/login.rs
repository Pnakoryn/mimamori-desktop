//! The desktop login (#68): the implicit-grant URL, the paste fallback, the loopback
//! listener, the secrets file and the token record. No network: the listener is driven by
//! a plain `TcpStream` on 127.0.0.1.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use mimamori_service::anilist::User;
use mimamori_service::login::{
    self, EXPIRY_WARNING, Login, LoginError, SECRET_TOKEN, SETTING_TOKEN, TokenRecord,
};
use mimamori_service::secrets;
use mimamori_service::store::{self, Store};

/// A JWT whose payload is `{"exp":1800000000}` (the signature is not checked).
const JWT: &str = "eyJhbGciOiJub25lIn0.eyJleHAiOjE4MDAwMDAwMDB9.sig";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mimamori-login-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn user() -> User {
    User {
        id: 42,
        name: "yui".to_owned(),
        score_format: "POINT_10".to_owned(),
    }
}

// ---- the authorize URL --------------------------------------------------------------

#[test]
fn authorize_url_is_the_implicit_grant_without_a_redirect() {
    let l = Login::new().expect("login");
    assert_eq!(
        Login::redirect_uri(login::PORT),
        "http://127.0.0.1:47920/anilist"
    );
    let u = l.authorize_url(1234);
    let want = format!(
        "https://anilist.co/api/v2/oauth/authorize?client_id=1234&response_type=token&state={}",
        l.state()
    );
    assert_eq!(u, want);
}

#[test]
fn state_is_64_hex_and_fresh_per_login() {
    let a = Login::new().expect("login");
    let b = Login::new().expect("login");
    assert_eq!(a.state().len(), 64, "{}", a.state());
    assert!(
        a.state()
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_ne!(a.state(), b.state());
}

// ---- the paste fallback -------------------------------------------------------------

#[test]
fn paste_accepts_the_redirect_url_or_its_fragment() {
    let l = Login::new().expect("login");
    let s = l.state();
    for input in [
        format!(
            "http://127.0.0.1:47920/anilist#access_token={JWT}&token_type=Bearer&expires_in=31536000&state={s}"
        ),
        format!("  http://127.0.0.1:47920/anilist#state={s}&access_token={JWT}\n"),
        format!("#access_token={JWT}&state={s}"),
        format!("access_token={JWT}&state={s}"),
    ] {
        assert_eq!(l.parse_paste(&input), Ok(JWT.to_owned()), "{input}");
    }
    // Percent-encoding in the fragment is decoded.
    assert_eq!(
        l.parse_paste(&format!("#access_token=a%2Eb&state={s}")),
        Ok("a.b".to_owned())
    );
}

#[test]
fn paste_rejects_a_wrong_or_missing_state() {
    let l = Login::new().expect("login");
    let other = Login::new().expect("login");
    for input in [
        format!("#access_token={JWT}&state={}", other.state()),
        format!("#access_token={JWT}"),
        format!("#access_token={JWT}&state="),
        format!("#access_token={JWT}&state={}", l.state().to_uppercase()),
    ] {
        assert_eq!(
            l.parse_paste(&input),
            Err(LoginError::WrongState),
            "{input}"
        );
    }
}

#[test]
fn paste_without_a_token_is_no_token() {
    let l = Login::new().expect("login");
    let s = l.state();
    for input in [
        String::new(),
        "   ".to_owned(),
        JWT.to_owned(),
        "http://127.0.0.1:47920/anilist".to_owned(),
        format!("#state={s}"),
        format!("#access_token=&state={s}"),
    ] {
        let got = l.parse_paste(&input);
        assert!(
            got == Err(LoginError::NoToken) || got == Err(LoginError::WrongState),
            "{input:?}: {got:?}"
        );
    }
    assert_eq!(
        l.parse_paste(&format!("#access_token=&state={s}")),
        Err(LoginError::NoToken)
    );
    assert_eq!(
        l.parse_paste(&format!("#state={s}")),
        Err(LoginError::NoToken)
    );
}

#[test]
fn paste_of_a_refusal_is_denied_with_the_description() {
    let l = Login::new().expect("login");
    let s = l.state();
    assert_eq!(
        l.parse_paste(&format!(
            "http://127.0.0.1:47920/anilist?error=access_denied&error_description=The+user+denied+the+request&state={s}"
        )),
        Err(LoginError::Denied("The user denied the request".to_owned()))
    );
    assert_eq!(
        l.parse_paste("#error=access_denied"),
        Err(LoginError::Denied("access_denied".to_owned()))
    );
}

// ---- the loopback listener ----------------------------------------------------------

/// One HTTP/1.1 exchange; returns the status code and the body.
fn request(port: u16, raw: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    s.write_all(raw.as_bytes()).expect("write");
    let mut out = String::new();
    s.read_to_string(&mut out).expect("read");
    let status = out
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or_else(|| panic!("no status line: {out:?}"));
    let body = out.split_once("\r\n\r\n").map_or("", |(_, b)| b).to_owned();
    (status, body)
}

fn get(port: u16, path: &str, host: &str) -> (u16, String) {
    request(
        port,
        &format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
    )
}

fn post(port: u16, body: &str, host: &str) -> (u16, String) {
    request(
        port,
        &format!(
            "POST /anilist HTTP/1.1\r\nHost: {host}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    )
}

/// Starts `serve` on a free port; returns the port, the state and the running login.
fn serving(timeout: Duration) -> (u16, String, thread::JoinHandle<Result<String, LoginError>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let l = Login::new().expect("login");
    let state = l.state().to_owned();
    let h = thread::spawn(move || l.serve(&listener, timeout, &AtomicBool::new(false)));
    (port, state, h)
}

#[test]
fn serve_hands_the_fragment_back_and_returns_the_token() {
    let (port, state, h) = serving(Duration::from_secs(20));
    let host = format!("127.0.0.1:{port}");
    // The redirect target: a page whose script posts the fragment back.
    let (code, page) = get(port, "/anilist", &host);
    assert_eq!(code, 200);
    assert!(page.contains("location.hash"), "{page}");
    assert!(page.contains("POST"), "{page}");
    // Other paths are not found, and the login stays open.
    assert_eq!(get(port, "/", &host).0, 404);
    assert_eq!(get(port, "/anilist/../x", &host).0, 404);
    // The script's post.
    let (code, _) = post(
        port,
        &format!("access_token={JWT}&token_type=Bearer&state={state}"),
        &host,
    );
    assert_eq!(code, 200);
    assert_eq!(h.join().expect("join"), Ok(JWT.to_owned()));
}

#[test]
fn serve_keeps_listening_after_a_wrong_state_or_host() {
    let (port, state, h) = serving(Duration::from_secs(20));
    let host = format!("127.0.0.1:{port}");
    // Login CSRF: a token posted with another state is refused.
    assert_eq!(
        post(
            port,
            &format!("access_token=attacker&state={}", "0".repeat(64)),
            &host
        )
        .0,
        403
    );
    assert_eq!(post(port, "access_token=attacker", &host).0, 403);
    // DNS rebinding: any Host but 127.0.0.1:<port> is refused, with the right state too.
    for bad in [
        "localhost",
        &format!("localhost:{port}"),
        "evil.example",
        "127.0.0.1",
        "127.0.0.1:1",
    ] {
        assert_eq!(
            post(port, &format!("access_token=x&state={state}"), bad).0,
            400,
            "{bad}"
        );
        assert_eq!(get(port, "/anilist", bad).0, 400, "{bad}");
    }
    // No token with the right state.
    assert_eq!(post(port, &format!("state={state}"), &host).0, 400);
    // An oversized body.
    assert_eq!(post(port, &"a".repeat(9 * 1024), &host).0, 413);
    // The real one still works.
    assert_eq!(
        post(port, &format!("access_token={JWT}&state={state}"), &host).0,
        200
    );
    assert_eq!(h.join().expect("join"), Ok(JWT.to_owned()));
}

#[test]
fn serve_ends_on_a_refusal() {
    let (port, state, h) = serving(Duration::from_secs(20));
    let host = format!("127.0.0.1:{port}");
    let (code, _) = post(
        port,
        &format!("error=access_denied&error_description=No&state={state}"),
        &host,
    );
    assert_eq!(code, 200);
    assert_eq!(
        h.join().expect("join"),
        Err(LoginError::Denied("No".to_owned()))
    );
}

#[test]
fn serve_times_out() {
    let (_, _, h) = serving(Duration::from_millis(300));
    assert_eq!(h.join().expect("join"), Err(LoginError::TimedOut));
}

#[test]
fn serve_survives_a_client_that_sends_nothing() {
    let (port, state, h) = serving(Duration::from_secs(20));
    let host = format!("127.0.0.1:{port}");
    // A connection that never sends a request (closed at once) must not end the login.
    drop(TcpStream::connect(("127.0.0.1", port)).expect("connect"));
    assert_eq!(
        post(port, &format!("access_token={JWT}&state={state}"), &host).0,
        200
    );
    assert_eq!(h.join().expect("join"), Ok(JWT.to_owned()));
}

// ---- the secrets file ---------------------------------------------------------------

#[test]
fn secrets_round_trip_and_clear() {
    let dir = temp_dir("secrets").join("nested");
    assert_eq!(
        secrets::get(&dir, "a").expect("get"),
        None,
        "a missing folder is empty"
    );
    secrets::set(&dir, "a", "one").expect("set");
    secrets::set(&dir, "b", "two").expect("set");
    secrets::set(&dir, "a", "three").expect("set");
    assert_eq!(
        secrets::get(&dir, "a").expect("get").as_deref(),
        Some("three")
    );
    assert_eq!(
        secrets::get(&dir, "b").expect("get").as_deref(),
        Some("two")
    );
    assert!(secrets::clear(&dir, "a").expect("clear"));
    assert!(!secrets::clear(&dir, "a").expect("clear"));
    assert_eq!(secrets::get(&dir, "a").expect("get"), None);
    assert_eq!(
        secrets::get(&dir, "b").expect("get").as_deref(),
        Some("two")
    );
    // The file is JSON (an object of strings) named secrets::FILE.
    let raw = fs::read_to_string(dir.join(secrets::FILE)).expect("read");
    let v: serde_json::Value = serde_json::from_str(&raw).expect("json");
    assert_eq!(v, serde_json::json!({"b": "two"}));
}

#[test]
fn secrets_file_that_is_not_json_is_an_error() {
    let dir = temp_dir("secrets-bad");
    fs::write(dir.join(secrets::FILE), "not json").expect("write");
    assert!(secrets::get(&dir, "a").is_err());
    assert!(
        secrets::set(&dir, "a", "x").is_err(),
        "a broken file is not overwritten"
    );
    assert_eq!(
        fs::read_to_string(dir.join(secrets::FILE)).expect("read"),
        "not json"
    );
}

#[cfg(unix)]
#[test]
fn secrets_file_is_user_only() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| fs::metadata(p).expect("stat").permissions().mode() & 0o777;
    let dir = temp_dir("secrets-mode");
    secrets::set(&dir, "a", "x").expect("set");
    let file = dir.join(secrets::FILE);
    assert_eq!(mode(&file), 0o600);
    // A file made wider (a restored backup) is tightened on the next read.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("chmod");
    assert_eq!(secrets::get(&dir, "a").expect("get").as_deref(), Some("x"));
    assert_eq!(mode(&file), 0o600);
    // No leftovers next to it (a temporary file from the write).
    let names: Vec<_> = fs::read_dir(&dir)
        .expect("ls")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from(secrets::FILE)]);
}

// ---- the token record ---------------------------------------------------------------

#[test]
fn save_load_and_logout() {
    let dir = temp_dir("record");
    let st = Store::open_in_memory().expect("store");
    let c = st.conn();
    assert_eq!(login::load(c, &dir).expect("load"), None);

    let rec = login::save(c, &dir, &format!("  {JWT}\n"), &user(), 1_700_000_000).expect("save");
    let want = TokenRecord {
        saved_at: 1_700_000_000,
        expires_at: Some(1_800_000_000),
        user_id: 42,
        user_name: "yui".to_owned(),
    };
    assert_eq!(rec, want);
    // The token is in the secrets file (trimmed), never in the database.
    assert_eq!(
        secrets::get(&dir, SECRET_TOKEN).expect("get").as_deref(),
        Some(JWT)
    );
    let setting = store::get_setting(c, SETTING_TOKEN)
        .expect("setting")
        .expect("present");
    assert_eq!(
        setting,
        serde_json::json!({"saved_at": 1_700_000_000, "expires_at": 1_800_000_000, "user_id": 42, "user_name": "yui"})
    );
    let dump: String = c
        .query_row(
            "SELECT group_concat(value_json, '') FROM settings",
            [],
            |r| r.get(0),
        )
        .expect("dump");
    assert!(
        !dump.contains(JWT),
        "the token leaked into settings: {dump}"
    );
    assert_eq!(
        login::load(c, &dir).expect("load"),
        Some((JWT.to_owned(), Some(want)))
    );

    login::logout(c, &dir).expect("logout");
    assert_eq!(login::load(c, &dir).expect("load"), None);
    assert_eq!(secrets::get(&dir, SECRET_TOKEN).expect("get"), None);
    assert_eq!(store::get_setting(c, SETTING_TOKEN).expect("setting"), None);
    // Logging out twice is fine.
    login::logout(c, &dir).expect("logout again");
}

#[test]
fn a_token_without_exp_has_no_expiry_and_an_empty_one_is_refused() {
    let dir = temp_dir("record-opaque");
    let st = Store::open_in_memory().expect("store");
    let rec = login::save(st.conn(), &dir, "opaque", &user(), 5).expect("save");
    assert_eq!(rec.expires_at, None);
    assert!(login::save(st.conn(), &dir, "  ", &user(), 5).is_err());
    assert_eq!(
        secrets::get(&dir, SECRET_TOKEN).expect("get").as_deref(),
        Some("opaque")
    );
}

#[test]
fn a_token_without_a_record_still_loads() {
    let dir = temp_dir("record-missing");
    let st = Store::open_in_memory().expect("store");
    secrets::set(&dir, SECRET_TOKEN, "tok").expect("set");
    assert_eq!(
        login::load(st.conn(), &dir).expect("load"),
        Some(("tok".to_owned(), None))
    );
}

#[test]
fn expiry_warning_starts_14_days_before() {
    assert_eq!(EXPIRY_WARNING, 14 * 24 * 3600);
    let rec = |exp| TokenRecord {
        saved_at: 0,
        expires_at: exp,
        user_id: 1,
        user_name: String::new(),
    };
    let exp = 1_800_000_000;
    assert_eq!(login::expiry_warning(&rec(None), exp), None);
    assert_eq!(
        login::expiry_warning(&rec(Some(exp)), exp - EXPIRY_WARNING - 1),
        None
    );
    assert_eq!(
        login::expiry_warning(&rec(Some(exp)), exp - EXPIRY_WARNING),
        Some(EXPIRY_WARNING)
    );
    assert_eq!(login::expiry_warning(&rec(Some(exp)), exp - 60), Some(60));
    assert_eq!(login::expiry_warning(&rec(Some(exp)), exp), Some(0));
    assert_eq!(
        login::expiry_warning(&rec(Some(exp)), exp + 5),
        Some(-5),
        "expired: still warned"
    );
}

#[test]
fn login_errors_read_as_sentences() {
    for (e, want) in [
        (
            LoginError::NoToken,
            "AniList login: no access token in the reply",
        ),
        (
            LoginError::WrongState,
            "AniList login: the reply is not from this login (state mismatch)",
        ),
        (
            LoginError::Denied("No".to_owned()),
            "AniList login refused: No",
        ),
        (
            LoginError::TimedOut,
            "AniList login: timed out waiting for the browser",
        ),
        (LoginError::Cancelled, "AniList login: cancelled"),
        (LoginError::Io("x".to_owned()), "AniList login: x"),
    ] {
        assert_eq!(e.to_string(), want);
    }
}

#[test]
fn wait_for_browser_returns_the_token_posted_back() {
    // AniList knows the port from the client's settings, not from the URL.
    let free = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = free.local_addr().expect("addr").port();
    drop(free);
    let mut open = |url: &str| -> std::io::Result<()> {
        let q = url.split_once('?').expect("query").1;
        let get = |k: &str| {
            q.split('&')
                .find_map(|p| p.strip_prefix(&format!("{k}=")))
                .expect(k)
                .to_owned()
        };
        assert_eq!(get("client_id"), "77", "the user's own client");
        let state = get("state");
        thread::spawn(move || {
            let host = format!("127.0.0.1:{port}");
            let body = format!("access_token={JWT}&token_type=Bearer&state={state}");
            assert_eq!(post(port, &body, &host).0, 200);
        });
        Ok(())
    };
    assert_eq!(
        login::wait_for_browser(
            77,
            port,
            Duration::from_secs(20),
            &AtomicBool::new(false),
            &mut open
        ),
        Ok(JWT.to_owned())
    );
}

#[test]
fn wait_for_browser_reports_an_open_error() {
    let mut open = |_: &str| Err(std::io::Error::other("no browser"));
    let never = AtomicBool::new(false);
    let r = login::wait_for_browser(77, 0, Duration::from_secs(20), &never, &mut open);
    assert!(matches!(r, Err(LoginError::Io(_))), "{r:?}");
}

#[test]
fn a_cancelled_login_stops_waiting() {
    let cancel = AtomicBool::new(false);
    // The browser never comes back: a wrong ID ends on AniList's error page.
    let mut open = |_: &str| {
        cancel.store(true, Ordering::Relaxed);
        Ok(())
    };
    assert_eq!(
        login::wait_for_browser(77, 0, Duration::from_secs(20), &cancel, &mut open),
        Err(LoginError::Cancelled)
    );
}

#[test]
fn the_client_id_is_a_number_and_is_kept() {
    assert_eq!(login::parse_client_id(" 1234\n"), Some(1234));
    for bad in ["", "0", "-1", "12a", "a secret"] {
        assert_eq!(login::parse_client_id(bad), None, "{bad:?}");
    }
    let st = Store::open_in_memory().expect("store");
    assert_eq!(login::client_id(st.conn()), None);
    login::set_client_id(st.conn(), 1234, 5).expect("set");
    assert_eq!(login::client_id(st.conn()), Some(1234));
    // Logging out keeps it: the next login needs it again.
    let dir = temp_dir("client-id");
    login::logout(st.conn(), &dir).expect("logout");
    assert_eq!(login::client_id(st.conn()), Some(1234));
}
