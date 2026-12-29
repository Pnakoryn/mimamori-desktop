# Launching an episode and tracking it in the user's player (research #2)

Checked 2026-12-13. mpv 0.42.0 is installed on the Linux test machine and was driven by a Rust
prototype. MPC-HC, MPC-BE, VLC and IINA are **not installed** there: everything about them below
comes from their source code or docs and is marked as such.

The app ships no player. It starts the user's own player with the episode, opens a control
channel to it, and decides from the channel's events when the episode counts as watched. Reading
window titles the way Taiga does is not the main path; see "Window-title fallback" at the end.

## Recommendations

1. **Three adapters cover the players that matter**:
   - **mpv JSON IPC**: mpv on every OS, and IINA on macOS (it is built on mpv).
   - **MPC web interface**: MPC-HC (the clsid2 fork) and MPC-BE on Windows. Both use the same
     `variables.html` page.
   - **VLC HTTP**: VLC on every OS.
2. **First set per OS** (build in this order):
   - Linux: mpv. VLC next.
   - Windows: mpv and MPC-HC/MPC-BE. VLC next.
   - macOS: IINA and mpv (same adapter). VLC next.
3. **Watched rule.** An episode counts as watched when **playback reached 85 % of the duration**
   and **at least 50 % of the duration was actually played**. Played time is the union of the
   ranges that were played, summed across sessions. Details are in "Watched rule".
4. **The app passes the control options at launch**, so the user sets nothing up:
   - mpv: `--input-ipc-server`
   - IINA: `--mpv-input-ipc-server`
   - MPC-HC/MPC-BE: `/webport <port>`
   - VLC: `--extraintf http` with a password the app generates for each launch

   None of the three needs a setting changed beforehand. Only the MPC-BE start behaviour is
   unconfirmed (see its section).
5. **No window-title fallback in v1.** If a fallback is ever wanted, use MPRIS on Linux rather
   than window titles.

## Player-adapter interface

The prototype implements this trait in synchronous form (`std::sync::mpsc`). The app will use the
same shape with tokio channels.

```rust
pub enum EndReason { Eof, Stopped, Quit, Error(String) }

pub enum PlayerEvent {
    /// A file started. `entry` is the player's playlist-entry id, if it has one.
    FileStarted { path: PathBuf, entry: Option<i64> },
    Duration(f64),            // seconds
    Position(f64),            // seconds of media time; adapters send at most ~1 per second
    Paused(bool),
    Seek,                     // a jump is coming; the next Position is not continuous playback
    PlaylistPos { pos: i64, count: i64 },
    FileEnded { entry: Option<i64>, reason: EndReason }, // exactly once per file
    Exited { code: Option<i32> },  // process gone or channel closed; always the last event
}

pub struct LaunchRequest {
    pub files: Vec<PathBuf>,      // canonical absolute paths, in play order
    pub start: Option<f64>,       // resume point for the first file
    pub extra_args: Vec<String>,  // the user's own player arguments, from settings
}

pub trait PlayerAdapter {
    fn launch(req: &LaunchRequest) -> io::Result<Self> where Self: Sized;
    fn events(&mut self) -> Receiver<PlayerEvent>;  // ends after Exited
    fn close(&mut self) -> io::Result<()>;          // ask the player to quit
}
```

**Push and poll adapters.** mpv pushes events. The MPC and VLC adapters poll their status page
about once a second and turn the differences into the same events:

- The path changes: the adapter emits `FileEnded` then `FileStarted`.
- The position jumps by more than the poll interval times the playback rate: `Seek`.
- The process exits: `Exited`.

**The tracker** (`tracker.rs` in the prototype) uses only `PlayerEvent`, so the watched rule
does not depend on the player. It keeps, for each file:
- the merged played ranges
- the furthest position played
- the number of seeks
- how the file ended
- whether it was watched

It reports "watched" once, at the moment the rule is met. A player crash after that point does
not lose the update.

## Watched rule

**The rule:** `max_played >= 0.85 × duration` **and** `union(played ranges) >= 0.50 × duration`.
Played ranges are persisted for each file. Duration comes from the player.

**Why 85 %.** A 23:40 TV episode has an ED plus preview of about 2 minutes (about 8 %). 85 % is
20:07: it allows for OP skippers and for people who quit when the ED starts. The two possible
errors are not equally costly:
- Marking an episode watched with a few minutes of story left is cheap: the app can show an
  "undo" notification.
