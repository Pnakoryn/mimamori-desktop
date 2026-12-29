# UI framework: GPUI, Slint, Iced or Tauri (research #1)

Checked 2026-12-13. Four prototypes were built and run on this machine: Ryzen AI 9 365, Radeon 880M (Mesa), Arch/Hyprland, Rust 1.100.
They are throwaway code and are not in the repo. Each one has two screens:

- a 500-row virtualised list with a local 230x325 PNG cover per row (decoded lazily) and a filter box;
- a settings form with a folder picker (native portal), three validated number fields and three toggles.

## Pick: Iced (owner's decision, 2026-12-13)

What decides, in the owner's order: a real native app (no webview), sharp text, and the least friction to the result. Accessibility is not a criterion.

- **Tauri is out:** a webview wrapper, not a native app. It also used 2-3x the CPU and ~5x the memory of the native ones.
- **Slint is out:** its text is visibly blurrier on the owner's monitor, with both femtovg and Skia. The sharper `swash` rasteriser is already in the tested 1.19.1, so no fix is pending.
- **Iced over GPUI** (both sharp, both 60 fps):
  - Plain tokio: librqbit and the player adapters plug in as subscriptions; GPUI has its own executor and would need a tokio bridge.
  - The Elm architecture keeps `update` a pure function: state changes are unit-testable without a window.
  - wgpu with a tiny-skia software fallback: it runs on machines without working Vulkan.
  - A book, many examples, ~3.2M downloads (GPUI ~450k) and a slower-moving API: coding agents and local models know it far better.
  - Lowest memory of the four (78 MB after the scroll test).
  - Given up: GPUI + gpui-component's 60+ ready-made widgets (table, virtual list, settings page, dialogs, date/time). Iced ships the basics; the rest comes from add-ons or is ours (see "Risks of Iced").

## Real monitor (owner's run, Hyprland, 2026-12-13)

`PROTO_BENCH=1`, the same scroll test in all four (Slint with Skia):

| | GPUI 0.3 | Slint 1.19.1 | Iced 0.14.0 | Tauri 2.13.1 |
|---|---|---|---|---|
| fps | 59.9 | 59.9 | 59.9 | 59.9 |
| p50 / p95 / p99 / max ms | 16.67 / 18.11 / 18.62 / 19.90 | 16.66 / 19.12 / 19.88 / 21.73 | 16.67 / 18.85 / 19.34 / 20.23 | 17 / 17 / 18 / 19 (WebKit rounds to 1 ms) |
| frames over 25 ms | 0 | 0 | 0 | 0 |
| CPU | 11 % | 10 % | 10 % | 25 % |
| RSS after scroll | 247 MB | 106 MB | 78 MB | 531 MB over 3 processes (PSS 323 MB) |
| Stripped binary | 31.6 MB | 22.6 MB (32 MB with Skia) | 19.5 MB | 7.6 MB + system WebKitGTK |
| Text (owner, side by side) | sharp | blurry | sharp | sharp |

The half rate in the headless numbers below is an artifact of headless sway. GPUI's RSS is the prototype's image handling (it keeps every decoded cover), not the framework. The sections below (Versions to Feature comparison) are the first round, GPUI vs Slint, measured headless.

## Versions

| | GPUI | Slint |
|---|---|---|
| Crates | `gpui` 0.3.0 + `gpui_platform` 0.3.0 (2026-12-09), from crates.io, **no git dependency needed** | `slint` 1.19.1 (2026-11-24) + `slint-build`; `rfd` 0.18.0 for the folder dialog |
| Features used | `gpui_platform/wayland,x11`; renderer: wgpu on Vulkan | `backend-winit`, `renderer-femtovg` (OpenGL), `accessibility`; default features off (so the Qt backend is not built) |
| Widget library | none in core. `gpui-component` 0.13 depends on the `gpui-pre =0.3.16` snapshot, not on `gpui` 0.3.0. Its main branch already pins 0.3.0, but that version is not released yet | `std-widgets` built in (fluent/cupertino/material/cosmic styles) |

## Measurements

Setup: release builds, `strip = true`, crates fetched before timing.

