#!/usr/bin/env python3
"""Stage the Windows x64 engine bundle for Entropy and verify it.

Build-time only. Inputs are the trees produced by scripts/fetch-windows-engines.py
(`<cache>/extracted/<id>/`, the MSYS2 UCRT64 sysroot) and the pins in
packaging/windows/engines.lock.json. Output layout (relative to --dest-dir, which must
not exist):

    engines/<engine>/<engine>.exe + every non-system DLL it imports, beside it
    engines/ffmpeg/{ffmpeg,ffprobe}.exe + the shared av*/sw* DLLs, once
    engines/libreoffice/program/...            pruned LibreOffice tree (lock `exclude`/`keep`)
    share/ghostscript/{Resource,lib,iccprofiles}
    share/licenses/<component>/...
    share/entropy/engine-manifest.json         schema_version 1, same schema as stage-engines.py

Each engine directory is self-contained: DLLs are duplicated per engine rather than shared,
because the runtime verifier (crates/entropy-engine/src/bundle.rs) only accepts imports that
resolve to a verified DLL in the importer's own directory. The one exception is a lock engine
entry with `"dir"` (ffmpeg + ffprobe): both executables live in that directory and share one
copy of the DLLs. Every PE file is a manifest library (LibreOffice's tree included); every
other file under the LibreOffice/Ghostscript trees is a manifest resource. Symlinks are
rejected anywhere. LibreOffice files matching a lock `exclude` pattern (unless a `keep`
pattern also matches) are not staged; a pattern that matches nothing fails the stage.

Usage:
    scripts/stage-windows-engines.py --dest-dir /tmp/entropy-win/engines-stage
    scripts/stage-windows-engines.py --verify /tmp/entropy-win/engines-stage
"""

from __future__ import annotations

import argparse
import fnmatch
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import sys
import tempfile
from typing import Dict, List, Optional, Tuple

sys.path.insert(0, str(Path(__file__).resolve().parent))
import winpe  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_LOCK = ROOT / "packaging" / "windows" / "engines.lock.json"
MANIFEST_REL = "share/entropy/engine-manifest.json"
MSYS2_ENGINES = ("jpegtran", "heif-dec", "heif-enc", "bsdtar")
# Trees whose files must all be inventoried (bundle.rs verify_directory_inventory).
SEARCH_TREES = ("engines", "lib/heif/plugins", "lib/engine-libraries", "share/ghostscript", "share/entropy/fonts")
RESOURCE_PREFIXES = ("share/ghostscript", "engines/libreoffice", "share/entropy/fonts")


class StageError(Exception):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def require_regular(path: Path) -> Path:
    if path.is_symlink() or not path.is_file():
        raise StageError(f"not a regular file (symlinks rejected): {path}")
    return path


def spdx(value: str) -> str:
    return value.replace("spdx:", "").strip()


