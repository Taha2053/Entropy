#!/usr/bin/env python3
"""Build the experimental Tauri-frontend Entropy .deb from release binaries and an engine stage.

This package never touches the retained GTK package (`entropy`, built by package-deb.py). It
owns distinct names everywhere:

- package           entropy-tauri_<version>_amd64.deb
- install root      /opt/entropy-tauri      (bin/entropy, bin/entropy-input and the stage's
                                             engines/, lib/ and share/; the runtime finds
                                             share/entropy/engine-manifest.json relative to
                                             the executable, so no launcher script is needed)
- command           /usr/bin/entropy-tauri  -> /opt/entropy-tauri/bin/entropy
- desktop entry     /usr/share/applications/entropy-tauri.desktop
- icons             /usr/share/icons/hicolor/<size>/apps/entropy-tauri.png
- licenses          /usr/share/doc/entropy-tauri/
- input helper      systemd system socket and service, plus a sysusers account definition

No /etc/xdg/autostart file is installed (the GTK package owns that path); Settings -> autostart
writes the per-user entry. The frontend is embedded in the binary (cargo `custom-protocol`
feature) and the desktop libraries come from the distribution via Depends.
Nothing is downloaded at install or run time.

Usage:
    scripts/package-tauri-deb.py --binary target/tauri/release/entropy \\
        --input-helper target/tauri/release/entropy-input \\
        --staged-engines /abs/engine-stage --version 0.2.0 -o dist-tauri/
"""

from __future__ import annotations

import argparse
import importlib.util
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Iterable, List, Tuple

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
sys.path.insert(0, str(SCRIPTS))
import tauri_stage  # noqa: E402

PACKAGE = "entropy-tauri"
INSTALL_ROOT = Path("opt") / PACKAGE
# The engines are built in the Ubuntu 24.04 baseline; a binary built on a newer host raises it.
MIN_GLIBC = (2, 39)
# libayatana-appindicator3 is dlopen()ed by the tray crate, so ldd does not show it.
DEPENDS = (
    "libwebkit2gtk-4.1-0",
    "libjavascriptcoregtk-4.1-0",
    "libsoup-3.0-0",
    "libgtk-3-0t64 | libgtk-3-0",
    "libgtk-layer-shell0",
    "libdbus-1-3",
    "libayatana-appindicator3-1",
    "xdg-desktop-portal",
    "systemd",
    "init-system-helpers",
    "udev",
    # Wheel switch sound: the native player runs /usr/bin/pw-play, /usr/bin/paplay or /usr/bin/aplay.
    "pipewire-bin | pulseaudio-utils | alsa-utils",
)
ICON_SIZES = (("32x32", "32x32.png"), ("128x128", "128x128.png"), ("256x256", "256x256.png"), ("512x512", "512x512.png"))
ICON_SOURCE = ROOT / "crates" / "entropy-tauri" / "icons"
LINUX_PACKAGING = ROOT / "packaging" / "linux"
INPUT_FILES = (
    Path("usr/lib/systemd/system/entropy-input.socket"),
    Path("usr/lib/systemd/system/entropy-input.service"),
    Path("usr/lib/sysusers.d/entropy-input.conf"),
)

CONTROL = """Package: {package}
Version: {version}
Architecture: amd64
Maintainer: Entropy contributors <noreply@example.invalid>
Depends: {depends}
Installed-Size: {installed_kib}
Section: utils
Priority: optional
Homepage: https://github.com/Taha2053/Entropy
Description: Entropy (experimental Tauri frontend)
 Migration build of Entropy's radial file-action wheel on a Tauri/WebKitGTK
 frontend with the same bundled local engines. Installs beside, and never over,
 the GTK package: its own /opt/entropy-tauri root and /usr/bin/entropy-tauri
 command. Nothing is uploaded and nothing is downloaded at install or run time.
"""

DESKTOP = f"""[Desktop Entry]
Version=1.5
Type=Application
Name=Entropy (Tauri preview)
GenericName=Radial File Actions
Comment=Experimental Tauri frontend for the local Entropy file actions
Exec={PACKAGE} --settings
TryExec={PACKAGE}
Icon={PACKAGE}
Terminal=false
Categories=Utility;
Keywords=file;converter;organizer;wheel;radial;local;offline;
StartupNotify=true
"""

SCRIPT_HEADER = """#!/bin/sh
set -e
"""

REFRESH_DESKTOP_CACHES = """
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
"""

