#!/usr/bin/env python3
"""Fetch the pinned Inno Setup compiler and install it into a dedicated wine prefix.

Build-time only. The installer is downloaded from the jrsoftware release
recorded in packaging/windows/innosetup.lock.json, verified against the
recorded SHA-256, then installed silently into a private wine prefix. The
user's ~/.wine is never touched and an existing install is never overwritten.

Usage:
    scripts/fetch-innosetup.py [--lock FILE] [--cache DIR] [--prefix DIR]
Prints the path of ISCC.exe (Unix path) on success.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
import engine_mirror  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_LOCK = ROOT / "packaging" / "windows" / "innosetup.lock.json"
DEFAULT_CACHE = Path("/tmp/entropy-win/cache")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def reject_symlink(path: Path) -> None:
    if path.is_symlink():
        sys.exit(f"error: refusing symlink: {path}")


def download(lock: dict, cache: Path) -> Path:
    cache.mkdir(parents=True, exist_ok=True)
    reject_symlink(cache)
    target = cache / lock["filename"]
    reject_symlink(target)
    if target.exists():
        if sha256_file(target) == lock["sha256"]:
            return target
        sys.exit(f"error: cached {target} has wrong checksum; remove it and retry")
    staged = cache / (".mirror-" + lock["filename"])
    staged.unlink(missing_ok=True)
    if engine_mirror.fetch(lock["filename"], lock["sha256"], staged):
        os.replace(staged, target)
        return target
    request = urllib.request.Request(lock["url"], headers={"User-Agent": "entropy-build/1"})
    with tempfile.NamedTemporaryFile(dir=cache, prefix=".innosetup-", delete=False) as tmp:
        tmp_path = Path(tmp.name)
        try:
            with urllib.request.urlopen(request, timeout=300) as response:
                shutil.copyfileobj(response, tmp)
        except BaseException:
            tmp_path.unlink(missing_ok=True)
            raise
    actual = sha256_file(tmp_path)
    if actual != lock["sha256"]:
        tmp_path.unlink(missing_ok=True)
        sys.exit(f"error: checksum mismatch for {lock['url']}: {actual} != {lock['sha256']}")
    os.link(tmp_path, target)  # fails if target appeared meanwhile: no clobber
    tmp_path.unlink()
    return target


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK)
    parser.add_argument("--cache", type=Path, default=DEFAULT_CACHE)
    parser.add_argument("--prefix", type=Path, help="wine prefix (default: lock wine_prefix)")
    args = parser.parse_args()

    lock = json.loads(args.lock.read_text())
    prefix = args.prefix or Path(lock["wine_prefix"])
    if prefix.resolve() == (Path.home() / ".wine").resolve():
        sys.exit("error: refusing to use ~/.wine")
    reject_symlink(prefix)
    if shutil.which("wine") is None:
        sys.exit("error: wine not found on PATH")

    install_unix = prefix / "drive_c" / lock["install_dir"].split(":\\", 1)[1]
    iscc = install_unix / "ISCC.exe"
    if iscc.is_file():
        print(iscc)
        return 0
    if install_unix.exists():
        sys.exit(f"error: {install_unix} exists but has no ISCC.exe; remove it manually")

    installer = download(lock, args.cache)
    env = dict(os.environ, WINEPREFIX=str(prefix), WINEDEBUG="-all", WINEDLLOVERRIDES="mscoree,mshtml=")
    env.pop("WINEARCH", None)
    subprocess.run(
        ["wine", str(installer), "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART",
         "/SP-", f"/DIR={lock['install_dir']}"],
        env=env, check=True, timeout=900,
    )
    if not iscc.is_file():
        sys.exit(f"error: install finished but {iscc} is missing")
    print(iscc)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
