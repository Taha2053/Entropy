# Entropy Test Fixtures

Deterministic, standard-library-only test fixtures and generator for Entropy test suites and backend verification.

## Overview

The fixture generator `generate.py` builds reproducible media, PDF, and archive test inputs without external dependencies. Every run generates byte-identical outputs, allowing tests to either generate fixtures dynamically in temporary directories or verify against the recorded SHA-256 hashes in `manifest.json`.

Generated binaries are ignored by git in `tests/fixtures/.gitignore`, ensuring repository cleanliness while keeping the source manifest and generator tracked.

## Usage

### Generating Fixtures

To generate fixtures and the manifest in `tests/fixtures/`:

```bash
python3 tests/fixtures/generate.py
```

To generate fixtures into a custom temporary directory (e.g. during integration tests):

```bash
python3 tests/fixtures/generate.py --output-dir /tmp/entropy-test-fixtures
```

### Verifying Hashes

To verify that the current generator produces outputs matching `manifest.json`:

```bash
python3 tests/fixtures/generate.py --verify
```

### Manifest Only

To regenerate `manifest.json` without writing out binary fixture files:

```bash
python3 tests/fixtures/generate.py --no-binaries
```

## Fixture Inventory

### Valid Media & Document Fixtures

| File | Type | Dimensions / Duration | Characteristics / Assertions |
|------|------|------------------------|------------------------------|
| `sample.png` | `image/png` | 8x8 RGBA (8-bit) | Deterministic raster pattern, valid PNG header & IDAT chunks |
| `sample.bmp` | `image/bmp` | 8x8 BGR (24-bit) | Standard uncompressed Windows DIB BITMAPINFOHEADER |
| `sample.wav` | `audio/wav` | 0.5s duration (22050 samples) | 44.1 kHz, 16-bit signed PCM mono, 440 Hz sine tone |
| `sample.pdf` | `application/pdf` | 3 pages (612x792 pt each) | Vector paths + distinct selectable text markers on each page (`ENTROPY_PAGE_1_VECTOR_ALPHA`, `ENTROPY_PAGE_2_VECTOR_BETA`, `ENTROPY_PAGE_3_VECTOR_GAMMA`) |

### Safe Archive Fixtures

| File | Type | Contents | Characteristics |
|------|------|----------|-----------------|
| `archive.zip` | `application/zip` | `hello.txt`, `nested/data.csv` | Standard deterministic zip file |
| `archive.tar` | `application/x-tar` | `hello.txt`, `nested/data.csv` | Standard deterministic POSIX/GNU tar archive |
| `sample.txt.gz` | `application/gzip` | `sample.txt` | Standard deterministic gzip compressed stream |

### Security & Malicious Rejection Fixtures

Entropy treats all user inputs and archive contents as untrusted. These fixtures verify security invariants and fail-closed behaviors:

| File | Type | Payload / Attack Vector | Expected Handling |
|------|------|-------------------------|-------------------|
| `traversal.zip` | `application/zip` | Contains `../../etc/passwd` | **Must be rejected**. Path traversal outside extraction root must fail closed before staging or extraction. |
| `symlink.tar` | `application/x-tar` | Contains symlinks pointing to `/etc/shadow` and `../../../../etc/passwd` | **Must be rejected**. Links targeting absolute host paths or escaping the extraction root must be rejected. |
| `quota_bomb.zip` | `application/zip` | Decompresses 10 MiB of data from ~10 KiB archive (>1000:1 ratio) | **Must be rejected**. Exceeds uncompressed quota or decompression expansion safety bounds. |

## Manifest Schema

`manifest.json` provides:
- File metadata (`type`, `role`, `size_bytes`, `sha256`).
- Media specifications (`width`, `height`, `channels`, `color_model`, `sample_rate`, `duration_seconds`).
- Document specifications (`page_count`, `page_dimensions_pt`, `page_text_markers`).
- Archive specifications (`entries`, `expected_rejection`, `rejection_reason`, `uncompressed_bytes`).