- Missing an update forces the user to update by hand, which is what the app exists to avoid.

For comparison, Trakt scrobbles at 80 % and Jellyfin's default maximum resume percentage is 90 %.
Both numbers are from memory and were not checked here. The fraction should be a setting.

**Why a play-coverage minimum.** Without it, seeking to the end counts as watched. The prototype
showed this: the `skip` scenario seeks to 57 s of 60 s and plays to EOF. It reaches EOF with
4 s of coverage and is correctly not marked.

How each user action counts:

| Action | Rule |
|---|---|
| **Forward seek** | The skipped range is not counted. A jump of 5 s or less counts as played, to tolerate the throttling. |
| **Rewind** | Ranges are a union, so watching a part again is not double-counted and costs nothing. |
| **Pause** | Played ranges stop growing while paused. Pausing never counts against the episode. |
| **Playback speed** | Coverage is in media time, so 1.5× or 2× viewing counts in full (verified at 8×). |
| **Early quit** | Not watched. The app stores the resume position and played ranges. The next launch passes `start=<pos>`, and the stored ranges count towards the 50 % (verified in the `resume` scenario). |
| **Quit inside the end zone** (for example at the ED) | Watched (verified in the `ed-quit` scenario). |
| **Crash or kill** | Same as an early quit. Progress up to the last position event is kept (verified with `kill -9`). |
| **Unknown duration** (stream, broken file) | No verdict. The user marks the episode by hand. |

**Multi-episode playlists.**
- "Play" launches only the chosen episode. "Play from here" queues the following downloaded
  episodes of the same series.
- Each file is judged on its own, keyed by the canonical path the app passed in.
- A file the user adds inside the player goes through the app's filename recognizer. If it maps to
  a library episode it is tracked; otherwise it is ignored.
- Episodes are marked in order. If episode 3 crosses the threshold while episode 2 did not, the
  app updates the list to 3 and does not ask about 2. This matches AniList's progress number.

**When to update.**
- The default is to update the list as soon as the rule is met, with an "undo" toast.
- An "ask first" setting (Taiga has one) holds the update until the player exits and then
  confirms it.

## Findings per player

### mpv 0.42 (verified on Linux)

**Prototype.** The prototype is in the session scratchpad and not committed: `adapter.rs`,
`mpv.rs`, `tracker.rs` and a scenario driver, 580 lines of std Rust plus `serde_json`. The test
media were two 60 s `testsrc` + sine mkv files made with ffmpeg. mpv ran with
`--config=no --vo=null --ao=null`, at `--speed=8` in most scenarios.

| Scenario | Events seen | Verdict |
|---|---|---|
| `full`: 2-file playlist; ep 1 plays to EOF; ep 2 seeks +15 s, rewinds, pauses 1 s, quits at 27 s | ep 1 `end-file reason=eof`, then `start-file` entry 2, `seek` ×2, `pause` true/false, `end-file reason=quit`, socket EOF | ep 1 watched at about 52 s (85 % of 60 s); ep 2 not (27 s covered) |
| `skip`: seek from 1 s to 57 s | `seek`, `end-file eof` | not watched (4 s covered) |
| `ed-quit`: quit at 54 s (90 %) | `end-file quit` | watched |
| `keep-open`: `--keep-open=yes` | **no** `end-file` at the end; `eof-reached=true` and `pause=true` instead; `end-file quit` comes only on quit | watched; the adapter maps `eof-reached` to `FileEnded(Eof)` |
| `next`: `playlist-next` at 30 s | `end-file reason=stop` | not watched (30 s covered) |
| `kill`: `kill -9` at 40 s | socket EOF about 5 ms later, exit code `None` | not watched, progress kept |
| `resume`: earlier session played 0-45 s, relaunched with `start=45` | `seek` at start, `end-file eof` | watched (45 + 15 s covered) |

