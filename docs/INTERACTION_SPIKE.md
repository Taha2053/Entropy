# Entropy Bare-Modifier Radial Wheel Feasibility Spike

> Historical spike record: GTK/libadwaita versions listed here describe the former GTK frontend (archived on branch `gtk-frontend-archive`), not the current Tauri runtime.

## TL;DR

1. **Gate Decision is NO-GO:** Step 2 and Step 3 implementation are strictly gated and therefore not started. Stock Dolphin 23.08.5 on KDE/X11 exposes no zero-side-effect, continuous mechanism providing exact selected URLs and geometry for an implicit bare-modifier trigger that passes the required acceptance bar.
2. **Method A (AT-SPI Selection Resolver): Overall NO-GO.** Local single, multi, folder, hidden, and unicode cases successfully resolved under 80 ms, and search/Trash/sftp failed safe (no wrong paths emitted). However, Method A fails the mandatory split-view active-pane requirement: split view after F3 + Home returned ambiguous active pane (2 candidates) at 77.207 ms because Qt reported both QTableView / focused item views as focused. Under the acceptance criteria, failure on any required common case is an automatic NO-GO.
3. **Production Accessibility Enablement Unimplemented:** AT-SPI required `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1`, `QT_ACCESSIBILITY=1`, `NO_AT_BRIDGE=0`, and an AT-SPI bus launcher. Stock Dolphin instances launched without these environment variables do not expose item trees; runtime injection or Dolphin restart paths are not implemented because the Step 2 gate failed.
4. **Method B (Synthetic Copy / Clipboard Read): NO-GO.** A nested real-Dolphin run read the selected URL after 132.597 ms total (including a fixed 100 ms settle delay). The probe's immediate in-process MIME map matched its snapshot and the focus-window ID matched at both endpoints. Klipper still retained an extra history entry after restoration, so the method has a user-visible side effect and fails the zero-side-effect requirement.
5. **Method C (XDND Passive Observer): NO-GO.** Real Dolphin drag-and-drop evaluated under an isolated `dbus-run-session` + `Xvfb` environment observed `XdndSelection` ownership and `Button1` state, but conversion of `text/uri-list` was rejected with `SelectionNotify property=None` (RTT 5.149 ms, 0 URI bytes). Third-party passive XDND observation cannot extract drag payloads without active drop targets.
6. **No Unsupported Claims & Clear Distinctions:** Resolver success in isolated matrix rows is strictly distinguished from an acceptance-bar GO. No wrong paths were observed in any test, but the architecture rejects partial or heuristic fallbacks.
7. **Wayland:** Native Wayland global triggers remain not implemented. A future path requires upstream compositor/portal support (such as the `org.freedesktop.portal.GlobalShortcuts` portal combined with file-manager selection extensions); global interception is blocked by compositor security boundaries.
8. **Historical Context Preserved:** All previous measurements, polling benchmarks (e.g. `XQueryPointer` 0.3% CPU at 16 ms), and architectural analyses are preserved in the appendix.

---

## 1. Scope, Constraints, and Acceptance Bar

### Target Interaction

```text
Select items in Dolphin
→ Hold bare modifier (Shift: Convert, Ctrl: Tools, Alt: Actions) for threshold (~350 ms)
→ Show radial wheel at cursor or selected item
→ Release modifier over wedge to execute
```

### Acceptance Bar

To achieve a GO decision for implementation, a candidate method must:
- Correctly resolve local single file, multi-file, folder, hidden file, unicode/spaces, and split active pane.
- Return correct absolute paths within **150 ms**.
- Exhibit **zero side effects** (no clipboard clobbering, no input interception/keystroke logging, no root, no `/dev/input`).
- **Fail safe** (return empty / show nothing, never return wrong files or operate on incorrect paths) for search, Trash, and sftp.
- A method is **NO-GO** if any required common case cannot identify the correct input.
- Paths in `/tmp` are ephemeral evidence fixtures.

---

## 2. Environment and Setup Reproduction

### Environment Inventory

