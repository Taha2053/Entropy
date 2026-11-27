# Entropy

**Entropy** is a universal, high-performance, privacy-first desktop file utility for Ubuntu 24.04 and compatible Linux systems. It unifies file conversion, compression, optimization, batch organization, and document manipulation into one cohesive, native desktop experience.

> **Product Philosophy: Powerful processing. Zero friction. Everything local.**

---

## ⚡ Quick Start: Download & Run (Alpha)

Entropy packages its processing engines privately: FFmpeg, FFprobe, QPDF (optional), Ghostscript, jpegtran, libheif's `heif-dec`/`heif-enc`, bsdtar, and LibreOffice 24.2. A full engine bundle is ~1.1 GiB. A compatible Linux desktop runtime (GTK 4.14, libadwaita 1.5) is required; optional Bluetooth sharing and Terminal actions use installed local desktop applications.

### Option 1: Standalone `.AppImage` (Recommended)
Download `Entropy-x86_64.AppImage`, make it executable, and run:

```bash
chmod +x Entropy-x86_64.AppImage
./Entropy-x86_64.AppImage
```

### Option 2: Per-user install from a built AppDir
`scripts/package-appimage.py` produces an AppDir alongside the AppImage. To integrate it with desktop menus and Dolphin without root:

```bash
python3 scripts/install-user.py --appdir dist-native/io.entropy.Entropy.AppDir
```

---

## 🎯 Signature Interaction: The Radial Action Wheel

Entropy replaces tedious multi-step conversion utilities with a fast, context-aware radial action wheel inspired by weapon-selection wheels in modern video games.

```
                  [Shift]       [Ctrl]        [Alt]
                  Convert       Tools        Actions
                     \            |            /
                      \           |           /
                   .───.─────────────────────.───.
                  /       \       |       /       \
                 |  WebP   \     AVIF    /   JPEG  |
                 |          \     |     /          |
                 |───────────.────┴────.───────────|
                 |   PNG     |  310 KB |    GIF    |
                 |───────────'────┬────'───────────|
                 |          /     |     \          |
                 |  Resize /    Rotate   \  Crop   |
                  \       /       |       \       /
                   '───'─────────────────────'───'
                               photo.png
```

### How to Use the Wheel:
1. **Drag & Drop (KDE Dolphin / X11 only)**:
   - Select one or more files in Dolphin and start dragging.
   - Move past the motion threshold; the radial wheel instantly opens under your pointer.
   - Drop onto any wedge to execute the action immediately.
   - Release in the center hub or press **Escape** to cancel without modifying anything.
2. **Category Switching**:
   - While dragging or holding the wheel, tap modifier keys to switch modes:
     - **Shift** $\rightarrow$ **Convert** (Format conversions: WebP, AVIF, PNG, JPEG, MP4, MP3, etc.)
     - **Ctrl** $\rightarrow$ **Tools** (Compression, Resizing, Audio Trimming, PDF Optimization)
     - **Alt** $\rightarrow$ **Actions** (Duplicate, Copy Path, Safe Rename, Inspect Metadata)
3. **Right-Click Context Menu**:
   - Select files in Dolphin, right-click, and select **Actions → Entropy → Convert / Tools / Actions**.
4. **Central File Size & Audio**:
   - The inner circle displays the exact combined file size (e.g. `310 KB`, `1.4 MB`) with zero visual clutter.
   - Tactile, whisper-quiet click sounds confirm category toggles and wedge selections.


### Linux file actions

The Actions wheel provides Bluetooth sharing, a floating file shelf, clipboard
Copy, destination-picker Move, Copy Path, and Terminal, with existing inspection,
rename, duplicate, and duplicate-search actions available through More actions.
Copy places local file references on the clipboard for pasting in Dolphin or
Files; it does not create a disk copy until pasted. Copy Path uses one path per
line. The shelf holds references, not copies; removing a shelf item never deletes
its source. Edge placement is available on X11; Wayland leaves placement to the compositor.

Bluetooth sharing and Terminal integrate with installed desktop applications.
They are not bundled processing engines. Their wheel entries are hidden when the
required desktop application is missing; there is no cloud-sharing fallback.
Folders are sent as a temporary local ZIP, deleted after the Bluetooth sender exits.
Bluetooth transfer itself is unverified: it needs paired hardware, which no
recorded test has exercised.
Global wheel triggers remain X11-only; Wayland uses the in-app/context-menu
entry points.
---

## 🛠️ File-Processing Capabilities

Every processing operation runs locally using in-process Rust code or private bundled engines. See [`docs/FORMATS.md`](docs/FORMATS.md) for the exact matrix and which operations are proven on a real bundle.

