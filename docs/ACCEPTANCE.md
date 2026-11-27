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

## Tauri migration acceptance ledger

The migration is incomplete. The installed GTK application is not replaced.
Compilation and source reuse are not runtime or visual acceptance.

| Gate | Current evidence / remaining requirement |
|---|---|
| X11 threshold-to-show at least as fast as GTK | Release Tauri first/warm native-map observations captured with explicit timing bounds in `BENCHMARKS.md`. The installed GTK daemon did not show a wheel in the isolated comparator despite confirmed selection, so comparative threshold-to-visible acceptance remains unmet; map observations are not first paint |
| No first/subsequent-show flash or box | Unaccepted; human check required |
| Smooth wheel animation | Unaccepted; human check required |
| Release selection, rapid motion, category changes and cancellation | X11 hold/release, six cancellations, rapid wedge sweeps, atomic modifier category changes, drag modifier taps and real Dolphin XDND passed with chosen outputs and one wheel reused. Real protocol tests reject unsafe/mixed URIs, symlinks and special files, preview swaps and unsupported/malformed action offers. Native Windows runtime remains separate |
| Every conversion has identical output | BLOCKED. Existing engine tests, the expanded `media_real` test (1 passed, 8.47 s) and native `--convert-kinds` ten routes passed, but mixed PNG+PDF→JPG is offered yet fails `UnsupportedOperation` (preserved by user decision, not fixed). Full bundled-engine migration matrix and independent validators remain required |
| Appearance, accent, fonts and shortcuts | Bundled heading/body fonts persist; native Save/Cancel/Reset/close-discard and retained GTK round-trip checks pass. Configured local shortcuts passed real-key, picker, repeat, text/control and persistence checks. Complete six-page parity and native Windows runtime remain open |
| Windows gesture, transparent window and packaging | GNU-target warnings-denied Clippy passes with native WebView2 drop routing and physical-coordinate bounds tests; native Windows runtime and installer validation absent |
| Website match | Components and assets reused; no human approval yet |
| Every non-wheel feature migrated | Not met; inventory below |
| Reproducible startup/CPU/full-process memory | Release daemon RSS/PSS samples and process attribution are captured in `BENCHMARKS.md`; Tauri still used about 2.1× GTK's PSS in short samples. X11 visible rAF idle/wake passed. Memory non-regression remains unmet; threshold-to-show and native Windows performance remain unaccepted |
| Frame scheduling stops at idle | Six shared-clock lifecycle tests and a real visible-WebKit probe passed: requests/callbacks froze with zero pending frames over two roughly one-second idle spans, resumed on real pointer input and settled again. This proves rAF behavior on tested X11, not FPS, GPU/paint idleness or native Windows |
| Retain GTK until all gates pass | GTK source and installed application retained |

### Surface inventory

