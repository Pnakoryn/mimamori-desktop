//! The desktop login to `AniList` (#68): the implicit grant with a loopback redirect, the
//! paste fallback, and the token in the secrets file with its record in `settings`
//! (`docs/decisions/2026-12-17-68-desktop-login.md`).
//!
//! The token never goes in a log line, an error text or the database.

use std::fmt;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::anilist::{Client, Options, User};
use crate::secrets;
use crate::store;

/// The `settings` key of the ID of the user's own `AniList` API client.
pub const SETTING_CLIENT: &str = "anilist.client_id";
/// Where a user registers that client.
pub const CLIENTS_PAGE: &str = "https://anilist.co/settings/developer";
/// The loopback port of the registered redirect URL.
pub const PORT: u16 = 47_920;
/// The `settings` key of the token record (Go's `SettingToken`).
pub const SETTING_TOKEN: &str = "anilist.token";
/// The secrets-file name of the token.
pub const SECRET_TOKEN: &str = "anilist.token";
/// How long before the token expires the app warns (seconds).
pub const EXPIRY_WARNING: i64 = 14 * 24 * 3600;

const AUTHORIZE: &str = "https://anilist.co/api/v2/oauth/authorize?";
const PATH: &str = "/anilist";
const POLL: Duration = Duration::from_millis(50);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HEAD: usize = 8 * 1024;
const MAX_BODY: usize = 8 * 1024;
const DRAIN_TIME: Duration = Duration::from_secs(1);
const DRAIN_BYTES: usize = 64 * 1024;

/// Why a login did not produce a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginError {
    /// The reply holds no access token.
    NoToken,
    /// The reply's `state` is not this login's.
    WrongState,
    /// The user or `AniList` refused; the text is `AniList`'s.
    Denied(String),
    /// No reply came in time.
    TimedOut,
    /// The user stopped waiting.
    Cancelled,
    /// A local error.
    Io(String),
}

impl fmt::Display for LoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoginError::NoToken => f.write_str("AniList login: no access token in the reply"),
            LoginError::WrongState => {
                f.write_str("AniList login: the reply is not from this login (state mismatch)")
            }
            LoginError::Denied(d) => write!(f, "AniList login refused: {d}"),
            LoginError::TimedOut => f.write_str("AniList login: timed out waiting for the browser"),
            LoginError::Cancelled => f.write_str("AniList login: cancelled"),
            LoginError::Io(m) => write!(f, "AniList login: {m}"),
        }
    }
}

impl std::error::Error for LoginError {}

fn io_error(e: &io::Error) -> LoginError {
    LoginError::Io(e.to_string())
}

/// One login attempt: its random `state`.
#[derive(Debug, Clone)]
pub struct Login {
    state: String,
}

impl Login {
    /// A login with a fresh `state` (32 random bytes as lower-case hex).
    ///
    /// # Errors
    /// `LoginError::Io` when the OS has no randomness to give.
    pub fn new() -> Result<Login, LoginError> {
        let mut b = [0u8; 32];
        getrandom::getrandom(&mut b).map_err(|e| LoginError::Io(e.to_string()))?;
        let mut state = String::with_capacity(64);
        for x in b {
            let _ = write!(state, "{x:02x}");
        }
        Ok(Login { state })
    }

    /// The `state` sent to `AniList` and expected back.
    #[must_use]
    pub fn state(&self) -> &str {
        &self.state
    }

    /// The loopback redirect URL for `port`.
    #[must_use]
    pub fn redirect_uri(port: u16) -> String {
        format!("http://127.0.0.1:{port}{PATH}")
    }

    /// `AniList`'s authorize page for the implicit grant.
    ///
    /// It must not name the redirect URL: `AniList` takes it from the client's settings and
    /// answers `unsupported_grant_type` to a `redirect_uri` here.
    #[must_use]
    pub fn authorize_url(&self, client_id: u64) -> String {
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", &client_id.to_string())
            .append_pair("response_type", "token")
            .append_pair("state", &self.state)
            .finish();
        format!("{AUTHORIZE}{query}")
    }

