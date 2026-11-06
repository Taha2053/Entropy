#!/usr/bin/env python3
"""Stage bundled engines, companion libraries, licenses, and manifest deterministically.

Invariants:
- Engine inputs and destination directory must be explicit absolute paths.
- Never search or discover engines via PATH.
- Exclude glibc, loader, and kernel runtime libraries as documented Ubuntu requirements.
- Reject missing files, symlinks, group/world-writable inputs, duplicate destination names,
  and unrecognized dependencies.
- Output transaction: safe staging into an isolated temporary directory before publication;
  unsafe or missing inputs fail before partial publication.
- Yields /engines, /lib, /share/licenses, and deterministic /share/entropy/engine-manifest.json.
"""

from __future__ import annotations

import argparse
from collections import defaultdict
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from typing import Dict, Iterable, List, Optional, Set, Tuple

# Stable engine kinds and default metadata
ENGINE_KINDS = ("ffmpeg", "ffprobe", "qpdf", "ghostscript", "pdfium")

DEFAULT_ENGINE_CONFIG = {
    "ffmpeg": {
        "dest_rel": "engines/ffmpeg",
        "version": "8.1.3-34-ga35157abb9",
        "license": "GPL-3.0-or-later",
        "executable": True,
    },
    "ffprobe": {
        "dest_rel": "engines/ffprobe",
        "version": "8.1.3-34-ga35157abb9",
        "license": "GPL-3.0-or-later",
        "executable": True,
    },
    "qpdf": {
        "dest_rel": "engines/qpdf",
        "version": "12.4",
        "license": "Apache-2.0",
        "executable": True,
    },
    "ghostscript": {
        "dest_rel": "engines/gs",
        "version": "10.05",
        "license": "AGPL-3.0-or-later",
        "executable": True,
    },
    "pdfium": {
        "dest_rel": "lib/libpdfium.so",
        "version": "159.0.8138.0",
        "license": "BSD-3-Clause",
        "executable": False,
    },
}

# Documented Ubuntu requirements: glibc, dynamic loader, and kernel runtime libraries.
# These must NOT be collected or bundled into private engine-libraries.
DEFAULT_EXCLUDED_DEPENDENCIES = {
    # Kernel virtual DSOs
    "linux-vdso.so*",
    "linux-gate.so*",
    # Dynamic loaders
    "ld-linux*.so*",
    "ld64.so*",
    # Core glibc libraries
    "libc.so*",
    "libm.so*",
    "libpthread.so*",
    "libdl.so*",
    "librt.so*",
    "libresolv.so*",
    "libutil.so*",
    "libnsl.so*",
    "libnss_*.so*",
    "libanl.so*",
    "libmvec.so*",
    "libBrokenLocale.so*",
    "libthread_db.so*",
    "libc_malloc_debug.so*",
    "libmemusage.so*",
    "libpcprofile.so*",
}

# Recognized non-system companion libraries allowed for bundling.
# Unrecognized dependencies outside this list (and not excluded system libraries)
# are rejected to prevent unintended host desktop or incompatible libraries from leaking in.
DEFAULT_RECOGNIZED_DEPENDENCIES = {
    # FFmpeg internals
    "libavcodec.so*",
    "libavdevice.so*",
    "libavfilter.so*",
    "libavformat.so*",
    "libavutil.so*",
    "libpostproc.so*",
    "libswresample.so*",
    "libswscale.so*",
    # Engine main libraries
    "libqpdf.so*",
    "libgs.so*",
    "libpdfium.so*",
    # Standard compiler/runtime companions
    "libstdc++.so*",
    "libgcc_s.so*",
    # Standard compression & archive formats
    "libz.so*",
    "libzstd.so*",
    "liblzma.so*",
    "libbz2.so*",
    "libbrotlidec.so*",
    "libbrotlicommon.so*",
    # Standard image format libraries
    "libjpeg.so*",
    "libopenjp2.so*",
    "libpng*.so*",
    "libtiff.so*",
    "libwebp.so*",
    # Font & rendering companions
    "libfreetype.so*",
    "libfontconfig.so*",
    "libexpat.so*",
    "libxml2.so*",
    # Cryptographic / TLS companions
    "libcrypto.so*",
    "libssl.so*",
    "libgnutls.so*",
    "libnettle.so*",
    "libhogweed.so*",
    "libgmp.so*",
    "libp11-kit.so*",
    "libtasn1.so*",
    "libidn2.so*",
    "libunistring.so*",
    "libffi.so*",
    # PDF / PostScript companions
    "libijs*.so*",
    "libjbig2dec.so*",
    "libpaper.so*",
    "liblcms2.so*",
}