class Stager:
    def __init__(self, lock: dict, extract_root: Path, sysroot: Path, staging: Path, allow_unsatisfied: bool):
        self.lock = lock
        self.extract_root = extract_root
        self.sysroot = sysroot
        self.root = staging
        self.allow_unsatisfied = allow_unsatisfied
        self.system = winpe.load_system_dlls()
        self.engines: Dict[str, dict] = {}
        self.libraries: Dict[str, dict] = {}
        self.resources: Dict[str, dict] = {}
        self.licenses: List[Tuple[Path, str]] = []

    # -- helpers ----------------------------------------------------------------------
    def extracted(self, artifact_id: str) -> Path:
        tree = self.extract_root / artifact_id
        marker = tree / ".entropy-archive-sha256"
        expected = self.lock["artifacts"][artifact_id]["sha256"]
        if not marker.is_file() or marker.read_text().strip() != expected:
            raise StageError(f"{artifact_id}: extracted tree missing or not from the locked archive; run fetch-windows-engines.py")
        return tree

    def copy(self, source: Path, relative: str) -> Path:
        require_regular(source)
        destination = self.root / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, destination, follow_symlinks=False)
        os.chmod(destination, 0o644)
        return destination

    def donor(self, name: str) -> Optional[Path]:
        """A VC++ runtime DLL from the pinned donors (same files for every engine directory)."""
        for item in self.lock["vc_runtime"]["donors"]:
            directory = self.extracted(item["artifact"]) / item["dir"]
            for candidate in directory.iterdir():
                if candidate.name.lower() == name.lower() and candidate.is_file() and not candidate.is_symlink():
                    return candidate
        return None

    def closure(self, exe: Path) -> Dict[str, Tuple[Path, str]]:
        """Non-system DLLs the exe needs: beside its source exe first, else the VC++ runtime donors."""
        directory = {p.name.lower(): p for p in exe.parent.iterdir() if p.is_file() and not p.is_symlink()}
        found: Dict[str, Tuple[Path, str]] = {}
        pending = [exe]
        while pending:
            current = pending.pop()
            info = winpe.parse_pe(current.read_bytes())
            if info is None:
                raise StageError(f"{current} is not a PE image")
            for name in info.imports:
                if winpe.is_system_dll(name, self.system):
                    continue
                target, origin = directory.get(name.lower()), "own"
                if target is None:
                    target, origin = self.donor(name), "vc"
                if target is None:
                    continue  # reported by verify()
                if target.name not in found:
                    found[target.name] = (target, origin)
                    pending.append(target)
        return found

    def fill_runtime(self) -> None:
        """Give every staged directory the VC++ runtime DLLs its PE files import (to a fixpoint)."""
        license_ = self.lock["vc_runtime"]["license"]
        present: Dict[str, set] = {}
        imports: Dict[str, List[str]] = {}
        pending: List[str] = []

        def track(relative: str) -> None:
            directory, name = relative.rsplit("/", 1)
            present.setdefault(directory, set()).add(name.lower())
            info = winpe.parse_pe((self.root / relative).read_bytes())
            imports[relative] = [n for n in (info.imports if info else []) if not winpe.is_system_dll(n, self.system)]
            pending.append(relative)

        for relative in list(self.libraries) + [e["path"] for e in self.engines.values()]:
            track(relative)
        while pending:
            relative = pending.pop()
            directory = relative.rsplit("/", 1)[0]
            for name in imports[relative]:
                if name.lower() in present[directory]:
                    continue
                source = self.donor(name)
                if source is None:
                    continue
                added = f"{directory}/{source.name}"
                self.copy(source, added)
                self.add_library(added, license_)
                track(added)
                for engine in self.engines.values():
                    if engine["path"].rsplit("/", 1)[0] == directory or engine["path"].startswith(directory + "/"):
                        engine["libraries"] = sorted(set(engine["libraries"]) | {added})

    def add_engine(self, kind: str, relative: str, spec: dict, libraries: List[str]) -> None:
        self.engines[kind] = {
            "path": relative,
            "version": spec["version"],
            "sha256": sha256_file(self.root / relative),
            "license": spec["license"],
            "source": spec["source"],
            "executable": True,
            "libraries": sorted(libraries),
        }

    def add_library(self, relative: str, license_: str) -> None:
        self.libraries[relative] = {"sha256": sha256_file(self.root / relative), "license": license_}

    def add_resource(self, relative: str, license_: str) -> None:
        self.resources[relative] = {"sha256": sha256_file(self.root / relative), "license": license_}

    def copy_tree(self, source: Path, relative: str, license_: str, skip=lambda rel: False) -> List[str]:
        """Copy a tree; PE files become libraries, everything else resources. Returns library paths."""
        copied = []
        for path in sorted(source.rglob("*")):
            if path.is_symlink():
                raise StageError(f"symlink in {source}: {path}")
            if not path.is_file():
                continue
            rel_in_tree = path.relative_to(source).as_posix()
            if skip(rel_in_tree):
                continue
            destination = f"{relative}/{rel_in_tree}"
            self.copy(path, destination)
            if winpe.parse_pe(path.read_bytes()) is not None:
                self.add_library(destination, license_)
                copied.append(destination)
            else:
                self.add_resource(destination, license_)
        return copied

    # -- engines ----------------------------------------------------------------------
    def stage_zip_engine(self, artifact_id: str, kind: str, engine: dict) -> None:
        spec = self.lock["artifacts"][artifact_id]
        exe = self.extracted(artifact_id) / engine["exe"]
        # Engines that ship one set of shared DLLs (ffmpeg + ffprobe) name a common directory.
        directory = f"engines/{engine.get('dir', kind)}"
        self.copy(exe, f"{directory}/{exe.name}")
        libraries = []
        # DLLs loaded at runtime with LoadLibrary (not in the import table), e.g. gsdll64.dll.
        for extra in engine.get("extra", []):
            dll = require_regular(self.extracted(artifact_id) / extra)
            self.copy(dll, f"{directory}/{dll.name}")
            self.add_library(f"{directory}/{dll.name}", spec["license"])
            libraries.append(f"{directory}/{dll.name}")
        closure = self.closure(exe)
        for extra in engine.get("extra", []):
            closure.update(self.closure(self.extracted(artifact_id) / extra))
        for name, (dll, origin) in sorted(closure.items()):
            relative = f"{directory}/{name}"
            if relative not in self.libraries:
                self.copy(dll, relative)
                self.add_library(relative, self.lock["vc_runtime"]["license"] if origin == "vc" else spec["license"])
            if relative not in libraries:
                libraries.append(relative)
        self.add_engine(kind, f"{directory}/{exe.name}", spec, libraries)

    def stage_artifacts(self) -> None:
        for artifact_id, spec in self.lock["artifacts"].items():
            tree = self.extracted(artifact_id)
            for kind, engine in spec.get("engines", {}).items():
                if kind == "libreoffice":
                    continue
                self.stage_zip_engine(artifact_id, kind, engine)
            for item in spec.get("resources", []):
                self.copy_tree(tree / item["from"], item["to"], spec["license"])
            for component, files in spec.get("licenses", {}).items():
                for name in files:
                    self.licenses.append((tree / name, f"share/licenses/{component}/{Path(name).name}"))
        self.stage_libreoffice()

    def stage_libreoffice(self) -> None:
        spec = self.lock["artifacts"]["libreoffice"]
        engine = spec["engines"]["libreoffice"]
        tree = self.extracted("libreoffice")
        rules = [(item["pattern"], item["reason"]) for item in spec.get("exclude", [])]
        keep = spec.get("keep", [])
        hits: Dict[str, List[int]] = {pattern: [0, 0] for pattern, _ in rules}
        root = tree / engine["root"]

        def matches(rel: str, pattern: str) -> bool:
            parts = rel.split("/")
            return any(fnmatch.fnmatchcase("/".join(parts[: i + 1]), pattern) for i in range(len(parts)))

        def excluded(rel: str) -> bool:
            for pattern, _ in rules:
                if matches(rel, pattern):
                    if any(matches(rel, kept) for kept in keep):
                        return False
                    hits[pattern][0] += 1
                    hits[pattern][1] += (root / rel).stat().st_size
                    return True
            return False

        copied = self.copy_tree(tree / engine["root"], "engines/libreoffice", spec["license"], skip=excluded)
        for pattern, reason in rules:
            count, size = hits[pattern]
            if not count:
                raise StageError(f"libreoffice exclude pattern matches nothing (stale lock?): {pattern}")
            print(f"  libreoffice exclude {pattern}: {count} files, {size / 1048576:.1f} MiB ({reason})")
        # The MSI installs its bundled fonts system-wide; keep them private beside the tree instead.
        for font in sorted((tree / engine["fonts"]).iterdir()):
            destination = f"engines/libreoffice/share/fonts/truetype/{font.name}"
            self.copy(require_regular(font), destination)
            self.add_resource(destination, "LicenseRef-LibreOffice-bundled-fonts")
        exe_rel = f"engines/libreoffice/{engine['exe']}"
        if exe_rel not in self.libraries:
            raise StageError(f"LibreOffice launcher missing from staged tree: {exe_rel}")
        # The launcher is the manifest engine, not a library.
        del self.libraries[exe_rel]
        self.add_engine("libreoffice", exe_rel, spec, [p for p in copied if p != exe_rel])

    def stage_msys2(self) -> None:
        section = self.lock["msys2"]
        prefix = self.sysroot / section["prefix"]
        packages = section["packages"]
        used = set()
        for kind in MSYS2_ENGINES:
            engine = section["engines"][kind]
            exe_path = engine["exe"]["path"]
            exe = require_regular(prefix / exe_path)
            if sha256_file(exe) != engine["exe"]["sha256"]:
                raise StageError(f"{kind}: sysroot exe does not match the lock")
            directory = f"engines/{kind}"
            self.copy(exe, f"{directory}/{exe.name}")
            package = packages[engine["exe"]["package"]]
            used.add(engine["exe"]["package"])
            libraries = []
            for relative, entry in sorted(engine["files"].items()):
                source = require_regular(prefix / relative)
                if sha256_file(source) != entry["sha256"]:
                    raise StageError(f"{kind}: sysroot file {relative} does not match the lock")
                name = Path(relative).name
                self.copy(source, f"{directory}/{name}")
                self.add_library(f"{directory}/{name}", spdx(packages[entry["package"]]["license"]))
                used.add(entry["package"])
                libraries.append(f"{directory}/{name}")
            self.add_engine(
                kind,
                f"{directory}/{exe.name}",
                {
                    "version": package["version"],
                    "license": spdx(package["license"]),
                    "source": f"https://packages.msys2.org/packages/{engine['exe']['package']}",
                },
                libraries,
            )
        for name in sorted(used):
            component = name.removeprefix("mingw-w64-ucrt-x86_64-")
            directory = prefix / "share" / "licenses" / component
            if directory.is_dir():
                for path in sorted(directory.rglob("*")):
                    if path.is_file():
                        self.licenses.append((path, f"share/licenses/{component}/{path.relative_to(directory).as_posix()}"))

    # -- output -----------------------------------------------------------------------
    def write_manifest(self) -> None:
        for source, relative in self.licenses:
            self.copy(source, relative)
        manifest = {
            "schema_version": 1,
            "engines": dict(sorted(self.engines.items())),
            "libraries": dict(sorted(self.libraries.items())),
            "resources": dict(sorted(self.resources.items())),
        }
        path = self.root / MANIFEST_REL
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        os.chmod(path, 0o644)