| Category | Supported Formats | Operations |
| :--- | :--- | :--- |
| **Images** | PNG, JPEG, WebP, HEIC, AVIF, TIFF, BMP; SVG input-only; PDF export | Conversion, lossless optimization (oxipng), lossless JPEG transforms (jpegtran `-perfect`), animated WebP preserved, HEIC primary image decode, resize, crop, rotate, metadata removal. HEIC/AVIF need the bundled heif engines. |
| **Video** | MP4, WebM, MKV, AVI, MOV → also WMV, GIF, MP3 | Transcoding with High Quality / Balanced / Small File / Web presets, trim, audio extraction, remove audio, frame extraction. |
| **Audio** | MP3, WAV, FLAC, OGG, Opus, AAC, AIFF → also WMA | Transcoding, bitrate change, trim, metadata removal. |
| **PDF Documents** | PDF | Visual page organizer, merge, split, extract, rotate (lopdf); lossless optimization (QPDF or lopdf); lossy compression and rendering (Ghostscript); PDF→PPTX/DOCX (LibreOffice). |
| **Office** | DOCX, RTF, TXT, MD, HTML, EPUB; PPTX (PPT input-only); XLSX, ODS, CSV, TSV (XLS input-only) | Document export, presentation → PDF/JPEG/PNG, spreadsheet conversion (multi-sheet CSV/TSV writes one file per sheet). |
| **Subtitles** | SRT, VTT | SRT/VTT/TXT conversion. |
| **Archives** | ZIP, TAR, TAR.GZ, GZIP; RAR input-only | Creation (ZIP/TAR/TAR.GZ), inspection, and extraction with path-traversal, link, quota, and 200:1 ratio safeguards. |
| **File Utilities** | Any file / directory | BLAKE3 duplicate finding, batch renaming, JSON inspection report. |

---

## 🔒 Privacy & Safety Guarantees

- **100% Offline & Private**: Zero telemetry, zero analytics, zero external network connections, zero cloud fallbacks. Your files never leave your computer.
- **Originals Always Preserved**: Operations stage outputs beside destination files and publish using Linux atomic filesystem primitives (`SYS_renameat2` with `RENAME_NOREPLACE`). Existing files are never silently overwritten.
- **Private, Contained Engines**: Processing engines resolve exclusively from the verified private bundle — never from system `PATH` and never via a shell. Each runs with a cleared environment, private 0700 temp/home directories, resource limits, its own process group, and (Linux x86-64) a seccomp filter that denies IP sockets and `io_uring`.

---

## 💻 System Requirements

- **Operating System**: Ubuntu 24.04 LTS (x86_64) or compatible Linux distribution.
- **Display Server**: X11 for global triggers (active XDND drag destination under KDE Plasma X11). On Wayland global triggers are disabled; the tray, Dolphin ServiceMenu, Nautilus action, and in-app entry points remain.
- **Desktop Libraries**: GTK 4.14+ and libadwaita 1.5+ from the host Ubuntu runtime (not bundled).

---

## 🏗️ Building from Source

### 1. Install System Dependencies
```bash
sudo apt update
sudo apt install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev
```

### 2. Compile Workspace
```bash
# Debug build
cargo build --locked -p entropy-app

# Optimized release binary
cargo build --locked --release -p entropy-app
```
The compiled release executable is generated at `target/release/entropy`.

### 3. Run Test Suite
```bash
# Workspace unit and integration tests:
cargo test --workspace

# Packaging integrity tests:
python3 scripts/test-package-appimage.py
python3 scripts/test-install-user.py

# Nested Xvfb XDND drag-and-drop integration tests:
python3 scripts/test-xdnd-drag-nested.py
```

### Experimental Tauri migration

GTK remains the supported frontend. The `tauri-migration` branch is incomplete;
do not replace an installed GTK application with this build. Both crates name
their executable `entropy`, so build them separately into distinct target directories.
The application version remains 0.2.0.

Architecture: conversion core and engine processing are reused unchanged by both
frontends. `entropy-desktop` contains the native orchestration (gestures, XDND, file
actions, sharing, startup) extracted from GTK and shared by GTK and Tauri.
Known shared-backend limits—older PPT/XLS detection and XLSX→ODS `mimetype`
compression—are not frontend migration defects;
they are tracked separately in `docs/ACCEPTANCE.md` and are not waived. Mixed-format
selections follow a no-wheel policy in every category and trigger.

