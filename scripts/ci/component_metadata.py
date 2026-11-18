#!/usr/bin/env python3
"""Provenance for the Ubuntu-sourced parts of the Linux engine bundle, derived from dpkg.

scripts/stage-engines.py demands a version, SPDX license, source and license text for every
engine, companion library and plugin it copies. For the Ubuntu packages (LibreOffice and its
shared-library closure, libheif, libarchive, jpegtran) that data already exists in the package
database, so this tool computes the same dependency closure the stager will compute (it imports
the stager's own ldd walk), finds the owning package of every library, and emits:

  --out-metadata  JSON for `stage-engines.py --component-metadata`
  --out-licenses  directory tree for `stage-engines.py --license-dir` (one copyright file per component)
  --out-allow     one SONAME per line for `stage-engines.py --allow-dependency`

A library is only allowed when it belongs to a package pinned in packaging/engines/ubuntu-debs.lock.json
at exactly the locked version. A library that no package owns, or whose package is not locked,
is an error: nothing outside the reviewed lock may be bundled.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

DISTRO = "Ubuntu 24.04"
SPDX_RE = re.compile(r"[A-Za-z0-9.()+ -]+")
COMPONENT_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.+-]*")
SPDX_ALIASES = {
    "expat": "MIT",
    "public-domain": "LicenseRef-public-domain",
    "bsd-2-clause": "BSD-2-Clause",
    "bsd-3-clause": "BSD-3-Clause",
    "bsd-4-clause": "BSD-4-Clause",
    "apache-2.0": "Apache-2.0",
    "apache-2": "Apache-2.0",
    "mpl-2.0": "MPL-2.0",
    "mpl-1.1": "MPL-1.1",
    "ofl-1.1": "OFL-1.1",
    "boost-1.0": "BSL-1.0",
    "bsl-1.0": "BSL-1.0",
    "isc": "ISC",
    "mit": "MIT",
    "x11": "X11",
    "zlib": "Zlib",
}


class MetadataError(Exception):
    pass


def load_stager(path: Path):
    spec = importlib.util.spec_from_file_location("entropy_stage_engines", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def spdx_token(token: str) -> str:
    lowered = token.lower()
    if lowered in ("or", "and", "with"):
        return token.upper()
    gnu = re.fullmatch(r"(?i)(agpl|lgpl|gpl)-?(\d(?:\.\d+)?)(\+?)", token)
    if gnu:
        version = gnu.group(2) if "." in gnu.group(2) else gnu.group(2) + ".0"
        return f"{gnu.group(1).upper()}-{version}{'-or-later' if gnu.group(3) else '-only'}"
    return SPDX_ALIASES.get(lowered, token)


def derive_spdx(copyright_text: str, package: str) -> str:
    """License of the `Files: *` stanza of a machine-readable (DEP-5) copyright file.

    Best effort: Debian short names are mapped to SPDX where the mapping is mechanical and
    otherwise kept verbatim. Packages without a usable stanza get a LicenseRef naming the package;
    the copyright file itself ships beside the component either way.
    """
    fallback = f"LicenseRef-Ubuntu-{package}-copyright"
    for stanza in re.split(r"\n[ \t]*\n", copyright_text):
        fields = dict(re.findall(r"(?m)^([A-Za-z-]+):[ \t]*(.*)$", stanza))
        if fields.get("Files", "").strip() != "*" or not fields.get("License", "").strip():
            continue
        expression = re.sub(r"[A-Za-z0-9.+-]+", lambda match: spdx_token(match.group(0)), fields["License"].strip())
        expression = re.sub(r"\s+", " ", expression)
        return expression if SPDX_RE.fullmatch(expression) else fallback
    return fallback


def dpkg_owners(paths: list[Path]) -> dict[Path, str]:
    owners: dict[Path, str] = {}
    pending = sorted({str(path) for path in paths})
    for start in range(0, len(pending), 100):
        batch = pending[start:start + 100]
        proc = subprocess.run(["dpkg-query", "-S", *batch], capture_output=True, text=True, check=False)
        for line in proc.stdout.splitlines():
            names, _, path = line.rpartition(": ")
            package = names.split(",")[0].strip().split(":")[0]
            owners[Path(path)] = package
    return owners


def package_info(package: str) -> tuple[str, str]:
    out = subprocess.run(["dpkg-query", "-W", "-f", "${Version}\n${source:Package}\n", package],
                         capture_output=True, text=True, check=True).stdout.split("\n")
    return out[0], out[1]


class Collector:
    def __init__(self, stager, lock: dict) -> None:
        self.stager = stager
        self.locked = {**lock["base"], **{name: entry["version"] for name, entry in lock["packages"].items()}}
        self.excluded = set(stager.DEFAULT_EXCLUDED_DEPENDENCIES)
        self.internal: set[Path] = set()
        self.companions: dict[str, Path] = {}
        self.visited: set[Path] = set()
        self.metadata: dict[str, dict] = {}
        self.licenses: dict[str, Path] = {}

    def close(self, seeds: list[Path]) -> None:
        stager = self.stager
        pending = list(seeds)
        while pending:
            current = Path(os.path.realpath(pending.pop()))
            if current in self.visited:
                continue
            self.visited.add(current)
            if stager.elf_dynamic(current) is None:
                continue
            for soname, target in stager.run_ldd(current):
                if stager.is_system_runtime(soname, target, self.excluded):
                    continue
                if not target:
                    raise MetadataError(f"{current} needs {soname}, which does not resolve")
                source = Path(os.path.realpath(target))
                if source not in self.internal:
                    self.companions.setdefault(soname, source)
                pending.append(source)
                for module in stager.DLOPEN_COMPANIONS.get(soname, ()):
                    module_source = Path(os.path.realpath(source.parent / module))
                    self.companions.setdefault(module, module_source)
                    pending.append(module_source)

    def record(self, key: str, path: Path, owner: str, license_expression: str | None = None) -> None:
        if not COMPONENT_RE.fullmatch(key):
            raise MetadataError(f"component name {key!r} is not usable as a license directory")
        version, source_package = package_info(owner)
        if self.locked.get(owner) != version:
            raise MetadataError(f"{path} belongs to {owner} {version}, which the ubuntu-debs lock does not pin")
        doc = Path("/usr/share/doc") / owner / "copyright"
        if not doc.is_file():
            raise MetadataError(f"{owner} ships no copyright file at {doc}")
        text = doc.read_text(encoding="utf-8", errors="replace")
        self.metadata[key] = {
            "version": version,
            "license": license_expression or derive_spdx(text, owner),
            "source": f"{DISTRO} package {owner} {version} (source {source_package})",
        }
        self.licenses[key] = doc


def component_name(soname: str) -> str:
    if soname.startswith("libheif.so."):
        return "libheif"
    if soname.startswith("libarchive.so."):
        return "libarchive"
    return soname


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--stage-engines", type=Path, default=Path(__file__).resolve().parents[1] / "stage-engines.py")
    parser.add_argument("--lock", type=Path, required=True)
    parser.add_argument("--seed", type=Path, action="append", default=[],
                        help="ELF file the stager will copy from outside the Ubuntu packages (built engines, libpdfium)")
    parser.add_argument("--engine", nargs=3, action="append", default=[], metavar=("KIND", "PATH", "SPDX"),
                        help="Ubuntu-packaged engine: stager kind, binary, license expression")
    parser.add_argument("--explicit-library", action="append", default=[], metavar="SONAME=PATH")
    parser.add_argument("--libreoffice-root", type=Path)
    parser.add_argument("--libreoffice-license", default="MPL-2.0")
    parser.add_argument("--libreoffice-resource-source", type=Path, action="append", default=[])
    parser.add_argument("--heif-plugins", type=Path)
    parser.add_argument("--office-fonts", type=Path, help="directory holding the Noto fonts and OFL.txt")
    parser.add_argument("--out-metadata", type=Path, required=True)
    parser.add_argument("--out-licenses", type=Path, required=True)
    parser.add_argument("--out-allow", type=Path, required=True)
    args = parser.parse_args()

    stage_error: type[Exception] = MetadataError
    try:
        stager = load_stager(args.stage_engines)
        stage_error = stager.StageError
        lock = json.loads(args.lock.read_text(encoding="utf-8"))
        collector = Collector(stager, lock)
        seeds = [path.resolve() for path in args.seed]
        owned: dict[str, Path] = {}

        for kind, binary, license_expression in args.engine:
            seeds.append(Path(binary))
            owned[kind] = Path(os.path.realpath(binary))
            collector.metadata[kind] = {"license": license_expression}
        for item in args.explicit_library:
            soname, _, path = item.partition("=")
            seeds.append(Path(path))
            collector.companions[soname] = Path(os.path.realpath(path))

        if args.libreoffice_root:
            tree, _ = stager.office_files(args.libreoffice_root, args.libreoffice_resource_source)
            office_elf = [source for source, _relative in tree if stager.is_elf_file(source)]
            collector.internal.update(Path(os.path.realpath(path)) for path in office_elf)
            seeds.extend(office_elf)
        plugin_files: list[Path] = []
        if args.heif_plugins:
            plugin_files = sorted(path for path in args.heif_plugins.rglob("*.so") if path.is_file())
            seeds.extend(plugin_files)

        collector.close(seeds)

        # Resolve every Ubuntu-owned file to its package in one pass.
        office_binary = args.libreoffice_root / "program" / "soffice.bin" if args.libreoffice_root else None
        lookups = list(owned.values()) + list(collector.companions.values())
        lookups += [Path(os.path.realpath(path)) for path in plugin_files]
        if office_binary:
            lookups.append(Path(os.path.realpath(office_binary)))
        owners = dpkg_owners(lookups)

        def owner_of(path: Path) -> str:
            real = Path(os.path.realpath(path))
            if real not in owners:
                raise MetadataError(f"{path} is not owned by any dpkg package; refusing to bundle it")
            return owners[real]

        engines = {kind: collector.metadata.pop(kind) for kind in list(collector.metadata)}
        for kind, path in owned.items():
            collector.record(kind, path, owner_of(path), engines[kind]["license"])
        if office_binary:
            collector.record("libreoffice", office_binary, owner_of(office_binary), args.libreoffice_license)
        for plugin in plugin_files:
            collector.record(plugin.name, plugin, owner_of(plugin))
        for soname, path in sorted(collector.companions.items()):
            collector.record(component_name(soname), path, owner_of(path))

        metadata = dict(sorted(collector.metadata.items()))
        licenses = dict(collector.licenses)
        if args.office_fonts:
            ofl = args.office_fonts / "OFL.txt"
            if not ofl.is_file():
                raise MetadataError(f"{ofl} is missing")
            metadata["office-fonts"] = {
                "version": "Noto Sans, Noto Sans Arabic, Noto Sans CJK (pinned in SOURCES.md)",
                "license": "OFL-1.1",
                "source": "crates/entropy-engine/assets/fonts (googlefonts/noto-fonts, googlefonts/noto-cjk; see SOURCES.md)",
            }
            licenses["office-fonts"] = ofl

        if args.out_licenses.exists():
            raise MetadataError(f"{args.out_licenses} already exists; refusing to overwrite")
        for key, source in licenses.items():
            target = args.out_licenses / key / source.name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, target)
            target.chmod(0o644)
        args.out_metadata.write_text(json.dumps(metadata, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        args.out_allow.write_text("".join(f"{soname}\n" for soname in sorted(collector.companions)), encoding="utf-8")
        print(f"component metadata: {len(metadata)} components, {len(collector.companions)} companion libraries")
        return 0
    except (MetadataError, OSError, subprocess.CalledProcessError, stage_error) as error:
        print(f"component-metadata: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
