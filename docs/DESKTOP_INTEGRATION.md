# Linux Desktop Drag-and-Drop & Radial Wheel Integration Investigation

## 1. Executive Summary & Host Context

Entropy's original concept proposed triggering contextual radial wheels directly across the desktop or third-party file managers (such as KDE Dolphin) by dragging files while holding a modifier key (`Shift`, `Ctrl`, or `Alt`).

This document records the empirical protocol investigation, architectural constraints, observed host environment, and desktop integration path evaluated for the workstation:
- **Operating System**: Linux 7.0.0-38-generic (x86_64) (observed via host commands)
- **Desktop Environment**: KDE Plasma 5.27.11 (KF5 legacy stack / Qt 5.15) (observed via host commands)
- **Window Manager / Compositor**: KWin 5.27.11 (observed via host commands)
- **File Manager**: Dolphin 23.08.5 (observed via host commands)
- **Active Display Session**: X11 (`DISPLAY=:0`, `XDG_SESSION_TYPE=x11`) (observed via host environment)
- **Untested Status**: Native Wayland sessions (`XDG_SESSION_TYPE=wayland`) were not the active host session during testing and remain explicitly unverified for live compositor-level drag snooping.

### Feasibility Gate & Outcome Evaluation

A feasibility investigation evaluated whether an unprivileged background or standalone application can detect arbitrary file drags originating inside KDE Dolphin over the desktop or other windows.

**Gate Result**:
- **Outcome A (Arbitrary Global Drag Interception)**: **REJECTED / INFEASIBLE**. While global pointer monitoring or X11 event eavesdropping may be technically attempted via low-level primitives (such as `XQueryPointer` or `XRecord`), there is no supported or safe portable integration across modern Linux desktop environments. Furthermore, unsafe input snooping violates desktop security policies and is strictly prohibited by Entropy's product constraints. In Wayland, compositor isolation prevents unprivileged clients from snooping cross-window drag state entirely by design.
- **Outcome B (Native Selection Action Fallback)**: **ACCEPTED & IMPLEMENTED (Runtime Verification Pending)**. Native Dolphin selection action via KIO ServiceMenu (`~/.local/share/kio/servicemenus/entropy.desktop` and legacy `~/.local/share/kservices5/ServiceMenus/entropy.desktop`) triggers a lightweight, frameless, preselected radial overlay window (`entropy --overlay --wheel <category> -- <paths...>`). Inside Entropy's own surfaces, standard GTK4 drag-and-drop handles `Shift`, `Ctrl`, and `Alt` natively. Note: Implementation is complete, but end-to-end runtime verification remains pending until orchestrator verification completes.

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
- **Protocol & API Scope**: The XDND protocol uses client messages (`XdndEnter`, `XdndPosition`, `XdndStatus`, `XdndLeave`, `XdndDrop`) sent between the drag source window and the target X11 window beneath the pointer.
- **Limitation**: While an X11 client can query pointer state or hook events via legacy X11 APIs, there is no supported, safe, or portable integration across Linux desktops. Unsafe input snooping and eavesdropping are explicitly prohibited by project security and architecture constraints. Such techniques fail completely under Wayland, violate compositor isolation boundaries, and fail in sandboxed environments.
---

## 3. Supported Architecture: Native Fallback Integration (Outcome B)

Entropy implements a strictly truthful, robust fallback architecture that preserves all data integrity, processing core isolation, and user ergonomics without bypassing security restrictions.

