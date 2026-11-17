# Acceptance contract

## Milestone 1 — foundation

- `entropy-app` launches as a GTK application on Ubuntu 24.04.
- File dialog and URI-list drop both create the same content-detected selection.
- The wheel contains only the intersection of supported operations for the current selection.
- Pointer and keyboard tests cover dead zone, eight wedge boundaries, hold release, toggle confirmation, and cancellation.
- Light, dark, system, accent, text, shortcuts, output policy, concurrency, and motion settings survive a restart.
- A headless widget/controller smoke scenario exercises open, selection, action dispatch, and Escape.

## Milestone 2 — processing

- The engine locator fails when a private engine is absent even if a same-named host executable exists.
- No backend invokes a shell. Cancellation terminates the child process group and removes staging files.
- Scheduler tests prove running jobs never exceed the configured bound.
- Representative image, audio, video, and PDF operations produce outputs that reopen in an independent validator.
- Original hashes are unchanged. Existing destinations are never silently replaced. Success follows validation and atomic publication.
- Progress, per-file status, duration, size difference, errors, cancellation, history, and output access are visible in the application.

## Milestone 3 — organizer and utilities

- Importing multiple PDFs displays thumbnails lazily without blocking wheel or window input.
- Reorder, insert, delete, duplicate, rotate, multi-select, extract, split, undo, and redo mutate only the manifest.
- Export preserves selectable text for a generated vector fixture and matches expected page count, order, and rotation.
- Password-protected input prompts for a password without storing it; wrong passwords remain errors.
- ZIP, TAR, and GZIP create, inspect, and extract representative fixtures. Traversal, absolute path, link, device, duplicate-name, and quota fixtures are rejected.
- Rename/normalize is collision-safe; duplicate detection confirms full BLAKE3 hashes before grouping.

## Milestone 4 — integration and distribution

- On X11, dragging local files from Dolphin maps a cursor-centered active XDND destination; modifier taps switch category; dropping on a valid wedge executes through the normal action path.
- The destination negotiates Copy only, rejects unsafe/non-local payloads, preserves source hashes, and unmaps on drop, leave, Escape, source cancel, rejection, or daemon failure.
- Desktop actions open the preselected overlay with explicit local paths on supported GNOME and KDE installations; Wayland does not advertise a global trigger.
- File actions: Copy publishes local file references (URI list and GNOME copied-files MIME), Copy Path publishes newline-separated paths, Move requests a destination without mutating sources on cancellation, and the floating shelf supports bounded Copy-only drag-out without deleting originals.
- Bluetooth sharing uses the local recipient picker and sends folders as a validated temporary ZIP. A successful transfer requires real Bluetooth hardware and a recipient; picker startup alone is not transfer proof. On Windows, Send via Bluetooth additionally needs a paired phone that accepts OBEX Object Push; `obex` unit tests cover the protocol against a scripted peer, but only a real phone proves the transfer. Terminal opens the selected directory or containing directory.
- The shelf's X11 edge-placement control is unavailable on Wayland. Missing optional desktop applications must not appear as usable wheel actions.
- On X11 the floating shelf appears centred on the pointer inside the monitor work area, above other windows on every desktop and without taking focus from the file manager (including under strict window-manager focus-stealing prevention), and it reopens after the user closes it. `overlay::float_shelf_tests` (Xvfb) covers the hold and drag triggers.
- Wheel placement, scaling, hit zones, and bundled symbolic icon resolution are covered by geometry and nested-session tests.
- The AppDir/AppImage packages with its private engine manifest; the per-user installer validates and publishes it without root or silent overwrite. No Debian artifact is produced.
- Network-denied processing succeeds. Static review finds no telemetry or account path.
- Security review covers argument construction, environment, permissions, staging, archives, malformed files, and dependency advisories.
- Recorded measurements include cold startup, idle RSS/CPU, operation throughput, peak RSS, wheel input-to-frame latency, and package size with commands and environment.

## Gates

Each phase ends with formatting, `cargo check --locked --workspace --all-targets`, Clippy with warnings denied, workspace tests, targeted processing smoke scenarios, and actual-surface verification. Release packaging additionally runs license inventory, dependency audit, package-content audit, and clean-environment smoke tests. No benchmark or feature claim is made without captured output.