# Regex patterns for parsing `ldd` output lines
RE_LDD_ARROW = re.compile(r"^\s*([^\s]+)\s+=>\s+(.+?)(?:\s+\(0x[0-9a-fA-F]+\))?\s*$")
RE_LDD_DIRECT = re.compile(r"^\s*([^\s]+)\s+\(0x[0-9a-fA-F]+\)\s*$")


class StageError(Exception):
    """Raised when staging validation or execution fails."""


def validate_input_path(path_str: str, description: str, allow_dir: bool = False) -> Path:
    """Validate that an input path is an absolute, non-symlink, existing, safe-permission file/dir."""
    if not path_str:
        raise StageError(f"Missing required path for {description}")

    # PATH discovery is strictly prohibited; must be explicit absolute path
    if not os.path.isabs(path_str):
        raise StageError(
            f"{description} path '{path_str}' must be an absolute path. "
            f"Discovering engines via PATH is strictly prohibited."
        )

    p = Path(path_str)

    # Reject symlinks unconditionally for explicit inputs
    if p.is_symlink():
        raise StageError(f"{description} path '{path_str}' is a symlink; symlinks are rejected")

    # Reject missing files
    if not p.exists():
        raise StageError(f"{description} path '{path_str}' does not exist")

    # Check file type
    if allow_dir and p.is_dir():
        validate_directory_safety(p, description)
        return p

    if not p.is_file():
        raise StageError(f"{description} path '{path_str}' is not a regular file")

    # Check safe permissions: reject writable by group or world
    st = p.stat()
    if (st.st_mode & 0o022) != 0:
        raise StageError(
            f"{description} path '{path_str}' has unsafe permissions ({oct(st.st_mode)}): "
            f"writable by group or world is prohibited"
        )

    return p


def validate_directory_safety(dir_path: Path, description: str) -> None:
    """Recursively verify directory contains only regular files with safe permissions and no symlinks."""
    st = dir_path.stat()
    if (st.st_mode & 0o022) != 0:
        raise StageError(
            f"Directory for {description} '{dir_path}' has unsafe permissions ({oct(st.st_mode)}): "
            f"writable by group or world is prohibited"
        )

    for root, dirs, files in os.walk(dir_path):
        root_path = Path(root)
        for d in dirs:
            dp = root_path / d
            if dp.is_symlink():
                raise StageError(f"Symlink directory found inside {description}: '{dp}'")
            dst = dp.stat()
            if (dst.st_mode & 0o022) != 0:
                raise StageError(f"Directory inside {description} '{dp}' is writable by group/world")

        for f in files:
            fp = root_path / f
            if fp.is_symlink():
                raise StageError(f"Symlink file found inside {description}: '{fp}'")
            if not fp.is_file():
                raise StageError(f"Non-regular file found inside {description}: '{fp}'")
            fst = fp.stat()
            if (fst.st_mode & 0o022) != 0:
                raise StageError(f"File inside {description} '{fp}' is writable by group/world")


def matches_patterns(name: str, patterns: Iterable[str]) -> bool:
    """Check if name matches any fnmatch pattern."""
    return any(fnmatch.fnmatch(name, pat) for pat in patterns)


