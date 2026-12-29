//! The mpv adapter: mpv starts idle with a JSON IPC server (a Unix socket, or a named pipe on
//! Windows), the adapter loads the files over IPC and turns mpv's lines into [`PlayerEvent`]s.
//! The wire order is the one `docs/research/player-tracking.md` ("mpv 0.42") recorded.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{GenericFilePath, Stream};
use serde_json::{Value, json};

use super::{EndReason, LaunchRequest, Player, PlayerEvent, Session};

/// How long the launch waits for mpv's IPC server and for its answers.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// `time-pos` changes smaller than this (seconds) are dropped; mpv sends one per frame.
pub const POSITION_STEP: f64 = 1.0;
/// The longest Unix socket path accepted (`SUN_LEN` is about 104-108 bytes).
pub const MAX_SOCKET_PATH: usize = 100;

const RETRY: Duration = Duration::from_millis(50);
const EXIT_WAIT: Duration = Duration::from_secs(2);
const LOADFILE_ID: u64 = 100;
const PROPERTIES: [&str; 6] = [
    "time-pos",
    "duration",
    "pause",
    "eof-reached",
    "playlist-pos",
    "playlist-count",
];

static NEXT_SOCKET: AtomicU64 = AtomicU64::new(0);

/// The user's mpv.
#[derive(Clone, Debug)]
pub struct Mpv {
    pub program: PathBuf,
    /// Where the Unix sockets go (unused on Windows).
    pub socket_dir: PathBuf,
    pub connect_timeout: Duration,
}

impl Mpv {
    #[must_use]
    pub fn new(program: PathBuf) -> Mpv {
        Mpv {
            program,
            socket_dir: socket_dir(),
            connect_timeout: CONNECT_TIMEOUT,
        }
    }

    /// The command line: the user's arguments first (mpv takes an option's last value, so the
    /// adapter's win), then idle mode and the IPC server. No files: they are loaded over IPC.
    #[must_use]
    pub fn args(&self, socket: &Path, req: &LaunchRequest) -> Vec<OsString> {
        let mut args: Vec<OsString> = req.extra_args.iter().map(OsString::from).collect();
        args.push("--idle=once".into());
        let mut ipc = OsString::from("--input-ipc-server=");
        ipc.push(socket);
        args.push(ipc);
        args
    }

    fn socket(&self) -> io::Result<PathBuf> {
        let name = format!(
            "mpv-{}-{}",
            std::process::id(),
            NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
        );
        if cfg!(windows) {
            return Ok(PathBuf::from(format!(r"\\.\pipe\mimamori-{name}")));
        }
        let path = self.socket_dir.join(format!("{name}.sock"));
        if path.as_os_str().len() > MAX_SOCKET_PATH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the mpv socket path is longer than {MAX_SOCKET_PATH} bytes: {}",
                    path.display()
                ),
            ));
        }
        std::fs::create_dir_all(&self.socket_dir)?;
        Ok(path)
    }
}

/// `$XDG_RUNTIME_DIR/mimamori`, else `mimamori` in the temp dir.
#[must_use]
pub fn socket_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("mimamori")
}

impl Player for Mpv {
    fn launch(&self, req: LaunchRequest) -> io::Result<Session> {
        let socket = self.socket()?;
        let child = Command::new(&self.program)
            .args(self.args(&socket, &req))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let cleanup = (!cfg!(windows)).then(|| socket.clone());
        let session = attach_with(&socket, Some(child), &req, self.connect_timeout, cleanup);
        if session.is_err() && !cfg!(windows) {
            let _ = std::fs::remove_file(&socket);
        }
        session
    }
}

/// Connects to mpv's IPC server at `socket`, loads `req.files` and follows mpv until its
/// socket closes. `child` is the mpv process, when the caller started it: it is killed when
/// the attach fails, and its exit code ends the events.
///
/// # Errors
/// No server within `timeout` (`TimedOut`), the child exited first, mpv refused a file or did
/// not answer within `timeout`.
pub fn attach(
    socket: &Path,
    child: Option<Child>,
    req: &LaunchRequest,
    timeout: Duration,
) -> io::Result<Session> {
    attach_with(socket, child, req, timeout, None)
}