def verify(root: Path, system: Optional[frozenset] = None) -> Tuple[List[str], List[str]]:
    """Check hashes, inventory and PE imports. Returns (problems, notes)."""
    system = system or winpe.load_system_dlls()
    problems: List[str] = []
    notes: List[str] = []
    manifest = json.loads((root / MANIFEST_REL).read_text())
    if manifest.get("schema_version") != 1:
        problems.append("schema_version must be 1")
    engines, libraries, resources = manifest["engines"], manifest.get("libraries", {}), manifest.get("resources", {})

    listed: Dict[str, str] = {}
    for kind, entry in engines.items():
        listed[entry["path"]] = entry["sha256"]
        if not entry.get("executable", True):
            problems.append(f"{kind}: engine must be executable")
    for relative, entry in list(libraries.items()) + list(resources.items()):
        if relative in listed:
            problems.append(f"inventory overlap: {relative}")
        listed[relative] = entry["sha256"]
    for relative in resources:
        if not relative.startswith(RESOURCE_PREFIXES):
            problems.append(f"resource outside private runtime trees: {relative}")

    pe_files: Dict[str, winpe.PeInfo] = {}
    for relative, expected in listed.items():
        path = root / relative
        if path.is_symlink() or not path.is_file():
            problems.append(f"missing or not a regular file: {relative}")
            continue
        if sha256_file(path) != expected:
            problems.append(f"hash mismatch: {relative}")
        info = winpe.parse_pe(path.read_bytes())
        if relative in resources:
            if info is not None:
                problems.append(f"PE file recorded as resource (never parsed by the runtime): {relative}")
        elif info is None:
            problems.append(f"not a PE image: {relative}")
        else:
            pe_files[relative] = info

    for tree in SEARCH_TREES:
        base = root / tree
        if base.is_dir():
            for path in base.rglob("*"):
                relative = path.relative_to(root).as_posix()
                if path.is_symlink():
                    problems.append(f"symlink: {relative}")
                elif path.is_file() and relative not in listed:
                    problems.append(f"unlisted file in private tree: {relative}")

    for kind, entry in engines.items():
        if kind in ("pdfium",):
            problems.append("pdfium must not be staged on Windows")
        if kind not in {"ffmpeg", "ffprobe", "qpdf", "ghostscript", "jpegtran", "heif-dec", "heif-enc", "bsdtar", "libreoffice"}:
            problems.append(f"unexpected engine kind {kind}")
        for library in entry.get("libraries", []):
            if library not in libraries:
                problems.append(f"{kind}: library {library} has no checksum entry")

    # Same-directory import resolution (what bundle.rs verify_pe enforces) and basename inventory rules.
    by_dir: Dict[str, Dict[str, str]] = {}
    by_name: Dict[str, Dict[str, set]] = {}
    for relative in pe_files:
        directory, name = relative.rsplit("/", 1)
        by_dir.setdefault(directory, {})[name.lower()] = relative
        by_name.setdefault(name.lower(), {}).setdefault(listed[relative], set()).add(directory)
    for relative, info in sorted(pe_files.items()):
        if not info.is_64 or info.machine != winpe.MACHINE_X86_64:
            problems.append(f"not an x86-64 PE: {relative}")
        directory = relative.rsplit("/", 1)[0]
        for name in info.imports:
            if winpe.is_system_dll(name, system):
                continue
            if name.lower() not in by_dir.get(directory, {}):
                problems.append(f"unsatisfied import: {relative} needs {name} (not beside it)")
    for name, hashes in sorted(by_name.items()):
        if len(hashes) > 1:
            problems.append(f"ambiguous native dependency (same basename, different content): {name}")
        directories = {d for dirs in hashes.values() for d in dirs}
        if len(directories) > 1:
            notes.append(f"basename in {len(directories)} directories (bundle.rs resolves imports by basename only): {name}")
    return problems, notes


