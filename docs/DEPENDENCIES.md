# Dependency and distribution contract

Versions are pinned in `Cargo.lock`, packaging manifests, and engine checksum files. Updates are reviewed independently; no runtime downloads are allowed.

## Tauri frontend

`Cargo.lock` locks Tauri v2, its dialog plugin and the platform WebView
integration; frontend versions are locked in `crates/entropy-tauri/ui/package-lock.json`.
React, Tailwind and website-derived controls render local bundled assets only. No
Electron or bundled Chromium is used.

The Ubuntu package uses the distribution's WebKitGTK 4.1, GTK 3,
GTK Layer Shell (`libgtk-layer-shell0`), appindicator and XDG portal infrastructure
(see `scripts/package-tauri-deb.py` for the exact `Depends`).
Windows requires a preinstalled WebView2 runtime. NSIS uses
`webviewInstallMode: skip`, with a pre-install check
that rejects missing/empty runtime versions rather than downloading a bootstrapper.
Provision the runtime offline before installation. Native Windows installer
execution and clean-Ubuntu desktop execution remain acceptance work.
The real preview `.deb` passed a fresh Ubuntu 24.04 container install, dependency
and shared-library resolution, version and removal check. Minimal Ubuntu images
filter ordinary documentation; the package also retains the unchanged project
license and notices in `/usr/share/doc/entropy-tauri/copyright`.

The native clipboard and Linux system folder chooser use GTK 3 already linked
by Wry. Explicit settings/dialog activation on X11 uses its GDK X11 bindings and
the existing workspace `x11rb` protocol library; these are native presentation
adapters, not processing-engine dependencies. No new runtime engine lookup is
introduced.

Linux file dialogs select the dialog plugin's XDG portal backend. The `rfd`
GTK backend starts its own GTK initialization/event-loop thread, which conflicts
with Tauri's existing GTK loop; native folder confirmation produced GTK event
errors during integration checks. Ubuntu needs `xdg-desktop-portal` and its
installed desktop provider (KDE or GNOME). Windows keeps native Win32 dialogs.
Native Linux alerts and the Move chooser stay on Tauri's GTK main thread and
explicitly destroy their widgets on completion.

The existing `x11rb` dependency also enables the XRes protocol. Where the X11
server supports XRes 1.2, XDND checks the selection owner's local process ID
before mapping its destination, excluding internal application drags without
reading their payload. This adds no native library or processing engine.

The Ubuntu package ships a socket-activated systemd service for Wayland gestures.
`systemd-sysusers` provisions its dedicated account; only the sandboxed helper
gets package-granted read access to evdev via the `input` group. It verifies the
socket peer against logind's active seat using the existing `zbus` dependency.
Tauri loads `libgtk-layer-shell.so.0` at runtime and uses a best-effort fullscreen
GTK drop target when layer-shell is unsupported.

Job-result notifications use `tauri-plugin-notification` 2.8.1 (MIT/Apache-2.0),
locked with Tauri 2.12.7. Its native desktop backend uses D-Bus on Linux and WinRT
toasts on Windows, without shell commands or runtime downloads. Delivery is
backend-only; frontend notification permissions are not enabled. Windows toast
identity/delivery still requires installed-app validation on native Windows.

Native single-instance forwarding uses `interprocess` 2.4.10 local sockets/named
pipes, not TCP or a shell. Its framed argv/working-directory protocol preserves
Unix bytes and Windows UTF-16; the SDK single-instance plugin's string-only
callback cannot preserve every native filename. Windows security descriptors
use `widestring` and the existing Windows SDK bindings.

Wheel feedback embeds the existing WAV asset. Linux uses absolute native
`pw-play`, `paplay` or `aplay` paths, with at most four owned players, a five-second
playback budget and private owner-only temporary staging. These are desktop audio
helpers, not processing engines. Windows uses the OS `PlaySoundW` API and static
asset storage. No audio library, runtime download or renderer audio permission is
introduced.

Ubuntu packages use the validated private-engine stage and `scripts/package-tauri-deb.py`; Windows uses native
Windows runners and NSIS through Tauri CLI 2.12.6. NSIS tooling downloads happen
only at build time. Neither installer downloads processing engines or a WebView
runtime when installed or run.


## Selected components

