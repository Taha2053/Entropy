#!/usr/bin/env python3
"""Fetch the pinned PDFium archive and publish only verified runtime artifacts."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
import engine_mirror  # noqa: E402

MAX_ARCHIVE_BYTES = 32 * 1024 * 1024
MAX_MEMBER_BYTES = 128 * 1024 * 1024
ALLOWED_HOSTS = {
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-production-release-asset-2e65be.s3.amazonaws.com",
}


def verify_url(url: str) -> None:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme.lower() != "https":
        raise RuntimeError("PDFium download must use HTTPS")
    host = (parsed.hostname or "").lower()
    if host not in ALLOWED_HOSTS:
        raise RuntimeError(f"disallowed PDFium download host: {host}")



def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def safe_member(member: tarfile.TarInfo) -> bool:
    path = PurePosixPath(member.name)
    return (
        not path.is_absolute()
        and ".." not in path.parts
        and not member.issym()
        and not member.islnk()
        and (member.isdir() or member.isfile())
        and member.size <= MAX_MEMBER_BYTES
    )


def download(url: str, destination: Path) -> None:
    verify_url(url)
    request = urllib.request.Request(url, headers={"User-Agent": "entropy-build/1"})
    with urllib.request.urlopen(request, timeout=60) as response, destination.open("xb") as out:
        verify_url(response.geturl())
        length = response.headers.get("Content-Length")
        if length is not None and int(length) > MAX_ARCHIVE_BYTES:
            raise RuntimeError("PDFium archive exceeds download limit")
        copied = 0
        while chunk := response.read(1024 * 1024):
            copied += len(chunk)
            if copied > MAX_ARCHIVE_BYTES:
                raise RuntimeError("PDFium archive exceeds download limit")
            out.write(chunk)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--lock",
        type=Path,
        default=Path("packaging/engines/pdfium.lock.json"),
    )
    parser.add_argument("--dest-dir", type=Path, required=True)
    args = parser.parse_args()

    lock = json.loads(args.lock.read_text(encoding="utf-8"))
    expected = lock["sha256"].lower()
    if len(expected) != 64 or any(c not in "0123456789abcdef" for c in expected):
        raise RuntimeError("invalid pinned PDFium SHA-256")

    if not args.dest_dir.is_absolute():
        raise RuntimeError("--dest-dir must be an absolute path")
    destination = args.dest_dir.resolve()
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        raise RuntimeError(f"destination already exists: {destination}")

    with tempfile.TemporaryDirectory(prefix="entropy-pdfium-") as temporary:
        temporary_path = Path(temporary)
        archive = temporary_path / lock["name"]
        if not engine_mirror.fetch(lock["name"], expected, archive):
            download(lock["url"], archive)
        actual = sha256(archive)
        if actual != expected:
            raise RuntimeError(f"PDFium checksum mismatch: expected {expected}, got {actual}")

        staging = temporary_path / "publish"
        staging.mkdir(mode=0o755)
        found_library = False
        found_license = False
        with tarfile.open(archive, mode="r:gz") as source:
            members = source.getmembers()
            if sum(member.size for member in members if member.isfile()) > 512 * 1024 * 1024:
                raise RuntimeError("PDFium archive expands beyond the 512 MiB limit")
            for member in members:
                if not safe_member(member):
                    raise RuntimeError(f"unsafe PDFium archive member: {member.name!r}")
                basename = PurePosixPath(member.name).name
                if not member.isfile() or basename not in {"libpdfium.so", "LICENSE"}:
                    continue
                extracted = source.extractfile(member)
                if extracted is None:
                    raise RuntimeError(f"cannot read PDFium archive member: {member.name}")
                target = staging / basename
                with target.open("xb") as out:
                    shutil.copyfileobj(extracted, out, length=1024 * 1024)
                os.chmod(target, 0o644)
                found_library |= basename == "libpdfium.so"
                found_license |= basename == "LICENSE"

        if not found_library or not found_license:
            raise RuntimeError("PDFium archive lacks libpdfium.so or LICENSE")
        os.replace(staging, destination)

    print(f"PDFium {lock['version']} staged at {destination}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
