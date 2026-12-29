# Look: mimamori's Graphite, dark only

Issue #8, owner's decision, 2026-12-14.

## Context
The first mock used a blue accent; the owner asked for the colours to follow the app's existing design. mimamori's web UI has a documented identity ("Graphite") with token values in its `app.css`.

## Decision
- The desktop app uses Graphite: the same token values, orange as the only acting colour, purple for in-flight, monospace headings, 2 px corners, borders and no shadows (`docs/UI.md`, "Look").
- Dark only. No light theme and no theme setting for now.
- One theme module holds the tokens; views never use colour literals.

## Consequences
- A light theme later is a second set of the same tokens, not new styling code.
- When mimamori's tokens change, this app's change in a PR of their own.
