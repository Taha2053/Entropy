# Bundled Engine Packaging and Staging

This directory defines the configuration, licensing obligations, dependency policies,
manifest templates, and update procedures for all third-party processing engines bundled
with Entropy.

---

## 1. Architectural Principles and Security Invariants

Entropy is an offline, self-contained desktop utility. In accordance with `AGENTS.md`,
`docs/ARCHITECTURE.md`, and `docs/DEPENDENCIES.md`:

1. **Private Installation Closure:** All processing engines (`ffmpeg`, `ffprobe`, `qpdf`,
   `gs`, `libpdfium.so`) and their companion shared libraries are installed exclusively under
   the private installation root (defaulting to `/opt/entropy/`).
2. **Never Search `PATH`:** Entropy never discovers or executes processing engines from system
   directories or via `PATH`. All invocations use absolute paths verified at runtime against
   `share/entropy/engine-manifest.json`.
3. **No Shell Invocations:** Engines are launched using explicit argument vectors (`Vec<OsString>`)
   with cleared environments (`env_clear`), minimal safe environment variables, and process-group
   isolation.
4. **Symlink Rejection & Safe Permissions:** All bundled engine binaries and libraries must be
   regular ELF files. Symlinks and group- or world-writable files (`mode & 0o022 != 0`) are
   strictly rejected at staging time and refused at runtime startup.
5. **Atomic Publication:** Staging is performed into an isolated temporary workspace and validated
   before publishing to the final destination root. Missing or unsafe inputs abort staging before
   any files are partially published.

---

## 2. Bundled Component Inventory & Build Configurations

Entropy relies on documented Ubuntu 24.04 desktop infrastructure (`glibc`, `GTK 4.14`, `libadwaita 1.5`,
`D-Bus`, and `XDG portals`), but bundles its processing engines and companion libraries.

### 2.1 FFmpeg and FFprobe

- **Component:** FFmpeg / FFprobe (`engines/ffmpeg`, `engines/ffprobe`)
- **Pinned artifact:** `ffmpeg-n8.1.3-34-ga35157abb9-linux64-gpl-8.1.tar.xz`
- **Version / commit:** `8.1.3-34-ga35157abb9` / `a35157abb9`
- **Source:** BtbN FFmpeg Builds release URL in `ffmpeg.lock.json`
- **Observed artifact license label:** `GPL-3.0-or-later`
- **Distribution Model:** Private standalone executables invoked via argument vectors.
- **License discrepancy:** the lock file and manifest template identify a GPL static build. The following flags are the older LGPL-only source-build recipe and were **not** used to produce the pinned BtbN artifact:
  ```bash
  ./configure \
      --prefix=/opt/entropy \
      --bindir=/opt/entropy/engines \
      --libdir=/opt/entropy/lib/engine-libraries \
      --disable-gpl \
      --disable-nonfree \
      --enable-version3 \
      --disable-shared \
      --enable-static \
      --enable-pic \
      --disable-doc \
      --disable-ffplay \
      --disable-autodetect \
      --disable-network \
      --disable-devices \
      --disable-indevs \
      --disable-outdevs \
      --disable-alsa \
      --disable-pulse \
      --disable-libjack \
      --disable-sdl2 \
      --disable-xlib \
      --disable-vdpau \
      --disable-vaapi \
      --enable-zlib \
      --enable-optimizations
  ```

### 2.2 qpdf

- **Component:** qpdf (`engines/qpdf`)
- **Version:** `12.4`
- **Upstream Source:** `https://github.com/qpdf/qpdf/releases/download/v12.4.0/qpdf-12.4.0.tar.gz`
- **License:** Apache License, Version 2.0 (Apache-2.0)
- **License File:** `share/licenses/qpdf/LICENSE.txt`
- **Distribution Model:** Private CLI executable used for structural PDF operations (split, merge,
  linearize, rotate, page manifest extraction) without rasterization.
- **Build Configuration:**
  Built with CMake with minimal dependencies (zlib and jpeg):
  ```bash
  cmake -B build -S . \
      -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_INSTALL_PREFIX=/opt/entropy \
      -DBUILD_SHARED_LIBS=OFF \
      -DREQUIRE_CRYPTO_GNUTLS=OFF \
      -DREQUIRE_CRYPTO_OPENSSL=OFF \
      -DUSE_IMPLICIT_CRYPTO=OFF \
      -DREQUIRE_CRYPTO_NATIVE=ON \
      -DINSTALL_MAN=OFF \
      -DINSTALL_DOC=OFF
  cmake --build build -j$(nproc)
  ```

### 2.3 Ghostscript

