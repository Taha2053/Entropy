# Desktop Trigger Manual Verification

Entropy's global selection and drag triggers are X11-only. Wayland intentionally disables them; the tray, Dolphin ServiceMenu, and in-application wheel remain available.

## Prerequisites

1. Install the verified AppDir with `python3 scripts/install-user.py --appdir dist-native/io.entropy.Entropy.AppDir` or build `cargo build --bin entropy` for development.
2. In Dolphin, enable accessibility only if testing the optional selection-hold trigger; the drag destination does not depend on AT-SPI.
3. Ensure the session is X11: `echo "$XDG_SESSION_TYPE"` must print `x11`.
4. Start the installed daemon with `~/.local/share/entropy/app/AppRun --daemon` (or `target/debug/entropy --daemon` for development).
5. Confirm the tray reports **Global wheel triggers active**.

The daemon never reads `/dev/input`, requires no root access, and does not use clipboard contents. It observes modifier/button state through X11 and resolves selected files through AT-SPI only while a Dolphin window is active.

## Selection-hold gestures

Use disposable local files and keep Dolphin focused.

| Scenario | Gesture | Expected result |
|---|---|---|
| Conversion | Select a file, hold **Shift** past the configured threshold | Conversion wheel opens at the pointer |
| Tools | Select a file, hold **Ctrl** without pressing another key | Tools wheel opens at the pointer |
| Actions | Select a file, hold **Alt** | File-actions wheel opens at the pointer |
| Short tap | Press and release the modifier before the threshold | No wheel and no action |
| Shortcut cancellation | Press **Ctrl+C**, **Ctrl+V**, or another chord | No wheel and the Dolphin shortcut remains usable |
| No selection | Hold a configured modifier with nothing selected | No wheel |
| Virtual location | Use Search, Trash, Recent, or a remote URL and hold a modifier | No wheel; Entropy must not infer a local path |
| Split view | Open Dolphin split view, select different items in each pane, place the pointer over one pane, then hold a modifier | Only the pane under the pointer supplies paths |
| Cancel | Move into the wheel's neutral center or press **Escape** | Wheel closes without executing |

Before and after any processing action, compare the source hash (`sha256sum FILE`). The source must remain unchanged. Validate generated output independently with the appropriate format validator.

## Drag-and-drop trigger

Use disposable local fixtures. Record source hashes before the first drag.

1. Begin dragging one or more local files or directories in Dolphin.
2. Continue moving after Dolphin starts the drag. Entropy's wheel must appear centered at the pointer; there is no permanent drop window to find first.
3. Optionally tap **Shift**, **Ctrl**, or **Alt** while still holding button 1 to switch to Conversion, Tools, or File Actions.
4. Move over a supported wedge and release button 1.

| Scenario | Expected result |
|---|---|
| Idle daemon | No Entropy window is mapped |
| Single image, top Conversion wedge | Converted output appears beside the source with auto-rename on collision |
| Directory, **Ctrl**, Create Archive wedge | A valid archive is created and opens in an independent archive validator |
| Multiple compatible files | Every input is processed; one invalid item rejects the entire drop transaction |
| **Alt**, Duplicate wedge | A collision-free copy is created beside the source |
| Neutral center or outside the ring | No action; the wheel unmaps |
| **Escape** or drag cancellation | The wheel unmaps and no action runs |
| Local symlink, missing path, device, FIFO, or socket | The entire transaction is rejected |
| Remote or non-`file://` URI | The entire transaction is rejected |

Protocol and safety expectations:

- The transient destination advertises XDND v5 and accepts only `text/uri-list`.
- Every successful `XdndStatus` and `XdndFinished` response advertises `XdndActionCopy`; Move and Link are never negotiated.
- Filesystem work runs outside the GTK thread.
- Sources remain unchanged unless the user explicitly chooses the Move file action.
- Outputs are staged or created without overwriting an existing path.
- The target and visual wheel unmap after Drop, Leave, Escape, rejection, source cancellation, or daemon pause.
- On Wayland, no global drop target is advertised; use the ServiceMenu or in-application fallback.

## Automated nested-session checks

Complete XDND destination, action execution, fail-safe, and real-Dolphin smoke:

```bash
python3 scripts/test-xdnd-drag-nested.py
```

The script starts a private Xvfb display, D-Bus session, AT-SPI bus, real Entropy daemon, deterministic XDND source, and real Dolphin. It verifies idle invisibility, target-map latency, pointer centering, Copy-only negotiation, category switching, conversion, duplicate, multi-file and directory processing, source hashes, independent ZIP validation, rejection cases, cancellation cleanup, and a real Dolphin drag driven by `xdotool`.

Selection-hold checks:

```bash
dbus-run-session -- python3 scripts/test-desktop-trigger-nested.py
```

The selection script covers select-hold, short-tap cancellation, Ctrl+C cancellation, virtual-search fail-safe, and split-view pointer routing. On the recorded Qt 5 Dolphin/Xvfb environment, the AT-SPI bridge exposes the selected table but reports an empty location-toolbar container to Entropy's direct D-Bus client. Selection resolution therefore fails closed and the success/split-view scenarios do not complete. This limitation does not apply to the XDND destination test above.

## ServiceMenu fallback

Install integrations as part of the native user install:

```bash
python3 scripts/install-user.py --appdir dist-native/io.entropy.Entropy.AppDir
```

For a development binary only, run `target/debug/entropy --install-service-menus`.

In Dolphin, select local files and open **Actions → Entropy**. The overlay receives explicit paths from Dolphin and does not depend on AT-SPI selection resolution.

Direct overlay smoke commands:

```bash
target/debug/entropy --overlay --wheel conversion -- /absolute/path/image.png
target/debug/entropy --overlay --wheel tools -- /absolute/path/document.pdf
target/debug/entropy --overlay --wheel actions -- /absolute/path/file.txt
```

## Diagnostic evidence

Capture daemon output without including private filenames in public reports:

```bash
target/debug/entropy --daemon 2>&1 | tee /tmp/entropy-daemon.log
```

Record session type, Dolphin version, desktop environment, whether accessibility was enabled, the exact gesture, and whether the tray showed active, paused, accessibility-unavailable, or Wayland-unavailable state.
