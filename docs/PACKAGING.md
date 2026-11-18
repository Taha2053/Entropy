# Packaging Guide: Self-Contained Distribution

Entropy's implemented release target is a self-contained AppDir/AppImage for
Ubuntu 24.04-compatible x86-64 systems, built by `scripts/package-appimage.py`
from an engine tree staged by `scripts/stage-engines.py`.

---

## 1. Layout (install root or `io.entropy.Entropy.AppDir/usr/`)

```text
bin/entropy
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

`scripts/package-deb.py --appdir <AppDir> --version X -o dist/` wraps the
validated AppDir into `entropy_X_amd64.deb` (~395 MB download, ~1.3 GB
installed). It installs the whole AppDir under `/opt/entropy` and adds only
`/usr/bin/entropy`, the menu entry, the icon and `/etc/xdg/autostart` (tray
daemon at login; Settings → autostart off writes a per-user `Hidden=true`
override). The daemon writes each user's Dolphin ServiceMenu and Nautilus
script on first start. The only dependency is `libc6 (>= 2.39)`: Ubuntu
24.04 and newer. On 22.04 apt refuses the install cleanly.

`scripts/test-deb-clean.sh <deb> 24.04 25.10 26.04` installs the package in
fresh containers, starts the daemon as a normal user under Xvfb, converts a
JPEG through the real wheel, checks the source hash and removes the package.
Recorded: all three pass; apt sets up no packages besides `entropy`; every
bundled engine (FFmpeg, FFprobe, Ghostscript, QPDF, jpegtran, bsdtar,
heif-enc, LibreOffice) starts with an empty environment on fresh 24.04.

The default Ubuntu session is Wayland, where the global hold/drag triggers
are disabled by design; right-click actions, the tray and the app work there.
The full wheel needs an X11 session ("Ubuntu on Xorg" / "Plasma (X11)").

## 6. Verification status

- Proven: staging + `EngineBundle::open` on a real bundle; 34 jobs across all
  families (see `docs/FORMATS.md`); GTK daemon/overlay/organizer smoke under
  Xvfb; clean-container `.deb` install and conversion on 24.04/25.10/26.04.
- Not proven: RAR extraction on a real RAR file, PDF→DOCX, Bluetooth transfer
  (needs hardware), live KDE Plasma session, real hardware GPU rendering in a
  fresh install, licence review of the bundled LibreOffice dependency closure.

## 7. Reproducible CI build (`scripts/ci/build-linux-release.sh`)

`scripts/ci/build-linux-release.sh <version> <outdir>` builds `entropy_<version>_amd64.deb` from a clean
checkout and prints its SHA-256 (`0.2.0-rc.1` becomes the package version `0.2.0~rc.1`). It needs only
docker: the build runs in the Ubuntu 24.04 image pinned by digest in
`packaging/engines/ubuntu-debs.lock.json`, so nothing comes from the host. In order:

1. Every apt package (toolchain, GTK runtime, LibreOffice, libheif, libarchive, jpegtran and all their
   libraries) is downloaded from one dated `snapshot.ubuntu.com` archive, checked against the lock's
   SHA-256 and installed from local files (`scripts/ci/ubuntu_debs.py`). The lock lists the 400+ changed
   packages with version, hash and pool path, plus the version of every package the pinned image
   already contains (`base`). A hash or version mismatch fails the build.
2. `rustup-init` (hash pinned in `packaging/engines/linux-toolchain.lock.json`) installs Rust 1.97.1.
3. FFmpeg and PDFium are downloaded and QPDF and Ghostscript are built from their pinned,
   checksum-verified sources (`scripts/fetch-*.py`, locks in `packaging/engines/`).
4. `scripts/ci/component_metadata.py` computes the same dependency closure as the stager, finds the
   owning dpkg package of every bundled Ubuntu library, takes version, `copyright` file and SPDX
   license from it (best effort for the SPDX mapping; see the licence review caveat below) and refuses
   any file whose package is not in the lock.
5. `scripts/stage-engines.py`, `cargo build --release --locked -p entropy-app`,
   `scripts/package-appimage.py` (AppDir plus offline smoke test) and `scripts/package-deb.py`.

Caches live under `ENTROPY_CACHE_DIR` (default `~/.cache/entropy-ci`: verified `.deb` files, rustup, the
cargo registry, engine downloads/builds keyed by their lock files); `CARGO_TARGET_DIR` defaults to
`<repo>/target`; `ENTROPY_WORK_DIR` holds staging scratch (about 5 GiB, removed on exit unless
`ENTROPY_KEEP_WORK=1`). The script refuses to overwrite an existing output.

Updating the Ubuntu pins: edit `snapshot`/`roots` (or `base_image`) in
`packaging/engines/ubuntu-debs.lock.json`, run `scripts/ci/build-linux-release.sh --refresh-lock`
(resolves against the snapshot with an apt simulation; installs nothing), review the diff, and rebuild.
Pick a snapshot dated after the base image so no base package would have to be downgraded.

Not covered by SHA-256 pins: the Rust toolchain contents (downloaded by rustup over HTTPS from
static.rust-lang.org) and `ca-certificates`/`python3`, which the first step installs from the live archive
before the lock replaces them with the pinned versions. The Debian `copyright` SPDX mapping is mechanical
and unreviewed.
