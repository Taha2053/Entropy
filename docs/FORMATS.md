# Supported Formats & Operations Matrix

Conversion targets per file kind come from `conversion_wheel_items` in
`crates/entropy-core/src/capabilities.rs`; input kinds come from content
detection in `crates/entropy-core/src/detection.rs`. A selection receives a wheel
only when all files share one detected format (`selection_formats_compatible`). Wheel categories:

- **Shift → Convert**: target output formats.
- **Ctrl → Tools**: processing and transformation tools.
- **Alt → Actions**: file-management actions.

"Proven" below means the operation passed a recorded run through the real
`ProcessingService`/`BackendRegistry` against a fully staged private bundle,
with an independent validator and unchanged source SHA-256 (RealBundleSmoke,
34 jobs). Everything else is implemented and unit-tested but not part of that
recorded end-to-end proof.

---

## 1. Images

In-process `image`, `fast_image_resize`, `oxipng`, and libwebp; private
engines for HEIF-family and lossless JPEG transforms.

| Format | Input | Convert target | Notes |
|---|:---:|:---:|---|
| **PNG** | Yes | Yes | Lossless optimization via `oxipng`. |
| **JPEG** | Yes | Yes | Rotations/flips use private `jpegtran -copy … -perfect`; non-perfect MCU edges are refused rather than trimmed. |
| **WebP** | Yes | Yes | Animated WebP is preserved: frame durations, loop count, and lossless frames survive compression (proven: 100/200 ms, loop 3). |
| **HEIC** | Yes | Yes | Requires private `heif-dec`/`heif-enc` (libheif with x265/libde265 plugins). Decoding emits the **primary image only**; hidden or absent primary items are rejected. |
| **AVIF** | Yes | Yes | Requires private `heif-enc`/`heif-dec` (aom plugins). |
| **TIFF** | Yes | Yes | |
| **BMP** | Yes | Yes | |
| **SVG** | Yes | No | Input-only. |
| **PDF** | — | Yes | Export target for one or more images. |

Proven: PNG→JPEG/WebP/TIFF/BMP/AVIF/HEIC, HEIC→PNG (primary only), animated
WebP lossless compress, JPEG rotate 90°.

## Compression

Compress uses only bundled engines and never publishes a file unless it is at
least 2 % smaller than the original; otherwise the job reports *already well
compressed* and writes nothing (`ShrinkValidator`, `JobError::AlreadyCompact`).
The wheel strength comes from Settings → Compression strength: Light (image
quality 90 / PDF `/printer` / CRF 18), Balanced (80 / `/ebook` / CRF 23),
Strong (65 / `/ebook` / CRF 28).

| Input | Method | Measured (Balanced, real files) |
|---|---|---|
| JPEG, WebP | Re-encode at the strength's quality (orientation baked in) | 1.4 MB JPEG −92 % (PSNR 41 dB); WebP −89 % (SSIM 0.98) |
| PNG, BMP, TIFF | Lossless `oxipng` level 4; pixels unchanged | PNG −16 %, pixel-identical |
| HEIC, AVIF | Skipped unless quality < 70: camera originals only grew when re-encoded | reported already compact |
| PDF | Ghostscript profile by quality | −18 % … −59 %, page counts preserved |
| DOCX, XLSX, PPTX, ODT, ODS, ODP, EPUB | Repack at deflate 9; embedded PNG optimized losslessly, JPEG re-encoded only when smaller; part names and order preserved | DOCX −10 %, PPTX −21 %, ODS −23 % |
| Video | x264 at the preset CRF | iPhone HEVC MOV 42.7 MB → 10.4 MB (−76 %, SSIM 0.99); already-efficient web videos skipped |
| Audio | FLAC level 12 (lossless); lossy audio ≤ 256 kbps skipped to avoid generation loss | FLAC −12 %, decoded audio identical |

---

## 2. Video

Private FFmpeg/FFprobe, explicit argument vectors, FFprobe output validation.

| Input | Convert targets | Tools |
|---|---|---|
| MP4, MOV, MKV, WebM, AVI | MP4, MOV, MKV, WebM, AVI, WMV, GIF, MP3 | Compress presets, trim, extract audio, remove audio, extract frames |

