#!/usr/bin/env python3
"""Fetch Entropy's checksum-pinned AppImage packaging tool."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import tempfile
import urllib.parse
import urllib.request

MAX_BYTES = 64 * 1024 * 1024
ALLOWED_HOSTS = {"github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"}


def digest(path: Path) -> str:
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def validate_url(url: str) -> None:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme != "https" or parsed.hostname not in ALLOWED_HOSTS:
        raise RuntimeError(f"untrusted appimagetool URL: {url}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--lock",
        type=Path,
        default=Path("packaging/appimage/appimagetool.lock.json"),
    )
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    lock = json.loads(args.lock.read_text(encoding="utf-8"))
    expected = str(lock["sha256"]).lower()
    if len(expected) != 64 or any(character not in "0123456789abcdef" for character in expected):
        raise RuntimeError("invalid pinned appimagetool SHA-256")
    validate_url(str(lock["url"]))

    output = args.output.resolve()
    if output.exists():
        raise RuntimeError(f"output already exists: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="entropy-appimagetool-") as temporary:
        staged = Path(temporary) / "appimagetool"
        request = urllib.request.Request(str(lock["url"]), headers={"User-Agent": "entropy-build/1"})
        with urllib.request.urlopen(request, timeout=120) as response, staged.open("xb") as target:
            validate_url(response.geturl())
            length = response.headers.get("Content-Length")
            if length is not None and int(length) > MAX_BYTES:
                raise RuntimeError("appimagetool download exceeds size limit")
            total = 0
            while chunk := response.read(1024 * 1024):
                total += len(chunk)
                if total > MAX_BYTES:
                    raise RuntimeError("appimagetool download exceeds size limit")
                target.write(chunk)
        actual = digest(staged)
        if actual != expected:
            raise RuntimeError(f"appimagetool checksum mismatch: expected {expected}, got {actual}")
        os.chmod(staged, 0o755)
        os.replace(staged, output)

    print(f"appimagetool {lock['version']} staged at {output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
