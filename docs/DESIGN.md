# mimamori-desktop design

A cross-platform desktop anime app (Linux, Windows, macOS) for one person on their own computer: Taiga-level list management, mimamori's library scan and release ranking, a built-in torrent client, and watched progress from the user's own player. No server, no hosting, no Jellyfin; a mounted network share is just a path.

Decisions are in `docs/decisions/`, one file each. Research is in `docs/research/`. Screens, navigation and the look: `docs/UI.md`.

## First release

Decided in #6 (2026-12-13) from the Taiga gap list (`docs/research/taiga-gap.md`). Every row of that table stands as written there, except where this section says otherwise.

### In the first release
1. **AniList** login (OAuth) and sync, with a local copy of the list. The account is optional: without one the app still searches and browses AniList, finds torrents on nyaa.si and downloads them ([decision](decisions/2026-12-23-199-no-account.md)).
2. **List management:** list view by status; edit status, progress, score, rewatch, start/finish dates, notes; an offline queue for edits made without a connection.
3. **Discovery:** search, series detail page, seasons browser, add to list / follow.
4. **Library:** library folders, scan, recognition, anime-relations, ID mapping.
5. **Play next:** the app launches the episode in the user's player and tracks it over the player's control channel (`docs/research/player-tracking.md`): mpv (and IINA on macOS) on every OS, MPC-HC/BE on Windows. Progress goes to AniList forward only. Watching an episode moves a Planning series to Watching, and the last episode to Completed ([decision](decisions/2026-12-21-155-desktop-app.md)). Players the app did not launch are not detected.
6. **Releases:** feeds from nyaa.si and SubsPlease ([decision](decisions/2026-12-13-6-release-sources.md)); ranking and filter rules that explain each pick; manual pick from search results; a free-text nyaa.si search, magnet links and `.torrent` files by hand ([decision](decisions/2026-12-23-199-no-account.md)).
7. **Downloading:** ask by default (the app shows the pick and why, one click downloads); auto as a setting ([decision](decisions/2026-12-13-6-ask-mode-default.md)). Built-in torrent client, episode ledger, gap filling.
8. **Running in the background:** closing the window keeps the app in the system tray (feeds, downloads, seeding); Quit stops everything until the next start ([decision](decisions/2026-12-13-6-tray-background.md)).
9. **Settings** in the database, **OS notifications** with one switch, **secrets** in a user-only file ([decision](decisions/2026-12-21-155-desktop-app.md), [secrets](decisions/2026-12-13-6-secrets-file.md)), a daily **database backup**, an **update check** that links to the download ([decision](decisions/2026-12-13-6-update-check.md)). The release is a **Linux** AppImage ([decision](decisions/2026-12-23-203-appimage.md)); the code stays cross-platform, and Windows and macOS follow once the owner has tested them (#7).

### Later
- MyAnimeList and Kitsu as list services: the release right after the first ([decision](decisions/2026-12-13-6-list-services.md)).
- Stats, history, organise and rename files, Discord status, start with the OS, quality upgrades and replacing a file on request (#95), the airing week guide, AnimeTosho and Torznab sources, self-installing updates, VLC (and other players), localisation, importing a mimamori database, archiving a finished series' folder to another drive, actions in the finder (#3).

### Not planned
- Detecting video on streaming sites; IRC and HTTP announcements; XML list import and export; external torrent clients (qBittorrent, Transmission, Deluge); several accounts per service.
- From mimamori: Jellyfin, logins and API tokens, the REST API and MCP endpoint, Docker and LXC hosting; signed approval links, the external-client canary and the move step after a download ([#109](decisions/2026-12-20-109-downloads.md)).

### Overrides of the Taiga gap table
| Row | Table says | Decided |
|---|---|---|
| Player support list | must (mpv, VLC) | must: mpv/IINA and MPC-HC/BE; VLC later (#2) |
| Now-playing detection of players not launched by the app | must | not in the first release (#2) |
| Tray icon, minimise to tray | later | must; start with the OS stays later |
| Torrent feed sources | nyaa, SubsPlease, AnimeTosho, Torznab | nyaa.si and SubsPlease; the others later |
| Dry run | must | dropped: ask mode shows the same |
| Download gates, approval mode | later | ask mode is the default (must); other gates later |
| Secrets sealed in SQLite / OS keychain | must | a user-only file |
| Auto-update checks | must (self-update) | check and link; self-install later |
| Platforms | Linux, Windows, macOS | Linux in the first release; Windows and macOS after the owner's test runs (#7) |
| MyAnimeList, Kitsu | later | the release right after the first |

## Architecture

Decided in #7 (2026-12-13) from research #1, #2, #3 and #5. One decision record per pick in `docs/decisions/2026-12-13-7-*.md`.

### Building blocks
- **UI:** Iced 0.14, run as a daemon so the app outlives its window ([decision](decisions/2026-12-13-7-ui-iced.md)).
- **Torrent:** librqbit 9.1.0 behind a `TorrentEngine` trait. The app adds seed ratio and seed time, the on-finish action, and per-torrent limits ([decision](decisions/2026-12-13-7-torrent-librqbit.md)).
- **Players:** the adapters and tracker from research #2: mpv/IINA over JSON IPC, MPC-HC/BE over the web interface ([research](research/player-tracking.md)).
- **Storage:** one SQLite database (rusqlite, bundled), settings in the database's `settings` table, secrets in a user-only file ([decision](decisions/2026-12-21-155-desktop-app.md)), OS folders from `directories` ([decision](decisions/2026-12-13-7-storage.md)). Schema v1 is mimamori's minus the server-only tables, and app state the UI edits (rule ranking, gate patch, grace) stays in the database's `settings` table ([decision](decisions/2026-12-17-38-store-schema.md)). The library may span several folders (`library_roots`); file and folder paths are stored relative to their root, and a series' own folder is a flag on its folder row ([decision](decisions/2026-12-17-51-library-roots.md)).
- **Tray:** ksni on Linux, tray-icon on Windows and macOS ([decision](decisions/2026-12-13-7-tray.md)).
- **anime-relations:** a copy in the binary, refreshed daily ([decision](decisions/2026-12-13-7-anime-relations.md)).
- **AniList client:** reqwest with rustls on aws-lc-rs, async on tokio ([decision](decisions/2026-12-17-68-anilist-client.md), [TLS provider](decisions/2026-12-30-5-aws-lc-rs.md)).
- **Release sources:** a sync `Source` trait over async clients, one shared `Arc<Limiter>` per site, a `Cancel` flag in place of Go's context ([decision](decisions/2026-12-18-95-source-core.md)).
- **nyaa.si source:** hand-written subsets of Go's `encoding/xml` and `net/url` so feeds and base URLs behave as in Go, SHA-256 cache keys, a `mimamori-desktop/<version>` User-Agent ([decision](decisions/2026-12-18-95-nyaa-source.md)).
- **SubsPlease source:** the airing feed without text search, another source's stored row wins, a 6 h schedule cache ([decision](decisions/2026-12-18-95-subsplease-source.md)).

### Crates and runtime
```
mimamori-desktop (binary)   Iced screens, theme, tray, notifications, single instance
  └─ mimamori-service       storage, list services, sources, torrent engine, players, scheduler
       └─ mimamori-core     pure logic: release parser, recognition, relations, rules, wanted, layout
```
- `core` has no IO and no async; it is tested against the shared test set.
- The service runs on a tokio runtime. Iced runs on the main thread. The UI sends commands through a service handle and receives events through a subscription; it never touches the database or the network.
- A second start of the app hands over to the running one.
- [Decision](decisions/2026-12-13-7-workspace-runtime.md).

### Where things live
| | Default |
|---|---|
| Library (downloads go here, the scan reads it) | `Anime` in the OS videos folder (`~/Videos/Anime`, `~/Movies/Anime` on macOS); changed in settings, more folders allowed; one setting picks the folder new series go into (the first one by default), each series in a subfolder named by its romaji title |
| Secrets | the OS config folder (`~/.config/mimamori-desktop/` on Linux) |
| Database (with all settings), torrent state | the OS data folder (`~/.local/share/mimamori-desktop/` on Linux) |
| Database backups | `backups/` in the data folder, one a day, the newest 7 kept |
| Covers | the OS cache folder |

### Tests
- The ported logic passes mimamori's test set at the same gates. The set is copied from a pinned mimamori commit into `testdata/shared/` ([decision](decisions/2026-12-13-7-shared-testdata.md)).
- Port order: `docs/research/port-inventory.md`, "Suggested port order".

### Platforms, CI, packaging
- Linux first. The code stays cross-platform: OS-specific code only in `cfg` modules, no hard-coded paths.
- CI runs the tests on Linux and Windows and the lints on Linux; a version tag drafts a release ([decision](decisions/2026-12-29-213-github-release.md)). macOS is checked by hand on the owner's Mac.
- First release: a Linux AppImage and a plain Windows `.exe`. macOS packaging is decided at its first run. Builds are unsigned for now. The update check asks this repository's latest release on GitHub.
- [Decision](decisions/2026-12-13-7-ci-cross-platform.md).
