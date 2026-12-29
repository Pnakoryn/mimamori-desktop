# mimamori-desktop

Cross-platform desktop anime app in Rust: AniList list management, library scan, release search and ranking (ported from mimamori, Go), a built-in torrent client (librqbit) and progress tracking through the user's own player. UI: Iced. Research results: `docs/research/`.

## Workflow
- Work is tracked in GitHub issues: `https://github.com/Pnakoryn/mimamori-desktop/issues`, through `gh`. Never print a token or put it in a shell command or URL.
- Issue numbers in `docs/decisions/` files dated before 2026-12-30, in `docs/research/` and in most code comments (`#2` to `#219`) are from the tracker used before the move to GitHub; they are not issues here.
- One branch per issue, `<issue#>-short-slug`, off `main`. The PR body contains `Closes #<issue#>`. Conventional Commit messages.
- A PR merges (squash) when CI is green and a review of the diff left no high or medium finding. The owner merges changes to `.github/workflows/`, `rust-toolchain.toml`, `Makefile` and this file. The owner does not review Rust code: write tests that prove the behaviour, since they are the review.
- A release: set `version` in `Cargo.toml` (and `Cargo.lock`) in a PR, then the owner pushes the tag `v<version>`. The workflow leaves a draft; the owner tries it and publishes it.
- Design decisions: one file per decision in `docs/decisions/` (`YYYY-MM-DD-<issue>-<slug>.md`); never append to a shared list.
- Recognition logic is re-derived from Taiga (GPLv3) through mimamori: reimplement the ideas, never copy Taiga's code.
- Porting from mimamori: the Go source and its tests are in `reference/mimamori/` and the shared cases in `testdata/shared/`, both copied by `scripts/sync-mimamori.sh` at the commit in their `SOURCE` file. Read them, never edit them. Workspace: `crates/core` (pure logic, no IO), `crates/service` (IO), the root package (the Iced binary).

## Commands
- `make build`: `cargo build --release --locked`.
- `make test`: `cargo test --locked`.
- `make lint`: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings` (lints in `Cargo.toml` `[lints]`: `clippy::pedantic` warn, `unsafe_code` forbid), then `ast-grep scan` (rules in `tools/ast-grep/`, listed in `sgconfig.yml`).
- `make lint-ci`: `zizmor` on `.github/workflows/*.yml`.
- The toolchain is pinned to 1.100.0 in `rust-toolchain.toml`; `mise.toml` pins ast-grep and cargo-mutants.

## Code conventions
<!-- One line per mistake an agent made here. Mechanical rules belong in `[lints]` in `Cargo.toml` or `tools/ast-grep/`. -->
