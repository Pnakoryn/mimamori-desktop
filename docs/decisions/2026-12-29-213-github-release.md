# The GitHub workflows and the public copy (#213)

The project moved here from a private Gitea server on 2026-12-29, without its history.

- **Every change:** the tests run on Linux and on Windows. `.gitattributes` turns line-ending conversion off, or Git on Windows would change the test data.
- **A version tag:** builds the AppImage and the Windows app, runs all tests, starts the app on a second Windows machine (`scripts/start-windows.ps1`: a window, a database, a second start that ends, a screenshot) and leaves a **draft** release. A person publishes it.
- **The Windows app is built on Windows** with Microsoft's toolchain and the C runtime linked in, so a clean PC needs nothing installed. The cross-build with the GNU toolchain stays for tests under Wine (`scripts/test-windows.sh`).
- **The icon** is a ready `.res` file that `build.rs` hands to the linker: no resource compiler and no new dependency.

- **The players** are tested for real on Windows, for every change and every release (`scripts/players-windows.ps1`, `crates/service/tests/player_real.rs`): mpv and MPC-HC play a clip, are closed, resume and reach the end. Both are pinned downloads. MPC-BE is not tested.
- **Setup** is clicked through with the mouse on that second machine (`scripts/setup-windows.ps1`), without an account, and the saved player and folder are read back. The clicks are fixed places in the window, so a changed setup screen needs new ones: the screenshots show them.

Left to a person before publishing: the AniList login, Japanese typing and how the app feels.
