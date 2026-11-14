#!/usr/bin/env python3
"""Stage bundled engines, companion libraries, plugins, licenses, fonts, and manifest deterministically.

Invariants:
- Engine inputs and destination directory must be absolute paths.
- Never search or discover engines via PATH.
- Exclude glibc, loader, and kernel runtime libraries as documented Ubuntu requirements.
- Reject missing files, symlinks, group/world-writable inputs, duplicate destination names,
  and unrecognized dependencies.
- Output transaction: safe staging into an isolated temporary directory before publication;
  unsafe or missing inputs fail before partial publication.
- Yields /engines, /lib, /share/licenses, /share/entropy/fonts, and deterministic /share/entropy/engine-manifest.json.
"""

from __future__ import annotations

import argparse
from collections import defaultdict
import ctypes
import errno
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
from typing import Dict, Iterable, List, NamedTuple, Optional, Set, Tuple

# Stable engine kinds and private destinations; provenance comes only from the template or explicit metadata.
ENGINE_KINDS = ("ffmpeg", "ffprobe", "qpdf", "ghostscript", "pdfium", "jpegtran", "libreoffice", "heif-dec", "heif-enc", "bsdtar")

DEFAULT_ENGINE_CONFIG = {
    "ffmpeg": {"dest_rel": "engines/ffmpeg", "executable": True},
    "ffprobe": {"dest_rel": "engines/ffprobe", "executable": True},
    "qpdf": {"dest_rel": "engines/qpdf", "executable": True},
    "ghostscript": {"dest_rel": "engines/gs", "executable": True},
    "pdfium": {"dest_rel": "lib/libpdfium.so", "executable": False},
    "jpegtran": {"dest_rel": "engines/jpegtran", "executable": True},
    "libreoffice": {"dest_rel": "engines/libreoffice/program/soffice.bin", "executable": True},
    "heif-dec": {"dest_rel": "engines/heif-dec", "executable": True},
    "heif-enc": {"dest_rel": "engines/heif-enc", "executable": True},
    "bsdtar": {"dest_rel": "engines/bsdtar", "executable": True},
}

PROVENANCE_FIELDS = ("version", "license", "source", "license_component")
MAX_MANIFEST_BYTES = 8 * 1024 * 1024
OFFICE_PREFIX = "engines/libreoffice"
OFFICE_PROGRAM = f"{OFFICE_PREFIX}/program"
FONT_SUFFIXES = (".ttf", ".ttc", ".otf", ".otc", ".woff", ".woff2", ".pfa", ".pfb")
# Modules loaded with dlopen() by a staged library, invisible to ldd. Each is resolved from the
# directory holding the triggering library's reviewed source and staged with its own closure.
# Found by tracing LibreOffice PDF export with LD_DEBUG=files in a clean Ubuntu container:
# NSS (pulled by libmergedlo) dlopens its softoken, which dlopens freebl.
DLOPEN_COMPANIONS = {
    "libnss3.so": ("libsoftokn3.so", "libfreeblpriv3.so"),
}

