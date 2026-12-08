<p align="center">
  <img src="docs/assets/logo.png" width="96" height="96" alt="Entropy logo">
</p>

<h1 align="center">Entropy</h1>

<p align="center">
  Offline file conversion for Ubuntu, one gesture away.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.2.0-2447F5?style=flat-square" alt="Version 0.2.0">
  <img src="https://img.shields.io/badge/license-AGPL--3.0-2447F5?style=flat-square" alt="License AGPL-3.0-or-later">
  <img src="https://img.shields.io/badge/Ubuntu-24.04-2447F5?style=flat-square" alt="Ubuntu 24.04">
  <img src="https://img.shields.io/badge/Tauri-2-2447F5?style=flat-square" alt="Tauri 2">
</p>

<br>

<p align="center">
  <img src="docs/assets/hero.jpg" width="820" alt="Entropy welcome window with the radial wheel">
</p>

<br>

Select files in Dolphin and drag them a little: a radial wheel opens under your cursor. Drop on a format and the converted file appears next to the original. Everything runs on your machine with bundled engines: no network, no account, no telemetry.

<br>

<p align="center">
  <a href="docs/assets/entropy-film.mp4"><img src="docs/assets/entropy-film-poster.jpg" width="820" alt="Entropy product film"></a>
  <br>
  <sub><a href="docs/assets/entropy-film.mp4">Watch the 90-second film</a></sub>
</p>

<br>

## Features

| | |
| :--- | :--- |
| **Radial wheel** | Drag a file a little and the wheel opens under the cursor. Drop on a wedge to run it. |
| **Three wheels** | <kbd>Shift</kbd> converts, <kbd>Ctrl</kbd> opens tools, <kbd>Alt</kbd> opens file actions. Keys are remappable. |
| **Batch jobs** | Select many files of one format and convert them together. Jobs run in parallel. |
| **Fully offline** | FFmpeg, Ghostscript, LibreOffice, libheif and the other engines ship inside the package. Nothing is downloaded at runtime. |
| **Safe output** | New files are staged and published beside the source. Originals are never modified or silently overwritten. |
| **Tools** | Compress, resize, crop, rotate, trim, strip metadata, merge and split PDFs, organize pages, extract audio or frames. |
| **File actions** | Bluetooth share, floating file shelf, copy, move, copy path, open in terminal, rename, duplicate. |
| **Made yours** | Light, dark or system theme, ten accent colours plus a custom one, serif or sans headings, wheel size and opacity. |
| **Job history** | Every conversion is listed in Jobs, with optional desktop notifications. |

<br>

## Showcase

<p align="center">
  <img src="docs/assets/wheel-desktop.jpg" width="420" alt="The Convert wheel over a desktop, AVIF selected">
</p>

<table>
  <tr>
    <td width="50%"><img src="docs/assets/appearance.jpg" alt="Appearance settings with accent colours and a live wheel preview"></td>
    <td width="50%"><img src="docs/assets/wheel-settings.jpg" alt="Wheel settings with size, opacity and a full-size preview"></td>
  </tr>
  <tr>
    <td align="center"><sub>Appearance: theme, accent and fonts, previewed live on the wheel</sub></td>
    <td align="center"><sub>Wheel: size, opacity and per-type wedge visibility</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/assets/general.jpg" alt="General settings with desktop triggers and engine status"></td>
    <td width="50%"><img src="docs/assets/shortcuts.jpg" alt="Shortcut settings with modifier and keyboard bindings"></td>
  </tr>
  <tr>
    <td align="center"><sub>General: desktop triggers and engine status</sub></td>
    <td align="center"><sub>Shortcuts: wheel modifiers and keyboard bindings</sub></td>
  </tr>
</table>

<br>

## Supported formats

A wheel appears when every selected file has the same detected format. Mixed selections show no wheel.

| Kind | Input | Convert to |
| :--- | :--- | :--- |
| Images | PNG, JPEG, WebP, HEIC, AVIF, TIFF, BMP, SVG | WebP, JPG, PNG, HEIC, TIFF, AVIF, BMP, PDF |
| Video | MP4, MOV, MKV, WebM, AVI | MP4, MOV, MKV, WebM, AVI, WMV, GIF, MP3 |
| Audio | MP3, WAV, FLAC, OGG, Opus, AAC/M4A, AIFF | MP3, M4A, WAV, FLAC, OGG, Opus, AIFF, WMA |
| PDF | PDF | DOCX, Pages, PPTX, XLSX, EPUB, TXT, MD, JPG, PNG |
| Documents | DOCX, RTF, TXT, MD, HTML, EPUB | DOCX, Pages, MD, TXT, EPUB, HTML, PDF |
| Presentations | PPTX, PPSX, POTX, PPT (input only) | PDF, JPG, PNG |
| Spreadsheets | XLSX, ODS, CSV, TSV, XLS (input only) | XLSX, ODS, CSV, TSV, PDF |
| Subtitles | SRT, VTT | SRT, VTT, TXT |
| Archives | ZIP, TAR, TAR.GZ, GZIP, RAR (input only) | Extract; folders pack to ZIP, TAR, TAR.GZ |

