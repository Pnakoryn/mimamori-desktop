# Store: drop the Go app's schema leftovers from v1

Issue #49. Amends `2026-12-17-38-store-schema.md`, and the rule in `2026-12-13-7-storage.md` that a merged migration is never edited: before the first release, `0001_init.sql` is.

## Context
Schema v1 copies mimamori's tables column for column, so the Go oracle's rows load unchanged. An audit against the Go app's migration history and decision records found parts that exist only because that app grew over 40+ migrations: one fact kept in two places, a table that a later one made redundant, types from different eras. The desktop app has no users yet and needs none of them.

## Decision
- **Until the first release, `0001_init.sql` is edited in place.** No database exists that would need a migration, so a fold changes v1 directly. From the first release on, the "never edit a released migration" rule applies. Tables that later steps add also go into `0001_init.sql` until then.
- **Each leftover is folded in the port step that ports its code**, because the fold reshapes that code and its oracle comparison. Every step's plan reads this list:
  - **Step 6 (library):**
    - The series folder is kept twice: `series.folder_path`/`folder_locked` (absolute path, the user's lock) and `library_folders` (relative path, `method = 'manual'` for a locked one). Keep only `library_folders`, with a marker for the series' own folder.
    - Code branches on the text of `local_files.reason` (hardlink, special, extras folder). Add an explicit kind column and keep `reason` as display text.
  - **Replacement and upgrade dispatch:** an `episode_replacements` row is an upgrade that has no release yet. Fold it into `upgrades` as a `requested` state; the blocked release it came from stays in `blocked_releases`. `store::list_replacements` (step 5) then reads `upgrades`.
  - **Approvals:** `approvals` copies the release's title, link, view URL, source, group, size, seeders and batch flag, although `releases` rows are never deleted. Keep the pick's own fields (episodes, range, reasons, upgrade, status, times) and read the release by infohash.
  - **List sync:** new series get the app's own id instead of reusing the AniList id; the AniList id lives in `external_ids` only. Tests and oracles may keep using AniList ids as series ids. *Replaced by `2026-12-17-68-list-schema.md`: series ids stay mimamori's.*
- **Done now**, as type fixes with no code behind them yet:
  - `file_overrides.created_at` is INTEGER Unix seconds, like every other timestamp. Go wrote RFC 3339 text.
  - `local_files.ep_from`/`ep_to` are REAL. Go reads them as `float64` and `.5` episodes keep their fraction. The Rust `core::library::LocalFile` already holds `f64`.
  - The `series.id` comment says it is the app's own id. *Changed back by `2026-12-17-68-list-schema.md`.*

## Rejected
- **Fold everything now:** the folder, reason, replacement and approval folds reshape workflows that are not ported yet. Designing them ahead of their code is guesswork, and folding them in their step costs the same while v1 is still editable.
- **Per-series media preferences out of the `rules.ranking` setting into a table:** they mainly complicate merging two series. Step 7 ports merging and decides it there, since the ranking type and its oracles in `core::rules` would change with it.
- **NULL instead of `0` for "global"** in `group_priority.scope_series_id` and `ignore_patterns.series_id`: SQLite treats NULLs in a unique key as distinct, so duplicate global rows would be allowed. `0` stays.
- **Keep the schema identical to mimamori** for importing a server database: an importer can translate rows. No user has asked for one.