def is_system_runtime(soname: str, target_path: Optional[str], exclusions: Set[str]) -> bool:
    """Check if library is an excluded glibc/loader/kernel runtime library."""
    base_name = os.path.basename(target_path) if target_path else soname
    return matches_patterns(soname, exclusions) or matches_patterns(base_name, exclusions)


def is_recognized_dependency(soname: str, target_path: Optional[str], recognized: Set[str]) -> bool:
    """Check if library matches the recognized companion libraries whitelist."""
    base_name = os.path.basename(target_path) if target_path else soname
    return matches_patterns(soname, recognized) or matches_patterns(base_name, recognized)


def run_ldd(binary_path: Path) -> List[Tuple[str, Optional[str]]]:
    """Execute `ldd` ONLY on explicitly supplied binary file and return parsed dependencies."""
    cmd = ["ldd", str(binary_path)]
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            check=False,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        )
    except FileNotFoundError:
        # ldd executable missing on host
        raise StageError("ldd binary not found on host; cannot analyze dynamic dependencies")

    if proc.returncode != 0:
        # Static binaries or non-ELF files return exit code 1 with "not a dynamic executable"
        combined_output = f"{proc.stdout} {proc.stderr}".lower()
        if "not a dynamic executable" in combined_output or "statically linked" in combined_output:
            return []
        raise StageError(
            f"ldd failed for '{binary_path}' (exit code {proc.returncode}): {proc.stderr.strip()}"
        )

    dependencies: List[Tuple[str, Optional[str]]] = []
    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line:
            continue

        # Match "soname => target (0x...)" or "soname => not found"
        m_arrow = RE_LDD_ARROW.match(line)
        if m_arrow:
            soname = m_arrow.group(1).strip()
            target = m_arrow.group(2).strip()
            if target == "not found":
                raise StageError(
                    f"Missing dependency for '{binary_path}': library '{soname}' not found"
                )
            dependencies.append((soname, target))
            continue

        # Match "target (0x...)" (e.g. linux-vdso or dynamic loader)
        m_direct = RE_LDD_DIRECT.match(line)
        if m_direct:
            target = m_direct.group(1).strip()
            soname = os.path.basename(target)
            dependencies.append((soname, target))
            continue

        raise StageError(f"Unrecognized ldd output line for '{binary_path}': '{line}'")

    return dependencies


