# Finder actions: what the page offers, places first

Issue #3, 2026-12-30. The second step after `2026-12-29-3-finder.md`.

- **Only what a button or the tray already does**, plus two runs the scheduler already knew but no button started: Check now and Rescan library. An action sends the page's own message, so there is one implementation of each.
- **On the current page only.** "Mark episode 5 watched" for a series that is not open would need a second step to pick the series; going to it first is two key presses.
- **"Follow" is not a separate action:** the app follows what is on the list, so the word finds "Move to Watching" (or "Add to Watching").
- **A place wins a tie against an action**, since a wrong place costs one `Esc` and a wrong action may reach AniList.
- **An action names its episode and is checked again before it runs**, because the player can move the progress while the finder is open.
- Removing downloads or files is not offered: those ask for a confirmation on their page.