    /// The token in a pasted redirect URL, its fragment or its query.
    ///
    /// # Errors
    /// `Denied` for a refusal (the state is not checked: it grants nothing), `WrongState`
    /// when the state is not this login's, `NoToken` when there is no token.
    pub fn parse_paste(&self, input: &str) -> Result<String, LoginError> {
        let s = input.trim();
        let params = s
            .split_once('#')
            .or_else(|| s.split_once('?'))
            .map_or(s, |(_, p)| p);
        let (mut error, mut description, mut state, mut token) = (None, None, None, None);
        for (k, v) in form_urlencoded::parse(params.as_bytes()) {
            let slot = match k.as_ref() {
                "error" => &mut error,
                "error_description" => &mut description,
                "state" => &mut state,
                "access_token" => &mut token,
                _ => continue,
            };
            if slot.is_none() {
                *slot = Some(v.into_owned());
            }
        }
        if let Some(error) = error {
            let text = description.filter(|d| !d.is_empty()).unwrap_or(error);
            return Err(LoginError::Denied(text));
        }
        if state.as_deref() != Some(self.state.as_str()) {
            return Err(LoginError::WrongState);
        }
        token.filter(|t| !t.is_empty()).ok_or(LoginError::NoToken)
    }

    /// Answer the browser on `listener` until a token or a refusal arrives, or `timeout`
    /// has passed, or `cancel` is set. One connection at a time; a bad connection is dropped
    /// and the login goes on.
    ///
    /// # Errors
    /// `Denied` for a refusal, `TimedOut`, `Cancelled`, or `Io` when the listener fails.
    pub fn serve(
        &self,
        listener: &TcpListener,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<String, LoginError> {
        let port = listener.local_addr().map_err(|e| io_error(&e))?.port();
        listener.set_nonblocking(true).map_err(|e| io_error(&e))?;
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(LoginError::Cancelled);
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Some(done) = self.handle(stream, port) {
                        return done;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(LoginError::TimedOut);
                    }
                    thread::sleep(POLL.min(deadline - now));
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                    ) => {}
                Err(e) => return Err(io_error(&e)),
            }
            if Instant::now() >= deadline {
                return Err(LoginError::TimedOut);
            }
        }
    }

    /// One connection; `Some` ends the login.
    fn handle(&self, mut stream: TcpStream, port: u16) -> Option<Result<String, LoginError>> {
        // Some platforms hand out the listener's non-blocking mode.
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(READ_TIMEOUT)).ok()?;
        stream.set_write_timeout(Some(READ_TIMEOUT)).ok()?;
        let req = read_request(&mut stream)?;
        let (status, ctype, body, done) = self.route(&req, port, &mut stream)?;
        respond(&mut stream, status, ctype, &body);
        drain(&mut stream);
        done
    }

    /// The response to `req`, reading its body from `stream` when needed; `None` drops the
    /// connection.
    fn route(&self, req: &Request, port: u16, stream: &mut TcpStream) -> Option<Reply> {
        let text = |status, body: &str| Some((status, TEXT, body.to_owned(), None));
        if req.host.as_deref() != Some(format!("127.0.0.1:{port}").as_str()) {
            return text(400, "Bad request.");
        }
        let path = req
            .target
            .split_once('?')
            .map_or(req.target.as_str(), |(p, _)| p);
        match (req.method.as_str(), path) {
            ("GET", PATH) => Some((200, HTML, PAGE.to_owned(), None)),
            ("POST", PATH) => {
                let len = req.content_length.unwrap_or(0);
                if len > MAX_BODY {
                    return text(413, "Request too large.");
                }
                let mut body = req.rest.clone();
                body.truncate(len);
                if body.len() < len {
                    let mut more = vec![0; len - body.len()];
                    stream.read_exact(&mut more).ok()?;
                    body.extend_from_slice(&more);
                }
                match self.parse_paste(&String::from_utf8_lossy(&body)) {
                    Ok(token) => Some((200, TEXT, SIGNED_IN.to_owned(), Some(Ok(token)))),
                    Err(e @ LoginError::Denied(_)) => {
                        Some((200, TEXT, CANCELLED.to_owned(), Some(Err(e))))
                    }
                    Err(e @ LoginError::WrongState) => text(403, &e.to_string()),
                    Err(e) => text(400, &e.to_string()),
                }
            }
            _ => text(404, "Not found."),
        }
    }
}

