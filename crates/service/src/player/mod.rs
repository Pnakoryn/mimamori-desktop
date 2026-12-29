//! The player adapters and the play flow.
//!
//! A [`Player`] launches the user's own player for a [`LaunchRequest`] and returns a
//! [`Session`]: the player's [`PlayerEvent`]s on a std channel and a way to ask it to quit.
//! The events end after [`PlayerEvent::Exited`], which is always the last one.

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{SystemTime, UNIX_EPOCH};

pub use mimamori_core::watch::{EndReason, PlayerEvent};
use mimamori_core::watch::{Tracker, Update};
use rusqlite::Connection;

use crate::app::{AppEvent, Ctx, PlayerUpdate};
use crate::app_settings::AppSettings;
use crate::store::{self, Store};
use crate::views;

pub mod mpc;
pub mod mpv;
pub mod playback;

/// What to play (docs/research/player-tracking.md, "Player-adapter interface").
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaunchRequest {
    /// Absolute paths, in play order.
    pub files: Vec<PathBuf>,
    /// The resume point of the first file, in seconds.
    pub start: Option<f64>,
    /// The user's own player arguments.
    pub extra_args: Vec<String>,
}

type Closer = Box<dyn FnMut() -> io::Result<()> + Send>;

/// One running player: its events and a way to close it. Deliberately not `Debug`: callers
/// write `attach(..).err().expect(..)`, which clippy's `err_expect` flags once it is.
pub struct Session {
    events: Receiver<PlayerEvent>,
    close: Closer,
    warning: Option<String>,
}

impl Session {
    pub fn new(
        events: Receiver<PlayerEvent>,
        close: impl FnMut() -> io::Result<()> + Send + 'static,
    ) -> Session {
        Session {
            events,
            close: Box::new(close),
            warning: None,
        }
    }

    /// Attaches a warning for the user (for example an exposed player web interface).
    #[must_use]
    pub fn with_warning(mut self, warning: String) -> Session {
        self.warning = Some(warning);
        self
    }

    /// The player's events; they end after `Exited`.
    #[must_use]
    pub fn events(&self) -> &Receiver<PlayerEvent> {
        &self.events
    }

    #[must_use]
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// Asks the player to quit; the events still end with `Exited`.
    ///
    /// # Errors
    /// The player could not be reached.
    pub fn close(&mut self) -> io::Result<()> {
        (self.close)()
    }
}

/// A player the app can launch and follow.
pub trait Player: Send + Sync {
    /// Starts the player on `req` and follows it.
    ///
    /// # Errors
    /// The player could not be started or reached, or refused a file.
    fn launch(&self, req: LaunchRequest) -> io::Result<Session>;
}

// The play flow (step 10): which player, where it is, and one "Play".

/// The player kind of the settings.
pub use crate::app_settings::PlayerKind as Kind;

impl Kind {
    /// The program file names searched for this kind.
    #[must_use]
    pub fn program_names(self) -> &'static [&'static str] {
        match self {
            Kind::Mpv if cfg!(windows) => &["mpv.exe"],
            Kind::Mpv => &["mpv"],
            Kind::Mpc if cfg!(windows) => {
                &["mpc-hc64.exe", "mpc-hc.exe", "mpc-be64.exe", "mpc-be.exe"]
            }
            Kind::Mpc => &[],
        }
    }
}

/// The install folders searched after `PATH`.
#[must_use]
pub fn default_dirs(kind: Kind) -> Vec<PathBuf> {
    let dirs: &[&str] = match kind {
        Kind::Mpc if cfg!(windows) => &[
            r"C:\Program Files\MPC-HC",
            r"C:\Program Files (x86)\MPC-HC",
            r"C:\Program Files\MPC-BE x64",
            r"C:\Program Files\MPC-BE",
        ],
        Kind::Mpv if cfg!(target_os = "macos") => &[
            "/Applications/mpv.app/Contents/MacOS",
            "/opt/homebrew/bin",
            "/usr/local/bin",
        ],
        _ => &[],
    };
    dirs.iter().map(PathBuf::from).collect()
}