| Component | Observed Value | Source / Evidence |
|---|---|---|
| OS | Ubuntu 24.04.4 LTS (Noble) | `/etc/os-release` |
| Kernel | `7.0.0-38-generic`, x86_64 | `uname -r` |
| Desktop Environment | KDE Plasma 5.27.12 | `plasmashell --version` |
| Window Manager | KWin X11 5.27.11 | `kwin_x11 --version` |
| File Manager | Dolphin 23.08.5 | `dolphin --version` |
| Qt / Frameworks | Qt 5.15.13 / KF 5.115.0 | Package queries |
| AT-SPI Stack | AT-SPI 2.52.0 (`at-spi2-core`) | `dpkg -l at-spi2-core` |
| X11 Display Protocol | X11 (`DISPLAY=:0`, `XDG_SESSION_TYPE=x11`) | Environment |

### Exact Nested-Session Reproduction Commands

To safely evaluate Dolphin under controlled test fixtures without perturbing user state, tests were executed using isolated Xvfb and D-Bus sessions:

```bash
# 1. Spawn isolated Xvfb server
Xvfb :178 -screen 0 1920x1080x24 -nolisten tcp &
XVFB_PID=$!

# 2. Run isolated D-Bus session with accessibility enabled
export DISPLAY=:178
export QT_QPA_PLATFORM=xcb
export QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1
export QT_ACCESSIBILITY=1
export NO_AT_BRIDGE=0

dbus-run-session -- bash -c '
  # Launch accessibility bus
  /usr/libexec/at-spi-bus-launcher --launch-immediately &
  sleep 1

  # Create ephemeral test fixtures in /tmp
  FIXTURE_DIR=$(mktemp -d /tmp/entropy-spike-XXXXXX)
  mkdir -p "$FIXTURE_DIR/single" "$FIXTURE_DIR/multi" "$FIXTURE_DIR/folder/documents"
  mkdir -p "$FIXTURE_DIR/hidden" "$FIXTURE_DIR/unicode"
  touch "$FIXTURE_DIR/single/sample.png"
  touch "$FIXTURE_DIR/multi/a.txt" "$FIXTURE_DIR/multi/b.pdf" "$FIXTURE_DIR/multi/c.jpg"
  touch "$FIXTURE_DIR/hidden/.hidden_config"
  touch "$FIXTURE_DIR/unicode/spécial file 2026 #1.txt"

  # Launch Dolphin against fixtures, then run the repository probes.
  dolphin "$FIXTURE_DIR/single" &
  DOLPHIN_PID=$!
  sleep 2
  python3 scripts/probe-atspi-dolphin.py --json
  python3 scripts/probe-xdnd-selection.py --timeout-ms 1000
  # Cleanup
  kill $DOLPHIN_PID
  rm -rf "$FIXTURE_DIR"
'

kill $XVFB_PID
```

---

## 3. Empirical Evidence Matrix

All measurements reflect exact observed nested-session outputs. Latency represents end-to-end resolution time from trigger to validated absolute paths.

| Test Case | Scenario / Fixture | Observed Output | Latency (ms) | Status | Fail-Safe Behavior |
|---|---|---|---:|---|---|
| **1. Single file** | `/tmp/.../single/sample.png` | `["/tmp/.../single/sample.png"]` | 59.059 ms | **PASS** | Exact path resolved |
| **2. Multi-file** | `/tmp/.../multi/{a.txt, b.pdf, c.jpg}` | `["/tmp/.../multi/a.txt", "/tmp/.../multi/b.pdf", "/tmp/.../multi/c.jpg"]` | 62.095 ms | **PASS** | All 3 selected paths resolved |
| **3. Folder** | `/tmp/.../folder/documents/` | `["/tmp/.../folder/documents"]` | 53.954 ms | **PASS** | Directory item resolved |
| **4. Hidden file** | `/tmp/.../hidden/.hidden_config` | `["/tmp/.../hidden/.hidden_config"]` | 77.874 ms | **PASS** | Dotfile resolved |
| **5. Unicode / Spaces** | `/tmp/.../unicode/spécial file 2026 #1.txt` | `["/tmp/.../unicode/spécial file 2026 #1.txt"]` | 51.270 ms | **PASS** | UTF-8 and special symbols preserved |
| **6. Split View** | Dual pane (`F3` + `Home`); item selected in one pane | `ambiguous active pane (2 candidates)` | 77.207 ms | **FAIL (NO-GO)** | Aborted; no wrong path emitted, but active pane unresolved |
| **7. Search View** | Virtual search query (`filenamesearch://`) | `[]` (resolution refused) | 52.588 ms | **FAIL-SAFE** | Detected `filenamesearch://`; emitted 0 paths |
| **8. Trash** | Trash virtual view (`trash:/`) | `[]` (resolution refused) | 59.672 ms | **FAIL-SAFE** | Virtual trash path refused |
| **9. Remote SFTP** | Remote KIO URL (`sftp://...`) | `[]` (resolution refused) | 71.281 ms | **FAIL-SAFE** | Refused non-local scheme |

