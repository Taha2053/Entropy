# Known Limitations

This document outlines architectural and operational boundaries of the current release. Entropy prioritizes reliable, verified operations over unverified edge cases.

---

## 1. Wayland Desktop Integration Constraints

- **Desktop-Wide Activation**: Under Wayland, security isolation prevents any application from intercepting global keyboard/mouse state or freely positioning overlay windows anywhere on the screen without compositor-specific privileges.
- **Current Behavior**: The radial action wheel is triggered and displayed inside Entropy's native application window, where it works reliably and responsively.
- **Desktop Actions**: File manager integrations (GNOME Nautilus scripts, KDE Dolphin servicemenus) allow opening selected files directly into Entropy, which automatically detects formats and readies the wheel.
- **Future Direction**: Global shortcuts and overlays will utilize the XDG Global Shortcuts Portal and Wayland Layer Shell protocols as they stabilize across GNOME and KDE.

---

## 2. Platform Scope

- **Initial Release Target**: Ubuntu 24.04 LTS (x86_64).
- **Other Platforms**: The processing core (`entropy-core`, `entropy-engine`) is OS-independent and compiles cleanly on other targets, but native platform packaging and UI adapters for Windows (WinUI/Qt) and macOS (AppKit/Swift) are deferred to future milestones.

---

## 3. Formats & Codecs

- **Hardware Acceleration**: Media encoding currently utilizes CPU-based encoders (e.g. libx264, libvpx-vp9). Hardware acceleration (VA-API, NVENC, QuickSync) is not enabled in the bundled build to guarantee reproducible cross-hardware stability without vendor driver conflicts.
- **Encrypted Archives**: Reading password-protected ZIP or 7z archives is currently restricted; password prompts are supported for encrypted PDF files in the PDF Organizer, but not for ZIP files.
- **Proprietary Media Formats**: Legacy proprietary formats (such as RealMedia, Windows Media Audio 9 Lossless) are excluded from the default capability matrix.

---

## 4. PDF Vector Preservation Limits

- **Structural Editing**: Reordering, splitting, merging, and page rotation preserve all vector graphics, embedded fonts, and selectable text via QPDF.
- **Lossy Compression**: When the user explicitly selects lossy PDF compression, Ghostscript downsamples raster images to the selected DPI. Text and vector paths are preserved where possible, but embedded complex PostScript operators may be flattened by the PDF interpreter.
