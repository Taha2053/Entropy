#!/usr/bin/env python3
"""Pin, download, verify and install the Ubuntu packages the Linux release build uses.

Everything apt installs for the release build (compiler toolchain, GTK runtime, LibreOffice,
libheif, libarchive, jpegtran and their libraries) comes from one dated snapshot of the Ubuntu
24.04 archive. packaging/engines/ubuntu-debs.lock.json records, for the pinned base image,

  base      name -> version of every package the image already contains (the image is pinned by digest)
  packages  name -> version, SHA-256 and pool path of every .deb the build installs or upgrades

The build refuses to continue if a download hash or an installed version differs from the lock.
Run inside the pinned base container as root.

Subcommands (all take --lock):
  paths           print the archive path of every package in `packages`, for `apt-get install`
  download        fetch every locked .deb into --archives (parallel; the snapshot answers slowly
                  per request), verifying SHA-256; apt then installs from that cache
  verify-installed check dpkg reports every locked package at its locked version
  refresh         maintainer tool: resolve the lock's roots against the snapshot (apt simulation,
                  nothing is installed) and rewrite `base` and `packages`. With --live the roots
                  resolve against the current, signed Ubuntu archive instead, and --out receives a
                  lock for this build only (snapshot "live"); its SHA-256 values come from the
                  archive's signed indices, so download and verify-installed work unchanged.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import shutil
from pathlib import Path
import re
import subprocess
import sys
import time
import urllib.request

KEYRING = "/usr/share/keyrings/ubuntu-archive-keyring.gpg"
SOURCES_FILE = Path("/etc/apt/sources.list.d/ubuntu.sources")
APT_CONF_FILE = Path("/etc/apt/apt.conf.d/99entropy-snapshot")
SNAPSHOT_RE = re.compile(r"\d{8}T\d{6}Z")
LIVE = "live"
LIVE_MIRROR = "https://archive.ubuntu.com/ubuntu"
SHA256_RE = re.compile(r"[0-9a-f]{64}")
APT_ENV = {**os.environ, "DEBIAN_FRONTEND": "noninteractive", "LC_ALL": "C"}


class LockError(Exception):
    pass


def load_lock(path: Path) -> dict:
    lock = json.loads(path.read_text(encoding="utf-8"))
    if lock.get("snapshot") != LIVE and not SNAPSHOT_RE.fullmatch(lock.get("snapshot", "")):
        raise LockError("lock has no valid snapshot timestamp")
    packages = lock.get("packages")
    if not isinstance(packages, dict):
        raise LockError("lock has no packages object")
    for name, entry in packages.items():
        if (not entry.get("version") or not SHA256_RE.fullmatch(entry.get("sha256", ""))
                or not str(entry.get("filename", "")).startswith("pool/")):
            raise LockError(f"lock entry for {name} lacks a version, SHA-256 or pool path")
    if not isinstance(lock.get("base"), dict):
        raise LockError("lock has no base package object")
    return lock


def run(command: list[str], **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run(command, check=True, env=APT_ENV, text=True, **kwargs)


def pool_base(lock: dict) -> str:
    """Archive root the lock's pool paths are relative to."""
    if lock["snapshot"] == LIVE:
        return f"{lock['mirror'].rstrip('/')}/"
    return f"{lock['mirror'].rstrip('/')}/{lock['snapshot']}/"


def configure_apt(lock: dict) -> None:
    base = pool_base(lock)
    SOURCES_FILE.write_text(
        "Types: deb\n"
        f"URIs: {base}\n"
        f"Suites: {' '.join(lock['suites'])}\n"
        f"Components: {' '.join(lock['components'])}\n"
        f"Signed-By: {KEYRING}\n",
        encoding="utf-8",
    )
    Path("/etc/apt/sources.list").unlink(missing_ok=True)
    # Snapshot Release files are signed at publication time, so their Valid-Until has long passed;
    # the live archive's are current and keep the freshness check.
    stale_ok = 'Acquire::Check-Valid-Until "false";\n' if lock["snapshot"] != LIVE else ""
    APT_CONF_FILE.write_text(
        stale_ok
        + 'Acquire::Retries "5";\n'
        'APT::Install-Recommends "false";\n'
        'APT::Install-Suggests "false";\n',
        encoding="utf-8",
    )