Runtime numbers come from a **headless sway 60 Hz output** (Vulkan wlroots renderer) on the same GPU. The real monitor was in DPMS-off, so Hyprland delivered no frames there.

| | GPUI 0.3.0 | Slint 1.19.1 |
|---|---|---|
| Clean release build | 64 s | 48 s |
| Incremental rebuild (touch main.rs / .slint) | 1.4 s | 3.1 s / 3.4 s |
| Crates in the dependency tree | 563 | 454 |
| Binary size (stripped) | 31.6 MB | 22.6 MB |
| Shared libraries linked | xcb, xkbcommon (Vulkan and Wayland libraries loaded at runtime) | fontconfig, freetype, png (GL and Wayland loaded at runtime) |
| Start to first presented frame, warm (5 runs, median) | 57 ms | 52 ms |
| Same, Mesa shader cache off (3 runs, approximates cold start) | ~101 ms | ~198 ms |
| RSS after load (2.5 s) | 94 MB | 101 MB |
| RSS after scrolling all 500 covers | **246 MB** (default image cache keeps every decoded image) | 105 MB (bounded image cache) |
| Scroll test: 720 px/s through all 500 rows, timer-driven | **27.6 fps**, p50 36 ms, p99 38.5 ms, no frame above 40 ms | **61.6 fps**, p50 16.2 ms, p99 17.9 ms, max 21 ms |
| CPU while scrolling (one core) | 5–13 % | 9–13 % |
| Prototype code | 482 lines, plus a 706-line text field copied from gpui's `examples/input.rs` | 191 lines Rust + 135 lines `.slint` |

How these were measured:

- **Start time**: the launcher passed `date +%s%N` in an environment variable, and the app printed the elapsed time from the first post-render callback: GPUI's `on_next_frame`, Slint's `AfterRendering`.
- **Scroll**: frame intervals were recorded inside the app while the list offset followed wall-clock time.
- **GPUI on the real Hyprland output**: before DPMS was noticed, one GPUI run there printed 118 ms to first frame and 110 MB RSS.

### The GPUI scroll result

GPUI drew every frame on time, but one frame every two vblanks, steadily. That pattern points to frame pacing, not slow rendering: CPU was ~10 %.

GPUI asks wgpu for `Mailbox` and falls back to `Fifo`. Fifo combined with GPUI's own `wl_surface.frame` loop would wait two vblanks per frame. This is a hypothesis.

I found no existing GPUI or Zed issue about it. It is specific to headless sway: on the real Hyprland output GPUI runs at 60 fps (see "Real monitor").

## Feature comparison