Presets (`crates/entropy-engine/src/media.rs`): High Quality (x264 CRF 18,
`slow`), Balanced (CRF 23, `slow`), Small File (CRF 28, `fast`), Web Optimized.
FLAC always encodes at `-compression_level 12` (bit-identical audio).

Proven: MP4→WebM (VP9/Opus), MP4 trim, MP4 extract audio.

---

## 3. Audio

| Input | Convert targets |
|---|---|
| MP3, WAV, FLAC, OGG, Opus, AAC/M4A, AIFF | MP3, AAC, WAV, FLAC, OGG, Opus, AIFF, WMA |

Bitrate change, trim, and metadata removal are FFmpeg operations.
Proven: WAV→FLAC, WAV→MP3.

---

## 4. PDF

| Operation / target | Engine | Notes |
|---|---|---|
| Merge, split, extract pages, rotate, organizer export | in-process `lopdf` | Structural, lossless. Proven: merge, split, rotate. |
| Compress (lossless) | QPDF when bundled, else `lopdf` stream compression | QPDF is optional (not in `REQUIRED_ENGINES`). |
| Compress (quality) | Ghostscript `pdfwrite` | Quality ≥ 85 → `/printer` (300 dpi), ≥ 50 → `/ebook` (150 dpi), lower → `/screen`. Text and vectors stay sharp; only embedded images are resampled. |
| Render to PNG / JPEG | Ghostscript | Proven (PNG). |
| → PPTX | LibreOffice `impress_pdf_import` | Proven (3-slide PPTX). |
| → DOCX | LibreOffice `writer_pdf_import` | Not in recorded proof. |
| → XLSX, Pages, EPUB, TXT, MD | in-process text/table export | Not in recorded proof. |

PDFium is staged in the bundle but no runtime backend calls it.

---

## 5. Documents, Presentations, Spreadsheets, Subtitles

| Kind | Inputs | Targets | Engine |
|---|---|---|---|
| Document | DOCX, RTF, TXT, MD, HTML, EPUB | DOCX, Pages, MD, TXT, EPUB, HTML, PDF | in-process text extraction and export (PDF via `lopdf`) |
| Presentation | PPTX/PPSX/POTX; PPT/PPS/POT input-only | PDF, JPEG, PNG | LibreOffice → PDF (private profile per job); JPEG/PNG rendered from that PDF by Ghostscript |
| Spreadsheet | XLSX/XLSM/XLTX, ODS/OTS, CSV, TSV; XLS/XLT input-only | XLSX, ODS, CSV, TSV, PDF | in-process parsing and export (PDF via `lopdf`) |
| Subtitle | SRT, VTT | SRT, VTT, TXT | in-process |

- CSV and TSV hold one table: a multi-sheet workbook writes **one file per
  worksheet**.
- PPTX is an export target only from PDF (see §4).
- Proven: PPTX→PDF, XLSX→CSV, XLSX→PDF, DOCX/RTF/TXT→PDF, SRT→TXT.

---

## 6. Archives & File Utilities

| Capability | Formats | Behaviour |
|---|---|---|
| Create | ZIP, TAR, TAR.GZ | Proven for all three. |
| Extract / inspect | ZIP, TAR, TAR.GZ, standalone GZIP, RAR (input-only) | Custom extraction loop into a private staging directory; rejects absolute paths, `..`, symlinks, hardlinks, and quota overruns. Proven: ZIP/TAR/TAR.GZ/GZIP extract. |
| RAR | input-only | Private `bsdtar` converts the RAR to a PAX tar in a private temp file, then the Rust TAR path validates and extracts it. RAR on a real RAR fixture is **not** in the recorded proof (no fixture was available). |
| Rename | any | Publication uses `renameat2(RENAME_NOREPLACE)`. |
| Find duplicates | any | Size grouping, then streaming BLAKE3. |
| Inspect | any | Writes a JSON report (`entropy-inspect-<job>.json`) with kind, MIME, size, and BLAKE3 hash. |

Archive limits (`ArchiveLimits::default`, `crates/entropy-engine/src/archive.rs`):
50,000 entries, 4 GiB per entry, 10 GiB total, decompression ratio 200:1
enforced after the first 1 MiB of decoded output.
