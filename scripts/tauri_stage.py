"""Checks shared by the Tauri packaging scripts for a staged private-engine tree.

Both `package-tauri-deb.py` (Linux) and `build-tauri-windows.py` consume the tree that
`stage-engines.py` / `stage-windows-engines.py` produce: `engines/`, `lib/` and `share/` beside
`share/entropy/engine-manifest.json`. Before anything is packaged the tree is re-verified with
the same rules `EngineBundle::open` applies at runtime (crates/entropy-engine/src/bundle.rs): no
symlinks or special files, every manifest entry present with its SHA-256, no unlisted file in a
loader/resource search tree and every required engine declared. A package that would fail
verification at first launch is therefore refused at build time.

The tree and the manifest are untrusted input to this verifier, so every walk and read is
bounded (`Limits`): entries, files, depth, per-file and total bytes are checked while the tree is
enumerated, before any file is hashed or copied, and the manifest is read through a bounded
handle. Malformed manifest structures raise StageError, never AttributeError/KeyError.
"""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import stat
import shutil
import tempfile
from dataclasses import dataclass
from typing import Dict, List, Set

MANIFEST_REL = "share/entropy/engine-manifest.json"
MAX_MANIFEST_BYTES = 8 * 1024 * 1024  # same bound as stage-engines.py and EngineBundle::open
STAGE_TREES = ("engines", "lib", "share")
# crates/entropy-engine/src/bundle.rs REQUIRED_ENGINES (QPDF and PDFium are optional there).
REQUIRED_ENGINES = ("ffmpeg", "ffprobe", "ghostscript", "jpegtran", "libreoffice", "heif-dec", "heif-enc", "bsdtar")
# Directories EngineBundle::open requires to contain only manifest-listed files.
INVENTORY_TREES = (
    "lib/engine-libraries",
    "lib/heif/plugins",
    "share/ghostscript",
    "engines/libreoffice",
    "share/entropy/fonts",
)
LICENSE_FILES = ("LICENSE", "NOTICE.md", "COPYING-ENGINES.md")
SHA256 = re.compile(r"[0-9a-f]{64}")


@dataclass(frozen=True)
class Limits:
    """Conservative bounds well above the real pinned stages (about 1.1 GiB: LibreOffice, FFmpeg,
    Ghostscript, PDFium and the Ubuntu/MSYS2 libraries; at most a few tens of thousands of files)."""

    max_entries: int = 250_000  # files plus directories
    max_files: int = 200_000
    max_depth: int = 32  # path components below the stage root
    max_file_bytes: int = 512 * 1024 * 1024  # EngineBundle's MAX_NATIVE_FILE_BYTES
    max_total_bytes: int = 8 * 1024 * 1024 * 1024
    max_manifest_bytes: int = MAX_MANIFEST_BYTES


DEFAULT_LIMITS = Limits()


class StageError(Exception):
    pass


def sha256_file(path: Path, max_bytes: int | None = None) -> str:
    """Streaming SHA-256; with max_bytes, a file that grows past it fails instead of hashing on."""
    digest = hashlib.sha256()
    total = 0
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            total += len(chunk)
            if max_bytes is not None and total > max_bytes:
                raise StageError(f"{path} exceeds {max_bytes} bytes")
            digest.update(chunk)
    return digest.hexdigest()