PREINST = SCRIPT_HEADER + """
if [ "$1" = upgrade ] && [ -f /usr/lib/udev/rules.d/70-entropy-input.rules ]; then
    touch /run/entropy-input-legacy-upgrade
    systemctl --global disable entropy-input.service || true
    if [ -d /run/systemd/system ]; then
        deb-systemd-invoke --user stop entropy-input.service || true
    fi
fi
exit 0
"""

POSTINST = SCRIPT_HEADER + REFRESH_DESKTOP_CACHES + """
if [ "$1" = configure ]; then
    systemd-sysusers entropy-input.conf
    if [ -f /run/entropy-input-legacy-upgrade ]; then
        if [ -d /run/systemd/system ]; then
            udevadm control --reload-rules && udevadm trigger --subsystem-match=input --action=change || true
            deb-systemd-invoke --user daemon-reload || true
        fi
        echo 'Entropy: reboot after upgrading to clear the old user access to input devices.' >&2
        rm -f /run/entropy-input-legacy-upgrade
    fi
    systemctl --system enable entropy-input.socket
    if [ -d /run/systemd/system ]; then
        systemctl --system daemon-reload
        deb-systemd-invoke start entropy-input.socket
        if systemctl --system is-active --quiet entropy-input.service; then
            deb-systemd-invoke restart entropy-input.service
        fi
    fi
fi
exit 0
"""

PRERM = SCRIPT_HEADER + """
case "$1" in
    remove|purge)
        systemctl --system disable entropy-input.socket || true
        if [ -d /run/systemd/system ]; then
            deb-systemd-invoke stop entropy-input.socket entropy-input.service || true
        fi
        ;;
esac
exit 0
"""

POSTRM = SCRIPT_HEADER + REFRESH_DESKTOP_CACHES + """
case "$1" in
    remove|purge)
        if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
            systemctl --system daemon-reload
        fi
        ;;
esac
exit 0
"""


class PackagingError(Exception):
    pass


def load_gtk_packager():
    """Reuse the retained GTK packager's mode normalisation and size helpers."""
    spec = importlib.util.spec_from_file_location("entropy_package_deb", SCRIPTS / "package-deb.py")
    if spec is None or spec.loader is None:
        raise PackagingError("cannot load scripts/package-deb.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def glibc_requirement(readelf_versions: str) -> Tuple[int, int]:
    """Highest GLIBC_x.y symbol version in `readelf -V` output."""
    versions = [tuple(int(part) for part in match.split(".")[:2])
                for match in re.findall(r"\bGLIBC_(\d+(?:\.\d+)+)", readelf_versions)]
    if not versions:
        raise PackagingError("binary imports no GLIBC symbol versions; is it a Linux release binary?")
    return max(versions)


def binary_glibc(binary: Path) -> Tuple[int, int]:
    try:
        text = subprocess.run(["readelf", "-V", "--wide", str(binary)], check=True, capture_output=True, text=True).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        raise PackagingError(f"readelf -V failed for {binary}: {error}") from error
    return glibc_requirement(text)


def depends_line(binary_glibc_version: Tuple[int, int]) -> str:
    floor = max(MIN_GLIBC, binary_glibc_version)
    return ", ".join((f"libc6 (>= {floor[0]}.{floor[1]})", *DEPENDS))


def is_elf(path: Path) -> bool:
    with open(path, "rb") as handle:
        return handle.read(4) == b"\x7fELF"


def copy_stage(stage: Path, install: Path, executables: Iterable[str]) -> None:
    declared = set(executables)
    for relative in tauri_stage.stage_files(stage):
        source = stage / relative
        destination = install / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, destination)
        executable = relative.as_posix() in declared or (is_elf(source) and bool(source.stat().st_mode & 0o111))
        destination.chmod(0o755 if executable else 0o644)


def normalize_modes(root: Path) -> None:
    """dpkg installs modes verbatim: directories 0755, files 0644 or 0755."""
    load_gtk_packager().normalize_modes(root)


