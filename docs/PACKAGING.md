# Packaging Guide: Self-Contained Distribution

Entropy ships two self-contained packages built from one engine tree layout: an
Ubuntu 24.04 x86-64 `.deb` (`entropy-tauri_<version>_amd64.deb`, built by
`scripts/package-tauri-deb.py`) and a Windows x64 NSIS installer
(`entropy-tauri_<version>_x64-setup.exe`, built by `scripts/build-tauri-windows.py`).
The Linux engine tree is staged by `scripts/stage-engines.py`.

---

## 1. Layout (install root `/opt/entropy-tauri` on Ubuntu)

```text
bin/entropy
bin/entropy-input                          # Wayland helper
engines/
  ffmpeg  ffprobe  qpdf  gs  jpegtran  heif-dec  heif-enc  bsdtar
  libreoffice/program/soffice.bin       # private LibreOffice runtime tree
lib/
  libpdfium.so                          # staged; no runtime caller
  engine-libraries/                     # companion shared libraries
  heif/plugins/                         # libheif-{aomdec,aomenc,x265,libde265}.so
share/
  ghostscript/                          # Resource/Init/gs_init.ps, Resource/Font/, iccprofiles/
  entropy/fonts/                        # Noto fonts + fonts.conf
  entropy/engine-manifest.json
  licenses/<component>/
```

A real bundle staged this way (`/tmp/entropy-bundle-proof`) is ~1.1 GiB:
LibreOffice ~407 MiB, `lib/` ~169 MiB, `share/` ~135 MiB. LibreOffice pulls in
many Ubuntu system libraries; see `docs/DEPENDENCIES.md` for the license-review
requirement.

---

## 2. Staging (`scripts/stage-engines.py`)

Copies every input (never mutating sources), rewrites ELF `DT_RPATH` with
`--patchelf`, writes licenses, and emits `engine-manifest.json`. Key options:

- Engines: `--ffmpeg`, `--ffprobe`, `--qpdf`, `--gs`, `--libpdfium` (all
  required by the CLI), `--jpegtran`, `--heif-dec`, `--heif-enc`, `--bsdtar`,
  `--libreoffice-root`.
- Libraries/resources: `--libheif`, `--libarchive`, `--heif-plugins`,
  `--ghostscript-resources`, `--office-fonts`, `--liblangtag-data` (required
  when LibreOffice links liblangtag; Ubuntu: `/usr/share/liblangtag`, staged to
  `engines/libreoffice/share/liblangtag`, which LibreOffice hands to liblangtag
  instead of the compiled-in host path).
- `dlopen()` modules invisible to `ldd` are listed in `DLOPEN_COMPANIONS` and
  staged (with their own closure) next to the library that loads them:
  `libnss3.so` → `libsoftokn3.so`, `libfreeblpriv3.so`. Without them
  LibreOffice PDF export fails with `Io Write Code 16` on hosts lacking NSS.
  They were found by tracing a clean Ubuntu 24.04 container with
  `LD_DEBUG=files`; repeat that trace when adding engines.
- `--component-metadata JSON`: object keyed by engine, component, SONAME, or
  bundle path; each entry needs version, SPDX license, source, and optional
  `license_component` matching `--license` evidence.
- `--libreoffice-resource-source PATH` (repeatable): explicitly reviewed
  file/directory that LibreOffice symlinks/config may resolve into (for the
  Ubuntu package: `/usr/share/libreoffice`, `/var/lib/libreoffice`,
  `/etc/libreoffice`, `/var/spool/libreoffice/uno_packages/cache`, and
  `.xcd.sample` files were needed).
- `--allow-dependency` (repeatable SONAME/glob), `--license COMPONENT=PATH`,
  `--license-dir`, `--template`, per-engine `--*-version` / `--*-license`.

Staging refuses group/world-writable inputs and creates the bundle root 0755.

### RPATHs as actually staged

Observed with `readelf -d` on `/tmp/entropy-bundle-proof`:

| Object | `DT_RPATH` |
|---|---|
| `engines/*` | `$ORIGIN:$ORIGIN/../lib/engine-libraries:$ORIGIN/libreoffice/program` |
| `engines/libreoffice/program/*` | `$ORIGIN:$ORIGIN/../../../lib/engine-libraries` |
| `lib/engine-libraries/*` | `$ORIGIN:$ORIGIN/../../engines/libreoffice/program` |
| `lib/libpdfium.so` | `$ORIGIN:$ORIGIN/engine-libraries:$ORIGIN/../engines/libreoffice/program` |
| `lib/heif/plugins/*` | `$ORIGIN:$ORIGIN/../../engine-libraries:$ORIGIN/../../../engines/libreoffice/program` |