def scan_stage(root: Path, limits: Limits = DEFAULT_LIMITS) -> Dict[str, int]:
    """Relative POSIX path -> size of every regular file below root.

    Enumerates iteratively with os.scandir and enforces all limits as entries are seen, so an
    oversized or hostile tree is rejected without building an unbounded list, hashing or copying.
    Symlinks, junctions-as-links and special files fail."""
    files: Dict[str, int] = {}
    entries = 0
    total = 0
    pending: List[tuple[Path, int]] = [(root, 0)]
    while pending:
        directory, depth = pending.pop()
        with os.scandir(directory) as iterator:
            for entry in iterator:
                entries += 1
                if entries > limits.max_entries:
                    raise StageError(f"engine stage has more than {limits.max_entries} entries")
                path = Path(entry.path)
                info = entry.stat(follow_symlinks=False)
                mode = info.st_mode
                if stat.S_ISLNK(mode) or getattr(entry, "is_junction", lambda: False)():
                    raise StageError(f"symlink not allowed in the engine stage: {path}")
                if stat.S_ISDIR(mode):
                    if depth + 1 >= limits.max_depth:
                        raise StageError(f"engine stage is nested deeper than {limits.max_depth} levels: {path}")
                    pending.append((path, depth + 1))
                elif stat.S_ISREG(mode):
                    if depth + 1 > limits.max_depth:
                        raise StageError(f"engine stage is nested deeper than {limits.max_depth} levels: {path}")
                    if len(files) >= limits.max_files:
                        raise StageError(f"engine stage has more than {limits.max_files} files")
                    if info.st_size > limits.max_file_bytes:
                        raise StageError(f"{path} is {info.st_size} bytes; the per-file limit is {limits.max_file_bytes}")
                    total += info.st_size
                    if total > limits.max_total_bytes:
                        raise StageError(f"engine stage exceeds {limits.max_total_bytes} total bytes")
                    files[path.relative_to(root).as_posix()] = info.st_size
                else:
                    raise StageError(f"special file not allowed in the engine stage: {path}")
    return files


def stage_files(root: Path, limits: Limits = DEFAULT_LIMITS) -> List[Path]:
    """Every regular file below root as a sorted relative path (bounded by `limits`)."""
    return [Path(relative) for relative in sorted(scan_stage(root, limits))]


def _safe_relative(value: object, what: str) -> str:
    if not isinstance(value, str) or not value or Path(value).is_absolute() or ".." in Path(value).parts or "\\" in value:
        raise StageError(f"unsafe {what} path in the engine manifest: {value!r}")
    return value


def _sha(entry: dict, what: str) -> str:
    digest = entry.get("sha256")
    if not isinstance(digest, str) or not SHA256.fullmatch(digest):
        raise StageError(f"{what} has no valid lowercase SHA-256 in the engine manifest")
    return digest


def load_manifest(stage: Path, limits: Limits = DEFAULT_LIMITS) -> dict:
    path = stage / MANIFEST_REL
    try:
        if stat.S_ISLNK(os.lstat(path).st_mode):
            raise StageError(f"{MANIFEST_REL} must not be a symlink")
        with open(path, "rb") as handle:
            raw = handle.read(limits.max_manifest_bytes + 1)
    except OSError as error:
        raise StageError(f"engine stage lacks a readable {MANIFEST_REL}: {error}") from error
    if len(raw) > limits.max_manifest_bytes:
        raise StageError(f"engine manifest exceeds {limits.max_manifest_bytes} bytes")
    try:
        manifest = json.loads(raw.decode("utf-8"))
    except (UnicodeError, ValueError, RecursionError) as error:
        raise StageError(f"engine manifest is unreadable: {error}") from error
    if not isinstance(manifest, dict) or manifest.get("schema_version") != 1:
        raise StageError("engine manifest must be a JSON object with schema_version 1")
    for key in ("engines", "libraries", "resources"):
        section = manifest.get(key, {})
        if not isinstance(section, dict):
            raise StageError(f"engine manifest {key} must be an object")
        for name, entry in section.items():
            if not isinstance(entry, dict):
                raise StageError(f"engine manifest {key} entry {name!r} must be an object")
    return manifest


def manifest_entries(manifest: dict) -> Dict[str, str]:
    """relative path -> SHA-256 for every engine, library and resource."""
    entries: Dict[str, str] = {}
    for name, entry in manifest.get("engines", {}).items():
        entries[_safe_relative(entry.get("path"), f"engine {name}")] = _sha(entry, f"engine {name}")
    for key in ("libraries", "resources"):
        for relative, entry in manifest.get(key, {}).items():
            entries[_safe_relative(relative, key)] = _sha(entry, f"{key} entry {relative}")
    return entries


def executable_paths(manifest: dict) -> Set[str]:
    """Engines the manifest declares executable (everything else is data or a shared object)."""
    return {
        _safe_relative(entry.get("path"), f"engine {name}")
        for name, entry in manifest.get("engines", {}).items()
        if entry.get("executable") is True
    }