fn attach_with(
    socket: &Path,
    mut child: Option<Child>,
    req: &LaunchRequest,
    timeout: Duration,
    cleanup: Option<PathBuf>,
) -> io::Result<Session> {
    let stream = match connect(socket, child.as_mut(), timeout) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            kill(child.as_mut());
            return Err(e);
        }
    };
    let child = Arc::new(Mutex::new(child));
    let fail = |e: io::Error| {
        let _ = (&*stream).write_all(b"{\"command\":[\"quit\"]}\n");
        kill(lock(&child).as_mut());
        e
    };
    if let Err(e) = (&*stream).write_all(handshake(req).as_bytes()) {
        return Err(fail(e));
    }

    let (ready_tx, ready_rx) = mpsc::channel();
    let (events_tx, events_rx) = mpsc::channel();
    let reader = Reader {
        files: req.files.clone(),
        ready: Some(ready_tx),
        events: events_tx,
        answered: 0,
        held: Vec::new(),
        paths: HashMap::new(),
        current: None,
        ended: HashSet::new(),
        last_pos: None,
        playlist: (None, None),
        last_playlist: None,
    };
    let (r_stream, r_child) = (Arc::clone(&stream), Arc::clone(&child));
    thread::spawn(move || reader.run(&r_stream, &r_child, cleanup));

    match ready_rx.recv_timeout(timeout) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(fail(e)),
        Err(_) => {
            return Err(fail(io::Error::new(
                io::ErrorKind::TimedOut,
                "mpv did not answer loadfile in time",
            )));
        }
    }
    Ok(Session::new(events_rx, move || {
        (&*stream).write_all(b"{\"command\":[\"quit\"]}\n")
    }))
}

fn connect(socket: &Path, mut child: Option<&mut Child>, timeout: Duration) -> io::Result<Stream> {
    let deadline = Instant::now() + timeout;
    loop {
        let name = socket.as_os_str().to_fs_name::<GenericFilePath>()?;
        if let Ok(s) = Stream::connect(name) {
            return Ok(s);
        }
        if let Some(c) = child.as_deref_mut()
            && let Some(status) = c.try_wait()?
        {
            return Err(io::Error::other(format!(
                "the player exited before opening its IPC server ({status})"
            )));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no mpv IPC server at {} in time", socket.display()),
            ));
        }
        thread::sleep(RETRY);
    }
}

/// The commands sent at once: one `observe_property` per property, one `loadfile` per file.
fn handshake(req: &LaunchRequest) -> String {
    let mut out = String::new();
    for (id, name) in (1u64..).zip(PROPERTIES) {
        out.push_str(
            &json!({"command": ["observe_property", id, name], "request_id": id}).to_string(),
        );
        out.push('\n');
    }
    for (i, f) in (0u64..).zip(&req.files) {
        let path = f.to_string_lossy();
        let cmd = match req.start {
            Some(s) if i == 0 => json!(["loadfile", path, "append-play", -1, format!("start={s}")]),
            _ => json!(["loadfile", path, "append-play"]),
        };
        out.push_str(&json!({"command": cmd, "request_id": LOADFILE_ID + i}).to_string());
        out.push('\n');
    }
    out
}

fn lock(child: &Mutex<Option<Child>>) -> std::sync::MutexGuard<'_, Option<Child>> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

