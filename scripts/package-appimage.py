#!/usr/bin/env python3
"""Package Entropy into an AppDir and optional reproducible AppImage.

Self-contained packaging pipeline for Ubuntu 24.04:
- Transactionally builds an AppDir layout.
- Bundles release binary, engine closure, AppRun, desktop entry, and SVG icon.
- Gathers GTK4 / Libadwaita shared library closure while excluding glibc and the loader.
- Bundles required GSettings schemas, GDK-Pixbuf loaders, and GIO modules.
- Rewrites absolute cache paths (e.g. gdk-pixbuf loaders.cache).
- Rejects staged links and special entries before copying any engine content.
- Validates symlink-free and permission safety, manifest integrity, rpaths/closure,
  and executes an offline smoke test with PATH empty.
- Reproducibly creates and validates AppImage, then publishes without clobbering.
- Never downloads or discovers processing engines from host PATH.
"""

from __future__ import annotations

import argparse
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from typing import Dict, Iterable, List, Optional, Set, Tuple

# Stable defaults
DEFAULT_APP_ID = "io.entropy.Entropy"
DEFAULT_APP_NAME = "Entropy"
DEFAULT_BINARY_NAME = "entropy"
DEFAULT_SOURCE_DATE_EPOCH = int(os.environ.get("SOURCE_DATE_EPOCH", 1700000000))

# Required engine kinds in manifest
REQUIRED_ENGINE_KINDS = ("ffmpeg", "ffprobe", "qpdf", "ghostscript", "pdfium")
MAX_MANIFEST_BYTES = 8 * 1024 * 1024
RESOURCE_PREFIXES = ("share/ghostscript/", "engines/libreoffice/", "share/entropy/fonts/")
PRIVATE_RUNTIME_TREES = (
    "lib/engine-libraries", "lib/heif/plugins", "share/ghostscript",
    "engines/libreoffice", "share/entropy/fonts",
)
# GTK/libadwaita desktop runtime closure. Kept outside usr/lib because EngineBundle treats
# usr/lib (libpdfium's $ORIGIN search path) as a private, fully manifest-verified directory.
RUNTIME_LIB = Path("usr") / "runtime" / "lib"
OFFICE_REQUIRED_RESOURCES = tuple(
    f"engines/libreoffice/program/{name}"
    for name in ("fundamentalrc", "unorc", "bootstraprc", "sofficerc", "services.rdb", "types.rdb")
)
FONT_SUFFIXES = {".ttf", ".ttc", ".otf", ".otc", ".woff", ".woff2", ".pfa", ".pfb"}
ENGINE_SMOKE_ARGUMENTS = {
    "ffmpeg": ["-version"],
    "ffprobe": ["-version"],
    "qpdf": ["--version"],
    "ghostscript": ["--version"],
    "jpegtran": ["-version"],
    "heif-dec": ["-v"],
    "heif-enc": ["-v"],
    "bsdtar": ["--version"],
    "libreoffice": ["--version"],
}

# Documented Ubuntu requirements: glibc, dynamic loader, and kernel runtime libraries.
# These must NOT be collected or bundled into private library paths.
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

RE_LDD_ARROW = re.compile(r"^\s*([^\s]+)\s+=>\s+(.+?)(?:\s+\(0x[0-9a-fA-F]+\))?\s*$")
RE_LDD_DIRECT = re.compile(r"^\s*([^\s]+)\s+\(0x[0-9a-fA-F]+\)\s*$")
RE_READELF_NEEDED = re.compile(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]")
RE_READELF_RPATH = re.compile(r"\((?:RPATH|RUNPATH)\)\s+Library (?:rpath|runpath):\s+\[([^\]]+)\]")


class PackagingError(Exception):
    """Raised when packaging validation or build fails."""


def matches_patterns(name: str, patterns: Iterable[str]) -> bool:
    """Check if name matches any fnmatch pattern."""
    return any(fnmatch.fnmatch(name, pat) for pat in patterns)


def is_system_runtime(soname: str, target_path: Optional[str] = None, exclusions: Optional[Set[str]] = None) -> bool:
    """Check if library is an excluded glibc/loader/kernel runtime library."""
    patterns = exclusions if exclusions is not None else DEFAULT_EXCLUDED_DEPENDENCIES
    base_name = os.path.basename(target_path) if target_path else soname
    return matches_patterns(soname, patterns) or matches_patterns(base_name, patterns)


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
            magic = f.read(4)
            return magic == b"\x7fELF"
    except Exception:
        return False


def run_ldd(binary_path: Path) -> List[Tuple[str, Optional[str]]]:
    """Execute `ldd` ONLY on explicitly supplied binary file and return parsed dependencies."""
    if not is_elf_file(binary_path):
        return []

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
        return []

    if proc.returncode != 0:
        combined_output = f"{proc.stdout} {proc.stderr}".lower()
        if "not a dynamic executable" in combined_output or "statically linked" in combined_output:
            return []
        raise PackagingError(
            f"ldd failed for '{binary_path}' (exit code {proc.returncode}): {proc.stderr.strip()}"
        )

    dependencies: List[Tuple[str, Optional[str]]] = []
    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line:
            continue

        m_arrow = RE_LDD_ARROW.match(line)
        if m_arrow:
            soname = m_arrow.group(1).strip()
            target = m_arrow.group(2).strip()
            if target == "not found":
                dependencies.append((soname, None))
            else:
                dependencies.append((soname, target))
            continue

        m_direct = RE_LDD_DIRECT.match(line)
        if m_direct:
            target = m_direct.group(1).strip()
            soname = os.path.basename(target)
            dependencies.append((soname, target))
            continue

    return dependencies


def get_elf_needed_and_rpaths(binary_path: Path) -> Tuple[List[str], List[str]]:
    """Extract DT_NEEDED entries and DT_RPATH/DT_RUNPATH from an ELF binary."""
    if not is_elf_file(binary_path):
        return [], []

    needed: List[str] = []
    rpaths: List[str] = []

    try:
        proc = subprocess.run(
            ["readelf", "-d", str(binary_path)],
            capture_output=True,
            text=True,
            check=False,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        )
        if proc.returncode == 0:
            for line in proc.stdout.splitlines():
                m_need = RE_READELF_NEEDED.search(line)
                if m_need:
                    needed.append(m_need.group(1).strip())
                    continue
                m_rpath = RE_READELF_RPATH.search(line)
                if m_rpath:
                    for part in m_rpath.group(1).split(":"):
                        part = part.strip()
                        if part:
                            rpaths.append(part)
            return needed, rpaths
    except FileNotFoundError:
        pass

    # Fallback to ldd for needed libraries
    ldd_deps = run_ldd(binary_path)
    needed = [soname for soname, _ in ldd_deps]
    return needed, []