/// The player program: `configured` when set (and a file), else the first match on
/// `path_var`, then in `extra_dirs`.
#[must_use]
pub fn find_in(
    kind: Kind,
    configured: &str,
    path_var: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if !configured.is_empty() {
        let p = PathBuf::from(configured);
        return p.is_file().then_some(p);
    }
    let on_path = path_var.map(std::env::split_paths).into_iter().flatten();
    on_path
        .chain(extra_dirs.iter().cloned())
        .flat_map(|dir| kind.program_names().iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
}

/// [`find_in`] over `PATH` and [`default_dirs`].
#[must_use]
pub fn find(kind: Kind, configured: &str) -> Option<PathBuf> {
    find_in(
        kind,
        configured,
        std::env::var_os("PATH").as_deref(),
        &default_dirs(kind),
    )
}

/// The player the settings name, found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerConfig {
    pub kind: Kind,
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// The player of the settings, searched on `path_var` and in `extra_dirs`.
///
/// # Errors
/// [`PlayError::NoPlayer`] when none is set, [`PlayError::PlayerNotFound`] when it is not
/// found.
pub fn configured_in(
    c: &Connection,
    path_var: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Result<PlayerConfig, PlayError> {
    let Some(p) = AppSettings::read(c).player else {
        return Err(PlayError::NoPlayer);
    };
    let Some(program) = find_in(p.kind, &p.path, path_var, extra_dirs) else {
        let name = if p.path.is_empty() {
            p.kind.as_str().to_owned()
        } else {
            p.path.clone()
        };
        return Err(PlayError::PlayerNotFound(name));
    };
    Ok(PlayerConfig {
        kind: p.kind,
        program,
        args: p.args_list(),
    })
}

/// [`configured_in`] over `PATH` and [`default_dirs`].
///
/// # Errors
/// As [`configured_in`].
pub fn configured(c: &Connection) -> Result<PlayerConfig, PlayError> {
    let Some(kind) = AppSettings::read(c).player.map(|p| p.kind) else {
        return Err(PlayError::NoPlayer);
    };
    configured_in(c, std::env::var_os("PATH").as_deref(), &default_dirs(kind))
}

/// The adapter of a configured player.
#[must_use]
pub fn adapter(cfg: &PlayerConfig) -> Box<dyn Player> {
    match cfg.kind {
        Kind::Mpv => Box::new(mpv::Mpv::new(cfg.program.clone())),
        Kind::Mpc => Box::new(mpc::Mpc::new(cfg.program.clone())),
    }
}

/// Why "Play" did not start; the texts are shown as they are.
#[derive(Debug)]
pub enum PlayError {
    NoPlayer,
    PlayerNotFound(String),
    NoFile { series_id: i64, ep: u32 },
    Launch(io::Error),
    Store(store::Error),
}

impl fmt::Display for PlayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlayError::NoPlayer => {
                f.write_str("no player is set up: choose mpv or MPC in Settings")
            }
            PlayError::PlayerNotFound(p) => {
                write!(f, "{p} was not found: set its path in Settings")
            }
            PlayError::NoFile { ep, .. } => write!(f, "episode {ep} is not on disk"),
            PlayError::Launch(e) => write!(f, "the player did not start: {e}"),
            PlayError::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PlayError {}

impl From<store::Error> for PlayError {
    fn from(e: store::Error) -> PlayError {
        PlayError::Store(e)
    }
}

/// A started "Play".
#[derive(Clone, Debug, PartialEq)]
pub struct PlayStarted {
    pub series_id: i64,
    pub ep: u32,
    pub path: PathBuf,
    pub resume_at: Option<f64>,
    pub warning: Option<String>,
}

/// Launches `file` on `player` at its stored resume point and follows the session in a
/// thread with its own connection to `db`: each verdict on the launched file is recorded and
/// `notify`d.
///
/// # Errors
/// [`PlayError::Launch`] when the player or the thread did not start, [`PlayError::Store`]
/// when the stored playback cannot be read.
#[allow(clippy::too_many_arguments)]
pub fn play_with(
    st: &mut Store,
    db: &Path,
    player: &dyn Player,
    extra_args: Vec<String>,
    series_id: i64,
    ep: u32,
    file: &Path,
    notify: impl Fn(PlayerUpdate) + Send + 'static,
) -> Result<PlayStarted, PlayError> {
    let path = std::path::absolute(file).map_err(PlayError::Launch)?;
    let stored = playback::load(st.conn(), series_id, ep)?;
    let start = stored.as_ref().and_then(|s| s.position);
    let session = player
        .launch(LaunchRequest {
            files: vec![path.clone()],
            start,
            extra_args,
        })
        .map_err(PlayError::Launch)?;
    let warning = session.warning().map(str::to_owned);
    let earlier = stored.map_or_default(|s| s.played);
    let db = db.to_path_buf();
    let launched = path.clone();
    std::thread::Builder::new()
        .name("player-watch".to_owned())
        .spawn(move || {
            let Ok(mut store) = Store::open(&db) else {
                return;
            };
            let mut tracker = Tracker::new();
            tracker.remember(launched.clone(), earlier);
            for mut e in session.events() {
                // From here on the launched file has one name, the one its earlier ranges have.
                if let PlayerEvent::FileStarted { path, .. } = &mut e
                    && same_file(path, &launched)
                {
                    path.clone_from(&launched);
                }
                for u in tracker.feed(&e) {
                    let (Update::Watched(v) | Update::Ended(v)) = u;
                    if v.path != launched {
                        continue;
                    }
                    let _ = playback::record(&mut store, series_id, ep, &v, now_secs());
                    notify(PlayerUpdate {
                        series_id,
                        ep,
                        watched: v.watched,
                    });
                }
                if matches!(e, PlayerEvent::Exited { .. }) {
                    break;
                }
            }
        })
        .map_err(PlayError::Launch)?;
    Ok(PlayStarted {
        series_id,
        ep,
        path,
        resume_at: start,
        warning,
    })
}

/// "Play" on an episode: the configured player on the episode's file; updates go out as
/// [`AppEvent::Player`].
///
/// # Errors
/// As [`play_with`], plus [`PlayError::NoPlayer`], [`PlayError::PlayerNotFound`] and
/// [`PlayError::NoFile`].
pub fn play(
    st: &mut Store,
    ctx: &Ctx<'_>,
    series_id: i64,
    ep: u32,
) -> Result<PlayStarted, PlayError> {
    let cfg = configured(st.conn())?;
    let Some(file) = views::episode_file(st.conn(), series_id, ep)? else {
        return Err(PlayError::NoFile { series_id, ep });
    };
    let tx = ctx.events.clone();
    let player = adapter(&cfg);
    play_with(
        st,
        &ctx.dirs.db(),
        player.as_ref(),
        cfg.args,
        series_id,
        ep,
        &file,
        move |u| {
            let _ = tx.send(AppEvent::Player(u));
        },
    )
}

/// Whether two paths name one file. A player may report another spelling than it was given:
/// MPC-HC writes out Windows' short names (`RUNNER~1`).
fn same_file(a: &Path, b: &Path) -> bool {
    let same_text = if cfg!(windows) {
        let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
        norm(a) == norm(b)
    } else {
        a == b
    };
    same_text || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
