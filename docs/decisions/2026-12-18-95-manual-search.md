# Manual search: planner-level search and judge, a service that caches the search

Issue #95 (port step 8), `mimamori_service::planner::manual` and `mimamori_service::manual`.

## Context
mimamori's `internal/planner/manual.go` searches the sources for one series, judges every result with the current pins and rules, and orders the hits; `internal/manual` builds the engines per call, keeps the search in `kv_cache` for an hour and filters the hits a grab preview uses. The desktop ports search, judge, selection and the cache now; grabbing and previews are later steps.

## Decision
- **Sync, on the store.** `Planner::{search, judge, select_hits}` take `&Connection` and borrow the caller's engines. `ManualService` takes `&mut Store`: it seeds the rules and reloads recognition. Go's search mutex is not ported; `&mut Store` serialises calls.
- **One source (desktop decision, #95):** manual search searches nyaa.si only, wired by the caller as `ManualService::source`. There is no fallback and no indexer: every query log has `fallback: false`.
- **Engines per call**, in Go's order: `Error::NoSource` before anything is written; `recognition::Engine` with `self.relations` (Go's service has none unless given) and `Editor::reload`; `rules::seed_from_config`; `rules::load`; `Planner::new`.
- **`rules::seed_from_config`:** Go seeds from its config, where an unset resolution list is nil and is written as `"resolutions":null`; `rules::seed` (the `store_rules` oracle) writes `[]` for an explicitly empty list. Both read back the same. The desktop's `Vec` cannot tell the two apart, so the service uses the config flavour.
- **The cache:** key `manual:search:<id>`, value `StoredSearch::to_json()`, expiring `now + 3600`, written after a successful search and before judging. A missing, expired or undecodable entry is `Error::NoSearch` (Go: a garbled entry is as good as none).
- **The cached JSON is Go's bytes:** Go's field names and order, `null` for an empty list (Go appends to nil slices), `Sources` `null` only for `None`, RFC 3339 UTC whole-second times with Go's zero time for none, and Go's HTML escaping of `<`, `>`, `&`, U+2028 and U+2029. Reading: missing fields and `null` take zero values; times accept a fraction and an offset (floored to seconds).
- **Hit order:** Go's `sort.SliceStable` is ported step for step (`go_stable_sort`). `hitLess` compares ranks only when both hits are accepted, so it is not transitive inside the unidentified and other-series groups; another stable sort could give another order.
- **Series reads:** `store::get_series_row` (Go's `GetSeries`); `NotFound` becomes `planner::Error::SeriesNotFound` (`planner: no such series`).
- **Candidates** reuse the pass's conversions (`run::rules_release`, `run::rules_series`).
- **Left out (#95):** the grab, the preview (IDs, owners, TTL, `GrabAction`), the fallback and indexer branches. The preview's hit filter is `wants_any`, `planned_of` and `ManualService::selected`.

## Consequences
`store_manual.json` checks every case except the 45 whose fallback source was asked: results, `ManualPick` of every hit, queries sent, tables, and the stored-search bytes. Step 9 wires the nyaa service as the source and the embedded relations table.
