# Taiga feature gap vs mimamori (research #4)

Sources: taiga.moe feature page, erengy/taiga README, and my knowledge of Taiga v1 (Windows, C++) and v2 (alpha rewrite, cross-platform, still missing v1 features). Taiga is GPLv3: this is feature level only, nothing copied. mimamori: `README.md`, `docs/DESIGN.md` (goals, non-goals, package table) and `ls internal/`. Items from Taiga's wiki that I could not re-check online are marked (memory).

Legend: must = first release, later = after first release, skip = not planned.

## 1. Taiga features vs mimamori vs desktop app

| Taiga feature | mimamori | Desktop v1 | Why |
|---|---|---|---|
| List service: AniList | yes (OAuth, core) | must | Source of truth per product direction; code exists. |
| List service: MyAnimeList | adapter, "frozen" | later | Taiga users expect it, but a second service doubles sync edge cases. Keep the `animelist` interface so it can come. |
| List service: Kitsu | adapter, "frozen" | later | Same as MAL. |
| Several accounts / cross-service sync | several lists into one catalog (`listsync`, `idmap`) | skip | Taiga itself has no cross-service sync. |
| List view by status (watching, completed, on hold, dropped, planned) with tabs, sort, filter | yes (statuses, series list) | must | Core of "Taiga-level list management". |
| Edit status, progress (+/- episode), score | yes (`watchdone.Save`, UI/REST/MCP; AniList first) | must | Core. |
| Edit rewatch count / REPEATING | status REPEATING read; rewatch count not documented | must | Cheap with AniList `repeat` field; progress tracking needs it. |
| Edit start/finish dates | not in the reviewed docs | must | Part of any list editor; AniList fields. |
| Edit notes | not in the reviewed docs | must | Same. Also private flag if AniList exposes it (later). |
| Custom lists / tags / priority (MAL) | no | skip | Service-specific, little use. |
| Offline queue (edits queued until online, then synced) | writes go to AniList first, fails if offline | must | Desktop app is often offline; list edits must not be lost. Needs a local list copy plus a pending-write queue. |
| Search anime (online) and add to list | `metadata` lookup, follow writes to the list | must | Needed to add shows. |
| Seasons browser (charts by season, sort by score, filter by genre, add to list) | `season` package, week guide | must | Named in the brief; also feeds the "follow" flow. |
| Anime detail page (synopsis, cover, genres, studios, relations, episodes) | `metadata`, `covers`, `relations`, `franchise` | must | Needed by list and season views. |
| Discover / suggestions | no | later | Taiga v1 "suggestions" (memory); needs recommendation data (AniList provides). |
| History (list changes, undo) | `audit` log, ledger history per episode | later | Useful, but the audit log can be shown as history first. |
| Statistics (counts, mean score, days watched, score distribution) | no | later | Nice; cheap from the local list once it exists. |
| Now-playing detection (poll player windows or media sessions, parse the title, recognise the series) | no (reads Jellyfin played state instead) | must | Core of the brief, but the owner chose to launch the player from the app. Launching gives the file and the process; see Q1. |
| Player support list (MPC-HC, mpv, VLC, PotPlayer, Kodi, ...) | no | must (mpv, VLC) | Pick two that are scriptable on Linux, Windows and macOS. More later. |
| Streaming-site detection via browser extension/titles (Crunchyroll etc.) | no | skip | Windows window-title hacks, fragile, out of scope (local files only). |
| Auto-update list after watching (threshold, e.g. 80%, or delay) | `watchsync` raises progress forward-only from Jellyfin | must | The outcome the app is for. Reuse rules: forward only, never complete without a request, cap at episode count. |
| Library folders (several roots, scan, match files to series) | `library`, `layout`, `recognition` | must | Needed to launch episodes and for gap filling. |
| Recognition (filename to series and episode, Anitomy-style, anime-relations) | `release`, `recognition`, `relations` | must | Carry over: it is mimamori's strongest piece. |
| Open episode / folder from the list ("play next") | no (headless) | must | Launches the player; that is how progress is seen. |
| Torrent feed (RSS) with filters | `source` (nyaa, SubsPlease, AnimeTosho, Torznab), `rules` | must | Brief: Taiga-level plus mimamori. |
| Manual feed selection (browse results, pick, download) | `manual` | must | Taiga's basic flow. |
| Auto feed filters (group, resolution, regex, per anime, "discard already seen") | `rules` engine (discard/prefer/group priority, explained) | must | Carry over; covers Taiga filters and goes beyond them. |
| Send torrent to external client / open magnet | `client` (qBittorrent, Transmission, Deluge) | skip | Built-in client replaces it; keep the interface only if cheap. |
| Built-in torrent client | `client/embedded` (anacrolix) | must | Brief. |
| Archive/organise downloaded files (rename template, move to library) | `organise` | later | Useful, but v1 can save straight into the library folder. |
| Sharing: Discord rich presence | no (`notify` has Discord webhook for events) | later | Cheap, popular, desktop only. |
| Sharing: announce to IRC / HTTP request with template text | no | skip | Niche; one generic webhook covers HTTP. |
| Twitter/social post (memory, removed in later v1) | no | skip | Dead. |
| Notifications (balloon tips: new episode, download done) | `notify` (ntfy, Discord, webhook) | must | Use OS notifications; keep webhook as later. |
| Auto-update checks | `upgrade` is quality upgrades, not app update; Docker/LXC deploy | must | A desktop app needs a signed self-update or a store channel. |
| Theme / dark mode, localisation | dark-first UI, English | later | Dark first; localisation after v1. |
| Tray icon, start with OS, minimise to tray | no | later | Background feed polling needs it; v1 can run only while open. |
| Import/export list (XML) | no | skip | Services already export. |
| Settings: app, service, library, recognition, sharing, torrent | Settings pages, secrets in SQLite | must | One home per setting carries over. |
| Windows only | Linux, Docker, LXC | must (cross-platform) | Brief: Windows, macOS, Linux. |

