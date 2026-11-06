# Entropy

**Entropy** is a universal, high-performance, privacy-first desktop file utility for Ubuntu 24.04 and compatible Linux distributions. It unifies file conversion, compression, optimization, organization, and manipulation into a cohesive native experience powered by proven processing technologies.

**Product Philosophy: Powerful processing. Zero friction. Everything local.**

---

## Key Features

- **Modifier + Drag Contextual Radial Wheels**: Entropy's signature interaction model is based on dragging files while holding a modifier key:
  - **Shift + Drag → Conversion Wheel**: Displays supported output formats (WebP, PNG, JPEG, AVIF, TIFF, BMP, MP4, WebM, MP3, WAV, etc.).
  - **Ctrl + Drag → Processing Tools Wheel**: Displays processing operations (Compress, Resize, Crop, Rotate, Trim, Organize PDF, Strip Metadata).
  - **Alt + Drag → File Actions Wheel**: Displays file-management actions (Duplicate, Copy Path, Copy, Move, Inspect, Find Duplicates, Rename).
  - **Drop to Confirm**: Moving the dragged files over a wedge highlights it; dropping confirms and executes immediately without confirmation clicks. Dropping outside or in the center dead-zone cancels safely.
- **Dedicated Visual PDF Organizer**: Import multiple PDFs, rearrange pages with drag-and-drop, delete, duplicate, rotate individual pages, extract selected pages, split documents, full multi-step undo/redo, and validate vector/text preservation upon export.
- **Universal Format Processing**:
  - **Images**: PNG, JPEG, WebP, AVIF, TIFF, BMP. Lossless optimization (e.g. Oxipng), adjustable lossy compression with quality presets, resize, crop, rotate, and EXIF/metadata inspection/scrubbing.
  - **Video**: MP4, WebM, MKV, AVI, MOV. Conversion, user-facing presets (High Quality, Balanced, Small File, Web Optimized), bitrate/resolution adjustment, trimming, frame extraction, audio extraction/removal, and GIF creation.
  - **Audio**: MP3, WAV, FLAC, OGG, Opus, AAC. Format conversion, bitrate adjustment, compression, audio trimming, and metadata inspection/removal.
  - **PDFs**: Lossless structural optimization (via bundled QPDF), clearly labeled lossy compression (via bundled Ghostscript), merging, splitting, page extraction, page rotation, image-to-PDF conversion, and page rendering (via bundled PDFium).
  - **Archives**: ZIP, TAR, GZIP. Creation, extraction, and inspection with path traversal protection, symlink abuse mitigation, and decompression bomb defenses.
  - **File Utilities**: Safe batch renaming, filename normalization, metadata inspection, file-size inspection, and cryptographic-hash duplicate detection via BLAKE3.
- **Completely Self-Contained**: Bundles verified FFmpeg, FFprobe, QPDF, Ghostscript, and PDFium engines. Never searches or requires system-installed conversion utilities from `PATH`.
- **Zero Telemetry, 100% Offline**: All processing occurs strictly on your local machine. No external network connections, no analytics, no accounts.
- **Data Integrity by Default**: Non-destructive workflows preserve original files. Linux atomic publication (`SYS_renameat2` with `RENAME_NOREPLACE`) prevents accidental overwrite races.
- **Native Desktop Integration**: Royal-blue visual identity, light/dark/system theme following, live accent color customizer, accessible contrast (WCAG AA compliant), configurable keyboard shortcuts with conflict detection, and native file manager fallback actions for KDE Dolphin (KIO ServiceMenus) and GNOME Nautilus (Scripts) opening a preselected radial overlay.

---

## System Requirements

- **Target Operating System**: Ubuntu 24.04 LTS (x86_64) or compatible desktop Linux.
- **Desktop Environments**: KDE Plasma 5.27.11 (tested on X11 with Dolphin 23.08.5; Wayland untested) and GNOME (Wayland / X11).
- **Core Runtime**: Standard Ubuntu desktop libraries (`libgtk-4-1`, `libadwaita-1-0`).
- **Engines**: Embedded within the application package (`/opt/entropy` or standalone AppImage). No external tools needed.

---

## Building from Source

### Prerequisites

Install the standard Rust toolchain and GTK4 / Libadwaita development headers:

```bash
sudo apt update
sudo apt install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev
```

### Compile

```bash
# Debug build
cargo build --workspace

# Release build
cargo build --release --workspace
```

