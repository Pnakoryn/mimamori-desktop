# CI: fewer builds on the Gitea runner

Issue #155 (port step 10), owner's call, 2026-12-22.

## Context
With the Iced app in the root package (#171), one CI job built the workspace four times: a release build, the tests, clippy and the Windows cross-build of Iced and wgpu. The runner (CT 921) has a 40 GB disk, about 11 GB of which is the job image and the other repos' cache volumes. A job then ran out of space ("No space left on device" in the Windows build), which failed PR #175 and the run on `main` after #171. The owner chose fewer builds over a bigger disk.

## Decision
- **Pull requests:** test, lint (fmt, clippy, ast-grep) and zizmor. No release build and no Windows cross-build.
- **Pushes to `main`:** the same, then the Linux build output is removed and the Windows cross-build runs and uploads its `.exe` (kept 7 days).
- Agent runs keep `make build` in their checks (`.loop/config.json`), so every PR still gets a release build before it is opened.
- CI builds the tests and clippy with `CARGO_PROFILE_DEV_DEBUG=line-tables-only` and `CARGO_INCREMENTAL=0`. Dropping only the release and Windows builds was not enough: the ~60 test binaries, each linking Iced, wgpu and librqbit, took 31 GB with full debug info and the incremental cache, and 11 GB with these settings (measured 2026-12-22 on `main`, `cargo test --no-run` plus `cargo clippy --all-targets`). Panics still name the file and line.
- The runner's Docker cleanup (`/usr/local/sbin/ci-docker-prune` on CT 921) now runs hourly instead of daily and removes all build cache. Below 15 GB free, with no job running, it also removes the PR cache volume, which the next PR job rebuilds.

## Consequences
- A dependency that breaks the Windows build fails the `main` run instead of the PR, which is a change from `2026-12-13-7-ci-cross-platform.md`. The fix then goes in a follow-up PR.
- Bring the per-PR Windows build back when the runner has more disk.
