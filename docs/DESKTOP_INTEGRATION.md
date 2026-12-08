# Linux Desktop Drag-and-Drop & Radial Wheel Integration Investigation

## 1. Executive Summary & Host Context

Entropy's original concept proposed triggering contextual radial wheels directly across the desktop or third-party file managers (such as KDE Dolphin) by dragging files while holding a modifier key (`Shift`, `Ctrl`, or `Alt`).

This document records the empirical protocol investigation, architectural constraints, observed host environment, and desktop integration path evaluated for the workstation:
- **Operating System**: Linux 7.0.0-38-generic (x86_64) (observed via host commands)
- **Desktop Environment**: KDE Plasma 5.27.11 (KF5 legacy stack / Qt 5.15) (observed via host commands)
- **Window Manager / Compositor**: KWin 5.27.11 (observed via host commands)
- **File Manager**: Dolphin 23.08.5 (observed via host commands)
- **Active Display Session**: X11 (`DISPLAY=:0`, `XDG_SESSION_TYPE=x11`) (observed via host environment)
- **Wayland Status**: Global drag and selection-hold triggers are disabled because the compositor does not expose equivalent cross-client targeting or absolute overlay positioning. Explicit file-manager actions remain supported.

### Feasibility result

The original passive XDND observer was rejected: Dolphin transfers
`text/uri-list` only to the registered destination under the pointer. The X11
implementation therefore becomes a real destination. XFixes reports
`XdndSelection` ownership, button-1 motion confirms the drag, and Entropy maps
an override-redirect `XdndAware` v5 window under the cursor before Dolphin
resolves its target. The destination accepts `text/uri-list`, responds with
Copy only, and reads the payload from the resulting XDND transaction.

KIO ServiceMenu and Nautilus actions remain explicit-path fallbacks, especially
on Wayland.

---

## 2. Technical Evaluation of IPC & Compositor Mechanisms

An exhaustive review of Linux desktop subsystems reveals why arbitrary Dolphin drag interception cannot be legitimately achieved by a third-party application:

### 2.1 KWin Scripting API
- **Protocol & API Scope**: KWin provides ECMAScript-based scripting via the `org.kde.KWin` D-Bus interface. The KWin scripting API exposes window management primitives: window listing, virtual desktop switching, geometry changes, minimization, tiling, and window state signals (`clientAdded`, `clientActivated`, `windowMoved`).
- **Limitation**: KWin scripts have **no access** to raw input devices, pointer drag-and-drop payloads, MIME data, or global modifier bitmasks during an active DND grab. The compositor's internal `DragAndDrop` and `WaylandServer` classes do not expose JavaScript bindings or D-Bus signals for in-flight drag payload inspection to prevent unprivileged keystroke/pointer logging.

### 2.2 Plasma Applets (Plasma Drop Zones)
- **Protocol & API Scope**: Plasma applets (plasmoids) written in QML/C++ can declare drop areas (`DropArea`) on the Plasma desktop panel or desktop containment surface.
- **Limitation**: A plasmoid only receives drag enter, drag position, and drop events when the pointer moves **directly over the plasmoid's own rendered bounding geometry**. It receives zero notification when a user drags files within Dolphin or over other application windows.

### 2.3 Dolphin D-Bus & Application IPC
- **Protocol & API Scope**: Dolphin exposes D-Bus methods under `org.kde.dolphin`. However, its interfaces are limited to session control (opening new tabs or windows via `org.freedesktop.Application` or Dolphin-specific remote interfaces).
- **Limitation**: Dolphin does not emit global D-Bus signals when a user initiates a drag gesture (`QDrag::start()`), nor does it broadcast the MIME payload, selected URIs, or active keyboard modifiers to external D-Bus listeners. Drag-and-drop lifecycle is entirely encapsulated within Qt's internal drag manager.

### 2.4 XDG Desktop Portals (`org.freedesktop.portal.*`)
- **Protocol & API Scope**: Flatpak and desktop portals provide mediated sandbox boundary crossings: `org.freedesktop.portal.FileChooser`, `org.freedesktop.portal.GlobalShortcuts`, and `org.freedesktop.portal.ScreenCast`.
- **Limitation**: The GlobalShortcuts portal specifically requires user approval for explicit hotkeys and explicitly forbids continuous background pointer or modifier snooping. There is **no** portal specification or draft for global drag payload observation (`org.freedesktop.portal.DragMonitor` does not exist).

### 2.5 Wayland Data Device Protocol (`wl_data_device`)
- **Protocol & API Scope**: In Wayland, drag-and-drop is mediated strictly by `wl_data_device` and `wl_data_source`.
- **Limitation**: The compositor dispatches `wl_data_device.enter` and `wl_data_device.motion` **exclusively** to the Wayland surface currently under the cursor. Surfaces belonging to other clients receive zero events. Furthermore, global coordinates are withheld from client surfaces, and unprivileged clients cannot create arbitrary global override-redirect overlays without privileged protocol extensions (`zwlr_layer_shell_v1`), which standard user applications cannot unilaterally bind without compositor authorization.

