#!/usr/bin/env python3
"""Mirror pinned third-party archives into the `engine-mirror` GitHub release.

Upstream autobuild hosts delete old artifacts, which breaks reproducible release builds. This script
walks the lock files, and for every pinned archive whose filename is not yet a release asset it
downloads the upstream URL, verifies the lock's SHA-256, and uploads the byte-identical file.
Ubuntu snapshot, rustup and MSYS2 locks are skipped: those hosts keep their artifacts permanently.

Requires the `gh` CLI, authenticated (locally, or GH_TOKEN with contents:write in Actions).
`--dry-run` only lists what would be mirrored and never creates or changes anything.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
TAG = "engine-mirror"
TITLE = "Engine source mirror (do not delete)"
NOTES = (
    "Byte-identical copies of the pinned third-party archives listed in packaging/engines/*.lock.json "
    "and packaging/windows/*.lock.json, kept because upstream hosts delete old builds. Every file was "
    "verified against the SHA-256 in its lock file before upload, and builds re-verify it on use. "
    "Maintained by .github/workflows/mirror-engines.yml. Do not delete this release or its assets."
)
LOCK_GLOBS = (
    "packaging/engines/*.lock.json",
    "packaging/windows/engines.lock.json",
    "packaging/windows/llvm-mingw.lock.json",
    "packaging/windows/innosetup.lock.json",
)
SKIPPED_LOCKS = {"ubuntu-debs.lock.json", "linux-toolchain.lock.json"}
MAX_BYTES = 2 * 1024**3 - 1


def _candidates(lock: dict) -> list[dict]:
    artifacts = lock.get("artifacts")
    if isinstance(artifacts, dict):
        return [v for v in artifacts.values() if isinstance(v, dict)]
    return [lock]


def entries(root: Path = ROOT) -> list[dict]:
    """Unique {filename, url, sha256, lock} records for every mirrorable lock entry."""
    found: dict[str, dict] = {}
    for pattern in LOCK_GLOBS:
        for path in sorted(root.glob(pattern)):
            if path.name in SKIPPED_LOCKS:
                continue
            for item in _candidates(json.loads(path.read_text(encoding="utf-8"))):
                url, sha = item.get("url"), item.get("sha256")
                if not url or not sha:
                    continue
                filename = item.get("filename") or item.get("name")
                if not filename or filename != Path(filename).name or filename in (".", ".."):
                    raise SystemExit(f"{path}: unsafe or missing filename for {url}")
                if urllib.parse.urlparse(url).scheme != "https":
                    raise SystemExit(f"{path}: {url} is not https")
                sha = sha.lower()
                if len(sha) != 64 or any(c not in "0123456789abcdef" for c in sha):
                    raise SystemExit(f"{path}: invalid sha256 for {filename}")
                previous = found.get(filename)
                if previous and previous["sha256"] != sha:
                    raise SystemExit(f"{filename}: conflicting sha256 between {previous['lock']} and {path.name}")
                found.setdefault(filename, {"filename": filename, "url": url, "sha256": sha, "lock": path.name})
    return list(found.values())


def gh(*args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(["gh", *args], check=check, capture_output=True, text=True)


def release_assets(repo: list[str]) -> set[str] | None:
    """Asset names of the mirror release, or None when the release does not exist."""
    result = gh("release", "view", TAG, *repo, "--json", "assets", check=False)
    if result.returncode != 0:
        if "not found" in result.stderr.lower():
            return None
        raise SystemExit(f"gh release view failed: {result.stderr.strip()}")
    return {a["name"] for a in json.loads(result.stdout)["assets"]}


def download_verified(entry: dict, target: Path) -> None:
    request = urllib.request.Request(entry["url"], headers={"User-Agent": "entropy-mirror/1"})
    digest = hashlib.sha256()
    total = 0
    with urllib.request.urlopen(request, timeout=300) as response, target.open("xb") as out:
        while chunk := response.read(1024 * 1024):
            total += len(chunk)
            if total > MAX_BYTES:
                raise SystemExit(f"{entry['filename']}: exceeds the 2 GiB release asset limit")
            digest.update(chunk)
            out.write(chunk)
    if digest.hexdigest() != entry["sha256"]:
        raise SystemExit(f"{entry['filename']}: checksum mismatch: expected {entry['sha256']}, got {digest.hexdigest()}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--dry-run", action="store_true", help="list what would be mirrored; change nothing")
    parser.add_argument("--repo", help="OWNER/REPO (default: gh's current repository)")
    args = parser.parse_args()
    repo = ["--repo", args.repo] if args.repo else []

    wanted = entries()
    existing = release_assets(repo)
    if existing is None:
        print(f"release {TAG} does not exist" + (" (would create it)" if args.dry_run else ""))
        existing = set()
    missing = [e for e in wanted if e["filename"] not in existing]
    for e in wanted:
        state = "missing" if e in missing else "present"
        print(f"{state:8} {e['filename']}  sha256={e['sha256'][:12]}  ({e['lock']})")
    if args.dry_run:
        print(f"dry run: would mirror {len(missing)} of {len(wanted)} archive(s)")
        return 0

    if release_assets(repo) is None:
        gh("release", "create", TAG, *repo, "--prerelease", "--title", TITLE, "--notes", NOTES)
    for e in missing:
        with tempfile.TemporaryDirectory(prefix="entropy-mirror-") as tmp:
            target = Path(tmp) / e["filename"]
            print(f"mirroring {e['filename']} from {e['url']}", flush=True)
            download_verified(e, target)
            gh("release", "upload", TAG, str(target), *repo)
    print(f"mirrored {len(missing)} archive(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