def resolve_host_library(soname: str) -> Optional[Path]:
    """Locate a shared library on standard host search directories."""
    search_dirs = [
        Path("/usr/lib/x86_64-linux-gnu"),
        Path("/lib/x86_64-linux-gnu"),
        Path("/usr/lib64"),
        Path("/lib64"),
        Path("/usr/lib"),
        Path("/lib"),
    ]
    for d in search_dirs:
        candidate = d / soname
        if candidate.exists():
            return candidate.resolve()
    return None


def collect_runtime_libraries(
    binaries: List[Path],
    dest_lib_dir: Path,
    exclusions: Set[str],
) -> Set[str]:
    """Recursively collect non-system shared libraries into dest_lib_dir.

    All libraries are copied as regular files with safe permissions (no symlinks).
    Returns the set of bundled library sonames.
    """
    dest_lib_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
    collected: Set[str] = set()
    queue: List[Path] = list(binaries)

    while queue:
        current_binary = queue.pop(0)
        deps = run_ldd(current_binary)

        for soname, target_str in deps:
            if is_system_runtime(soname, target_str, exclusions):
                continue
            if soname in collected:
                continue

            target_path = Path(target_str) if target_str else resolve_host_library(soname)
            if not target_path or not target_path.exists():
                raise PackagingError(
                    f"Required runtime library '{soname}' needed by '{current_binary}' not found on host"
                )

            # Resolve target file to copy real regular file
            resolved_target = target_path.resolve()
            if not resolved_target.is_file():
                raise PackagingError(f"Target library '{resolved_target}' is not a regular file")

            dest_file = dest_lib_dir / soname
            if not dest_file.exists():
                shutil.copyfile(resolved_target, dest_file)
                os.chmod(dest_file, 0o755)

            # Also ensure real soname / filename is present if different
            real_name = resolved_target.name
            if real_name != soname:
                dest_real = dest_lib_dir / real_name
                if not dest_real.exists():
                    shutil.copyfile(resolved_target, dest_real)
                    os.chmod(dest_real, 0o755)

            collected.add(soname)
            queue.append(dest_file)

    return collected


def rewrite_gdk_pixbuf_loaders_cache(appdir: Path, host_cache_override: Optional[Path] = None) -> None:
    """Rewrite GDK-Pixbuf loaders.cache to strip absolute host paths and reference relative modules."""
    loaders_dir = appdir / RUNTIME_LIB / "gdk-pixbuf-2.0" / "2.10.0" / "loaders"
    cache_path = appdir / RUNTIME_LIB / "gdk-pixbuf-2.0" / "2.10.0" / "loaders.cache"

    if not loaders_dir.exists():
        return

    existing_loaders = {p.name for p in loaders_dir.glob("*.so")}
    if not existing_loaders:
        return

    # Find source cache
    source_cache: Optional[Path] = host_cache_override
    if not source_cache or not source_cache.exists():
        candidates = [
            Path("/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders.cache"),
            Path("/usr/lib64/gdk-pixbuf-2.0/2.10.0/loaders.cache"),
            Path("/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"),
        ]
        for c in candidates:
            if c.exists():
                source_cache = c
                break

    lines: List[str] = []
    if source_cache and source_cache.exists():
        with open(source_cache, "r", encoding="utf-8", errors="replace") as f:
            raw_content = f.read()

        # Keep the cache grammar exactly: each loader record is separated by a
        # blank line. Removing those separators makes GdkPixbuf parse adjacent
        # magic records as one malformed module and can crash GTK at startup.
        keep_current_block = False

        for line in raw_content.splitlines():
            stripped = line.strip()
            if stripped.startswith("#"):
                lines.append(line)
                continue
            if not stripped:
                continue

            if stripped.startswith('"') and stripped.endswith('.so"'):
                mod_path = stripped.strip('"')
                mod_name = os.path.basename(mod_path)
                keep_current_block = mod_name in existing_loaders
                if keep_current_block:
                    if lines and lines[-1] != "":
                        lines.append("")
                    lines.append(f'"{mod_name}"')
            elif keep_current_block:
                lines.append(line)
    else:
        # Generate minimal fallback entries for present loaders
        lines.append("# GdkPixbuf Image Loader Modules file")
        lines.append("# Created deterministically by Entropy packaging")
        for loader in sorted(existing_loaders):
            lines.append(f'"{loader}"')
            lines.append(f'"{loader.replace("libpixbufloader-", "").replace(".so", "")}" 4 "gdk-pixbuf" "" ""')
            lines.append('"" ""')

    cache_path.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
    cache_content = "\n".join(lines).strip() + "\n"
    with open(cache_path, "w", encoding="utf-8") as f:
        f.write(cache_content)
    os.chmod(cache_path, 0o644)


def collect_gtk_schemas(appdir: Path) -> None:
    """Collect GTK4 and Libadwaita schemas and compile gschemas.compiled."""
    schema_dest = appdir / "usr" / "share" / "glib-2.0" / "schemas"
    schema_dest.mkdir(parents=True, exist_ok=True, mode=0o755)

    host_schemas_dir = Path("/usr/share/glib-2.0/schemas")
    if host_schemas_dir.exists():
        for item in host_schemas_dir.glob("*.gschema.xml"):
            # Copy GTK4, adwaita, and core settings schemas
            dst = schema_dest / item.name
            if not dst.exists():
                shutil.copyfile(item, dst)
                os.chmod(dst, 0o644)
        for item in host_schemas_dir.glob("*.gschema.override"):
            dst = schema_dest / item.name
            if not dst.exists():
                shutil.copyfile(item, dst)
                os.chmod(dst, 0o644)

    # Compile schemas
    compiled_dest = schema_dest / "gschemas.compiled"
    try:
        proc = subprocess.run(
            ["glib-compile-schemas", str(schema_dest)],
            capture_output=True,
            text=True,
            check=False,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        )
        if proc.returncode != 0 and not compiled_dest.exists():
            raise PackagingError(f"glib-compile-schemas failed: {proc.stderr.strip()}")
    except FileNotFoundError:
        # Fallback to copying existing host compiled file if present
        host_compiled = host_schemas_dir / "gschemas.compiled"
        if host_compiled.exists() and not compiled_dest.exists():
            shutil.copyfile(host_compiled, compiled_dest)

    if compiled_dest.exists():
        os.chmod(compiled_dest, 0o644)


