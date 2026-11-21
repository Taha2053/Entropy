#!/usr/bin/env python3
"""Fetch pinned, checksum-verified Windows x64 engine artifacts for Entropy.

Build-time only (runs on the Linux build host). Reads packaging/windows/engines.lock.json:

* `artifacts`: upstream archives (FFmpeg, Ghostscript, QPDF, LibreOffice). Each is
  downloaded into the cache, its SHA-256 compared with the lock *before* extraction, and
  then extracted with Python (zip), 7z (NSIS installer) or 7z plus an MSI table reader
  (MSI: reconstructs the install tree from the File/Component/Directory tables) into
  `<cache>/extracted/<id>/`. A marker file records the archive hash so the stager can
  refuse a tree that does not belong to the lock.
* `msys2`: engines built from the MSYS2 UCRT64 sysroot (jpegtran, heif-dec, heif-enc,
  bsdtar). The lock pins every DLL (SHA-256, owning package, license). The sysroot is
  produced by scripts/fetch-msys2.py from packaging/windows/msys2.lock.json; this script
  verifies each pinned file against it. `--refresh-msys2` recomputes the DLL closure
  (PE import walk, Windows system DLLs excluded) and rewrites that section of the lock.

Usage:
    scripts/fetch-windows-engines.py --cache /tmp/entropy-win/cache --sysroot /tmp/entropy-win/sysroot
    scripts/fetch-windows-engines.py --refresh-msys2 --sysroot /tmp/entropy-win/sysroot \
        --msys2-cache /tmp/entropy-msys2-cache
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import engine_mirror  # noqa: E402
import winpe  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_LOCK = ROOT / "packaging" / "windows" / "engines.lock.json"
MSYS2_LOCK = ROOT / "packaging" / "windows" / "msys2.lock.json"
USER_AGENT = {"User-Agent": "entropy-build/1"}
MSYS2_PREFIX = "mingw-w64-ucrt-x86_64-"
# engine kind -> (exe in the sysroot, root package that provides it)
MSYS2_ENGINES = {
    "jpegtran": ("bin/jpegtran.exe", "libjpeg-turbo"),
    "heif-dec": ("bin/heif-dec.exe", "libheif"),
    "heif-enc": ("bin/heif-enc.exe", "libheif"),
    "bsdtar": ("bin/bsdtar.exe", "libarchive"),
}


class FetchError(Exception):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download(url: str, destination: Path, expected: str) -> None:
    """Download to `destination` unless a file with the expected hash is already cached."""
    if destination.is_file() and sha256_file(destination) == expected:
        print(f"  cached {destination.name}")
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    partial = destination.with_name(destination.name + ".part")
    partial.unlink(missing_ok=True)
    if engine_mirror.fetch(destination.name, expected, partial):
        os.replace(partial, destination)
        return
    partial = destination.with_name(destination.name + ".part")
    print(f"  downloading {url}")
    request = urllib.request.Request(url, headers=USER_AGENT)
    digest = hashlib.sha256()
    with urllib.request.urlopen(request, timeout=300) as response, open(partial, "wb") as out:
        for chunk in iter(lambda: response.read(1 << 20), b""):
            digest.update(chunk)
            out.write(chunk)
    if digest.hexdigest() != expected:
        partial.unlink()
        raise FetchError(f"checksum mismatch for {url}: expected {expected}, got {digest.hexdigest()}")
    os.replace(partial, destination)


def safe_extract_zip(archive: Path, target: Path) -> None:
    with zipfile.ZipFile(archive) as bundle:
        for info in bundle.infolist():
            parts = Path(info.filename).parts
            if info.filename.startswith("/") or ".." in parts or "\\" in info.filename:
                raise FetchError(f"unsafe zip member {info.filename!r} in {archive.name}")
            if (info.external_attr >> 16) & 0o170000 == 0o120000:
                raise FetchError(f"symlink member {info.filename!r} in {archive.name}")
        bundle.extractall(target)


def extract_7z(archive: Path, target: Path) -> None:
    if shutil.which("7z") is None:
        raise FetchError("7z is required to unpack NSIS/MSI installers")
    subprocess.run(["7z", "x", "-y", "-snl-", f"-o{target}", str(archive)], check=True, stdout=subprocess.DEVNULL)


# -- MSI table reader (7z unpacks the cabinet flat under File-table keys; the File,
# Component and Directory tables give each key's install path). Needs python3-olefile.
_MSI_ALPHABET = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz._"
_MSI_STRING = 0x800


def _msi_stream_name(name: str) -> str:
    out = ""
    for char in name:
        code = ord(char)
        if 0x3800 <= code < 0x4800:
            code -= 0x3800
            out += _MSI_ALPHABET[code & 0x3F] + _MSI_ALPHABET[code >> 6]
        elif 0x4800 <= code < 0x4840:
            out += _MSI_ALPHABET[code - 0x4800]
        elif code == 0x4840:
            out += "!"
        else:
            out += char
    return out


class MsiDatabase:
    def __init__(self, path: Path):
        try:
            import olefile
        except ImportError as error:
            raise FetchError("python module olefile is required to read MSI tables (apt install python3-olefile)") from error
        self.ole = olefile.OleFileIO(str(path))
        self.streams = {_msi_stream_name(e[0]): e[0] for e in self.ole.listdir() if len(e) == 1}
        pool = self._read("!_StringPool")
        data = self._read("!_StringData")
        self.wide = bool(struct.unpack_from("<I", pool, 0)[0] & 0x80000000)
        self.strings = [""]
        position = 0
        for offset in range(4, len(pool), 4):
            length = struct.unpack_from("<H", pool, offset)[0]
            self.strings.append(data[position : position + length].decode("utf-8", "replace"))
            position += length
        columns: dict[str, dict[int, int]] = {}
        for table, number, _name, kind in self._rows("!_Columns", [_MSI_STRING, 2, _MSI_STRING, 2]):
            columns.setdefault(table, {})[number] = kind
        self.columns = columns

    def _read(self, name: str) -> bytes:
        return self.ole.openstream(self.streams[name]).read()

    def _rows(self, stream: str, types: list[int]) -> list[tuple]:
        if stream not in self.streams:
            return []
        data = self._read(stream)
        string_width = 3 if self.wide else 2
        widths = [string_width if t & _MSI_STRING else (4 if (t & 0xFF) == 4 else 2) for t in types]
        count = len(data) // sum(widths)
        columns = []
        base = 0
        for kind, width in zip(types, widths):
            column = []
            for row in range(count):
                raw = int.from_bytes(data[base + row * width : base + (row + 1) * width], "little")
                if kind & _MSI_STRING:
                    column.append(self.strings[raw])
                elif width == 4:
                    column.append(raw - 0x80000000 if raw else 0)
                else:
                    column.append(raw - 0x8000 if raw else 0)
            columns.append(column)
            base += width * count
        return list(zip(*columns))

    def table(self, name: str) -> list[tuple]:
        kinds = [self.columns[name][i] for i in sorted(self.columns[name])]
        return self._rows("!" + name, kinds)


def msi_install_paths(msi: Path) -> dict[str, str]:
    """File-table key -> install path relative to TARGETDIR (e.g. LibreOffice/program/sal3.dll)."""
    database = MsiDatabase(msi)
    directories = {key: (parent, default) for key, parent, default in database.table("Directory")}
    component_dir = {row[0]: row[2] for row in database.table("Component")}

    def directory_path(key: str) -> str:
        parts = []
        while key in directories and directories[key][0]:
            name = directories[key][1].split("|")[-1].split(":")[0]
            if name != ".":
                parts.append(name)
            key = directories[key][0]
        return "/".join(reversed(parts))

    paths = {}
    for row in database.table("File"):
        key, component, filename = row[0], row[1], row[2].split("|")[-1]
        paths[key] = f"{directory_path(component_dir[component])}/{filename}".lstrip("/")
    return paths


def extract_msi(archive: Path, target: Path) -> None:
    """Lay out the install tree: LibreOffice/..., Fonts/..., and the amd64 VC++ runtime in System64/."""
    flat = target.with_name(target.name + ".flat")
    flat.mkdir()
    extract_7z(archive, flat)
    destinations: dict[str, str] = {}
    for key, relative in msi_install_paths(archive).items():
        top = relative.split("/", 1)[0]
        if top == "System64":
            if "_amd64." not in key:
                continue
        elif top not in ("LibreOffice", "Fonts"):
            continue
        if relative in destinations.values():
            raise FetchError(f"MSI maps two files to {relative}")
        source = flat / key
        if not source.is_file():
            raise FetchError(f"MSI file {key} ({relative}) missing from the unpacked cabinet")
        destination = target / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        os.replace(source, destination)
        destinations[key] = relative
    shutil.rmtree(flat)



def reject_links(tree: Path) -> None:
    for path in tree.rglob("*"):
        if path.is_symlink():
            raise FetchError(f"extracted tree contains a symlink: {path}")


def extract(artifact_id: str, spec: dict, archive: Path, extract_root: Path) -> Path:
    target = extract_root / artifact_id
    marker = target / ".entropy-archive-sha256"
    if marker.is_file() and marker.read_text().strip() == spec["sha256"]:
        print(f"  extracted {artifact_id} (up to date)")
        return target
    if target.exists():
        shutil.rmtree(target)
    extract_root.mkdir(parents=True, exist_ok=True)
    partial = Path(tempfile.mkdtemp(prefix=f".{artifact_id}-", dir=extract_root))
    try:
        kind = spec["format"]
        if kind == "zip":
            safe_extract_zip(archive, partial)
        elif kind == "nsis":
            extract_7z(archive, partial)
        elif kind == "msi":
            extract_msi(archive, partial)
        else:
            raise FetchError(f"unknown archive format {kind!r} for {artifact_id}")
        reject_links(partial)
        (partial / ".entropy-archive-sha256").write_text(spec["sha256"] + "\n")
        target.parent.mkdir(parents=True, exist_ok=True)
        os.replace(partial, target)
    finally:
        shutil.rmtree(partial, ignore_errors=True)
    for relative in spec.get("required", []):
        if not (target / relative).is_file():
            raise FetchError(f"{artifact_id}: expected file missing after extraction: {relative}")
    print(f"  extracted {artifact_id} -> {target}")
    return target


def verify_msys2(lock: dict, sysroot: Path) -> None:
    section = lock["msys2"]
    prefix = sysroot / section["prefix"]
    for kind, engine in section["engines"].items():
        for relative, entry in [(engine["exe"]["path"], engine["exe"])] + list(engine["files"].items()):
            path = prefix / relative
            if path.is_symlink() or not path.is_file():
                raise FetchError(f"{kind}: sysroot file missing or not regular: {path}")
            if sha256_file(path) != entry["sha256"]:
                raise FetchError(f"{kind}: sysroot file {relative} does not match the lock; refetch the sysroot")
    print(f"  msys2 sysroot verified ({len(section['engines'])} engines)")


def package_owners(msys2: dict, cache: Path, wanted: set[str]) -> dict[str, str]:
    """Map sysroot-relative file -> owning package by listing the locked package archives."""
    owners: dict[str, str] = {}
    for package in msys2["packages"]:
        archive = cache / package["filename"]
        if not archive.is_file() or sha256_file(archive) != package["sha256"]:
            raise FetchError(f"locked MSYS2 package missing or altered in {cache}: {package['filename']}")
        listing = subprocess.run(
            f"zstd -d -c -q {archive} | tar -t", shell=True, check=True, capture_output=True, text=True
        ).stdout
        for line in listing.splitlines():
            if line in wanted:
                if line in owners:
                    raise FetchError(f"{line} is owned by two packages")
                owners[line] = package["name"]
    return owners


def refresh_msys2(lock: dict, lock_path: Path, sysroot: Path, cache: Path) -> None:
    system = winpe.load_system_dlls()
    msys2 = json.loads(MSYS2_LOCK.read_text())
    packages = {package["name"]: package for package in msys2["packages"]}
    prefix = "ucrt64"
    root = sysroot / prefix
    bin_files = {p.name.lower(): p for p in (root / "bin").iterdir() if p.is_file() and not p.is_symlink()}

    closures: dict[str, dict[str, Path]] = {}
    for kind, (exe, _package) in MSYS2_ENGINES.items():
        exe_path = root / exe
        found: dict[str, Path] = {}
        pending = [exe_path]
        while pending:
            current = pending.pop()
            info = winpe.parse_pe(current.read_bytes())
            if info is None or not info.is_64 or info.machine != winpe.MACHINE_X86_64:
                raise FetchError(f"{current} is not an x86-64 PE image")
            for name in info.imports:
                if winpe.is_system_dll(name, system):
                    continue
                target = bin_files.get(name.lower())
                if target is None:
                    # Not in the sysroot: an OS DLL the runtime allowlist does not know yet.
                    # Stage-time verification fails on it until the allowlist is updated.
                    print(f"  warning: {kind}: {current.name} imports {name}, absent from the sysroot and the runtime allowlist")
                    continue
                if target.name not in found:
                    found[target.name] = target
                    pending.append(target)
        closures[kind] = found

    wanted = {f"{prefix}/{(Path(exe)).as_posix()}" for exe, _ in MSYS2_ENGINES.values()}
    for found in closures.values():
        wanted.update(f"{prefix}/bin/{path.name}" for path in found.values())
    owners = package_owners(msys2, cache, wanted)

    def entry(path: Path) -> dict:
        relative = path.relative_to(root).as_posix()
        owner = owners.get(f"{prefix}/{relative}")
        if owner is None:
            raise FetchError(f"no locked package owns {relative}")
        return {"sha256": sha256_file(path), "package": owner}

    engines = {}
    used: set[str] = set()
    for kind, (exe, _package) in MSYS2_ENGINES.items():
        exe_entry = entry(root / exe)
        files = {f"bin/{path.name}": entry(path) for path in sorted(closures[kind].values(), key=lambda p: p.name.lower())}
        used.add(exe_entry["package"])
        used.update(item["package"] for item in files.values())
        engines[kind] = {"exe": {"path": exe, **exe_entry}, "files": files}

    lock["msys2"] = {
        "lock": "msys2.lock.json",
        "prefix": prefix,
        "engines": engines,
        "packages": {
            name: {
                "version": packages[name]["version"],
                "sha256": packages[name]["sha256"],
                "license": packages[name]["license"].replace("spdx:", "").strip(),
            }
            for name in sorted(used)
        },
    }
    lock_path.write_text(json.dumps(lock, indent=2) + "\n")
    print(f"  wrote msys2 closure for {len(engines)} engines to {lock_path}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK)
    parser.add_argument("--cache", type=Path, default=Path("/tmp/entropy-win/cache"))
    parser.add_argument("--extract-dir", type=Path, help="where archives are unpacked (default: <cache>/extracted)")
    parser.add_argument("--sysroot", type=Path, default=Path("/tmp/entropy-win/sysroot"))
    parser.add_argument("--msys2-cache", type=Path, default=Path(tempfile.gettempdir()) / "entropy-msys2-cache")
    parser.add_argument("--refresh-msys2", action="store_true", help="recompute the MSYS2 DLL closure into the lock")
    parser.add_argument("--only", action="append", help="fetch only this artifact id (repeatable)")
    args = parser.parse_args()

    try:
        lock = json.loads(args.lock.read_text())
        if args.refresh_msys2:
            refresh_msys2(lock, args.lock, args.sysroot, args.msys2_cache)
            return 0
        args.cache.mkdir(parents=True, exist_ok=True)
        for artifact_id, spec in lock["artifacts"].items():
            if args.only and artifact_id not in args.only:
                continue
            print(f"{artifact_id} {spec['version']}")
            archive = args.cache / spec["filename"]
            download(spec["url"], archive, spec["sha256"])
            extract(artifact_id, spec, archive, args.extract_dir or args.cache / "extracted")
        if not args.only and "msys2" in lock:
            verify_msys2(lock, args.sysroot)
    except (FetchError, subprocess.CalledProcessError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