# Documented Ubuntu requirements: glibc, dynamic loader, and kernel runtime libraries.
DEFAULT_EXCLUDED_DEPENDENCIES = {
    "linux-vdso.so*",
    "linux-gate.so*",
    "ld-linux*.so*",
    "ld64.so*",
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
    "libarchive.so*",
    "libacl.so*",
    "liblz4.so*",
    "libicuuc.so*",
    "libicudata.so*",
    # Standard image format libraries
    "libjpeg.so*",
    "libopenjp2.so*",
    "libpng*.so*",
    "libtiff.so*",
    "libwebp.so*",
    "libheif.so*",
    "heif_dec_*.so",
    "heif_enc_*.so",
    "libde265.so*",
    "libx265.so*",
    "libaom.so*",
    "libsharpyuv.so*",
    "libnuma.so*",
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

RE_LDD_ARROW = re.compile(r"^\s*([^\s]+)\s+=>\s+(.+?)(?:\s+\(0x[0-9a-fA-F]+\))?\s*$")
RE_LDD_DIRECT = re.compile(r"^\s*([^\s]+)\s+\(0x[0-9a-fA-F]+\)\s*$")


class StageError(Exception):
    """Raised when staging validation or execution fails."""


def validate_input_path(path_str: str, description: str, allow_dir: bool = False) -> Path:
    """Validate that an input path is an absolute, non-symlink, existing, safe-permission file/dir."""
    if not path_str:
        raise StageError(f"Missing required path for {description}")

    if not os.path.isabs(path_str):
        raise StageError(
            f"{description} path '{path_str}' must be an absolute path. "
            f"Discovering engines via PATH is strictly prohibited."
        )

    p = Path(path_str)

    if p.is_symlink():
        raise StageError(f"{description} path '{path_str}' is a symlink; symlinks are rejected")

    if not p.exists():
        raise StageError(f"{description} path '{path_str}' does not exist")

    if allow_dir and p.is_dir():
        validate_directory_safety(p, description)
        return p

    if not p.is_file():
        raise StageError(f"{description} path '{path_str}' is not a regular file")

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
        raise StageError("ldd binary not found on host; cannot analyze dynamic dependencies")

    if proc.returncode != 0:
        combined_output = f"{proc.stdout} {proc.stderr}".lower()
        if "not a dynamic executable" in combined_output or "statically linked" in combined_output:
            return []
        raise StageError(
            f"ldd failed for '{binary_path}' (exit code {proc.returncode}): {proc.stderr.strip()}"
        )

    dependencies: List[Tuple[str, Optional[str]]] = []
    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line or line == "statically linked":
            continue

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


def is_elf_file(path: Path) -> bool:
    """Check if file starts with ELF magic bytes."""
    try:
        with open(path, "rb") as f:
            return f.read(4) == b"\x7fELF"
    except Exception:
        return False


class ElfDynamic(NamedTuple):
    soname: Optional[str]
    needed: List[str]
    rpath: List[str]
    runpath: List[str]


def elf_dynamic(path: Path) -> Optional[ElfDynamic]:
    """Read PT_DYNAMIC loader metadata without executing tools; None for static ELF."""
    with path.open("rb") as stream:
        size = os.fstat(stream.fileno()).st_size

        def read(offset: int, length: int) -> bytes:
            if offset < 0 or length < 0 or offset + length > size:
                raise StageError(f"Truncated or invalid ELF structure: '{path}'")
            stream.seek(offset)
            return stream.read(length)

        header = read(0, 64)
        if header[:6] != b"\x7fELF\x02\x01":
            raise StageError(f"Native input is not a little-endian ELF64 file: '{path}'")
        if struct.unpack_from("<H", header, 18)[0] != 62:
            raise StageError(f"Native input is not x86-64: '{path}'")
        offset = struct.unpack_from("<Q", header, 32)[0]
        entry_size, count = struct.unpack_from("<HH", header, 54)
        if entry_size < 56 or count == 0:
            raise StageError(f"Invalid ELF program headers: '{path}'")
        loads: List[Tuple[int, int, int]] = []
        dynamic: Optional[Tuple[int, int]] = None
        for index in range(count):
            kind, _, file_offset, address, _, file_size = struct.unpack(
                "<IIQQQQ", read(offset + entry_size * index, 40))
            if kind == 1:
                loads.append((address, file_offset, file_size))
            elif kind == 2:
                if dynamic is not None:
                    raise StageError(f"Multiple ELF dynamic segments: '{path}'")
                dynamic = (file_offset, file_size)
        if dynamic is None:
            return None
        entries: List[Tuple[int, int]] = []
        for tag, value in struct.iter_unpack("<qQ", read(dynamic[0], dynamic[1] - dynamic[1] % 16)):
            if tag == 0:
                break
            entries.append((tag, value))
        strtab = [value for tag, value in entries if tag == 5]
        strsz = [value for tag, value in entries if tag == 10]
        if len(strtab) != 1 or len(strsz) != 1:
            raise StageError(f"Invalid ELF dynamic string table: '{path}'")
        base = next((file_offset + strtab[0] - address for address, file_offset, file_size in loads
                     if address <= strtab[0] and strtab[0] + strsz[0] <= address + file_size), None)
        if base is None:
            raise StageError(f"Unmapped ELF dynamic string table: '{path}'")
        table = read(base, strsz[0])

    def text(value: int) -> str:
        end = table.find(b"\0", value)
        if end < 0:
            raise StageError(f"Unterminated ELF dynamic string: '{path}'")
        try:
            return table[value:end].decode("utf-8")
        except UnicodeDecodeError as error:
            raise StageError(f"Invalid ELF dynamic string in '{path}': {error}") from error

    sonames = [text(value) for tag, value in entries if tag == 14]
    if len(sonames) > 1:
        raise StageError(f"Multiple ELF SONAME entries: '{path}'")
    return ElfDynamic(
        soname=sonames[0] if sonames else None,
        needed=[text(value) for tag, value in entries if tag == 1],
        rpath=[text(value) for tag, value in entries if tag == 15],
        runpath=[text(value) for tag, value in entries if tag == 29],
    )


def apply_patchelf(binary_path: Path, rpath: str, patchelf_path: Optional[Path]) -> None:
    """Set a private DT_RPATH on a staged copy before hashing; DT_RPATH also confines transitive loading."""
    dynamic = elf_dynamic(binary_path)
    if dynamic is not None and dynamic.soname not in (None, binary_path.name):
        raise StageError(f"Staged ELF '{binary_path.name}' declares different SONAME '{dynamic.soname}'")
    if dynamic is None or not (dynamic.needed or dynamic.rpath or dynamic.runpath):
        return
    if not patchelf_path:
        raise StageError("patchelf binary path required (--patchelf) for ELF RPATH relocation")
    cmd = [str(patchelf_path), "--force-rpath", "--set-rpath", rpath, str(binary_path)]
    res = subprocess.run(cmd, capture_output=True, text=True, check=False,
                         env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"})
    if res.returncode != 0:
        raise StageError(f"patchelf relocation failed for '{binary_path}': {res.stderr.strip()}")
    patched = elf_dynamic(binary_path)
    if patched is None or patched.rpath != [rpath] or patched.runpath or patched.needed != dynamic.needed:
        raise StageError(f"patchelf did not produce the exact private loader path for '{binary_path}'")


def validated_target(path: Path, description: str) -> Path:
    """Materialize dependency SONAME links only after validating the regular target."""
    if not path.is_absolute():
        raise StageError(f"{description} must be absolute: '{path}'")
    try:
        resolved = path.resolve(strict=True)
    except (OSError, RuntimeError) as error:
        raise StageError(f"Cannot resolve {description} '{path}': {error}") from error
    if not resolved.is_file():
        raise StageError(f"{description} is not a regular file: '{resolved}'")
    if resolved.stat().st_mode & 0o022:
        raise StageError(f"{description} is writable by group/world: '{resolved}'")
    return resolved


def office_files(root: Path, approved_sources: List[Path]) -> Tuple[List[Tuple[Path, Path]], List[Path]]:
    """Materialize links only within the office tree or explicitly approved resource roots.

    Returns regular files and every directory (including empty ones) relative to `root`.
    """
    if not root.is_absolute() or root.is_symlink() or not root.is_dir():
        raise StageError(f"LibreOffice root must be an absolute non-symlink directory: '{root}'")
    root = root.resolve(strict=True)
    approved = [root]
    for source in approved_sources:
        if not source.is_absolute() or source.is_symlink() or not source.exists():
            raise StageError(f"Invalid approved LibreOffice resource source: '{source}'")
        approved.append(source.resolve(strict=True))
    files: List[Tuple[Path, Path]] = []
    directories: List[Path] = []

    def visit(source: Path, relative: Path, ancestors: Set[Path]) -> None:
        try:
            target = source.resolve(strict=True)
            info = target.stat()
        except (OSError, RuntimeError) as error:
            raise StageError(f"Invalid LibreOffice resource link '{source}': {error}") from error
        if not any(target == base or (base.is_dir() and target.is_relative_to(base)) for base in approved):
            raise StageError(f"LibreOffice link '{source}' escapes approved sources: '{target}'; "
                             "supply its reviewed root with --libreoffice-resource-source")
        if info.st_mode & 0o022:
            raise StageError(f"Unsafe LibreOffice resource permissions: '{target}'")
        if stat.S_ISDIR(info.st_mode):
            if target in ancestors:
                raise StageError(f"LibreOffice directory-link cycle: '{source}'")
            directories.append(relative)
            for child in sorted(target.iterdir()):
                visit(child, relative / child.name, ancestors | {target})
        elif stat.S_ISREG(info.st_mode):
            files.append((target, relative))
        else:
            raise StageError(f"Non-regular LibreOffice resource: '{source}'")

    visit(root, Path(), set())
    return files, directories


def is_office_bootstrap(destination: str) -> bool:
    """Bootstrap INI files live in program/ or are imported FHS configuration files."""
    path = Path(destination)
    return path.name.endswith("rc") and (
        path.parent == Path(OFFICE_PROGRAM) or path.is_relative_to(f"{OFFICE_PREFIX}/external"))


NATIVE_ONLY_SETTINGS = {
    # Native document conversion never loads host Java class paths or a host Python runtime.
    "fundamentalrc": ("URE_MORE_JAVA_CLASSPATH_URLS",),
    "pythonloader.unorc": ("PYTHONHOME", "PYTHONPATH"),
}


def native_only_config(text: str, name: str) -> str:
    """Clear host-runtime settings that the native-only office bundle must never consult."""
    for key in NATIVE_ONLY_SETTINGS.get(name, ()):
        text = re.sub(rf"(?m)^{key}=.*$", f"{key}=", text)
    if name == "fundamentalrc":
        text = text.replace(" dconf:*", "")
    return text


def office_host_references(text: str, name: str) -> List[str]:
    """Absolute file URLs still consulted after native-only bootstrap rewriting."""
    return re.findall(r"file://(/[^\s<>{}\"'$]*)", native_only_config(text, name))


def relocate_office_config(path: Path, relative: str, references: Dict[str, str]) -> None:
    """Rewrite bootstrap configuration before hashing; never consult host office configuration."""
    text = path.read_text(encoding="utf-8")
    parent = Path(relative).parent
    # Longest host prefix first so nested approved roots win over their ancestors.
    for host in sorted(references, key=len, reverse=True):
        private = "${ORIGIN}/" + os.path.relpath(references[host], parent)
        text = re.sub(re.escape(f"file://{host}") + r"(?=[/\s<>{}\"']|$)", lambda _: private, text,
                      flags=re.MULTILINE)
    text = native_only_config(text, path.name)
    if "file:///" in text:
        raise StageError(f"Unrelocated host reference in LibreOffice configuration '{relative}'")
    path.write_text(text, encoding="utf-8")


def publish_noreplace(source: Path, destination: Path) -> None:
    """Publish the complete root with Linux RENAME_NOREPLACE, including empty-dir races."""
    libc = ctypes.CDLL(None, use_errno=True)
    renameat2 = getattr(libc, "renameat2", None)
    if renameat2 is None:
        raise StageError("renameat2(RENAME_NOREPLACE) is required for safe publication")
    renameat2.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    renameat2.restype = ctypes.c_int
    if renameat2(-100, os.fsencode(source), -100, os.fsencode(destination), 1) != 0:
        error = ctypes.get_errno()
        if error == errno.EEXIST:
            raise StageError(f"Destination appeared during staging; refusing overwrite: '{destination}'")
        raise StageError(f"Cannot publish staged bundle without replacement: {os.strerror(error)}")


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
    heif_plugins_dir: Optional[Path] = None,
    explicit_libraries: Optional[Dict[str, Path]] = None,
    libreoffice_root: Optional[Path] = None,
    office_fonts_dir: Optional[Path] = None,
    liblangtag_data_dir: Optional[Path] = None,
    patchelf_path: Optional[Path] = None,
    libreoffice_resource_sources: Optional[List[Path]] = None,
    component_metadata: Optional[Dict[str, Dict]] = None,
) -> Path:
    """Orchestrate staging into destination directory with full safety checks and atomic publication."""
    if not dest_dir.is_absolute():
        raise StageError(f"Destination root '{dest_dir}' must be an absolute path")
    if dest_dir.is_symlink():
        raise StageError(f"Destination root '{dest_dir}' is a symlink; symlinks are rejected")
    if dest_dir.exists():
        raise StageError(f"Destination root '{dest_dir}' already exists; refusing to overwrite it")
    dest_dir.parent.mkdir(parents=True, exist_ok=True, mode=0o755)

    template_meta, template_recognized = load_template_metadata(template_path)

    recognized_set = set(DEFAULT_RECOGNIZED_DEPENDENCIES)
    recognized_set.update(template_recognized)
    if allow_dependencies:
        recognized_set.update(allow_dependencies)

    excluded_set = set(DEFAULT_EXCLUDED_DEPENDENCIES)

    destination_registry: Dict[str, Path] = {}

    def register_destination(rel_dest: str, src_path: Path) -> None:
        if Path(rel_dest).is_absolute() or ".." in Path(rel_dest).parts:
            raise StageError(f"Unsafe bundle destination: '{rel_dest}'")
        if rel_dest in destination_registry:
            existing_src = destination_registry[rel_dest]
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

    for kind, src_path in engine_paths.items():
        rel_dest = DEFAULT_ENGINE_CONFIG[kind]["dest_rel"]
        register_destination(rel_dest, src_path)

    engine_dependencies: Dict[str, List[str]] = {kind: [] for kind in engine_paths.keys()}
    companion_libraries: Dict[str, Tuple[str, Path]] = {}

    # Import office links before dependency discovery, preserving internal library identities.
    libreoffice_files: List[Tuple[Path, str, bool]] = []
    private_sources: Dict[Path, List[str]] = defaultdict(list)
    if libreoffice_root:
        if not office_fonts_dir:
            raise StageError("LibreOffice staging requires --office-fonts")
        office_tree, office_directories = office_files(libreoffice_root, libreoffice_resource_sources or [])
        for source, relative in office_tree:
            destination = f"engines/libreoffice/{relative}"
            register_destination(destination, source)
            native = is_elf_file(source)
            libreoffice_files.append((source, destination, native))
            if native:
                private_sources[source].append(destination)
        directories_to_create = [f"engines/libreoffice/{relative}" for relative in office_directories]
        office_references = {
            "/usr/lib/libreoffice": "engines/libreoffice",
            "/etc/libreoffice/registry": "engines/libreoffice/share/registry",
        }
        # Import absolute configuration references only from expressly approved source roots.
        pending_configs = list(libreoffice_files)
        imported_references: Set[str] = set()
        while pending_configs:
            source, destination, native = pending_configs.pop()
            if native or not is_office_bootstrap(destination):
                continue
            for host in office_host_references(source.read_text(encoding="utf-8"), source.name):
                host = host.rstrip("/")
                if any(host == known or host.startswith(known + "/") for known in office_references):
                    continue
                if host in imported_references:
                    continue
                imported_references.add(host)
                target = Path(host)
                approved = [path.resolve(strict=True) for path in (libreoffice_resource_sources or [])]
                try:
                    resolved = target.resolve(strict=True)
                except (OSError, RuntimeError) as error:
                    raise StageError(f"Office configuration references missing '{host}': {error}") from error
                if not any(resolved == base or (base.is_dir() and resolved.is_relative_to(base))
                           for base in approved):
                    raise StageError(f"Office configuration references '{host}'; approve its reviewed "
                                     "source with --libreoffice-resource-source")
                private = f"engines/libreoffice/external/{target.relative_to('/')}"
                office_references[host] = private
                if resolved.is_dir():
                    imported, imported_directories = office_files(target, libreoffice_resource_sources or [])
                    directories_to_create.extend(str(Path(private) / relative) for relative in imported_directories)
                else:
                    imported = [(validated_target(target, "office configuration resource"), Path())]
                for imported_source, imported_relative in imported:
                    imported_dest = str(Path(private) / imported_relative)
                    register_destination(imported_dest, imported_source)
                    imported_native = is_elf_file(imported_source)
                    entry = (imported_source, imported_dest, imported_native)
                    libreoffice_files.append(entry)
                    pending_configs.append(entry)
                    if imported_native:
                        private_sources[imported_source].append(imported_dest)
        mandatory = ("program/soffice.bin", "program/fundamentalrc", "program/bootstraprc",
                     "program/unorc", "program/sofficerc", "program/services.rdb", "program/types.rdb")
        for relative in mandatory:
            if f"engines/libreoffice/{relative}" not in destination_registry:
                raise StageError(f"Missing mandatory LibreOffice resource: '{relative}'")
        if not any(name.startswith("engines/libreoffice/share/registry/")
                   and name.endswith((".xcd", ".xcu")) for name in destination_registry):
            raise StageError("LibreOffice registry resources are missing")
    elif "libreoffice" in engine_paths:
        raise StageError("LibreOffice engine requires its complete runtime root")

    for kind, source in engine_paths.items():
        source = validated_target(source, f"{kind} engine")
        if not is_elf_file(source):
            raise StageError(f"Engine '{kind}' is not ELF")
        private_sources[source].append(DEFAULT_ENGINE_CONFIG[kind]["dest_rel"])

    def collect_dependencies(seeds: List[Path]) -> List[str]:
        pending = list(seeds)
        visited: Set[Path] = set()
        required: Set[str] = set()
        while pending:
            current = validated_target(pending.pop(), "native dependency source")
            if current in visited:
                continue
            visited.add(current)
            if elf_dynamic(current) is None:
                continue
            for soname, target in run_ldd(current):
                if is_system_runtime(soname, target, excluded_set):
                    continue
                if not soname or "/" in soname or not target:
                    raise StageError(f"Invalid dependency '{soname}' required by '{current}'")
                source = validated_target(Path(target), f"dependency {soname}")
                internal = private_sources.get(source, [])
                matching = [name for name in internal if Path(name).name == soname]
                if matching:
                    destination = sorted(set(matching))[0]
                else:
                    if not is_recognized_dependency(soname, target, recognized_set):
                        raise StageError(f"Unrecognized dependency '{soname}' required by '{current}'; "
                                         "review it and supply --allow-dependency")
                    destination = f"lib/engine-libraries/{soname}"
                    register_destination(destination, source)
                    companion_libraries[destination] = (soname, source)
                required.add(destination)
                pending.append(source)
                for module in DLOPEN_COMPANIONS.get(soname, ()):
                    module_destination = f"lib/engine-libraries/{module}"
                    if module_destination in companion_libraries:
                        continue
                    module_source = validated_target(source.parent / module, f"dlopen module {module} of {soname}")
                    if not is_elf_file(module_source):
                        raise StageError(f"dlopen module '{module_source}' of '{soname}' is not ELF")
                    register_destination(module_destination, module_source)
                    companion_libraries[module_destination] = (module, module_source)
                    required.add(module_destination)
                    pending.append(module_source)
        return sorted(required)

    for soname, source in (explicit_libraries or {}).items():
        if not soname or "/" in soname:
            raise StageError(f"Invalid explicit library SONAME '{soname}'")
        source = validated_target(source, soname)
        if not is_elf_file(source):
            raise StageError(f"Explicit library '{source}' is not ELF")
        destination = f"lib/engine-libraries/{soname}"
        register_destination(destination, source)
        companion_libraries[destination] = (soname, source)
        collect_dependencies([source])

    for kind, source in engine_paths.items():
        engine_dependencies[kind] = collect_dependencies([source])

    heif_plugin_copies: List[Tuple[Path, str, str]] = []
    if heif_plugins_dir:
        validate_directory_safety(heif_plugins_dir, "HEIF plugins")
        for source in sorted(heif_plugins_dir.rglob("*")):
            if source.is_file() and source.name.endswith(".so"):
                if not is_elf_file(source):
                    raise StageError(f"HEIF plugin is not ELF: '{source}'")
                destination = f"lib/heif/plugins/{source.name}"
                register_destination(destination, source)
                heif_plugin_copies.append((source, destination, source.name))
                required = collect_dependencies([source])
                for kind in ("heif-dec", "heif-enc"):
                    if kind in engine_dependencies:
                        engine_dependencies[kind] = sorted(set(engine_dependencies[kind] + required + [destination]))
        if not heif_plugin_copies:
            raise StageError("Supplied HEIF plugin directory contains no ELF plugins")
    if any(kind in engine_paths for kind in ("heif-dec", "heif-enc")) and not heif_plugin_copies:
        raise StageError("HEIF engines require explicitly supplied --heif-plugins")

    # Dynamically loaded modules have dependencies not reachable from soffice.bin.
    if libreoffice_root:
        required = collect_dependencies([source for source, _, native in libreoffice_files if native])
        engine_dependencies["libreoffice"] = sorted(set(
            required + [destination for _, destination, native in libreoffice_files
                        if native and destination != DEFAULT_ENGINE_CONFIG["libreoffice"]["dest_rel"]]
        ))
        # liblangtag reads its subtag registry from a compiled-in host path unless LibreOffice
        # points it at $BRAND_BASE_DIR/share/liblangtag, which it does when that directory exists.
        if any(Path(name).name.startswith("liblangtag.so") for name in required):
            if not liblangtag_data_dir:
                raise StageError("LibreOffice links liblangtag; supply its data with --liblangtag-data")
            langtag_tree, langtag_directories = office_files(liblangtag_data_dir, [])
            if not any(relative == Path("language-subtag-registry.xml") for _, relative in langtag_tree):
                raise StageError("liblangtag data lacks language-subtag-registry.xml")
            langtag_prefix = "engines/libreoffice/share/liblangtag"
            directories_to_create.append(langtag_prefix)
            directories_to_create.extend(f"{langtag_prefix}/{relative}" for relative in langtag_directories)
            for source, relative in langtag_tree:
                if is_elf_file(source):
                    raise StageError(f"liblangtag data contains native code: '{source}'")
                destination = f"{langtag_prefix}/{relative}"
                register_destination(destination, source)
                libreoffice_files.append((source, destination, False))

    def private_rpath(relative: str) -> str:
        parent = Path(relative).parent
        directories = [parent, Path("lib/engine-libraries")]
        if libreoffice_root:
            directories.append(Path("engines/libreoffice/program"))
        entries = []
        for directory in directories:
            suffix = os.path.relpath(directory, parent)
            entry = "$ORIGIN" if suffix == "." else f"$ORIGIN/{suffix}"
            if entry not in entries:
                entries.append(entry)
        return ":".join(entries)

    # Mandatory Ghostscript resource check if Ghostscript is staged
    if "ghostscript" in engine_paths:
        gs_res_dir = (resource_inputs or {}).get("ghostscript")
        if not gs_res_dir:
            raise StageError("Ghostscript engine staging requires mandatory --ghostscript-resources")
        gs_init_ps = gs_res_dir / "Resource" / "Init" / "gs_init.ps"
        if not gs_init_ps.is_file():
            raise StageError(f"Mandatory Ghostscript initialization file missing: '{gs_init_ps}'")
        has_font = any((gs_res_dir / "Resource" / "Font").rglob("*")) or any((gs_res_dir / "Resource" / "CMap").rglob("*"))
        if not has_font:
            raise StageError("Mandatory Ghostscript fonts under Resource/Font or Resource/CMap are missing")
        has_icc = any((gs_res_dir / "iccprofiles").rglob("*"))
        if not has_icc:
            raise StageError("Mandatory Ghostscript ICC profiles under iccprofiles/ are missing")

    # Verify licenses
    license_copies: List[Tuple[Path, str]] = []
    for comp, lic_list in license_inputs.items():
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.+-]*", comp):
            raise StageError(f"Invalid license component name '{comp}'")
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

    # Process office fonts and generate fonts.conf under share/entropy/fonts/
    font_copies: List[Tuple[Path, str]] = []
    if office_fonts_dir:
        for root, _, files in os.walk(office_fonts_dir):
            root_path = Path(root)
            for f in files:
                if f.lower().endswith((".ttf", ".ttc", ".otf", ".otc", ".woff", ".woff2", ".pfa", ".pfb")):
                    font_src = root_path / f
                    if font_src.is_symlink() or not font_src.is_file():
                        raise StageError(f"Invalid font file: '{font_src}'")
                    rel_dest = f"share/entropy/fonts/{f}"
                    register_destination(rel_dest, font_src)
                    font_copies.append((font_src, rel_dest))
        if not font_copies:
            raise StageError("Office fonts input contains no supported font files")
        register_destination("share/entropy/fonts/fonts.conf", office_fonts_dir / "fonts.conf")

    supplied_metadata = component_metadata or {}

    def provenance(key: str, component: Optional[str] = None) -> Dict:
        name = component or Path(key).name
        metadata = dict(template_meta.get(name, {})) if name in engine_paths else {}
        metadata.update(supplied_metadata.get(name, {}))
        metadata.update(supplied_metadata.get(key, {}))
        version = versions.get(name) or metadata.get("version")
        license_id = metadata.get("license")
        source = metadata.get("source")
        if not isinstance(version, str) or not version.strip():
            raise StageError(f"Missing explicit version metadata for '{key}'")
        if (not isinstance(license_id, str) or not license_id.strip()
                or not re.fullmatch(r"[A-Za-z0-9.()+ -]+", license_id)
                or license_id in {"UNKNOWN", "NOASSERTION", "NONE"}):
            raise StageError(f"Missing/invalid SPDX license expression for '{key}'")
        if not isinstance(source, str) or not source.strip():
            raise StageError(f"Missing reviewed source provenance for '{key}'")
        license_component = metadata.get("license_component", name)
        if not isinstance(license_component, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.+-]*", license_component):
            raise StageError(f"Invalid license component for '{key}'")
        evidence = {relative: compute_sha256(path) for path, relative in license_copies
                    if relative.startswith(f"share/licenses/{license_component}/") and path.stat().st_size}
        if not evidence:
            raise StageError(f"Missing nonempty license evidence for '{key}'; supply --license {license_component}=PATH")
        return {"version": version, "license": license_id, "source": source, "license_files": evidence}

    # Require actual per-library provenance; office-bundled third parties are not all MPL/LGPL.
    native_metadata: Dict[str, Dict] = {}
    for kind in engine_paths:
        native_metadata[DEFAULT_ENGINE_CONFIG[kind]["dest_rel"]] = provenance(
            DEFAULT_ENGINE_CONFIG[kind]["dest_rel"], kind)
    for relative, (soname, _) in companion_libraries.items():
        component = "libheif" if soname.startswith("libheif.so.") else (
            "libarchive" if soname.startswith("libarchive.so.") else soname)
        native_metadata[relative] = provenance(relative, component)
    for _, relative, _ in heif_plugin_copies:
        native_metadata[relative] = provenance(relative)
    office_engine = DEFAULT_ENGINE_CONFIG["libreoffice"]["dest_rel"]
    for _, relative, native in libreoffice_files:
        if not native or relative in native_metadata:
            continue
        explicit = relative in supplied_metadata or Path(relative).name in supplied_metadata
        if relative.startswith(f"{OFFICE_PREFIX}/external/") or explicit:
            native_metadata[relative] = provenance(relative)
        else:
            # Modules built as part of the supplied LibreOffice runtime share its explicit provenance.
            native_metadata[relative] = dict(native_metadata[office_engine])
    if font_copies:
        fonts_metadata = provenance("office-fonts", "office-fonts")

    # Execute staging in an isolated temporary directory
    with tempfile.TemporaryDirectory(prefix=".entropy-stage-", dir=dest_dir.parent) as tmp_dir_str:
        tmp_root = Path(tmp_dir_str) / "bundle"
        tmp_root.mkdir()
        # Explicit chmod: mkdir modes are umask-filtered and the runtime rejects group-writable roots.
        os.chmod(tmp_root, 0o755)

        # 1. Create staging directory structure
        (tmp_root / "engines").mkdir(parents=True, mode=0o755)
        (tmp_root / "lib" / "engine-libraries").mkdir(parents=True, mode=0o755)
        if heif_plugin_copies:
            (tmp_root / "lib" / "heif" / "plugins").mkdir(parents=True, mode=0o755)
        (tmp_root / "share" / "licenses").mkdir(parents=True, mode=0o755)
        (tmp_root / "share" / "entropy").mkdir(parents=True, mode=0o755)
        if font_copies:
            (tmp_root / "share" / "entropy" / "fonts").mkdir(mode=0o755)

        # 2. Copy engines and set safe permissions + patchelf RPATH relocation on copies
        engine_entries: Dict[str, Dict] = {}
        for kind, src in engine_paths.items():
            cfg = DEFAULT_ENGINE_CONFIG[kind]
            rel_path = cfg["dest_rel"]
            dst = tmp_root / rel_path
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)

            shutil.copyfile(src, dst, follow_symlinks=False)

            mode = 0o755 if cfg["executable"] else 0o644
            os.chmod(dst, mode)

            apply_patchelf(dst, private_rpath(rel_path), patchelf_path)

            sha256_hash = compute_sha256(dst)

            engine_entries[kind] = {
                "path": rel_path,
                **native_metadata[rel_path],
                "sha256": sha256_hash,
                "executable": cfg["executable"],
                "libraries": sorted(engine_dependencies.get(kind, [])),
            }

        # 3. Copy companion libraries, apply patchelf, and compute checksums
        libraries_entries: Dict[str, Dict] = {}
        for rel_dest in sorted(companion_libraries.keys()):
            soname, src = companion_libraries[rel_dest]
            dst = tmp_root / rel_dest
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)

            shutil.copyfile(src, dst, follow_symlinks=False)
            os.chmod(dst, 0o755)

            apply_patchelf(dst, private_rpath(rel_dest), patchelf_path)

            libraries_entries[rel_dest] = {
                **native_metadata[rel_dest],
                "sha256": compute_sha256(dst),
            }

        # 3b. Copy HEIF plugins, apply patchelf
        for src, rel_dest, soname in heif_plugin_copies:
            dst = tmp_root / rel_dest
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
            shutil.copyfile(src, dst, follow_symlinks=False)
            os.chmod(dst, 0o755)
            apply_patchelf(dst, private_rpath(rel_dest), patchelf_path)
            libraries_entries[rel_dest] = {
                **native_metadata[rel_dest],
                "sha256": compute_sha256(dst),
            }

        # 3c. Copy LibreOffice files
        resources_entries: Dict[str, Dict] = {}
        if libreoffice_root:
            for directory in directories_to_create:
                (tmp_root / directory).mkdir(parents=True, exist_ok=True, mode=0o755)
            for src, rel_dest, is_elf in libreoffice_files:
                dst = tmp_root / rel_dest
                if rel_dest == office_engine:
                    continue # already handled in engines
                dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
                shutil.copyfile(src, dst, follow_symlinks=False)
                is_exec = bool(src.stat().st_mode & 0o111)
                os.chmod(dst, 0o755 if is_exec else 0o644)

                if is_elf:
                    apply_patchelf(dst, private_rpath(rel_dest), patchelf_path)
                elif is_office_bootstrap(rel_dest):
                    relocate_office_config(dst, rel_dest, office_references)

                sha256_hash = compute_sha256(dst)

                if is_elf:
                    libraries_entries[rel_dest] = {
                        **native_metadata[rel_dest],
                        "sha256": sha256_hash,
                    }
                else:
                    resources_entries[rel_dest] = {
                        "sha256": sha256_hash,
                    }

        # 4. Copy license files
        for src, rel_dest in license_copies:
            dst = tmp_root / rel_dest
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
            shutil.copyfile(src, dst, follow_symlinks=False)
            os.chmod(dst, 0o644)

        # 4b. Copy runtime resources (Ghostscript, etc.)
        for src, rel_dest in resource_copies:
            dst = tmp_root / rel_dest
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
            shutil.copyfile(src, dst, follow_symlinks=False)
            os.chmod(dst, 0o644)
            sha256_hash = compute_sha256(dst)
            resources_entries[rel_dest] = {
                "sha256": sha256_hash,
            }

        # 4c. Copy office fonts and generate standalone fonts.conf under share/entropy/fonts/
        for src, rel_dest in font_copies:
            dst = tmp_root / rel_dest
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
            shutil.copyfile(src, dst, follow_symlinks=False)
            os.chmod(dst, 0o644)
            sha256_hash = compute_sha256(dst)
            resources_entries[rel_dest] = {
                **fonts_metadata,
                "sha256": sha256_hash,
            }

        if font_copies:
            fonts_conf_path = tmp_root / "share" / "entropy" / "fonts" / "fonts.conf"
            fonts_conf_content = (
                '<?xml version="1.0"?>\n'
                '<fontconfig>\n'
                '  <dir prefix="relative">.</dir>\n'
                '  <cachedir prefix="xdg">fontconfig</cachedir>\n'
                '</fontconfig>\n'
            )
            fonts_conf_path.write_text(fonts_conf_content, encoding="utf-8")
            os.chmod(fonts_conf_path, 0o644)
            conf_rel = "share/entropy/fonts/fonts.conf"
            resources_entries[conf_rel] = {
                "sha256": compute_sha256(fonts_conf_path),
            }

        # 5. Generate deterministic runtime manifest
        manifest_data = {
            "schema_version": 1,
            "engines": dict(sorted(engine_entries.items())),
            "libraries": dict(sorted(libraries_entries.items())),
            "resources": dict(sorted(resources_entries.items())),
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
        publish_noreplace(tmp_root, dest_dir)

    return dest_dir / "share" / "entropy" / "engine-manifest.json"


def parse_args(argv: Optional[List[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Stage Entropy engines, companion libraries, plugins, licenses, fonts, and manifest deterministically."
    )

    parser.add_argument(
        "--dest-dir",
        "--dest-root",
        "--dest",
        "-o",
        dest="dest_dir",
        required=True,
        help="Absolute path to target installation destination root.",
    )

    parser.add_argument("--ffmpeg", required=True, help="Absolute path to private ffmpeg binary.")
    parser.add_argument("--ffprobe", required=True, help="Absolute path to private ffprobe binary.")
    parser.add_argument("--qpdf", required=True, help="Absolute path to private qpdf binary.")
    parser.add_argument("--gs", "--ghostscript", dest="gs", required=True, help="Absolute path to private Ghostscript binary.")
    parser.add_argument("--libpdfium", "--pdfium", dest="libpdfium", required=True, help="Absolute path to private libpdfium.so library.")
    parser.add_argument("--jpegtran", help="Absolute path to private jpegtran binary.")
    parser.add_argument("--heif-dec", help="Absolute path to private heif-dec binary.")
    parser.add_argument("--heif-enc", help="Absolute path to private heif-enc binary.")
    parser.add_argument("--bsdtar", help="Absolute path to private bsdtar binary.")

    parser.add_argument("--libheif", help="Absolute path to private libheif.so shared library.")
    parser.add_argument("--libarchive", help="Absolute path to private libarchive.so shared library.")
    parser.add_argument("--libreoffice-root", help="Absolute path to LibreOffice runtime root.")
    parser.add_argument("--office-fonts", help="Absolute path to directory containing Noto fonts for office rendering.")
    parser.add_argument("--liblangtag-data", help="Absolute path to liblangtag data (language-subtag-registry.xml) "
                                                  "for LibreOffice; staged under engines/libreoffice/share/liblangtag.")
    parser.add_argument("--patchelf", help="Absolute path to patchelf utility binary.")
    parser.add_argument("--libreoffice-resource-source", action="append", default=[], metavar="PATH",
                        help="Explicit reviewed file/directory permitted as an external office link/configuration source.")
    parser.add_argument("--component-metadata", metavar="JSON",
                        help="Absolute JSON object keyed by engine/component/SONAME or bundle path; entries require "
                             "version, SPDX license, source, and optional license_component matching --license evidence.")

    # Version overrides
    parser.add_argument("--ffmpeg-version", help="Version string for ffmpeg.")
    parser.add_argument("--ffprobe-version", help="Version string for ffprobe.")
    parser.add_argument("--qpdf-version", help="Version string for qpdf.")
    parser.add_argument("--gs-version", "--ghostscript-version", dest="gs_version", help="Version string for Ghostscript.")
    parser.add_argument("--pdfium-version", help="Version string for PDFium.")
    parser.add_argument("--jpegtran-version", help="Version string for jpegtran.")
    parser.add_argument("--libheif-version", help="Version string for libheif.")
    parser.add_argument("--libarchive-version", help="Version string for libarchive.")
    parser.add_argument("--libreoffice-version", help="Version string for LibreOffice.")
    parser.add_argument("--heif-dec-version", help="Version string for heif-dec.")
    parser.add_argument("--heif-enc-version", help="Version string for heif-enc.")
    parser.add_argument("--bsdtar-version", help="Version string for bsdtar.")

    # License overrides
    parser.add_argument("--ffmpeg-license", help="Absolute path to ffmpeg license.")
    parser.add_argument("--ffprobe-license", help="Absolute path to ffprobe license.")
    parser.add_argument("--qpdf-license", help="Absolute path to qpdf license.")
    parser.add_argument("--gs-license", "--ghostscript-license", dest="gs_license", help="Absolute path to Ghostscript license.")
    parser.add_argument("--pdfium-license", help="Absolute path to PDFium license.")
    parser.add_argument("--jpegtran-license", help="Absolute path to jpegtran license.")
    parser.add_argument("--libheif-license", help="Absolute path to libheif license.")
    parser.add_argument("--libarchive-license", help="Absolute path to libarchive license.")
    parser.add_argument("--libreoffice-license", help="Absolute path to LibreOffice license.")
    parser.add_argument("--heif-dec-license", help="Absolute path to heif-dec license.")
    parser.add_argument("--heif-enc-license", help="Absolute path to heif-enc license.")
    parser.add_argument("--bsdtar-license", help="Absolute path to bsdtar license.")

    parser.add_argument(
        "--ghostscript-resources",
        help="Absolute path to staged Ghostscript share directory containing Resource/ and iccprofiles/.",
    )
    parser.add_argument(
        "--heif-plugins",
        help="Absolute path to directory containing libheif codec plugins.",
    )
    parser.add_argument(
        "--license",
        action="append",
        metavar="COMPONENT=PATH",
        help="Explicit license path for a component.",
    )
    parser.add_argument(
        "--license-dir",
        help="Absolute path to root directory containing per-component license folders.",
    )
    parser.add_argument(
        "--allow-dependency",
        action="append",
        dest="allow_dependencies",
        help="Allow specific companion library soname or glob pattern.",
    )
    parser.add_argument(
        "--template",
        help="Path to manifest.template.json for default versions and recognized dependencies.",
    )

    return parser.parse_args(argv)


def main(argv: Optional[List[str]] = None) -> int:
    try:
        args = parse_args(argv)

        dest_dir = validate_input_path(args.dest_dir, "Destination root", allow_dir=True) if os.path.exists(args.dest_dir) else Path(args.dest_dir)
        if not dest_dir.is_absolute():
            raise StageError(f"Destination root '{dest_dir}' must be an absolute path")

        engine_paths: Dict[str, Path] = {
            "ffmpeg": validate_input_path(args.ffmpeg, "ffmpeg binary"),
            "ffprobe": validate_input_path(args.ffprobe, "ffprobe binary"),
            "qpdf": validate_input_path(args.qpdf, "qpdf binary"),
            "ghostscript": validate_input_path(args.gs, "Ghostscript binary"),
            "pdfium": validate_input_path(args.libpdfium, "libpdfium library"),
        }
        if args.jpegtran:
            engine_paths["jpegtran"] = validate_input_path(args.jpegtran, "jpegtran binary")
        if args.libreoffice_root:
            soffice_bin = Path(args.libreoffice_root) / "program" / "soffice.bin"
            if not soffice_bin.is_file():
                raise StageError(f"LibreOffice root missing mandatory binary: '{soffice_bin}'")
            engine_paths["libreoffice"] = validate_input_path(str(soffice_bin), "LibreOffice soffice.bin")
        if args.heif_dec:
            engine_paths["heif-dec"] = validate_input_path(args.heif_dec, "heif-dec binary")
        if args.heif_enc:
            engine_paths["heif-enc"] = validate_input_path(args.heif_enc, "heif-enc binary")
        if args.bsdtar:
            engine_paths["bsdtar"] = validate_input_path(args.bsdtar, "bsdtar binary")

        explicit_libraries: Dict[str, Path] = {}
        if args.libheif:
            explicit_libraries["libheif.so.1"] = validated_target(Path(args.libheif), "libheif library")
        if args.libarchive:
            explicit_libraries["libarchive.so.13"] = validated_target(Path(args.libarchive), "libarchive library")

        patchelf_path = None
        if args.patchelf:
            patchelf_path = validate_input_path(args.patchelf, "patchelf binary")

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
        if args.jpegtran_license:
            license_inputs["jpegtran"].append(validate_input_path(args.jpegtran_license, "jpegtran license", allow_dir=True))
        if args.libheif_license:
            license_inputs["libheif"].append(validate_input_path(args.libheif_license, "libheif license", allow_dir=True))
        if args.libarchive_license:
            license_inputs["libarchive"].append(validate_input_path(args.libarchive_license, "libarchive license", allow_dir=True))
        if args.libreoffice_license:
            license_inputs["libreoffice"].append(validate_input_path(args.libreoffice_license, "LibreOffice license", allow_dir=True))
        if args.heif_dec_license:
            license_inputs["heif-dec"].append(validate_input_path(args.heif_dec_license, "heif-dec license", allow_dir=True))
        if args.heif_enc_license:
            license_inputs["heif-enc"].append(validate_input_path(args.heif_enc_license, "heif-enc license", allow_dir=True))
        if args.bsdtar_license:
            license_inputs["bsdtar"].append(validate_input_path(args.bsdtar_license, "bsdtar license", allow_dir=True))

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
        if args.jpegtran_version:
            versions["jpegtran"] = args.jpegtran_version
        if args.libheif_version:
            versions["libheif"] = args.libheif_version
        if args.libarchive_version:
            versions["libarchive"] = args.libarchive_version
        if args.libreoffice_version:
            versions["libreoffice"] = args.libreoffice_version
        if args.heif_dec_version:
            versions["heif-dec"] = args.heif_dec_version
        if args.heif_enc_version:
            versions["heif-enc"] = args.heif_enc_version
        if args.bsdtar_version:
            versions["bsdtar"] = args.bsdtar_version


        resource_inputs: Dict[str, Path] = {}
        if args.ghostscript_resources:
            resource_inputs["ghostscript"] = validate_input_path(
                args.ghostscript_resources,
                "Ghostscript runtime resources",
                allow_dir=True,
            )

        heif_plugins_dir = None
        if args.heif_plugins:
            heif_plugins_dir = validate_input_path(
                args.heif_plugins,
                "HEIF plugins directory",
                allow_dir=True,
            )

        libreoffice_root = None
        if args.libreoffice_root:
            # The office importer validates and materializes approved links itself.
            libreoffice_root = Path(args.libreoffice_root)

        office_fonts_dir = None
        if args.office_fonts:
            office_fonts_dir = validate_input_path(args.office_fonts, "Office fonts directory", allow_dir=True)
        liblangtag_data_dir = None
        if args.liblangtag_data:
            liblangtag_data_dir = validate_input_path(args.liblangtag_data, "liblangtag data directory", allow_dir=True)

        component_metadata = {}
        if args.component_metadata:
            metadata_path = validate_input_path(args.component_metadata, "Component provenance metadata")
            with metadata_path.open(encoding="utf-8") as stream:
                component_metadata = json.load(stream)
            if (not isinstance(component_metadata, dict)
                    or any(not isinstance(key, str) or not isinstance(value, dict)
                           for key, value in component_metadata.items())):
                raise StageError("Component metadata must be a JSON object of named metadata objects")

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
            heif_plugins_dir=heif_plugins_dir,
            explicit_libraries=explicit_libraries,
            libreoffice_root=libreoffice_root,
            office_fonts_dir=office_fonts_dir,
            liblangtag_data_dir=liblangtag_data_dir,
            patchelf_path=patchelf_path,
            libreoffice_resource_sources=[Path(path) for path in args.libreoffice_resource_source],
            component_metadata=component_metadata,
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