def collect_gdk_pixbuf_loaders(appdir: Path, exclusions: Set[str]) -> None:
    """Collect GDK-Pixbuf loaders and rewrite the loaders cache."""
    host_loaders_dir = Path("/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders")
    if not host_loaders_dir.exists():
        host_loaders_dir = Path("/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders")

    dest_loaders_dir = appdir / RUNTIME_LIB / "gdk-pixbuf-2.0" / "2.10.0" / "loaders"
    dest_lib_dir = appdir / RUNTIME_LIB

    if host_loaders_dir.exists():
        dest_loaders_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
        loader_binaries: List[Path] = []
        for loader_file in host_loaders_dir.glob("*.so"):
            target_file = dest_loaders_dir / loader_file.name
            shutil.copyfile(loader_file.resolve(), target_file)
            os.chmod(target_file, 0o755)
            loader_binaries.append(target_file)

        # Collect dependencies for the loader plugins
        collect_runtime_libraries(loader_binaries, dest_lib_dir, exclusions)

    # Rewrite cache
    rewrite_gdk_pixbuf_loaders_cache(appdir)


def collect_gio_modules(appdir: Path, exclusions: Set[str]) -> None:
    """Collect GIO modules into AppDir and generate giomodule.cache."""
    host_gio_dir = Path("/usr/lib/x86_64-linux-gnu/gio/modules")
    if not host_gio_dir.exists():
        host_gio_dir = Path("/usr/lib/gio/modules")

    dest_gio_dir = appdir / RUNTIME_LIB / "gio" / "modules"
    dest_lib_dir = appdir / RUNTIME_LIB

    if host_gio_dir.exists():
        dest_gio_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
        module_binaries: List[Path] = []
        for mod in host_gio_dir.glob("*.so"):
            target_mod = dest_gio_dir / mod.name
            shutil.copyfile(mod.resolve(), target_mod)
            os.chmod(target_mod, 0o755)
            module_binaries.append(target_mod)

        collect_runtime_libraries(module_binaries, dest_lib_dir, exclusions)

        # Query modules
        cache_dest = dest_gio_dir / "giomodule.cache"
        try:
            subprocess.run(
                ["gio-querymodules", str(dest_gio_dir)],
                capture_output=True,
                check=False,
                env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
            )
        except FileNotFoundError:
            pass

        if cache_dest.exists():
            os.chmod(cache_dest, 0o644)


def collect_themes_and_icons(appdir: Path, icon_src: Path) -> None:
    """Collect standard hicolor theme index and application icon."""
    icons_dest_dir = appdir / "usr" / "share" / "icons" / "hicolor" / "scalable" / "apps"
    icons_dest_dir.mkdir(parents=True, exist_ok=True, mode=0o755)

    app_icon_dest = icons_dest_dir / f"{DEFAULT_APP_ID}.svg"
    shutil.copyfile(icon_src.resolve(), app_icon_dest)
    os.chmod(app_icon_dest, 0o644)

    host_index = Path("/usr/share/icons/hicolor/index.theme")
    dest_index = appdir / "usr" / "share" / "icons" / "hicolor" / "index.theme"
    if host_index.exists() and not dest_index.exists():
        dest_index.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
        shutil.copyfile(host_index, dest_index)
        os.chmod(dest_index, 0o644)

def collect_service_menus_and_scripts(
    appdir: Path,
    kio_servicemenu_src: Path,
    nautilus_script_src: Path,
) -> None:
    """Ship KDE Dolphin service menus and Nautilus scripts into standard usr/share locations."""
    # 1. KDE Dolphin ServiceMenu: KF5/KF6 standard path and KF5 legacy path
    kio_dest_dir = appdir / "usr" / "share" / "kio" / "servicemenus"
    kio_dest_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
    dest_kio = kio_dest_dir / "entropy.desktop"
    shutil.copyfile(kio_servicemenu_src.resolve(), dest_kio)
    os.chmod(dest_kio, 0o644)

    kf5_dest_dir = appdir / "usr" / "share" / "kservices5" / "ServiceMenus"
    kf5_dest_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
    dest_kf5 = kf5_dest_dir / "entropy.desktop"
    shutil.copyfile(kio_servicemenu_src.resolve(), dest_kf5)
    os.chmod(dest_kf5, 0o644)

    # 2. GNOME Nautilus Script: standard script locations
    nautilus_scripts_dir = appdir / "usr" / "share" / "nautilus" / "scripts"
    nautilus_scripts_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
    dest_nautilus = nautilus_scripts_dir / "Entropy"
    shutil.copyfile(nautilus_script_src.resolve(), dest_nautilus)
    os.chmod(dest_nautilus, 0o755)

    nautilus_legacy_dir = appdir / "usr" / "share" / "nautilus-scripts"
    nautilus_legacy_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
    dest_nautilus_legacy = nautilus_legacy_dir / "Entropy"
    shutil.copyfile(nautilus_script_src.resolve(), dest_nautilus_legacy)
    os.chmod(dest_nautilus_legacy, 0o755)



def manifest_executable_paths(manifest_path: Path) -> Set[str]:
    """Read executable declarations without guessing from filename extensions."""
    if not manifest_path.exists():
        return set()
    try:
        if manifest_path.stat().st_size > MAX_MANIFEST_BYTES:
            raise ValueError("manifest exceeds 8 MiB")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        engines = manifest["engines"]
        if not isinstance(engines, dict):
            raise ValueError("engines must be an object")
        paths = set()
        for info in engines.values():
            if not isinstance(info, dict):
                raise ValueError("engine entry must be an object")
            if info.get("executable") is True:
                relative = info.get("path")
                if not isinstance(relative, str) or not relative or Path(relative).is_absolute() or ".." in Path(relative).parts:
                    raise ValueError("unsafe executable path")
                paths.add(relative)
        return paths
    except (OSError, UnicodeError, ValueError, KeyError, TypeError) as error:
        raise PackagingError(f"Invalid engine manifest '{manifest_path}': {error}") from error


def is_packaged_executable(path: Path, appdir: Path, engine_executables: Set[str]) -> bool:
    relative = path.relative_to(appdir).as_posix()
    return (
        relative == "AppRun"
        or relative.startswith("usr/bin/")
        or relative.startswith("usr/share/nautilus/scripts/")
        or relative.startswith("usr/share/nautilus-scripts/")
        or relative.removeprefix("usr/") in engine_executables
        or (is_elf_file(path) and bool(path.stat().st_mode & 0o111))
    )


def normalize_permissions_and_timestamps(appdir: Path, source_date_epoch: int) -> None:
    """Normalize file modes and timestamps deterministically across AppDir."""
    engine_executables = manifest_executable_paths(appdir / "usr/share/entropy/engine-manifest.json")
    for root, dirs, files in os.walk(appdir):
        for d in dirs:
            dp = Path(root) / d
            os.chmod(dp, 0o755)
            os.utime(dp, (source_date_epoch, source_date_epoch))

        for f in files:
            fp = Path(root) / f
            is_exec = is_packaged_executable(fp, appdir, engine_executables)
            mode = 0o755 if is_exec else 0o644
            os.chmod(fp, mode)
            os.utime(fp, (source_date_epoch, source_date_epoch))

    os.chmod(appdir, 0o755)
    os.utime(appdir, (source_date_epoch, source_date_epoch))


