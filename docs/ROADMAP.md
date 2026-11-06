# Development Roadmap & Security Update Process

---

## 1. Development Roadmap

### Phase 1: Ubuntu 24.04 Production Release (Completed)
- Rust GTK4 / Libadwaita native desktop interface.
- Three modifier-driven radial wheels (Shift = Conversion, Ctrl = Tools, Alt = File Actions) with drop-to-execute confirmation.
- Visual PDF organizer workspace with thumbnail caching and vector preservation.
- Bundled offline engine architecture (FFmpeg, FFprobe, QPDF, Ghostscript, PDFium).
- Self-contained AppImage and AppDir packaging with zero host utility requirements.
- Full privacy with 100% local, offline processing.

### Phase 2: Enhanced Desktop Integration
- **XDG Global Shortcuts Portal**: Native desktop-wide activation shortcut registration via D-Bus portal.
- **Wayland Layer Shell Overlay**: Compositor overlay for GNOME (via Shell extension) and KDE Plasma (via KWin script).
- **Extended Presets**: User-definable custom encoding pipelines and multi-step workflows.

### Phase 3: Cross-Platform Expansion
- **Windows Release**: WinUI 3 or Qt6 frontend binding to the existing `entropy-core` and `entropy-engine` crates.
- **macOS Release**: Native AppKit / SwiftUI frontend binding to the Rust engine core.
- **Hardware Acceleration**: Optional VA-API / NVENC / VideoToolbox media acceleration when supported by host drivers.

---

## 2. Dependency & Engine Security Update Process

All bundled engines and dynamic libraries in Entropy are strictly decoupled from host operating system packages to prevent supply-chain breakage. When an upstream vulnerability (CVE) is disclosed in a bundled engine, the following deterministic procedure must be followed:

1. **Vulnerability Evaluation**:
   - Assess severity and impact on Entropy's sandboxed, offline environment.
   - Determine if the affected component requires a patch or version bump.

2. **Source Build & Validation**:
   - Recompile the patched engine binary using the reproducible build recipes in `packaging/engines/`.
   - Ensure configure flags maintain license compliance (e.g. LGPL compliance for FFmpeg).

3. **Staging & Hash Generation**:
   - Run `scripts/stage-engines.py` with the updated engine binary.
   - `stage-engines.py` automatically recomputes SHA-256 cryptographic hashes and updates `share/entropy/engine-manifest.json`.

4. **Automated Regression Testing**:
   - Run the complete Rust test suite: `cargo test --workspace`.
   - Run real engine integration tests: `ENTROPY_MEDIA_TEST_BUNDLE=/path/to/staged-engines cargo test --test media_real -- --ignored`.
   - Run malicious input tests (e.g. malformed PDFs, zip bombs, invalid media streams) to ensure engines fail closed gracefully.

5. **Packaging & Offline Verification**:
   - Re-run `scripts/package-appimage.py` to produce a new AppImage.
   - Execute the offline smoke test with `PATH=""` to verify bundle self-containment.
   - Release the updated AppImage with signed release checksums.
