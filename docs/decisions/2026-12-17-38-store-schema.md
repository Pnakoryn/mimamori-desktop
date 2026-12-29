# Store: schema v1 from mimamori, app state in the settings table

Issue #38. Amends `2026-12-13-7-storage.md` on where settings live.

## Context
Port step 5 needs a schema, and mimamori v0.1.0 has one that the ported logic was written against: `internal/store/migrations/0001_init.sql`, 40 tables. The ported rules, wanted and ledger code reads app state from mimamori's `settings(key, value_json)` table: the rule ranking (with per-series media preferences keyed by series id), the global gate patch (JSON, where `null` resets a field), the grace period, the quality preset and the "rules seeded" marker.

## Decision
- **Schema v1 is mimamori's schema minus 13 tables**, in `crates/service/migrations/0001_init.sql`. The kept 27 tables have the same names, columns, constraints and indexes, so the Go oracle's rows load into a Rust store unchanged.
  - Dropped as server-only: `auth_admin`, `auth_sessions`, `auth_tokens`, `audit_log`, and `secrets` (the desktop uses the OS keyring, `2026-12-13-6-secrets-file.md`).
  - Left to the port step that uses them, each as a new migration: `id_conflicts`, `external_id_rejections`, `series_list_entries`, `embedded_torrents`, `embedded_kept`, `anilist_media`, `watch_prompt_dismissed`.
- **Migrations** are applied at open, one transaction each, and recorded in `schema_migrations(version, name, applied_at)`, as in mimamori.
- **App state stays in the database.** The five keys above live in `settings` as JSON values. `settings.toml` keeps the plain options a person may read or edit; step 10 decides which those are.
- **`rusqlite` =0.43.0** with `bundled`. 0.44.0 is under 14 days old. `cc`, `find-msvc-tools` and `hashlink` are held at 1.12.0, 0.1.16 and 0.12.2 for the same reason.

## Rejected
- **Everything in `settings.toml`:** the ranking and the gate patch refer to series rows and need JSON `null`, which TOML lacks, and they are written by the app on every edit, not by a person.
- **A schema redesigned from scratch:** it would cost the Go oracle, the cheapest proof that the store-backed logic matches mimamori. The old shape can change later, in a migration, with the oracle tests in place.

## Consequences
- A later step that needs a dropped table adds it in a new numbered migration, copied from mimamori's schema.
- The storage decision's line "settings live in `settings.toml`" now covers plain options only.
