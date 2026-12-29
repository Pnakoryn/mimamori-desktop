# Desktop login: implicit grant, loopback redirect, paste fallback

Issue #68, owner's and agent's decisions, 2026-12-17. Code: `mimamori_service::login`, `mimamori_service::secrets`.

## Context
The app needs an AniList token to edit the user's list. A desktop app cannot keep a client secret, AniList tokens last a year and cannot be refreshed, and AniList only redirects to the exact URL a client registered. The owner chose the browser with an automatic return, and pasting the address-bar URL as the fallback.

## Decision
- **Implicit grant** (`response_type=token`): no client secret, no code exchange. Go's `oauth` package, its code flow and its pin redirect are not ported.
- **Loopback redirect `http://127.0.0.1:47920/anilist`**: the port is fixed because AniList needs the exact registered URL. The token comes back in the URL fragment, which the browser never sends, so the page served there posts `location.hash` back to the app. The listener is std `TcpListener`, one connection at a time, with read timeouts and size limits; no HTTP server crate and no tokio `net`.
- **The authorize URL does not name the redirect URL** (found with the first real login, #218): AniList takes it from the client's settings, and answers `unsupported_grant_type` when an implicit grant sends `redirect_uri`.
- **`state`**: 32 random bytes as lower-case hex, fresh per login, checked case-sensitively on both paths. It stops login CSRF (another site sending the browser to the loopback page with the attacker's token). A refusal (`error=`) is accepted without it, because it grants nothing.
- **`Host` must equal `127.0.0.1:<port>`**, else 400: a page on a rebound DNS name cannot talk to the listener.
- **Paste fallback**: when the port is taken or the script does not run, the browser's address bar still holds the token; the user pastes it and the same parser (fragment, else query, else the whole text) checks it.
- **Secrets file is JSON** (`secrets.json`, an object of strings), as `serde_json` is already a dependency, so no `toml` crate (this replaces the TOML first planned in `2026-12-13-6-secrets-file.md`). It is mode 0600, written through a 0600 temporary file and a rename, tightened to 0600 when read wider, and a broken file is an error, never overwritten.
- **Token record in `settings`** under `anilist.token` (Go's `SettingToken`): `saved_at`, `expires_at` (the JWT `exp`), `user_id`, `user_name`, in Unix seconds. The token itself never goes in the database. The UI warns 14 days before `expires_at`, and after it.

## Consequences
- Each user registers a client with the redirect URL above and enters its ID (`2026-12-29-218-own-client-id.md`).
- A second app instance, or another program on port 47920, sends the user to the paste fallback.
