# mimamori-desktop UI

The screens, how the user moves between them, the shortcuts and the look. Decided in #8 (2026-12-14) from a clickable Iced mock the owner ran. The screenshots in `docs/ui/` come from that mock, with made-up data and placeholder covers.

To see the real screens next to them: `SHOTS=<empty folder> cargo test --test render -- --ignored` draws every screen with sample data into PNG files. A change to a view is looked at this way before its PR; the simulator tests only find texts.

## Look: Graphite, dark only

The same identity as mimamori's web UI (mimamori `docs/UI.md`, "Identity"), with the same token values ([decision](decisions/2026-12-14-8-graphite-dark.md)):

- **Dark only** for now. There is no light theme and no theme setting.
- A warm near-black ground, the sidebar and cards on the graphite surface, 1 px borders, 2 px corners, no shadows, no gradients.
- **Orange is the only colour that acts:** the primary button, the square marking the current screen, a filled count (something waits for you).
- **Purple means in flight:** a running download's bar.
- Green, yellow and crimson are states, always with a word next to them.
- Headings, the wordmark and counts use the system monospace; everything else uses the system sans. The AppImage ships Noto Sans JP for Japanese titles; a plain build uses the system's fonts (`docs/decisions/2026-12-23-203-appimage.md`).
- Covers are content (Up next, the list's cover view, Seasons, the series page), not decoration.

| Token | Value | Use |
|---|---|---|
| `bg` | `#0f0e0d` (graphite-950) | window ground |
| `surface` | `#181614` (graphite-900) | sidebar, cards |
| `surface-2` | `#23201d` (graphite-800) | secondary buttons, current nav row, the message bar |
| `line` | `#34302b` (graphite-700) | borders |
| `line-strong` | `#80776d` (graphite-450) | hovered border |
| `text` | `#ece8e3` (graphite-100) | text |
| `muted` | `#a69e94` (graphite-300) | secondary text |
| `accent` / `accent-hover` | `#ff7a1a` / `#ff9547` (orange-500/400) | what acts |
| `accent-text` | `#1a0d02` (orange-950) | text on orange |
| `inflight` / `inflight-bg` | `#c9bbff` / `#2a2147` (violet-300/900) | download bars |
| `ok` / `warn` / `bad` | `#7fd49b` / `#e8cf4a` / `#ff7088` | states |
| radius | 2 px | every box and button |

The theme module in the app holds exactly these tokens; a view never uses a colour literal.

## Frame

A fixed sidebar on the left, 210 px: the wordmark, the six screens, and at the bottom the current transfer speeds and the AniList sync state. The current screen has the orange square in front of its label. **Up next** shows a count of what waits for you (episodes to watch plus releases to OK). **Downloads** shows the number of running downloads.

Without an account the sync state reads "AniList: not logged in", Up next and Anime list say why they are empty, and Search and Seasons offer **Find torrents** instead of **Add to Planning**.

Below the content, a one-line message bar reports what the last action did ("Opened Frieren episode 7 in mpv…"). It is not a popup. It is about the page it was said on, so changing the page clears it.

Under 700 px of page width (half of a tiled screen) a screen puts things under each other: buttons go below their row, "Your entry" below the status, and the list's table keeps only title and progress. `WIDTH=640` draws them (`tests/render.rs`).

## Screens

### Up next (start screen)
![Up next](ui/up-next.png)

- **Ready to watch:** every Watching series with an unwatched episode on disk, as a cover card with a **Play** button for the next episode (and how many are on disk).
- **New releases waiting for your OK** (ask mode): the series and episode, the release name, **why this one** in plain words, the size, and **Download**, **Other releases** (opens the series page with that episode's releases) and **Not this one** (blocks this release; the next-best one is offered later). In auto mode this section is absent.
- No airing guide here: the week guide is a later feature (`docs/DESIGN.md`, "Later").

### Anime list
![Anime list, table](ui/anime-list.png)

- Tabs per AniList status with counts: Watching, Planning, Completed, Paused, Dropped.
- A filter box (matches romaji and English titles) and a **Table / Covers** switch.
- Table columns: cover and title (with "N new on disk"), progress with **−/+** in the row, score, type, season. A click on a title opens the series page.

![Anime list, covers](ui/grid.png)

### Series page
![Series page](ui/detail.png)

- Cover, titles, type, episode count, season and studio.
- Status (a dropdown), progress with **−/+**, and score in your AniList score format (100 points, 10 points, 10 with decimals, 5 stars or 3 smileys; 0 means no score).
- **Your entry:** rewatches, started and finished dates, notes. Saved to AniList one second after the last key (Enter saves at once), and queued while offline. A date is sent once it is whole. A reload never touches a box with unsaved text. With status, progress and score, these are every list field of the first release (`docs/DESIGN.md`, "In the first release", item 2).
- **Play episode N**, and the series folder in the library.
- **Episodes:** one row each, with its state in words: Watched; On disk (**Play**); Downloading, with its percent; Released, with the pick (**Download**, **Other releases**) and **Skip episode**; Airs `<weekday> <HH:MM>` in local time ("Airs Sat 17:30").
- **Releases for episode N** (from **Other releases** here or on Up next): every release the sources found for that episode. Ranked ones come first, in your rules' order, each with its size, seeders and why it ranks where it does; the top one is the pick (orange **Download**). Releases the rules left out follow, muted, with the reason ("group not in your list", "re-encode") and **Download anyway**. This is the manual pick of the first release.

![Releases for an episode](ui/releases.png)
- **Back** returns to where the user came from.

### Seasons
![Seasons](ui/seasons.png)

- One season at a time, stepped with **<** and **>**, current season first.
- A card per series: cover, title, type, episodes and studio, and either "On your list: `<status>`" or **Add to Planning**.

### Search
![Search](ui/search.png)

Two tabs, **Anime** and **Torrents** (#199; the screenshot predates the tabs).

- One box that searches AniList (romaji, English, Japanese). Results show the cover, title, type, episodes, season and studio, the list status if the series is on the list, and **Add to Planning**.

- **Torrents** searches nyaa.si by free text, in one category (English-translated, all anime, raw), ordered by seeders or date. Each result shows its size, seeders and date, and **Download**, or "In Downloads" when it is there. It works whichever release sources Settings has on: those are the automatic ones.

### Downloads
![Downloads](ui/downloads.png)

- In the header: the total speeds with their limits, and **Pause all**.
- **Downloading** and **Seeding** sections. Each row has the series, the release, a bar, the size, percent and speeds (or the ratio against the limit while seeding), **Pause/Resume**, **Open folder** and **Remove**. Remove asks first, in the row: keep the files, delete them, or cancel.
- Above the sections, a box takes a **magnet link** and **Open .torrent file…** a file. A torrent added by hand (here or on the Torrents tab) goes into the library folder and belongs to no series: nothing removes it as stalled and it marks no episode. Low disk space refuses it, with the reason.

### Settings
![Settings](ui/settings.png)

One scrolling page of groups, each row a label with a one-line hint and its control:

- **AniList:** the account, and **Log out**, or the login: how to make an AniList client of your own, the redirect URL to copy, the box for its ID and **Log in with AniList** (**Cancel** while it waits for the browser). Logging out stays in the app and keeps the local copy of the list.
- **Library:** the library folder (**Change…**), more folders (scanned, never written to).
- **Player:** mpv or MPC-HC/BE (the found path shown), extra arguments.
- **Releases:** sources (nyaa.si, SubsPlease), new episodes (Ask me / Download automatically), resolution, preferred groups.
- **Downloads:** download and upload limit, active downloads, what happens when a download finishes (keep seeding to the ratio or time limit / stop / remove the torrent and keep the files), seed ratio, seed time, listening port, UPnP, and the note that connections are not encrypted and forwarding is UPnP only.
- **App:** keep running in the tray, notifications. Also the version, and when a newer one is out its notes and **Open the download page**; a switch turns the check off.

### First-run setup
![First run](ui/first-run.png)

A centred card with three steps, shown once before the first screen:

1. **Log in** with AniList (the same login as in Settings; opens the browser). **Next** stays disabled until login works; **Continue without an account** skips it.
2. **Library:** the folder (default `~/Videos/Anime`) and what the scan found in it. Going back and choosing another folder replaces the first one, unless files in it were placed by hand.
3. **Player:** the one found, or a choice. Ask mode is explained, and **Start** opens Up next.

## Keyboard

| Keys | Does |
|---|---|
| `Ctrl+1` … `Ctrl+6` | Up next, Anime list, Seasons, Search, Downloads, Settings (`Cmd` on macOS) |
| `Ctrl+K` | The finder (`Cmd+K` on macOS) |
| `Ctrl+F` | Search, with the box focused |
| `Enter` | Up next: play the first ready episode. Series page: play the next episode |
| `+` / `-` | Series page: progress up or down |
| `Esc` | Series page: back |

Keys typed into a text box never trigger a shortcut.

### Finder

`Ctrl+K` opens a box over the dimmed page, on every screen but the first-run setup. A few letters find a **series** (by any stored title: romaji, English, Japanese, synonyms), a **screen** or a **setting**, and it can **do** what a button does (below). It searches only what is stored, so it works offline; new series are found on Search.

- The letters have to appear in order, not next to each other: "aot" finds Attack on Titan. Several words may come in any order, and "s2", "2nd season" and "II" are the same.
- Results are grouped by kind, the kind of the best match first. A series found by another title says which one. With an empty box the six screens and the first three actions show.
- The arrow keys move, `Enter` opens, `Esc`, `Ctrl+K` or a click beside the box closes. The mouse works too.
- A series keeps **Back**; a screen or setting starts over, as a click in the sidebar does. The settings page scrolls to the row, which stays marked until the page is left.
- **Actions, everywhere:** Check now (AniList, library and new releases), Pause or Resume downloads, Rescan library. The message bar says when a check or a rescan starts and how it ended.
- **Actions, on this page:** on Up next, play the first ready episode; on a series page, play the next episode, mark the next aired one watched, open the folder, and move the series to another list ("follow" finds Watching). They do exactly what the page's own buttons do, and the page stays.
- Of equally good matches a place comes before an action, and pausing the downloads before the list Paused, so `Enter` does not do something by surprise. If the page changed while the finder was open and the action no longer fits, nothing is done and the message bar says so.