| Surface | Tauri state |
|---|---|
| Windowless daemon and tray | Wheel pre-created hidden; main WebView deferred until tray Open, with single-flight creation and reuse. Private-display rapid Open, close/reopen and Quit checks pass; optimized daemon sampling confirms one fewer WebKit process |
| Wheel rendering | Website glass SVG, icons and spring loop reused; native placement and overflow fixes tested. Native show waits for frontend listener/settings readiness; navigation revokes readiness and hides the session |
| Native hold/drag state machines | Shared `entropy-desktop` extraction; gesture FSMs unchanged. X11 category and hostile XDND probes pass; bounded Copy-offer authorization is rechecked for acceptance and at drop. Complete cross-platform end-to-end parity is not accepted |
| Settings General/Wheel/Actions/Output/Shortcuts/Advanced | Native numeric typing/bounds, sliders, switch Save/Cancel/reopen, live pause, modifier rejection, compression/collision policies, typed/native output directory, Light/Dark/System, native accent/text choosers, rendered font/text-colour attributes, accessibility readiness, per-kind visibility and complete Reset persistence pass on X11. Legacy/unknown shortcuts and earlier hidden actions survive unrelated saves. Human appearance and native Windows runtime remain open. Dead GTK activation/sticky controls remain stored, not presented as functional |
| Onboarding and default launcher | Default first launch opens Welcome; Got it persists completion. Live and cold subsequent default launches open Settings, reusing the live main window. Explicit warm/cold `--daemon` stays windowless with one hidden wheel. Private-display launcher and sharing/Quit caller checks pass; native Windows runtime remains unaccepted |
| Jobs/history/status | Events, progress, cancellation and clear/refresh history are wired. Bounded native job-ID output opening, deferred-window session backfill with persistence disabled, finished-row limits and clearing passed on X11; a non-UTF8 directory and Unicode lookalike opened the correct native output through the OS association, with unchanged hashes. Native Windows opening and complete job/status parity remain unaccepted |
| Operation dialogs | Typed opaque-session forms passed PNG batch Resize/Crop/Rotate, aspect preservation, PDF Rotate/Split, MP3 Trim/Bitrate, video Trim/Extract Frames, ZIP Inspect and Existing output Skip/Fail/Auto-rename with independent validators and unchanged sources. Cancel and invalid-input cases passed. Direct operations retain no-dialog behavior. Complete input-kind/fallback coverage and native Windows runtime remain open |
| Image editor | Dedicated Crop/Resize/Rotate session implemented with bounded EXIF-oriented RGBA preview. Native Resize Cancel/Run and aspect lock, pointer/numeric crop, no-op rotation and both turn controls passed; Pillow confirms dimensions/exact PNG pixels and unchanged original SHA-256. Human visual and native Windows runtime acceptance remain open |
| PDF organizer and isolated parser UI | Dedicated native session implemented with bounded lazy previews and existing structural exports. Private-display isolated imports, rotation/duplication/deletion/undo/redo, append/insert, drag reorder, password retry, export, extraction, split and exact native window destruction passed. qpdf/Poppler confirm selectable text, page order/rotations and unchanged source hashes. Human visual and native Windows runtime acceptance remain open |
| Metadata editor | Real PNG/JPEG/TIFF/PDF/MP3/FLAC/MP4 editing, JPEG batch behavior, unchanged/Escape/Cancel and supported image/PDF field clearing passed independent pixel/encoded-stream/text validators and source hashes. BMP correctly offers no Edit Metadata. Audio/video prefill and clearing existing tags remain absent, matching retained GTK; TIFF without resolution tags is rejected by the shared engine. Full codec coverage and native Windows runtime remain open |
| Float Shelf | Bounded opaque-ID model, themed readiness, native Copy-only drag source/drop destination, pinning and thumbnails implemented on both platforms. X11 smoke passed no-focus show, above/all-desktop flags, pin cycle, real row/Drag All copies into Dolphin, incoming drops, physical Remove/Clear after dragging and close/reopen reuse with unchanged hashes. Outbound proof explicitly requests Copy with Ctrl; unmodified Dolphin drop-menu behavior, human visuals and native Windows runtime remain unaccepted |
| File actions, clipboard, safe Move/Rename | Native Copy/Copy Path adapters and shared bounded Duplicate/Move are wired. Real Dolphin Copy/paste and Copy Path pass; native Duplicate preserves its source, Terminal opens the correct containing directory, and Move/Rename Cancel/Run preserve bytes and existing destination collisions. Native Windows clipboard/file-action runtime proof remains open |
| Notifications and sound | Native notifications retain GTK message policy; private-bus delivery, disabled-result suppression and essential action errors passed. Bundled wheel sound is implemented with bounded owned Linux players and Windows system playback; secure staging and process cleanup tests pass. Audible feedback and native Windows delivery/playback remain unaccepted |
| Bluetooth/sharing | Shared native Linux/Windows transport extracted from GTK and connected to Tauri. Real KDE recipient UI received a private ZIP verified independently, cancellation preserved originals, and native tray Quit killed an active picker. Windows share-sheet/picker runtime and real hardware transfer acceptance remain open |
| Native file/colour dialogs | Native Accent/Text chooser Cancel/Accept, draft-only changes, Settings Cancel, contrast rejection and saved/reopened colours passed. Native output-folder Cancel and positive Unicode/spaces selection passed with exact accessible readback, draft-only changes, Save/reopen and restoration. Native Windows runtime remains unaccepted |
| Launch flags and file-manager actions | Shared native argument parser, bounded byte-preserving single-instance transport and explicit standalone wheel implemented. Private-display cold launch, arrow/Enter and click conversions, Escape/outside cancellation, generated KDE ServiceMenu, caller working directory/non-UTF8 filename safety, settings/onboarding navigation and one-daemon reuse passed. Native Windows Explorer batching/runtime remains unaccepted |
| Ubuntu/Windows installers and private engine resources | A real engine-bearing preview `.deb` passed independent payload inspection, packaged private-display gestures/conversion, automatic private-root discovery and clean Ubuntu 24.04 container install/library/version/remove checks. Clean Ubuntu desktop execution and native Windows NSIS execution remain unaccepted. Offline WebView2 checks and build documentation are implemented; GTK remains installed |