def compute_sha256(path: Path) -> str:
    """Calculate lowercase hexadecimal SHA-256 digest of a file."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(65536):
            h.update(chunk)
    return h.hexdigest()


def load_template_metadata(template_path: Optional[Path]) -> Tuple[Dict, Set[str]]:
    """Load default metadata and recognized dependencies from manifest.template.json if present."""
    if not template_path or not template_path.is_file():
        return {}, set()

    try:
        with open(template_path, "r", encoding="utf-8") as f:
            data = json.load(f)
    except Exception as e:
        raise StageError(f"Failed to read manifest template '{template_path}': {e}")

    engines_meta = data.get("engines", {})
    recognized_deps = set(data.get("recognized_dependencies", []))
    return engines_meta, recognized_deps


def stage_engines(
    dest_dir: Path,
    engine_paths: Dict[str, Path],
    license_inputs: Dict[str, List[Path]],
    versions: Dict[str, str],
    allow_dependencies: Optional[List[str]] = None,
    template_path: Optional[Path] = None,
    resource_inputs: Optional[Dict[str, Path]] = None,
) -> Path:
    """Orchestrate staging into destination directory with full safety checks and atomic publication."""
    # Validate destination root
    if not dest_dir.is_absolute():
        raise StageError(f"Destination root '{dest_dir}' must be an absolute path")
    if dest_dir.is_symlink():
        raise StageError(f"Destination root '{dest_dir}' is a symlink; symlinks are rejected")
    if dest_dir.exists():
        raise StageError(f"Destination root '{dest_dir}' already exists; refusing to overwrite it")
    dest_dir.parent.mkdir(parents=True, exist_ok=True, mode=0o755)

    # Load template defaults if available
    template_meta, template_recognized = load_template_metadata(template_path)

    recognized_set = set(DEFAULT_RECOGNIZED_DEPENDENCIES)
    recognized_set.update(template_recognized)
    if allow_dependencies:
        recognized_set.update(allow_dependencies)

    excluded_set = set(DEFAULT_EXCLUDED_DEPENDENCIES)

    # Track all destination paths to detect and reject duplicate destination name collisions
    # Map: relative_dest_path -> source_path
    destination_registry: Dict[str, Path] = {}

    def register_destination(rel_dest: str, src_path: Path) -> None:
        if rel_dest in destination_registry:
            existing_src = destination_registry[rel_dest]
            # If mapped from different files, reject as collision
            try:
                same = existing_src.resolve().samefile(src_path.resolve())
            except Exception:
                same = (existing_src.resolve() == src_path.resolve())
            if not same:
                raise StageError(
                    f"Duplicate destination name collision: '{rel_dest}' is mapped from two "
                    f"different sources: '{existing_src}' and '{src_path}'"
                )
        else:
            destination_registry[rel_dest] = src_path

    # Register engines
    for kind, src_path in engine_paths.items():
        rel_dest = DEFAULT_ENGINE_CONFIG[kind]["dest_rel"]
        register_destination(rel_dest, src_path)

    # Recursively collect each engine's complete non-system dependency closure.
    engine_dependencies: Dict[str, List[str]] = {kind: [] for kind in ENGINE_KINDS}
    companion_libraries: Dict[str, Tuple[str, Path]] = {}

    for kind, engine_path in engine_paths.items():
        pending = [engine_path]
        visited: Set[Path] = set()
        while pending:
            current = pending.pop()
            resolved_current = current.resolve()
            if resolved_current in visited:
                continue
            visited.add(resolved_current)

            for soname, target_path_str in run_ldd(current):
                if is_system_runtime(soname, target_path_str, excluded_set):
                    continue
                if not is_recognized_dependency(soname, target_path_str, recognized_set):
                    raise StageError(
                        f"Unrecognized dependency '{soname}' (target: '{target_path_str}') "
                        f"required by '{current}' in engine '{kind}'. This dependency is "
                        "neither an excluded Ubuntu runtime library nor an explicitly "
                        "recognized companion library."
                    )
                if not target_path_str:
                    raise StageError(
                        f"Dependency '{soname}' required by '{current}' has no target path"
                    )

                lib_src = Path(target_path_str)
                if not lib_src.is_file():
                    raise StageError(f"Dependency file '{lib_src}' does not exist")
                st = lib_src.stat()
                if (st.st_mode & 0o022) != 0:
                    raise StageError(
                        f"Companion library '{lib_src}' has unsafe permissions "
                        f"({oct(st.st_mode)}): writable by group or world is prohibited"
                    )

                rel_dest = f"lib/engine-libraries/{soname}"
                register_destination(rel_dest, lib_src)
                companion_libraries[rel_dest] = (soname, lib_src)
                if rel_dest not in engine_dependencies[kind]:
                    engine_dependencies[kind].append(rel_dest)
                if lib_src.resolve() not in visited:
                    pending.append(lib_src)

    # Verify licenses
    license_copies: List[Tuple[Path, str]] = []  # List of (src_path, rel_dest_path)
    for comp, lic_list in license_inputs.items():
        for lic_input in lic_list:
            if lic_input.is_file():
                rel_dest = f"share/licenses/{comp}/{lic_input.name}"
                register_destination(rel_dest, lic_input)
                license_copies.append((lic_input, rel_dest))
            elif lic_input.is_dir():
                for root, _, files in os.walk(lic_input):
                    root_path = Path(root)
                    sub_rel = root_path.relative_to(lic_input)
                    for f in files:
                        file_path = root_path / f
                        rel_dest = (
                            f"share/licenses/{comp}/{sub_rel / f}"
                            if str(sub_rel) != "."
                            else f"share/licenses/{comp}/{f}"
                        )
                        register_destination(rel_dest, file_path)
                        license_copies.append((file_path, rel_dest))
    resource_copies: List[Tuple[Path, str]] = []
    for component, resource_root in (resource_inputs or {}).items():
        for root, _, files in os.walk(resource_root):
            root_path = Path(root)
            relative_root = root_path.relative_to(resource_root)
            for filename in files:
                source = root_path / filename
                relative = relative_root / filename
                destination = f"share/{component}/{relative}"
                register_destination(destination, source)
                resource_copies.append((source, destination))


    # All validations and dependency audits have succeeded without error.
    # Now execute staging in an isolated temporary directory to ensure that
    # unsafe or missing inputs fail before partial publication.
    with tempfile.TemporaryDirectory(prefix=".entropy-stage-", dir=dest_dir.parent) as tmp_dir_str:
        tmp_root = Path(tmp_dir_str) / "bundle"

        # 1. Create staging directory structure
        (tmp_root / "engines").mkdir(parents=True, mode=0o755)
        (tmp_root / "lib" / "engine-libraries").mkdir(parents=True, mode=0o755)
        (tmp_root / "share" / "licenses").mkdir(parents=True, mode=0o755)
        (tmp_root / "share" / "entropy").mkdir(parents=True, mode=0o755)

        # 2. Copy engines and set safe permissions
        engine_entries: Dict[str, Dict] = {}
        for kind in ENGINE_KINDS:
            src = engine_paths[kind]
            cfg = DEFAULT_ENGINE_CONFIG[kind]
            rel_path = cfg["dest_rel"]
            dst = tmp_root / rel_path
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)

            # Copy file contents (ensures regular file, never a symlink in dest)
            shutil.copyfile(src, dst, follow_symlinks=True)

            mode = 0o755 if cfg["executable"] else 0o644
            os.chmod(dst, mode)

            sha256_hash = compute_sha256(dst)
            version_str = versions.get(kind) or template_meta.get(kind, {}).get("version") or cfg["version"]
            license_str = template_meta.get(kind, {}).get("license") or cfg["license"]

            engine_entries[kind] = {
                "path": rel_path,
                "version": version_str,
                "sha256": sha256_hash,
                "license": license_str,
                "executable": cfg["executable"],
                "libraries": sorted(engine_dependencies[kind]),
            }

        # 3. Copy companion libraries and compute checksums
        libraries_entries: Dict[str, Dict] = {}
        for rel_dest in sorted(companion_libraries.keys()):
            soname, src = companion_libraries[rel_dest]
            dst = tmp_root / rel_dest
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)

            shutil.copyfile(src, dst, follow_symlinks=True)
            os.chmod(dst, 0o755)

            sha256_hash = compute_sha256(dst)
            # Determine library license
            lib_license = None
            if soname.startswith("libav") or soname.startswith("libsw") or soname.startswith("libpostproc"):
                lib_license = "LGPL-2.1-or-later"
            elif soname.startswith("libqpdf"):
                lib_license = "Apache-2.0"
            elif soname.startswith("libgs"):
                lib_license = "AGPL-3.0-or-later"

            libraries_entries[rel_dest] = {
                "sha256": sha256_hash,
                "license": lib_license,
            }

        # 4. Copy license files
        for src, rel_dest in license_copies:
            dst = tmp_root / rel_dest
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
            shutil.copyfile(src, dst, follow_symlinks=True)
            os.chmod(dst, 0o644)
        # 4b. Copy runtime resources such as Ghostscript Resource/iccprofiles.
        for src, rel_dest in resource_copies:
            dst = tmp_root / rel_dest
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
            shutil.copyfile(src, dst, follow_symlinks=False)
            os.chmod(dst, 0o644)


        # 5. Generate deterministic runtime manifest
        manifest_data = {
            "schema_version": 1,
            "engines": dict(sorted(engine_entries.items())),
            "libraries": dict(sorted(libraries_entries.items())),
        }

        manifest_path = tmp_root / "share" / "entropy" / "engine-manifest.json"
        manifest_json = json.dumps(manifest_data, indent=2, sort_keys=True) + "\n"
        with open(manifest_path, "w", encoding="utf-8") as f:
            f.write(manifest_json)
        os.chmod(manifest_path, 0o644)

        # 6. Normalize permissions, then atomically publish the fresh root.
        for root, dirs, files in os.walk(tmp_root):
            for directory in dirs:
                os.chmod(os.path.join(root, directory), 0o755)
            for filename in files:
                path = os.path.join(root, filename)
                current_mode = os.stat(path).st_mode
                os.chmod(path, 0o755 if current_mode & 0o100 else 0o644)
        os.replace(tmp_root, dest_dir)

    return dest_dir / "share" / "entropy" / "engine-manifest.json"


def parse_args(argv: Optional[List[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Stage Entropy engines, companion libraries, licenses, and manifest deterministically."
    )

    # Required destination root
    parser.add_argument(
        "--dest-dir",
        "--dest-root",
        "--dest",
        "-o",
        dest="dest_dir",
        required=True,
        help="Absolute path to target installation destination root (e.g. /opt/entropy).",
    )

    # Required engine binaries
    parser.add_argument(
        "--ffmpeg",
        required=True,
        help="Absolute path to private ffmpeg binary.",
    )
    parser.add_argument(
        "--ffprobe",
        required=True,
        help="Absolute path to private ffprobe binary.",
    )
    parser.add_argument(
        "--qpdf",
        required=True,
        help="Absolute path to private qpdf binary.",
    )
    parser.add_argument(
        "--gs",
        "--ghostscript",
        dest="gs",
        required=True,
        help="Absolute path to private Ghostscript (gs) binary.",
    )
    parser.add_argument(
        "--libpdfium",
        "--pdfium",
        dest="libpdfium",
        required=True,
        help="Absolute path to private libpdfium.so shared library.",
    )

    # Version overrides
    parser.add_argument("--ffmpeg-version", help="Version string for ffmpeg.")
    parser.add_argument("--ffprobe-version", help="Version string for ffprobe.")
    parser.add_argument("--qpdf-version", help="Version string for qpdf.")
    parser.add_argument("--gs-version", "--ghostscript-version", dest="gs_version", help="Version string for Ghostscript.")
    parser.add_argument("--pdfium-version", help="Version string for PDFium.")

    # Explicit license notices
    parser.add_argument("--ffmpeg-license", help="Absolute path to ffmpeg license file or directory.")
    parser.add_argument("--ffprobe-license", help="Absolute path to ffprobe license file or directory.")
    parser.add_argument("--qpdf-license", help="Absolute path to qpdf license file or directory.")
    parser.add_argument("--gs-license", "--ghostscript-license", dest="gs_license", help="Absolute path to Ghostscript license file or directory.")
    parser.add_argument("--pdfium-license", help="Absolute path to PDFium license file or directory.")
    parser.add_argument(
        "--ghostscript-resources",
        help=(
            "Absolute path to the staged Ghostscript share directory containing "
            "Resource/ and iccprofiles/."
        ),
    )
    parser.add_argument(
        "--license",
        action="append",
        metavar="COMPONENT=PATH",
        help="Explicit license path for a component (e.g. --license ffmpeg=/abs/path/LICENSE).",
    )
    parser.add_argument(
        "--license-dir",
        help="Absolute path to root directory containing per-component license folders.",
    )

    # Dependency overrides & manifest template
    parser.add_argument(
        "--allow-dependency",
        action="append",
        dest="allow_dependencies",
        help="Allow specific companion library soname or glob pattern (repeatable).",
    )
    parser.add_argument(
        "--template",
        help="Path to manifest.template.json for default versions and recognized dependencies.",
    )

    return parser.parse_args(argv)


def main(argv: Optional[List[str]] = None) -> int:
    try:
        args = parse_args(argv)

        # 1. Validate destination path
        dest_dir = validate_input_path(args.dest_dir, "Destination root", allow_dir=True) if os.path.exists(args.dest_dir) else Path(args.dest_dir)
        if not dest_dir.is_absolute():
            raise StageError(f"Destination root '{dest_dir}' must be an absolute path")

        # 2. Validate engine inputs
        engine_paths: Dict[str, Path] = {
            "ffmpeg": validate_input_path(args.ffmpeg, "ffmpeg binary"),
            "ffprobe": validate_input_path(args.ffprobe, "ffprobe binary"),
            "qpdf": validate_input_path(args.qpdf, "qpdf binary"),
            "ghostscript": validate_input_path(args.gs, "Ghostscript binary"),
            "pdfium": validate_input_path(args.libpdfium, "libpdfium library"),
        }

        # 3. Collect and validate licenses
        license_inputs: Dict[str, List[Path]] = defaultdict(list)
        if args.ffmpeg_license:
            license_inputs["ffmpeg"].append(validate_input_path(args.ffmpeg_license, "ffmpeg license", allow_dir=True))
        if args.ffprobe_license:
            license_inputs["ffprobe"].append(validate_input_path(args.ffprobe_license, "ffprobe license", allow_dir=True))
        if args.qpdf_license:
            license_inputs["qpdf"].append(validate_input_path(args.qpdf_license, "qpdf license", allow_dir=True))
        if args.gs_license:
            license_inputs["ghostscript"].append(validate_input_path(args.gs_license, "Ghostscript license", allow_dir=True))
        if args.pdfium_license:
            license_inputs["pdfium"].append(validate_input_path(args.pdfium_license, "PDFium license", allow_dir=True))

        if args.license:
            for item in args.license:
                if "=" not in item:
                    raise StageError(f"Invalid --license format '{item}'; expected COMPONENT=PATH")
                comp, lic_p = item.split("=", 1)
                comp = comp.strip()
                license_inputs[comp].append(validate_input_path(lic_p.strip(), f"{comp} license", allow_dir=True))

        if args.license_dir:
            lic_root = validate_input_path(args.license_dir, "Root license directory", allow_dir=True)
            for child in lic_root.iterdir():
                license_inputs[child.name].append(child)

        # 4. Collect versions
        versions: Dict[str, str] = {}
        if args.ffmpeg_version:
            versions["ffmpeg"] = args.ffmpeg_version
        if args.ffprobe_version:
            versions["ffprobe"] = args.ffprobe_version
        if args.qpdf_version:
            versions["qpdf"] = args.qpdf_version
        if args.gs_version:
            versions["ghostscript"] = args.gs_version
        if args.pdfium_version:
            versions["pdfium"] = args.pdfium_version
        resource_inputs: Dict[str, Path] = {}
        if args.ghostscript_resources:
            resource_inputs["ghostscript"] = validate_input_path(
                args.ghostscript_resources,
                "Ghostscript runtime resources",
                allow_dir=True,
            )


        # 5. Template path
        template_p = None
        if args.template:
            template_p = Path(args.template)
        else:
            default_t = Path(__file__).resolve().parents[1] / "packaging" / "engines" / "manifest.template.json"
            if default_t.is_file():
                template_p = default_t

        manifest_out = stage_engines(
            dest_dir=dest_dir,
            engine_paths=engine_paths,
            license_inputs=license_inputs,
            versions=versions,
            allow_dependencies=args.allow_dependencies,
            template_path=template_p,
            resource_inputs=resource_inputs,
        )

        print(f"Entropy engines successfully staged to: {dest_dir}")
        print(f"Manifest generated: {manifest_out}")
        return 0

    except StageError as err:
        print(f"staging error: {err}", file=sys.stderr)
        return 1
    except Exception as exc:
        print(f"unexpected staging error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
