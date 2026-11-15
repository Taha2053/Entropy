#!/usr/bin/env python3
"""Build a self-contained Entropy .deb from a validated AppDir.

The package installs the complete AppDir (application, GTK/libadwaita runtime,
and every private processing engine) under /opt/entropy and adds only desktop
integration outside it:

- /usr/bin/entropy                         -> /opt/entropy/AppRun
- /usr/share/applications/io.entropy.Entropy.desktop
- /usr/share/icons/hicolor/scalable/apps/io.entropy.Entropy.svg
- /etc/xdg/autostart/io.entropy.Entropy.desktop  (tray daemon at login;
  users opt out in Settings, which writes a per-user Hidden=true override)

Per-user Dolphin ServiceMenus and Nautilus scripts are written by the daemon on
first start, so every account gets right-click actions without extra steps.
The AppDir bundles everything except glibc, so the only dependency is
libc6 (>= 2.39), i.e. Ubuntu 24.04 or newer.

Usage:
    scripts/package-deb.py --appdir dist/io.entropy.Entropy.AppDir \
        --version 0.1.0 -o dist/
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile

PACKAGE = "entropy"
APP_ID = "io.entropy.Entropy"
INSTALL_ROOT = Path("opt/entropy")
MIN_GLIBC = "2.39"

CONTROL = """Package: {package}
Version: {version}
Architecture: amd64
Maintainer: Entropy contributors <noreply@example.invalid>
Depends: libc6 (>= {glibc})
Installed-Size: {installed_kib}
Section: utils
Priority: optional
Homepage: https://github.com/Taha2053/Entropy
Description: Local file actions from a cursor-centred wheel
 Convert, compress, edit and organize images, video, audio, PDF and office
 documents from a radial wheel in Dolphin and Nautilus. Everything runs
 locally with bundled engines; nothing is uploaded and nothing is downloaded
 at runtime.
"""

POSTINST = """#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
"""

POSTRM = POSTINST

AUTOSTART = f"""[Desktop Entry]
Type=Application
Name=Entropy
Comment=Run the local Entropy file-action wheel
Exec=/opt/entropy/AppRun --daemon
Icon={APP_ID}
Terminal=false
NoDisplay=true
X-GNOME-Autostart-enabled=true
"""


def fail(message: str) -> None:
    print(f"error: {message}", file=sys.stderr)
    sys.exit(1)


def tree_size_kib(root: Path) -> int:
    total = 0
    for path in root.rglob("*"):
        if path.is_file() and not path.is_symlink():
            total += path.stat().st_size
    return total // 1024 + 1


def normalize_modes(root: Path) -> None:
    """dpkg installs modes verbatim: directories 0755, files 0644 or 0755."""
    for path in [root, *root.rglob("*")]:
        if path.is_symlink():
            continue
        mode = path.stat().st_mode
        if path.is_dir():
            path.chmod(0o755)
        elif mode & stat.S_IXUSR:
            path.chmod(0o755)
        else:
            path.chmod(0o644)


def build(appdir: Path, version: str, output_dir: Path) -> Path:
    for required in ("AppRun", f"{APP_ID}.desktop", f"{APP_ID}.svg",
                     "usr/bin/entropy", "usr/share/entropy/engine-manifest.json"):
        if not (appdir / required).is_file():
            fail(f"AppDir is missing {required}; build it with scripts/package-appimage.py")

    output_dir.mkdir(parents=True, exist_ok=True)
    target = output_dir / f"{PACKAGE}_{version}_amd64.deb"
    if target.exists():
        fail(f"{target} already exists; refusing to overwrite")

    with tempfile.TemporaryDirectory(prefix="entropy-deb-") as scratch:
        root = Path(scratch) / "root"
        install = root / INSTALL_ROOT
        install.parent.mkdir(parents=True)
        shutil.copytree(appdir, install, symlinks=True)

        (root / "usr/bin").mkdir(parents=True)
        os.symlink("../../opt/entropy/AppRun", root / "usr/bin/entropy")

        applications = root / "usr/share/applications"
        applications.mkdir(parents=True)
        shutil.copy2(appdir / f"{APP_ID}.desktop", applications / f"{APP_ID}.desktop")

        icons = root / "usr/share/icons/hicolor/scalable/apps"
        icons.mkdir(parents=True)
        shutil.copy2(appdir / f"{APP_ID}.svg", icons / f"{APP_ID}.svg")

        autostart = root / "etc/xdg/autostart"
        autostart.mkdir(parents=True)
        (autostart / f"{APP_ID}.desktop").write_text(AUTOSTART, encoding="utf-8")

        normalize_modes(root)

        debian = root / "DEBIAN"
        debian.mkdir()
        (debian / "control").write_text(
            CONTROL.format(
                package=PACKAGE,
                version=version,
                glibc=MIN_GLIBC,
                installed_kib=tree_size_kib(root),
            ),
            encoding="utf-8",
        )
        for name, body in (("postinst", POSTINST), ("postrm", POSTRM)):
            script = debian / name
            script.write_text(body, encoding="utf-8")
            script.chmod(0o755)
        (debian / "conffiles").write_text(
            f"/etc/xdg/autostart/{APP_ID}.desktop\n", encoding="utf-8"
        )

        staged = Path(scratch) / target.name
        subprocess.run(
            ["dpkg-deb", "--root-owner-group", "-Zxz", "-z6", "--build", str(root), str(staged)],
            check=True,
            env={**os.environ, "SOURCE_DATE_EPOCH": os.environ.get("SOURCE_DATE_EPOCH", "1700000000")},
        )
        subprocess.run(["dpkg-deb", "--info", str(staged)], check=True, stdout=subprocess.DEVNULL)
        shutil.move(staged, target)
    return target


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--appdir", type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("-o", "--output-dir", type=Path, required=True)
    args = parser.parse_args()
    path = build(args.appdir.resolve(), args.version, args.output_dir.resolve())
    print(f"Built {path} ({path.stat().st_size / 1048576:.0f} MB)")


if __name__ == "__main__":
    main()
