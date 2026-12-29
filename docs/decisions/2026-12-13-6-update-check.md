# App updates: check and link

Issue #6, owner's decision, 2026-12-13.

## Context
Self-installing updates differ per OS and per package format (AppImage or Flatpak, MSI, DMG) and need signing; packaging is decided in #7.

## Decision
- The first release checks for a newer version (at start, then daily while running) and shows a notice with the release notes and a link to the download.
- Self-installing updates come later, once packaging is settled.

## Consequences
- One small HTTP check against the release feed; it can be turned off in settings.