No unsupported Tauri action is considered a migrated feature merely because its
Rust dispatch branch reports an error. These missing surfaces must be implemented
before Tauri is offered as the application frontend.

### Font and clipboard integration checks

- Core font defaults/serialization and retained GTK settings round-trip tests passed.
- Private-display keyboard/accessibility smoke passed heading/body font Save, Cancel, Reset preview and close-discard, alongside rapid tray Open and native main-window reuse.
- A temporary native clipboard producer and independent `xclip` consumer passed byte-exact non-UTF8/newline path publication and Copy-only file MIME formats. Original fixture SHA-256 digests were unchanged. The temporary Rust producer was removed after verification.
- Frontend production build, Linux workspace all-target check and Windows GNU warnings-denied Clippy passed after integrating fonts and clipboard adapters. These are not native Windows runtime acceptance.
- Integrated workspace warnings-denied Clippy and private-display tests passed: 635 tests, 18 ignored, zero failures.
- Real private-display Alt-hold/release Copy → Dolphin paste passed with byte-identical outputs and unchanged originals. Copy Path matched the reactivated source window's selection, including a directory. The same native wheel was reused.
- Metadata dialogs were reopened and focused under private KWin without changing gesture state machines. Normal application activation was refused (`DEMANDS_ATTENTION`); explicit-user EWMH activation is now confined to settings/dialog presentation, never the wheel.
- Operation dialog startup no longer waits for RAF while hidden: the committed themed form acknowledges readiness directly. Real batch Resize Cancel/Run passed; both outputs reopened at the requested dimensions and original hashes were unchanged.
- After dialog integration: workspace check, warnings-denied workspace Clippy, Windows GNU-target warnings-denied Clippy, and 644 workspace tests passed (18 ignored). Native tray/settings/font smoke also passed with the new activation path.
- After shared filesystem/terminal extraction: 655 workspace tests passed (18 ignored), workspace check/Clippy and Windows GNU-target warnings-denied Clippy passed. GTK and Tauri now call the same bounded file-operation algorithms and native terminal launcher.
- Optimized private-display file-action smoke passed native Duplicate, Konsole child working directory, Move Cancel and Move Run with an existing-name collision. The second unparented system folder picker initially failed to activate under KWin; its exact native window now uses explicit-user activation without showing/focusing the wheel or creating the main WebView.
- Some unoptimized private-display runs exceeded the existing 150 ms accessibility-selection deadline and safely showed no wheel. The deadline and gesture state machines were not weakened; complete latency/reliability acceptance remains open. The optimized file-action scenario passed; this is not a GTK/Tauri threshold-to-visible comparison.
- Image-editor startup acknowledges the committed themed form and decoded preview, not hidden-window ResizeObserver/paint delivery. The previous paint gate kept the native window hidden. Real Crop/Resize/Rotate keyboard/pointer scenarios now pass.
- Editor integration passed frontend production build, workspace check/Clippy, Windows GNU-target warnings-denied Clippy and 665 workspace tests (18 ignored) under a private display/session bus. The native module's 25 tests cover edit bounds/no-ops, clipboard/drop geometry and PDF thumbnail safeguards.
- Linux file dialogs now use the XDG portal backend rather than starting a second GTK event-loop thread. Native settings Save/Cancel/Reset, font persistence, folder-picker cancellation and tray Open/Quit passed after the backend switch.
- The organizer's internal page drag exposed global XDND interception. XRes source-process filtering now excludes internal application drags before mapping the destination. Native page reordering, encrypted imports with wrong/correct password retries, the final six-page combined export and exact organizer-window destruction passed. Independent qpdf/Poppler checks confirmed text/order/rotation; all imported source hashes were unchanged.
- After the XRes adapter change, workspace check/Clippy, Windows GNU-target warnings-denied Clippy and all 90 desktop tests passed. The preceding integrated private-display workspace run passed 665 tests with 18 ignored.
- After source filtering, real Dolphin XDND conversion and all six hold/cancellation scenarios passed with decoded outputs, unchanged sources and one reused wheel. Duplicate, native Konsole working directory, Move Cancel/Run, collision preservation and cancelled-picker destruction also passed on the current binary.
- Startup/launcher/autostart/service-menu code and its tests now live in `entropy-desktop::platform`, shared with GTK. Native settings detect the OS startup state and update it only on an explicit changed login preference. Private-HOME smoke passed draft/Cancel, native enable/disable and preservation across unrelated saves; the installed launcher was not replaced.
- Startup/notification integration passed frontend build, workspace check/Clippy, Windows GNU-target warnings-denied Clippy and 666 workspace tests (18 ignored). Linux job notifications were received through an isolated D-Bus fixture after real conversion/independent output decode; the disabled preference suppressed delivery. This is protocol proof, not visual or native Windows acceptance.
- CLI integration passed frontend production build, workspace check/Clippy, Windows GNU-target warnings-denied Clippy and 672 workspace tests (18 ignored). `scripts/smoke-tauri-cli.py` independently decoded JPEG/WebP outputs and verified unchanged originals; a non-UTF8 filename and its Unicode replacement-character lookalike proved forwarding does not select the wrong file.
- Shelf/sharing integration passed frontend build, workspace check/Clippy, Windows GNU-target warnings-denied Clippy and 692 workspace tests (18 ignored). The retained GTK module gating was corrected after moving its OBEX module.
- The native processing forwarder now blocks after engine initialization. Its completion/shutdown regression passed, and `/proc` showed zero voluntary context switches across three idle seconds. This is not complete-process CPU or browser frame-scheduling acceptance.
- Real private-display Share opened BlueDevil with a mode-0700 staging directory and independently verified ZIP bytes; cancellation preserved originals. Native tray Quit also terminated a second active recipient picker. No recipient was selected and no hardware transfer is claimed.
- The shelf's native GTK drag loop consumed the mouse release, leaving WebKit controls unresponsive after a real drag. Drag-end now terminates only that WebView's local press outside the page; no global input is synthesized and gesture state machines are unchanged. Physical Remove/Clear, repeated row/Drag All exports and incoming Dolphin drops passed after the fix.
- Final shelf correction passed warnings-denied Tauri Clippy, all 18 shelf tests and the private-display native shelf smoke. Independent hashes matched both copied outputs and every original. Earlier integrated workspace evidence remains 692 passed, 18 ignored; native Windows runtime is not implied.
- History integration passed frontend production build, Linux and Windows GNU-target warnings-denied Tauri Clippy, two native output-reference tests and `smoke-tauri-cli.py --history-output` on a private display. The real OS association received the correct non-UTF8 output rather than its display-name lookalike; disabled persistence still backfilled bounded session results, and Clear removed output controls without changing files.
- Repeated standalone digit activation exposed WebKit retaining a key-repeat flag after the preceding key-down hid the window. The renderer no longer suppresses that fresh-session input; native one-shot tokens still reject duplicate execution. The previously failing repeated-digit conversion and the existing CLI conversion/cancellation/navigation scenarios passed after the correction. No visual or native Windows runtime acceptance is claimed.
- Native shortcut/sound integration passed frontend production build, formatting check, Linux and Windows GNU-target warnings-denied Tauri Clippy and 62 Tauri tests. Audio staging rejects shared/symlinked runtime directories, and graceful cleanup reaps its owned process without affecting an unrelated child. GUI checks use an unavailable private audio remote; audible playback is not claimed.
- `test-package-tauri.py` passed 26 bounded stage/package tests, including a real tiny `.deb` build and overwrite refusal. Six existing Linux CI-helper tests, shell syntax checks and workflow YAML parsing passed. These fixtures do not establish full-package, clean-install or native Windows acceptance.
- Private-display file-action smoke passed Duplicate, native Terminal working directory, Move Cancel/Run and Rename Cancel/Run. Rename preserved the original byte digest at the new name and left a preexisting destination untouched; the initial real hold/release conversion decoded correctly and preserved its source.
- `smoke-tauri-cli.py --shortcuts` passed all configured local shortcut scenarios with independently decoded repeated WebP outputs and an unchanged source hash. Native chooser interaction targets the populated Name field rather than the portal proxy/navigation bar. The private-display wrapper now detaches only its own document-portal mount before temporary-tree cleanup; the complete command exits successfully.
- Final no-replace publication checks passed all 40 package tests. A concurrent destination is never replaced or deleted. Installer/checksum publication is not a two-file transaction: if checksum publication loses a race after the installer is published, the build fails with an explicit partial-publication error and leaves published/competing files intact. Only owned staging files are cleaned.
- Launcher parity passed Linux and Windows GNU-target warnings-denied Tauri Clippy and `smoke-tauri-cli.py --launcher --share-picker` on a private display. Native first-run dismissal persisted across process restarts; completed launches opened Settings, while explicit daemon startup created no main WebView.
- GTK's hidden wheel widget previously deferred its X11 surface until first show. Startup now realizes that surface without mapping/focusing it. The smoke locates its hidden native window before any trigger, then verifies the same XID is shown for sharing and reused. GTK's separate lowercase `entropy` group-leader window is not mistaken for the main WebView.
- After the native hidden-surface change, workspace all-target Clippy passed with warnings denied. The private-display wheel smoke passed real Dolphin hold/release, six cancellation scenarios and two-file JPEG XDND conversion; independent decoding and original-file hashes passed. The drop probe targets the accessible JPG action and waits for published `.jpg` outputs, not transient staging files.
- Restoring normal launcher onboarding exposed a benchmark assumption: a bare Tauri invocation is no longer a daemon launch. The sampler now explicitly passes `--daemon` for Tauri, including its tray-driven settings scenario. A corrected one-run development sample observed three application/WebKit processes, 446,728 KiB summed idle RSS and 1.96% of one CPU; details and limitations are in `BENCHMARKS.md`. This does not accept memory non-regression, hold latency or idle RAF scheduling.
- Built the release binary and copyright-fix `entropy-tauri_0.2.0_amd64.deb` with the installed bundle copied into private staging; the installed GTK application was untouched. That package was 375,583,412 bytes, SHA-256 `ef28c0441303d29b29b311acffa5f580f96e4f02075e8239448cf659e26ed935`.
- Independent `dpkg-deb` extraction verified all 3,778 declared payload hashes, release-binary identity, non-writable-by-group/world directories, the separate launcher and absence of GTK install paths.
- The packaged release passed real Dolphin hold/release, six cancellation scenarios and two-file JPEG XDND, with decoded outputs, unchanged originals and one reused wheel. A separate run without `ENTROPY_INSTALL_ROOT` or `APPDIR` passed conversion/cancellation using automatic executable-prefix discovery. The wheel probe now launches explicitly with `--daemon` so restored onboarding cannot steal file-manager focus. Press-to-map observations include the hold delay and are not threshold-to-show acceptance.
- Minimal Ubuntu's dpkg policy excludes ordinary documentation but retains `copyright`. The preview package now additionally preserves the unchanged LICENSE, NOTICE and engine licensing notice in that standard file. Package fixture tests and shell syntax passed before the rebuilt engine-bearing package; an independent streaming audit verified the final notices, all engine hashes, manifest, unchanged tested binary, root ownership and secure directory modes.
- After the copyright fix, all 40 package fixture tests and clean-check shell syntax passed. The real rebuilt package then passed fresh Ubuntu 24.04 container dependency resolution, installation, required-file and GTK-path isolation checks, shared-library resolution, `entropy --version` and removal. This container test starts no GUI or engine; it does not substitute for clean-desktop, visual or native Windows acceptance.
- Added bounded proportional-memory sampling with PID/start-time revalidation and explicit complete/total sample coverage; incomplete reads produce null totals, not partial memory. All six regression tests and isolated GTK/Tauri release micro-samples passed. PSS still measured 104,581 KiB for GTK versus 217,758 KiB for Tauri, with nine complete samples each. Separate attribution located most added footprint in the existing WebKit children. No memory gate was waived and no processing or gesture code changed.
- The shared-clock final-control disposal fix passed six deterministic scheduler tests, frontend type-check/production build and a fresh release hold/cancellation/two-file XDND smoke. The clock-fix checkpoint package at `/tmp/entropy-tauri-package.CQzeRe/packages-current-clock/entropy-tauri_0.2.0_amd64.deb` is 375,583,076 bytes, SHA-256 `5fad77f1c5b0aecb9549e367e95e96f59c7dd7f4c59b86e15a4d14729fb16c2a`. Independent streaming audit matched its tested release binary, all 3,778 engine hashes, manifest, licensing notices, ownership, directory modes and GTK path isolation. This checkpoint precedes the later Copy-offer authorization fix. The clean-container result above belongs to the preceding copyright-fix package; it is not claimed as an install of this artifact.
- The expanded private-display `--dialogs` probe passed metadata prefill/edit/clear/discard, batch image forms and pixel comparisons, qpdf-validated PDF rotation/splitting, ffprobe-validated MP3/video trim and bitrate, decoded frame extraction, ZIP inspection and protected destination collisions. These results cover reachable generic prompt variants, not every input codec or native Windows.
- A pre-existing M4A recognition defect was observed: `infer` reports `audio/m4a`, but `mime_to_kind` omits that MIME alias and produces Unknown, so no Trim wedge is offered. The same omission and `infer` 0.22.0 are present in `bd29bbc7`. Core detection was left unchanged under the migration boundary; the live audio-form scenarios use supported MP3 inputs and do not claim M4A acceptance.
- Real category tests passed rapid wedge selection, Shift/Ctrl/Alt swaps, selector-press cancellation and drag modifier taps, with outputs proving the chosen operation rather than animation state. Modifier swaps use an atomic X server grab, not retry masking.
- The hostile XDND probe reproduced an accepting Copy status for a Move-only source. The desktop target now bounds `XdndActionList` reads to 16 atoms, validates type/format/completeness and requires Copy support before preview/acceptance and again at drop. A missing action list permits only proposed Copy; proposed Move still works when the list includes Copy. Revoked permission produces a proper failed `XdndFinished`, not a silent drop.
- After the final authorization/acknowledgement edit: scoped Rust formatting, warnings-denied all-target Clippy for desktop/GTK/Tauri, nine focused XDND tests, native build and the full private-display category/security/real-Dolphin-drop command passed. Controls covered Copy without an action list and Move proposed with Copy support. Refusals covered remote/mixed URIs, symlinks including ancestors, missing files, FIFO/socket/device, text offers, file swaps, permission revocation, Move/Link-only and missing/empty/unknown/wrong-type/8-bit/16-bit/oversized action lists. No gesture FSM or processing code changed.
- The secure release build also passed real Dolphin drop and the complete hostile XDND probe. Its package `/tmp/entropy-tauri-package.CQzeRe/packages-copy-only/entropy-tauri_0.2.0_amd64.deb` is 375,612,784 bytes, SHA-256 `f3041d71fa04d4ed5d63c7f81db0bf6810df4da4ac4c066708fa174f605606f7`. Streaming audit independently matched the release binary, all engine hashes, manifest, notices, modes and ownership. This exact package passed a fresh Ubuntu 24.04 container install, GTK-path isolation, shared-library resolution, version and removal check. Host GTK remains untouched; a real clean desktop, human visuals and native Windows remain unaccepted.
- Opt-in frame instrumentation passed default-feature check, diagnostics warnings-denied Linux/Windows GNU Clippy, exclusive-output preservation and the private-display native probe. While the actual wheel stayed visible, three samples held requests/callbacks at 23 with pending=0; real pointer movement raised both to 55, then three further samples stayed fixed with pending=0. Releasing the modifier produced a decoded JPEG and preserved the PNG hash. The feature and output environment are both required; normal builds retain their event permissions and contain no diagnostic timer or instrumentation. GNU compilation is not native Windows runtime acceptance.