- **Component:** Ghostscript (`engines/gs`)
- **Version:** `10.05`
- **Upstream Source:** `https://github.com/ArtifexSoftware/ghostpdl-downloads/releases/download/gs10050/ghostscript-10.05.0.tar.xz`
- **License:** GNU Affero General Public License version 3.0 or later (AGPL-3.0-or-later)
- **License File:** `share/licenses/ghostscript/COPYING`
- **Distribution Model:** Private executable invoked exclusively for explicitly requested
  lossy PDF compression. It is never used for structural PDF manipulation or lossless workflows.
- **Build Configuration:**
  Headless configuration without X11, CUPS, or GTK:
  ```bash
  ./configure \
      --prefix=/opt/entropy \
      --bindir=/opt/entropy/engines \
      --without-x \
      --disable-cups \
      --disable-gtk \
      --disable-fontconfig \
      --without-libpaper \
      --with-drivers=pdfwrite,png16m,jpeg \
      --enable-fontconfig=no \
      --enable-freetype=no \
      --enable-openjpeg=no
  make -j$(nproc)
  ```

### 2.4 PDFium

- **Component:** PDFium (`lib/libpdfium.so`)
- **Version:** `159.0.8138.0`, Chromium revision `8138`
- **Source:** pinned bblanchon binary archive in `pdfium.lock.json`
- **License:** BSD-3-Clause and third-party notices
- **License File:** `share/licenses/pdfium/LICENSE`
- **Current role:** required by the staging and AppImage packaging manifests, but not loaded or called by the Rust runtime. PDF rendering currently uses Ghostscript.

---

## 3. License Obligations and Redistribution Rules

### 3.1 GPL-3.0-or-later (pinned FFmpeg / FFprobe artifact)
- `ffmpeg.lock.json` and `manifest.template.json` label the staged BtbN static artifact `GPL-3.0-or-later`.
- Do not represent this artifact as LGPL-only or claim that the historical `--disable-gpl --disable-nonfree` recipe produced it.
- Distribution must include the applicable GPL notices and corresponding-source offer/material for the exact pinned build. Replacing it with an LGPL build requires a new checksum, manifest license, and captured configure output.

### 3.2 Apache-2.0 (qpdf)
- The Apache-2.0 license text and upstream copyright notice are retained in `share/licenses/qpdf/`.
- Any modifications to upstream qpdf source code are explicitly documented in patch sets under
  `packaging/engines/qpdf/`.

### 3.3 AGPL-3.0-or-later (Ghostscript)
- Ghostscript is an independent program invoked across process boundaries via standard argument
  vectors for lossy PDF compression.
- In accordance with AGPL-3.0 Section 6:
  - Entropy distribution packages accompany or provide a compliant written offer for the complete
    corresponding source code of the bundled Ghostscript release.
  - Complete corresponding source archives, build scripts, and patches are maintained under
    `packaging/engines/ghostscript/`.
  - Upstream copyright notices, warranty disclaimers, and the AGPL-3.0 text are preserved in
    `share/licenses/ghostscript/COPYING`.

### 3.4 BSD-3-Clause (PDFium)
- The BSD-3-Clause copyright notices, condition lists, and disclaimers, along with third-party
  notices for incorporated components, are preserved in `share/licenses/pdfium/LICENSE`.

### 3.5 Project-Level Separation
Under `COPYING-ENGINES.md` and `NOTICE.md`, Entropy's project license (AGPL-3.0-or-later) applies to
Entropy itself and does not expand or modify the independent licenses of bundled third-party engines.

---

## 4. Staging Layout and Manifest Schema

Running `scripts/stage-engines.py` installs into an explicit destination root (e.g., `/opt/entropy`):

```text
<destination-root>/
  engines/
    ffmpeg                       # 0755, regular file
    ffprobe                      # 0755, regular file
    qpdf                         # 0755, regular file
    gs                           # 0755, regular file
  lib/
    libpdfium.so                 # 0755/0644, regular file
    engine-libraries/            # 0755, companion shared libraries
      *.so*                      # 0755, regular files
  share/
    licenses/
      ffmpeg/                    # 0644 license files
      ffprobe/
      qpdf/
      ghostscript/
      pdfium/
    entropy/
      engine-manifest.json       # 0644 runtime manifest
```

### Runtime Manifest Schema (`share/entropy/engine-manifest.json`)

The manifest conforms to the stable `EngineBundle` API contract:

```json
{
  "schema_version": 1,
  "engines": {
    "ffmpeg": {
      "path": "engines/ffmpeg",
      "version": "7.1",
      "sha256": "<64-hex-sha256>",
      "license": "LGPL-2.1-or-later",
      "executable": true,
      "libraries": [
        "lib/engine-libraries/libavcodec.so.61"
      ]
    },
    "ffprobe": {
      "path": "engines/ffprobe",
      "version": "7.1",
      "sha256": "<64-hex-sha256>",
      "license": "LGPL-2.1-or-later",
      "executable": true,
      "libraries": []
    },
    "ghostscript": {
      "path": "engines/gs",
      "version": "10.05",
      "sha256": "<64-hex-sha256>",
      "license": "AGPL-3.0-or-later",
      "executable": true,
      "libraries": []
    },
    "pdfium": {
      "path": "lib/libpdfium.so",
      "version": "chromium-pinned",
      "sha256": "<64-hex-sha256>",
      "license": "BSD-3-Clause",
      "executable": false,
      "libraries": []
    },
    "qpdf": {
      "path": "engines/qpdf",
      "version": "12.4",
      "sha256": "<64-hex-sha256>",
      "license": "Apache-2.0",
      "executable": true,
      "libraries": []
    }
  },
  "libraries": {
    "lib/engine-libraries/libavcodec.so.61": {
      "sha256": "<64-hex-sha256>",
      "license": "LGPL-2.1-or-later"
    }
  }
}
```

---

## 5. Staging Tooling (`scripts/stage-engines.py`)

The staging script deterministically populates the destination root:

### CLI Syntax
```bash
python3 scripts/stage-engines.py \
    --dest-dir /opt/entropy \
    --ffmpeg /path/to/ffmpeg \
    --ffprobe /path/to/ffprobe \
    --qpdf /path/to/qpdf \
    --gs /path/to/gs \
    --libpdfium /path/to/libpdfium.so \
    --ffmpeg-license /path/to/ffmpeg/LICENSE \
    --ffprobe-license /path/to/ffprobe/LICENSE \
    --qpdf-license /path/to/qpdf/LICENSE \
    --gs-license /path/to/ghostscript/COPYING \
    --pdfium-license /path/to/pdfium/LICENSE
```

### Staging Rules and Enforcements
1. **Explicit Absolute Paths:** Engine paths and destination directory must be absolute.
   PATH lookups and relative paths are rejected.
2. **Missing Files:** Any missing engine binary, companion library, or license file aborts execution.
3. **Symlink Rejection:** No input path may be a symlink. Symlinked inputs fail immediately.
4. **Safe Permissions:** All inputs must not be writable by group or world (`mode & 0o022 == 0`).
   Staged executables receive `0755`; staged data and licenses receive `0644`.
5. **Dynamic Dependency Collection:**
   - Evaluates `ldd` exclusively for explicitly supplied engine files.
   - Excludes glibc/loader/kernel runtime libraries (`libc.so.*`, `libm.so.*`, `libpthread.so.*`,
     `ld-linux*.so.*`, `linux-vdso.so.*`, etc.) as documented Ubuntu runtime infrastructure.
   - Verifies all remaining non-system shared libraries against the recognized dependency list.
   - Rejects any unrecognized or missing dependencies.
   - Collects verified companion libraries into `lib/engine-libraries/`.
6. **Collision Avoidance:** Multiple distinct libraries colliding on the same destination filename
   trigger an immediate abort.
7. **Atomic Staging:** Files are assembled in a temporary staging directory and published to
   the destination root only when all checks and SHA-256 computations succeed.

---

## 6. Engine Update Procedure

When upgrading an engine (e.g., security patch, major release):

1. **Upstream Review & Integrity Verification:**
   - Fetch the new release tarball and cryptographic signatures from upstream.
   - Verify PGP signature and record upstream SHA-256 in release documentation.
2. **License-Diff Review:**
   - Compare upstream license files against the currently packaged version.
   - Verify that build options have not changed the license boundary (e.g., ensuring FFmpeg
     did not enable GPL codecs, Ghostscript remains AGPL-3.0, and qpdf remains Apache-2.0).
3. **Build in Isolated Clean Environment:**
   - Compile the engine in a clean Ubuntu 24.04 environment using the pinned configure flags.
   - Verify that output binaries are stripped of debugging symbols and have no host GUI/audio
     dependencies.
4. **Dependency Audit:**
   - Run `ldd` on the built binaries to verify that dependencies match the recognized whitelist.
   - Ensure no host desktop libraries (e.g., `libpulse`, `libSDL2`, `libX11`, `libGL`) were linked.
5. **Update Manifest Template:**
   - Update `version` and recorded baseline metadata in `packaging/engines/manifest.template.json`.
6. **Execute Staging:**
   - Run `scripts/stage-engines.py` pointing to the newly compiled binaries and license notices.
   - Verify that `share/entropy/engine-manifest.json` is generated with valid SHA-256 hashes.
7. **Testing & Verification:**
   - Run representative backend operations (image conversion, video trim, PDF split, lossy compression).
   - Test malformed/corrupted file handling to ensure engines fail closed without hanging or crashing.
   - Verify package installation and operation in a clean Ubuntu 24.04 container with host engines removed.
8. **Documentation & Source Archive:**
   - Update this README, `COPYING-ENGINES.md`, and packaging source archives before tagging release.