What the prototype showed:
- **Launch idle, then load the files over IPC.** Files passed on the command line start before the
  client connects (40-220 ms here), so the first `start-file` event, which carries the entry id,
  was missed in 3 of 7 runs. The fix that was verified:
  1. Start with `--idle=once` and no files.
  2. Connect, then send `observe_property` for each property.
  3. Send `loadfile <path> append-play -1 <options>` for each file. The reply returns the
     `playlist_entry_id`. The resume point goes per file as `start=<s>` in the options argument,
     not as a global `--start`, which would apply to every file in the playlist.

  `--idle=once` still quits after the last file. If connecting fails, the app must kill the idle
  process itself.
- **Socket path limit.** A Unix socket path must be shorter than about 108 bytes. A deep temp
  directory failed with `path must be shorter than SUN_LEN`. Use
  `$XDG_RUNTIME_DIR/mimamori/mpv-<n>.sock` on Linux, and a short path under `$TMPDIR` on macOS.
- **Paths come back as given.** The `path` property returns the string that was passed in,
  including relative paths. Canonicalize before passing, and key by that path. A relative path
  broke the resume lookup in one run.
- **`time-pos` changes every frame.** That was 244 notifications in 10 s at 24 fps, and about
  175 per second at 8× (2,089 in the first `full` run). The adapter drops changes smaller than 1 s.
- **Seeks.** Order on the wire:
  1. `{"event":"seek"}`
  2. `time-pos` = the seek target
  3. `seeking=true`, then `playback-restart`, then `seeking=false`
  4. `time-pos` = the **actual** position

  A relative seek is a keyframe seek by default: `seek -15` from 24 s landed at 0.04 s, because
  the test file has keyframes every 10.4 s. An absolute seek was exact. Use only the positions
  after `playback-restart`. The tracker does this in effect, because it ignores negative and
  large jumps.
- **EOF is reported twice** when `keep-open` is off: `eof-reached=true` arrives about 2 ms before
  `end-file reason=eof`. The adapter reports each entry's end once.
- **`end-file` reasons:** `eof`, `stop` (playlist-next/prev, or a new loadfile), `quit`, `error`
  (with `file_error`) and `redirect`. The adapter maps `stop` and `redirect` to `Stopped`.
- **The user's config matters.** The user's `mpv.conf` loads normally, so `keep-open`,
  `save-position-on-quit` and scripts can be present. The adapter handles `keep-open`. How a
  watch-later resume interacts with an explicit `start=` was **not tested**.
- **Real window, verified 2026-12-13 on the Hyprland desktop** (outside the agent sandbox, where
  windowed playback stalls; the scenario runs above used `--vo=null --ao=null`): `--idle=once`,
  connect, `loadfile ... start=50` gave `start-file`, `file-loaded`, `time-pos` 50-59 s and
  `end-file reason=eof`. Closing the window mid-file (expected `end-file reason=quit`, like `q`)
  was not tried.

Windows (from the mpv IPC docs, not tested):
- Use `--input-ipc-server=\\.\pipe\mimamori-<n>`, with the same JSON lines.
- The docs say a client that reads and writes at the same time needs overlapped I/O. With
  `std::fs::File` on a synchronous handle, a blocking read stalls writes. Use
  `tokio::net::windows::named_pipe::ClientOptions`, which is overlapped.
- `mpv.net` is a libmpv front end and likely accepts the same option. Not checked.

### IINA (macOS; from docs and issue threads, not tested)

- **Launch:** `iina-cli --keep-running --no-stdin --mpv-input-ipc-server=<sock> <files>`.
  `--mpv-<opt>` passes any mpv option except the `--no-*` forms; write those as `--mpv-<opt>=no`.
  After that the same mpv adapter applies.