/// Status, content type, body, and the login's end when it ends here.
type Reply = (
    u16,
    &'static str,
    String,
    Option<Result<String, LoginError>>,
);

const TEXT: &str = "text/plain; charset=utf-8";
const HTML: &str = "text/html; charset=utf-8";
const SIGNED_IN: &str = "Signed in. You can close this tab.";
const CANCELLED: &str = "Login cancelled.";

/// The redirect target: its script posts the fragment (which holds the token) back, then
/// removes it from the address bar once the app took it.
const PAGE: &str = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>mimamori: AniList login</title></head>
<body>
<p id="msg">If this page does not say you are signed in, copy the whole address from the address bar and paste it into mimamori.</p>
<script>
const body = location.hash ? location.hash.slice(1) : location.search.slice(1);
const msg = document.getElementById('msg');
fetch('/anilist', {method: 'POST', body})
  .then(r => r.text().then(t => {
    msg.textContent = t;
    if (r.ok) history.replaceState(null, '', '/anilist');
  }))
  .catch(() => {});
</script>
</body>
</html>
"#;

struct Request {
    method: String,
    target: String,
    host: Option<String>,
    content_length: Option<usize>,
    /// The bytes read after the head (the start of the body).
    rest: Vec<u8>,
}

/// The request head; `None` for a closed, slow or garbled connection.
fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    if end > MAX_HEAD {
        return None;
    }
    let head = std::str::from_utf8(&buf[..end]).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target, version) = (first.next()?, first.next()?, first.next()?);
    if first.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    let mut req = Request {
        method: method.to_owned(),
        target: target.to_owned(),
        host: None,
        content_length: None,
        rest: buf[end + 4..].to_vec(),
    };
    let mut hosts = 0;
    for line in lines {
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            hosts += 1;
            req.host = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("content-length") {
            req.content_length = Some(value.parse().ok()?);
        }
    }
    if hosts > 1 {
        req.host = None;
    }
    Some(req)
}

fn respond(stream: &mut TcpStream, status: u16, ctype: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Content Too Large",
        _ => "",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\r\n",
        body.len()
    );
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()))
        .and_then(|()| stream.flush());
}

/// Close the write side and read what is left of the request, so that closing does not
/// reset the connection before the client has read the reply.
fn drain(stream: &mut TcpStream) {
    if stream.shutdown(Shutdown::Write).is_err() {
        return;
    }
    let deadline = Instant::now() + DRAIN_TIME;
    let mut buf = [0u8; 4096];
    let mut total = 0;
    while total < DRAIN_BYTES {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return;
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => total += n,
        }
    }
}

/// The client ID in a text box: a number above 0.
#[must_use]
pub fn parse_client_id(text: &str) -> Option<u64> {
    text.trim().parse().ok().filter(|id| *id > 0)
}

/// The stored client ID; a bad value reads as none.
#[must_use]
pub fn client_id(c: &Connection) -> Option<u64> {
    let v = store::get_setting(c, SETTING_CLIENT).ok().flatten()?;
    v.as_u64().filter(|id| *id > 0)
}

/// Store the client ID.
///
/// # Errors
/// A store error.
pub fn set_client_id(c: &Connection, id: u64, now: i64) -> Result<(), store::Error> {
    store::set_setting(c, SETTING_CLIENT, &id.into(), now)
}

