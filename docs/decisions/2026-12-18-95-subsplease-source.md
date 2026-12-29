# SubsPlease source: an airing feed without search, another source's row wins, a 6 h schedule cache

Issue #95 (port step 8), `mimamori_service::source::subsplease`.

## Decision
- **An airing source, no search.** The group's RSS feed (newest 50 releases at one resolution, 1080p by default) is the fastest way to see an airing episode. A query with text is refused before any store call or request; manual search uses nyaa.si only. Capabilities: `latest_feed` and `info_hash`.
- **Another source's stored row wins.** `persist` keeps a release nyaa already stored (its seeders, trusted flag, uploader page) and returns that row in place of SubsPlease's; only unknown or SubsPlease-owned releases are upserted.
- **The schedule is cached 6 hours** under one fixed key whatever the feed TTL; it changes once a season. It is JSON read with `encoding/json`'s rules on top of `serde_json` (case-insensitive field names, a lone surrogate escape or invalid UTF-8 is U+FFFD); no new dependency.
- The XML, URL and fetch code, options model, clock, cancel and limiter rules are nyaa's ([decision](2026-12-18-95-nyaa-source.md)).
