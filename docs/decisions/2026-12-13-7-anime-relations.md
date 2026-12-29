# anime-relations: bundled and refreshed

Issue #7.

## Context
Recognition needs erengy/anime-relations to map continuous episode numbers across seasons. The file is CC0-1.0 (checked on its GitHub repository, 2026-12-13). mimamori embeds a copy and refreshes it from GitHub.

## Decision
- The binary embeds a copy (`include_str!`), so recognition works offline and on first start.
- The service downloads the current file from `raw.githubusercontent.com/erengy/anime-relations` at start and then daily, keeps it in the data folder, and uses it when it parses. A failed download or a file that does not parse keeps the last good copy.

## Consequences
- The embedded copy is refreshed in the release checklist.
