# Downloads: ask by default, auto as a setting

Issue #6, owner's decision, 2026-12-13.

## Context
mimamori has three modes: dry run, approve and auto. On a desktop the user is at the screen, and trust in a new app is built by seeing its picks.

## Decision
- Default **ask**: when a wanted episode has a pick, the app shows it with the reasons (the rules that matched) and downloads on one click.
- **Auto** is a setting: picks download without asking.
- No dry run: ask mode already shows what would be downloaded.

## Consequences
- Every pick carries its explanation, in both modes (auto shows it after the fact).
- The ask list is a first-release screen; a pick the user declines is remembered and not offered again.
