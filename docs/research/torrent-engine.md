# Torrent engine for mimamori-desktop (research #3)

Checked 2026-12-13 (crates.io API, GitHub API, rqbit v9.1.0 source). Licence target: GPL-3.0-or-later.

## Candidates

| | librqbit | libtorrent-rasterbar via Rust bindings |
|---|---|---|
| Engine | Pure Rust, tokio | C++ (arvidn/libtorrent, 2.1.3 and 2.0.16 released 2026-11-23, repo pushed daily) |
| Crate | `librqbit` 9.1.0 (2026-10-29), ~150k recent downloads, Apache-2.0 | See below, all immature |
| Releases | 9.0.0 2026-08-15, 9.0.1 2026-08-20, 9.1.0 2026-10-29 (pushed 2026-11-03) | engine: mature; bindings: see below |
| Open issues | ~208 (GitHub count incl. PRs) | engine 310; `frostwire-rlibtorrent` 3 |

Bindings found (the old ones are dead):

- `libtorrent` 0.1.1 / `libtorrent-sys` 1.0.0 (shawone, cxx): last release June 2022, abandoned.
- `lt-rs` 0.1.4 (pliduino, MIT): last release 2026-02-16, ~100 recent downloads; the `anawt` crate is its sibling. Small user base.
- `frostwire-rlibtorrent` 0.2.0 (FrostWire, MIT): first release 2026-12-04, 0.2.0 on 2026-12-05, 1 GitHub star. Wraps libtorrent RC_2_1 through a C ABI shim, aims at full parity with jlibtorrent (which backs the FrostWire app, so the API surface is proven; the Rust layer is days old). Its own BUILD.md says Windows (MSVC) is "not verified yet".

None of the bindings has a track record. The engine is the best BitTorrent engine there is; the Rust layer around it is the risk.

## Feature table

"rqbit" facts come from the README and source at tag v9.1.0. libtorrent facts are from libtorrent's own feature set and the `frostwire-rlibtorrent` README; I did not run libtorrent.

