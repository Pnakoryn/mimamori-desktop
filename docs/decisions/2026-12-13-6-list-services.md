# List services: AniList first, MyAnimeList and Kitsu next

Issue #6, owner's decision, 2026-12-13.

The first point (an account is required) is replaced by `2026-12-23-199-no-account.md`.

## Context
Taiga users expect MyAnimeList and Kitsu. mimamori syncs AniList fully; its MAL and Kitsu adapters are frozen. Each service has its own login, fields and ID mapping.

## Decision
- The first release requires an AniList account and syncs AniList only.
- MyAnimeList and Kitsu are definitely coming, as options, in the release right after the first.
- The list layer is built from the start so a service plugs in: one interface for login, read, write and field mapping; the local list copy and the offline queue do not depend on the service.

## Consequences
- AniList is not hard-wired outside its adapter; a test with a fake second service keeps that true.
- ID mapping (AniList, MAL, Kitsu ids) is ported in the first release, since recognition and relations need it anyway.
