# Release sources: nyaa.si and SubsPlease

Issue #6, owner's decision, 2026-12-13.

## Context
mimamori has source adapters for nyaa.si, SubsPlease, AnimeTosho and Torznab (Prowlarr, Jackett). Each one ported is code, fixtures and upkeep.

## Decision
The first release searches nyaa.si and SubsPlease. AnimeTosho and Torznab come later.

## Consequences
- Port the nyaa and SubsPlease adapters and their fixtures (`docs/research/port-inventory.md`); the source interface stays open for more.
- Ranking rules must work with what these two return (SubsPlease: one group, fixed naming; nyaa: everything).
