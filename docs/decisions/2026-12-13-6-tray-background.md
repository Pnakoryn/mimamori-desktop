# Background running: tray until Quit

Issue #6, owner's decision, 2026-12-13.

## Context
Feeds, downloads and seeding need the app running. A desktop app that stops when its window closes misses releases and stops seeding.

## Decision
- Closing the window keeps the app running in the system tray: feeds are checked, downloads and seeding go on, notifications still show.
- **Quit** (tray menu or app menu) stops everything. Nothing runs until the user starts the app again.
- Starting with the OS comes later.

## Consequences
- A tray icon on Linux (StatusNotifierItem), Windows and macOS in the first release; how is decided in the architecture (#7).
- The first close tells the user once that the app is still running in the tray.