### 2.6 X11 XDND Protocol (X Drag and Drop)
- **Protocol & API Scope**: XDND uses `XdndEnter`, `XdndPosition`, `XdndStatus`, `XdndLeave`, and `XdndDrop` client messages between a drag source and the registered target window beneath the pointer.
- **Decision**: Passive observation cannot receive Dolphin's selection. Entropy uses XFixes only to detect `XdndSelection` owner changes, then maps a real override-redirect target after button-1 motion crosses the configured threshold. It requests only `text/uri-list`, derives hover from `XdndPosition`, and advertises `XdndActionCopy` in every status and finished reply.
---

## 3. Supported Architecture

### X11 drag path

1. The windowless tray daemon is idle until XFixes reports a new
   `XdndSelection` owner.
2. Button-1 state and pointer motion confirm a drag. After the configured
   hover delay, Entropy maps an override-redirect XDND v5 target centered under
   the cursor.
3. Dolphin sends `XdndEnter` and `XdndPosition`. Entropy accepts only
   `text/uri-list`, sends Copy-only status, polls only modifier/button state,
   and switches wheel category on Shift, Ctrl, or Alt.
4. On drop, Entropy converts the selection, rejects the whole transaction
   unless every URI is a local regular file or directory with no symlink in
   its path, and maps the pointer position to a wedge.
5. A valid wedge dispatches through the normal action handler off the UI
   thread. The overlay unmaps on drop, leave, Escape, source cancel,
   rejection, or daemon failure.

### Explicit file-manager path

Dolphin's **Actions → Entropy** menu launches
`entropy --overlay --wheel <category> -- %F`. The daemon forwards the explicit
paths to the wheel, which supports modifier category switching and executes
through the same action handler. This path does not depend on the global X11
trigger.

### Architecture Boundaries

1. **Core Domain (`entropy-core`)**: Platform-independent capability matrix, operation definitions, validation rules, wheel catalog and configuration models. Completely decoupled from UI and IPC.
2. **Engine Runner (`entropy-engine`)**: Manages process execution of bundled engines (FFmpeg, QPDF, etc.) with absolute paths. Never searches `PATH`.
3. **Desktop adapters (`entropy-desktop`)**:
   - `desktop_trigger/`: XFixes drag detection, state sampling, XDND destination, URI/path validation, and cleanup.
   - `platform.rs`: Stable launcher resolution, autostart, Dolphin ServiceMenus, and Nautilus scripts.
   - `launch.rs`: command-line parsing (`--daemon`, `--settings`, `--onboarding`, `--overlay`, `--install-service-menus`).
4. **Presentation (`entropy-tauri`)**: the wheel window (created once at startup and kept hidden), tray, settings and tool windows; geometry and category switching come from the shared wheel catalog.

---

## 4. Installation, Usage, and Verification Commands

### 4.1 Installation

Install the package (`sudo apt install ./entropy-tauri_*_amd64.deb`) and start the daemon:

```bash
entropy-tauri --daemon
```

The daemon writes the user's Dolphin and Nautilus integrations on first start:

- `~/.local/share/kio/servicemenus/entropy.desktop`
- `~/.local/share/kservices5/ServiceMenus/entropy.desktop`
- `~/.local/share/nautilus/scripts/Entropy`

For an uninstalled development binary only:

```bash
ENTROPY_INSTALL_ROOT=/absolute/path/to/bundle target/debug/entropy --install-service-menus
```

### 4.2 Manual overlay verification
To verify the overlay directly from the terminal with test files:

```bash
# 1. Test Conversion Wheel Overlay (Shift equivalent)
entropy-tauri --overlay --wheel conversion -- /path/to/image1.png /path/to/image2.jpg

# 2. Test Processing Tools Overlay (Ctrl equivalent)
entropy-tauri --overlay --wheel tools -- /path/to/document.pdf

# 3. Test File Actions Overlay (Alt equivalent)
entropy-tauri --overlay --wheel actions -- /path/to/file.txt
```

### 4.3 Verifying ServiceMenu registration in Dolphin
```bash
# Inspect installed ServiceMenu file
cat ~/.local/share/kio/servicemenus/entropy.desktop

# Verify Dolphin recognizes the mime type handler
kmimetypefinder5 /path/to/test.png
```

---

## 5. Official References & Primary Sources

1. **KDE KIO ServiceMenus Documentation**:
   - https://develop.kde.org/docs/apps/dolphin/service-menus/
2. **KWin Scripting API Reference**:
   - https://develop.kde.org/docs/plasma/kwin/
3. **Wayland Data Device Protocol (`wl_data_device`)**:
   - https://wayland.freedesktop.org/docs/html/apa.html#protocol-spec-wl_data_device
4. **Wayland Shell Surface Positioning (`xdg_shell`)**:
   - https://wayland.app/protocols/xdg-shell
5. **X11 X Drag and Drop (XDND) Specification**:
   - https://freedesktop.org/wiki/Specifications/XDND/
6. **XDG Desktop Portals Specification**:
   - https://flatpak.github.io/xdg-desktop-portal/
