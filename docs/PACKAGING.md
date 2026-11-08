# Packaging Guide: Self-Contained Distribution

Entropy's implemented release target is a self-contained AppDir/AppImage for Ubuntu 24.04-compatible systems. The repository does not contain a Debian package builder.

---

## 1. Distribution Formats

### Primary Format: Standalone AppImage & AppDir

- **Portability**: Runs on Ubuntu 24.04 and compatible glibc-based Linux distributions without root installation.
- **Independence**: FFmpeg, FFprobe, QPDF, Ghostscript, PDFium, and companion libraries are staged into the AppDir. Runtime code uses the first four active engines; PDFium is currently unused.
- **Offline check**: `scripts/package-appimage.py` validates package structure; final release verification must launch the produced artifact with a constrained environment.
- **Desktop Integration**: Ships a `.desktop` entry, scalable SVG icon, and file-manager action assets.

### System-install layout (not a generated Debian package)

The same directory shape can be installed under `/opt/entropy`, but this repository does not produce or verify a `.deb`.

### Per-user native install

`scripts/install-user.py` publishes a validated AppDir without root:

```bash
python3 scripts/install-user.py \
    --appdir /path/to/io.entropy.Entropy.AppDir
```

The default destination is `$XDG_DATA_HOME/entropy/app` (normally
`~/.local/share/entropy/app`). The installer verifies the package and engine
manifest, copies to a sibling staging directory, validates the staged copy,
then atomically publishes it. Existing installs and integration files are
refused unless `--replace` is explicit; replacements retain timestamped
backups. It installs the desktop launcher, application icon, X11 tray-daemon
autostart entry, Dolphin ServiceMenus, and Nautilus script. `AppRun` remains
the stable launcher so `APPDIR`, private libraries, and
`ENTROPY_INSTALL_ROOT` are always established.

---

## 2. Directory Layout Inside AppDir / Installation Root

```text
/opt/entropy/ (or io.entropy.Entropy.AppDir/usr/)
├── bin/
│   └── entropy                      # Compiled Rust release binary (8.4 MiB)
├── engines/
│   ├── ffmpeg                       # Verified FFmpeg executable (chmod 0755)
│   ├── ffprobe                      # Verified FFprobe executable (chmod 0755)
│   ├── qpdf                         # Verified QPDF executable (chmod 0755)
│   └── gs                           # Verified Ghostscript executable (chmod 0755)
├── lib/
│   ├── libpdfium.so                 # Staged manifest component; currently unused by runtime code
│   └── engine-libraries/            # Companion shared libraries
│       ├── libbrotlicommon.so.1
│       ├── libbrotlidec.so.1
│       ├── libbz2.so.1.0
│       ├── libexpat.so.1
│       ├── libfontconfig.so.1
│       ├── libfreetype.so.6
│       ├── libgcc_s.so.1
│       ├── libjpeg.so.8
│       ├── libpng16.so.16
│       ├── libstdc++.so.6
│       └── libz.so.1
└── share/
    ├── applications/
    │   └── io.entropy.Entropy.desktop
    ├── icons/hicolor/scalable/apps/
    │   └── io.entropy.Entropy.svg
    ├── licenses/                    # Upstream license notices for all components
    │   ├── ffmpeg/
    │   ├── ghostscript/
    │   ├── pdfium/
    │   └── qpdf/
    └── entropy/
        └── engine-manifest.json     # Cryptographic integrity manifest (chmod 0644)
```

---

## 3. Cryptographic Manifest Verification

When Entropy launches, the application core reads `share/entropy/engine-manifest.json` and performs rigorous security validation:
1. **Schema Check**: Verifies schema version and engine descriptors.
2. **Path Sanitization**: Ensures all paths are strictly relative and stay within the installation prefix.
3. **Permission Check**: Verifies that binaries are not writable by group or world (`st_mode & 0o022 == 0`).
4. **Hash Check**: Computes the SHA-256 digest of each engine binary and companion library and asserts match against the manifest.
5. **Fail-Closed**: If any hash fails or a required binary is missing/tampered with, the application reports a structured error and refuses execution. It **never** falls back to host `/usr/bin` or `PATH`.

---

## 4. Building the Package

### Step 1: Stage the Engines

Use `scripts/stage-engines.py` to bundle precompiled engines and companions into a validated directory:

```bash
python3 scripts/stage-engines.py \
    --dest-dir /path/to/staged-engines \
    --ffmpeg /path/to/ffmpeg \
    --ffprobe /path/to/ffprobe \
    --qpdf /path/to/qpdf \
    --gs /path/to/gs \
    --libpdfium /path/to/libpdfium.so \
    --ghostscript-resources /path/to/gs-resources \
    --license-dir packaging/licenses
```

### Step 2: Build the Release Binary

```bash
cargo build --release --workspace
```

### Step 3: Package into AppDir & AppImage

```bash
python3 scripts/package-appimage.py \
    --binary target/release/entropy \
    --staged-engines /path/to/staged-engines \
    --appimagetool /path/to/appimagetool \
    --output-dir dist
```

This pipeline:
- assembles the AppDir transactionally;
- gathers desktop assets, GSettings schemas, icons, and required libraries;
- excludes host glibc and the dynamic loader;
- audits the staged manifest and package contents; and
- invokes `appimagetool`, with `SOURCE_DATE_EPOCH` available for reproducible timestamps.

---

## 5. Clean Environment Verification

To verify that the packaged AppImage does not leak dependencies into the host:

```bash
# 1. Unset PATH completely
env -i HOME=/tmp PATH="" ./dist/Entropy-x86_64.AppImage --help

# 2. Run under headless Xvfb with zero host utilities
python3 -c '
import subprocess, os
env = {"DISPLAY": ":99", "PATH": "", "HOME": "/tmp"}
proc = subprocess.run(["./dist/Entropy-x86_64.AppImage", "--version"], env=env, capture_output=True, text=True)
assert proc.returncode == 0
print("Clean environment verification passed!")
'
```

---

## 6. Unavoidable Operating System Requirements

The application relies only on standard desktop Linux infrastructure available by default on Ubuntu 24.04 LTS:
- Linux kernel 6.8+ (x86_64).
- Glibc 2.39+ and standard dynamic loader.
- GTK 4.14+ and Libadwaita 1.5+ shared libraries (or bundled runtime).
- Running X11 display server or Wayland compositor (GNOME Shell, Mutter, KWin).