Images export to PDF at 300 DPI. Multi-sheet workbooks write one CSV or TSV per sheet. Compression only publishes a file that is at least 2% smaller. The full matrix, including which routes have a recorded end-to-end proof, is in [docs/FORMATS.md](docs/FORMATS.md).

<br>

## Install

Packages are published on the [Releases](https://github.com/Taha2053/Entropy/releases) page. Pre-release tags such as `v0.2.0-dev6` are marked as pre-releases.

**Ubuntu 24.04 (x86_64)**

```bash
sudo apt install ./entropy-tauri_*_amd64.deb
entropy-tauri
```

The package installs to `/opt/entropy-tauri` with the private engine bundle (about 1.1 GiB). Ubuntu provides WebKitGTK 4.1, GTK 3, GTK Layer Shell, the tray indicator and `xdg-desktop-portal`. Turn on **Launch at login** in General to keep Entropy in the tray.

**Windows 10/11 (in development)**

`entropy-tauri_<version>_x64-setup.exe` is built by CI. It needs the WebView2 runtime already installed and never downloads one. Windows builds are not yet verified for daily use.

<br>

## Usage

1. Select one or more files of the same format in Dolphin.
2. Drag them a little. After a short hover (250 ms by default) the wheel opens under the cursor.
3. Drop on a wedge to run it. Drop on the hub or press <kbd>Esc</kbd> to cancel.

Tap <kbd>Shift</kbd>, <kbd>Ctrl</kbd> or <kbd>Alt</kbd> while dragging to switch between Convert, Tools and Actions. You can also hold a modifier over a selection without dragging (General → Open on modifier hold), then release over a wedge. Dolphin and Nautilus right-click menus offer the same actions.

**Keyboard shortcuts** (inside Entropy, all remappable in Shortcuts)

| Action | Default |
| :--- | :--- |
| Open wheel | <kbd>Space</kbd> |
| Open files | <kbd>Ctrl</kbd> <kbd>O</kbd> |
| Repeat last action | <kbd>Ctrl</kbd> <kbd>R</kbd> |
| Settings | <kbd>Ctrl</kbd> <kbd>,</kbd> |
| Cancel | <kbd>Esc</kbd> |

**X11.** KDE Plasma is the tested desktop for drag and modifier-hold triggers. Selection reading needs Dolphin's AT-SPI accessibility, shown under General.

### Wayland (experimental, not yet tested on a desktop)

In a Wayland session, drag local files a short distance to open the wheel. Tap your configured modifier to switch categories, then drop on a wedge to run it or outside the wheel to cancel. KDE Plasma and wlroots compositors use layer-shell; GNOME uses a best-effort fullscreen overlay. If drag-to-wheel is unavailable, use the file manager's right-click actions or the tray. Opening the wheel by holding a modifier without dragging still requires X11 on Linux.

The Ubuntu package starts a sandboxed `entropy-input` helper on demand. The helper's dedicated system account can read input devices; Entropy and other desktop processes do not get raw input access from the package. The helper serves only processes owned by the active local seat user. It reads devices only while such a client is connected and forwards only Shift, Ctrl, Alt and drag signals over a local socket. It does not record, log, or forward other keys.

If you're upgrading from the old udev-based package, **reboot after upgrading** to clear its previous device access.

For diagnostics, set `ENTROPY_WAYLAND_DEBUG=1` for Entropy or `ENTROPY_INPUT_DEBUG=1` for the helper. Helper diagnostics show event kinds, not key contents.

<br>

## Build from source

Prerequisites on Ubuntu 24.04: Node.js with npm, `build-essential`, `pkg-config`, and Rust. `rust-toolchain.toml` pins Rust 1.97 (with clippy and rustfmt), so rustup selects it automatically.

The Tauri Linux build needs WebKitGTK 4.1 development files. Either install them system-wide:

```bash
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev \
  libayatana-appindicator3-dev librsvg2-dev
```

or fetch them rootlessly into `.sysroot`, which `.cargo/config.toml` already points `PKG_CONFIG_PATH` and `LIBRARY_PATH` at. The same script also fetches Xvfb and xdotool for the private-display smoke tests (`scripts/with-private-display.py`):

```bash
python3 scripts/bootstrap-dev-sysroot.py
```

Then build the frontend and the app:

```bash
npm --prefix crates/entropy-tauri/ui ci --ignore-scripts
npm --prefix crates/entropy-tauri/ui run build
cargo build --locked -p entropy-tauri --features custom-protocol
```

Entropy never looks up engines on `PATH`. Point it at a verified engine bundle to run the debug build:

```bash
ENTROPY_INSTALL_ROOT=/absolute/path/to/bundle target/debug/entropy
```

Build the `.deb` with its pinned engine bundle (needs Docker):

```bash
scripts/ci/build-tauri-linux.sh 0.2.0 dist-tauri
scripts/test-tauri-deb-clean.sh dist-tauri/entropy-tauri_0.2.0_amd64.deb 24.04
```

Run the tests (the frontend must be built first, because `entropy-tauri` embeds it):

```bash
cargo test --workspace
```

The Windows NSIS installer is built natively on a Windows runner (`scripts/build-tauri-windows.py`). The engine mirror and release steps are covered in [docs/PACKAGING.md](docs/PACKAGING.md) and [docs/RELEASING.md](docs/RELEASING.md).

<br>

## Tech stack

| Layer | |
| :--- | :--- |
| Interface | Tauri 2, React 19, Tailwind 4, Lucide icons, Inter, Instrument Serif, DM Mono |
| Core | Rust workspace: `entropy-core` (detection, capabilities, wheel), `entropy-engine` (processing), `entropy-desktop` (X11, AT-SPI, XDND, file actions), `entropy-tauri` (windows, tray, UI), `entropy-input` (Wayland input helper) |
| In-process | `image`, `oxipng`, libwebp, `lopdf`, `krilla`, `calamine`, BLAKE3 |
| Bundled engines | FFmpeg, Ghostscript, QPDF, jpegtran, libheif, bsdtar, LibreOffice |
| Isolation | Cleared environment, private temp dirs, resource limits, process groups, seccomp filter blocking IP sockets |

Architecture notes live in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). The former GTK frontend is archived on branch `gtk-frontend-archive`.