| Component | Selected line | License | Distribution decision |
|---|---:|---|---|
| Rust | 1.97 | Apache-2.0 / MIT | build toolchain only |
| WebKitGTK / GTK 3 | 4.1 / 3 (Ubuntu 24.04) | LGPL-2.1-or-later | documented Ubuntu desktop runtime for the Tauri package |
| image | 0.25.10 | MIT OR Apache-2.0 | in-process image decode/encode |
| fast_image_resize | 6.1.0 | MIT | bounded-memory resize |
| oxipng | 9.1.5 | MIT | PNG optimization |
| lopdf | 0.36.0 | MIT | structural PDF edits, organizer export, validation, and lossless-compression fallback |
| FFmpeg / FFprobe | 8.1.3-39-g660b5aa7db | GPL-3.0-or-later (staged artifact metadata) | required private executables (video and audio) |
| qpdf | 12.4.0 | Apache-2.0 | optional private executable for lossless PDF optimization; `lopdf` fallback |
| PDFium | 159.0.8138.0 | BSD-3-Clause and third-party notices | staged because `scripts/stage-engines.py` requires `--libpdfium`; no runtime backend calls it |
| Ghostscript | 10.05.0 | AGPL-3.0-or-later | required; ROM-resource build from `scripts/fetch-ghostscript.py` (`--disable-fontconfig`, `--with-drivers=pdfwrite,png16m,jpeg`, no X/CUPS/GTK); lossy PDF compression and page/slide rendering |
| jpegtran (libjpeg-turbo) | 2.1.5 (Ubuntu 2.1.5-2ubuntu2) | IJG AND BSD-3-Clause | required; lossless JPEG transforms (`-copy … -perfect`) |
| heif-dec / heif-enc (libheif) | 1.17.6 (Ubuntu 1.17.6-1ubuntu4.9) | CLIs MIT; libheif LGPL-3.0-or-later | required; HEIC/AVIF via plugins `aomdec`, `aomenc`, `x265`, `libde265`. `heif-dec` is staged from Ubuntu's `heif-convert` |
| bsdtar (libarchive) | 3.7.2 (Ubuntu 3.7.2-2ubuntu0.9) | BSD-2-Clause | required; RAR input converted to PAX tar, then validated by the Rust TAR path |
| LibreOffice | 24.2.7 (Ubuntu 4:24.2.7-0ubuntu0.24.04.7) | MPL-2.0 | required; presentation → PDF and PDF → PPTX/DOCX via `impress_pdf_import`/`writer_pdf_import` |
| zip | 9.3.0 | MIT | inspect and create; custom safe extraction loop |
| tar | 0.4.46 | MIT OR Apache-2.0 | inspect and create; custom safe extraction loop |
| flate2 | 1.1.0 | MIT OR Apache-2.0 | GZIP streams |
| BLAKE3 | 1.6.1 | Apache-2.0 OR CC0-1.0 | duplicate detection |
| zbus | 6.2.1 | MIT | pure-Rust AT-SPI D-Bus client for Dolphin selection resolution; no libatspi C dependency |
| x11rb | 0.14.0 | MIT OR Apache-2.0 | pure-Rust X11 state queries, window properties, and XDND destination protocol; no global input grab |
| little_exif | 0.6.23 + upstream fixes (`2c86b66d`) | MIT OR Apache-2.0 | in-process EXIF read/write for Edit Metadata on JPEG, PNG and TIFF (WebP excluded: its rewrite produced undecodable files in tests) |

PDF engine roles follow source, not package inventory: `lopdf` performs structural edits and validation; QPDF is an optional lossless-optimization path; Ghostscript performs lossy compression and page rasterization; LibreOffice performs PDF→PPTX/DOCX. PDFium is packaged but has no runtime caller.

Required engines are `BackendRegistry::REQUIRED_ENGINES` (`crates/entropy-engine/src/registry.rs`): FFmpeg, FFprobe, Ghostscript, jpegtran, LibreOffice, heif-dec, heif-enc, bsdtar. Initialization fails rather than advertising operations with a missing engine. QPDF and PDFium are not required.

Versions above are those recorded in the proof bundle's `engine-manifest.json` (`/tmp/entropy-bundle-proof`, staged from Ubuntu 24.04 packages for jpegtran, libheif, libarchive, and LibreOffice).

### LibreOffice dependency closure (license review required)

The private LibreOffice tree is ~407 MiB and pulls in many Ubuntu system libraries that are copied into `lib/engine-libraries/` (the proof bundle has 188 entries there, 327 manifest library records). Examples: NSS/NSPR, GnuTLS, OpenSSL, libcurl, Kerberos, LDAP, GStreamer, GTK 3, ICU, Boost, Poppler, libpython3.12 (via pyuno). The proof staging allowed 148 extra libraries with `--allow-dependency`, and many SPDX identifiers came from a hand-written mapping rather than machine-readable copyright files (e.g. CUPS, liblzma, libselinux are approximations). **Every staged library's license must be reviewed before distribution.** At runtime these libraries are covered by the same process containment (no IP sockets), but they enlarge the bundle and the review surface.

## Bundle layout

```text
<install root>/
  bin/entropy
  engines/{ffmpeg,ffprobe,qpdf,gs,jpegtran,heif-dec,heif-enc,bsdtar}
  engines/libreoffice/program/soffice.bin   (+ LibreOffice runtime tree)
  lib/libpdfium.so
  lib/engine-libraries/                     companion shared libraries
  lib/heif/plugins/                         libheif codec plugins
  share/ghostscript/                        Resource/, iccprofiles/
  share/entropy/fonts/                      Noto fonts + fonts.conf
  share/licenses/<component>/
  share/entropy/engine-manifest.json
```