### Captured checks in this round

- `npm --prefix crates/entropy-tauri/ui run build`: TypeScript 7 check and Vite production build passed.
- `cargo check --locked --workspace --all-targets`: passed.
- `cargo clippy --locked --workspace --all-targets -- -D warnings`: passed.
- Workspace tests under private Xvfb/session bus: 632 passed, 18 ignored, zero failures.
- `cargo check --locked -p entropy-tauri --target x86_64-pc-windows-gnu`: passed.
- `cargo clippy --locked -p entropy-tauri --target x86_64-pc-windows-gnu -- -D warnings`: passed.
- Bundled-frontend private-display smoke: native tray registration, Open maps main, Quit exits cleanly.
- Settings accessibility smoke: Save/Cancel/Reset, per-kind WebP visibility persistence, discard on native window close and native output-folder cancellation passed. Tests used a private display and bus; no pixels were inspected.
- Real Dolphin Shift-hold/release converted a PNG fixture to WebP. Pillow reopened the output; the source SHA-256 was unchanged. The latest single 458.54 ms press-to-map sample includes the 350 ms hold delay and is not threshold-to-visible acceptance.
- Nine bundled-engine real-media operations reopened with FFprobe and retained the source digest: WebM, Opus, AIFF, WMA, AAC, MOV, AVI, WMV and trimming.
- Native cancellation smoke passed for short tap, center release, Escape and window close while Shift remained held. No additional output or source change occurred; subsequent shows reused the native wheel XID. Each case reselects files because Dolphin itself clears selection on Escape.
- Frontend readiness handshake passed the real Dolphin smoke and Windows GNU-target warnings-denied Clippy. Rapid motion across wedges/outside/to-center and a second modifier cancelled without output or source changes. This does not establish visual rendering, frame rate or native Windows runtime acceptance.
- After shared fractional-DPI mapping changes: workspace check/Clippy passed, 634 workspace tests passed with 18 ignored, and Windows GNU-target warnings-denied Clippy passed. Placement/hit-testing covers scales 1, 1.25, 1.5, 1.75 and 2, including negative monitor origins.
- Real Dolphin XDND converted both selected image fixtures. Pillow decoded both outputs; both input SHA-256 digests remained unchanged; the existing wheel XID was reused. The private harness explicitly enables accessibility before launching Dolphin and moves again after native ownership/target mapping; no gesture-state-machine changes were made.
- Retained GTK runtime smoke: `wheel::tests::wheel_gtk_pointer_matches_rendered_wedges` passed with `GDK_SCALE=2` on a private Xvfb display without a window manager. This drove real pointer events; no captures or visual inspection were performed.

