# mimamori-desktop

A desktop anime app for Linux and Windows, written in Rust:

- **Your AniList list:** progress, scores and status, edited in the app and synced both ways. Changes wait while you are offline.
- **New episodes:** finds releases on nyaa.si and SubsPlease, ranks them by your rules and downloads them with a built-in torrent client, on its own or after your OK.
- **Your library:** scans your folders and matches the files to the series.
- **Your player:** episodes open in mpv, or MPC-HC or MPC-BE on Windows, and count as watched once you have seen most of them.

It carries over the search and matching of [mimamori](https://github.com/Pnakoryn/mimamori), a server for the same job.

## Install

Get the newest version from the [releases page](https://github.com/Pnakoryn/mimamori-desktop/releases/latest). `SHA256SUMS` there has the checksums.

- **Linux (x86-64):** make the `.AppImage` executable (`chmod +x`) and start it.
- **Windows (x86-64):** start the `.exe`; there is no installer. The file is not signed, so Windows may warn about an unknown publisher.
- **macOS:** no download yet. The code is meant to build there, but it is not tested.

The app looks for a newer version once a day and links to it; it never installs one. The switch is in **Settings**.

## AniList

To log in you create an API client of your own on AniList (free, takes a minute) and enter its ID. The app shows the steps.

An account is optional: without one the app searches AniList and nyaa.si and downloads torrents by hand.

## Build

- `make build` for this machine: `target/release/mimamori-desktop`. The Rust version is in `rust-toolchain.toml`.
- `mise x zig@0.15.2 -- scripts/appimage.sh` for the Linux AppImage, in `dist/` (needs `cargo-zigbuild`).

The design is in `docs/DESIGN.md`, the screens in `docs/UI.md`. How work is done here: `AGENTS.md`.

## License

GPL-3.0-or-later. See `LICENSE`.