def assemble(binary: Path, input_helper: Path, stage: Path, version: str, scratch: Path,
             source_icons: Path = ICON_SOURCE) -> Path:
    """Lay out the package root under scratch/root and return it (DEBIAN/ included)."""
    verified = tauri_stage.verify_stage(stage)
    binaries = ((binary, "entropy"), (input_helper, "entropy-input"))
    for source, name in binaries:
        if source.is_symlink() or not source.is_file() or not os.access(source, os.X_OK) or not is_elf(source):
            raise PackagingError(f"{source} is not a regular executable ELF release binary for {name}")
    for name in tauri_stage.LICENSE_FILES:
        if not (ROOT / name).is_file():
            raise PackagingError(f"license file missing from the repository: {name}")
    for _, icon in ICON_SIZES:
        if not (source_icons / icon).is_file():
            raise PackagingError(f"icon missing: {source_icons / icon}")

    root = scratch / "root"
    install = root / INSTALL_ROOT
    (install / "bin").mkdir(parents=True)
    for source, name in binaries:
        destination = install / "bin" / name
        shutil.copyfile(source, destination)
        destination.chmod(0o755)
    copy_stage(stage, install, tauri_stage.executable_paths(verified["manifest"]))

    for relative in INPUT_FILES:
        destination = root / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(LINUX_PACKAGING / relative.name, destination)

    (root / "usr/bin").mkdir(parents=True)
    os.symlink(f"../../{INSTALL_ROOT.as_posix()}/bin/entropy", root / "usr/bin" / PACKAGE)

    applications = root / "usr/share/applications"
    applications.mkdir(parents=True)
    (applications / f"{PACKAGE}.desktop").write_text(DESKTOP, encoding="utf-8")
    for size, icon in ICON_SIZES:
        target = root / "usr/share/icons/hicolor" / size / "apps"
        target.mkdir(parents=True)
        shutil.copyfile(source_icons / icon, target / f"{PACKAGE}.png")
    docs = root / "usr/share/doc" / PACKAGE
    docs.mkdir(parents=True)
    for name in tauri_stage.LICENSE_FILES:
        shutil.copyfile(ROOT / name, docs / name)
    # Minimal Ubuntu images retain copyright while filtering other documentation.
    (docs / "copyright").write_bytes(
        b"\n\n".join((ROOT / name).read_bytes() for name in tauri_stage.LICENSE_FILES)
    )

    normalize_modes(root)
    debian = root / "DEBIAN"
    debian.mkdir()
    debian.chmod(0o755)
    (debian / "control").write_text(
        CONTROL.format(
            package=PACKAGE,
            version=version,
            depends=depends_line(max(binary_glibc(source) for source, _ in binaries)),
            installed_kib=load_gtk_packager().tree_size_kib(root),
        ),
        encoding="utf-8",
    )
    for name, body in (("preinst", PREINST), ("postinst", POSTINST), ("prerm", PRERM), ("postrm", POSTRM)):
        script = debian / name
        script.write_text(body, encoding="utf-8")
        script.chmod(0o755)
    return root


def build(binary: Path, input_helper: Path, stage: Path, version: str, output_dir: Path) -> Path:
    if not re.fullmatch(r"[0-9][0-9A-Za-z.+~]*", version):
        raise PackagingError(f"'{version}' is not a valid Debian package version (use ~ instead of -)")
    output_dir.mkdir(parents=True, exist_ok=True)
    target = output_dir / f"{PACKAGE}_{version}_amd64.deb"
    if target.exists() or target.is_symlink():
        raise PackagingError(f"{target} already exists; refusing to overwrite")
    with tempfile.TemporaryDirectory(prefix="entropy-tauri-deb-") as directory:
        scratch = Path(directory)
        root = assemble(binary, input_helper, stage, version, scratch)
        staged = scratch / target.name
        subprocess.run(
            ["dpkg-deb", "--root-owner-group", "-Zxz", "-z6", "--build", str(root), str(staged)],
            check=True,
            env={**os.environ, "SOURCE_DATE_EPOCH": os.environ.get("SOURCE_DATE_EPOCH", "1700000000")},
        )
        subprocess.run(["dpkg-deb", "--info", str(staged)], check=True, stdout=subprocess.DEVNULL)
        tauri_stage.publish_file_no_replace(staged, target)
    return target


def main(argv: List[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, required=True, help="release entropy-tauri binary built with --features custom-protocol")
    parser.add_argument("--input-helper", type=Path, required=True, help="release entropy-input binary")
    parser.add_argument("--staged-engines", type=Path, required=True, help="engine stage root (engines/, lib/, share/)")
    parser.add_argument("--version", required=True, help="Debian version; use ~ for prereleases (0.2.0~ci.5)")
    parser.add_argument("-o", "--output-dir", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        path = build(
            args.binary.resolve(), args.input_helper.absolute(), args.staged_engines.resolve(),
            args.version, args.output_dir.resolve(),
        )
    except (PackagingError, tauri_stage.StageError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print(f"Built {path} ({path.stat().st_size / 1048576:.0f} MB)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
