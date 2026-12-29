# Shared test set with mimamori

Issue #7, from research #5 (`docs/research/port-inventory.md`).

## Context
The logic is ported from mimamori (Go), not copied. mimamori's test data is language-neutral: 502 labelled release names, a fixed 1,000-entry AniList catalog, normalisation cases, library layouts and 60 end-to-end scenarios. The ported code is right when it passes the same cases at the same gates.

## Decision
- The data is copied into `testdata/shared/` from a **pinned mimamori commit**. `testdata/shared/SOURCE` names the repository and the commit. `scripts/sync-mimamori.sh <checkout> <ref>` replaces the copy (and the Go reference in `reference/mimamori/`) and rewrites `SOURCE`; the change goes through a PR like any other. Rust never reads a path into the Go repo.
- Licence notes travel with the data: ODbL/DbCL attribution for the offline catalog subset.
- Rust harnesses use serde with `deny_unknown_fields` and run one test per directory that reports every failing case by name. They reproduce mimamori's aggregate gates (98% per parse field, the identification gate, "unidentified is correct for ambiguous labels"), so a port that scores 97% fails.
- mimamori's inline Go test tables (ranking, wanted, relations, layout, idmap) are exported to JSON once, by a throwaway Go test in the mimamori repo, and land there first. Then they sync here like the rest.
- Scenarios about qBittorrent, Jellyfin or a hosted server are tagged `server-only` and skipped here.

## Consequences
- New cases go into mimamori first while the Go app is maintained. Once it is frozen, the source of truth moves to this repo.