Ubuntu build prerequisites additionally include WebKitGTK 4.1, GTK 3 and the tray runtime:

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev
npm --prefix crates/entropy-tauri/ui ci --ignore-scripts
npm --prefix crates/entropy-tauri/ui run build
CARGO_TARGET_DIR=/tmp/entropy-tauri-build cargo build --locked -p entropy-tauri --features custom-protocol
ENTROPY_INSTALL_ROOT=/absolute/path/to/verified/bundle/usr /tmp/entropy-tauri-build/debug/entropy
```

Normal launches open Welcome until onboarding is completed, then Settings.
Pass `--daemon` to keep the main window hidden and open it from the tray.
`custom-protocol` embeds the built local frontend instead of requiring a dev server.
No engine resolution falls back to system PATH. The target directory above is
temporary; choose a persistent directory for a retained build.

Focused native diagnostics run on a private display via the wrapper, with explicit paths and no screenshots (never the user's display):

```bash
export ENTROPY_INSTALL_ROOT=/absolute/verified/bundle/usr
# Image diagnostic; swap in --convert-media or --convert-office
# (focused Office rerun: --convert-office --convert-office-routes pdf-pages,pdf-md)
python3 scripts/with-private-display.py --xvfb /absolute/path/to/Xvfb -- \
  python3 scripts/smoke-tauri-wheel.py --binary /absolute/path/to/entropy \
  --xdotool /absolute/path/to/xdotool --window-manager /usr/bin/kwin_x11 --convert-images
# Settings diagnostic
python3 scripts/with-private-display.py --xvfb /absolute/path/to/Xvfb -- \
  python3 scripts/smoke-tauri.py --binary /absolute/path/to/entropy \
  --xdotool /absolute/path/to/xdotool --window-manager /usr/bin/kwin_x11 \
  --check-settings --check-native-pickers
