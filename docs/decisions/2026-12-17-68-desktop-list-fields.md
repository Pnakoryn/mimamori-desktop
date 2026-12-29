# The desktop's list fields and the blocking `AniListService`

Issue #68 (packet mimamori-desktop-xi9.13).

## Context
The offline edit queue (owner decision, #68: the newer change wins by AniList's `updatedAt`) needs to read and write the whole list entry: score, rewatches, start and finish dates, notes and `updatedAt`. The client ported from Go (`crates/service/src/anilist.rs`) reads and writes only status and progress (and, on save, score and dates). List sync (`listsync`) is synchronous; the client is async.

## Decision
- **Desktop queries sit next to Go's, never in place of them.** `FULL_LIST_QUERY` and `FULL_SAVE_QUERY` with `Client::list_full` and `Client::save_full` are new; `LIST_QUERY`, `SAVE_QUERY`, `list` and `save_entry` are unchanged, because `testdata/go-oracle/anilist_http.json` pins Go's request text byte for byte.
- **Only the set fields are sent** (`FullUpdate`, `listsync::Edit`). Unlike Go's `save_entry`, a score of 0 and empty notes are sent: they clear the field.
- **Dates are fuzzy strings** (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`), as `listsync::Entry` and `series_list_entries` store them. They can be set but not cleared yet: AniList clears a date only when sent all nulls, which the string form cannot say. A date is checked before any request (4-digit year, month 1-12, a real calendar day).
- **`AniListService` blocks on its own current-thread tokio runtime**, so `listsync` stays synchronous like the rest of the store code. Its methods must run on a plain thread (the UI's worker), never inside an async runtime, where `block_on` panics.
- **A not-found error crosses into list sync as `listsync::NotFound`** with the client's text; any other error keeps the client's error and text.

## Not chosen
- **Extending Go's queries or `mimamori_core::anilist::Entry`:** it would break the oracle and the port's byte-for-byte match.
- **An async `ListService`:** list sync and the store are synchronous; one adapter is less code than making them async.