def validate_staged_source(staged_root: Path) -> None:
    """Reject links and special entries before any staged file is copied."""
    try:
        root_mode = staged_root.lstat().st_mode
    except OSError as error:
        raise PackagingError(f"Staged engines directory '{staged_root}' does not exist or is unreadable") from error
    if not stat.S_ISDIR(root_mode):
        raise PackagingError(f"Staged engines root is not a regular directory: '{staged_root}'")

    def walk_error(error: OSError) -> None:
        raise PackagingError(f"Staged engines traversal failed: {error}") from error

    for root, directories, files in os.walk(staged_root, onerror=walk_error):
        for names, is_directory in ((directories, True), (files, False)):
            for name in names:
                candidate = Path(root) / name
                mode = candidate.lstat().st_mode
                expected_type = stat.S_ISDIR if is_directory else stat.S_ISREG
                if not expected_type(mode):
                    raise PackagingError(f"Staged engines contains a symlink or non-regular entry: '{candidate}'")
    for name in ("engines", "lib", "share"):
        candidate = staged_root / name
        if os.path.lexists(candidate) and not stat.S_ISDIR(candidate.lstat().st_mode):
            raise PackagingError(f"Staged engines top-level entry is not a directory: '{candidate}'")


def validate_no_symlinks_and_safety(appdir: Path) -> None:
    """Verify that AppDir contains zero symlinks, no world/group writable files, and safe permissions."""
    engine_executables = manifest_executable_paths(appdir / "usr/share/entropy/engine-manifest.json")
    for root, dirs, files in os.walk(appdir):
        for d in dirs:
            dp = Path(root) / d
            if dp.is_symlink():
                raise PackagingError(f"Symlink found at directory '{dp}'; symlinks are prohibited")
            st = dp.stat()
            if (st.st_mode & 0o022) != 0:
                raise PackagingError(f"Directory '{dp}' is writable by group/world ({oct(st.st_mode)})")
            if (st.st_mode & 0o777) != 0o755:
                raise PackagingError(f"Directory '{dp}' has invalid permissions: {oct(st.st_mode)}, expected 0755")

        for f in files:
            fp = Path(root) / f
            if fp.is_symlink():
                raise PackagingError(f"Symlink found at file '{fp}'; symlinks are prohibited")
            st = fp.stat()
            if (st.st_mode & 0o022) != 0:
                raise PackagingError(f"File '{fp}' is writable by group/world ({oct(st.st_mode)})")

            is_exec = is_packaged_executable(fp, appdir, engine_executables)
            expected_mode = 0o755 if is_exec else 0o644
            if (st.st_mode & 0o777) != expected_mode:
                raise PackagingError(
                    f"File '{fp}' has invalid mode: {oct(st.st_mode)}, expected {oct(expected_mode)}"
                )