### Summary of Observed Behavior
- **No wrong paths were emitted** across all test cases. In edge cases (search, trash, sftp, split), the resolver either refused or returned an empty set.
- All single-view local filesystem operations passed comfortably within the 150 ms threshold (51.270 ms – 77.874 ms).
- **Split view active pane identification failed**, reporting 2 candidate views because Qt reported both table views and item views as focused.

---

## 4. Method Analysis

### Method A: AT-SPI Selection Resolver (NO-GO)

Method A queries Dolphin's accessibility hierarchy over D-Bus via the `org.a11y.atspi` interfaces to inspect focused tables and selected item extents.

#### Exact Accessibility Requirements
Dolphin and Qt do not enable AT-SPI by default on standard desktop launches. Method A requires the following explicit environment variables and runtime services:
```bash
QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1
QT_ACCESSIBILITY=1
NO_AT_BRIDGE=0
```
In addition, the system `at-spi-bus-launcher` daemon must be running, and the D-Bus session must provide an accessible `org.a11y.Bus` address. Stock Dolphin processes launched without these flags do not expose their child widgets or selection states on AT-SPI. Production accessibility enablement and automatic Dolphin restart paths are **unimplemented** because the Step 2 gate failed.

#### Technical Analysis and Split-View Failure
- **Strengths:** Read-only D-Bus inspection; zero clipboard corruption; retrieves screen extents for cursor anchoring; resolves standard local filenames and Unicode correctly under 80 ms.
- **Fatal Defect (Split View):** In Dolphin split view (`F3`), Dolphin instantiates two parallel `DolphinViewContainer` instances containing `QTableView` widgets. In the nested session test, after pressing `F3` and focusing a pane, querying the AT-SPI hierarchy yielded two candidate views. Qt reported `focused=True` on both tables and item views. AT-SPI does not expose Dolphin's internal active-container token. Consequently, the resolver reported `ambiguous active pane (2 candidates)` at 77.207 ms.
- **Verdict:** Because split active pane is a mandatory common case under the acceptance criteria, Method A is evaluated as **NO-GO**.

---

### Method B: Synthetic Copy and Clipboard Read (NO-GO)

Method B snapshotted every Qt-visible MIME target and payload, issued `Ctrl+C`
to a focused real Dolphin window, read the copied URL, and restored the snapshot.
Klipper ran in the same isolated X11/D-Bus session.

Observed output:

- Correct URL: `/tmp/entropy-clipboard2-8afcubpg/fixtures/sample.png`
- Copy/read latency: **132.597 ms**
- Immediate in-process MIME map matched the snapshot: `true` (not proof that another client can retrieve every target after probe exit)
- Focus window ID matched at both endpoints (`8388618`): `true` (not proof that focus never changed between samples)
- Klipper history changed: `true`
- Before: `["ORIGINAL SENTINEL", "", "", "", ""]`
- After: `["ORIGINAL SENTINEL", "file:Message%20recipient%20disconnected%20from%20message%20bus%20without%20replying", "", "", ""]`

The restored sentinel returned to history index 0, but the synthetic copy left
an additional history record at index 1. The odd retained text reflects the
nested portal failure in this environment; its exact content is incidental.
The durable extra record is the acceptance failure. Clipboard targets and focus
were restored in this run, but clipboard-manager history cannot be restored
without destructive manipulation of user history.

**Verdict:** **NO-GO** because the method has a user-visible side effect. The
immediate MIME comparison and endpoint focus check are limited prototype
observations, not proof of durable clipboard ownership or uninterrupted focus.
The single-file sample happened to complete under 150 ms; no broader matrix was
run after the side-effect failure.

### Method C: XDND Passive Observer (NO-GO)

Method C attempted to passively monitor X11 drag-and-drop transactions (`XdndSelection`) to capture file selections when a drag is initiated.

