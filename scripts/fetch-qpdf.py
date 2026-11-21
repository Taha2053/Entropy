#!/usr/bin/env python3
"""Fetch, verify, unpack, and optionally build pinned qpdf sources.

Security invariants:
- URL host must match the verified HTTPS allowlist (github.com / objects.githubusercontent.com).
- SHA-256 integrity check is mandatory before archive extraction.
- Archive extraction strictly rejects path traversal (..), absolute paths, symlinks, and hardlinks.
- Builds run strictly with explicit destination prefixes; never sudo or systemwide install.
- Builds use deterministic flags and respect SOURCE_DATE_EPOCH.
- Retains upstream license notices (LICENSE.txt) and outputs build metadata.
- CLI execution paths are always explicit; PATH lookups at application runtime are never used.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
import engine_mirror  # noqa: E402

MAX_ARCHIVE_BYTES = 64 * 1024 * 1024  # 64 MiB
MAX_MEMBER_BYTES = 128 * 1024 * 1024  # 128 MiB
MAX_EXTRACTED_BYTES = 1024 * 1024 * 1024  # 1 GiB
ALLOWED_HOSTS = {
    "github.com",
    "objects.githubusercontent.com",
    "github-production-release-asset-2e65be.s3.amazonaws.com",
}


def verify_url(url: str, allowed_hosts: set[str] = ALLOWED_HOSTS) -> None:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme.lower() != "https":
        raise ValueError(f"insecure URL scheme (HTTPS required): {url}")
    host = (parsed.hostname or "").lower()
    if not host or host not in allowed_hosts:
        raise ValueError(f"disallowed download host '{host}' for URL: {url}")


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest().lower()


def safe_member(member: tarfile.TarInfo, max_member_bytes: int = MAX_MEMBER_BYTES) -> bool:
    path = PurePosixPath(member.name)
    if path.is_absolute() or ".." in path.parts:
        return False
    if member.issym() or member.islnk():
        return False
    if not (member.isfile() or member.isdir()):
        return False
    if member.isfile() and member.size > max_member_bytes:
        return False
    return True


def validate_destination(path: Path, description: str) -> Path:
    """Require a new absolute, non-system destination; never delete existing data."""
    if not path.is_absolute():
        raise ValueError(f"{description} must be an absolute path: {path}")
    resolved = path.resolve(strict=False)
    forbidden = {
        Path("/"),
        Path("/bin"),
        Path("/etc"),
        Path("/lib"),
        Path("/lib64"),
        Path("/opt"),
        Path("/sbin"),
        Path("/usr"),
        Path("/usr/local"),
        Path("/var"),
    }
    if resolved in forbidden:
        raise ValueError(f"{description} cannot be a system directory: {resolved}")
    if path.is_symlink():
        raise ValueError(f"{description} cannot be a symlink: {path}")
    if path.exists():
        raise FileExistsError(f"{description} already exists; refusing to overwrite: {path}")
    return resolved



def extract_archive_safely(archive_path: Path, target_dir: Path) -> None:
    target_dir.mkdir(parents=True, exist_ok=True)
    resolved_target = target_dir.resolve()

    with tarfile.open(archive_path, mode="r:*") as tar:
        members = tar.getmembers()
        total_size = sum(member.size for member in members if member.isfile())
        if total_size > MAX_EXTRACTED_BYTES:
            raise RuntimeError(
                f"archive expands to {total_size} bytes, exceeding {MAX_EXTRACTED_BYTES}"
            )
        for member in members:
            if not safe_member(member):
                raise RuntimeError(f"unsafe archive member detected: {member.name!r}")
            dest = (resolved_target / member.name).resolve()
            if not (dest == resolved_target or resolved_target in dest.parents):
                raise RuntimeError(f"path traversal detected for member: {member.name!r}")
            if member.isdir():
                dest.mkdir(parents=True, exist_ok=True)
            elif member.isfile():
                dest.parent.mkdir(parents=True, exist_ok=True)
                extracted = tar.extractfile(member)
                if extracted is None:
                    raise RuntimeError(f"cannot read archive member: {member.name}")
                with dest.open("wb") as out:
                    shutil.copyfileobj(extracted, out, length=1024 * 1024)
                mode = member.mode & 0o777
                # Strip group/world write permissions
                mode &= ~0o022
                os.chmod(dest, mode)


def download(url: str, destination: Path, max_bytes: int = MAX_ARCHIVE_BYTES) -> None:
    verify_url(url)
    req = urllib.request.Request(url, headers={"User-Agent": "entropy-engine-fetch/1.0"})
    with urllib.request.urlopen(req, timeout=120) as resp, destination.open("xb") as out:
        length = resp.headers.get("Content-Length")
        if length is not None and int(length) > max_bytes:
            raise RuntimeError(f"archive Content-Length {length} exceeds maximum {max_bytes}")
        copied = 0
        while chunk := resp.read(1024 * 1024):
            copied += len(chunk)
            if copied > max_bytes:
                raise RuntimeError(f"download exceeded maximum allowed bytes ({max_bytes})")
            out.write(chunk)


def build_qpdf(
    source_dir: Path,
    prefix_dir: Path,
    jobs: int,
    source_date_epoch: str,
) -> dict[str, str]:
    build_dir = source_dir / "build"
    build_dir.mkdir(parents=True, exist_ok=True)

    cmake_bin = shutil.which("cmake")
    if not cmake_bin:
        raise RuntimeError("cmake executable not found on host build system")

    cmake_configure_cmd = [
        cmake_bin,
        "-B",
        str(build_dir),
        "-S",
        str(source_dir),
        "-DCMAKE_BUILD_TYPE=Release",
        f"-DCMAKE_INSTALL_PREFIX={prefix_dir}",
        "-DBUILD_SHARED_LIBS=OFF",
        "-DREQUIRE_CRYPTO_GNUTLS=OFF",
        "-DREQUIRE_CRYPTO_OPENSSL=OFF",
        "-DUSE_IMPLICIT_CRYPTO=OFF",
        "-DREQUIRE_CRYPTO_NATIVE=ON",
        "-DINSTALL_MAN=OFF",
        "-DINSTALL_DOC=OFF",
    ]

    env = os.environ.copy()
    env["SOURCE_DATE_EPOCH"] = str(source_date_epoch)

    subprocess.run(cmake_configure_cmd, check=True, cwd=source_dir, env=env)

    cmake_build_cmd = [
        cmake_bin,
        "--build",
        str(build_dir),
        "-j",
        str(jobs),
    ]
    subprocess.run(cmake_build_cmd, check=True, cwd=source_dir, env=env)

    cmake_install_cmd = [
        cmake_bin,
        "--install",
        str(build_dir),
        "--prefix",
        str(prefix_dir),
    ]
    subprocess.run(cmake_install_cmd, check=True, cwd=source_dir, env=env)

    return {
        "configure_command": " ".join(cmake_configure_cmd),
        "build_command": " ".join(cmake_build_cmd),
        "install_command": " ".join(cmake_install_cmd),
        "source_date_epoch": source_date_epoch,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--lock",
        type=Path,
        default=Path("packaging/engines/qpdf.lock.json"),
        help="Path to pinned qpdf lock JSON",
    )
    parser.add_argument(
        "--source-dir",
        type=Path,
        help="Target directory to extract verified source archive",
    )
    parser.add_argument(
        "--build-prefix",
        type=Path,
        help="Explicit installation prefix directory to build into (never systemwide)",
    )
    parser.add_argument(
        "--archive",
        type=Path,
        help="Path to an existing archive file (skip download, verify and extract/build)",
    )
    parser.add_argument(
        "--jobs",
        type=int,
        default=os.cpu_count() or 4,
        help="Parallel compilation jobs",
    )
    parser.add_argument(
        "--source-date-epoch",
        type=str,
        default=os.environ.get("SOURCE_DATE_EPOCH", "1700000000"),
        help="Deterministic timestamp for build artifacts",
    )
    args = parser.parse_args()

    if not args.source_dir and not args.build_prefix:
        raise ValueError("At least one of --source-dir or --build-prefix must be specified.")
    source_destination = (
        validate_destination(args.source_dir, "source destination")
        if args.source_dir
        else None
    )
    build_destination = (
        validate_destination(args.build_prefix, "build prefix")
        if args.build_prefix
        else None
    )


    lock = json.loads(args.lock.read_text(encoding="utf-8"))
    expected_sha256 = str(lock["sha256"]).lower().strip()
    if len(expected_sha256) != 64 or any(c not in "0123456789abcdef" for c in expected_sha256):
        raise ValueError(f"invalid SHA-256 hash in lock file: {expected_sha256!r}")

    with tempfile.TemporaryDirectory(prefix="entropy-qpdf-fetch-") as tmp:
        tmp_path = Path(tmp)
        if args.archive:
            archive_path = args.archive.resolve()
            if not archive_path.is_file():
                raise FileNotFoundError(f"specified archive file not found: {archive_path}")
        else:
            verify_url(lock["url"])
            archive_path = tmp_path / lock["name"]
            if not engine_mirror.fetch(lock["name"], expected_sha256, archive_path):
                download(lock["url"], archive_path)

        actual_sha256 = file_sha256(archive_path)
        if actual_sha256 != expected_sha256:
            raise RuntimeError(
                f"qpdf checksum mismatch: expected {expected_sha256}, got {actual_sha256}"
            )

        extracted_src = tmp_path / "src"
        extract_archive_safely(archive_path, extracted_src)

        # Locate root of extracted project (e.g. qpdf-12.4.0)
        children = [c for c in extracted_src.iterdir() if c.is_dir()]
        root_dir = children[0] if len(children) == 1 else extracted_src

        license_file = root_dir / "LICENSE.txt"
        if not license_file.is_file():
            # Try searching top-level for any license file
            candidates = list(root_dir.glob("LICENSE*")) + list(root_dir.glob("COPYING*"))
            if candidates:
                license_file = candidates[0]
            else:
                raise RuntimeError("qpdf archive missing LICENSE.txt")

        if source_destination:
            shutil.copytree(root_dir, source_destination)
            print(f"Extracted qpdf source to {source_destination}")

        if build_destination:
            prefix = build_destination
            prefix.mkdir(parents=True, exist_ok=False)
            meta = build_qpdf(
                source_dir=root_dir,
                prefix_dir=prefix,
                jobs=args.jobs,
                source_date_epoch=args.source_date_epoch,
            )

            # Ensure license is retained in prefix share/licenses/qpdf/LICENSE.txt
            lic_dest_dir = prefix / "share" / "licenses" / "qpdf"
            lic_dest_dir.mkdir(parents=True, exist_ok=True)
            shutil.copy2(license_file, lic_dest_dir / "LICENSE.txt")

            # Capture exact build metadata
            metadata_file = prefix / "share" / "entropy" / "qpdf-build-metadata.json"
            metadata_file.parent.mkdir(parents=True, exist_ok=True)
            meta["version"] = lock["version"]
            meta["source_url"] = lock["url"]
            meta["source_sha256"] = expected_sha256
            meta["license"] = lock["license"]
            metadata_file.write_text(json.dumps(meta, indent=2), encoding="utf-8")
            print(f"Successfully built qpdf into {prefix}")

    return 0


if __name__ == "__main__":
    sys.exit(main())