/// Open the browser on `AniList`'s authorize page for the client and wait for the token on the
/// loopback `port`, which the client's redirect URL names.
///
/// It blocks up to `timeout` or until `cancel` is set: call it on a plain thread only.
///
/// # Errors
/// `Io` when the port cannot be bound or `open` fails, else as `Login::serve`.
pub fn wait_for_browser(
    client_id: u64,
    port: u16,
    timeout: Duration,
    cancel: &AtomicBool,
    open: &mut dyn FnMut(&str) -> io::Result<()>,
) -> Result<String, LoginError> {
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| io_error(&e))?;
    let login = Login::new()?;
    open(&login.authorize_url(client_id)).map_err(|e| io_error(&e))?;
    login.serve(&listener, timeout, cancel)
}

/// Fetch the viewer with `token` and store the token and its record.
///
/// It runs its own runtime: call it on a plain thread, never inside an async runtime.
///
/// # Errors
/// `Other` when the viewer cannot be read, else as `save`.
pub fn finish(
    c: &Connection,
    dir: &Path,
    token: &str,
    now: i64,
) -> Result<TokenRecord, store::Error> {
    let client = Client::new(Options::production(Some(token.to_owned())));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| store::Error::Other(format!("AniList login: {e}")))?;
    let user = rt
        .block_on(client.viewer())
        .map_err(|e| store::Error::Other(format!("AniList login: {e}")))?;
    save(c, dir, token, &user, now)
}

/// The record of the stored token (Unix seconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRecord {
    pub saved_at: i64,
    /// The JWT's `exp`; `None` for a token without one.
    pub expires_at: Option<i64>,
    pub user_id: i64,
    pub user_name: String,
}

fn secrets_error(e: &io::Error) -> store::Error {
    store::Error::Other(format!("secrets file: {e}"))
}

/// Store `token` (trimmed) in the secrets file under `SECRET_TOKEN` and its record in
/// `settings` under `SETTING_TOKEN`.
///
/// # Errors
/// `Invalid` for an empty token, `Other` when the secrets file fails, or a store error.
pub fn save(
    c: &Connection,
    dir: &Path,
    token: &str,
    user: &User,
    now: i64,
) -> Result<TokenRecord, store::Error> {
    let token = token.trim();
    if token.is_empty() {
        return Err(store::Error::Invalid(
            "AniList login: empty token".to_owned(),
        ));
    }
    secrets::set(dir, SECRET_TOKEN, token).map_err(|e| secrets_error(&e))?;
    let rec = TokenRecord {
        saved_at: now,
        expires_at: mimamori_core::anilist::token_expiry(token),
        user_id: user.id,
        user_name: user.name.clone(),
    };
    store::set_setting(c, SETTING_TOKEN, &serde_json::to_value(&rec)?, now)?;
    Ok(rec)
}

/// The stored token with its record; `None` when the secrets file has no token. A record
/// that is missing or unreadable is `None` (the token still works; the next login rewrites
/// it).
///
/// # Errors
/// `Other` when the secrets file fails, or a store error.
pub fn load(
    c: &Connection,
    dir: &Path,
) -> Result<Option<(String, Option<TokenRecord>)>, store::Error> {
    let Some(token) = secrets::get(dir, SECRET_TOKEN).map_err(|e| secrets_error(&e))? else {
        return Ok(None);
    };
    let rec = store::get_setting(c, SETTING_TOKEN)?.and_then(|v| serde_json::from_value(v).ok());
    Ok(Some((token, rec)))
}

/// Forget the token and its record; nothing stored is not an error.
///
/// # Errors
/// `Other` when the secrets file fails, or a store error.
pub fn logout(c: &Connection, dir: &Path) -> Result<(), store::Error> {
    secrets::clear(dir, SECRET_TOKEN).map_err(|e| secrets_error(&e))?;
    match store::delete_setting(c, SETTING_TOKEN) {
        Ok(()) | Err(store::Error::NotFound) => Ok(()),
        Err(e) => Err(e),
    }
}

/// The seconds left (negative once expired) when the token expires within
/// `EXPIRY_WARNING` of `now`; `None` otherwise or when it has no expiry.
#[must_use]
pub fn expiry_warning(rec: &TokenRecord, now: i64) -> Option<i64> {
    let left = rec.expires_at? - now;
    (left <= EXPIRY_WARNING).then_some(left)
}