fn kill(child: Option<&mut Child>) {
    if let Some(c) = child {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// The read side: owns the stream's reading, maps mpv's lines to events.
struct Reader {
    files: Vec<PathBuf>,
    /// The attach result, sent once every loadfile has answered.
    ready: Option<Sender<io::Result<()>>>,
    events: Sender<PlayerEvent>,
    answered: usize,
    /// Event lines held back until every loadfile has answered.
    held: Vec<Value>,
    paths: HashMap<i64, PathBuf>,
    current: Option<i64>,
    ended: HashSet<i64>,
    last_pos: Option<f64>,
    playlist: (Option<i64>, Option<i64>),
    last_playlist: Option<(i64, i64)>,
}

struct Shared(Arc<Stream>);

impl Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl Reader {
    fn run(mut self, stream: &Arc<Stream>, child: &Mutex<Option<Child>>, cleanup: Option<PathBuf>) {
        if self.files.is_empty() {
            self.answer_ready(Ok(()));
        }
        let mut r = BufReader::new(Shared(Arc::clone(stream)));
        let mut line = Vec::new();
        loop {
            line.clear();
            match r.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                self.line(v);
            }
        }
        self.answer_ready(Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "mpv closed its IPC connection before loading the files",
        )));
        let code = wait_exit(&mut lock(child));
        let _ = self.events.send(PlayerEvent::Exited { code });
        if let Some(p) = cleanup {
            let _ = std::fs::remove_file(p);
        }
    }

    fn answer_ready(&mut self, res: io::Result<()>) {
        if let Some(tx) = self.ready.take() {
            let _ = tx.send(res);
        }
    }

    fn line(&mut self, v: Value) {
        if v.get("event").is_none() {
            self.reply(&v);
        } else if self.ready.is_some() {
            self.held.push(v);
        } else {
            self.event(&v);
        }
    }

    fn reply(&mut self, v: &Value) {
        let Some(id) = v.get("request_id").and_then(Value::as_u64) else {
            return;
        };
        let Some(path) = id
            .checked_sub(LOADFILE_ID)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| self.files.get(i))
            .cloned()
        else {
            return;
        };
        if self.ready.is_none() {
            return;
        }
        let error = v
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("no error field");
        if error != "success" {
            self.answer_ready(Err(io::Error::other(format!(
                "mpv refused {}: {error}",
                path.display()
            ))));
            self.held.clear();
            return;
        }
        if let Some(entry) = v.pointer("/data/playlist_entry_id").and_then(Value::as_i64) {
            self.paths.insert(entry, path);
        }
        self.answered += 1;
        if self.answered >= self.files.len() {
            self.answer_ready(Ok(()));
            for h in std::mem::take(&mut self.held) {
                self.event(&h);
            }
        }
    }

    fn event(&mut self, v: &Value) {
        let entry = v.get("playlist_entry_id").and_then(Value::as_i64);
        match v.get("event").and_then(Value::as_str) {
            Some("start-file") => {
                let Some((id, path)) = entry.and_then(|e| Some((e, self.paths.get(&e)?.clone())))
                else {
                    return;
                };
                self.current = Some(id);
                self.last_pos = None;
                self.send(PlayerEvent::FileStarted {
                    path,
                    entry: Some(id),
                });
            }
            Some("seek") => {
                self.last_pos = None;
                self.send(PlayerEvent::Seek);
            }
            Some("end-file") => {
                let reason = match v.get("reason").and_then(Value::as_str) {
                    Some("eof") => EndReason::Eof,
                    Some("quit") => EndReason::Quit,
                    Some("error") => EndReason::Error(
                        v.get("file_error")
                            .and_then(Value::as_str)
                            .unwrap_or("error")
                            .to_owned(),
                    ),
                    _ => EndReason::Stopped,
                };
                if entry.is_some() && entry == self.current {
                    self.current = None;
                }
                self.end(entry, reason);
            }
            Some("property-change") => self.property(v),
            _ => {}
        }
    }

    fn property(&mut self, v: &Value) {
        let data = v.get("data").unwrap_or(&Value::Null);
        match v.get("name").and_then(Value::as_str) {
            Some("time-pos") => {
                let Some(p) = data.as_f64() else { return };
                if self
                    .last_pos
                    .is_none_or(|last| (p - last).abs() >= POSITION_STEP)
                {
                    self.last_pos = Some(p);
                    self.send(PlayerEvent::Position(p));
                }
            }
            Some("duration") => {
                if let Some(d) = data.as_f64() {
                    self.send(PlayerEvent::Duration(d));
                }
            }
            Some("pause") => {
                if let Some(b) = data.as_bool() {
                    self.send(PlayerEvent::Paused(b));
                }
            }
            Some("eof-reached") => {
                if data.as_bool() == Some(true) && self.current.is_some() {
                    self.end(self.current, EndReason::Eof);
                }
            }
            Some("playlist-pos") => {
                if let Some(n) = data.as_i64() {
                    self.playlist.0 = Some(n);
                    self.playlist_changed();
                }
            }
            Some("playlist-count") => {
                if let Some(n) = data.as_i64() {
                    self.playlist.1 = Some(n);
                    self.playlist_changed();
                }
            }
            _ => {}
        }
    }

    fn playlist_changed(&mut self) {
        if let (Some(pos), Some(count)) = self.playlist
            && self.last_playlist != Some((pos, count))
        {
            self.last_playlist = Some((pos, count));
            self.send(PlayerEvent::PlaylistPos { pos, count });
        }
    }

    /// Reports an entry's end once (mpv reports EOF twice: `eof-reached`, then `end-file`).
    fn end(&mut self, entry: Option<i64>, reason: EndReason) {
        if let Some(e) = entry
            && !self.ended.insert(e)
        {
            return;
        }
        self.send(PlayerEvent::FileEnded { entry, reason });
    }

    fn send(&self, e: PlayerEvent) {
        let _ = self.events.send(e);
    }
}

/// The child's exit code: waits up to [`EXIT_WAIT`], then kills it (`None`).
fn wait_exit(child: &mut Option<Child>) -> Option<i32> {
    let c = child.as_mut()?;
    let deadline = Instant::now() + EXIT_WAIT;
    loop {
        match c.try_wait() {
            Ok(Some(status)) => return status.code(),
            Ok(None) if Instant::now() < deadline => thread::sleep(RETRY),
            _ => {
                kill(Some(c));
                return None;
            }
        }
    }
}