The native smoke used `--features custom-protocol` and
`--config 'profile.dev.package.entropy-engine.opt-level=2'`. With the entire engine
unoptimized, the 30-second smoke deadline was exceeded while Quit waited for
bundle validation. A debugger showed the worker still hashing bundle entries,
not deadlocked. Verification logic was not weakened. Shutdown now drains workers
off the main thread, keeping its event loop available.

The repository filesystem filled during the first workspace-test build. Existing
artifacts were not deleted: validation continued with
`CARGO_TARGET_DIR=/tmp/entropy-tauri-validation.E6R7mN`, debug information disabled
and incremental compilation disabled. No installed binary, user service or live
desktop was replaced. No screenshot, recording or pixel inspection was performed.

### Additional wheel and processing checks

- Three native wheel regressions pass: cursor-centered placement at scales 1/2,
  overflow mapping and displayed slice centers for every supported wedge count.
- The wheel uses the shared magnetic `Seg`, hides disabled categories, displays
  saved modifier assignments, and applies saved accent/theme/motion preferences.
- The opt-in real media suite passed against `/opt/entropy/usr`: WebM, Opus, AIFF,
  WMA, AAC, MOV, AVI, WMV and trimming. Each output was reopened directly with the
  verified FFprobe executable and the source BLAKE3 digest
  remained unchanged. This is representative processing proof, not every-format
  migration acceptance.
