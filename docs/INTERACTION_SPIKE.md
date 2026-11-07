# Entropy Bare-Modifier Radial Wheel Feasibility Spike

## TL;DR

1. **Phase 2 is NO-GO and must be skipped:** stock Dolphin 23.08.5 exposes no supported, zero-side-effect source that continuously provides exact selected URLs for a bare-modifier trigger.
2. KIO ServiceMenus provide exact `%F`/`%U` selections, but only after an explicit context-menu action; they cannot implement select → hold modifier → wheel.
3. AT-SPI safely exposes selected visual items and screen rectangles, but not canonical URLs; filename/path reconstruction fails for split views, search, tags, recent, remote KIO URLs, and potentially elided labels.
4. Synthetic Copy is rejected: a safe isolated Xvfb probe failed to obtain a URI list, while a live-session probe was intentionally not run because X11 clipboard ownership, Klipper history, and pending Cut state cannot all be restored.
5. `XQueryPointer` safely observed X11 modifier/button masks and cursor position; 16 ms polling used 0.291% of one CPU core in a measured 2.004 s run. It does not solve selection or other-key cancellation.
6. Dolphin D-Bus, KWin scripting, XDG portals, XDND, KFileItemAction, KIO DND, and Dolphin VCS plugins expose no suitable continuous selection-and-geometry contract.
7. No daemon, input observer, autostart entry, tray integration, or signature-interaction code should be implemented from this evidence; the existing ServiceMenu and in-app paths remain the safe fallback.
8. A future GO requires a supported file-manager API/extension that emits exact selected URLs plus item geometry without clipboard mutation or global key capture; native Wayland also needs compositor-supported activation and placement.

## 1. Scope, Constraints, and Decision

This spike evaluates one interaction on the current workstation:

```text
select one or more items in Dolphin
→ hold bare Shift / Ctrl / Alt for a threshold
→ show the corresponding radial wheel around the item or cursor
→ move to a wedge
→ release the modifier to execute
```

Required behavior:

- `Shift` → Conversion, `Ctrl` → Processing Tools, `Alt` → File Actions.
- Default threshold: approximately 350 ms, configurable.
- A short tap does nothing.
- A mouse-button press or another key during the threshold cancels activation.
- Release after the wheel appears executes the highlighted wedge.
- Release over the center/outside ring, focus loss, or `Escape` cancels.
- A second modifier switches categories while the wheel remains open.
- No root, `/dev/input`, arbitrary keystroke logging/storage, unsafe global grabs, network access, or compositor-security bypass.
- Existing Rust processing engines, settings format, ServiceMenu integration, and in-app drag-and-drop remain intact.

**Decision:** **NO-GO for Phase 2.** Modifier-state detection and X11 placement are individually feasible, but no investigated supported mechanism provides the exact Dolphin selection needed to populate and execute the wheel without unacceptable side effects. The feasibility gate requires the full intersection, not isolated primitives.

This is not a claim that an X11 proof-of-concept cannot be hacked together. It is a finding that the requested production interaction cannot be implemented reliably and safely against stock Dolphin 23.08.5 using the available public interfaces.

## 2. Observed Environment

| Component | Observed value | Evidence |
|---|---|---|
| OS | Ubuntu 24.04.4 LTS, Noble | `/etc/os-release` |
| Kernel | `7.0.0-38-generic`, x86-64 | `uname`, `/proc/version` |
| Session | X11 | `XDG_SESSION_TYPE=x11`, `DISPLAY=:0` |
| Wayland session | Not active | `WAYLAND_DISPLAY` unset; no live Wayland test was performed |
| Desktop | KDE Plasma 5.27.12 | installed package/runtime query |
| Window manager | KWin X11 5.27.11 | `kwin_x11`, package/runtime query |
| File manager | Dolphin 23.08.5 | package/runtime query |
| Qt | 5.15.13 | `libqt5core5t64` package |
| GTK | 4.14.5 | `libgtk-4-1` package |
| libadwaita | 1.5.0 | `libadwaita-1-0` package |
| AT-SPI | 2.52.0 | `at-spi2-core`; private accessibility bus active |
| XInput | 2.1 protocol / libXi 1.8.1 package | `xdpyinfo`, `xinput`, package/header inspection |
| `xdotool` | 3.20160805.1 in repository sysroot | `.sysroot/root/usr/bin/xdotool`; absent from host `PATH` |
| `xclip`, `xsel`, `wl-copy` | Not installed | host and sysroot path/package checks |
| Python Qt binding used by controlled clipboard probe | PyQt5 5.15.10 | `/usr/lib/python3/dist-packages/PyQt5` |
| Accessibility state | Active in the tested Dolphin processes | `QT_ACCESSIBILITY=1`; Dolphin applications present on `org.a11y.Bus` |

