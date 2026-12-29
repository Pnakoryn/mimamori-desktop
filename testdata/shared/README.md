# Shared test set

Copied from mimamori at the commit in `SOURCE` by `scripts/sync-mimamori.sh`. Do not edit these files here: change them in mimamori, then sync. See `docs/decisions/2026-12-13-7-shared-testdata.md`.

| Folder | What | Licence |
|---|---|---|
| `releases/` | 502 real nyaa release names with the expected parse and AniList label; conventions in its README | mimamori (GPL-3.0); the names are facts |
| `catalog/` | the fixed 1,000-entry AniList catalog, and a subset of manami's anime-offline-database | `offline-subset.jsonl`: ODbL 1.0 / DbCL 1.0, see its README |
| `recognition/` | title normalisation cases (`normalize.yaml`, `schema.json`) | mimamori (GPL-3.0) |
| `relations/anime-relations.txt` | erengy/anime-relations at that commit | CC0-1.0 |
| `library/layouts/` | eight library layout fixtures (empty files) with the inventory a scan must produce; see its README | mimamori (GPL-3.0) |
| `scenarios/` | mimamori's 59 end-to-end scenarios (`internal/e2e/testdata/scenarios`, YAML, schema in `reference/mimamori/internal/e2e/scenario.go`); which ones the desktop runs: `testdata/go-oracle/README.md`, "E2E scenarios" | mimamori (GPL-3.0) |
