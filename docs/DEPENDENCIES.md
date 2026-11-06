# Dependency and distribution contract

Versions are pinned in `Cargo.lock`, packaging manifests, and engine checksum files. Updates are reviewed independently; no runtime downloads are allowed.

## Selected components

| Component | Selected line | License | Distribution decision |
|---|---:|---|---|
| Rust | 1.97 | Apache-2.0 / MIT | build toolchain only |
| GTK | 4.14 (Ubuntu 24.04) | LGPL-2.1-or-later | documented Ubuntu desktop runtime |
| libadwaita | 1.5 (Ubuntu 24.04) | LGPL-2.1-or-later | documented Ubuntu desktop runtime |
| gtk4-rs | 0.11 | MIT | linked by application |
| image | 0.25.10 | MIT OR Apache-2.0 | in-process image decode/encode |
| fast_image_resize | 6.1 | MIT OR Apache-2.0 | bounded-memory resize |
| oxipng | 9.1 | MIT | PNG optimization |
| FFmpeg / FFprobe | 7.1 | LGPL-2.1-or-later build | private bundled executables; GPL codecs disabled |
| qpdf | 12.4 | Apache-2.0 | private bundled executable and library |
| PDFium | pinned Chromium revision | BSD-3-Clause and third-party notices | private renderer library |
| Ghostscript | 10.05 | AGPL-3.0-or-later | private bundled executable; corresponding source and notices required |
| zip | 9.3 | MIT | inspect and create; custom safe extraction loop |
| tar | 0.4 | MIT OR Apache-2.0 | inspect and create; custom safe extraction loop |
| flate2 | 1.1 | MIT OR Apache-2.0 | GZIP streams |
| BLAKE3 | 1.8 | Apache-2.0 OR CC0-1.0 | duplicate detection |

Ghostscript is used only for explicitly lossy PDF compression. Structural PDF operations use qpdf and do not rasterize pages. The UI labels those paths distinctly.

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

The initial artifact is a Debian omnibus package rooted at `/opt/entropy`. It can install desktop files and GNOME/KDE actions while retaining a private engine closure. AppImage is not initial because Ubuntu 24.04 does not ship the legacy FUSE runtime by default. Flatpak is a later distribution channel because arbitrary host-file workflows and host file-manager extensions require additional portal and integration work.

The application may rely on documented Ubuntu 24.04 desktop infrastructure: glibc, GTK 4.14, libadwaita 1.5, D-Bus, and XDG portals. It may not rely on host processing utilities.

## Reproducibility and updates

- Source URLs, checksums, configure flags, patches, license files, and source-offer material live under `packaging/engines/`.
- FFmpeg is built with an auditable LGPL-only configuration. Any future GPL codec changes the distribution license review and requires an explicit decision.
- Ghostscript packaging carries the complete corresponding source or a compliant written offer and preserves AGPL notices.
- `cargo vendor` and locked builds are used for release artifacts.
- Engine updates require checksum refresh, license-diff review, representative backend tests, malicious-input tests, and clean Ubuntu package verification.
- A vulnerability in a bundled engine triggers an engine rebuild and application package release; engines never self-update from the network.
