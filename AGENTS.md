# Entropy repository instructions

## Product invariants

- Everything processes locally. No telemetry, account, upload, cloud fallback, or runtime download.
- Preserve originals. Stage beside the destination, validate, then publish without silent overwrite.
- Resolve processing engines only from the private installation bundle. Never search `PATH` and never invoke a shell.
- Unsupported operations must not appear as functional UI.
- Keep `entropy-core` and `entropy-engine` independent of UI frameworks (Tauri, WebView, GTK) and of Linux/Windows desktop APIs.
- Treat every file and archive entry as untrusted. Bound reads, memory, concurrency, output, and extraction.
- Keep lossy and lossless behavior explicit in types and UI copy.

## Change discipline

- Read `docs/ARCHITECTURE.md`, `docs/DEPENDENCIES.md`, `docs/DESIGN.md`, and `docs/ACCEPTANCE.md` before changing contracts or UI.
- Reuse the five-crate workspace: `entropy-core`, `entropy-engine`, `entropy-desktop`, `entropy-input` (Wayland input helper service) and `entropy-tauri` (Tauri v2 + React/Tailwind app). No new crate without a demonstrated build/ownership boundary; do not add layers for hypothetical future platforms. The former GTK frontend is archived on branch `gtk-frontend-archive`.
- Prefer operation-specific enums and typed errors over maps, stringly typed options, or shell command templates.
- Tests assert user-visible behavior and security invariants, not implementation text.
- Do not commit, publish, release, or change bundled component licensing without explicit user authorization.
- Releases: push the tag to launch the release workflow, then stop. Do not watch, poll, or track the run; the user reports when it finishes.

## Verification

Run formatting once after edits, then workspace check, Clippy with warnings denied, tests, and the changed-path smoke scenario. GUI work requires a real Tauri launch and interaction on a private display (Xvfb from `.sysroot` via `scripts/with-private-display.py`, fetched by `scripts/bootstrap-dev-sysroot.py`), never the user's display `:0`. Processing work requires opening the output with an independent validator and checking the source hash. Packaging work requires inspecting package contents and a clean Ubuntu 24.04 run.

After every local package build, install it on this PC so manual testing always runs the latest build: `sudo apt install ./dist-tauri/entropy-tauri_*_amd64.deb`, make sure `~/.config/autostart/io.entropy.Entropy.desktop` and the `entropy-tauri` command resolve to `/opt/entropy-tauri/bin/entropy` (not an older copy under `~/.local`), then restart the running daemon and confirm via `/proc/<pid>/exe` that the new binary is the one running.

## Known issues

- Wheel hold mode: releasing on the "More" (overflow) wedge does not open the overflow page. Native `release` redraws More without a standalone input token, so the page is inert. Reachable only when an item has more actions than `MAX_WEDGES` (`crates/entropy-core/src/wheel.rs`). Lowering the cap pushes PDF TXT/MD behind More and breaks `scripts/tauri_conversion_smoke.py:734` and `scripts/tauri_office_conversion_smoke.py:1420`.
