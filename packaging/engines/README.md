# Bundled Engine Packaging and Staging

This directory defines the configuration, licensing obligations, dependency policies,
manifest templates, and update procedures for all third-party processing engines and
companion libraries bundled with Entropy.

---

## 1. Architectural Principles and Security Invariants

Entropy is an offline, self-contained desktop utility. In accordance with `AGENTS.md`,
`docs/ARCHITECTURE.md`, and `docs/DEPENDENCIES.md`:

1. **Private Installation Closure:** All processing engines (`ffmpeg`, `ffprobe`, `qpdf`,
   `gs`, `pdfium`, `jpegtran`, `libreoffice`) and their companion shared libraries / HEIF plugins are
   installed exclusively under the private installation root.
2. **Never Search `PATH`:** Entropy never discovers or executes processing engines from system
   directories or via `PATH`. All invocations use absolute paths verified at runtime against
   `share/entropy/engine-manifest.json`.
3. **Native ELF RPATH Relocation (`patchelf`):** Staged ELF binaries and shared libraries have their
   `DT_RPATH` adjusted via build-time `patchelf` on independent copies (never mutating source binaries)
   to point to `$ORIGIN` and relative private library directories (`lib/engine-libraries`), ensuring
   isolated namespace closure without host system library leakage or unverified path lookups.
4. **Symlink Rejection & Safe Permissions:** All bundled binaries and libraries must be regular ELF files.
   Symlinks and group- or world-writable files (`mode & 0o022 != 0`) are strictly rejected.
5. **Mandatory Resource & Font Staging:** Ghostscript and LibreOffice engines require verified resource
   inventories (gs_init.ps, fonts, ICC profiles) and standalone fontconfig configuration (`share/entropy/fonts/fonts.conf`)
   prior to publishing.

---

## 2. Bundled Component Inventory & Build Configurations

- **FFmpeg / FFprobe:** GPL-3.0-or-later standalone executables.
- **qpdf:** Apache-2.0 structured PDF CLI engine.
- **Ghostscript:** AGPL-3.0-or-later lossy PDF compression engine requiring mandatory initialized resource tree (`share/ghostscript`).
- **PDFium:** BSD-3-Clause PDF rendering engine library.
- **JPEGtran:** libjpeg-turbo / IJG lossless JPEG transformation engine.
- **LibreOffice:** MPL-2.0 document rendering engine (`engines/libreoffice/program/soffice.bin`), requiring explicit `--office-fonts` staging (`share/entropy/fonts/` with `fonts.conf`).

---

## 3. Staging Tooling (`scripts/stage-engines.py`)

### CLI Syntax
```bash
python3 scripts/stage-engines.py \
    --dest-dir /opt/entropy \
    --ffmpeg /path/to/ffmpeg \
    --ffprobe /path/to/ffprobe \
    --qpdf /path/to/qpdf \
    --gs /path/to/gs \
    --libpdfium /path/to/libpdfium.so \
    --jpegtran /path/to/jpegtran \
    --libreoffice-root /path/to/libreoffice \
    --office-fonts /path/to/noto-fonts \
    --patchelf /usr/bin/patchelf \
    --libheif /path/to/libheif.so \
    --libarchive /path/to/libarchive.so \
    --ghostscript-resources /path/to/gs-resources \
    --heif-plugins /path/to/heif/plugins
```
