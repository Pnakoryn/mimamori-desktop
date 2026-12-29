# Workspace layout and runtime

Issue #7.

## Context
The app is a UI over a long-running service: list sync, library scans, release feeds, the torrent engine and the player trackers. The ported logic (release parser, recognition, rules) is pure and is tested against the shared test set. Keeping it free of IO and UI keeps those tests fast and lets the UI change without touching them.

## Decision
Three crates in one Cargo workspace:

| Crate | Holds | Depends on |
|---|---|---|
| `crates/core` (`mimamori-core`) | Pure logic ported from mimamori: release parser, recognition, anime-relations, rules and ranking, wanted episodes, folder layout. No IO, no async. | serde and small pure crates only |
| `crates/service` (`mimamori-service`) | Everything with IO: storage, list services (AniList now, MAL and Kitsu next, behind one `ListService` trait), release sources, the `TorrentEngine` and its librqbit implementation, player adapters and the tracker, the scheduler, settings and secrets, the update check. | core, tokio, reqwest, rusqlite, librqbit |
| the root package (`mimamori-desktop`) | The binary: Iced screens, theme, tray, OS notifications, single-instance handling. | service, iced |

- **Runtime.** `main` starts a tokio runtime and the service on it, then runs Iced on the main thread (macOS requires it). The UI sends commands through a cloneable service handle and receives service events through an Iced `Subscription`. The UI never touches the database or the network directly.
- **Single instance.** A second start hands over to the running app (it shows its window) and exits. The two talk over a local socket (`interprocess`: a Unix socket on Linux and macOS, a named pipe on Windows).
- **Player adapters** keep the shape from research #2 (`docs/research/player-tracking.md`), with tokio channels. mpv's IPC is a Unix socket on Linux and macOS and a named pipe on Windows. The tracker sees only `PlayerEvent`s.
- **Cross-platform rules.** OS-specific code lives only in `#[cfg(target_os = ...)]` modules behind one function or trait. Paths come from the `directories` crate, never hard-coded. Every new dependency must build for `x86_64-pc-windows-gnu` (the CI check, `2026-12-13-7-ci-cross-platform.md`).

## Consequences
- `core` tests run without a database, network or display.
- If compile times hurt, a module of `service` (torrent, players) becomes its own crate. Not before.
