# CI and cross-platform checks

Issue #7, owner's call, 2026-12-13: Windows and macOS are not a priority yet. The code must stay cross-platform, and the owner tests on a Mac and a Windows PC once the app does more.

## Context
The Gitea runner is Linux only. Checked on this machine, 2026-12-13, with a skeleton that has the app's dependencies (Iced 0.14, librqbit 9.1.0 with rustls, rusqlite bundled, reqwest with rustls, notify-rust, rfd, interprocess, ksni/tray-icon):
- Linux: builds.
- `x86_64-pc-windows-gnu` with `cargo zigbuild` (zig 0.15.2): builds and links a working PE32+ `.exe`. Plain `cargo check` fails, because the C parts of `ring` and `aws-lc-sys` need a C compiler for the target.
- `aarch64-apple-darwin` with `cargo zigbuild`: everything compiles except `mac-notification-sys`, whose Objective-C needs Apple's SDK. The SDK is only licensed for Apple hardware.

## Decision
- **Gitea CI** on every PR: build, test, lint on Linux (as today), plus a **Windows cross-build** with `cargo zigbuild --target x86_64-pc-windows-gnu`. A dependency that breaks it fails the PR.
- The Windows `.exe` from `main` is kept as a CI artifact for the owner's test runs.
- **macOS** is built and run by hand on the owner's Mac when the owner tests. No CI for it until there is a release.
- **Packaging, first release:** Linux AppImage. Windows and macOS packaging (installer or zip, `.app` in a DMG) is decided when those builds are first run. All builds are unsigned for now; the install notes explain the first-start warnings (SmartScreen on Windows, Gatekeeper on macOS).
- **Release host:** the update check (`2026-12-13-6-update-check.md`) needs a public release feed. Where releases are published is decided before the first release.

## Rejected
- **A GitHub mirror with Windows and macOS runners now:** the code would go public before it is an app, for platforms that are not a priority yet.
- **cargo-xwin (MSVC target):** needs the MSVC CRT downloaded under Microsoft's licence. The gnu target is enough for a build check.

## Consequences
- The gnu `.exe` is a check and a test build, not necessarily the release build.
- Mac-only breakage shows up only on the owner's Mac runs.
