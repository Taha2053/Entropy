"""Prefer a SHA-256-verified local copy of a pinned archive from $ENTROPY_ENGINE_MIRROR.

The mirror is a plain directory (normally a download of the `engine-mirror` GitHub release) holding
byte-identical copies of pinned upstream archives under their lock-file names. A candidate is used
only when it is a regular file whose SHA-256 equals the lock pin; anything else is ignored and the
caller falls back to the upstream URL, which is verified against the same pin.
"""

from __future__ import annotations

import sys
import hashlib
import os
from pathlib import Path
import shutil

ENV = "ENTROPY_ENGINE_MIRROR"


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def find(name: str, sha256: str) -> Path | None:
    root = os.environ.get(ENV)
    if not root or not name or name != os.path.basename(name) or name in (".", ".."):
        return None
    candidate = Path(root) / name
    if candidate.is_symlink() or not candidate.is_file():
        return None
    if _sha256(candidate) != sha256.lower():
        print(f"  ignoring mirror copy of {name}: checksum mismatch")
        return None
    return candidate


def fetch(name: str, sha256: str, destination: Path) -> bool:
    """Copy the verified mirror file to a not-yet-existing `destination`; False when unavailable."""
    source = find(name, sha256)
    if source is None:
        return False
    with source.open("rb") as src, destination.open("xb") as out:
        shutil.copyfileobj(src, out, length=1024 * 1024)
    # stderr: callers such as fetch-windows-engines.py print a result path on stdout.
    print(f"  using mirror copy of {name}", file=sys.stderr)
    return True