Representative inventory command:

```bash
printf '%s\n' '=== SESSION ==='
printf 'XDG_SESSION_TYPE=%s\nXDG_CURRENT_DESKTOP=%s\nDISPLAY=%s\nWAYLAND_DISPLAY=%s\n' \
  "$XDG_SESSION_TYPE" "$XDG_CURRENT_DESKTOP" "$DISPLAY" "${WAYLAND_DISPLAY-}"
uname -a
plasmashell --version
kwin_x11 --version
dolphin --version
pkg-config --modversion gtk4 libadwaita-1
```

Observed session values:

```text
XDG_SESSION_TYPE=x11
XDG_CURRENT_DESKTOP=KDE
DISPLAY=:0
WAYLAND_DISPLAY=
plasmashell 5.27.12
kwin 5.27.11
dolphin 23.08.5
gtk4 4.14.5
libadwaita-1 1.5.0
```

All live focus/input experiments were serialized with:

```bash
flock -w 120 /tmp/entropy-phase1-live.lock -c '<experiment>'
```

Temporary probe binaries and source files were removed after use. No Phase 2 implementation files were changed.

## 3. Required Capability Intersection

The signature interaction needs all of these capabilities at the same time:

1. Identify the active Dolphin view or Plasma desktop surface.
2. Obtain every exact selected local path/URL before showing the wheel.
3. Obtain a selected-item rectangle or a trustworthy cursor anchor.
4. Observe bare `Shift`, `Ctrl`, and `Alt` hold/release plus pointer-button state without recording key content.
5. Distinguish a modifier-only hold from ordinary shortcuts.
6. Present and place a non-taskbar, topmost wheel without disrupting the source application.
7. Execute against the same selection that was resolved at activation time.
8. Refuse safely on unsupported sessions, especially native Wayland.

The experiments found working pieces for items 2 **only after a ServiceMenu action**, 3 via AT-SPI/X11, and 4 via X11 polling. No candidate satisfies the entire list for an implicit bare-modifier trigger.

## 4. Selection and Geometry Source Comparison