def verify_stage(stage: Path, limits: Limits = DEFAULT_LIMITS) -> dict:
    """Verify a staged engine tree; returns {'files', 'entries', 'manifest'} or raises StageError."""
    stage = Path(stage)
    if stage.is_symlink() or not stage.is_dir():
        raise StageError(f"engine stage is not a real directory: {stage}")
    unexpected = sorted(entry.name for entry in stage.iterdir() if entry.name not in STAGE_TREES)
    if unexpected:
        raise StageError(f"engine stage may only contain {', '.join(STAGE_TREES)}; found {', '.join(unexpected)}")
    sizes = scan_stage(stage, limits)  # bounds the whole tree before anything is read or hashed
    manifest = load_manifest(stage, limits)
    missing_engines = [name for name in REQUIRED_ENGINES if name not in manifest.get("engines", {})]
    if missing_engines:
        raise StageError(f"engine manifest does not declare required engines: {', '.join(missing_engines)}")

    entries = manifest_entries(manifest)
    if len(entries) > len(sizes):
        raise StageError("engine manifest lists more files than the stage contains")
    for relative, expected in sorted(entries.items()):
        if relative not in sizes:
            raise StageError(f"manifest file is missing from the stage: {relative}")
        if sha256_file(stage / relative, limits.max_file_bytes) != expected:
            raise StageError(f"manifest hash mismatch: {relative}")
    for tree in INVENTORY_TREES:
        for relative in sorted(sizes):
            if relative.startswith(tree + "/") and relative not in entries:
                raise StageError(f"unlisted file in verified tree {tree}: {relative}")
    return {"files": len(sizes), "entries": len(entries), "manifest": manifest}


class PartialPublicationError(StageError):
    """The first of a pair of outputs was published but the second could not be."""


def stage_for_publication(destination: Path, fill) -> Path:
    """Write `fill(handle)` to a private, randomly named file created exclusively beside
    `destination` (same filesystem) and return its path. The caller owns that file and must
    remove it with `discard_staged`; it is the only kind of file this module ever deletes."""
    destination = Path(destination)
    destination.parent.mkdir(parents=True, exist_ok=True)
    descriptor, name = tempfile.mkstemp(prefix=f".{destination.name}.", suffix=".tmp", dir=destination.parent)
    temporary = Path(name)
    try:
        with os.fdopen(descriptor, "wb") as handle:
            fill(handle)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temporary, 0o644)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise
    return temporary


def discard_staged(temporary: Path) -> None:
    Path(temporary).unlink(missing_ok=True)


def publish_staged(temporary: Path, destination: Path) -> None:
    """Make a staged file visible at `destination` with `os.link`, which fails if the destination
    exists in any form (file, symlink, dangling symlink, or one that appeared after an earlier
    check). There is no copy or rename fallback: a filesystem without hard links gets a clear
    error and nothing is overwritten. Never deletes a published or competing file."""
    try:
        os.link(temporary, destination)
    except FileExistsError:
        raise StageError(f"{destination} already exists or appeared during the build; refusing to replace it") from None
    except OSError as error:
        raise StageError(
            f"cannot publish {destination} without replacing it: this filesystem does not support "
            f"atomic no-replace publication (hard links): {error}"
        ) from error


def _publish_no_replace(destination: Path, fill) -> None:
    destination = Path(destination)
    temporary = stage_for_publication(destination, fill)
    try:
        publish_staged(temporary, destination)
    finally:
        discard_staged(temporary)


def copy_filler(source: Path):
    """A `fill` callback that copies the regular file `source` (never a symlink)."""
    source = Path(source)
    if source.is_symlink() or not source.is_file():
        raise StageError(f"cannot publish {source}: not a regular file")

    def fill(handle) -> None:
        with open(source, "rb") as reader:
            shutil.copyfileobj(reader, handle, 1 << 20)

    return fill


def publish_file_no_replace(source: Path, destination: Path) -> None:
    """Copy the regular file `source` to a new `destination`; the source is left untouched."""
    _publish_no_replace(destination, copy_filler(source))


def publish_bytes_no_replace(data: bytes, destination: Path) -> None:
    _publish_no_replace(destination, lambda handle: handle.write(data))
