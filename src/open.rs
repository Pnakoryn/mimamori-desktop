//! Open a URL or a folder in the OS's own program, and pick a folder.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

fn spawn(mut cmd: Command) -> io::Result<()> {
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Open a web address in the default browser.
///
/// # Errors
/// Fails when the opener cannot start.
pub fn url(u: &str) -> io::Result<()> {
    #[cfg(target_os = "windows")]
    let cmd = {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler").arg(u);
        c
    };
    #[cfg(target_os = "macos")]
    let cmd = {
        let mut c = Command::new("open");
        c.arg(u);
        c
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(u);
        c
    };
    spawn(cmd)
}

/// Open a file or folder in the OS's file manager or default program.
///
/// # Errors
/// Fails when the opener cannot start.
pub fn path(p: &Path) -> io::Result<()> {
    #[cfg(target_os = "windows")]
    let cmd = {
        let mut c = Command::new("explorer");
        c.arg(p);
        c
    };
    #[cfg(target_os = "macos")]
    let cmd = {
        let mut c = Command::new("open");
        c.arg(p);
        c
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(p);
        c
    };
    spawn(cmd)
}

/// Ask for a folder; `None` when cancelled.
pub async fn pick_folder(title: &str) -> Option<PathBuf> {
    let h = rfd::AsyncFileDialog::new()
        .set_title(title)
        .pick_folder()
        .await?;
    Some(h.path().to_path_buf())
}

/// Ask for a `.torrent` file and read it; `None` when cancelled.
pub async fn pick_torrent() -> Option<Vec<u8>> {
    let h = rfd::AsyncFileDialog::new()
        .set_title("Torrent file")
        .add_filter("Torrent files", &["torrent"])
        .pick_file()
        .await?;
    Some(h.read().await)
}