| Approach | What was tried | Exact method / command | Result | Latency | Side effects | Reliability | Wayland portability |
|---|---|---|---|---:|---|---|---|
| KDE KIO ServiceMenu | Existing Entropy actions and installed KDE contract | `Exec=@ENTROPY_EXEC@ --overlay --wheel <category> -- %F`; KDE field codes `%F`/`%U` | Exact selected paths/URLs are provided when the user invokes the action | Invocation latency not benchmarked in this spike | No clipboard or input mutation | **High for explicit invocation; cannot trigger on bare hold** | Supported by Dolphin because expansion occurs in-process before launching Entropy |
| AT-SPI selected items | Live Dolphin details-view nodes on the active AT-SPI bus | `org.a11y.atspi.Accessible.GetState`; `org.a11y.atspi.Component.GetExtents(0)`; location `Properties.Get(Name)` | Selected UI name, location-bar text, state bits, and rectangle were returned; canonical item URL was absent | 20 cached-node reads: 0.318–2.223 ms, mean 0.549 ms; naive whole-app traversal: 191–217 ms | Read-only; no focus/clipboard change | **Good for visual state/geometry, insufficient for exact URLs** | AT-SPI transport is display-independent, but global screen coordinates/overlay placement are not proven on Wayland |
| AT-SPI name + location reconstruction | Combined selected accessible label with visible location combo text | Read selected cell name plus location-bar accessible name | Works for a simple local folder in a controlled case | Included in traversal costs | Read-only | **Rejected:** ambiguous split panes; wrong for search, tags, recent, trash, remote KIO, symlinks, and possibly elided labels | Does not solve Wayland placement or global modifier observation |
| Synthetic Copy and clipboard read | Dedicated Dolphin and PyQt clipboard owner on isolated Xvfb/isolated D-Bus | Select all; invoke `/dolphin/Dolphin_1/actions/edit_copy`; poll `QClipboard` for `text/uri-list` | Action was enabled and returned, but clipboard remained the sentinel; no URI list within 1 s. A live-session mutation was not attempted because full restoration is impossible | Failed after 1 s | A real-session attempt would replace ownership, alter Klipper history, and can destroy pending Cut state | **Rejected; isolated experiment failed and safe live proof is unavailable** | Cross-client synthesis/background clipboard access are blocked by native Wayland |
| Dolphin public D-Bus | Introspected `org.freedesktop.FileManager1` and Dolphin process services | `gdbus introspect` / `qdbus` on `/org/freedesktop/FileManager1`, `/MainApplication`, `/dolphin/Dolphin_1` | Only `ShowFolders`, `ShowItems`, `ShowItemProperties`, navigation/actions; no selection getter/signal | Not applicable | None | **No result** | Same missing contract |
| KWin D-Bus / scripting | Introspected `/KWin`, `/Scripting`; inspected installed scripts | `qdbus org.kde.KWin`; local scripting examples using `workspace.clientList()` and `frameGeometry` | Top-level window management only; no Dolphin model, selection, or item geometry | Not applicable | None | **No result** | KWin API differs by generation; still no selected-file contract |
| X11 window properties | `_NET_ACTIVE_WINDOW`, `WM_CLASS`, `_NET_WM_PID`, client tree | `xprop`, `xwininfo` | Identifies a Dolphin top-level, not Qt-rendered item views or selection | X server query only | None | **No result for selection** | X11-only |
| KFileItemAction plugin | Inspected `KFileItemAction/Plugin` contract | `actions(const KFileItemListProperties &, QWidget *)` | Receives exact items only while Dolphin constructs a context menu; no persistent hold/geometry hook | Not applicable | None | **Explicit-menu fallback only** | Dolphin/KIO-managed, but does not implement the target interaction |
| KIO DND popup plugin | Inspected installed `kio_dnd` plugin contract | `setup(const KFileItemListProperties &, const QUrl &destination)` | Invoked after a drop to construct a DND popup; not a continuous source | Not applicable | None | **No result** | Not applicable to the target interaction |
| Dolphin VCS plugin | Inspected `libdolphinvcs.so.5` symbols and interface | `KVersionControlPlugin` package symbols | VCS status/repository API only; no arbitrary UI event/view geometry extension | Not applicable | None | **No result** | Not applicable |
| XDND observation | Inspected X11 XDND point-to-point flow | `XdndEnter`, `XdndPosition`, `XdndDrop` protocol analysis | Messages go between source and target under the pointer; no supported observer stream | Not applicable | Global interception would violate constraints | **Rejected** | Wayland data offers are likewise surface-scoped |
| XDG portals | Introspected KDE portal backend | `gdbus introspect ... /org/freedesktop/portal/desktop` | GlobalShortcuts handles consented discrete shortcuts; no selection, drag, or bare-modifier state portal | Not applicable | None | **No result** | Portal is portable, but required APIs do not exist |
| Plasma Folder View | Local API/plugin inspection | Plasma/KWin/portal surfaces | No supported external API was demonstrated for selected desktop URLs plus icon geometry | Not measured | None | **Unverified / no viable source found** | Not tested live on Wayland |

### 4.1 KIO ServiceMenu: reliable fallback, wrong trigger

Repository template:

```ini
[Desktop Entry]
Type=Service
X-KDE-ServiceTypes=KonqPopupMenu/Plugin
MimeType=all/allfiles;inode/directory;
Actions=ConversionWheel;ToolsWheel;ActionsWheel;

[Desktop Action ConversionWheel]
Exec=@ENTROPY_EXEC@ --overlay --wheel conversion -- %F
```

Dolphin expands `%F`/`%U` from its own model, so this is the only investigated route with authoritative selection values and no clipboard mutation. Its limitation is fundamental: `KFileItemAction`/ServiceMenu code runs when a context menu is requested, not when a bare modifier is held over a selected item. Keeping this fallback is correct; relabeling it as the signature interaction would be false.

Official reference: <https://develop.kde.org/docs/apps/dolphin/service-menus/>

### 4.2 Dolphin D-Bus: no read-selection API

Representative inspection:

```bash
qdbus org.freedesktop.FileManager1 /org/freedesktop/FileManager1
qdbus org.kde.dolphin-<pid> /dolphin/Dolphin_1
```

Relevant public output:

```text
org.freedesktop.FileManager1.ShowFolders(QStringList, QString)
org.freedesktop.FileManager1.ShowItems(QStringList, QString)
org.freedesktop.FileManager1.ShowItemProperties(QStringList, QString)
```

No `GetSelection`, `CurrentSelection`, selected-URL property, or selection-change signal was present. Dolphin's internal surface exposed navigation and `QAction` objects; it did not expose the underlying `KFileItemList`.

### 4.3 AT-SPI: selected visual object and geometry, no URL

Accessibility bus discovery:

```bash
gdbus call --session \
  --dest org.a11y.Bus \
  --object-path /org/a11y/bus \
  --method org.a11y.Bus.GetAddress
```

Observed bus address form:

```text
unix:path=/run/user/1000/at-spi/bus_0,guid=...
```

A direct live query against an existing selected Dolphin item returned:

```text
location = '/tmp/entropy-dolphin-e2e-AWaFJx/'
name = 'selected spécial file.txt'
state_words = (1136924928, 0)
extents = (238, 158, 1503, 84)
```

The first state word includes `ATSPI_STATE_SELECTED` (bit 23). The item exposed `Accessible` and `Component`; its parent view exposed `Table`. No canonical URL/path attribute was present on the selected item.

Twenty repeated reads of item name, state, screen extents, and visible location produced:

```text
samples_ms =
2.223,0.807,0.575,0.488,0.649,0.409,0.320,0.371,0.318,0.510,
0.522,0.519,0.396,0.384,0.387,0.463,0.427,0.417,0.424,0.379
mean_ms = 0.549
median_ms = 0.426
min_ms = 0.318
max_ms = 2.223
```

A naive breadth-first traversal of the complete Dolphin accessibility application visited 397–429 nodes and took 191.1–216.7 ms in three direct runs. Production code would need event-driven caching, but caching cannot create the missing canonical URL.

The local-directory case can be reconstructed by joining location and label, but that is a heuristic rather than an authoritative URL source. It fails when the view represents items from different parents or virtual KIO locations. It also couples Entropy to Dolphin accessibility structure and availability. Therefore AT-SPI remains useful evidence for a future anchor adapter, not a production selection source.

### 4.4 Clipboard probe: failed safely; live mutation rejected

The required save-copy-read-restore experiment has a protocol-level preservation problem: X11 clipboard data is served by its current owner. After another client claims `CLIPBOARD`, the previous owner receives `SelectionClear`; an external process cannot transfer ownership back to that application. Klipper history and Dolphin's pending Cut transaction also have no general rollback API.

The probe was therefore run on an isolated Xvfb display and isolated D-Bus session, not against the user's live clipboard. It created two Unicode/space-containing files, focused a dedicated Dolphin window, selected all, verified that Dolphin's Copy action was enabled, invoked that action over D-Bus, and polled PyQt5 `QClipboard` for one second.

Exact command:

```bash
env LD_LIBRARY_PATH="$PWD/.sysroot/root/usr/lib/x86_64-linux-gnu" \
  "$PWD/.sysroot/root/usr/bin/Xvfb" :178 \
  -screen 0 1280x800x24 -nolisten tcp &
env -u LD_LIBRARY_PATH DISPLAY=:178 QT_QPA_PLATFORM=xcb \
  dbus-run-session -- /usr/bin/python3 /tmp/entropy-clipboard-probe.py
```

Observed failure:

```text
FOUND_WINDOW=4194314
FOUND_SERVICE=org.kde.dolphin-1416188
SELECT_ALL_ENABLED=true
COPY_ENABLED=true
TRIGGER_COPY=0
RuntimeError: Copy cycle 0 did not publish file URI data;
qdbus stdout='' stderr='';
formats=['text/plain', 'application/x-entropy-test']
text='ENTROPY_ISOLATED_SENTINEL_0'
```

This proves only that the isolated harness did not obtain file URIs; it does **not** prove that Dolphin cannot publish `text/uri-list` in a normal KDE session. The live mutation was not attempted because doing so would violate the preservation requirement. The route is rejected independently because:

- A real Copy replaces clipboard ownership and cannot restore the original owner's lazy/rich targets.
- Klipper records clipboard changes; its public D-Bus interface cannot atomically restore the prior history stack.
- A prior Dolphin Cut can be converted into Copy when Dolphin handles `Ctrl+C`.
- Focus may be in inline rename, search, or terminal widgets, making synthetic Copy ambiguous.
- A persistent restorer would need to retain arbitrary MIME payloads and remain alive to serve them.
- Native Wayland blocks this cross-client synthesis/background-read model.

