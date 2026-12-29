//! The MPC-HC / MPC-BE adapter (docs/research/player-tracking.md, "MPC-HC (clsid2) and
//! MPC-BE"). MPC has no push channel: the app starts its web interface with `/webport`, polls
//! `GET /variables.html` and turns the differences between polls into [`PlayerEvent`]s.

use std::ffi::OsString;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::{EndReason, LaunchRequest, Player, PlayerEvent, Session};

/// The poll interval.
pub const POLL: Duration = Duration::from_secs(1);
/// How long a freshly started MPC may take to answer.
pub const READY_TIMEOUT: Duration = Duration::from_secs(5);
/// A stop within this many seconds of the end is an end of file.
pub const NEAR_END: f64 = 2.0;
/// Failed polls in a row after which a session without a child process is over.
pub const FAILURES_WITHOUT_CHILD: u32 = 3;

/// The variables the adapter reads from `variables.html`.
#[derive(Clone, Debug, PartialEq)]
pub struct Vars {
    pub filepath: String,
    /// 0 stopped, 1 paused, 2 playing.
    pub state: i64,
    pub position_ms: f64,
    pub duration_ms: f64,
    pub rate: f64,
}

/// The text of the element with `id`: after `id="<id>"` and the next `>`, up to the next `<`.
fn field<'a>(html: &'a str, id: &str) -> Option<&'a str> {
    let start = html.find(&format!("id=\"{id}\""))?;
    let rest = &html[start..];
    let rest = &rest[rest.find('>')? + 1..];
    let end = rest.find('<').unwrap_or(rest.len());
    Some(rest[..end].trim())
}

fn decode(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#039;", "'")
        .replace("&amp;", "&")
}

/// Reads MPC's `variables.html`; `None` when it is not that page.
#[must_use]
pub fn parse_variables(html: &str) -> Option<Vars> {
    let filepath = decode(field(html, "filepath")?);
    let state = field(html, "state")?.parse().ok()?;
    let position_ms = field(html, "position")?.parse().ok()?;
    let duration_ms = field(html, "duration")?.parse().ok()?;
    let rate = field(html, "playbackrate")
        .and_then(|r| r.parse::<f64>().ok())
        .filter(|r| r.is_finite() && *r > 0.0)
        .unwrap_or(1.0);
    Some(Vars {
        filepath,
        state,
        position_ms,
        duration_ms,
        rate,
    })
}

/// Turns successive polls into events.
#[derive(Default)]
pub struct Poller {
    path: Option<String>,
    ended: bool,
    position: Option<f64>,
    duration: Option<f64>,
    paused: Option<bool>,
}

fn differs(a: Option<f64>, b: f64) -> bool {
    a.is_none_or(|a| (a - b).abs() > f64::EPSILON)
}

impl Poller {
    #[must_use]
    pub fn new() -> Poller {
        Poller::default()
    }

    /// `elapsed` is the real time in seconds since the previous successful poll.
    pub fn step(&mut self, v: &Vars, elapsed: f64) -> Vec<PlayerEvent> {
        let mut out = Vec::new();
        if v.filepath.is_empty() {
            self.end(&mut out);
            self.path = None;
            return out;
        }
        if self.path.as_deref() != Some(v.filepath.as_str()) {
            self.end(&mut out);
            if v.state == 0 {
                self.path = None;
                return out;
            }
            self.start(v, &mut out);
        } else if self.ended {
            if v.state != 2 {
                return out;
            }
            self.start(v, &mut out);
        }
        if v.state == 0 {
            self.end(&mut out);
            return out;
        }
        let duration = v.duration_ms / 1000.0;
        if duration > 0.0 && differs(self.duration, duration) {
            self.duration = Some(duration);
            out.push(PlayerEvent::Duration(duration));
        }
        let paused = v.state == 1;
        if self.paused != Some(paused) {
            self.paused = Some(paused);
            out.push(PlayerEvent::Paused(paused));
        }
        let position = v.position_ms / 1000.0;
        if differs(self.position, position) {
            if let Some(prev) = self.position {
                let delta = position - prev;
                if delta < 0.0 || delta > elapsed * v.rate.max(1.0) + 1.0 {
                    out.push(PlayerEvent::Seek);
                }
            }
            self.position = Some(position);
            out.push(PlayerEvent::Position(position));
        }
        out
    }

    fn start(&mut self, v: &Vars, out: &mut Vec<PlayerEvent>) {
        self.path = Some(v.filepath.clone());
        self.ended = false;
        self.position = None;
        self.duration = None;
        self.paused = None;
        out.push(PlayerEvent::FileStarted {
            path: PathBuf::from(&v.filepath),
            entry: None,
        });
    }

    /// Ends the current file once. The last playing position decides `Eof`: MPC resets it
    /// when it stops.
    fn end(&mut self, out: &mut Vec<PlayerEvent>) {
        if self.path.is_none() || self.ended {
            return;
        }
        self.ended = true;
        let eof = matches!((self.duration, self.position),
            (Some(d), Some(p)) if d - p <= NEAR_END);
        out.push(PlayerEvent::FileEnded {
            entry: None,
            reason: if eof {
                EndReason::Eof
            } else {
                EndReason::Stopped
            },
        });
    }
}

/// MPC-HC or MPC-BE.
pub struct Mpc {
    pub program: PathBuf,
    pub poll: Duration,
    pub ready_timeout: Duration,
}

