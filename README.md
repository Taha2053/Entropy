# Entropy

**Entropy** is a universal, high-performance, privacy-first desktop file utility for Ubuntu 24.04 and compatible Linux distributions. It unifies file conversion, compression, optimization, organization, and manipulation into a cohesive native experience powered by proven processing technologies.

**Product Philosophy: Powerful processing. Zero friction. Everything local.**

---

## Key Features

- **Native file-manager radial wheel on KDE Plasma / X11**:
  - Drag one or more local files or directories from Dolphin.
  - Entropy maps a real XDND v5 Copy-only destination under the cursor and displays the wheel.
  - Tap **Shift** for Conversion, **Ctrl** for Processing Tools, or **Alt** for File Actions while continuing to drag.
  - Release over a wedge to execute. Release in the center/outside the ring, press **Escape**, leave, or cancel to do nothing.
- **Dedicated Visual PDF Organizer**: Import multiple PDFs, rearrange pages with drag-and-drop, delete, duplicate, rotate individual pages, extract selected pages, split documents, full multi-step undo/redo, and validate vector/text preservation upon export.
- **Universal Format Processing**:
  - **Images**: PNG, JPEG, WebP, AVIF, TIFF, BMP. Lossless optimization (e.g. Oxipng), adjustable lossy compression with quality presets, resize, crop, rotate, and EXIF/metadata inspection/scrubbing.
  - **Video**: MP4, WebM, MKV, AVI, MOV. Conversion, user-facing presets (High Quality, Balanced, Small File, Web Optimized), bitrate/resolution adjustment, trimming, frame extraction, audio extraction/removal, and GIF creation.
  - **Audio**: MP3, WAV, FLAC, OGG, Opus, AAC. Format conversion, bitrate adjustment, compression, audio trimming, and metadata inspection/removal.
  - **PDFs**: Structural merge, split, extraction, rotation, organizer export, and validation use in-process `lopdf`; lossless optimization prefers bundled QPDF and falls back to `lopdf`; lossy compression and page rendering use bundled Ghostscript. PDFium is staged by the current packaging pipeline but is not called by the application.
  - **Archives**: ZIP, TAR, and GZIP. Creation, extraction, and inspection include path traversal protection, symlink abuse mitigation, and decompression bomb defenses. RAR, 7z, XZ, BZIP2, and Zstandard are detected as unsupported and are not offered as actions.
  - **File Utilities**: Safe batch renaming, filename normalization, metadata inspection, file-size inspection, and cryptographic-hash duplicate detection via BLAKE3.
- **Self-Contained Processing**: AppImage packaging stages verified FFmpeg, FFprobe, QPDF, Ghostscript, and PDFium artifacts and never searches `PATH`. PDFium is presently staged but unused at runtime.
- **Zero Telemetry, 100% Offline**: All processing occurs strictly on your local machine. No external network connections, no analytics, no accounts.
- **Data Integrity by Default**: Non-destructive workflows preserve original files. Linux atomic publication (`SYS_renameat2` with `RENAME_NOREPLACE`) prevents accidental overwrite races.
- **Native Desktop Integration**: Cobalt visual identity, bundled symbolic wheel icons, light/dark/system theme following, configurable wheel controls, tray daemon, and file-manager fallback actions for KDE Dolphin and GNOME Nautilus.

---

## System Requirements

- **Target Operating System**: Ubuntu 24.04 LTS (x86_64) or compatible desktop Linux.
- **Desktop Environments**: KDE Plasma on X11 supports the global drag destination. Wayland intentionally disables global triggers and retains the tray, settings, and file-manager actions.
- **Core Runtime**: Standard Ubuntu 24.04 desktop libraries: GTK 4.14 and libadwaita 1.5.
- **Engines**: AppImage packaging stages a private engine closure. Source builds need a valid staged engine manifest for external-engine operations.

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

The implemented release pipeline produces an AppDir and standalone AppImage. No Debian package builder exists in this repository:

```bash
python3 scripts/package-appimage.py \
    --binary target/release/entropy \
    --staged-engines /path/to/staged-engines \
    --appimagetool /path/to/appimagetool \
    --output-dir dist
```

For detailed packaging procedures, see [`docs/PACKAGING.md`](docs/PACKAGING.md).

---

## Install and use

### Native per-user install

Build and package the current release, then install the verified AppDir without root:

```bash
cargo build --release --workspace
python3 scripts/package-appimage.py \
    --binary target/release/entropy \
    --staged-engines /path/to/staged-engines \
    --output-dir dist-native
python3 scripts/install-user.py \
    --appdir dist-native/io.entropy.Entropy.AppDir
```

The installer validates engine checksums, stages beside the destination, refuses silent overwrite, and installs:

- the application under `~/.local/share/entropy/app`;
- the Entropy launcher and cobalt application icon;
- login autostart for the windowless tray daemon;
- Dolphin ServiceMenus and the Nautilus script.

Use `--replace` for an explicit update. The previous installation and changed integration files are retained as timestamped backups.

Start the installed daemon immediately:

```bash
~/.local/share/entropy/app/AppRun --daemon
```

### Drag from Dolphin

1. Use an X11 session (`echo \"$XDG_SESSION_TYPE\"` prints `x11`).
2. Drag one or more local files or directories in Dolphin and keep button 1 held.
3. Continue moving beyond the configured threshold. The wheel appears under the cursor after the configured hover delay.
4. Tap **Shift**, **Ctrl**, or **Alt** to choose Conversion, Processing Tools, or File Actions.
5. Move over a supported wedge and release.

Entropy negotiates Copy only with Dolphin. It rejects non-local URIs, missing paths, symlinks, devices, FIFOs, and sockets. Originals are preserved; outputs publish with no-clobber auto-renaming.

### Dolphin action fallback

Select files, right-click, open **Actions → Entropy**, and choose **Convert**, **Processing Tools**, or **File Actions**. The same wheel opens with explicit paths. This works without the global drag trigger and remains the fallback on Wayland.

### Settings and diagnostics

- Open **Entropy** from the application launcher or choose **Settings** from the tray.
- The daemon is windowless while idle; only the tray icon remains.
- Direct overlay smoke: `~/.local/share/entropy/app/AppRun --overlay --wheel conversion -- /absolute/path/image.png`.
- Live drag diagnostics: `~/.local/share/entropy/app/AppRun --daemon 2>&1 | tee /tmp/entropy-daemon.log`.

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
