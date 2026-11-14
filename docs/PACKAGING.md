# Packaging Guide: Self-Contained Distribution

Entropy's implemented release target is a self-contained AppDir/AppImage for Ubuntu 24.04-compatible systems.

---

## 1. Directory Layout Inside AppDir / Installation Root

```text
/opt/entropy/ (or io.entropy.Entropy.AppDir/usr/)
├── bin/
│   └── entropy                      # Compiled Rust release binary
├── engines/
│   ├── ffmpeg                       # Verified FFmpeg executable
│   ├── ffprobe                      # Verified FFprobe executable
│   ├── qpdf                         # Verified QPDF executable
│   ├── gs                           # Verified Ghostscript executable
│   ├── jpegtran                     # Verified JPEGtran executable
│   └── libreoffice/                 # Verified LibreOffice runtime tree
│       └── program/
│           └── soffice.bin          # Private main LibreOffice executable
├── lib/
│   ├── libpdfium.so                 # Staged manifest component
│   ├── engine-libraries/            # Companion shared libraries (libarchive, libheif, etc.)
│   └── heif/
│       plugins/                     # Verified libheif codec plugins
└── share/
    ├── entropy/
        ├── fonts/                   # Bundled Noto fonts & standalone fonts.conf
        │   └── fonts.conf
        └── engine-manifest.json     # Cryptographic integrity manifest
```

---

## 2. Staging and RPATH Relocation

Using `scripts/stage-engines.py` with `--patchelf`, copies of all staged ELF binaries and libraries undergo deterministic `DT_RPATH` adjustment to ensure private bundle isolation:
- Engine binaries: `$ORIGIN/../lib/engine-libraries`
- LibreOffice runtime bins: `$ORIGIN/../../../lib/engine-libraries:$ORIGIN/../../lib/engine-libraries:$ORIGIN`
- Companion libraries: `$ORIGIN`
- HEIF plugins: `$ORIGIN/../../lib/engine-libraries:$ORIGIN`
