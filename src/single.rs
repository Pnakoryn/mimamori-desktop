//! Single instance: a second start asks the running app to show its window.

use std::io::{self, BufRead, BufReader, Write};
use std::thread::JoinHandle;

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, ListenerOptions, Name, Stream,
};

pub const NAME: &str = "mimamori-desktop.sock";

#[derive(Debug)]
pub enum Claim {
    /// This is the first start; it listens.
    First(interprocess::local_socket::Listener),
    /// Another start runs and was asked to show its window.
    Second,
}

/// Why `claim` failed.
#[derive(Debug)]
pub enum ClaimError {
    /// The socket could not be set up; the app may run without single-instance handling.
    Bind(io::Error),
    /// Another start holds the socket but cannot be reached; a second service must not start.
    Unreachable(io::Error),
}

impl std::fmt::Display for ClaimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClaimError::Bind(e) => write!(f, "cannot listen for a second start: {e}"),
            ClaimError::Unreachable(e) => {
                write!(f, "another start is running but does not answer: {e}")
            }
        }
    }
}

/// The socket's file when the OS has no socket namespace (macOS); `None` elsewhere.
fn file(socket: &str) -> Option<std::path::PathBuf> {
    (!GenericNamespaced::is_supported()).then(|| std::env::temp_dir().join(socket))
}

fn name(socket: &str) -> io::Result<Name<'static>> {
    match file(socket) {
        None => socket.to_string().to_ns_name::<GenericNamespaced>(),
        Some(path) => path.to_fs_name::<GenericFilePath>(),
    }
}

fn listen(socket: &str) -> io::Result<interprocess::local_socket::Listener> {
    ListenerOptions::new().name(name(socket)?).create_sync()
}

fn hand_over(socket: &str) -> io::Result<()> {
    let mut s = Stream::connect(name(socket)?)?;
    s.write_all(b"show\n")?;
    s.flush()
}

/// Whether `listen` failed because another start holds the socket. Windows refuses a second
/// first instance of a named pipe with "access denied".
fn in_use(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::AddrInUse
        || (cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied)
}

/// Claim the socket, or hand over to the start that holds it.
///
/// A socket file nobody listens on (left by a crash, macOS only) is removed and claimed.
///
/// # Errors
/// `Bind` when the socket cannot be set up, `Unreachable` when another start holds it but
/// does not answer.
pub fn claim(socket: &str) -> Result<Claim, ClaimError> {
    // Asked first on Windows: not every system there refuses the second listener (Wine).
    if cfg!(windows) && hand_over(socket).is_ok() {
        return Ok(Claim::Second);
    }
    match listen(socket) {
        Ok(l) => Ok(Claim::First(l)),
        Err(e) if in_use(&e) => match hand_over(socket) {
            Ok(()) => Ok(Claim::Second),
            Err(c) => match file(socket) {
                Some(path) if c.kind() == io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(&path).map_err(ClaimError::Unreachable)?;
                    listen(socket)
                        .map(Claim::First)
                        .map_err(ClaimError::Unreachable)
                }
                _ => Err(ClaimError::Unreachable(c)),
            },
        },
        Err(e) => Err(ClaimError::Bind(e)),
    }
}

/// Serve the socket: call `on_show` for each connection that says "show".
pub fn serve(
    listener: interprocess::local_socket::Listener,
    mut on_show: impl FnMut() + Send + 'static,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(conn).read_line(&mut line).is_ok() && line.trim() == "show" {
                on_show();
            }
        }
    })
}
