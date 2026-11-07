# Supported Formats & Operations Matrix

Entropy verifies and enforces strict format contracts across all processing backends. Operations are organized into three primary interaction wheels triggered by dragging files while holding modifier keys:
- **Shift + Drag → Conversion Wheel**: Target output formats.
- **Ctrl + Drag → Processing Tools Wheel**: Processing and transformation tools.
- **Alt + Drag → File Actions Wheel**: File-management operations.
---

## 1. Image Processing

Implemented via high-performance Rust image libraries (`image-rs`, `fast_image_resize`, `oxipng`, `ravif`).

| Format | Extensions | Read / Detect | Convert To | Lossless Optimize | Lossy Compress | Resize | Crop | Rotate | Metadata Inspection / Removal |
|---|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| **PNG** | `.png` | Yes | Yes | Yes (`oxipng`) | No (Lossless) | Yes | Yes | Yes | Yes |
| **JPEG** | `.jpg`, `.jpeg` | Yes | Yes | No | Yes (Quality 1-100) | Yes | Yes | Yes | Yes (EXIF scrub) |
| **WebP** | `.webp` | Yes | Yes | Yes | Yes (Quality 1-100) | Yes | Yes | Yes | Yes |
| **AVIF** | `.avif` | Yes | Yes | No | Yes (`ravif` speed/quality) | Yes | Yes | Yes | Yes |
| **TIFF** | `.tif`, `.tiff` | Yes | Yes | No | No (Lossless deflated) | Yes | Yes | Yes | Yes |
| **BMP** | `.bmp` | Yes | Yes | No | No (Uncompressed) | Yes | Yes | Yes | Yes |

### Image Presets

- **Lossless Maximum**: Aggressive PNG recompression and deflating without pixel alteration.
- **Web Optimized**: Converts to WebP / AVIF with balanced 80% lossy quality and stripped metadata.
- **High Quality**: Preserves 92% quality with minimal visual artifacting.
- **Small File**: 65% quality encoding with downscaled dimensions for sharing.

---

## 2. Video Processing

Implemented via verified bundled FFmpeg and FFprobe engines. Invocations use explicit argument vectors with sandbox isolation and progress telemetry.

| Format | Extensions | Decode / Inspect | Convert To | Presets | Trim | Audio Extract | Remove Audio | Frame Extract | GIF Make |
|---|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| **MP4** | `.mp4` | Yes | Yes | High / Balanced / Small / Web | Yes | Yes | Yes | Yes | Yes |
| **WebM** | `.webm` | Yes | Yes | High / Balanced / Small / Web | Yes | Yes | Yes | Yes | Yes |
| **MKV** | `.mkv` | Yes | Yes | High / Balanced / Small / Web | Yes | Yes | Yes | Yes | Yes |
| **MOV** | `.mov` | Yes | Yes | High / Balanced / Small / Web | Yes | Yes | Yes | Yes | Yes |
| **AVI** | `.avi` | Yes | Yes | High / Balanced / Small / Web | Yes | Yes | Yes | Yes | Yes |

### Video Presets

- **High Quality**: CRF 18, high video bitrate, audio passthrough or 320 kbps AAC.
- **Balanced**: CRF 23, 1080p target resolution, 192 kbps AAC.
- **Small File**: CRF 28, 720p target resolution, 128 kbps AAC.
- **Web Optimized**: WebM (VP9/Opus) or MP4 (H.264/AAC faststart) optimized for streaming.
- **Custom**: Granular bitrate, scale, and FPS control.

---

## 3. Audio Processing

Implemented via verified bundled FFmpeg engine with dedicated audio pipeline.

| Format | Extensions | Decode / Inspect | Convert To | Bitrate Adjustment | Trim | Metadata Inspection / Removal |
|---|---|:---:|:---:|:---:|:---:|:---:|
| **MP3** | `.mp3` | Yes | Yes | 64k – 320k | Yes | Yes |
| **WAV** | `.wav` | Yes | Yes | N/A (PCM) | Yes | Yes |
| **FLAC** | `.flac` | Yes | Yes | Lossless (Compression 0-8) | Yes | Yes |
| **OGG** | `.ogg`, `.oga` | Yes | Yes | 64k – 320k | Yes | Yes |
| **Opus** | `.opus` | Yes | Yes | 32k – 256k | Yes | Yes |
| **AAC** | `.aac`, `.m4a` | Yes | Yes | 64k – 320k | Yes | Yes |

---

## 4. PDF Processing & Organizer

Implemented with three active paths and one currently unused packaged component:
- **Structural operations, organizer export, and validation**: in-process `lopdf`.
- **Lossless optimization**: bundled QPDF when available, with a `lopdf` stream-compression fallback.
- **Lossy compression and page rendering**: bundled Ghostscript.
- **PDFium**: staged by packaging, but no application or engine code calls it.

| Operation | Engine | Loss Classification | Description |
|---|---|:---:|---|
| **Lossless Optimize** | QPDF or `lopdf` fallback | Lossless | Compresses streams without deliberate raster downsampling. |
| **Lossy Compress** | Ghostscript | Lossy | Uses `pdfwrite` and a selected PDF preset. |
| **Merge** | `lopdf` | Lossless | Combines selected documents structurally. |
| **Split** | `lopdf` | Lossless | Splits a document into requested page groups. |
| **Extract Pages** | `lopdf` | Lossless | Extracts requested page sequences. |
| **Rotate Pages** | `lopdf` | Lossless | Updates page rotation in 90-degree increments. |
| **Visual Organizer** | `lopdf` | Interactive / Lossless | Reorders, inserts, deletes, duplicates, rotates, and exports pages through an immutable manifest. |
| **Images to PDF** | image-rs + `lopdf` | Lossless / Configurable | Embeds supported images into a PDF. |
| **Render PDF to Images** | Ghostscript | Rasterization | Exports pages to PNG or JPEG at the configured renderer resolution. |
| **Inspect / Strip Metadata** | `lopdf` | Lossless | Reads or removes PDF metadata dictionaries. |

---

## 5. Archives & File Utilities

Implemented via Rust memory-safe archive parsers (`zip`, `tar`, `flate2`) and cryptographic hashing (`blake3`).

| Capability | Supported Formats | Features & Security Safeguards |
|---|---|---|
| **Archive Creation** | ZIP, TAR, TAR.GZ | Folder compression, deflated/store modes, deterministic timestamps. |
| **Archive Extraction** | ZIP, TAR, TAR.GZ | **Path traversal protection** (blocks `..` and absolute paths), **symlink abuse prevention**, **decompression ratio limits** (max 100:1 to prevent zip-bombs), and atomic staging directory publication. |
| **Archive Inspection** | ZIP, TAR, TAR.GZ | Lists file hierarchy, uncompressed sizes, compression ratios, and flags without extracting to disk. |
| **Safe Batch Rename** | Any file/folder | Prefix, suffix, find-and-replace, sequential numbering, case normalization. Protected by Linux atomic `SYS_renameat2` (`RENAME_NOREPLACE`). |
| **Duplicate Finder** | Any file | Two-phase scan: quick file-size grouping followed by streaming BLAKE3 cryptographic hash verification. |
| **Metadata Inspection** | Any file | MIME type detection (via content magic bytes), byte size, permissions, hashes, and detailed media/EXIF headers. |