impl Mpc {
    #[must_use]
    pub fn new(program: PathBuf) -> Mpc {
        Mpc {
            program,
            poll: POLL,
            ready_timeout: READY_TIMEOUT,
        }
    }

    /// The command line. `/new` keeps a running "one instance" MPC from taking the file and
    /// the port flag with it.
    #[must_use]
    pub fn args(&self, port: u16, req: &LaunchRequest) -> Vec<OsString> {
        let mut a: Vec<OsString> = req.extra_args.iter().map(OsString::from).collect();
        a.extend(req.files.iter().map(OsString::from));
        for s in ["/new", "/play", "/webport"] {
            a.push(s.into());
        }
        a.push(port.to_string().into());
        if let Some(s) = req.start {
            a.push("/start".into());
            a.push(format!("{:.0}", (s * 1000.0).round().max(0.0)).into());
        }
        a
    }

    fn spawn(&self, port: u16, req: &LaunchRequest) -> io::Result<Child> {
        Command::new(&self.program)
            .args(self.args(port, req))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }

    /// Waits until the web interface answers; `false` when the child exits or time runs out.
    fn wait_ready(&self, port: u16, child: &mut Child) -> io::Result<bool> {
        let (client, rt) = web_client()?;
        let deadline = Instant::now() + self.ready_timeout;
        loop {
            if fetch(&rt, &client, port).is_some() {
                return Ok(true);
            }
            if child.try_wait()?.is_some() || Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Player for Mpc {
    fn launch(&self, req: LaunchRequest) -> io::Result<Session> {
        let mut port = 0;
        for _ in 0..2 {
            port = free_port()?;
            let mut child = self.spawn(port, &req)?;
            if self.wait_ready(port, &mut child)? {
                let exposed = lan_exposure(port);
                let s = attach(port, Some(child), self.poll)?;
                return Ok(match exposed {
                    Some(addr) => s.with_warning(exposure_warning(addr)),
                    None => s,
                });
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("MPC's web interface did not answer on 127.0.0.1:{port}"),
        ))
    }
}

/// A free loopback port: bound, read and released.
///
/// # Errors
/// No socket could be bound.
pub fn free_port() -> io::Result<u16> {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(l.local_addr()?.port())
}

/// This machine's LAN address: the source address of a route to a non-loopback host (a UDP
/// `connect` sends nothing).
#[must_use]
pub fn local_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// `Some(addr)` when the port also answers on the LAN address.
#[must_use]
pub fn lan_exposure(port: u16) -> Option<SocketAddr> {
    let addr = SocketAddr::new(local_ip()?, port);
    TcpStream::connect_timeout(&addr, Duration::from_millis(500))
        .ok()
        .map(|_| addr)
}

#[must_use]
pub fn exposure_warning(addr: SocketAddr) -> String {
    format!(
        "MPC's web interface answers on {addr} from your network, without a password. In MPC, \
         turn on \"Allow access from localhost only\" (Options > Player > Web Interface)."
    )
}

fn web_client() -> io::Result<(reqwest::Client, tokio::runtime::Runtime)> {
    let client = crate::source::http_client()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(io::Error::other)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok((client, rt))
}

/// The body of `variables.html` when the server answers with a 2xx.
fn fetch(rt: &tokio::runtime::Runtime, client: &reqwest::Client, port: u16) -> Option<String> {
    rt.block_on(async {
        let r = client
            .get(format!("http://127.0.0.1:{port}/variables.html"))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        r.text().await.ok()
    })
}

/// Follows an MPC web interface on `port`. `child` is the player process when the app started
/// it: its exit ends the session and closing kills it. Without one, the session ends after
/// [`FAILURES_WITHOUT_CHILD`] failed polls in a row.
///
/// # Errors
/// The HTTP client or its runtime could not be built.
pub fn attach(port: u16, child: Option<Child>, poll: Duration) -> io::Result<Session> {
    let (client, rt) = web_client()?;
    let has_child = child.is_some();
    let child = Arc::new(Mutex::new(child));
    let shared = Arc::clone(&child);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut poller = Poller::new();
        let mut failures = 0u32;
        let mut last_ok = Instant::now();
        loop {
            match fetch(&rt, &client, port).and_then(|b| parse_variables(&b)) {
                Some(v) => {
                    failures = 0;
                    let now = Instant::now();
                    let elapsed = now.duration_since(last_ok).as_secs_f64();
                    last_ok = now;
                    for e in poller.step(&v, elapsed) {
                        if tx.send(e).is_err() {
                            return;
                        }
                    }
                }
                None => failures += 1,
            }
            let exited = {
                let mut g = shared.lock().unwrap_or_else(PoisonError::into_inner);
                match g.as_mut() {
                    Some(c) => match c.try_wait() {
                        Ok(Some(status)) => Some(status.code()),
                        Ok(None) => None,
                        Err(_) => Some(None),
                    },
                    None => None,
                }
            };
            if let Some(code) = exited {
                let _ = tx.send(PlayerEvent::Exited { code });
                return;
            }
            if !has_child && failures >= FAILURES_WITHOUT_CHILD {
                let _ = tx.send(PlayerEvent::Exited { code: None });
                return;
            }
            thread::sleep(poll);
        }
    });
    Ok(Session::new(rx, move || {
        let mut g = child.lock().unwrap_or_else(PoisonError::into_inner);
        match g.as_mut() {
            Some(c) => c.kill(),
            None => Ok(()),
        }
    }))
}