The application entry point is `target/release/entropy`.

### Running Tests

```bash
# Run all unit and integration tests across the workspace
cargo test --workspace

# Run real media integration tests against a verified engine root
ENTROPY_MEDIA_TEST_BUNDLE=/path/to/engine/root cargo test --test media_real -- --ignored
```

---

## Packaging

Entropy produces a verified, self-contained standalone AppImage and AppDir containing the release binary, desktop entry, SVG icons, and verified engine manifest:

```bash
python3 scripts/package-appimage.py \
    --binary target/release/entropy \
    --staged-engines /path/to/staged-engines \
    --appimagetool /path/to/appimagetool \
    --output-dir dist
```

For detailed packaging procedures, see [`docs/PACKAGING.md`](docs/PACKAGING.md).

---

## Primary Interaction & Usage Guide

### In-App Interaction: Hold Modifier → Drag Files → Drop to Execute

Within Entropy's application window:
1. **Press and hold a modifier key** on your keyboard:
   - **`Shift`**: Conversion Wheel (format conversion targets).
   - **`Ctrl`**: Processing Tools Wheel (compress, resize, crop, trim, organize PDF).
   - **`Alt`**: File Actions Wheel (duplicate, copy path, copy, move, inspect, find duplicates).
2. **Begin dragging files** into Entropy.
3. **The radial wheel appears automatically**, dynamically presenting contextual actions for the dragged file types.
4. **Move the pointer toward your desired segment** to highlight it.
5. **Drop the files onto the segment** to execute the operation immediately.
6. **Cancellation**: Dropping outside the wheel, dropping in the center cancel zone, or pressing `Escape` cancels with zero file changes.

### Native File Manager Integration (Outcome B Fallback)

Because modern Linux desktop security architectures prevent unprivileged background processes from safely intercepting arbitrary drags across third-party windows, Entropy provides native file manager fallback actions:

1. **Install Integration**:
   ```bash
   entropy --install-service-menus
   ```
   This registers actions under KDE Dolphin (`~/.local/share/kio/servicemenus/entropy.desktop` and legacy `kservices5`) and GNOME Nautilus (`~/.local/share/nautilus/scripts`).

2. **Use from Dolphin**:
   - Select one or more files in Dolphin.
   - Right click → **Entropy (Native Action Fallback)** → Select **Convert (Native Action Fallback)**, **Processing Tools (Native Action Fallback)**, or **File Actions (Native Action Fallback)**.
   - A lightweight, frameless overlay window opens preloaded with your selection.
   - Select a wedge with mouse click or arrow keys + `Enter` to run the task.
   - Switch categories on the fly using `Shift`, `Ctrl`, or `Alt`. Press `Escape` or unfocus to dismiss.
   *(Note: End-to-end runtime verification of Dolphin and overlay integration is pending orchestrator verification.)*

3. **Command-Line Overlay Verification (Manual)**:
   ```bash
   # Test the overlay on any selection directly from the CLI
   entropy --overlay --wheel conversion -- /path/to/image.png
   entropy --overlay --wheel tools -- /path/to/doc.pdf
   entropy --overlay --wheel actions -- /path/to/file.txt
   ```

### Keyboard & In-App Access

- **Keyboard Shortcut**: Press `Space` to open the radial wheel for existing selections, navigate with arrow keys, and press `Enter` to confirm or `Escape` to close.
- **File Picker**: Press `Ctrl+O` or click "Choose Files".
- **Visual PDF Organizer**: Drop PDF files onto **"Organize PDF"** (or hit `Space` → Organize PDF) to rearrange thumbnails, delete, duplicate, rotate, and export validated documents.
- **Settings**: Press `Ctrl+,` to configure themes, accent colors, collision rules, and shortcuts.
---

## Documentation

- [Architecture & Interfaces](docs/ARCHITECTURE.md)
- [Dependency & License Inventory](docs/DEPENDENCIES.md)
- [Supported Formats & Operations Matrix](docs/FORMATS.md)
- [Packaging Guide](docs/PACKAGING.md)
- [Performance Benchmarks](docs/BENCHMARKS.md)
- [Known Limitations](docs/LIMITATIONS.md)
- [Desktop Integration Investigation](docs/DESKTOP_INTEGRATION.md)
- [Roadmap & Security Updates](docs/ROADMAP.md)
---

## License

Entropy is free and open-source software licensed under the GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`). Third-party bundled components retain their respective upstream licenses as documented in [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md).