#### Empirical Evidence
- Evaluated with a real Dolphin drag-and-drop operation inside an isolated `dbus-run-session` + `Xvfb` environment.
- Observation confirmed:
  - `XdndSelection` owned: `true`
  - `Button1` state: `true`
  - Drag coordinates correctly reported.
- **Failure:** When attempting to convert `text/uri-list` from the passive observer context, the X server returned `SelectionNotify` with `property=None`, with an RTT of **5.149 ms** and **0 URI bytes** transferred.
- **Technical Cause:** The XDND protocol is strictly a point-to-point negotiation between the drag source and the window directly beneath the pointer (drop target). Passive third-party windows cannot intercept or request `text/uri-list` conversions without becoming the active drop target.
- **Verdict:** **NO-GO.**

---

## 5. Architectural Decision and Gate Result

### Overall Gate: NO-GO

- **Method A:** NO-GO (mandatory split-view active-pane case ambiguous in Qt AT-SPI).
- **Method B:** NO-GO (Klipper history pollution despite exact MIME restoration).
- **Method C:** NO-GO (passive XDND cannot read `text/uri-list` payload).

Because no candidate satisfies the complete acceptance bar (correct local single, multi, folder, hidden, unicode, and split active pane under 150 ms without side effects):
- **Step 2 (Implementation) is gated and will NOT start.**
- **Step 3 (Verification) is gated and will NOT start.**
- No background daemon, polling loop, input grabber, or autostart service will be introduced.
- Production accessibility enablement and Dolphin restart mechanisms remain **unimplemented**.

### Supported Production Fallback
Entropy retains its existing, fully functional integrations:
1. **KDE KIO ServiceMenus:** Context-menu invocation passing `%F`/`%U`. Authoritative and robust, but explicit.
2. **In-App Drag and Drop:** Dropping files onto the Entropy workspace window.

---

## 6. Rejected Options and Technical Rationale

1. **AT-SPI Path Reconstruction for Split View:** Rejected because Qt's accessibility tree does not distinguish which pane is active when both retain focus flags, leading to ambiguous resolution.
2. **Synthetic Copy (`Ctrl+C` / `edit_copy`):** Rejected because the nested real-Dolphin probe left an extra Klipper history record even after byte-exact restoration of all snapshotted MIME targets. Production use could also invalidate pending Cut ownership semantics.
3. **Passive XDND Snooping:** Rejected because X11 XDND selection transfers only succeed for the destination drop target; passive observers receive `SelectionNotify property=None`.
4. **Global Keyloggers / Raw XInput2 Events (`XI_RawKeyPress`):** Rejected because observing all key events violates privacy and security boundaries (no root, no `/dev/input`, no keystroke logging).
5. **Private Dolphin C++ Injection (`LD_PRELOAD` / `libdolphinprivate`):** Rejected as fragile, unmaintainable across Qt/KDE updates, and unsafe for desktop packaging.
6. **Faking Selection via KIO ServiceMenu:** Rejected because ServiceMenu requires explicit user right-click interaction and cannot trigger on bare-modifier hold.

---

## 7. Security Review

The observation prototypes do not use root, `/dev/input`, key-event subscriptions,
keyboard grabs, or network APIs. The XDND probe reads only pointer coordinates,
mouse-button state, and Shift/Ctrl/Alt state. The AT-SPI probe reads window roles,
selection states, names, breadcrumbs, and extents.

The review identified production blockers beyond the empirical NO-GO results:
active Dolphin ownership must be verified through the X11 active-window class;
AT-SPI item names and breadcrumb/view pairing must be treated as untrusted and
strictly confined; XDND replies require target, property, type, format, length,
and UTF-8 validation; and any eventual executor must revalidate filesystem
objects at action time to avoid TOCTOU. The clipboard prototype must never run
outside an isolated session: restoration cannot remove Klipper history safely,
and failure between copy and restore can leave clipboard ownership changed.
---

## 8. Wayland Considerations & Future Paths

### Current Wayland Status: Not Implemented
Global modifier observation and cross-window selection resolution are **not implemented** on Wayland:
- Wayland compositors strictly prohibit unprivileged background processes from intercepting global modifier keys or pointer positions.
- Coordinate spaces are surface-local; clients cannot arbitrarily position radial wheels at global pointer coordinates (`xdg_toplevel` lacks absolute positioning).
- Data offers (`wl_data_offer`) are strictly isolated to focused surfaces.