- Expanded `media_real` passed (1 test, 8.47 s): MP4, MKV, GIF and MP3 video plus MP3, WAV, FLAC, OGG and AAC audio, alongside the existing nine cases.
- Native `--convert-kinds` passed ten routes with all source hashes unchanged: MP4→MP3 (independent ffprobe), MP3→FLAC, PNG→TIFF/BMP (exact pixels), PNG→PDF (qpdf), PDF→TXT (ordered pages), TXT→HTML, CSV→TSV, SRT→VTT and ZIP→TAR (bytes). This is Linux native proof only; no native Windows run is claimed.
- Known limit (preserved by user decision): a mixed PNG+PDF selection offers JPG but fails with `UnsupportedOperation`. Source audit (not runtime for GTK): `core/capabilities.rs` 645-662/2049-2064 offers a per-file intersection, while `registry.rs` 67-97 requires one backend for all inputs and Image/Pdf reject heterogeneous input; GTK `app.rs` 1469-1500 and Tauri `actions.rs` 156-180 build the same single-job options. The planned `--convert-mixed` keeps the failing repro; `--convert-kinds` covers the ten working routes. Full conversion acceptance stays BLOCKED and the checklist stays at 11 open.

Reproduce the real media check with:

```bash
ENTROPY_MEDIA_TEST_BUNDLE=/opt/entropy/usr \
CARGO_TARGET_DIR=/tmp/entropy-tauri-validation.E6R7mN \
CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 \
cargo test --locked -p entropy-engine --test media_real \
  --config 'profile.test.package.entropy-engine.opt-level=2' -- --ignored --nocapture
```
- The private-display metadata-family probe passed JPEG EXIF lossless scan/pixel preservation; resolution-bearing TIFF pixel/compression preservation; JPEG batch per-file metadata preservation; UTF-16 PDF author prefill, qpdf validation and Poppler selectable-text preservation; and MP3/FLAC/MP4 encoded-stream preservation with independent ffprobe tags. Reopen and subsequent image/PDF clearing passed; BMP omitted unsupported metadata editing.
- The expanded corpus exposed a shared engine limitation: a valid TIFF lacking XResolution fails metadata writing. Resolution-bearing TIFF passed; no claim is made for the failing variant. Audio/video fields still open empty, so existing values cannot be cleared in that UI; retained GTK uses the same empty-prefill behavior. These gaps and M4A detection remain explicit, with processing logic unchanged.
- The release-only native map probe passed three first/warm Tauri shows, Escape cancellation, unchanged original and one XID reused. The installed GTK comparison failed to show a wheel on the private display after tray registration, warmup and independently verified local selection. No baseline, first-paint, under-50-ms or GTK non-regression claim is substituted.
- Expanded native settings checks passed after fixing per-character numeric rewriting and comparing shortcut-map entries independently of Rust HashMap serialization order. Real-key edits persist hold delay 300 ms and drag hover 275 ms, enforce all five numeric ranges and slider steps, preserve old/unknown shortcut bindings and unrelated hidden actions, and reset every core default without losing onboarding. AT-SPI font attributes changed with saved heading/body choices; this is not visual approval. Default-dark contrast rejection remains unchanged and explicit.
- The combined private-display `smoke-tauri.py --check-settings --check-native-pickers` passed in 98.64 seconds: all six settings pages, native colour cancellation/acceptance, valid Light/Dark/System persistence, exact General-heading text-colour attributes, output-folder cancellation and positive `ünï pick 東京 folder` selection, Save/reopen/restore, Reset and tray Quit. The folder probe selects the populated native accessible rather than the empty same-name portal proxy. The read-only bounded desktop-status row reports the reachable X11 accessibility bus Active. Native picker ownership suppresses local wheel/repeat/cancel shortcuts until the picker completes; both picker-slot regression tests and Linux/Windows GNU warnings-denied Clippy passed. GTK's unused activation/sticky settings remain stored but intentionally unavailable; human visuals and native Windows runtime are not accepted.