No clipboard latency or successful URI payload is claimed.

## 5. Modifier and Pointer-State Comparison

| Approach | What was tried | Exact method / command | Result | Latency | Side effects | Reliability | Wayland portability |
|---|---|---|---|---:|---|---|---|
| `XQueryPointer` polling | C probe against the live X11 root plus isolated-Xvfb button transitions | `XQueryPointer(display, root, ..., &root_x, &root_y, ..., &mask)` every 5–50 ms | Correct live Shift/Ctrl/Alt transitions; isolated test observed Button1/Button3; cursor/root child returned | 16 ms idle benchmark: 0.629 ms mean query RTT, 7.612 ms max; observation cadence is interval + query/scheduling delay | Read-only X request; no grabs or keycodes | Good on X11 for masks; cannot see ordinary keys | None on native Wayland |
| `XIQueryPointer` polling | XInput2 state query on master pointer | `XIQueryPointer(..., XIButtonState*, XIModifierState*, ...)` | Same useful mask/coordinate class; no selection information | Similar polling bound; no demonstrated advantage | Read-only | Good on X11; still polling | None on native Wayland |
| XInput2 raw events | Header/API inspection; intentionally not activated for keys | `XISelectEvents` with `XI_RawKeyPress/Release` would include `XIRawEvent.detail` | Would expose all raw keycodes globally | Event-driven | Violates no-key-content/global-observation constraint | Rejected | None |
| XKB state events | Header/API inspection | `XkbSelectEvents`; `XkbStateNotifyEvent` includes triggering `keycode` | Modifier-state changes are possible, but ordinary keys without state changes remain invisible unless key events are observed | Event-driven | Push event includes keycode; no selection information | Rejected for this contract | None |
| KDE GlobalAccel | Runtime/interface inspection | `org.kde.kglobalaccel` | Supports discrete shortcut sequences, not a bare modifier lifecycle | Not measured | User/system shortcut registration | Cannot implement hold/release semantics | KDE-specific; portal replacement is consented discrete shortcuts only |
| XDG GlobalShortcuts portal | Portal introspection | `org.freedesktop.portal.GlobalShortcuts` | No continuous bare-modifier or pointer-button state | Not measured | Consent prompt for shortcut registration | No result | Portable where implemented, wrong API |
| AT-SPI key listener | Header/API inspection only | `atspi_register_keystroke_listener` | Delivers keystring/keysym/keycode | Not measured | Equivalent to global key capture | Prohibited | Not a solution |
| KWin keystate | Installed service metadata inspection | `org_kde_kwin_keystate` | Reserved to shell components such as `plasmashell` on Wayland; not an app contract | Not measured | Compositor-private | No result for Entropy | Restricted |

### 5.1 `XQueryPointer` experiment

Probe core:

```c
Display *dpy = XOpenDisplay(NULL);
Window root = DefaultRootWindow(dpy);
Window returned_root, child;
int root_x, root_y, win_x, win_y;
unsigned int mask;
XQueryPointer(dpy, root, &returned_root, &child,
              &root_x, &root_y, &win_x, &win_y, &mask);
unsigned int observed = mask &
    (ShiftMask | ControlMask | Mod1Mask |
     Button1Mask | Button2Mask | Button3Mask);
```

Compilation and controlled transition sequence:

```bash
gcc -O2 -Wall -Wextra -Werror \
  /tmp/entropy-xquery-probe.c -lX11 -o /tmp/entropy-xquery-probe
flock -w 120 /tmp/entropy-phase1-live.lock \
  /tmp/entropy-xquery-live.sh
```

The live harness held and released only known modifiers and installed a cleanup trap that always released `Shift_L`, `Control_L`, and `Alt_L`. Representative direct output:

```text
STATE t_ms=232.288 shift=1 ctrl=0 alt=0 b1=0 x=3036 y=451
STATE t_ms=647.852 shift=0 ctrl=0 alt=0 b1=0 x=3036 y=451
STATE t_ms=830.049 shift=0 ctrl=1 alt=0 b1=0 x=3036 y=451
STATE t_ms=1248.723 shift=0 ctrl=0 alt=0 b1=0 x=3036 y=451
STATE t_ms=1415.288 shift=0 ctrl=0 alt=1 b1=0 x=3036 y=451
STATE t_ms=1849.936 shift=0 ctrl=0 alt=0 b1=0 x=3036 y=451
SUMMARY interval_ms=16 queries=155 elapsed_ms=2815.552
cpu_ms=8.185 cpu_one_core_pct=0.291
mean_rtt_us=2089.555 max_rtt_us=31028.272
```

Pointer-button synthesis was kept off the live desktop and exercised on isolated Xvfb:

```text
STATE t_ms=121.856 shift=1 ctrl=0 alt=0 b1=0 b3=0 x=100 y=120
STATE t_ms=132.001 shift=1 ctrl=0 alt=0 b1=1 b3=0 x=100 y=120
STATE t_ms=486.932 shift=0 ctrl=0 alt=0 b1=0 b3=0 x=100 y=120
STATE t_ms=711.029 shift=0 ctrl=0 alt=0 b1=0 b3=1 x=100 y=120
STATE t_ms=965.311 shift=0 ctrl=0 alt=0 b1=0 b3=0 x=100 y=120
```

Measured two-second idle polling runs on the live X server:

| Requested interval | Queries / elapsed | Measured rate | Mean RTT | Max RTT | CPU, one core |
|---:|---:|---:|---:|---:|---:|
| 5 ms | 316 / 2003.800 ms | 157.7 Hz | 1.272 ms | 13.152 ms | 0.803% |
| 10 ms | 171 / 2003.571 ms | 85.3 Hz | 1.647 ms | 11.277 ms | 0.448% |
| 16 ms | 120 / 2003.981 ms | 59.9 Hz | 0.629 ms | 7.612 ms | 0.291% |
| 25 ms | 78 / 2005.643 ms | 38.9 Hz | 0.639 ms | 7.177 ms | 0.195% |
| 50 ms | 40 / 2009.995 ms | 19.9 Hz | 0.180 ms | 3.303 ms | 0.106% |

**Conditional choice if a future authoritative selection source appears:** `XQueryPointer` at 16 ms is the least-privileged tested X11 mechanism. It observes masks and coordinates only, requires no grab, and has bounded measured cost. It is not selected for implementation now because the selection gate failed.

### 5.2 Other-key cancellation contradiction

The target says any non-modifier key during the 350 ms threshold cancels, while input observation is restricted to modifier and pointer-button state and must never capture key content.

- `XQueryPointer` exposes modifier and button masks only; ordinary keys are mathematically absent.
- `XI_RawKeyPress`, XRecord, AT-SPI keystroke listeners, and equivalent hooks expose raw keycodes or strings across applications.
- KDE/portal shortcut APIs do not report arbitrary “some other key was pressed” activity.

Therefore exact other-key cancellation is not implementable by the allowed out-of-process state observer. A supported in-process Dolphin event-filter extension could emit a boolean cancellation event without exporting key content, but Dolphin 23.08.5 exposes no suitable general UI extension point.

## 6. Overlay and Window-Manager Findings

### X11

X11 provides the low-level primitives needed for an X11-only overlay once activation inputs are trustworthy:

- Cursor/root coordinates: `XQueryPointer`.
- Absolute placement: X window configure/move after the GTK/GDK surface exists.
- Stacking: EWMH `_NET_WM_STATE_ABOVE` / `_NET_WM_STATE_STAYS_ON_TOP`.
- Taskbar/pager omission: `_NET_WM_STATE_SKIP_TASKBAR` and `_NET_WM_STATE_SKIP_PAGER`.
- Frameless transient presentation: GTK decoration controls plus X11 window hints.

These primitives were inspected, not integrated into Entropy during Phase 1. The existing `adw::Window::present()` overlay does not by itself prove exact cursor/item placement. `override_redirect` was considered but not selected: bypassing KWin complicates focus, accessibility, keyboard navigation, multi-monitor work areas, and dismissal. A managed EWMH window is the safer future starting point.

### Wayland

Native Wayland intentionally prevents the corresponding cross-client behavior:

- Pointer coordinates and modifiers are delivered only to the focused/entered client surface.
- `xdg_toplevel` does not let an ordinary client choose absolute global coordinates.
- Data-device offers are routed to the active target surface, not observers.
- GlobalShortcuts is a consented discrete-shortcut API, not a bare-modifier/state stream.
- KWin layer-shell/shell-private capabilities are not a general third-party application contract.

