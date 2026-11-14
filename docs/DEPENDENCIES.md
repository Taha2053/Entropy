# Dependency and distribution contract

Versions are pinned in `Cargo.lock`, packaging manifests, and engine checksum files. Updates are reviewed independently; no runtime downloads are allowed.

## Selected components

| Component | Selected line | License | Distribution decision |
|---|---:|---|---|
| Rust | 1.97 | Apache-2.0 / MIT | build toolchain only |
| GTK | 4.14 (Ubuntu 24.04) | LGPL-2.1-or-later | documented Ubuntu desktop runtime |
| libadwaita | 1.5 (Ubuntu 24.04) | LGPL-2.1-or-later | documented Ubuntu desktop runtime |
| gtk4-rs | 0.11.5 | MIT | linked by application |
| libadwaita-rs | 0.9.2 | MIT | linked by application |
| image | 0.25.10 | MIT OR Apache-2.0 | in-process image decode/encode |
| fast_image_resize | 6.1.0 | MIT | bounded-memory resize |
| oxipng | 9.1.5 | MIT | PNG optimization |
| lopdf | 0.36.0 | MIT | structural PDF edits, organizer export, validation, and lossless-compression fallback |
| FFmpeg / FFprobe | 8.1.3-34-ga35157abb9 | GPL-3.0-or-later (staged artifact metadata) | private bundled executables |
| qpdf | 12.4 | Apache-2.0 | private executable used when available for lossless PDF optimization |
| PDFium | 159.0.8138.0 | BSD-3-Clause and third-party notices | required by the current staging/package manifest but unused by runtime code |
| Ghostscript | 10.05 | AGPL-3.0-or-later | lossy PDF compression and PDF page rendering |
| zip | 9.3.0 | MIT | inspect and create; custom safe extraction loop |
| tar | 0.4.46 | MIT OR Apache-2.0 | inspect and create; custom safe extraction loop |
| flate2 | 1.1.0 | MIT OR Apache-2.0 | GZIP streams |
| BLAKE3 | 1.6.1 | Apache-2.0 OR CC0-1.0 | duplicate detection |
| zbus | 6.2.1 | MIT | pure-Rust AT-SPI D-Bus client for Dolphin selection resolution; no libatspi C dependency |
| x11rb | 0.14.0 | MIT OR Apache-2.0 | pure-Rust X11 state queries, window properties, and XDND destination protocol; no global input grab |

PDF engine roles follow source, not package inventory: `lopdf` performs structural edits and validation; QPDF is an optional lossless-optimization path; Ghostscript performs lossy compression and page rasterization. PDFium is packaged but has no runtime caller.

## Bundle layout

```text
/opt/entropy/
  bin/entropy
  engines/ffmpeg
  engines/ffprobe
  engines/qpdf
  engines/gs
  lib/libpdfium.so
  lib/engine-libraries/
  share/licenses/<component>/
  share/entropy/engine-manifest.json
```

`engine-manifest.json` records component name, version, relative path, SHA-256, license, and required companion libraries. Startup validates the manifest and rejects writable-by-group/world engine files. Engine loading never falls back to `/usr/bin` or `PATH`.

## Packaging choice

The implemented artifact is a standalone AppDir/AppImage built by `scripts/package-appimage.py`. `scripts/install-user.py` validates that AppDir and publishes a rootless per-user installation while preserving `AppRun` as the launcher. The repository has no Debian package builder; `/opt/entropy` describes a possible system-install layout, not a produced `.deb`. Flatpak remains a later distribution channel because host-file workflows and file-manager extensions require additional integration work.

The application relies on documented Ubuntu 24.04 desktop infrastructure: glibc, GTK 4.14, libadwaita 1.5, and D-Bus. It does not search host `PATH` for processing utilities.

File actions use local desktop services, not processing-engine fallbacks:
Bluetooth sharing invokes `/usr/bin/bluetooth-sendto`, and Terminal selects an
installed Konsole, GNOME Terminal, Xfce Terminal, or xterm from explicit absolute
paths. These applications and Bluetooth hardware are optional host integrations;
the corresponding wheel entries are omitted when their application is absent.
Their child environments exclude bundle-specific library/module overrides.
Folders selected for Bluetooth sharing are packed into a private temporary ZIP by
the bundled in-process archive backend; the ZIP remains until the sender exits.
Clipboard file Copy and the floating shelf require no external helper.

## Reproducibility and updates

- Source URLs, checksums, and observed artifact metadata live under `packaging/engines/`.
- The pinned FFmpeg/FFprobe artifact is the GPL static BtbN build named in `ffmpeg.lock.json`; the LGPL-only configure recipe below is historical intent and does not describe that artifact.
- Ghostscript packaging preserves AGPL notices; distribution must also satisfy the corresponding-source obligation.
- `cargo vendor` and locked builds are used for release artifacts.
- Engine updates require checksum refresh, license-diff review, representative backend tests, malicious-input tests, and clean Ubuntu package verification.
- A vulnerability in a bundled engine triggers an engine rebuild and application package release; engines never self-update from the network.