def validate_manifest_and_engines(appdir: Path) -> Dict:
    """Verify engines, companion libraries, and the complete private resource inventory."""
    manifest_path = appdir / "usr" / "share" / "entropy" / "engine-manifest.json"
    if not manifest_path.is_file():
        raise PackagingError(f"Missing required engine manifest at '{manifest_path}'")

    if manifest_path.stat().st_size > MAX_MANIFEST_BYTES:
        raise PackagingError("Engine manifest exceeds the 8 MiB package limit")
    try:
        with open(manifest_path, "r", encoding="utf-8") as f:
            manifest = json.load(f)
    except Exception as exc:
        raise PackagingError(f"Failed to parse engine manifest '{manifest_path}': {exc}")

    if not isinstance(manifest, dict) or manifest.get("schema_version") != 1:
        raise PackagingError("Engine manifest schema_version must be 1")
    for section in ("engines", "libraries", "resources"):
        entries = manifest.get(section, {})
        if not isinstance(entries, dict) or any(not isinstance(info, dict) for info in entries.values()):
            raise PackagingError(f"Manifest {section} must contain object entries")

    engines = manifest.get("engines", {})
    for kind in REQUIRED_ENGINE_KINDS:
        if kind not in engines:
            raise PackagingError(f"Required engine '{kind}' missing from manifest '{manifest_path}'")

    usr_dir = appdir / "usr"
    def manifest_file(relative: str) -> Path:
        if not isinstance(relative, str) or not relative or "\0" in relative:
            raise PackagingError(f"Unsafe manifest path: {relative!r}")
        path = Path(relative)
        if path.is_absolute() or ".." in path.parts or path.as_posix() != relative or relative == ".":
            raise PackagingError(f"Unsafe manifest path: {relative!r}")
        candidate = usr_dir
        for part in ("", *path.parts):
            candidate /= part
            try:
                mode = candidate.lstat().st_mode
            except OSError as error:
                raise PackagingError(f"Manifest file does not exist on disk: {relative!r}") from error
            if stat.S_ISLNK(mode):
                raise PackagingError(f"Symlink in manifest path: {relative!r}")
            if mode & 0o022:
                raise PackagingError(f"Manifest path is writable by group/world: {relative!r}")
            if candidate != usr_dir / path and not stat.S_ISDIR(mode):
                raise PackagingError(f"Unsafe manifest ancestor: {relative!r}")
        if not stat.S_ISREG(mode):
            raise PackagingError(f"Manifest file is not regular: {relative!r}")
        return candidate

    for kind, info in engines.items():
        rel_path = info.get("path")
        if not rel_path:
            raise PackagingError(f"Manifest engine '{kind}' has missing 'path'")

        engine_file = manifest_file(rel_path)
        if not engine_file.is_file():
            raise PackagingError(f"Engine binary '{rel_path}' for kind '{kind}' does not exist on disk")

        expected_hash = info.get("sha256")
        if not isinstance(expected_hash, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", expected_hash):
            raise PackagingError(f"Manifest engine '{kind}' missing valid sha256 checksum")

        actual_hash = compute_sha256(engine_file)
        if actual_hash != expected_hash.lower():
            raise PackagingError(
                f"SHA-256 mismatch for engine '{kind}' ('{engine_file}'): expected {expected_hash}, got {actual_hash}"
            )

        if "executable" in info and not isinstance(info["executable"], bool):
            raise PackagingError(f"Manifest engine '{kind}' executable must be a boolean")
        if not isinstance(info.get("libraries", []), list) or any(
            not isinstance(relative, str) for relative in info.get("libraries", [])
        ):
            raise PackagingError(f"Manifest engine '{kind}' libraries must be a string array")
        if info.get("executable"):
            st = engine_file.stat()
            if (st.st_mode & 0o111) == 0:
                raise PackagingError(f"Engine '{kind}' is marked executable but lacks executable bits")

        for companion_rel in info.get("libraries", []):
            if companion_rel not in manifest.get("libraries", {}):
                raise PackagingError(f"Companion library has no checksum entry: '{companion_rel}'")
            comp_file = manifest_file(companion_rel)
            if not comp_file.is_file():
                raise PackagingError(f"Companion library '{companion_rel}' for engine '{kind}' does not exist")

    libraries = manifest.get("libraries", {})
    resources = manifest.get("resources", {})
    for section, entries in (("library", libraries), ("resource", resources)):
        for relative, info in entries.items():
            if section == "resource" and not relative.startswith(RESOURCE_PREFIXES):
                raise PackagingError(f"Unexpected runtime resource path: {relative!r}")
            file = manifest_file(relative)
            if section == "resource" and (
                relative in libraries
                or any(info["path"] == relative for info in engines.values())
                or is_elf_file(file)
            ):
                raise PackagingError(f"Binary/resource inventory overlap: {relative!r}")
            expected_hash = info.get("sha256")
            if not isinstance(expected_hash, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", expected_hash):
                raise PackagingError(f"Manifest {section} '{relative}' missing valid sha256 checksum")
            actual_hash = compute_sha256(file)
            if actual_hash != expected_hash.lower():
                raise PackagingError(f"SHA-256 mismatch for manifest {section} '{relative}'")
    protected = libraries.keys() | resources.keys() | {info["path"] for info in engines.values()}
    for relative in PRIVATE_RUNTIME_TREES:
        directory = usr_dir / relative
        if directory.exists():
            for candidate in directory.rglob("*"):
                if not candidate.is_dir() and not stat.S_ISREG(candidate.lstat().st_mode):
                    raise PackagingError(f"Unlisted or unsafe private runtime file: '{candidate}'")
                if candidate.is_symlink() or (
                    candidate.is_file() and candidate.relative_to(usr_dir).as_posix() not in protected
                ):
                    raise PackagingError(f"Unlisted or unsafe private runtime file: '{candidate}'")
    if "ghostscript" in engines and (
        "share/ghostscript/Resource/Init/gs_init.ps" not in resources
        or not any(path.startswith("share/ghostscript/Resource/Font/") for path in resources)
        or not any(path.startswith("share/ghostscript/iccprofiles/") for path in resources)
    ):
        raise PackagingError("Ghostscript runtime resource inventory is incomplete")
    if "libreoffice" in engines and (
        any(path not in resources for path in OFFICE_REQUIRED_RESOURCES)
        or not any(path.startswith("engines/libreoffice/share/registry/")
                   and Path(path).suffix in {".xcu", ".xcd"} for path in resources)
        or "share/entropy/fonts/fonts.conf" not in resources
        or not any(path.startswith("share/entropy/fonts/")
                   and Path(path).suffix.lower() in FONT_SUFFIXES for path in resources)
    ):
        raise PackagingError("LibreOffice runtime resource inventory is incomplete")

    return manifest


def strip_host_rpaths(appdir: Path, patchelf_path: Optional[Path]) -> None:
    """Drop non-$ORIGIN RPATH/RUNPATH entries copied in with host runtime libraries.

    Host GTK/GIO plugins (libproxy, gvfs) ship RUNPATHs like /usr/lib/x86_64-linux-gnu/gvfs,
    which would make the bundled copies resolve dependencies from the host instead of the AppDir.
    """
    patchelf = str(patchelf_path) if patchelf_path else (
        os.environ.get("PATCHELF") or shutil.which("patchelf")
    )
    for root, _, files in os.walk(appdir):
        for f in files:
            fp = Path(root) / f
            if not is_elf_file(fp):
                continue
            _, rpaths = get_elf_needed_and_rpaths(fp)
            kept = [r for r in rpaths if r == "$ORIGIN" or r.startswith("$ORIGIN/")]
            if kept == rpaths:
                continue
            if not patchelf:
                raise PackagingError(
                    f"'{fp}' has host RPATH/RUNPATH {rpaths}; patchelf is required (use --patchelf)"
                )
            if kept:
                cmd = [patchelf, "--set-rpath", ":".join(kept), str(fp)]
            else:
                cmd = [patchelf, "--remove-rpath", str(fp)]
            subprocess.run(cmd, check=True, capture_output=True)


def validate_rpaths_and_closure(appdir: Path, exclusions: Set[str]) -> None:
    """Validate dynamic library closure and assert no hardcoded host paths in RPATH/RUNPATH."""
    usr_lib = appdir / "usr" / "lib"
    runtime_lib = appdir / RUNTIME_LIB
    engine_libs = appdir / "usr" / "lib" / "engine-libraries"

    elf_files: List[Path] = []
    for root, _, files in os.walk(appdir):
        for f in files:
            fp = Path(root) / f
            if is_elf_file(fp):
                elf_files.append(fp)

    for elf_file in elf_files:
        needed, rpaths = get_elf_needed_and_rpaths(elf_file)

        # Check for unsafe RPATHs (e.g. host user/build directories)
        for rpath in rpaths:
            if not (rpath == "$ORIGIN" or rpath.startswith("$ORIGIN/")):
                raise PackagingError(
                    f"ELF file '{elf_file}' contains non-relocatable RPATH/RUNPATH entry: '{rpath}'"
                )

        # Private $ORIGIN search directories that stay inside the AppDir (e.g. office program/).
        origin_dirs = []
        for rpath in rpaths:
            if rpath == "$ORIGIN" or rpath.startswith("$ORIGIN/"):
                directory = Path(os.path.normpath(elf_file.parent / rpath.removeprefix("$ORIGIN").lstrip("/")))
                if directory.is_relative_to(appdir):
                    origin_dirs.append(directory)

        # Check DT_NEEDED closure
        for dep in needed:
            if is_system_runtime(dep, exclusions=exclusions):
                continue

            # Dep must exist in usr/lib, usr/lib/engine-libraries, the same directory, or a private $ORIGIN path
            found = (
                (usr_lib / dep).exists()
                or (runtime_lib / dep).exists()
                or (engine_libs / dep).exists()
                or (elf_file.parent / dep).exists()
                or any((directory / dep).is_file() for directory in origin_dirs)
            )
            if not found:
                raise PackagingError(
                    f"Unresolved library dependency '{dep}' required by '{elf_file}' not found in AppDir closure"
                )


def validate_engine_tree_inventory(appdir: Path, manifest: Dict) -> None:
    """Mirror EngineBundle: every file under usr/lib must be a manifest entry."""
    usr = appdir / "usr"
    known = set(manifest.get("libraries", {})) | set(manifest.get("resources", {}))
    known |= {info.get("path") for info in manifest.get("engines", {}).values()}
    for root, _, files in os.walk(usr / "lib"):
        for f in files:
            relative = (Path(root) / f).relative_to(usr).as_posix()
            if relative not in known:
                raise PackagingError(
                    f"Unmanifested file in private engine library tree: 'usr/{relative}'"
                )


def validate_cache_paths(appdir: Path) -> None:
    """Verify that generated cache files contain no absolute host paths."""
    loaders_cache = appdir / RUNTIME_LIB / "gdk-pixbuf-2.0" / "2.10.0" / "loaders.cache"
    if loaders_cache.is_file():
        with open(loaders_cache, "r", encoding="utf-8", errors="replace") as f:
            for line in f:
                stripped = line.strip()
                if stripped.startswith('"') and stripped.endswith('.so"'):
                    path_inside = stripped.strip('"')
                    if path_inside.startswith("/"):
                        raise PackagingError(
                            f"Absolute host path found in loaders.cache: '{line.strip()}'"
                        )

    gio_cache = appdir / RUNTIME_LIB / "gio" / "modules" / "giomodule.cache"
    if gio_cache.is_file():
        with open(gio_cache, "r", encoding="utf-8", errors="replace") as f:
            for line in f:
                if line.startswith("/"):
                    raise PackagingError(f"Absolute path found in giomodule.cache: '{line.strip()}'")


def validate_offline_smoke(appdir: Path, smoke_engines: bool = True) -> None:
    """Execute AppDir offline smoke tests with an empty PATH to verify bundle independence."""
    with tempfile.TemporaryDirectory(prefix="entropy-smoke-home-") as tmp_home_str:
        tmp_home = Path(tmp_home_str)
        smoke_env = {
            "APPDIR": str(appdir.resolve()),
            "PATH": "",
            "HOME": str(tmp_home),
            "XDG_CACHE_HOME": str(tmp_home / "cache"),
            "XDG_CONFIG_HOME": str(tmp_home / "config"),
            "XDG_DATA_HOME": str(tmp_home / "data"),
            "LC_ALL": "C",
        }

        # 1. Smoke test AppRun
        apprun = appdir / "AppRun"
        proc = subprocess.run(
            [str(apprun), "--help"],
            env=smoke_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            raise PackagingError(
                f"Offline AppRun smoke failed with PATH='' (exit code {proc.returncode}):\n"
                f"STDOUT: {proc.stdout}\nSTDERR: {proc.stderr}"
            )

        # 2. Smoke test engines with empty PATH
        if smoke_engines:
            manifest_file = appdir / "usr" / "share" / "entropy" / "engine-manifest.json"
            if manifest_file.exists():
                with open(manifest_file, "r", encoding="utf-8") as f:
                    manifest_data = json.load(f)

                # Mirror ProcessRunner's cleared environment so the smoke exercises the shipped policy.
                usr = appdir.resolve() / "usr"
                base_env = {
                    "PATH": "",
                    "LC_ALL": "C.UTF-8",
                    "LANG": "C.UTF-8",
                    "TZ": "UTC",
                    "LIBHEIF_PLUGIN_PATH": str(usr / "lib/heif/plugins"),
                    "TMPDIR": str(tmp_home),
                    "HOME": str(tmp_home),
                    "XDG_CACHE_HOME": str(tmp_home / "cache"),
                    "XDG_CONFIG_HOME": str(tmp_home / "config"),
                    "XDG_DATA_HOME": str(tmp_home / "data"),
                    "OMP_NUM_THREADS": "2",
                    "OPENBLAS_NUM_THREADS": "2",
                    "RAYON_NUM_THREADS": "2",
                }
                library_dirs = sorted({str((usr / relative).parent) for relative in manifest_data.get("libraries", {})})
                if library_dirs:
                    base_env["LD_LIBRARY_PATH"] = os.pathsep.join(library_dirs)
                ghostscript_share = usr / "share/ghostscript"
                office_program = usr / "engines/libreoffice/program"
                office_fonts = usr / "share/entropy/fonts"
                engine_specific_env = {
                    "ghostscript": {
                        "GS_LIB": os.pathsep.join(str(path) for path in (
                            ghostscript_share / "Resource/Init",
                            ghostscript_share / "Resource",
                            ghostscript_share / "Resource/Font",
                            ghostscript_share / "iccprofiles",
                        )),
                        "GS_FONTPATH": str(ghostscript_share / "Resource/Font"),
                    },
                    "libreoffice": {
                        "URE_BOOTSTRAP": f"vnd.sun.star.pathname:{office_program / 'fundamentalrc'}",
                        "SAL_USE_VCLPLUGIN": "svp",
                        "SAL_DISABLE_OPENCL": "1",
                        "FONTCONFIG_FILE": str(office_fonts / "fonts.conf"),
                        "FONTCONFIG_PATH": str(office_fonts),
                    },
                }

                for kind, info in manifest_data.get("engines", {}).items():
                    if info.get("executable"):
                        engine_path = appdir / "usr" / info["path"]
                        if not engine_path.is_file():
                            raise PackagingError(f"Smoke engine is missing: '{engine_path}'")
                        arguments = ENGINE_SMOKE_ARGUMENTS.get(kind)
                        if arguments is None:
                            raise PackagingError(f"No offline smoke arguments for engine '{kind}'")
                        eproc = subprocess.run(
                            [str(engine_path), *arguments],
                            env={**base_env, **engine_specific_env.get(kind, {})},
                            cwd=tmp_home,
                            capture_output=True,
                            text=True,
                            check=False,
                        )
                        if eproc.returncode != 0:
                            raise PackagingError(
                                f"Engine '{kind}' failed execution with PATH='' (exit code {eproc.returncode}):\n"
                                f"STDERR: {eproc.stderr}"
                            )


def create_appimage(
    appdir: Path,
    output_appimage: Path,
    appimagetool: Path,
    source_date_epoch: int,
) -> Path:
    """Validate an AppImage, then atomically publish it without replacing any entry."""
    if not appimagetool.is_file() or not os.access(appimagetool, os.X_OK):
        raise PackagingError(f"appimagetool '{appimagetool}' is not an executable file")
    if os.path.lexists(output_appimage):
        raise PackagingError(f"AppImage output already exists: '{output_appimage}'")

    output_appimage.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
    temporary_output = output_appimage.with_name(f".{output_appimage.name}.tmp-{os.getpid()}")
    if os.path.lexists(temporary_output):
        raise PackagingError(f"temporary AppImage output already exists: '{temporary_output}'")

    tool_env = os.environ.copy()
    tool_env["SOURCE_DATE_EPOCH"] = str(source_date_epoch)
    tool_env["ARCH"] = platform.machine()
    tool_env["APPIMAGE_EXTRACT_AND_RUN"] = "1"
    proc = subprocess.run(
        [str(appimagetool), "--no-appstream", str(appdir), str(temporary_output)],
        env=tool_env,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0 or not temporary_output.is_file():
        temporary_output.unlink(missing_ok=True)
        raise PackagingError(
            f"appimagetool failed to build AppImage (exit code {proc.returncode}):\n"
            f"STDOUT: {proc.stdout}\nSTDERR: {proc.stderr}"
        )

    os.chmod(temporary_output, 0o755)
    smoke_proc = subprocess.run(
        [str(temporary_output), "--help"],
        capture_output=True,
        text=True,
        check=False,
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
    )
    if smoke_proc.returncode != 0:
        err_msg = f"{smoke_proc.stdout} {smoke_proc.stderr}".lower()
        if "fuse" in err_msg or "dlopen(): error loading libfuse" in err_msg:
            extract_proc = subprocess.run(
                [str(temporary_output), "--appimage-extract-and-run", "--help"],
                capture_output=True,
                text=True,
                check=False,
                env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
            )
            if extract_proc.returncode != 0:
                temporary_output.unlink(missing_ok=True)
                raise PackagingError(
                    "AppImage validation failed via --appimage-extract-and-run "
                    f"(exit code {extract_proc.returncode}):\n{extract_proc.stderr}"
                )
        else:
            temporary_output.unlink(missing_ok=True)
            raise PackagingError(
                f"AppImage launch validation failed (exit code {smoke_proc.returncode}):\n"
                f"{smoke_proc.stderr}"
            )

    try:
        os.link(temporary_output, output_appimage, follow_symlinks=False)
    except FileExistsError as error:
        raise PackagingError(f"AppImage output already exists: '{output_appimage}'") from error
    finally:
        temporary_output.unlink(missing_ok=True)
    return output_appimage


def build_appdir(
    binary_path: Path,
    staged_engines_dir: Path,
    output_dir: Path,
    appdir_name: str = f"{DEFAULT_APP_ID}.AppDir",
    appimagetool_path: Optional[Path] = None,
    appimage_name: str = f"{DEFAULT_APP_NAME}-{platform.machine()}.AppImage",
    apprun_src: Optional[Path] = None,
    desktop_src: Optional[Path] = None,
    icon_src: Optional[Path] = None,
    kio_servicemenu_src: Optional[Path] = None,
    nautilus_script_src: Optional[Path] = None,
    source_date_epoch: Optional[int] = None,
    skip_smoke: bool = False,
    allow_dependencies: Optional[List[str]] = None,
    patchelf_path: Optional[Path] = None,
) -> Tuple[Path, Optional[Path]]:
    """Build AppDir transactionally and optionally generate AppImage."""
    if not binary_path.is_file():
        raise PackagingError(f"Release binary '{binary_path}' does not exist or is not a file")
    if not os.access(binary_path, os.X_OK):
        raise PackagingError(f"Release binary '{binary_path}' is not executable")

    validate_staged_source(staged_engines_dir)

    staged_manifest = staged_engines_dir / "share" / "entropy" / "engine-manifest.json"
    if not staged_manifest.is_file():
        raise PackagingError(f"Staged engines directory missing required manifest: '{staged_manifest}'")
    staged_executables = manifest_executable_paths(staged_manifest)

    repo_root = Path(__file__).resolve().parents[1]
    apprun_path = apprun_src or repo_root / "packaging" / "appimage" / "AppRun"
    if not apprun_path.is_file():
        raise PackagingError(f"AppRun source '{apprun_path}' does not exist")

    desktop_path = desktop_src or repo_root / "data" / f"{DEFAULT_APP_ID}.desktop"
    if not desktop_path.is_file():
        raise PackagingError(f"Desktop entry source '{desktop_path}' does not exist")

    icon_path = icon_src or repo_root / "data" / "icons" / f"{DEFAULT_APP_ID}.svg"
    if not icon_path.is_file():
        raise PackagingError(f"SVG icon source '{icon_path}' does not exist")
    kio_path = (
        kio_servicemenu_src
        or repo_root / "packaging" / "kio-servicemenus" / "entropy.desktop"
    )
    if not kio_path.is_file():
        raise PackagingError(f"KIO service menu source '{kio_path}' does not exist")

    nautilus_path = (
        nautilus_script_src
        or repo_root / "packaging" / "nautilus-scripts" / "Entropy"
    )
    if not nautilus_path.is_file():
        raise PackagingError(f"Nautilus script source '{nautilus_path}' does not exist")


    output_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
    final_appdir = output_dir / appdir_name
    if final_appdir.exists():
        raise PackagingError(f"AppDir output already exists: '{final_appdir}'")
    if appimagetool_path is not None and (output_dir / appimage_name).exists():
        raise PackagingError(f"AppImage output already exists: '{output_dir / appimage_name}'")

    # Build transactionally in a temporary directory on the same filesystem
    tmp_prefix = f".tmp-{appdir_name}-"
    tmp_parent = output_dir

    exclusions = set(DEFAULT_EXCLUDED_DEPENDENCIES)
    epoch = (
        source_date_epoch
        if source_date_epoch is not None
        else int(os.environ.get("SOURCE_DATE_EPOCH", int(time.time())))
    )
    if allow_dependencies:
        # Remove explicitly allowed dependencies from exclusion if needed
        pass

    with tempfile.TemporaryDirectory(prefix=tmp_prefix, dir=tmp_parent) as tmp_staging_str:
        tmp_appdir = Path(tmp_staging_str) / appdir_name
        tmp_appdir.mkdir(parents=True, exist_ok=True, mode=0o755)

        # 1. Root AppDir files
        # AppRun
        dest_apprun = tmp_appdir / "AppRun"
        shutil.copyfile(apprun_path, dest_apprun)
        os.chmod(dest_apprun, 0o755)

        # Desktop entry at root and in usr/share/applications
        dest_desktop = tmp_appdir / f"{DEFAULT_APP_ID}.desktop"
        shutil.copyfile(desktop_path, dest_desktop)
        os.chmod(dest_desktop, 0o644)

        usr_apps_dir = tmp_appdir / "usr" / "share" / "applications"
        usr_apps_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
        shutil.copyfile(desktop_path, usr_apps_dir / f"{DEFAULT_APP_ID}.desktop")
        os.chmod(usr_apps_dir / f"{DEFAULT_APP_ID}.desktop", 0o644)

        # SVG icon at root, .DirIcon, and in usr/share/icons
        dest_icon = tmp_appdir / f"{DEFAULT_APP_ID}.svg"
        shutil.copyfile(icon_path, dest_icon)
        os.chmod(dest_icon, 0o644)

        # .DirIcon MUST be a regular file copy (no symlinks!)
        dest_diricon = tmp_appdir / ".DirIcon"
        shutil.copyfile(icon_path, dest_diricon)
        os.chmod(dest_diricon, 0o644)

        collect_themes_and_icons(tmp_appdir, icon_path)
        collect_service_menus_and_scripts(tmp_appdir, kio_path, nautilus_path)

        # 2. Application binary
        usr_bin_dir = tmp_appdir / "usr" / "bin"
        usr_bin_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
        dest_binary = usr_bin_dir / DEFAULT_BINARY_NAME
        shutil.copyfile(binary_path.resolve(), dest_binary)
        os.chmod(dest_binary, 0o755)

        # 3. Complete engine closure from staged-engines
        usr_dir = tmp_appdir / "usr"
        for top_dir in ("engines", "lib", "share"):
            src_top = staged_engines_dir / top_dir
            if src_top.exists():
                dst_top = usr_dir / top_dir
                # Copy without symlinks
                for root, _, files in os.walk(src_top):
                    rel = Path(root).relative_to(src_top)
                    target_dir = dst_top / rel
                    target_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
                    for f in files:
                        sf = Path(root) / f
                        df = target_dir / f
                        shutil.copyfile(sf, df)
                        is_exec = (
                            sf.relative_to(staged_engines_dir).as_posix() in staged_executables
                            or (is_elf_file(sf) and bool(sf.stat().st_mode & 0o111))
                        )
                        os.chmod(df, 0o755 if is_exec else 0o644)

        # 4. GTK4 / Libadwaita runtime closure
        dest_lib_dir = tmp_appdir / RUNTIME_LIB
        collect_runtime_libraries([dest_binary], dest_lib_dir, exclusions)

        # 5. Schemas, Pixbuf loaders, GIO modules
        collect_gtk_schemas(tmp_appdir)
        collect_gdk_pixbuf_loaders(tmp_appdir, exclusions)
        collect_gio_modules(tmp_appdir, exclusions)
        strip_host_rpaths(tmp_appdir, patchelf_path)

        # 6. Normalize permissions and timestamps
        normalize_permissions_and_timestamps(tmp_appdir, epoch)

        # 7. Validations
        validate_no_symlinks_and_safety(tmp_appdir)
        manifest = validate_manifest_and_engines(tmp_appdir)
        validate_engine_tree_inventory(tmp_appdir, manifest)
        validate_rpaths_and_closure(tmp_appdir, exclusions)
        validate_cache_paths(tmp_appdir)

        if not skip_smoke:
            validate_offline_smoke(tmp_appdir, smoke_engines=True)

        # Publish only to an absent destination; never destroy a prior package.
        os.replace(tmp_appdir, final_appdir)

    # Optional AppImage generation
    created_appimage: Optional[Path] = None
    if appimagetool_path is not None:
        out_appimage_path = output_dir / appimage_name
        created_appimage = create_appimage(
            final_appdir,
            out_appimage_path,
            appimagetool_path,
            epoch,
        )

    return final_appdir, created_appimage


def parse_args(argv: Optional[List[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Package Entropy into a verified, standalone AppDir and optional AppImage."
    )
    parser.add_argument(
        "--binary",
        required=True,
        type=lambda p: Path(p).resolve(),
        help="Path to release binary (e.g. target/release/entropy).",
    )
    parser.add_argument(
        "--staged-engines",
        "--engines-dir",
        "--staged-engine-root",
        dest="staged_engines",
        required=True,
        type=lambda p: Path(p).resolve(),
        help="Path to staged engine root (containing engines/, lib/, share/).",
    )
    parser.add_argument(
        "--output-dir",
        "-o",
        required=True,
        type=lambda p: Path(p).resolve(),
        help="Target output directory for AppDir and AppImage.",
    )
    parser.add_argument(
        "--appimagetool",
        type=lambda p: Path(p).resolve() if p else None,
        default=None,
        help="Optional absolute path to appimagetool binary.",
    )
    parser.add_argument(
        "--appdir-name",
        default=f"{DEFAULT_APP_ID}.AppDir",
        help=f"Directory name for AppDir (default: {DEFAULT_APP_ID}.AppDir).",
    )
    parser.add_argument(
        "--appimage-name",
        default=f"{DEFAULT_APP_NAME}-{platform.machine()}.AppImage",
        help="Filename for created AppImage.",
    )
    parser.add_argument(
        "--apprun",
        type=lambda p: Path(p).resolve() if p else None,
        default=None,
        help="Optional path to custom AppRun script.",
    )
    parser.add_argument(
        "--desktop-file",
        type=lambda p: Path(p).resolve() if p else None,
        default=None,
        help="Optional path to custom desktop entry file.",
    )
    parser.add_argument(
        "--icon",
        type=lambda p: Path(p).resolve() if p else None,
        default=None,
        help="Optional path to custom SVG icon.",
    )
    parser.add_argument(
        "--kio-servicemenu",
        type=lambda p: Path(p).resolve() if p else None,
        default=None,
        help="Optional path to custom KDE Dolphin service menu .desktop file.",
    )
    parser.add_argument(
        "--nautilus-script",
        type=lambda p: Path(p).resolve() if p else None,
        default=None,
        help="Optional path to custom Nautilus script.",
    )
    parser.add_argument(
        "--source-date-epoch",
        type=int,
        default=int(os.environ.get("SOURCE_DATE_EPOCH", int(time.time()))),
        help="Timestamp epoch for packaging (default: current build time).",
    )
    parser.add_argument(
        "--skip-smoke",
        action="store_true",
        help="Skip executing offline AppDir smoke test.",
    )
    parser.add_argument(
        "--allow-dependency",
        action="append",
        dest="allow_dependencies",
        default=[],
        help="Allow specific companion library pattern.",
    )
    parser.add_argument(
        "--patchelf",
        type=lambda p: Path(p).resolve() if p else None,
        default=None,
        help="Optional path to patchelf (default: $PATCHELF, then PATH); needed to strip host RPATHs.",
    )
    return parser.parse_args(argv)


def main(argv: Optional[List[str]] = None) -> int:
    args = parse_args(argv)
    try:
        appdir, appimage = build_appdir(
            binary_path=args.binary,
            staged_engines_dir=args.staged_engines,
            output_dir=args.output_dir,
            appdir_name=args.appdir_name,
            appimagetool_path=args.appimagetool,
            appimage_name=args.appimage_name,
            apprun_src=args.apprun,
            desktop_src=args.desktop_file,
            icon_src=args.icon,
            kio_servicemenu_src=args.kio_servicemenu,
            nautilus_script_src=args.nautilus_script,
            source_date_epoch=args.source_date_epoch,
            skip_smoke=args.skip_smoke,
            allow_dependencies=args.allow_dependencies,
            patchelf_path=args.patchelf,
        )
        print(f"Successfully packaged AppDir: {appdir}")
        if appimage:
            print(f"Successfully packaged AppImage: {appimage}")
        return 0
    except PackagingError as exc:
        print(f"PackagingError: {exc}", file=sys.stderr)
        return 1
    except Exception as exc:
        print(f"Unexpected error during packaging: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
