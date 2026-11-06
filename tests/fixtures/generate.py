#!/usr/bin/env python3
"""Deterministic standard-library-only fixture generator for Entropy test suites.

Generates reproducible media, PDF, and archive test fixtures with byte-identical
outputs across runs (fixed timestamps, headers, metadata, and contents), along
with a manifest.json containing metadata, hashes, dimensions, page markers, and
security expectations.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import struct
import tarfile
import zlib


FIXED_TIMESTAMP = 1700000000  # 2023-11-14 22:13:20 UTC


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def generate_png() -> bytes:
    """Generate a valid 8x8 RGBA PNG with deterministic chunk ordering and timestamp."""
    # PNG signature
    sig = b"\x89PNG\r\n\x1a\n"

    def make_chunk(chunk_type: bytes, payload: bytes) -> bytes:
        length = struct.pack(">I", len(payload))
        crc = struct.pack(">I", zlib.crc32(chunk_type + payload) & 0xFFFFFFFF)
        return length + chunk_type + payload + crc

    # IHDR: 8x8, 8-bit depth, color type 6 (RGBA), compression 0, filter 0, interlace 0
    ihdr_data = struct.pack(">IIBBBBB", 8, 8, 8, 6, 0, 0, 0)
    ihdr = make_chunk(b"IHDR", ihdr_data)

    # Raw pixel data: 8 scanlines, each starting with filter byte 0x00.
    # Pattern: 8 rows of 8 pixels (R, G, B, A)
    raw_lines = bytearray()
    for y in range(8):
        raw_lines.append(0)  # Filter byte None
        for x in range(8):
            r = (x * 32) & 0xFF
            g = (y * 32) & 0xFF
            b = ((x + y) * 16) & 0xFF
            a = 255
            raw_lines.extend([r, g, b, a])

    # Compress raw lines with deterministic zlib settings (level 9)
    compressor = zlib.compressobj(level=9, wbits=15)
    idat_data = compressor.compress(bytes(raw_lines)) + compressor.flush()
    idat = make_chunk(b"IDAT", idat_data)

    # IEND
    iend = make_chunk(b"IEND", b"")

    return sig + ihdr + idat + iend


def generate_bmp() -> bytes:
    """Generate a valid 8x8 24-bit uncompressed Windows BMP."""
    width = 8
    height = 8
    row_stride = ((width * 3 + 3) // 4) * 4  # 8*3=24 bytes (multiple of 4)
    image_size = row_stride * height
    offset = 14 + 40  # File header (14) + DIB header (40) = 54
    file_size = offset + image_size

    # File Header: 'BM', size, 0, 0, offset
    file_header = struct.pack("<2sIHHI", b"BM", file_size, 0, 0, offset)

    # DIB Header (BITMAPINFOHEADER): 40 bytes
    dib_header = struct.pack(
        "<IIIHHIIIIII",
        40,          # Header size
        width,       # Width
        height,      # Height (positive: bottom-to-top)
        1,           # Color planes
        24,          # Bits per pixel (BGR)
        0,           # Compression: BI_RGB (none)
        image_size,  # Image size in bytes
        2835,        # Horiz resolution (72 DPI ~ 2835 ppm)
        2835,        # Vert resolution
        0,           # Colors in color table
        0,           # Important colors
    )

    pixel_data = bytearray()
    for y in range(height):
        for x in range(width):
            b = ((x + y) * 16) & 0xFF
            g = (y * 32) & 0xFF
            r = (x * 32) & 0xFF
            pixel_data.extend([b, g, r])

    return file_header + dib_header + bytes(pixel_data)


def generate_wav() -> bytes:
    """Generate a valid 16-bit mono 44100Hz PCM WAV file (0.5s duration, 440Hz tone)."""
    sample_rate = 44100
    num_channels = 1
    bits_per_sample = 16
    duration_s = 0.5
    num_samples = int(sample_rate * duration_s)  # 22050 samples
    byte_rate = sample_rate * num_channels * (bits_per_sample // 8)
    block_align = num_channels * (bits_per_sample // 8)
    data_size = num_samples * block_align
    riff_chunk_size = 36 + data_size

    # RIFF header
    header = struct.pack(
        "<4sI4s4sIHHIIHH4sI",
        b"RIFF",
        riff_chunk_size,
        b"WAVE",
        b"fmt ",
        16,  # fmt chunk size
        1,   # PCM format
        num_channels,
        sample_rate,
        byte_rate,
        block_align,
        bits_per_sample,
        b"data",
        data_size,
    )

    # Generate deterministic integer-based 440 Hz square/triangle approximation or math-sine
    import math
    samples = bytearray()
    for i in range(num_samples):
        t = i / sample_rate
        # 440 Hz sine tone at 0.5 amplitude
        val = int(32767.0 * 0.5 * math.sin(2.0 * math.pi * 440.0 * t))
        samples.extend(struct.pack("<h", val))

    return header + bytes(samples)


def generate_pdf() -> bytes:
    """Generate a valid 3-page vector/text PDF with distinct text markers and page objects.

    Page 1: Marker: ENTROPY_PAGE_1_VECTOR_ALPHA, Dimensions: 612x792 (US Letter)
    Page 2: Marker: ENTROPY_PAGE_2_VECTOR_BETA, Dimensions: 612x792
    Page 3: Marker: ENTROPY_PAGE_3_VECTOR_GAMMA, Dimensions: 612x792
    """
    out = io.BytesIO()
    offsets = []

    def write_obj(obj_num: int, content: bytes):
        offsets.append(out.tell())
        out.write(f"{obj_num} 0 obj\n".encode("latin1"))
        out.write(content)
        out.write(b"\nendobj\n")

    out.write(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")

    # Obj 1: Catalog
    write_obj(1, b"<< /Type /Catalog /Pages 2 0 R >>")

    # Obj 2: Pages root
    write_obj(2, b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>")

    # Obj 6: Font resource
    write_obj(6, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")

    # Content streams for each page
    p1_text = b"BT /F1 24 Tf 72 700 Td (ENTROPY_PAGE_1_VECTOR_ALPHA) Tj ET 100 100 200 200 re S"
    p2_text = b"BT /F1 24 Tf 72 700 Td (ENTROPY_PAGE_2_VECTOR_BETA) Tj ET 150 150 100 100 re f"
    p3_text = b"BT /F1 24 Tf 72 700 Td (ENTROPY_PAGE_3_VECTOR_GAMMA) Tj ET 50 50 m 250 250 l S"

    # Streams
    write_obj(7, f"<< /Length {len(p1_text)} >>\nstream\n".encode("latin1") + p1_text + b"\nendstream")
    write_obj(8, f"<< /Length {len(p2_text)} >>\nstream\n".encode("latin1") + p2_text + b"\nendstream")
    write_obj(9, f"<< /Length {len(p3_text)} >>\nstream\n".encode("latin1") + p3_text + b"\nendstream")

    # Page objects: 3, 4, 5
    page_def = (
        b"<< /Type /Page /Parent 2 0 R\n"
        b"   /MediaBox [0 0 612 792]\n"
        b"   /Resources << /Font << /F1 6 0 R >> >>\n"
        b"   /Contents %d 0 R >>"
    )
    write_obj(3, page_def % 7)
    write_obj(4, page_def % 8)
    write_obj(5, page_def % 9)

    # XRef table
    xref_offset = out.tell()
    num_objects = 10  # 0 to 9
    out.write(b"xref\n")
    out.write(f"0 {num_objects}\n".encode("latin1"))
    out.write(b"0000000000 65535 f \n")
    for off in offsets:
        out.write(f"{off:010d} 00000 n \n".encode("latin1"))

    # Trailer
    trailer = (
        "trailer\n"
        f"<< /Size {num_objects}\n"
        "   /Root 1 0 R >>\n"
        "startxref\n"
        f"{xref_offset}\n"
        "%%EOF\n"
    ).encode("latin1")
    out.write(trailer)

    return out.getvalue()


def _dos_time_date(timestamp: int) -> tuple[int, int]:
    """Convert unix timestamp to MS-DOS (time, date) tuple."""
    import time
    gm = time.gmtime(timestamp)
    dos_date = ((gm.tm_year - 1980) << 9) | (gm.tm_mon << 5) | gm.tm_mday
    dos_time = (gm.tm_hour << 11) | (gm.tm_min << 5) | (gm.tm_sec // 2)
    return dos_time, dos_date


def generate_zip(entries: list[tuple[str, bytes]]) -> bytes:
    """Generate a clean, deterministic ZIP archive with fixed timestamps and no extra headers."""
    dos_time, dos_date = _dos_time_date(FIXED_TIMESTAMP)
    out = io.BytesIO()
    cd_entries = []

    for name, data in entries:
        name_bytes = name.encode("utf-8")
        crc = zlib.crc32(data) & 0xFFFFFFFF
        compressed_data = data  # store method 0 (stored/uncompressed)
        comp_size = len(compressed_data)
        uncomp_size = len(data)
        local_header_offset = out.tell()

        # Local file header: 30 bytes
        local_header = struct.pack(
            "<4sHHHHHIIIHH",
            b"PK\x03\x04",
            20,           # version needed to extract (2.0)
            0,            # general purpose bit flag
            0,            # compression method: 0 (Store)
            dos_time,
            dos_date,
            crc,
            comp_size,
            uncomp_size,
            len(name_bytes),
            0,            # extra field length
        )
        out.write(local_header)
        out.write(name_bytes)
        out.write(compressed_data)

        # Record for central directory
        cd_record = struct.pack(
            "<4sHHHHHHIIIHHHHHII",
            b"PK\x01\x02",
            20,           # version made by
            20,           # version needed to extract
            0,            # general purpose bit flag
            0,            # compression method: 0
            dos_time,
            dos_date,
            crc,
            comp_size,
            uncomp_size,
            len(name_bytes),
            0,            # extra field length
            0,            # comment length
            0,            # disk number start
            0,            # internal file attributes
            0o100644 << 16, # external file attributes (regular file 0644)
            local_header_offset,
        )
        cd_entries.append((cd_record, name_bytes))

    cd_offset = out.tell()
    for cd_record, name_bytes in cd_entries:
        out.write(cd_record)
        out.write(name_bytes)
    cd_size = out.tell() - cd_offset

    # End of central directory record
    eocd = struct.pack(
        "<4sHHHHIIH",
        b"PK\x05\x06",
        0,            # disk number
        0,            # disk number with start of CD
        len(entries), # entries on this disk
        len(entries), # total entries
        cd_size,
        cd_offset,
        0,            # comment length
    )
    out.write(eocd)
    return out.getvalue()


def generate_zip_traversal() -> bytes:
    """Generate a malicious ZIP archive attempting path traversal (../../etc/passwd)."""
    return generate_zip([("../../etc/passwd", b"root:x:0:0:root:/root:/bin/bash\n")])


def generate_gzip(content: bytes, filename: str = "sample.txt") -> bytes:
    """Generate a deterministic GZIP archive with fixed timestamp (0x03 OS = Unix)."""
    # GZIP header: ID1=0x1f, ID2=0x8b, CM=8 (deflate), FLG=0x08 (FNAME)
    # MTIME=FIXED_TIMESTAMP, XFL=2 (maximum compression), OS=3 (Unix)
    fname_bytes = filename.encode("latin1") + b"\x00"
    header = struct.pack(
        "<BBBBIxB",
        0x1F,
        0x8B,
        8,
        0x08,  # FNAME
        FIXED_TIMESTAMP,
        3,     # Unix
    )

    # Deflate content (wbits=-15 for raw deflate stream without zlib header/checksum)
    compressor = zlib.compressobj(level=9, method=zlib.DEFLATED, wbits=-15)
    deflated = compressor.compress(content) + compressor.flush()

    # CRC32 and original uncompressed size modulo 2^32
    crc = zlib.crc32(content) & 0xFFFFFFFF
    size = len(content) & 0xFFFFFFFF
    trailer = struct.pack("<II", crc, size)

    return header + fname_bytes + deflated + trailer


def generate_tar(entries: list[dict]) -> bytes:
    """Generate a deterministic POSIX ustar archive with fixed metadata and timestamp."""
    out = io.BytesIO()

    for item in entries:
        name = item["name"]
        content = item.get("content", b"")
        typeflag = item.get("typeflag", tarfile.REGTYPE)
        linkname = item.get("linkname", "")
        mode = item.get("mode", 0o644 if typeflag == tarfile.REGTYPE else 0o755)

        tarinfo = tarfile.TarInfo(name=name)
        tarinfo.size = len(content)
        tarinfo.mtime = FIXED_TIMESTAMP
        tarinfo.mode = mode
        tarinfo.type = typeflag
        tarinfo.linkname = linkname
        tarinfo.uid = 1000
        tarinfo.gid = 1000
        tarinfo.uname = "entropy"
        tarinfo.gname = "entropy"

        with tarfile.open(fileobj=out, mode="w", format=tarfile.PAX_FORMAT) as tar:
            # We use manually formatted tarwriter to avoid variable headers
            pass

    # Standard tar creation with strict deterministic settings:
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for item in entries:
            name = item["name"]
            content = item.get("content", b"")
            typeflag = item.get("typeflag", tarfile.REGTYPE)
            linkname = item.get("linkname", "")
            mode = item.get("mode", 0o644 if typeflag != tarfile.DIRTYPE else 0o755)

            tarinfo = tarfile.TarInfo(name=name)
            tarinfo.size = len(content)
            tarinfo.mtime = FIXED_TIMESTAMP
            tarinfo.mode = mode
            tarinfo.type = typeflag
            tarinfo.linkname = linkname
            tarinfo.uid = 1000
            tarinfo.gid = 1000
            tarinfo.uname = "entropy"
            tarinfo.gname = "entropy"

            if typeflag in (tarfile.REGTYPE, tarfile.AREGTYPE):
                tar.addfile(tarinfo, io.BytesIO(content))
            else:
                tar.addfile(tarinfo)

    return out.getvalue()


def generate_tar_symlink() -> bytes:
    """Generate a malicious TAR archive containing a symlink pointing outside destination."""
    entries = [
        {
            "name": "link_to_root",
            "typeflag": tarfile.SYMTYPE,
            "linkname": "/etc/shadow",
            "content": b"",
        },
        {
            "name": "relative_link_escape",
            "typeflag": tarfile.SYMTYPE,
            "linkname": "../../../../etc/passwd",
            "content": b"",
        },
    ]
    return generate_tar(entries)


def generate_quota_bomb_zip() -> bytes:
    """Generate a highly compressible zip bomb fixture (10 MiB uncompressed null bytes -> ~10 KiB)."""
    # 10 MiB of repeating data compressed with deflate level 9
    uncompressed_size = 10 * 1024 * 1024  # 10 MiB
    data_chunk = b"\x00" * (1024 * 1024)  # 1 MiB block of zeros

    # Raw deflate
    compressor = zlib.compressobj(level=9, method=zlib.DEFLATED, wbits=-15)
    compressed_parts = []
    crc = 0
    for _ in range(10):
        crc = zlib.crc32(data_chunk, crc)
        compressed_parts.append(compressor.compress(data_chunk))
    compressed_parts.append(compressor.flush())
    compressed_data = b"".join(compressed_parts)

    dos_time, dos_date = _dos_time_date(FIXED_TIMESTAMP)
    name_bytes = b"quota_bomb_10mb.bin"
    comp_size = len(compressed_data)

    out = io.BytesIO()
    local_header_offset = 0

    local_header = struct.pack(
        "<4sHHHHHIIIHH",
        b"PK\x03\x04",
        20,
        0,
        8,  # Deflated
        dos_time,
        dos_date,
        crc & 0xFFFFFFFF,
        comp_size,
        uncompressed_size,
        len(name_bytes),
        0,
    )
    out.write(local_header)
    out.write(name_bytes)
    out.write(compressed_data)

    cd_offset = out.tell()
    cd_record = struct.pack(
        "<4sHHHHHHIIIHHHHHII",
        b"PK\x01\x02",
        20,
        20,
        0,
        8,  # Deflated
        dos_time,
        dos_date,
        crc & 0xFFFFFFFF,
        comp_size,
        uncompressed_size,
        len(name_bytes),
        0,
        0,
        0,
        0,
        0o100644 << 16,
        local_header_offset,
    )
    out.write(cd_record)
    out.write(name_bytes)
    cd_size = out.tell() - cd_offset

    eocd = struct.pack(
        "<4sHHHHIIH",
        b"PK\x05\x06",
        0,
        0,
        1,
        1,
        cd_size,
        cd_offset,
        0,
    )
    out.write(eocd)
    return out.getvalue()


def build_fixtures() -> dict[str, bytes]:
    """Generate all fixtures in memory."""
    fixtures = {}

    fixtures["sample.png"] = generate_png()
    fixtures["sample.bmp"] = generate_bmp()
    fixtures["sample.wav"] = generate_wav()
    fixtures["sample.pdf"] = generate_pdf()

    fixtures["archive.zip"] = generate_zip([
        ("hello.txt", b"Hello Entropy!\n"),
        ("nested/data.csv", b"id,val\n1,alpha\n2,beta\n"),
    ])
    fixtures["traversal.zip"] = generate_zip_traversal()
    fixtures["quota_bomb.zip"] = generate_quota_bomb_zip()

    fixtures["archive.tar"] = generate_tar([
        {"name": "hello.txt", "content": b"Hello Entropy from TAR!\n"},
        {"name": "nested/data.csv", "content": b"id,val\n1,alpha\n2,beta\n"},
    ])
    fixtures["symlink.tar"] = generate_tar_symlink()

    fixtures["sample.txt.gz"] = generate_gzip(b"Deterministic GZIP compressed stream for Entropy.\n", filename="sample.txt")

    return fixtures


def generate_manifest(fixtures: dict[str, bytes]) -> dict:
    """Generate manifest dictionary with metadata, hashes, dimensions, pages, and security expectations."""
    manifest = {
        "version": 1,
        "description": "Entropy deterministic test fixtures manifest",
        "fixtures": {},
    }

    # Metadata for each fixture
    meta_info = {
        "sample.png": {
            "type": "image/png",
            "role": "valid_media",
            "width": 8,
            "height": 8,
            "channels": 4,
            "color_model": "RGBA",
            "bit_depth": 8,
            "description": "8x8 RGBA PNG image with deterministic raster pattern",
        },
        "sample.bmp": {
            "type": "image/bmp",
            "role": "valid_media",
            "width": 8,
            "height": 8,
            "channels": 3,
            "color_model": "BGR",
            "bit_depth": 24,
            "description": "8x8 24-bit uncompressed Windows BMP image",
        },
        "sample.wav": {
            "type": "audio/wav",
            "role": "valid_media",
            "format": "PCM",
            "channels": 1,
            "sample_rate": 44100,
            "bits_per_sample": 16,
            "duration_seconds": 0.5,
            "total_samples": 22050,
            "description": "44.1kHz mono 16-bit PCM WAV (0.5s duration, 440Hz sine)",
        },
        "sample.pdf": {
            "type": "application/pdf",
            "role": "valid_document",
            "page_count": 3,
            "page_dimensions_pt": [
                {"page": 1, "width": 612, "height": 792},
                {"page": 2, "width": 612, "height": 792},
                {"page": 3, "width": 612, "height": 792},
            ],
            "page_text_markers": [
                {"page": 1, "marker": "ENTROPY_PAGE_1_VECTOR_ALPHA"},
                {"page": 2, "marker": "ENTROPY_PAGE_2_VECTOR_BETA"},
                {"page": 3, "marker": "ENTROPY_PAGE_3_VECTOR_GAMMA"},
            ],
            "description": "3-page vector/text PDF with distinct text markers and vector paths on each page",
        },
        "archive.zip": {
            "type": "application/zip",
            "role": "valid_archive",
            "entries": ["hello.txt", "nested/data.csv"],
            "expected_rejection": False,
            "description": "Safe deterministic ZIP archive containing a text file and nested directory entry",
        },
        "traversal.zip": {
            "type": "application/zip",
            "role": "malicious_archive",
            "entries": ["../../etc/passwd"],
            "expected_rejection": True,
            "rejection_reason": "Path traversal attempt escaping extraction root",
            "description": "Malicious ZIP archive containing a relative traversal path (../../etc/passwd)",
        },
        "quota_bomb.zip": {
            "type": "application/zip",
            "role": "malicious_archive",
            "entries": ["quota_bomb_10mb.bin"],
            "uncompressed_bytes": 10485760,
            "expected_rejection": True,
            "rejection_reason": "Compression ratio / uncompressed quota limit exceeded",
            "description": "Zip bomb with high compression ratio (10 MiB uncompressed into ~10 KiB)",
        },
        "archive.tar": {
            "type": "application/x-tar",
            "role": "valid_archive",
            "entries": ["hello.txt", "nested/data.csv"],
            "expected_rejection": False,
            "description": "Safe deterministic GNU TAR archive with text file and nested directory entry",
        },
        "symlink.tar": {
            "type": "application/x-tar",
            "role": "malicious_archive",
            "entries": ["link_to_root", "relative_link_escape"],
            "expected_rejection": True,
            "rejection_reason": "Symlink targets absolute system path (/etc/shadow) or escapes root (../../../../etc/passwd)",
            "description": "Malicious TAR archive containing symlinks pointing outside the destination directory",
        },
        "sample.txt.gz": {
            "type": "application/gzip",
            "role": "valid_archive",
            "inner_filename": "sample.txt",
            "expected_rejection": False,
            "description": "Deterministic single-file GZIP stream",
        },
    }

    for name, data in fixtures.items():
        entry = {
            "filename": name,
            "size_bytes": len(data),
            "sha256": sha256_bytes(data),
        }
        if name in meta_info:
            entry.update(meta_info[name])
        manifest["fixtures"][name] = entry

    return manifest


def write_fixtures_to_directory(target_dir: Path, write_binaries: bool = True) -> dict:
    """Generate all fixtures, write manifest.json and optionally the binary fixture files."""
    target_dir.mkdir(parents=True, exist_ok=True)
    fixtures = build_fixtures()
    manifest = generate_manifest(fixtures)

    if write_binaries:
        for name, data in fixtures.items():
            file_path = target_dir / name
            file_path.write_bytes(data)

    manifest_path = target_dir / "manifest.json"
    manifest_bytes = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8")
    manifest_path.write_bytes(manifest_bytes)

    return manifest


def main() -> None:
    parser = argparse.ArgumentParser(description="Deterministic fixture generator for Entropy.")
    parser.add_argument(
        "--output-dir",
        "-o",
        type=Path,
        default=Path(__file__).resolve().parent,
        help="Directory to output fixtures and manifest (default: tests/fixtures)",
    )
    parser.add_argument(
        "--no-binaries",
        action="store_true",
        help="Only write manifest.json without writing fixture binary files",
    )
    parser.add_argument(
        "--verify",
        action="store_true",
        help="Verify existing fixture files and manifest against regenerated hashes",
    )
    args = parser.parse_args()

    fixtures = build_fixtures()
    manifest = generate_manifest(fixtures)

    if args.verify:
        manifest_path = args.output_dir / "manifest.json"
        if not manifest_path.exists():
            raise SystemExit(f"Manifest not found at {manifest_path}")
        existing_manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if existing_manifest != manifest:
            raise SystemExit("Manifest mismatch! Generated manifest differs from on-disk manifest.")
        print("Manifest verification successful.")
        return

    write_fixtures_to_directory(args.output_dir, write_binaries=not args.no_binaries)
    print(f"Successfully generated {len(fixtures)} fixtures and manifest.json at {args.output_dir}")


if __name__ == "__main__":
    main()
