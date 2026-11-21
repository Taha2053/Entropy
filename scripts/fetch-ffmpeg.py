#!/usr/bin/env python3
"""Fetch and publish Entropy's pinned static FFmpeg and FFprobe binaries."""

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
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
import engine_mirror  # noqa: E402

MAX_ARCHIVE_BYTES = 192 * 1024 * 1024
MAX_MEMBER_BYTES = 256 * 1024 * 1024
REQUIRED = {"ffmpeg", "ffprobe"}
LICENSE_NAMES = {"LICENSE", "LICENSE.txt", "COPYING", "COPYING.GPLv3"}


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download(url: str, output: Path) -> None:
    request = urllib.request.Request(url, headers={"User-Agent": "entropy-build/1"})
    with urllib.request.urlopen(request, timeout=120) as response, output.open("xb") as target:
        length = response.headers.get("Content-Length")
        if length is not None and int(length) > MAX_ARCHIVE_BYTES:
            raise RuntimeError("FFmpeg archive exceeds download limit")
        total = 0
        while chunk := response.read(1024 * 1024):
            total += len(chunk)
            if total > MAX_ARCHIVE_BYTES:
                raise RuntimeError("FFmpeg archive exceeds download limit")
            target.write(chunk)


def safe(member: tarfile.TarInfo) -> bool:
    path = PurePosixPath(member.name)
    return (
        not path.is_absolute()
        and ".." not in path.parts
        and not member.issym()
        and not member.islnk()
        and (member.isfile() or member.isdir())
        and member.size <= MAX_MEMBER_BYTES
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--lock",
        type=Path,
        default=Path("packaging/engines/ffmpeg.lock.json"),
    )
    parser.add_argument("--dest-dir", type=Path, required=True)
    args = parser.parse_args()

    lock = json.loads(args.lock.read_text(encoding="utf-8"))
    expected = str(lock["sha256"]).lower()
    if len(expected) != 64 or any(c not in "0123456789abcdef" for c in expected):
        raise RuntimeError("invalid pinned FFmpeg SHA-256")

    destination = args.dest_dir.resolve()
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        raise RuntimeError(f"destination already exists: {destination}")

    with tempfile.TemporaryDirectory(prefix="entropy-ffmpeg-") as temporary:
        temp = Path(temporary)
        archive = temp / lock["name"]
        if not engine_mirror.fetch(lock["name"], expected, archive):
            download(lock["url"], archive)
        actual = file_sha256(archive)
        if actual != expected:
            raise RuntimeError(f"FFmpeg checksum mismatch: expected {expected}, got {actual}")

        staging = temp / "publish"
        staging.mkdir(mode=0o755)
        found: set[str] = set()
        license_found = False
        with tarfile.open(archive, mode="r:xz") as source:
            for member in source.getmembers():
                if not safe(member):
                    raise RuntimeError(f"unsafe FFmpeg archive member: {member.name!r}")
                if not member.isfile():
                    continue
                path = PurePosixPath(member.name)
                basename = path.name
                wanted_binary = basename in REQUIRED and "bin" in path.parts
                wanted_license = basename in LICENSE_NAMES
                if not wanted_binary and not wanted_license:
                    continue
                target_name = basename if wanted_binary else "LICENSE"
                if target_name in found or (wanted_license and license_found):
                    continue
                stream = source.extractfile(member)
                if stream is None:
                    raise RuntimeError(f"cannot read FFmpeg archive member: {member.name}")
                target = staging / target_name
                with target.open("xb") as output:
                    shutil.copyfileobj(stream, output, length=1024 * 1024)
                if wanted_binary:
                    os.chmod(target, 0o755)
                    found.add(basename)
                else:
                    os.chmod(target, 0o644)
                    license_found = True

        missing = REQUIRED - found
        if missing or not license_found:
            raise RuntimeError(
                f"FFmpeg archive missing binaries/license: binaries={sorted(missing)}, license={not license_found}"
            )
        os.replace(staging, destination)

    print(f"FFmpeg {lock['version']} staged at {destination}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