`engine-manifest.json` records engines, libraries, and resource files with relative path, SHA-256, version, and license. See `docs/PACKAGING.md` for what `EngineBundle::open` verifies. Engine loading never falls back to `/usr/bin` or `PATH`. The staged proof bundle is ~1.1 GiB.

## Packaging choice

Linux ships as one `.deb` (`entropy-tauri_<version>_amd64.deb`, built by `scripts/ci/build-tauri-linux.sh` and `scripts/package-tauri-deb.py`) that installs under `/opt/entropy-tauri` and depends on the Ubuntu 24.04 desktop runtime listed above and glibc; Windows ships as an NSIS installer (`scripts/build-tauri-windows.py`). See `docs/PACKAGING.md`. Flatpak remains a possible later channel because host-file workflows and file-manager extensions need additional integration work.

The application does not search host `PATH` for processing utilities.

File actions use local desktop services, not processing-engine fallbacks:
Bluetooth sharing invokes `/usr/bin/bluedevil-sendfile` on KDE or
`/usr/bin/bluetooth-sendto` on GNOME, and Terminal selects an
installed Konsole, GNOME Terminal, Xfce Terminal, or xterm from explicit absolute
paths. These applications and Bluetooth hardware are optional host integrations;
the corresponding wheel entries are omitted when their application is absent.
Their child environments exclude bundle-specific library/module overrides.
Folders selected for Bluetooth sharing are packed into a private temporary ZIP by
the bundled in-process archive backend; the ZIP remains until the sender exits.
Clipboard file Copy and the floating shelf require no external helper.
Bluetooth transfer has not been verified end to end: it needs paired Bluetooth
hardware, which no recorded test exercised.
On Windows the equivalent is built in: Send via Bluetooth uses the WinRT device
picker and RFCOMM `StreamSocket` (no external helper) plus the in-process OBEX
Object Push client in `crates/entropy-desktop/src/obex.rs`, shared by both frontends.

## Dependency audits

Run `cargo audit` at the workspace root (also run by Linux CI) and
`npm audit --omit=dev` in `crates/entropy-tauri/ui`. The audit tool is not shipped.

The published `little_exif` 0.6.23 uses vulnerable `quick-xml` 0.37 when editing
PNG XMP attributes. We pin [upstream revision `2c86b66d`](https://github.com/TechnikTobi/little_exif/commit/2c86b66d2feeb1498180ec33cca5aab60239dfbd)
for `quick-xml` 0.41 (RUSTSEC-2026-0194 and RUSTSEC-2026-0195). Return to
crates.io when a release containing those fixes is available.

`.cargo/audit.toml` exempts only the IDs below. Revisit each exception when
updating its parent dependency. The maintenance notices identify no specific
vulnerability; new advisories for the same crates are still checked.

| RustSec ID | Reason |
|---|---|
| RUSTSEC-2024-0429 | GTK 3 requires `glib` 0.18. Neither Entropy nor its GTK dependencies use `Variant::array_iter_str`, which creates the unsound iterator fixed in 0.20. |
| RUSTSEC-2024-0370 | `proc-macro-error` runs at build time in GTK macros, not on user files. |
| RUSTSEC-2024-0436 | `paste` runs at build time in the `rav1e` AVIF encoder, not on user images. |
| RUSTSEC-2026-0543 | All `chrono` versions are unmaintained. No exploit is reported for spreadsheet dates or export timestamps; `calamine` and `lopdf` also depend on it. |
| RUSTSEC-2026-0206 | `rustybuzz` is unmaintained. Document shaping uses bundled Noto faces; `usvg` also requires this shaper. |
| RUSTSEC-2026-0192 | `ttf-parser` is unmaintained. The shaper uses bundled fonts and Entropy does not add user font files to the SVG font database. |
| RUSTSEC-2026-0371 | `zbus_names` moved into `zbus` 6. Tauri notifications still require `zbus` 5 for local D-Bus names. |
| RUSTSEC-2026-0370 | `zvariant` moved into `zbus` 6. Tauri notifications still use the version 5 wire implementation on the local bus. |
| RUSTSEC-2026-0372 | `zvariant_derive` moved into `zbus` 6. The version 5 macros run only at build time. |

## Reproducibility and updates

- Source URLs, checksums, and observed artifact metadata live under `packaging/engines/`.
- The pinned FFmpeg/FFprobe artifact is the GPL static FFmpeg-Builds (formerly BtbN) build named in `ffmpeg.lock.json`. Its autobuild URL expires after about two weeks, so every pinned archive is also kept in the private `engine-mirror` GitHub release (see `packaging/engines/README.md`).
- Ghostscript packaging preserves AGPL notices; distribution must also satisfy the corresponding-source obligation.
- `cargo vendor` and locked builds are used for release artifacts.
- Engine updates require checksum refresh, license-diff review, representative backend tests, malicious-input tests, and clean Ubuntu package verification.
- A vulnerability in a bundled engine triggers an engine rebuild and application package release; engines never self-update from the network.
