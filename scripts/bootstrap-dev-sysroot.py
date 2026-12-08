#!/usr/bin/env python3
"""Fetch rootless build and test prerequisites into `.sysroot`.

- WebKitGTK 4.1 / JavaScriptCore development files that the Tauri Linux build
  finds through `.cargo/config.toml`'s PKG_CONFIG_PATH.
- Xvfb and xdotool, which the smoke scripts take by absolute path from
  `.sysroot/root/usr/bin`, so GUI checks never touch the user's display.
"""

from pathlib import Path
import subprocess

PACKAGES = (
    "libwebkit2gtk-4.1-dev=2.52.6-0ubuntu0.24.04.2",
    "libjavascriptcoregtk-4.1-dev=2.52.6-0ubuntu0.24.04.2",
    "xvfb=2:21.1.12-1ubuntu1.9",
    "xdotool=1:3.20160805.1-5build1",
    "libxdo3=1:3.20160805.1-5build1",
)

root = Path(__file__).resolve().parents[1] / ".sysroot"
debs = root / "debs"
rootfs = root / "root"
debs.mkdir(parents=True, exist_ok=True)
rootfs.mkdir(parents=True, exist_ok=True)

for package in PACKAGES:
    subprocess.run(["apt", "download", package], cwd=debs, check=True)

for package in sorted(debs.glob("*.deb")):
    subprocess.run(["dpkg-deb", "-x", package, rootfs], check=True)

for tool in ("Xvfb", "xdotool"):
    if not (rootfs / "usr/bin" / tool).is_file():
        raise SystemExit(f"missing {tool} after extraction")
