# Library: several folders, the series folder kept once, explicit ignore kinds

Issue #51 (port step 6). Carries out the step-6 folds of `2026-12-17-49-schema-leftovers.md`.

## Context
mimamori scans one `library_root` and keeps every path relative to it. The desktop app must allow several library folders (Taiga gap table: "several roots"). mimamori also keeps a series' folder twice: `series.folder_path`/`folder_locked` next to `library_folders`. And its code tells why a file is ignored by reading the start of the reason text.

## Decision
- **`library_roots(id, path, added_at)`** lists the library folders. `local_files`, `library_folders` and `file_overrides` carry `root_id` (foreign key, `ON DELETE CASCADE`), and their paths are relative to that root, slash-separated. Keys are `(root_id, path)`.
  - A scan walks every root in id order, each like mimamori's one root. The deletion guard runs per root.
  - New series go into the root named by the setting `library.download_root`, else the lowest id.
- **A series' own folder is `library_folders.own = 1`**, at most one per series (a unique partial index). A folder locked by hand is `method = 'manual'`. `series.folder_path` and `folder_locked` are gone.
- **`local_files.ignore_kind`** says why an ignored file is ignored: `extras`, `not_episode`, `special`, `hardlink`, `override_extra` or `override_ignore` (`''` otherwise). Code branches on it; `reason` is display text with mimamori's wording.
- **`anilist_media`** (AniList entries outside the catalog, written by the franchise walk of step 7) joins schema v1 now, because the show mapping reads it for a franchise's root. `fetched_at` is Unix seconds; `prequels` stays a comma-separated list, as in `library_folders.candidates`.
- **The scan's state in `kv_cache`** (`library:problems`, `library:scan`) is JSON with times as Unix seconds, and each problem names its `root_id`.
- **Oracle translation:** `crates/service/tests/common` turns Go's rows into this shape before seeding and before comparing (`to_desktop`). Every Go row gets root 1, `ignore_kind` comes from the reason's prefix, and `series.folder_path` becomes `own` on the folder row at that path. A row is added when Go had none, `manual` when locked, else `created`.

## Rejected
- **Absolute paths everywhere:** simpler keys, but moving a root (a remounted drive, a new drive letter) would orphan every row and re-identify every file. A root id keeps rows when the root's path changes.
- **A root-prefixed path string** (`"1/Show/ep.mkv"`): every reader would have to split it, and nothing stops a slash in the wrong place.
- **An `own_folder_id` column on `series`:** the folder rows are keyed by `(root_id, path)`, so it would need two columns and a composite foreign key. The flag keeps one source of truth on the row that is already there.