```

On a **native Windows** developer machine with the Rust MSVC toolchain, Visual
Studio C++ build tools, Node/npm and an already installed WebView2 runtime:

```powershell
npm --prefix crates/entropy-tauri/ui ci --ignore-scripts
npm --prefix crates/entropy-tauri/ui run build
$env:CARGO_TARGET_DIR = "$env:TEMP\entropy-tauri-build"
cargo build --locked -p entropy-tauri --features custom-protocol
$env:ENTROPY_INSTALL_ROOT = "C:\absolute\path\to\verified\bundle\usr"
& "$env:CARGO_TARGET_DIR\debug\entropy.exe"
```

#### Tauri packages (separate from the GTK release)

Both packages carry the same private engine bundle as the GTK release (engines, libraries,
fonts and `share/entropy/engine-manifest.json`; the runtime resolves it beside the executable,
never from `PATH`) and use their own names, so the GTK package is never overwritten:

| | GTK (retained) | Tauri (migration) |
| :--- | :--- | :--- |
| Ubuntu package | `entropy_<v>_amd64.deb`, `/opt/entropy`, `/usr/bin/entropy` | `entropy-tauri_<v>_amd64.deb`, `/opt/entropy-tauri`, `/usr/bin/entropy-tauri` |
| Windows installer | `Entropy-<v>-x64-setup.exe` (Inno Setup, `Program Files\Entropy`) | `entropy-tauri_<v>_x64-setup.exe` (NSIS, `Program Files\Entropy Tauri Preview`) |

The Tauri package does not install the system autostart entry (the GTK package owns it); enable
autostart from Settings. GTK and Tauri share the per-user settings, history and the
`io.entropy.Entropy.desktop` autostart / Dolphin-menu file names, so use one frontend at a time.
The package version stays `0.2.0`; CI builds append `-ci.<run>`.

Ubuntu 24.04 `.deb` (needs `docker` for the pinned engine build, or `--stage` with an existing
verified stage; plus Node/npm, Rust, `dpkg-deb`, `readelf` and the Tauri development libraries above):

```bash
scripts/ci/build-tauri-linux.sh 0.2.0 dist-tauri                      # builds the pinned engine stage in docker
scripts/ci/build-linux-release.sh --stage-only /abs/engine-stage      # or: stage once ...
scripts/ci/build-tauri-linux.sh 0.2.0 dist-tauri --stage /abs/engine-stage   # ... and reuse it
scripts/test-tauri-deb-clean.sh dist-tauri/entropy-tauri_0.2.0_amd64.deb 24.04   # docker: install, ldd, --version, remove
```

The binary is built into `target/tauri` (override with `CARGO_TARGET_DIR`) with the frontend
embedded. The package depends on the distribution's WebKitGTK 4.1, GTK 3, libsoup 3, D-Bus,
ayatana appindicator, `xdg-desktop-portal` and a sound player (`pipewire-bin`, else
`pulseaudio-utils` or `alsa-utils`), plus `libc6` at least 2.39 (higher if the build host's glibc
raised the binary's requirement). Nothing is downloaded at install or run time. There is **no
AppImage for Tauri**: the existing AppImage stage bundles the GTK 4 closure and cannot carry
WebKitGTK and its helper processes without a new design.

Windows installer, on a native Windows host only (Wine and Linux cross-packaging of this installer
are unsupported). First stage the pinned Windows engines on Linux (no Windows tool is run there),
then build natively:

```bash
scripts/ci/build-tauri-windows-stage.sh /abs/stage-out   # entropy-windows-engine-stage.tar + .sha256
```

```powershell
cargo install tauri-cli --version "=2.12.6" --locked
npm --prefix crates/entropy-tauri/ui ci --ignore-scripts
mkdir C:\engine-stage; tar -xf entropy-windows-engine-stage.tar -C C:\engine-stage
python scripts/build-tauri-windows.py --stage C:\engine-stage --version 0.2.0 --output-dir dist-tauri
```

The installer is NSIS and per-machine (the runtime only trusts engines under Program Files).
WebView2 is a prerequisite: the installer contains no bootstrapper or browser runtime and never
downloads one, and `packaging/tauri/nsis-hooks.nsh` stops the install with a clear message
(non-zero exit when silent) if the runtime is absent. There is no MSI target. The Tauri build
tooling itself downloads NSIS at build time on the CI runner; the installer does not.

CI: `.github/workflows/ci.yml` builds the frontend and installs the Tauri development libraries
for the Ubuntu job and lints `entropy-tauri` on a native Windows runner; the manual
`.github/workflows/tauri-package.yml` builds both packages as artifacts and never publishes them.
`.github/workflows/release.yml` is unchanged; the GTK release script only gained an additive
`--stage-only` mode and its package/installer paths are untouched.

Quick checks (seconds, no network, no Tauri CLI, no install):

```bash
python3 scripts/test-package-tauri.py
```

The current engine-bearing preview `.deb` has been built and its extracted payload
independently hash-checked. The packaged release passed real Dolphin hold/release,
cancellation and XDND conversion on a private display, including automatic private
engine-root discovery without an environment override. This is not clean-desktop
or visual acceptance; the installed GTK application remains untouched.
The real package also passed fresh Ubuntu 24.04 container install, dependency and
library resolution, version and removal checks. Its standard `copyright` file
retains the unchanged license and engine notices even in minimal images that
filter other documentation.

**Still unverified:** no package above has been installed on a clean Ubuntu machine with a
desktop session; the NSIS installer, its WebView2 prerequisite check and the app have not yet
been run on native Windows; and the human visual/interaction acceptance gates are open. The
Windows runtime, DPI, clipboard, drop and visual checks are user-owned and deferred; they are
neither passed nor missing implementation. No release, push or install is made now; later
builds or releases happen only on the user's explicit start and authorization. The
`test-tauri-deb-clean.sh` check proves dependency resolution, file layout, library resolution
and removal only, not that the wheel, tray, WebKit rendering or conversions work. No Tauri
install/replacement command is provided until packaging and feature parity pass.

Nonvisual GUI checks must use a private display and session bus:

```bash
python3 scripts/with-private-display.py --xvfb /absolute/path/to/Xvfb -- cargo test --locked --workspace
python3 scripts/with-private-display.py --xvfb /absolute/path/to/Xvfb -- \
  python3 scripts/smoke-tauri.py --binary /absolute/path/to/entropy --xdotool /absolute/path/to/xdotool
```

The tray smoke checks registration, Open and Quit without screenshots or pixel inspection.
Human visual approval, hold-to-visible latency and native Windows runtime checks are separate gates.


### 4. Build Standalone AppImage & Package
```bash
python3 scripts/package-appimage.py \
    --binary target/release/entropy \
    --staged-engines /tmp/entropy-native-engine-stage \
    --output-dir dist-native \
    --allow-dependency "lib.*"
```

---

## 📚 Technical Documentation

- [Architecture & Boundaries](docs/ARCHITECTURE.md)
- [Packaging Guide](docs/PACKAGING.md)
- [Building releases](docs/RELEASING.md)
- [Dependency & License Inventory](docs/DEPENDENCIES.md)
- [Supported Formats & Operations Matrix](docs/FORMATS.md)
- [Desktop Integration Architecture](docs/DESKTOP_INTEGRATION.md)
- [Performance Benchmarks](docs/BENCHMARKS.md)
- [Known Limitations](docs/LIMITATIONS.md)

---

## 📄 License

Entropy is free and open-source software licensed under the **GNU Affero General Public License v3.0 or later** (`AGPL-3.0-or-later`). Bundled third-party components (FFmpeg, Ghostscript, QPDF, jpegtran, libheif, libarchive, LibreOffice and its library closure, PDFium) retain their respective licenses as documented in [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md).
