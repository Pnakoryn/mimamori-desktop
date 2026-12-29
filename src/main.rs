//! mimamori-desktop: the Iced binary. The logic lives in `crates/core` and `crates/service`
//! (`docs/decisions/2026-12-13-7-workspace-runtime.md`).

// No console window next to the app on Windows; a debug build keeps it for its messages.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    match mimamori_desktop::app::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(text) => {
            eprintln!("mimamori: {text}");
            #[cfg(windows)]
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("mimamori")
                .set_description(&text)
                .show();
            ExitCode::FAILURE
        }
    }
}
