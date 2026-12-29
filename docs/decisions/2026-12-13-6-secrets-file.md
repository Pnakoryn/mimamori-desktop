# Secrets: one user-only file

Issue #6, owner's decision, 2026-12-13.

## Context
The secrets are the list services' login tokens (AniList now, MAL and Kitsu next). They can edit the user's list and nothing more, and the user can revoke them on each site. The owner asked for safe and simple. The OS keychain needs a keyring service on Linux that many desktops (Hyprland, for one) do not run, and an unlocked keychain is readable by the user's other programs anyway.

## Decision
- Secrets live in one file in the app's config folder (Linux `$XDG_CONFIG_HOME/mimamori-desktop/`, Windows `%APPDATA%`, macOS `~/Library/Application Support/`), readable only by the user (mode 0600 on Linux and macOS; the per-user folder's default ACL on Windows).
- Not in the database, never in logs, error messages or the UI. Logout deletes the token.

## Consequences
- One code path on every OS. The app checks the file's permissions at start and tightens them if they are wider.
- A backup of the config folder includes the tokens; the docs say so.