| | GPUI | Slint |
|---|---|---|
| Text input / IME | No text field in core: you copy `examples/input.rs` or use gpui-component. The IME plumbing exists on every platform: Wayland text-input-v3, X11 XIM, Windows TSF, macOS NSTextInputClient. Open Japanese-IME bugs: X11 duplicate preedit (gpui#189), macOS crash with Google Japanese Input (#160), candidate window misplaced (#165), fcitx5 Shift-level bug (#177) | `LineEdit`/`TextEdit` with preedit through winit IME (`Ime::Preedit`, `set_ime_cursor_area` in the winit backend). Desktop IME issue: last character dropped when focus is lost mid-composition (#10861). The other open IME issues are mobile |
| Typing test here (wtype) | Typed text filtered the list. The first keystroke after launch was lost | Typed text filtered the list. Down moved from the field into the list, Up/Down changed the selection |
| Keyboard navigation | Explicit: `tab_stop`, `focus_next`, actions bound per key context. Enter/Space triggered `on_click` on a focused tab. Every widget's focus has to be wired by hand | Tab order is built in for std-widgets. A list with custom rows needs its own FocusScope for Up/Down (~10 lines); `StandardListView` has it for text rows |
| Screen reader (AT-SPI dump of the running prototypes) | AccessKit on all three platforms, tested by the GPUI team with Orca, Narrator and VoiceOver. **Opt-in**: our tree showed only elements given a `role`/`aria_label`. The hand-made text field and plain text were missing. Open gaps: no Text interface on Linux (#224), editable fields expose no value (#274) | AccessKit on by default (winit). Our tree showed the tab list with its selected state, the filter as an entry, labels, list items, and images with no extra code. Open: Orca and recycled ids (#14819) |
| Windows / macOS | Production in Zed and Discord Phoenix: D3D11 on Windows, Metal on macOS. Building needs full Xcode (Metal shaders) and the Windows SDK `fxc.exe`. Open macOS frame-pacing bugs (#233, #222) | Stable on both. winit + femtovg (GL) or Skia (Metal/D3D/Vulkan); a Qt backend is optional |
| Packaging | No guidance. Use generic tools (cargo-packager). Needs a Vulkan or GL driver on Linux | Official guides for Flatpak, MSIX and a macOS .app/DMG with notarization. No AppImage or MSI guide; cargo-packager covers those |
| Licence vs our GPL-3.0-or-later | Apache-2.0: compatible | `GPL-3.0-only OR Royalty-free-2.0 OR commercial`. Under the GPL option, the shipped binary is effectively GPLv3; our own files keep "or later". Royalty-free 2.0 is an alternative (desktop allowed, needs an AboutSlint widget or a "Made with Slint" badge) |
| API stability | Pre-1.0, no MSRV promise. 0.2.2 → 0.3.0 took 14 months, then 4 breaking changes queued in the days after 0.3.0 | Semver 1.x since 2023; a minor release every 2–3 months (1.16 Apr … 1.19 Nov 2026) |
| Docs | gpui.rs guides are new and thin (concepts, focus, actions, a11y); docs.rs; examples | Extensive: docs.slint.dev, language reference, widget gallery, LSP / live preview |
| Maintenance (last 90 days) | 393 commits from 108 authors. The standalone repo has been Zed's source of truth since 2026-12-09 (zed#68052). 285 open issues and PRs | 2,234 commits from 80 authors (SixtyFPS GmbH). 821 open issues and PRs |
| Backing | Zed Industries. Discord Phoenix uses GPUI (CTO announcement 2026-11-04); I found no upstream contributions from Discord | SixtyFPS GmbH (licence and services revenue) |

## Risks of Iced, and mitigations

1. **Widgets we build or borrow.** Core Iced has text input, toggler, button, scrollable, image. Missing for this app: tabs, number field, table, virtualised list (the prototype hand-rolled ~20 lines with spacers and `on_scroll`), date picker.
   - Check `iced_aw` (tabs, number input, date picker) against Iced 0.14 before relying on it.
   - Write our own `SeriesList` (virtualised rows) and table once, as reusable widgets, in the first UI packet.
2. **Slow, breaking releases.** 0.14.0 (2025-12-07) is a year old; every release changes the API; COSMIC builds against the development branch.
   - Pin 0.14 from crates.io. Upgrade as its own step when 0.15 ships; keep views thin so the break lands in the view code only.
   - Only move to a git pin for a fix we need, with the commit hash recorded.
3. **Look and theming take work.** Styling is a style function per widget; a distinctive look needs our own theme module from the start (tokens for colours, spacing, radii).
4. **Elm boilerplate grows with the app.** Split state and messages per screen (one module each, a top-level `Message` enum wrapping them) from day one.
5. **IME is not tested with real Japanese input** (winit-based, like Slint). Before release, a human test with fcitx5-mozc on Hyprland, then Windows and macOS. Japanese titles need a CJK font (ship one or require it).
6. **Windows and macOS** are untested by us. The architecture design (#7) adds an early build-and-run check on each OS.

What makes us revisit GPUI: Iced stalls (no release for another year and fixes only on its development branch), or the widget work in risk 1 turns out much bigger than expected.

## Not verified

- **Real IME composition** (no Japanese input method here). IME claims come from the source code and issue trackers.
- **The folder dialog** was not opened, because it would have shown on the user's live desktop. All prototypes compile against it: GPUI `prompt_for_paths`, Slint and Iced `rfd::AsyncFileDialog` (xdg portal), Tauri `tauri-plugin-dialog`.
- **The software fallback** (`ICED_BACKEND=tiny-skia`) was not run.
- **Windows and macOS** builds, packaging, and Narrator/VoiceOver. Those claims come from docs and trackers only.
- **Truly cold start** (page cache not dropped; no sudo). "Shader cache off" is the closest approximation.
