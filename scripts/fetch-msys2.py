#!/usr/bin/env python3
"""Fetch MSYS2 UCRT64 packages and their dependency closure into a sysroot.

Build-time only: provides the Windows GTK/libadwaita runtime and the native
codec CLIs (libheif, libarchive, libjpeg-turbo) for cross-compiling and
packaging Entropy for Windows. Nothing here runs on users' machines.

Every package is checked against the SHA-256 recorded in the signed MSYS2
repository database, and the resolved set is written to a lock file
(name, version, filename, sha256, license) so a build is reproducible and
license-reviewable.

Usage:
    scripts/fetch-msys2.py --sysroot /tmp/entropy-win/sysroot \
        --lock packaging/windows/msys2.lock.json gtk4 libadwaita libheif ...
    scripts/fetch-msys2.py --sysroot ... --from-lock packaging/windows/msys2.lock.json
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request

REPO = "https://repo.msys2.org/mingw/ucrt64/"
PREFIX = "mingw-w64-ucrt-x86_64-"
USER_AGENT = {"User-Agent": "entropy-build/1"}


def fetch(url: str) -> bytes:
    request = urllib.request.Request(url, headers=USER_AGENT)
    with urllib.request.urlopen(request, timeout=300) as response:
        return response.read()


def zstd_decompress(data: bytes) -> bytes:
    return subprocess.run(
        ["zstd", "-d", "-c", "-q"], input=data, capture_output=True, check=True
    ).stdout


def parse_database(raw: bytes) -> dict[str, dict]:
    packages: dict[str, dict] = {}
    provides: dict[str, str] = {}
    with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
        for member in archive.getmembers():
            if not member.name.endswith("/desc"):
                continue
            text = archive.extractfile(member).read().decode()
            fields: dict[str, list[str]] = {}
            for block in text.strip().split("\n\n"):
                lines = block.strip().split("\n")
                fields[lines[0].strip("%")] = lines[1:]
            name = fields["NAME"][0]
            packages[name] = {
                "name": name,
                "version": fields["VERSION"][0],
                "filename": fields["FILENAME"][0],
                "sha256": fields["SHA256SUM"][0],
                "license": " ".join(fields.get("LICENSE", [])),
                "depends": fields.get("DEPENDS", []),
            }
            for item in fields.get("PROVIDES", []):
                provides[re.split(r"[<>=]", item)[0]] = name
    for alias, target in provides.items():
        packages.setdefault(alias, packages[target])
    return packages


def resolve(packages: dict[str, dict], roots: list[str]) -> list[dict]:
    resolved: dict[str, dict] = {}
    pending = [r if r.startswith(PREFIX) else PREFIX + r for r in roots]
    while pending:
        name = re.split(r"[<>=]", pending.pop())[0]
        if name not in packages:
            sys.exit(f"error: package {name} not in UCRT64 repository")
        package = packages[name]
        if package["name"] in resolved:
            continue
        resolved[package["name"]] = package
        pending.extend(package["depends"])
    return sorted(resolved.values(), key=lambda p: p["name"])


def install(packages: list[dict], sysroot: Path, cache: Path) -> None:
    cache.mkdir(parents=True, exist_ok=True)
    sysroot.mkdir(parents=True, exist_ok=True)
    for package in packages:
        archive = cache / package["filename"]
        if not archive.exists() or hashlib.sha256(archive.read_bytes()).hexdigest() != package["sha256"]:
            data = fetch(REPO + package["filename"])
            if hashlib.sha256(data).hexdigest() != package["sha256"]:
                sys.exit(f"error: checksum mismatch for {package['filename']}")
            archive.write_bytes(data)
        payload = zstd_decompress(archive.read_bytes())
        with tarfile.open(fileobj=io.BytesIO(payload)) as tar:
            for member in tar.getmembers():
                if member.name.startswith(".") or not member.name.startswith("ucrt64/"):
                    continue
                if member.issym() or member.islnk():
                    continue
                if ".." in Path(member.name).parts or member.name.startswith("/"):
                    sys.exit(f"error: unsafe member {member.name} in {package['filename']}")
                tar.extract(member, sysroot, filter="data")
        print(f"  {package['name']} {package['version']}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--sysroot", type=Path, required=True)
    parser.add_argument("--cache", type=Path, default=Path(tempfile.gettempdir()) / "entropy-msys2-cache")
    parser.add_argument("--lock", type=Path, help="write the resolved package set here")
    parser.add_argument("--from-lock", type=Path, help="install exactly the locked set")
    parser.add_argument("packages", nargs="*")
    args = parser.parse_args()

    if args.from_lock:
        packages = json.loads(args.from_lock.read_text())["packages"]
    else:
        if not args.packages:
            parser.error("give packages or --from-lock")
        print("Reading UCRT64 repository database...")
        database = parse_database(zstd_decompress(fetch(REPO + "ucrt64.db")))
        packages = resolve(database, args.packages)
        for package in packages:
            package.pop("depends", None)
        if args.lock:
            args.lock.parent.mkdir(parents=True, exist_ok=True)
            args.lock.write_text(
                json.dumps({"repository": REPO, "roots": args.packages, "packages": packages}, indent=2) + "\n"
            )
    print(f"Installing {len(packages)} packages into {args.sysroot}")
    install(packages, args.sysroot, args.cache)
    shutil.rmtree(args.sysroot / "ucrt64" / "share" / "doc", ignore_errors=True)


if __name__ == "__main__":
    main()