No native Wayland live session was available. These are protocol/API findings, not a claimed live compositor test. A future implementation must explicitly refuse unsupported background hold activation on Wayland and retain supported file-manager actions/in-app interaction; it must not silently pretend equivalence.

Primary references:

- Wayland core protocol: <https://wayland.freedesktop.org/docs/html/>
- XDG shell: <https://wayland.app/protocols/xdg-shell>
- XDG Desktop Portal: <https://flatpak.github.io/xdg-desktop-portal/>
- XDND: <https://freedesktop.org/wiki/Specifications/XDND/>
- KWin scripting: <https://develop.kde.org/docs/plasma/kwin/>

## 7. Native Extension Audit

Dolphin 23.08.5 exposes these relevant extension families:

| Extension | Data available | Lifecycle | Why it does not satisfy the target |
|---|---|---|---|
| KIO ServiceMenu / `KAbstractFileItemActionPlugin` | Exact selected `KFileItemListProperties` | Context-menu construction | No bare-modifier lifecycle or selected-item geometry |
| `KIO::DndPopupMenuPlugin` | Dropped items and destination | Post-drop popup construction | Too late and wrong interaction |
| `KVersionControlPlugin` | Repository roots and VCS status | VCS integration | No arbitrary view/input/selection contract |
| Dolphin private classes | Could expose model/view internals | No supported plugin ABI | Injection or private ABI coupling is unsafe and update-fragile |

`libdolphinprivate` injection, `LD_PRELOAD`, event snooping, and patching the system Dolphin were rejected. They would violate maintainability/security boundaries and would not form a supportable Ubuntu application integration.

## 8. Architecture Boundaries and IPC Decision

Because the feasibility gate failed, **no new daemon or custom D-Bus API is approved**. Defining and shipping an unused desktop-observation service would create dead architecture and imply unsupported behavior.

The chosen supported fallback flow remains:

```mermaid
sequenceDiagram
    participant U as User
    participant D as Dolphin
    participant S as KIO ServiceMenu
    participant A as Entropy GTK frontend
    participant E as Entropy processing engine
    U->>D: Select files and invoke Entropy action
    D->>S: Resolve authoritative %F selection
    S->>A: entropy --overlay --wheel category -- paths
    A->>A: Detect files and build capability intersection
    U->>A: Choose or cancel wheel action
    A->>E: Submit typed JobRequest
    E-->>A: Progress and validated result
```

Processes and boundaries:

- **Dolphin/KIO boundary:** Dolphin owns selection resolution. `%F`/`%U` is expanded before Entropy starts.
- **Frontend boundary:** `crates/entropy-app` parses the overlay invocation, renders the shared `RadialWheel`, and translates a user choice to a typed operation request.
- **Backend boundary:** `entropy-core` provides detection/capabilities/settings/domain types; `entropy-engine` executes bounded jobs. Neither backend should depend on Dolphin, GTK, X11, or AT-SPI.
- **Existing single-instance IPC:** the GTK `GApplication` application ID is `io.entropy.Entropy`; command-line/open requests are handled by the application lifecycle. Phase 1 found no reason to introduce `io.entropy.Overlay` or another custom service.
- **No background process:** there is no approved watcher, polling daemon, autostart unit, or tray process from this spike.

If a future supported file-manager integration supplies authoritative selection and geometry, its adapter should emit one typed frontend-only activation message containing an immutable selection snapshot, anchor rectangle, category, source identity, and monotonic activation ID. It must not leak desktop APIs into `entropy-core` or `entropy-engine`. Exact custom D-Bus names are intentionally deferred until that prerequisite exists.

## 9. Feasibility Against Requested Phase 2 Behavior

