# Scanner port: a gone own folder, Go's float bits

Issue #51 (port step 6), packet "scanner". Builds on `2026-12-17-51-library-roots.md`.

## Context
mimamori deletes the `library_folders` row of a folder that is gone but keeps `series.folder_path`, so the series still has a folder. The desktop schema keeps a series' own folder only as `own = 1` on a folder row (D2), so a gone own folder needs a row. Separately, the oracle stores fuzzy confidences that differ from Rust's `powf` results in the last bit.

## Decision
- **A gone own folder keeps its row** with `own = 1`, reset to what the oracle translation (`to_desktop`) writes for a `folder_path` without a row: `confidence = 1`, method `created` (`manual` when locked), no suggestion, notes or candidates, and `scanned_at = 0`. While it stands for Go's missing row (`own = 1` and `scanned_at = 0`), the scanner leaves it out of the folder rows it maps and settles against, as Go had none. When the series claims another folder, the row is deleted.
- **A folder row that changes series loses `own`**: the old series' own folder cannot point at another series' row.
- **Fuzzy similarity uses Go's `math.Pow` as it runs on amd64** (`recognition/gomath.rs`: Go's `pow` over the assembly `Exp` with FMA and `Log`). Bit-exact with Go 1.27 on this machine across 40,000 inputs. Rust's `powf` differed in the last bit on 37% of them.
- **`serde_json` parses floats exactly** (`float_roundtrip`, a feature of the existing dependency). The default parser read Go's `0.9199999999999999` as `0.92`.

## Rejected
- **Dropping the own flag when the folder is gone:** the series would lose its folder, which Go kept, and downloads would go to a new folder.
- **Comparing confidences with a tolerance:** the oracle is the spec, and the stored value is what the UI and later scans see.
