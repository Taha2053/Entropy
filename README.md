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

Ubuntu build prerequisites additionally include WebKitGTK 4.1, GTK 3 and the tray runtime:

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev
npm --prefix crates/entropy-tauri/ui ci --ignore-scripts
npm --prefix crates/entropy-tauri/ui run build
CARGO_TARGET_DIR=/tmp/entropy-tauri-build cargo build --locked -p entropy-tauri --features custom-protocol
ENTROPY_INSTALL_ROOT=/absolute/path/to/verified/bundle/usr /tmp/entropy-tauri-build/debug/entropy
```

The daemon starts with its main window hidden; open it from the tray.
`custom-protocol` embeds the built local frontend instead of requiring a dev server.
No engine resolution falls back to system PATH. The target directory above is
temporary; choose a persistent directory for a retained build.

On a **native Windows** developer machine with the Rust MSVC toolchain, Visual
Studio C++ build tools, Node/npm and an already installed WebView2 runtime:

```powershell
npm --prefix crates/entropy-tauri/ui ci --ignore-scripts
npm --prefix crates/entropy-tauri/ui run build
$env:CARGO_TARGET_DIR = \"$env:TEMP\\entropy-tauri-build\"
cargo build --locked -p entropy-tauri --features custom-protocol
$env:ENTROPY_INSTALL_ROOT = \"C:\\absolute\\path\\to\\verified\\bundle\\usr\"
& \"$env:CARGO_TARGET_DIR\\debug\\entropy.exe\"
```

These Windows commands are build instructions, not a claim of native validation.
NSIS/MSI engine-resource packaging, clean offline Windows provisioning and clean
Ubuntu package installation remain unaccepted. The Tauri Windows config disables
WebView2 bootstrapper downloads and requires the runtime to be installed beforehand.
No Tauri install/replacement command is provided until packaging and feature parity pass.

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