- **Caveats** reported by a project that drives IINA this way (buildxlabs/autumn PR #159):
  - `iina-cli` returns before the socket exists, so retry the connection for up to about 15 s.
  - Closing the IINA window can leave IINA running, so treat the socket closing or the last
    `end-file` as the end of the session, not the process exit.
- **Alternative:** the user adds `input-ipc-server` under Settings > Advanced > Additional mpv
  options. This is not needed if the launch flag works.
- **Native macOS mpv builds** behave like Linux.

### MPC-HC (clsid2) and MPC-BE (Windows; from source, not tested)

- **Enabling the web interface:**
  - By hand: Options > Player > Web Interface > "Listen on port". The default port is 13579.
  - From the app: the launch flag `/webport <port>`. In MPC-HC `CMainFrame::OnCreate`, a positive
    command-line port calls `StartWebServer(port)` **even when the web server is off in the
    settings**.
  - MPC-BE parses `/webport` in `AppSettings.cpp` too. Its start logic was not read, but it is
    probably the same because MPC-BE is a fork of MPC-HC.
  - Also pass `/new`. Otherwise a running instance with "one instance" set takes the file, and
    the port flag goes with it. Then pass `/play` and the file.
- **Variables page:** `GET /variables.html` returns HTML with one element per variable:
  - `file`, `filepath`, `filedir`
  - `state` (DirectShow numbers) and `statestring` (stopped/paused/playing)
  - `position` and `duration` in **ms**, plus `positionstring` and `durationstring`
  - `playbackrate`, `volumelevel`, `muted`, `version`

  `GET /status.html` returns one line,
  `OnStatus("title", "state", pos_ms, "pos", dur_ms, "dur", muted, vol, "path")`.
  The adapter polls `variables.html` every second.
- **Commands:** `/command.html?wm_command=<id>`, for example 887 play, 888 pause and 890 stop.
- **EOF and file changes** are inferred: the path changes, or the state is stopped with the
  position at or near the duration.
- **Seen with MPC-HC 2.8.6 on Windows (2026-12-29):** `/webport` works with the web server off in
  the settings. The page gives the long form of a short path (`RUNNER~1`). At the end of a file
  MPC-HC pauses and stays open, so the end shows only when its window closes. A first start asks
  about update checks and plays nothing until that is answered.
- **Security:** there is **no authentication**. The only control is the "localhost only" setting
  (`WebServer.cpp`, `OnAccept`). The page also has a file browser. The app checks that
  `http://<LAN-IP>:<port>/variables.html` is **not** reachable, and warns the user if it is.
  This fits the LAN threat model, but the warning must be there.
- **A push alternative** exists: MPC-HC's `/slave <hwnd>` WM_COPYDATA API. It is Windows-only
  message plumbing and not worth it while polling works.

### VLC (all OSes; from the VLC wiki and the Lua source, not tested)

- **Launch:** `vlc --extraintf http --http-host 127.0.0.1 --http-port <free port>
  --http-password <random> --no-one-instance <files>`. All of these are launch flags; the user
  sets nothing.
- **A password is required since VLC 2.1.** With no password, `http.lua` logs
  "Password unset, insecure web interface disabled" and answers 403. The client uses HTTP Basic
  auth with an **empty user name**.
- **Status:** `GET /requests/status.json` returns:
  - `time` in seconds and `length` in whole seconds
  - `position`, a fraction from 0 to 1
  - `state`: playing, paused or stopped
  - `currentplid`
  - `information.category.meta.filename`

  Commands go through the same URL, for example `?command=pl_pause`, `seek&val=…` and
  `pl_stop`. `/requests/playlist.json` returns the playlist tree.
- **EOF and file changes** are inferred from `currentplid` changing, or from the state becoming
  stopped with `time` near `length`. `length` is whole seconds, which is enough for an 85 %
  threshold.

## Free ports and sockets

- **Port** (MPC, VLC): bind `127.0.0.1:0`, read the port, close the socket and pass the port. A
  short race is possible; if the player's server is not up within about 5 s, retry once with a
  new port.
- **Socket** (mpv, IINA): one per launch, under the runtime directory, deleted after `Exited`.

## Window-title fallback (players the app did not launch)

**Recommendation: do not build it for v1.** Reasons:
- **Wayland** gives no portable way to read other apps' window titles. Hyprland and Sway have
  compositor IPC and some compositors implement foreign-toplevel, but GNOME has neither. So the
  feature would work on Windows and X11 and only partly on Linux, the first OS.
- **A title carries no position.** Taiga has to fall back to "the title stayed for N minutes",
  which is exactly the unreliability this design removes.
- **Users start episodes from the app.** The library view is where episodes come from, so
  launching through the app is the normal path.

If players the app did not launch must be covered later, **MPRIS on Linux** is the better route:
- VLC exposes it natively; mpv needs the `mpv-mpris` plugin.
- It reports the URL, position and length over D-Bus.

On Windows the equivalent is the System Media Transport Controls session API, but MPC-HC and VLC
support it unevenly (from memory, not checked). Treat both as a follow-up issue, not v1.