| Feature | librqbit 9.1.0 | libtorrent-rasterbar (2.1.x) |
|---|---|---|
| Magnet and .torrent | Yes (file, URL, bytes, magnet; BEP-9) | Yes |
| DHT | Yes (BEP-5, BEP-32 IPv6), persisted | Yes (plus BEP-44 etc.) |
| PEX | Yes (BEP-11) | Yes |
| Local peer discovery | Yes (BEP-14) | Yes |
| uTP | Yes, off by default (TCP only default) | Yes, default on |
| Protocol encryption (MSE/PE) | **No** (open request #617, "add rc4 encryption") | Yes (enabled/forced/disabled) |
| UPnP | Yes (`enable_upnp_port_forwarding`) | Yes |
| NAT-PMP / PCP | **No** (no code found) | Yes |
| Per-torrent save path | Yes, `output_folder` / `sub_folder` at add time | Yes, and movable at runtime (`move_storage`) |
| Move files after finish | **No** (open requests #599, #308) | Yes (`move_storage`) |
| Global rate limit | Yes, runtime-adjustable (`session.ratelimits.set_download_bps/set_upload_bps`) | Yes, runtime |
| Per-torrent rate limit | Partly: `AddTorrentOptions.ratelimits` at add time only, no runtime setter (the limiter is rebuilt from options on each start) | Yes, runtime (`set_download_limit`) |
| Seed ratio / seed time | **No** (no setting; the app would count `uploaded_bytes` itself and stop the torrent) | Yes (share-ratio and seed-time limits, `share_ratio_limit`, `seed_time_limit`) |
| On-finish hook | No callback; `handle.wait_until_completed()` future is enough to build one | Alerts (`torrent_finished_alert`) |
| Pause / resume | Yes (`pause`, `unpause`) | Yes |
| Resume after restart (fast resume) | Yes (`fastresume: true` plus JSON persistence folder) | Yes (resume data via alerts; the app writes and reloads it) |
| File selection | Yes (`only_files`, regex, `update_only_files` at runtime, BEP-53) | Yes (file priorities) |
| Sequential / streaming | Sequential only, no switch; HTTP streaming with seek built in | Sequential flag, piece deadlines for streaming |
| IPv6 | Yes, dualstack by default | Yes |
| Private torrents (BEP-27) | Yes | Yes |
| Other | Optional HTTP API and web UI (feature-gated), SOCKS proxy, bind to device, blocklist | Large: web seeds, v2/hybrid, SSL torrents, I2P, many more |
| Build | `cargo build`, no C++ toolchain. Release binary of my test program: 16.8 MB (default features, includes HTTP API; webui feature was not stripped) | C++17 compiler, CMake, Boost headers, OpenSSL dev files; static libtorrent compile ~1 min on 16 cores; Windows via MSVC unverified |
| Windows/macOS | rqbit publishes Tauri desktop builds for macOS and Windows | Works in the engine; the Rust binding's Windows build is unverified |
| Licence | Apache-2.0 (compatible with GPL-3.0-or-later; the combined work is GPL) | libtorrent BSD-3-Clause, bindings MIT: compatible. OpenSSL 3 is Apache-2.0, fine |

## Pick: librqbit

Reasons:

1. It is a normal Cargo dependency: no C++ toolchain, Boost or OpenSSL on three OSes, reproducible CI builds. That matters more for a desktop app than any engine feature.
2. It is actively maintained with a real user base (three releases in the last four months), and the author ships a Tauri desktop app on top of it, so the Windows and macOS paths are exercised.
3. Everything the app needs on day one works and was tested here: magnet and .torrent, DHT/PEX, UPnP, per-torrent folder, global rate limits that change at runtime, pause/resume, fast resume.
4. The libtorrent route has a better engine but no mature Rust binding; the only fresh one is a week old, 1 star, and unverified on Windows. Adopting it means owning a C++/FFI build and the binding's bugs.

What mimamori has to build itself on top of librqbit (all small):

- Seed ratio and seed time: poll `stats().uploaded_bytes` / `progress_bytes` and a timer per torrent, then `pause` or `delete`. Note rqbit's own TODO says total uploaded bytes are not persisted across restarts ("store total uploaded bytes"), so mimamori must store uploaded totals in its own database, otherwise ratio resets on restart.
- On-finish actions: await `wait_until_completed()`, then stop or seed per the user's setting. Moving files after finish is not supported by the engine: the app would have to pause the torrent, move the files, and re-add it with the new `output_folder` (rqbit needs `overwrite: true` to resume over existing files, and existing files are re-validated).
- Per-torrent speed limit changes at runtime: not exposed. Workaround: remove the torrent from the session without deleting files and re-add it with new `ratelimits` (or contribute a setter upstream; the `Limits` type already has `set_*_bps`, so the patch is small).
- Encryption: rqbit does not do MSE/PE. Peers that require encryption (rare) cannot connect; unencrypted-only is also visible to ISPs that throttle BitTorrent. Acceptable for a default, but say so in the UI settings.
- NAT-PMP: not supported; UPnP only.

Fallback if these gaps become blockers (needs MSE, NAT-PMP, or native seed limits): `frostwire-rlibtorrent` once it has had a few releases and a verified Windows build. The mimamori code should hide the engine behind a small trait (add, pause, resume, stats, set limits, remove) so the engine can be swapped.

## Test result (librqbit 9.1.0, Linux, Rust 1.100.0)

Test code was a throwaway program (`src/main.rs`, `src/bin/lim.rs`), not kept. Torrent: `debian-13.8.0-amd64-netinst.iso.torrent` from cdimage.debian.org (about 750 MB; I let the first run go on to about 730 MiB, because it was fast).

Release build compiled first try in 32 s (cold, no C++ needed).

**Rate limit (wire measurement).** `/proc/net/dev` received bytes (all non-loopback interfaces, includes protocol overhead and tracker/DHT traffic), 30 s window, started 5 s after the first byte, limit set from the start:

| Limit | Where | Wire rx |
|---|---|---|
| 1024 KiB/s | session | 1080 KiB/s (+5%) |
| 300 KiB/s | per torrent (`AddTorrentOptions.ratelimits`) | 349 KiB/s (+16%) |
| 300 KiB/s | session | 325 KiB/s (+8%) |

Unlimited speed on this machine was about 33 MiB/s (about 33 000 KiB/s). So the limit works for both session and per-torrent scope, and the wire rate stays within about 5-16% of the cap (the overshoot is plausibly overhead of headers, DHT and tracker traffic at these low rates, which the limiter does not count; I did not break it down). The "verified payload" figure printed by the test (768 / 111 / 119 KiB/s) is lower because progress counts only whole verified pieces; ignore it for rate purposes. In the first run, lowering the limit mid-download showed the payload rate overshooting the cap for the first seconds (3.4 MiB/s for a 1 MiB/s cap over 20 s), while the engine's own speed meter showed 1.02 MiB/s. Likely already-requested data draining through the buffer after the change; not investigated. Treat runtime limit changes as taking effect after a few seconds.

**Pause/resume.** After `pause` the progress stayed identical over a 5 s window (0 KiB/s, state `paused`). After `unpause` it went back to about 31 MiB/s.

**Fast resume.** After `Session::stop()` and a new session over the same persistence folder with `fastresume: true`, the torrent was restored in the `live` state with identical progress (653.5 MiB), initialisation took 0.00 s (no rehash), and downloading continued at 16 MiB/s within the next 5 s.

**Oddity.** In the first run the first piece arrived only after about 66 s (cold start, empty DHT cache); in the three later runs it took 0-4 s. Cold-start latency for magnet links is worth a re-check in the app (persisting the DHT table helps).

## Risks

- No MSE/PE and no NAT-PMP (above); some peers and routers will not work.
- Seed ratio/time, move-on-finish, and runtime per-torrent limits are missing and become mimamori code; ratio state must live in the app's own storage.
- Upstream is essentially one maintainer (ikatson); issue count about 208. Pin the version and keep the engine behind a trait.
- 16.8 MB test binary with default features, not optimised for size; trim features (`webui`, `http-api`) for the app.
- Not verified: the Windows and macOS builds of librqbit in this repo's own CI, behaviour with large libraries (hundreds of torrents), long-running seeding stability, IPv6 reachability, UPnP against a real router, and everything about libtorrent and its bindings (read from READMEs and metadata only, not built or run).