| Requested behavior | Evidence/result | Status |
|---|---|---|
| Select in Dolphin, hold bare modifier, show contextual wheel | No authoritative continuous selected-URL source | **Blocked** |
| Center around selected item/cursor | AT-SPI rectangle and X11 cursor primitives work independently | **Partial, not sufficient** |
| Always on top, no taskbar | X11 EWMH primitives available; not integrated | **Feasible on X11, unimplemented** |
| Short tap does nothing | Polling state machine could enforce threshold | **Feasible on X11, unimplemented** |
| Mouse-button during hold cancels | Button masks are visible to `XQueryPointer` | **Feasible on X11, unimplemented** |
| Any other key during hold cancels | Allowed mask-only APIs cannot observe this | **Blocked by stated privacy constraint** |
| Release modifier executes | State transition is observable on X11 | **Feasible on X11, unimplemented** |
| Center/outside/focus loss/Escape cancel | Existing wheel hit testing and GTK focus handlers can support this after activation | **Not exercised for target workflow** |
| Second modifier switches category | Multiple modifier masks are observable on X11 | **Feasible on X11, unimplemented** |
| Exact same behavior on Wayland | No global state/placement/selection contract | **Blocked** |
| Plasma desktop icons | No authoritative selection/geometry source demonstrated | **Unverified / blocked** |
| Zero process spawn on activation | Would require an approved resident service, which is not justified after the selection gate failed | **Not implemented** |

## 10. Rejected Options and Rationale

1. **Synthetic Copy as selection API** — the isolated harness did not yield URLs, and a normal-session attempt would have unacceptable clipboard, Cut-state, history, and focus side effects.
2. **AT-SPI path reconstruction** — visually convincing in simple folders, not authoritative across Dolphin modes.
3. **Global raw input events** — could detect every transition but violates the explicit no-key-content/no-global-interception rule.
4. **Continuous X11 polling plus heuristics** — low CPU, but selection remains wrong and other-key cancellation remains impossible.
5. **KWin script** — window management only; no Dolphin model access.
6. **Portal/global shortcut** — wrong semantics and no selection API.
7. **Private Dolphin ABI/injection** — unsafe, distro/version-coupled, and not a supported extension contract.
8. **Pretending the ServiceMenu is the signature workflow** — it is a valid fallback, but it requires explicit context-menu invocation and therefore is not equivalent.

## 11. Risks and Unknowns

- **Accessibility availability:** AT-SPI was active in this session; activation and Dolphin tree shape are not guaranteed on every KDE installation.
- **AT-SPI structure drift:** roles, paths, panes, and geometry exposure can change across Dolphin/Qt versions.
- **Multi-selection scale:** known-node queries are fast, but uncached traversal grows with accessible-tree size.
- **Remote/virtual selections:** Entropy's processing engine is local-file oriented; even an exact remote KIO URL would require an explicit staging contract.
- **Wayland:** protocol conclusions are strong, but no live native-Wayland runtime scenario was executed on this host.
- **Plasma desktop:** no working selected-icon API was found or exercised.
- **HiDPI/multi-monitor X11:** exact GTK4-to-X11 coordinate scaling and work-area clamping were not prototyped because the selection gate failed first.
- **Clipboard experiment:** the isolated Copy action remained on controlled sentinel MIME data; no successful URI payload or latency is claimed. A live-session mutation was excluded because original ownership/history cannot be restored losslessly.
- **Dolphin updates:** a future Dolphin/KDE release could add an API that changes this decision; the spike is specific to the observed 23.08.5/KF5 environment and inspected standards.

## 12. Go/No-Go Gate and Next Action

### Gate result: NO-GO

Phase 2 requires a selection source that is both authoritative and non-destructive. None was found:

- ServiceMenu: authoritative, but not implicit.
- AT-SPI: implicit/read-only, but not authoritative.
- Clipboard: potentially authoritative in a normal Copy workflow, but destructive, unproven by the isolated harness, and X11-only as an external automation strategy.
- D-Bus/KWin/portal/plugin candidates: missing required contract.

Therefore Phase 2 must be skipped. Implementing a daemon, polling loop, overlay positioning, or state machine now would produce a technically polished shell around an unreliable selection heuristic and violate the instruction not to fake the signature interaction.

A future reassessment can change the gate only with direct evidence for at least one of:

1. A supported Dolphin/Plasma extension API that continuously reports exact selected URLs and selected-item geometry while keeping key handling local to the file-manager surface.
2. A desktop/compositor portal providing consented selection context, bare-modifier lifecycle, and anchored overlay activation.
3. An upstream Dolphin contribution accepted as a stable interface, with equivalent supported paths for future target file managers.

Until then, preserve and accurately label:

- KDE KIO ServiceMenu and GNOME/Nautilus action fallbacks.
- Entropy in-app drag-and-drop and radial wheel.
- Normal application keyboard navigation.
- Existing processing engine and offline packaging.

Do not advertise select → bare-modifier hold → wheel as implemented.