def archive_name(name: str, entry: dict) -> str:
    """File name apt uses in its archive cache."""
    arch = entry["filename"].rsplit("_", 1)[1].removesuffix(".deb")
    return f"{name}_{entry['version'].replace(':', '%3a')}_{arch}.deb"


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


ATTEMPTS = 15
RETRY_DELAY = 2.0
# Mirrors tried after the snapshot service when it fails. They serve the same pool paths; the
# locked SHA-256 decides acceptance, so a mirror can only supply the exact locked bytes.
FALLBACK_MIRRORS = ("https://archive.ubuntu.com/ubuntu/", "https://security.ubuntu.com/ubuntu/")


def fetch(urls: list[str], target: Path, expected: str) -> None:
    """Download to target, rotating through urls and retrying failed or truncated transfers.

    http.client does not report a connection that closes early on a sized read, so the SHA-256 is
    the integrity check; a file that never matches is refused after the last attempt.
    """
    last: Exception | None = None
    for attempt in range(ATTEMPTS):
        url = urls[attempt % len(urls)]
        partial = target.with_name(target.name + f".part{os.getpid()}")
        try:
            request = urllib.request.Request(url, headers={"User-Agent": "entropy-ci/1"})
            with urllib.request.urlopen(request, timeout=120) as response, partial.open("wb") as out:
                while chunk := response.read(1 << 20):
                    out.write(chunk)
            actual = file_sha256(partial)
            if actual != expected:
                raise LockError(f"SHA-256 {actual} != locked {expected}")
            os.replace(partial, target)
            return
        except Exception as error:
            last = error
            partial.unlink(missing_ok=True)
            if attempt % len(urls) == len(urls) - 1:
                time.sleep(min(RETRY_DELAY * 2 ** (attempt // len(urls)), 60))
    raise LockError(f"{urls[0]}: {last}")


def from_release_mirror(filename: str, target: Path, expected: str) -> bool:
    """Copy a verified .deb from $ENTROPY_ENGINE_MIRROR (the `engine-mirror` release download).

    Ubuntu's snapshot service is intermittently unavailable and the main archive drops superseded
    versions, so the release mirror is the durable source. Only a regular, non-symlink file whose
    SHA-256 equals the lock is used.
    """
    root = os.environ.get("ENTROPY_ENGINE_MIRROR")
    if not root:
        return False
    candidate = Path(root) / Path(filename).name
    if candidate.is_symlink() or not candidate.is_file() or file_sha256(candidate) != expected:
        return False
    partial = target.with_name(target.name + f".part{os.getpid()}")
    shutil.copyfile(candidate, partial)
    if file_sha256(partial) != expected:
        partial.unlink()
        return False
    os.replace(partial, target)
    return True


def download(lock: dict, archives: Path, workers: int) -> None:
    archives.mkdir(parents=True, exist_ok=True)
    base = pool_base(lock)
    jobs = []
    mirrored = 0
    for name, entry in sorted(lock["packages"].items()):
        target = archives / archive_name(name, entry)
        if target.is_file() and file_sha256(target) == entry["sha256"]:
            continue
        target.unlink(missing_ok=True)
        filename = entry["filename"]
        if from_release_mirror(filename, target, entry["sha256"]):
            mirrored += 1
            continue
        urls = [base + filename] + [mirror + filename for mirror in FALLBACK_MIRRORS]
        jobs.append((urls, target, entry["sha256"]))
    with ThreadPoolExecutor(max_workers=workers) as pool:
        for future in [pool.submit(fetch, *job) for job in jobs]:
            future.result()
    print(f"{len(lock['packages'])} locked packages in {archives} "
          f"({mirrored} from the release mirror, {len(jobs)} downloaded, "
          f"{len(lock['packages']) - len(jobs) - mirrored} cached), SHA-256 verified")


def installed_versions() -> dict[str, str]:
    output = run(["dpkg-query", "-W", "-f", "${Package} ${Version} ${db:Status-Abbrev}\n"],
                 capture_output=True).stdout
    versions = {}
    for line in output.splitlines():
        name, version, status = line.split(" ", 2)
        if status.strip().startswith("ii"):
            versions[name] = version
    return versions


def verify_installed(lock: dict) -> None:
    installed = installed_versions()
    wanted = {**lock["base"], **{name: entry["version"] for name, entry in lock["packages"].items()}}
    problems = [f"{name}: locked {version}, installed {installed.get(name)}"
                for name, version in sorted(wanted.items()) if installed.get(name) != version]
    if problems:
        raise LockError("installed packages do not match the lock:\n  " + "\n  ".join(problems))
    print(f"verified {len(wanted)} installed packages ({len(lock['base'])} from the base image) against the lock")


INST_RE = re.compile(r"^Inst (\S+) (?:\[\S+\] )?\((\S+) ", re.M)


def candidate_version(name: str) -> str:
    out = run(["apt-cache", "policy", name], capture_output=True).stdout
    match = re.search(r"^\s*Candidate: (\S+)", out, re.M)
    if not match or match.group(1) == "(none)":
        raise LockError(f"{name} has no candidate in the snapshot")
    return match.group(1)


def refresh(lock_path: Path, lock: dict, pristine_file: Path) -> None:
    roots = [package for group in lock["roots"].values() for package in group]
    run(["apt-get", "update", "-qq"])
    pristine = dict(line.split(" ", 1) for line in pristine_file.read_text(encoding="utf-8").splitlines())
    installed = installed_versions()
    plan = run(["apt-get", "install", "-s", "--no-install-recommends", "--allow-downgrades", *roots],
               capture_output=True).stdout
    changes = dict(INST_RE.findall(plan))
    if not changes:
        raise LockError("apt planned no installs; is the lock's snapshot configured?")
    # Packages the bootstrap step added or moved (ca-certificates, python3 ...) came from the live
    # archive; the build reinstalls them from the snapshot, so they are pinned like everything else.
    for name, version in installed.items():
        if pristine.get(name) != version and name not in changes:
            changes[name] = candidate_version(name)
    base = pristine
    shown = {}
    names = sorted(changes)
    for start in range(0, len(names), 100):
        out = run(["apt-cache", "show", *[f"{name}={changes[name]}" for name in names[start:start + 100]]],
                  capture_output=True).stdout
        for stanza in out.split("\n\n"):
            fields = dict(re.findall(r"^([A-Za-z0-9-]+): (.*)$", stanza, flags=re.M))
            if "Package" in fields and "SHA256" in fields:
                shown[(fields["Package"], fields["Version"])] = (fields["SHA256"], fields["Filename"])
    packages, missing = {}, []
    for name in names:
        found = shown.get((name, changes[name]))
        if found is None:
            missing.append(f"{name}={changes[name]}")
        else:
            packages[name] = {"version": changes[name], "sha256": found[0], "filename": found[1]}
    if missing:
        raise LockError("planned packages absent from the snapshot indices: " + ", ".join(missing))
    lock["base"] = {name: version for name, version in sorted(base.items()) if name not in packages}
    lock["packages"] = packages
    lock_path.write_text(json.dumps(lock, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {len(packages)} packages and {len(lock['base'])} base-image packages to {lock_path}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["paths", "download", "verify-installed", "refresh"])
    parser.add_argument("--lock", type=Path, required=True)
    parser.add_argument("--archives", type=Path, help="apt archive cache directory (download)")
    parser.add_argument("--workers", type=int, default=24, help="parallel downloads")
    parser.add_argument("--pristine", type=Path, help="'name version' lines of the image before bootstrap (refresh)")
    parser.add_argument("--live", action="store_true", help="refresh against the current Ubuntu archive, not the snapshot")
    parser.add_argument("--out", type=Path, help="where refresh writes the lock (default: --lock)")
    args = parser.parse_args()
    try:
        lock = json.loads(args.lock.read_text(encoding="utf-8")) if args.command == "refresh" else load_lock(args.lock)
        if args.command in ("paths", "download") and not args.archives:
            raise LockError("--archives is required")
        if args.command == "paths":
            for name, entry in sorted(lock["packages"].items()):
                print(args.archives.resolve() / archive_name(name, entry))
        elif args.command == "download":
            download(lock, args.archives, args.workers)
        elif args.command == "verify-installed":
            verify_installed(lock)
        else:
            if args.live:
                lock.update(mirror=LIVE_MIRROR, snapshot=LIVE)
            configure_apt(lock)
            if not args.pristine:
                raise LockError("--pristine is required")
            refresh(args.out or args.lock, lock, args.pristine)
    except (LockError, subprocess.CalledProcessError, OSError, ValueError) as error:
        print(f"ubuntu-debs: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