```
┌────────────────────────────────────────────────────────────────────────┐
│                 KDE DOLPHIN FILE MANAGER (23.08.5)                     │
│                                                                        │
│  User selects files -> Right-click Context Menu                        │
│    └─ "Entropy (Native Action Fallback)"                               │
│         ├─ "Convert (Native Action Fallback)"                          │
│         ├─ "Processing Tools (Native Action Fallback)"                 │
│         └─ "File Actions (Native Action Fallback)"                     │
└──────────────────────────────────┬─────────────────────────────────────┘
                                   │
                                   │ Launches: entropy --overlay --wheel <cat> -- %F
                                   ▼
┌────────────────────────────────────────────────────────────────────────┐
│                 ENTROPY PRESELECTED RADIAL OVERLAY                     │
│ ┌────────────────────────────────────────────────────────────────────┐ │
│ │               Frameless, Translucent Overlay Window                │ │
│ │                                                                    │ │
│ │  • Binds directly to selected file paths                           │ │
│ │  • Displays contextual radial wheel immediately                    │ │
│ │  • Category Switchable via keyboard modifiers:                     │ │
│ │      - Shift -> Conversion (WebP, AVIF, PNG, JPEG, PDF, etc.)      │ │
│ │      - Ctrl  -> Processing Tools (Compress, Resize, Crop, etc.)    │ │
│ │      - Alt   -> File Actions (Duplicate, Copy Path, Move, etc.)    │ │
│ │  • Wedge Selection: Mouse click or keyboard arrow + Enter          │ │
│ │  • Dismissal: Escape key or focus loss safely destroys overlay     │ │
│ │  • Execution: Dispatches non-blocking async Job to ProcessingCore  │ │
│ └────────────────────────────────────────────────────────────────────┘ │
└──────────────────────────────────┬─────────────────────────────────────┘
                                   │
                                   ▼
┌────────────────────────────────────────────────────────────────────────┐
│                      PROCESSING CORE / ADAPTER                         │
│  • entropy-core: Capability registry, transaction validation           │
│  • entropy-engine: FFmpeg, QPDF, Ghostscript, Oxipng, BLAKE3           │
│  • Desktop Notifications on job completion                             │
└────────────────────────────────────────────────────────────────────────┘
```

### Architecture Boundaries

1. **Core Domain (`entropy-core`)**: Platform-independent capability matrix, operation definitions, validation rules, and configuration models. Completely decoupled from UI and IPC.
2. **Engine Runner (`entropy-engine`)**: Manages process execution of bundled engines (FFmpeg, QPDF, etc.) with absolute paths. Never searches `PATH`.
3. **Application & Overlay Controller (`entropy-app`)**:
   - `overlay.rs`: Builds the dedicated frameless radial overlay window with no main window chrome.
   - `wheel.rs`: Unified radial wheel rendering and interaction component used by both the main window and overlay.
   - `platform.rs`: Desktop integration installer managing Dolphin ServiceMenus and Nautilus scripts.

---

## 4. Installation, Usage, and Verification Commands

*(Implementation complete; end-to-end runtime verification by the orchestrator is pending.)*

### 4.1 Installing the ServiceMenu Fallback

Entropy includes an automated installer for desktop integration:

```bash
# Install native Dolphin ServiceMenus and GNOME Nautilus scripts
entropy --install-service-menus
```

This writes the desktop service action definitions to:
- `~/.local/share/kio/servicemenus/entropy.desktop` (KDE Plasma 5 & 6 standard)
- `~/.local/share/kservices5/ServiceMenus/entropy.desktop` (KDE Plasma 5 fallback)

And notifies the KDE system configuration cache:
```bash
kbuildsycoca5 --noincremental
```

### 4.2 Manual Verification Commands (Pending Runtime Verification)
To verify the overlay directly from the terminal with test files:

```bash
# 1. Test Conversion Wheel Overlay (Shift equivalent)
entropy --overlay --wheel conversion -- /path/to/image1.png /path/to/image2.jpg

# 2. Test Processing Tools Overlay (Ctrl equivalent)
entropy --overlay --wheel tools -- /path/to/document.pdf

# 3. Test File Actions Overlay (Alt equivalent)
entropy --overlay --wheel actions -- /path/to/file.txt
```

### 4.3 Verifying ServiceMenu Registration in Dolphin (Pending Runtime Verification)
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
