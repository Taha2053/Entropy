#!/usr/bin/env python3
"""Download Ubuntu 24.04 GTK development metadata without root access."""

from pathlib import Path
import subprocess

PACKAGES = (
    "libgtk-4-dev=4.14.5+ds-0ubuntu0.10",
    "libadwaita-1-dev=1.5.0-1ubuntu2",
    "libvulkan-dev=1.3.275.0-1build1",
    "libgraphene-1.0-dev=1.10.8-3build2",
    "libappstream-dev=1.0.2-1build6",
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

lib_dir = rootfs / "usr/lib/x86_64-linux-gnu"
runtime_links = {
    "libgtk-4.so.1": Path("/lib/x86_64-linux-gnu/libgtk-4.so.1"),
    "libadwaita-1.so.0": Path("/lib/x86_64-linux-gnu/libadwaita-1.so.0"),
    "libvulkan.so.1": Path("/lib/x86_64-linux-gnu/libvulkan.so.1"),
    "libgraphene-1.0.so.0": Path("/lib/x86_64-linux-gnu/libgraphene-1.0.so.0"),
}
for name, target in runtime_links.items():
    link = lib_dir / name
    if not target.exists():
        raise SystemExit(f"missing Ubuntu runtime library: {target}")
    link.unlink(missing_ok=True)
    link.symlink_to(target)

subprocess.run(
    ["pkg-config", "--modversion", "gtk4", "libadwaita-1"],
    env={
        "PATH": "/usr/bin:/bin",
        "PKG_CONFIG_PATH": ":".join(
            (
                str(rootfs / "usr/lib/x86_64-linux-gnu/pkgconfig"),
                str(rootfs / "usr/share/pkgconfig"),
            )
        ),
    },
    check=True,
)