<br>

## Roadmap

**In progress**

- Windows release (installer builds in CI; runtime verification open)
- Bluetooth transfer tested on paired hardware
- Opening the More page from hold-release on wheels with more than ten actions

**Planned**

- Desktop-wide shortcuts through the XDG Global Shortcuts portal
- Custom presets and multi-step workflows
- Optional hardware video encoding (VA-API, NVENC)

Known limits are listed in [docs/LIMITATIONS.md](docs/LIMITATIONS.md).

<br>

## Contributing

Issues and pull requests are welcome. Before changing contracts or UI, read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DESIGN.md](docs/DESIGN.md) and [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md). Run `cargo fmt`, `cargo clippy --workspace -- -D warnings` and `cargo test --workspace` before opening a pull request. Processing changes need an independent check of the output file and an unchanged source hash.

## License

Entropy is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE). Bundled engines keep their own licenses; see [COPYING-ENGINES.md](COPYING-ENGINES.md) and [docs/DEPENDENCIES.md](docs/DEPENDENCIES.md).

## Built with

- **Engines:** [FFmpeg](https://ffmpeg.org), [Ghostscript](https://www.ghostscript.com), [QPDF](https://qpdf.sourceforge.io), [libjpeg-turbo](https://libjpeg-turbo.org) (jpegtran), [libheif](https://github.com/strukturag/libheif), [libarchive](https://libarchive.org) (bsdtar), [LibreOffice](https://www.libreoffice.org)
- **Rust crates:** [`image`](https://crates.io/crates/image), [`oxipng`](https://crates.io/crates/oxipng), [`lopdf`](https://crates.io/crates/lopdf), [`krilla`](https://crates.io/crates/krilla), [`calamine`](https://crates.io/crates/calamine), [`blake3`](https://crates.io/crates/blake3)
- **Interface:** [Tauri](https://tauri.app), [React](https://react.dev), [Tailwind CSS](https://tailwindcss.com), [Lucide](https://lucide.dev) icons
- **Fonts:** Inter, Instrument Serif, DM Mono
