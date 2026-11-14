# Entropy

**Entropy** is a universal, high-performance, privacy-first desktop file utility for Ubuntu 24.04 and compatible Linux systems. It unifies file conversion, compression, optimization, batch organization, and document manipulation into one cohesive, native desktop experience.

> **Product Philosophy: Powerful processing. Zero friction. Everything local.**

---

## ⚡ Quick Start: Download & Run (Alpha)

Entropy packages its processing engines privately, including FFmpeg, FFprobe, QPDF, and Ghostscript. A compatible Linux desktop runtime is required; optional Bluetooth sharing and Terminal actions use installed local desktop applications.

### Option 1: Standalone `.AppImage` (Recommended)
Download `Entropy-x86_64.AppImage`, make it executable, and run:

```bash
chmod +x Entropy-x86_64.AppImage
./Entropy-x86_64.AppImage
```

### Option 2: Portable `.tar.gz` Bundle
Download `Entropy-v0.1.0-alpha.1-x86_64.tar.gz`, unpack, and run:

```bash
tar -xzf Entropy-v0.1.0-alpha.1-x86_64.tar.gz
cd Entropy-v0.1.0-alpha.1-x86_64

# Run immediately:
./AppRun

# (Optional) Integrate with your desktop menus & Dolphin file manager without root:
python3 scripts/install-user.py --appdir .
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
1. **Drag & Drop (KDE Dolphin / X11)**:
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
Global wheel triggers remain X11-only; Wayland uses the in-app/context-menu
entry points.
---

## 🛠️ File-Processing Capabilities

Every processing operation runs strictly on your machine using mature, audited, bundled engines:

| Category | Supported Formats | Operations |
| :--- | :--- | :--- |
| **Images** | PNG, JPEG, WebP, AVIF, TIFF, BMP | Format conversion, lossless compression (Oxipng), adjustable lossy encoding, resize, crop, rotate, EXIF metadata removal. |
| **Video** | MP4, WebM, MKV, AVI, MOV | Transcoding, presets (High Quality, Balanced, Small File, Web Optimized), bitrate & resolution adjustment, trim, audio extraction, remove audio, GIF generation. |
| **Audio** | MP3, WAV, FLAC, OGG, Opus, AAC | Transcoding, bitrate adjustments, audio trimming, lossless preservation, metadata inspection & scrubbing. |
| **PDF Documents** | PDF | Dedicated visual page organizer (drag-and-drop page reordering, page extraction, rotation, split, merge), lossless structural optimization (QPDF), lossy raster compression (Ghostscript). |
| **Archives** | ZIP, TAR, GZIP | Secure creation, inspection, and extraction with built-in path-traversal safeguards and zip-bomb protection. |
| **File Utilities** | Any file / directory | Cryptographic deduplication (BLAKE3), batch renaming, filename normalization, metadata inspection. |

---

## 🔒 Privacy & Safety Guarantees

- **100% Offline & Private**: Zero telemetry, zero analytics, zero external network connections, zero cloud fallbacks. Your files never leave your computer.
- **Originals Always Preserved**: Operations stage outputs beside destination files and publish using Linux atomic filesystem primitives (`SYS_renameat2` with `RENAME_NOREPLACE`). Existing files are never silently overwritten.
- **Sandboxed Path Resolution**: Processing engines (FFmpeg, FFprobe, QPDF, Ghostscript) resolve exclusively from the private installation bundle — never from system `PATH` and never via shell interpolation.

---

## 💻 System Requirements

- **Operating System**: Ubuntu 24.04 LTS (x86_64) or compatible Linux distribution.
- **Display Server**: X11 or Wayland (active XDND drag destination supported under KDE Plasma X11; file manager ServiceMenu and GUI workspaces supported across all environments).
- **Desktop Libraries**: GTK 4.14+ and Libadwaita 1.5+ (pre-bundled in release packages).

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
cargo build --workspace

# Optimized release binary
cargo build --release --workspace
```
The compiled release executable is generated at `target/release/entropy`.

### 3. Run Test Suite
```bash
# 426 workspace unit and integration tests:
cargo test --workspace

# Packaging integrity tests:
python3 scripts/test-package-appimage.py
python3 scripts/test-install-user.py

# Nested Xvfb XDND drag-and-drop integration tests:
python3 scripts/test-xdnd-drag-nested.py
```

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
- [Dependency & License Inventory](docs/DEPENDENCIES.md)
- [Supported Formats & Operations Matrix](docs/FORMATS.md)
- [Desktop Integration Architecture](docs/DESKTOP_INTEGRATION.md)
- [Performance Benchmarks](docs/BENCHMARKS.md)
- [Known Limitations](docs/LIMITATIONS.md)

---

## 📄 License

Entropy is free and open-source software licensed under the **GNU Affero General Public License v3.0 or later** (`AGPL-3.0-or-later`). Bundled third-party components (FFmpeg, Ghostscript, QPDF) retain their respective open-source licenses as documented in [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md).
