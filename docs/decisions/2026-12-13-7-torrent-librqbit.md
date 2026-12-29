# Torrent engine: librqbit behind a trait

Issue #7, from research #3 (`docs/research/torrent-engine.md`).

## Context
The app needs a built-in torrent client on three OSes. librqbit is pure Rust and a normal Cargo dependency. Tested here: magnet and .torrent, DHT/PEX, UPnP, a folder per torrent, rate limits changed at runtime, pause/resume and fast resume. libtorrent is the stronger engine but has no mature Rust binding.

## Decision
- librqbit 9.1.0, `default-features = false` with `rust-tls` (no OpenSSL, no web UI, no HTTP API).
- The service crate talks to it only through a `TorrentEngine` trait (add, pause, resume, remove, stats, set limits), so the engine can be swapped and tests use a fake.
- The app builds what the engine lacks:
  - **Seed ratio and seed time:** the uploaded totals and the time spent seeding are stored in the app's database, because librqbit does not persist them across restarts.
  - **On finish:** keep seeding, stop, or remove the torrent (the files stay), per the user's setting.
  - **Per-torrent speed limits:** set when the torrent is added; changing one later re-adds the torrent.
- Settings say plainly that connections are unencrypted (no MSE/PE) and that port forwarding is UPnP only (no NAT-PMP).

## Rejected
- **libtorrent through a binding**: a C++/Boost build on three OSes and an unproven binding.
- **An external client** (qBittorrent and others): not planned (`docs/DESIGN.md`).

## Consequences
- Downloads go straight into the series folder in the library, so there is no "move on finish" step.
- The upstream is one maintainer: the version stays pinned, and upgrades are their own change.
