# Bundled Engine Packaging and Staging

This directory defines the configuration, licensing obligations, dependency policies,
manifest templates, and update procedures for all third-party processing engines and
companion libraries bundled with Entropy.

---

## 1. Architectural Principles and Security Invariants

Entropy is an offline, self-contained desktop utility. In accordance with `AGENTS.md`,
`docs/ARCHITECTURE.md`, and `docs/DEPENDENCIES.md`:

1. **Private Installation Closure:** All processing engines (`ffmpeg`, `ffprobe`, `qpdf`,
   `gs`, `jpegtran`, `heif-dec`, `heif-enc`, `bsdtar`, LibreOffice `soffice.bin`), `libpdfium.so`,
   their companion shared libraries, and HEIF plugins are installed exclusively under the
   private installation root.
2. **Never Search `PATH`:** Entropy never discovers or executes processing engines from system
   directories or via `PATH`. All invocations use absolute paths verified at runtime against
   `share/entropy/engine-manifest.json`.
3. **Native ELF RPATH Relocation (`patchelf`):** Staged ELF binaries and shared libraries have their
   `DT_RPATH` rewritten via build-time `patchelf` on independent copies (never mutating source binaries)
   to `$ORIGIN`-relative private directories only (`lib/engine-libraries`, `engines/libreoffice/program`).
   The exact per-directory RPATHs are listed in `docs/PACKAGING.md`.
4. **Symlink Rejection & Safe Permissions:** All bundled engines and libraries must be regular x86-64 ELF files.
   Symlinks and group- or world-writable files or ancestors (`mode & 0o022 != 0`) are rejected.
5. **Mandatory Resource & Font Staging:** Ghostscript requires `share/ghostscript`
   (`Resource/Init/gs_init.ps`, `Resource/Font/`, `iccprofiles/`); LibreOffice requires its
   `engines/libreoffice` tree and `share/entropy/fonts/` with `fonts.conf`.

---

## 2. Bundled Component Inventory & Build Configurations

- **FFmpeg / FFprobe:** GPL-3.0-or-later standalone executables (required).
- **qpdf:** Apache-2.0 lossless PDF optimizer (optional; `lopdf` fallback).
- **Ghostscript:** AGPL-3.0-or-later; ROM-resource build (`scripts/fetch-ghostscript.py`,
  `--disable-fontconfig`, drivers `pdfwrite,png16m,jpeg`) plus `share/ghostscript` (required).
- **PDFium:** BSD-3-Clause; required by the stager CLI but not called by any runtime backend.
- **jpegtran:** libjpeg-turbo, IJG AND BSD-3-Clause; lossless JPEG transforms (required).
- **heif-dec / heif-enc:** libheif CLIs (MIT; libheif LGPL-3.0-or-later) with plugins
  `aomdec`, `aomenc`, `x265`, `libde265` for HEIC/AVIF (required). Ubuntu's `heif-convert`
  is staged as `heif-dec`.
- **bsdtar:** libarchive, BSD-2-Clause; converts RAR input to a PAX tar for Rust validation (required).
- **LibreOffice:** MPL-2.0, 24.2 (`engines/libreoffice/program/soffice.bin`); presentation → PDF and
  PDF → PPTX/DOCX (required). Pulls in many system libraries whose licenses must be reviewed
  (see `docs/DEPENDENCIES.md`).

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
    --heif-dec /path/to/heif-dec \
    --heif-enc /path/to/heif-enc \
    --bsdtar /path/to/bsdtar \
    --libheif /path/to/libheif.so \
    --libarchive /path/to/libarchive.so \
    --heif-plugins /path/to/heif/plugins \
    --ghostscript-resources /path/to/gs-share \
    --libreoffice-root /path/to/libreoffice \
    --libreoffice-resource-source /usr/share/libreoffice \
    --office-fonts /path/to/noto-fonts \
    --component-metadata /path/to/metadata.json \
    --allow-dependency 'libfoo.so.*' \
    --patchelf /usr/bin/patchelf
```

`--libreoffice-resource-source` is repeatable and names reviewed external roots that the
LibreOffice tree links into. `--component-metadata` supplies version, SPDX license, and source
for components/SONAMEs not covered by `manifest.template.json`. Run `--help` for the full list.
