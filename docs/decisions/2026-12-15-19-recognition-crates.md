# Runtime crates for recognition

Issue #19.

## Context
Recognition ports mimamori's title normalisation (`normalize.go`). Go does it with `golang.org/x/text`: NFKC/NFD/NFC, full case folding and Unicode general categories. The Rust standard library has none of these, and the shared case tables and Go output pin the exact results ("Straße" → "strasse", "ﬁnal", "Ⅻ", kana voicing marks kept).

## Decision
`mimamori-core` takes four runtime crates, pinned exactly, each at least 14 days old when added (2026-12-15):

| Crate | Version | Used for |
|---|---|---|
| `unicode-normalization` | 0.1.26 | NFKC, NFD, NFC |
| `caseless` | 0.2.2 | full Unicode case folding |
| `unicode-properties` | 0.1.5 | general categories (letter, number, mark, `Mn`) |
| `regex` | 1.13.2 | the word rules; Go's ASCII `\b`, `\d`, `\s` are written as `(?-u:\b)`, `[0-9]` and `[ \t\n\f\r]` |

`serde_yaml_ng` 0.10.0 is a dev-dependency, to read the shared `normalize.yaml` case table. The release parser (#16) stays dependency-free; only `recognition` uses these crates.

## Consequences
- Output matches Go's for the pinned tables; a Unicode version difference between Go's `x/text` and these crates could change a rare title, and the Go-output table in `crates/core/tests/recognition_normalize.rs` is the check.
- All four crates are pure Rust and build for `x86_64-pc-windows-gnu`.
- `core` stays free of IO and async.