---

## 3. Bundle verification (`EngineBundle::open`, `crates/entropy-engine/src/bundle.rs`)

- Every manifest file is hashed and compared to its SHA-256 (the debug-build
  open of the 1.1 GiB proof bundle took ~52 s).
- Engines and libraries must be regular x86-64 ELF executables/shared objects
  with a trusted interpreter; non-ELF engines are rejected.
- Loader paths must be private `$ORIGIN` paths; every `DT_NEEDED` must resolve to
  a verified, privately reachable bundle library; a SONAME must match exactly
  one verified file.
- The install root and all ancestors are checked: no symlinks, no
  group/world-writable components.
- Resource trees are only accepted under `share/ghostscript`,
  `engines/libreoffice`, and `share/entropy/fonts`; Ghostscript requires
  `Resource/Init/gs_init.ps`, `Resource/Font/`, and `iccprofiles/`.
- `BackendRegistry::require_engines` then fails startup if any engine in
  `REQUIRED_ENGINES` (FFmpeg, FFprobe, Ghostscript, jpegtran, LibreOffice,
  heif-dec, heif-enc, bsdtar) is absent. QPDF is optional.

The proof bundle passed `EngineBundle::open` + `require_engines`, and stayed
unmodified after 34 processing jobs.

---

## 4. Process containment (`crates/entropy-engine/src/process.rs`)

Every engine runs through `ProcessRunner`:

- No shell, no `PATH`: absolute verified path plus an explicit argument vector.
- `env_clear()`, then only fixed variables (`LC_ALL`/`LANG=C.UTF-8`, `TZ=UTC`,
  thread caps) and a private 0700 temporary directory used as `TMPDIR`,
  `HOME`, and the `XDG_{CACHE,CONFIG,DATA}_HOME` roots. Ghostscript gets
  `GS_LIB`/`GS_FONTPATH`; LibreOffice gets a per-job profile, `svp` VCL plugin,
  and the bundled `fonts.conf`.
- rlimits: address space (16 GiB), output file size, 512 open files, CPU time,
  no core dumps.
- New session/process group (`setsid`); cancellation kills the whole group
  (SIGTERM then SIGKILL).
- Linux x86-64 seccomp filter: IP sockets (any `socket`/`socketpair` domain
  other than `AF_UNIX`) and `io_uring_setup` fail with `EPERM`; x32 ABI and
  foreign architectures kill the process. Inherited descriptors ≥3 are
  close-on-exec; `no_new_privs` is set. This is a network block, not a
  filesystem sandbox. Other targets have no filter.

---

## 5. Ubuntu package (`.deb`)

`scripts/package-tauri-deb.py --binary … --input-helper … --staged-engines <stage> --version X -o dist-tauri/`
assembles `entropy-tauri_X_amd64.deb` from the release binaries and a verified engine stage.
It installs under `/opt/entropy-tauri` (`bin/entropy`, `bin/entropy-input`, and the stage's
`engines/`, `lib/`, `share/`) and adds `/usr/bin/entropy-tauri`, the desktop entry, icons, the
project license and notices in `/usr/share/doc/entropy-tauri/`, and the Wayland helper's
systemd socket/service plus a sysusers account (`packaging/linux/`). The frontend is embedded in
the binary (cargo feature `custom-protocol`). Desktop libraries (WebKitGTK 4.1, GTK 3, GTK Layer
Shell, ayatana appindicator) come from the distribution through `Depends`; the `libc6` floor is the
higher of Ubuntu 24.04's and the binaries' requirement. Settings writes the per-user autostart
entry; the daemon writes each user's Dolphin ServiceMenu and Nautilus script on first start.

`scripts/test-tauri-deb-clean.sh <deb> 24.04` installs the package in a fresh container and
checks that apt resolves every dependency, the files exist, shared libraries resolve, `--version`
runs and removal is clean. It starts no window, daemon or engine, so it does not prove the wheel,
tray, WebKit rendering or conversion on a clean desktop.

The default Ubuntu session is Wayland, where global hold triggers are disabled by design and the
drag-to-wheel path needs the helper; right-click actions, the tray and the app work there. The
full hold-and-drag wheel is tested on an X11 session ("Ubuntu on Xorg" / "Plasma (X11)").