### Future Path: GlobalShortcuts Portal & Upstream Extensions
To support global radial triggers cleanly in future environments:
1. **XDG GlobalShortcuts Portal (`org.freedesktop.portal.GlobalShortcuts`):** For discrete trigger shortcuts registered with user consent.
2. **Upstream Dolphin / File Manager Selection Extension:** A dedicated file manager plugin emitting selected URLs over D-Bus upon request.
3. **Wayland Layer Shell / Input Capture:** Compositor-level protocols (`wlr-layer-shell`, `ext-session-lock`, or desktop-specific input capture portals) providing legitimate, sandboxed overlay placement.

---

## 9. Risks and Failure Modes

- **Silent Degradation Risk:** If an incomplete heuristic were deployed, users in split view or search could trigger operations on unexpected files or fail silently.
- **Accessibility Tree Coupling:** Changes in Qt/KDE widget hierarchies across minor versions can break AT-SPI node discovery.
- **Desktop Environment Fragmentation:** AT-SPI configuration differs between GNOME, KDE, and other desktop environments; reliance on `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1` requires non-standard environment modifications.
- **Clipboard Contamination:** Any regression toward synthetic copy risks user data loss (e.g., losing clipboard text containing passwords or work artifacts).

---

## Appendix: Historical Measurements and Context

*The following sections preserve all original measurements, polling benchmarks, and exploratory notes gathered during Phase 1 for historical reference.*

### A.1 Initial Inventory and Observations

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

### A.2 Initial AT-SPI Node Traversal Measurements (Historical)
Direct live query against an existing selected Dolphin item:
```text
location = '/tmp/entropy-dolphin-e2e-AWaFJx/'
name = 'selected spécial file.txt'
state_words = (1136924928, 0)
extents = (238, 158, 1503, 84)
```

Twenty repeated reads of item name, state, screen extents, and visible location:
```text
samples_ms =
2.223,0.807,0.575,0.488,0.649,0.409,0.320,0.371,0.318,0.510,
0.522,0.519,0.396,0.384,0.387,0.463,0.427,0.417,0.424,0.379
mean_ms = 0.549
median_ms = 0.426
min_ms = 0.318
max_ms = 2.223
```
A naive breadth-first traversal of the complete Dolphin accessibility application visited 397–429 nodes and took 191.1–216.7 ms in three direct runs.

### A.3 `XQueryPointer` Polling Benchmarks (Historical)
`XQueryPointer` was tested on X11 to evaluate CPU utilization when polling for modifier masks (`ShiftMask`, `ControlMask`, `Mod1Mask`) and button masks (`Button1Mask`..`Button3Mask`).

Measured two-second idle polling runs on the live X server:

| Requested Interval | Queries / Elapsed | Measured Rate | Mean RTT | Max RTT | CPU (One Core) |
|---:|---:|---:|---:|---:|---:|
| 5 ms | 316 / 2003.800 ms | 157.7 Hz | 1.272 ms | 13.152 ms | 0.803% |
| 10 ms | 171 / 2003.571 ms | 85.3 Hz | 1.647 ms | 11.277 ms | 0.448% |
| 16 ms | 120 / 2003.981 ms | 59.9 Hz | 0.629 ms | 7.612 ms | **0.291% (~0.3%)** |
| 25 ms | 78 / 2005.643 ms | 38.9 Hz | 0.639 ms | 7.177 ms | 0.195% |
| 50 ms | 40 / 2009.995 ms | 19.9 Hz | 0.180 ms | 3.303 ms | 0.106% |

Historical transition log sample:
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

### A.4 Other-Key Cancellation Contradiction (Historical)
The requested interaction specified that any non-modifier key during the 350 ms threshold cancels activation, while input observation is strictly restricted to modifier and button states without keystroke logging.
- `XQueryPointer` exposes only modifier and button bitmasks; non-modifier keys are not present in the mask.
- APIs capable of detecting arbitrary key presses (`XI_RawKeyPress`, XRecord, AT-SPI keystroke listeners) capture keycodes globally, violating the privacy constraint.
- Therefore, exact other-key cancellation is impossible via passive out-of-process state observation without violating security boundaries.