## 2. mimamori features that should NOT carry over

| mimamori feature | Why not |
|---|---|
| Jellyfin refresh and `watchsync` from Jellyfin played state (`mediaserver`) | Brief excludes Jellyfin. Player-launch tracking replaces it. Reuse the forward-only rules, not the code path. |
| Auth modes, password login, `user set-password`, DNS-rebinding and Host checks, API scopes and tokens | Single local user, no server. |
| Docker image, Proxmox LXC, `deploy/`, backup/restore CLI, `doctor` for hosting | Hosting only. Keep a plain "export data" later. |
| REST API, MCP agent endpoint (`mcpbridge`, `web/mcp`) | Server-side agent access; a desktop app can skip it in v1. Reconsider later (local-only MCP). |
| `diskguard`, `diskspace` as a gate for a shared server | Local disk check is enough as one warning (later). |
| qBittorrent, Deluge, Transmission clients, path mapping | Built-in client only. Path mapping exists for remote clients. |
| `nonet`, `smoke`, `e2e` harnesses | Test tooling, not product. Keep in the test setup. |
| htmx server-rendered UI | The desktop UI stack is a separate decision (#1). |
| Remote shares / multi-instance client configs | Brief: a mounted path is fine, nothing else. |

## 3. mimamori features Taiga lacks and worth keeping

| Feature | Why keep | When |
|---|---|---|
| Explainable decisions (why a release was picked or rejected) and dry run (`rules`, `dispatch`) | Trust in automation; Taiga is opaque. | must |
| Provider/group preference ranking, quality and version rules (v2 over v1), trusted flag, seeders, size | Better than Taiga's include/exclude filters. | must |
| Episode ledger (per-episode state: missing, queued, downloading, have, archived) and the wanted calculator | Gap filling, backfill, batches. | must |
| Cross-provider ID mapping (`idmap`, offline database, ODbL) | Required for any second service and for relations. | must |
| Anime-relations (continuous numbering, "S2" naming) | Recognition correctness. | must |
| Planner (feed polling vs targeted search, batch vs single) | Fewer requests, better results. | must |
| Download gates, approval mode, canary | Safety for unattended downloading; approval mode in particular. | later |
| Quality upgrades (`upgrade`) | Replace a worse release later. | later |
| Archive and deletion detection (`library/removals`) | Keeps the ledger honest when the user deletes files. | later |
| Follow: following a show writes it to the AniList list | Fits "list is the source". | must |
| Finished-watching rule: suggest COMPLETED with a score, never auto-complete (`watchdone`) | Safe progress handling. | must |
| Week/airing guide (`season`, live panel) | Taiga has only season charts. | later |
| Several title sources (romaji, English, native, synonyms, user aliases) | Name-robust matching. | must |
| Audit log of every write | Doubles as history. | later |
| Secrets sealed in SQLite (`secrets`) | OS keychain is the better desktop fit; see Q4. | must |
| Notifications queue with retry and repeat suppression | Keeps event notifications calm. | later |

## 4. Must-list (first release)

1. AniList login (OAuth) and list sync, with a local copy of the list.
2. List view by status; edit status, progress, score, rewatch, dates, notes; offline queue for edits.
3. Search, anime detail page, seasons browser, add to list / follow.
4. Library folders: scan, recognition, relations, ID mapping.
5. Play next: launch the player (mpv and VLC first) from the app, detect progress, raise AniList progress forward-only.
6. Torrent feeds (nyaa, SubsPlease), filters and ranking with explanations, dry run, manual pick.
7. Built-in torrent client, episode ledger and gap filling.
8. OS notifications, settings, app updates, Windows/macOS/Linux builds.

## 5. Open questions for the owner

- Q1/Q2 (watched detection, players started outside the app): decided in #2, `player-tracking.md`.
- Q3. Settled: a Rust rewrite (UI framework in #1, torrent engine in #3); mimamori's tests become the shared test set (#5).
- Q4. Credentials: OS keychain instead of AES-sealed SQLite. Recommend keychain.
- Q5. Background operation: does the first release poll feeds only while the app is open? Recommend yes; tray and autostart later.
- Q6. MAL and Kitsu: really later, or must for Taiga users? Recommend later; AniList only matches the product direction.
- Q7. Data migration: should a mimamori database import be offered? Recommend later, if the owner uses both.
- Q8. License: GPL-3.0-or-later like mimamori (the shared test set and re-derived logic come from it); confirm.