## 5b. Windows installer (NSIS)

`scripts/ci/build-tauri-windows-stage.sh` (Linux; downloads, verifies and stages, executes
nothing) produces `entropy-windows-engine-stage.tar` from `packaging/windows/*.lock.json`.
`scripts/build-tauri-windows.py` then runs on a native Windows runner, re-verifies that stage and
builds the per-machine NSIS installer with Tauri CLI. The WebView2 runtime must already be
installed; the installer never downloads one (`packaging/tauri/nsis-hooks.nsh`). Engine and
bundle details are in `packaging/engines/README.md`.

## 6. Verification status

- Proven: staging + `EngineBundle::open` on a real bundle; 34 jobs across all families (see
  `docs/FORMATS.md`); Tauri daemon/wheel/organizer smoke on private displays (`scripts/*smoke*.py`,
  see `docs/ACCEPTANCE.md`); clean-container `.deb` install.
- Not proven: RAR extraction on a real RAR file, PDF→DOCX, Bluetooth transfer (needs hardware),
  live KDE Plasma session, real hardware GPU rendering in a fresh install, licence review of the
  bundled LibreOffice dependency closure, Windows runtime behavior.

## 7. Reproducible CI build (`scripts/ci/build-tauri-linux.sh`)

`scripts/ci/build-tauri-linux.sh <version> <outdir> [--stage <dir>]` builds `entropy-tauri_<version>_amd64.deb`
from a clean checkout and prints its SHA-256 (`0.2.0-rc.1` becomes the package version `0.2.0~rc.1`).
Without `--stage` it needs docker: `scripts/ci/stage-linux-engines.sh` builds the engine stage in the
Ubuntu 24.04 image pinned by digest in `packaging/engines/ubuntu-debs.lock.json`. In order:

1. Every apt package (build tools, LibreOffice, libheif, libarchive, jpegtran and all their libraries) is
   downloaded from one dated `snapshot.ubuntu.com` archive, checked against the lock's SHA-256 and installed
   from local files (`scripts/ci/ubuntu_debs.py`). The lock lists the changed packages with version, hash and
   pool path, plus the version of every package the pinned image already contains (`base`). A hash or
   version mismatch fails the build.
2. FFmpeg and PDFium are downloaded and QPDF and Ghostscript are built from their pinned, checksum-verified
   sources (`scripts/fetch-*.py`, locks in `packaging/engines/`).
3. `scripts/ci/component_metadata.py` computes the same dependency closure as the stager, finds the owning
   dpkg package of every bundled Ubuntu library, takes version, `copyright` file and SPDX license from it
   (best effort for the SPDX mapping; see the licence review caveat in `docs/DEPENDENCIES.md`) and refuses
   any file whose package is not in the lock.
4. `scripts/stage-engines.py` stages the bundle; the build script then runs `npm ci --ignore-scripts` and
   `npm run build` in `crates/entropy-tauri/ui`, builds `entropy-tauri` (with `custom-protocol`) and
   `entropy-input` in release mode with `--locked`, and calls `scripts/package-tauri-deb.py`.

Caches live under `ENTROPY_CACHE_DIR` (default `~/.cache/entropy-ci`: verified `.deb` files, engine
downloads/builds keyed by their lock files); `CARGO_TARGET_DIR` defaults to `<repo>/target/tauri`;
`ENTROPY_WORK_DIR` holds staging scratch (removed on exit unless `ENTROPY_KEEP_WORK=1`). The script refuses
to overwrite an existing output. The host needs node, npm, cargo, python3, dpkg-deb, readelf and the Tauri
development libraries (`libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev`).

Updating the Ubuntu pins: edit `snapshot`/`roots` (or `base_image`) in
`packaging/engines/ubuntu-debs.lock.json`, run `scripts/ci/stage-linux-engines.sh --refresh-lock`
(resolves against the snapshot with an apt simulation; installs nothing), review the diff, and rebuild.
Pick a snapshot dated after the base image so no base package would have to be downgraded.

Not covered by SHA-256 pins: the Rust toolchain contents (the workflow installs Rust 1.97 through
`dtolnay/rust-toolchain`) and `ca-certificates`/`python3`, which the stage build installs from the live
archive before the lock replaces them with the pinned versions. The Debian `copyright` SPDX mapping is
mechanical and unreviewed.