def directory_size(path: Path) -> int:
    return sum(p.stat().st_size for p in path.rglob("*") if p.is_file())


def sizes(root: Path) -> Dict[str, int]:
    result = {}
    engines_dir = root / "engines"
    for child in sorted(engines_dir.iterdir()):
        result[f"engines/{child.name}"] = directory_size(child)
    for relative in ("share/ghostscript", "share/licenses", "share/entropy"):
        if (root / relative).is_dir():
            result[relative] = directory_size(root / relative)
    result["TOTAL"] = directory_size(root)
    return result


def report_sizes(root: Path) -> None:
    for name, size in sizes(root).items():
        print(f"  {size / 1048576:10.1f} MiB  {name}")


def stage(args: argparse.Namespace) -> int:
    dest = args.dest_dir
    if os.path.lexists(dest):
        raise StageError(f"refusing to overwrite existing destination: {dest}")
    if not dest.parent.is_dir():
        raise StageError(f"destination parent does not exist: {dest.parent}")
    lock = json.loads(args.lock.read_text())
    staging = Path(tempfile.mkdtemp(prefix=".stage-", dir=dest.parent))
    try:
        stager = Stager(lock, args.extract_dir or args.cache / "extracted", args.sysroot, staging, args.allow_unsatisfied)
        stager.stage_artifacts()
        stager.stage_msys2()
        stager.fill_runtime()
        stager.write_manifest()
        problems, notes = verify(staging, stager.system)
        for note in notes:
            print(f"note: {note}")
        if problems:
            for problem in problems:
                print(f"problem: {problem}", file=sys.stderr)
            if not stager.allow_unsatisfied:
                raise StageError(f"{len(problems)} verification problem(s); nothing published")
        for current, directories, files in os.walk(staging):
            for name in directories:
                os.chmod(os.path.join(current, name), 0o755)
        if os.path.lexists(dest):
            raise StageError(f"destination appeared during staging: {dest}")
        os.rename(staging, dest)
        os.chmod(dest, 0o755)
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise
    print(f"staged {dest}")
    report_sizes(dest)
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dest-dir", type=Path, help="new directory to create (must not exist)")
    parser.add_argument("--verify", type=Path, metavar="ROOT", help="verify an already staged root and exit")
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK)
    parser.add_argument("--cache", type=Path, default=Path("/tmp/entropy-win/cache"))
    parser.add_argument("--extract-dir", type=Path, help="unpacked archives from fetch-windows-engines.py (default: <cache>/extracted)")
    parser.add_argument("--sysroot", type=Path, default=Path("/tmp/entropy-win/sysroot"))
    parser.add_argument("--allow-unsatisfied", action="store_true",
                        help="publish even if verification reports problems (they are still printed)")
    args = parser.parse_args()
    try:
        if args.verify:
            problems, notes = verify(args.verify.resolve())
            for note in notes:
                print(f"note: {note}")
            for problem in problems:
                print(f"problem: {problem}", file=sys.stderr)
            print(f"verify: {len(problems)} problem(s), {len(notes)} note(s)")
            return 1 if problems else 0
        if not args.dest_dir:
            parser.error("--dest-dir or --verify is required")
        return stage(args)
    except (StageError, OSError, KeyError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
